import EventKit
import Foundation

// Readers for the foreground app and the authenticated action share one
// converter. Neither reader fetches event bodies from an unselected calendar.
struct DeviceRows {
  var entries = [CalendarEntry]()
  var items = [String: EKEvent]()
  var invalid = 0

  static func scope(_ calendar: EKCalendar) -> String {
    guard let source = calendar.source, !source.sourceIdentifier.isEmpty else { return "" }
    return MobileMarker.fingerprint([
      "voice-source-v1", source.sourceIdentifier, calendar.calendarIdentifier,
    ])
  }

  static func response(_ event: EKEvent) -> Attendance {
    if let attendee = event.attendees?.first(where: { $0.isCurrentUser }) {
      switch attendee.participantStatus {
      case .accepted: return .accepted
      case .declined: return .declined
      case .tentative: return .tentative
      default: return .pending
      }
    }
    if event.organizer?.isCurrentUser == true, event.hasAttendees { return .organizer }
    return .none
  }

  static func entry(_ event: EKEvent, output: Bool = false) -> CalendarEntry? {
    let identity = event.eventIdentifier ?? event.calendarItemIdentifier
    guard event.status != .canceled, let start = event.startDate, let finish = event.endDate,
      let calendar = event.calendar, let source = calendar.source,
      !calendar.calendarIdentifier.isEmpty, !identity.isEmpty, finish > start
    else { return nil }
    let calendarID = calendar.calendarIdentifier
    let recurring = event.isDetached || event.hasRecurrenceRules
    let anchor =
      (event.occurrenceDate ?? (recurring ? start : nil)).map { String($0.timeIntervalSince1970) }
      ?? ""
    let localID = MobileMarker.fingerprint([calendarID, identity, anchor])
    let note = event.notes
    let mark = MobileMarker(note: note)
    let externalID = event.calendarItemExternalIdentifier ?? ""
    let title = event.title ?? ""
    let attendance = response(event)
    let organizer = event.organizer?.url.absoluteString
    let guests = event.hasAttendees
    let altered = event.hasAlarms || event.url != nil || !(event.location ?? "").isEmpty
    let kind: EntryKind =
      output
      ? .agenda
      : CalendarEvidence.classify(
        title: title, note: note, uid: externalID,
        invitation: attendance.attending && organizer != nil,
        guests: guests, altered: altered, url: event.url?.absoluteString)
    // Bind each manual decision to the observed occurrence and its content, even
    // when a provider omits a modification date or leaves its local ID unchanged.
    let changes = [
      event.lastModifiedDate.map { String($0.timeIntervalSince1970) } ?? "",
      note ?? "", event.url?.absoluteString ?? "", event.location ?? "",
      String(event.availability.rawValue), String(event.status.rawValue),
      String(event.hasAlarms), String(guests), scope(calendar),
    ]
    let revision = MobileMarker.fingerprint(changes)
    let busy: Bool? = event.availability == .notSupported ? nil : event.availability != .free
    return CalendarEntry(
      id: localID, calendarID: calendarID,
      calendar: source.title + " · " + calendar.title, externalID: externalID,
      title: title.isEmpty ? "Untitled event" : title, start: start, end: finish,
      allDay: event.isAllDay,
      marker: mark, editable: calendar.allowsContentModifications && kind != .agenda,
      kind: kind, attendance: attendance, organizer: organizer, occurrence: anchor,
      revision: revision, busy: busy, recurring: recurring, hasGuests: guests,
      allowsLink: !guests && !attendance.attending && kind != .agenda)
  }

  static func read(
    _ store: EKEventStore, calendars: [EKCalendar], range: DateInterval,
    outputs: Set<String> = []
  ) -> DeviceRows {
    var result = DeviceRows()
    guard !calendars.isEmpty else { return result }
    let selected = Set(calendars.map(\.calendarIdentifier))
    let predicate = store.predicateForEvents(
      withStart: range.start, end: range.end, calendars: calendars)
    var ids = Set<String>()
    for event in store.events(matching: predicate) where event.status != .canceled {
      guard let id = event.calendar?.calendarIdentifier, selected.contains(id),
        var row = entry(event, output: outputs.contains(id))
      else {
        result.invalid += 1
        continue
      }
      guard ids.insert(row.id).inserted else {
        // Do not drop either record or offer edits under a colliding identifier.
        result.invalid += 1
        if let index = result.entries.firstIndex(where: { $0.id == row.id }) {
          result.entries[index].kind = .damaged
        }
        result.items.removeValue(forKey: row.id)
        row.id = MobileMarker.fingerprint([row.id, String(result.invalid)])
        row.kind = .damaged
        result.entries.append(row)
        continue
      }
      result.items[row.id] = event
      result.entries.append(row)
    }
    return result
  }
}

enum OwnerPreferences {
  static let reviewKey = "reviewed-occurrences-v1"
  static let outputKey = "agenda-outputs-v1"
  static let voiceKey = "spoken-agenda-v1"
  static func reviews(in defaults: UserDefaults) -> [String: OwnerReview] {
    guard let data = defaults.data(forKey: reviewKey) else { return [:] }
    return (try? JSONDecoder().decode([String: OwnerReview].self, from: data)) ?? [:]
  }
  // A partial restore must not turn "Keep only here" back into a spoken event.
  // Bind approval to the exact local review state and output exclusions.
  struct VoiceApproval: Codable {
    let policy: AgendaPolicy
    let evidence: String
  }

  static func evidence(in defaults: UserDefaults) -> String? {
    var fields = ["voice-approval-v1"]
    if defaults.object(forKey: reviewKey) != nil {
      guard let data = defaults.data(forKey: reviewKey),
        (try? JSONDecoder().decode([String: OwnerReview].self, from: data)) != nil
      else { return nil }
      fields.append(data.base64EncodedString())
    } else {
      fields.append("")
    }
    if defaults.object(forKey: outputKey) != nil {
      guard let selected = defaults.stringArray(forKey: outputKey) else { return nil }
      fields.append(MobileMarker.fingerprint(selected.sorted()))
    } else {
      fields.append("")
    }
    if defaults.object(forKey: "manual-event-links") != nil {
      guard let links = defaults.dictionary(forKey: "manual-event-links") as? [String: String]
      else { return nil }
      fields.append(MobileMarker.fingerprint(links.keys.sorted()))
    }
    return MobileMarker.fingerprint(fields)
  }
  static func voice(in defaults: UserDefaults) -> AgendaPolicy {
    guard let data = defaults.data(forKey: voiceKey),
      let approval = try? JSONDecoder().decode(VoiceApproval.self, from: data),
      approval.evidence == evidence(in: defaults)
    else { return AgendaPolicy() }
    return approval.policy
  }
  static func outputs(in defaults: UserDefaults) -> Set<String> {
    Set(defaults.stringArray(forKey: outputKey) ?? [])
  }
  static func choices(
    _ reviews: [String: OwnerReview], defaults: UserDefaults,
    entries: [CalendarEntry]
  ) -> ([CalendarEntry], [String: String]) {
    let prior = defaults.dictionary(forKey: "manual-event-links") as? [String: String] ?? [:]
    let current = entries.map { entry in
      var item = entry
      if prior[entry.id] != nil && reviews[entry.id] == nil && item.kind != .agenda {
        item.kind = .legacy
      }
      return item
    }
    return OwnerReview.apply(reviews, entries: current)
  }
}
