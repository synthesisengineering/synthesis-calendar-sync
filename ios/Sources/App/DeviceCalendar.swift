import EventKit
import EventKitUI
import SwiftUI

@MainActor final class DeviceCalendar: ObservableObject {
  enum Mode { case sample, device }
  @Published var mode: Mode = .sample
  @Published var entries: [CalendarEntry] = []
  @Published var date = InventedCalendar.date(16, 12)
  @Published var selected = Set<String>()
  @Published var available: [String: String] = [:]
  @Published var message: String?
  @Published var links: [String: String]
  @Published private(set) var observing: Bool
  let store = EKEventStore()
  private var originals: [String: EKEvent] = [:]
  private let defaults: UserDefaults
  init(defaults: UserDefaults = .standard) {
    self.defaults = defaults
    observing = !defaults.bool(forKey: "allow-original-edits")
    links = defaults.dictionary(forKey: "manual-event-links") as? [String: String] ?? [:]
    if defaults.bool(forKey: "use-device-calendars"),
      EKEventStore.authorizationStatus(for: .event) == .fullAccess
    {
      mode = .device
      date = Date()
    }
    refresh()
  }
  func setObservation(_ enabled: Bool) {
    observing = enabled
    defaults.set(!enabled, forKey: "allow-original-edits")
  }
  var clock: Calendar { mode == .sample ? InventedCalendar.clock : Calendar.autoupdatingCurrent }
  var groups: [CalendarGroup] {
    CalendarIndex.group(entries, linked: mode == .sample ? [:] : links, clock: clock).compactMap {
      group in
      if selected.contains(group.original.calendarID) { return group }
      let copies = group.copies.filter { selected.contains($0.calendarID) }
      guard let first = copies.first else { return nil }
      // Filtering to a receiving calendar shows the actual destination label.
      return CalendarGroup(original: first, copies: Array(copies.dropFirst()))
    }
  }
  private var preferenceKey: String { mode == .sample ? "sample-calendars" : "device-calendars" }
  func setCalendar(_ id: String, included: Bool) {
    if included { selected.insert(id) } else { selected.remove(id) }
    defaults.set(Array(selected), forKey: preferenceKey)
  }
  func connect() async {
    do {
      guard try await store.requestFullAccessToEvents() else {
        message = "You can enable Calendar access in Settings, or explore the sample."
        return
      }
      mode = .device
      date = Date()
      defaults.set(true, forKey: "use-device-calendars")
      refresh()
    } catch { message = error.localizedDescription }
  }
  func sample() {
    mode = .sample
    date = InventedCalendar.date(16, 12)
    defaults.set(false, forKey: "use-device-calendars")
    refresh()
  }
  func refresh() {
    if mode == .sample {
      entries = InventedCalendar.entries()
      available = Dictionary(
        entries.map { ($0.calendarID, $0.calendar) }, uniquingKeysWith: { a, _ in a })
      originals = [:]
    } else {
      guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else {
        entries = []
        originals = [:]
        available = [:]
        selected = []
        message = "Calendar access is off. You can enable it in Settings."
        return
      }
      guard let week = clock.dateInterval(of: .weekOfYear, for: date) else { return }
      let end = clock.date(byAdding: .day, value: 7, to: week.end) ?? week.end
      let calendars = store.calendars(for: .event)
      available = Dictionary(
        calendars.map { ($0.calendarIdentifier, $0.source.title + " · " + $0.title) },
        uniquingKeysWith: { a, _ in a })
      let events = store.events(
        matching: store.predicateForEvents(withStart: week.start, end: end, calendars: calendars))
      var found: [String: EKEvent] = [:]
      var rows: [CalendarEntry] = []
      for event in events {
        guard event.status != .canceled, let start = event.startDate, let finish = event.endDate
        else { continue }
        let cid = event.calendar.calendarIdentifier
        let occurrence = event.occurrenceDate ?? (event.hasRecurrenceRules ? event.startDate : nil)
        let anchor = occurrence.map { String($0.timeIntervalSince1970) } ?? ""
        let localID = MobileMarker.fingerprint([
          cid, event.eventIdentifier ?? event.calendarItemIdentifier, anchor,
        ])
        if found[localID] != nil { continue }
        found[localID] = event
        let mark = MobileMarker(note: event.notes)
        rows.append(
          CalendarEntry(
            id: localID, calendarID: cid, calendar: available[cid] ?? event.calendar.title,
            externalID: event.calendarItemExternalIdentifier ?? "",
            title: event.title?.isEmpty == false ? event.title : "Busy",
            start: start, end: finish, allDay: event.isAllDay, marker: mark,
            editable: mark == nil && event.calendar.allowsContentModifications))
      }
      originals = found
      entries = rows
    }
    selected = Set(defaults.stringArray(forKey: preferenceKey) ?? Array(available.keys))
      .intersection(available.keys)
  }
  func link(_ copy: CalendarEntry, to original: CalendarEntry) {
    guard mode == .device, copy.id != original.id, original.marker == nil,
      links[original.id] == nil, copy.calendarID != original.calendarID,
      !links.values.contains(copy.id)
    else { return }
    links[copy.id] = original.id
    defaults.set(links, forKey: "manual-event-links")
  }
  func unlink(_ copy: CalendarEntry) {
    links.removeValue(forKey: copy.id)
    defaults.set(links, forKey: "manual-event-links")
  }
  func edit(_ row: CalendarEntry) -> EKEvent? {
    guard !observing, mode == .device, EKEventStore.authorizationStatus(for: .event) == .fullAccess,
      row.editable, !row.isMirror, links[row.id] == nil,
      let event = originals[row.id], event.calendar.allowsContentModifications
    else { return nil }
    return event
  }
}

struct OriginalEditor: UIViewControllerRepresentable {
  let event: EKEvent
  let store: EKEventStore
  let closed: () -> Void
  final class Coordinator: NSObject, EKEventEditViewDelegate {
    var closed: () -> Void
    init(_ closed: @escaping () -> Void) { self.closed = closed }
    func eventEditViewController(
      _ controller: EKEventEditViewController, didCompleteWith action: EKEventEditViewAction
    ) { closed() }
  }
  func makeCoordinator() -> Coordinator { Coordinator(closed) }
  func makeUIViewController(context: Context) -> EKEventEditViewController {
    makeController(delegate: context.coordinator)
  }
  func makeController(delegate: Coordinator) -> EKEventEditViewController {
    let controller = EKEventEditViewController()
    controller.eventStore = store
    controller.event = event
    controller.editViewDelegate = delegate
    return controller
  }
  func updateUIViewController(_ uiViewController: EKEventEditViewController, context: Context) {}
}
