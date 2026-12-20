#if targetEnvironment(simulator)
  import EventKit
  import EventKitUI
  import XCTest

  @testable import CalendarSync

  final class DeviceCalendarIntegrationTests: XCTestCase {
    override func setUpWithError() throws {
      try super.setUpWithError()
      let name = ProcessInfo.processInfo.environment["SIMULATOR_DEVICE_NAME"] ?? ""
      try XCTSkipUnless(
        name.hasPrefix("Calendar Sync CI "),
        "These tests run on the disposable simulator created by the iPhone calendar workflow.")
    }

    @MainActor
    func testDeniedAccessKeepsDeviceEventsAndEditorUnavailable() throws {
      XCTAssertEqual(EKEventStore.authorizationStatus(for: .event), .denied)
      let suite = "CalendarSyncDenied-" + UUID().uuidString
      let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
      defer { defaults.removePersistentDomain(forName: suite) }
      defaults.set(true, forKey: "use-device-calendars")
      let model = DeviceCalendar(defaults: defaults)
      XCTAssertEqual(model.mode, .setup)
      XCTAssertTrue(model.reconnecting)
      XCTAssertTrue(model.entries.isEmpty)
      XCTAssertTrue(Calendar.current.isDateInToday(model.date))
      model.sample()
      XCTAssertEqual(model.mode, .sample)
      let sample = try XCTUnwrap(model.groups.first?.original)
      XCTAssertNil(model.edit(sample))

      XCTAssertTrue(model.destinations.isEmpty)
      XCTAssertNil(model.draft(in: sample.calendarID))
      XCTAssertNil(model.details(sample))

      // A foreground refresh must also clear a previously connected reader after revocation.
      model.mode = .device
      model.refresh()
      XCTAssertTrue(model.entries.isEmpty)
      XCTAssertTrue(model.available.isEmpty)
      XCTAssertTrue(model.groups.isEmpty)
      XCTAssertEqual(model.mode, .setup)
      XCTAssertTrue(model.reconnecting)
      XCTAssertTrue(DeviceCalendar(defaults: defaults).entries.isEmpty)
      XCTAssertNil(AgendaReader.read(day: Date(), defaults: defaults))
      XCTAssertNil(model.edit(sample))
    }

    @MainActor
    func testEditingOriginalPreservesManuallyLinkedAvailabilityCopy() async throws {
      guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else {
        XCTFail("The disposable simulator must grant the app full EventKit access.")
        return
      }
      let fixtureID = UUID().uuidString
      let suite = "CalendarSyncOriginal-" + fixtureID
      let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
      defer { defaults.removePersistentDomain(forName: suite) }
      let model = DeviceCalendar(defaults: defaults)
      XCTAssertEqual(model.mode, .setup)
      XCTAssertTrue(model.entries.isEmpty)
      await model.connect()
      model.sample()
      let reopened = DeviceCalendar(defaults: defaults)
      XCTAssertEqual(reopened.mode, .device)
      XCTAssertTrue(Calendar.current.isDateInToday(reopened.date))
      await model.connect()
      XCTAssertEqual(model.mode, .device)
      let store = model.store
      let local = try XCTUnwrap(
        store.sources.first { $0.sourceType == .local }, "The simulator needs an on-device source.")
      func makeCalendar(_ title: String) throws -> EKCalendar {
        let calendar = EKCalendar(for: .event, eventStore: store)
        calendar.title = title + " " + fixtureID
        calendar.source = local
        try store.saveCalendar(calendar, commit: true)
        return calendar
      }
      func removeFixture(_ calendar: EKCalendar) {
        do { try store.removeCalendar(calendar, commit: true) } catch {
          XCTFail("Could not remove the fixture calendar: \(error)")
        }
      }
      let home = try makeCalendar("Fixture household")
      defer { removeFixture(home) }
      let desk = try makeCalendar("Fixture scheduling desk")
      defer { removeFixture(desk) }
      let start = model.clock.startOfDay(for: model.date).addingTimeInterval(12 * 3600)
      func makeEvent(_ title: String, in calendar: EKCalendar) throws -> String {
        let event = EKEvent(eventStore: store)
        event.calendar = calendar
        event.title = title
        event.startDate = start
        event.endDate = start.addingTimeInterval(1800)
        try store.save(event, span: .thisEvent, commit: true)
        return try XCTUnwrap(event.eventIdentifier)
      }
      let originalID = try makeEvent("Museum print fitting", in: home)
      let copyID = try makeEvent("Busy", in: desk)
      XCTAssertNotEqual(originalID, copyID)
      model.refresh()
      XCTAssertTrue(model.selected.isEmpty)
      model.setCalendar(home.calendarIdentifier, included: true)
      model.setCalendar(desk.calendarIdentifier, included: true)
      let source = try XCTUnwrap(model.entries.first { $0.calendarID == home.calendarIdentifier })
      let copy = try XCTUnwrap(model.entries.first { $0.calendarID == desk.calendarIdentifier })
      XCTAssertTrue(model.observing)
      XCTAssertNil(model.edit(source))
      XCTAssertNil(model.edit(copy))
      XCTAssertTrue(model.destinations.isEmpty)
      XCTAssertNil(model.draft(in: home.calendarIdentifier))
      XCTAssertEqual(model.details(source)?.eventIdentifier, originalID)
      XCTAssertNil(model.details(copy))
      model.setObservation(false)
      let targetID = try XCTUnwrap(home.calendarIdentifier)
      XCTAssertEqual(Set(model.destinations), [targetID, desk.calendarIdentifier])
      XCTAssertNil(model.draft(in: "missing-calendar"))
      model.setOutput(targetID, enabled: true)
      XCTAssertNil(model.draft(in: targetID))
      XCTAssertNil(model.edit(source))
      model.setOutput(targetID, enabled: false)
      model.setCalendar(targetID, included: false)
      XCTAssertNil(model.draft(in: targetID))
      model.setCalendar(targetID, included: true)
      let draft = try XCTUnwrap(model.draft(in: targetID, now: start))
      XCTAssertEqual(draft.calendar.calendarIdentifier, targetID)
      XCTAssertEqual(draft.startDate, start.addingTimeInterval(900))
      XCTAssertEqual(draft.endDate, start.addingTimeInterval(2700))
      XCTAssertNil(draft.eventIdentifier)
      let newEditor = OriginalEditor(event: draft, store: store, closed: {})
      let cancel = newEditor.makeCoordinator()
      let composer = newEditor.makeController(delegate: cancel)
      XCTAssertTrue(composer.event === draft)
      cancel.eventEditViewController(composer, didCompleteWith: .canceled)
      model.refresh()
      XCTAssertEqual(model.entries.count, 2, "Cancel must leave the original and its hold alone")

      // Save through the editor's event object on the disposable local store.
      // A foreground read must see it without changing the existing reservation.
      let created = try XCTUnwrap(model.draft(in: targetID, now: start))
      let creation = OriginalEditor(event: created, store: store, closed: {})
      let save = creation.makeCoordinator()
      let window = creation.makeController(delegate: save)
      let newEvent = try XCTUnwrap(window.event)
      newEvent.title = "Pick up exhibition prints"
      XCTAssertFalse(newEvent.hasAttendees)
      try store.save(newEvent, span: .thisEvent, commit: true)
      save.eventEditViewController(window, didCompleteWith: .saved)
      let newID = try XCTUnwrap(newEvent.eventIdentifier)
      let check = EKEventStore()
      let persisted = try XCTUnwrap(check.event(withIdentifier: newID))
      XCTAssertEqual(persisted.calendar.calendarIdentifier, targetID)
      XCTAssertEqual(persisted.title, newEvent.title)
      XCTAssertEqual(check.event(withIdentifier: copyID)?.title, "Busy")
      let elapsed = ContinuousClock().measure { model.resume() }
      XCTAssertEqual(model.entries.count, 3)
      XCTAssertEqual(model.entries.filter { $0.title == newEvent.title }.count, 1)
      let timing = XCTAttachment(
        string: "Foreground EventKit reload for 3 fixture rows: \(elapsed)")
      timing.lifetime = .keepAlways
      add(timing)
      try store.remove(newEvent, span: .thisEvent, commit: true)
      model.resume()
      XCTAssertEqual(model.entries.count, 2)
      XCTAssertNil(EKEventStore().event(withIdentifier: newID))

      XCTAssertNil(model.edit(copy))  // The origin of a generic hold is still unresolved.
      model.link(copy, to: source)

      let detail = try XCTUnwrap(model.groups.first { $0.id == source.id })
      XCTAssertEqual(detail.original.title, "Museum print fitting")
      XCTAssertEqual(detail.copies.map(\.id), [copy.id])
      var voice = AgendaPolicy()
      voice.allow(
        home.calendarIdentifier, scope: try XCTUnwrap(model.scopes[home.calendarIdentifier]),
        label: .personal)
      XCTAssertNil(AgendaReader.read(day: start, defaults: defaults))
      let preview = try XCTUnwrap(model.preview(voice, day: start))
      XCTAssertFalse(preview.summary(clock: model.clock).contains("Museum"))
      model.setVoice(voice)
      let spoken = try XCTUnwrap(AgendaReader.read(day: start, defaults: defaults))
      XCTAssertEqual(spoken.rows, preview.rows)
      let savedReview = try XCTUnwrap(defaults.data(forKey: OwnerPreferences.reviewKey))
      defaults.removeObject(forKey: OwnerPreferences.reviewKey)
      XCTAssertNil(AgendaReader.read(day: start, defaults: defaults))
      defaults.set(savedReview, forKey: OwnerPreferences.reviewKey)
      XCTAssertNotNil(AgendaReader.read(day: start, defaults: defaults))
      XCTAssertEqual(copy.title, "Busy")
      XCTAssertNil(model.edit(copy))
      let target = try XCTUnwrap(model.edit(detail.original))
      let editor = OriginalEditor(event: target, store: store, closed: {})
      let delegate = editor.makeCoordinator()
      let controller = editor.makeController(delegate: delegate)
      XCTAssertTrue(controller.eventStore === store)
      let selected = try XCTUnwrap(controller.event)
      XCTAssertEqual(selected.eventIdentifier, originalID)
      XCTAssertEqual(selected.calendar.calendarIdentifier, home.calendarIdentifier)

      selected.title = "Museum print fitting moved indoors"
      try store.save(selected, span: .thisEvent, commit: true)
      let independentStore = EKEventStore()
      XCTAssertEqual(independentStore.event(withIdentifier: originalID)?.title, selected.title)
      XCTAssertEqual(independentStore.event(withIdentifier: copyID)?.title, "Busy")
      model.refresh()
      model.setCalendar(home.calendarIdentifier, included: false)
      XCTAssertNil(AgendaReader.read(day: start, defaults: defaults))
      let destinationDetail = try XCTUnwrap(model.groups.first { $0.id == copy.id })
      XCTAssertEqual(destinationDetail.original.title, "Busy")
      XCTAssertNil(model.edit(destinationDetail.original))
      model.setObservation(true)
      XCTAssertNil(model.edit(source))
      XCTAssertTrue(DeviceCalendar(defaults: defaults).observing)
    }
  }
#endif
