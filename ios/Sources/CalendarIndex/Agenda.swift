import Foundation

/// Allowed output is finite. Event text is never an input to a spoken label.
enum AgendaLabel: String, Codable, CaseIterable, Identifiable {
  case exclude = "Exclude"
  case neutral = "Appointment"
  case personal = "Personal appointment"
  case focus = "Focus time"
  case reserved = "Reserved"
  case meeting = "Meeting"
  case project = "Project meeting"
  var id: String { rawValue }
}

struct AgendaPolicy: Codable, Equatable {
  // CalendarID -> approval. A calendar that reconnects under a different source must be reviewed.
  struct Approval: Codable, Equatable {
    let scope: String
    let label: AgendaLabel
  }
  struct Override: Codable, Equatable {
    let calendarID: String
    let version: String
    let label: AgendaLabel
  }
  private(set) var choices: [String: Approval] = [:]
  private(set) var overrides: [String: Override] = [:]
  mutating func choose(_ entry: CalendarEntry, label: AgendaLabel?) {
    guard choices[entry.calendarID] != nil, entry.canOwn else { return }
    overrides[entry.id] = label.map {
      Override(calendarID: entry.calendarID, version: entry.version, label: $0)
    }
  }
  func label(_ entry: CalendarEntry) -> AgendaLabel? {
    guard let source = choices[entry.calendarID] else { return nil }
    guard let change = overrides[entry.id] else { return source.label }
    guard change.calendarID == entry.calendarID, change.version == entry.version else { return nil }
    return change.label
  }
  var enabled: Bool { !choices.isEmpty }
  mutating func allow(_ id: String, scope: String, label: AgendaLabel) {
    if label == .exclude || id.isEmpty || scope.isEmpty {
      choices.removeValue(forKey: id)
      overrides = overrides.filter { $0.value.calendarID != id }
    } else {
      choices[id] = Approval(scope: scope, label: label)
    }
  }
  func permits(_ available: [String: String], outputs: Set<String>) -> Bool {
    enabled && choices.count <= 128
      && choices.allSatisfy { id, approval in
        !outputs.contains(id) && !id.isEmpty && !approval.scope.isEmpty
          && available[id] == approval.scope && approval.label != .exclude
      }
  }
}

struct AgendaItem: Equatable {
  let start: Date
  let end: Date
  let allDay: Bool
  let label: AgendaLabel
}

/// A bounded snapshot of the selected sources, never a claim that the device is
/// current with a remote server or that a missing commitment leaves time free.
struct AgendaReport: Equatable {
  let rows: [AgendaItem]
  let unresolved: Int
  let checked: Date
  let day: Date

  static func requestedDay(_ day: Date, now: Date, clock: Calendar) -> DateInterval? {
    let today = clock.startOfDay(for: now)
    guard let left = clock.date(byAdding: .day, value: -1, to: today),
      let right = clock.date(byAdding: .day, value: 30, to: today),
      left <= day && day < right
    else { return nil }
    return clock.dateInterval(of: .day, for: day)
  }

  static func make(
    entries: [CalendarEntry], links: [String: String], policy: AgendaPolicy,
    scopes: [String: String], outputs: Set<String>, day: Date, checked: Date,
    now: Date, complete: Bool, clock: Calendar
  ) -> AgendaReport? {
    guard complete, policy.permits(scopes, outputs: outputs),
      (0...30).contains(now.timeIntervalSince(checked)),
      let bounds = requestedDay(day, now: now, clock: clock)
    else { return nil }
    let selected = entries.filter {
      policy.choices[$0.calendarID] != nil && $0.end > bounds.start && $0.start < bounds.end
        && $0.kind != .agenda
    }
    guard selected.count <= 2000, selected.allSatisfy({ $0.start < $0.end }),
      Set(selected.map(\.id)).count == selected.count
    else { return nil }
    var rows = [AgendaItem]()
    var unresolved = 0
    for group in CalendarIndex.group(selected, linked: links, clock: clock) {
      let item = group.original
      guard item.attendance != .declined && item.kind != .localOnly else { continue }
      guard item.attendance != .pending else {
        unresolved += 1
        continue
      }
      guard !group.needsReview, item.canOwn, item.busy != nil else {
        unresolved += 1
        continue
      }
      guard item.busy == true else { continue }
      let parents = [item] + group.invitations
      let approved = parents.compactMap { policy.label($0) }
      guard approved.count == parents.count else {
        unresolved += 1
        continue
      }
      let labels = Set(approved)
      guard !labels.contains(.exclude) else { continue }
      let label = labels.count == 1 ? labels.first ?? .neutral : AgendaLabel.neutral
      rows.append(AgendaItem(start: item.start, end: item.end, allDay: item.allDay, label: label))
    }
    return AgendaReport(rows: rows, unresolved: unresolved, checked: checked, day: bounds.start)
  }

  func summary(clock: Calendar, limit: Int = 24) -> String {
    let time = DateFormatter()
    time.timeZone = clock.timeZone
    time.calendar = clock
    time.timeStyle = .short
    let dayFormat = DateFormatter()
    dayFormat.timeZone = clock.timeZone
    dayFormat.calendar = clock
    dayFormat.dateStyle = .medium
    let dayText = dayFormat.string(from: day)
    var output = ["Selected calendars on this device for \(dayText)."]
    if rows.isEmpty { output.append("No verified entries to read. Other events may exist.") }
    let visible = rows.prefix(max(0, limit))
    for row in visible {
      if row.allDay {
        output.append("All day, \(row.label.rawValue).")
      } else {
        let from = row.start < day ? "In progress at midnight" : time.string(from: row.start)
        let to =
          clock.isDate(row.end, inSameDayAs: day)
          ? time.string(from: row.end)
          : "\(dayFormat.string(from: row.end)) at \(time.string(from: row.end))"
        output.append("\(from) to \(to), \(row.label.rawValue).")
      }
    }
    if rows.count > visible.count { output.append("\(rows.count - visible.count) more entries.") }
    if unresolved > 0 { output.append("\(unresolved) items omitted for review.") }
    return output.joined(separator: " ")
  }
}

/// A worked day with an independent reservation, a partial mirror and a genuine
/// overlap. No EventKit objects, stored approvals or device preferences.
struct TuesdayExample {
  let day = InventedCalendar.date(16, 8)
  let clock = InventedCalendar.clock
  let scopes = ["Personal": "p", "Advisory": "a", "Work": "w"]
  let originals: [CalendarEntry]
  let copies: [CalendarEntry]
  let rows: [CalendarEntry]
  let links: [String: String]
  let policy: AgendaPolicy

  init(confirmHold: Bool = true, includeAdvisory: Bool = true) {
    func row(
      _ id: String, _ calendar: String, _ name: String, _ minute: Int, _ duration: Int,
      kind: EntryKind = .appointment
    ) -> CalendarEntry {
      let start = InventedCalendar.date(16).addingTimeInterval(Double(minute * 60))
      return CalendarEntry(
        id: id, calendarID: calendar, calendar: calendar,
        externalID: id + "@example.invalid", title: name, start: start,
        end: start.addingTimeInterval(Double(duration * 60)), allDay: false, marker: nil,
        editable: true, kind: kind)
    }
    let family = row("a", "Personal", "Family appointment", 540, 30)
    let focus = row("b", "Work", "Deep work", 600, 60)
    let hold = row("c", "Work", "Hold", 660, 30, kind: .uncertain)
    let board = row("d", "Advisory", "Board call", 780, 60)
    let project = row("e", "Personal", "Project meeting", 810, 30)
    originals = [family, focus, hold, board, project]
    copies = [
      row("f", "Work", "Busy", 540, 30, kind: .uncertain),
      row("g", "Advisory", "Busy", 540, 30, kind: .uncertain),
      row("h", "Personal", "Busy", 600, 60, kind: .uncertain),
      row("i", "Advisory", "Busy", 600, 60, kind: .uncertain),
      row("j", "Work", "Busy", 780, 60, kind: .uncertain),
      row("k", "Personal", "Busy", 780, 30, kind: .uncertain),
    ]
    var reviews: [String: OwnerReview] = [:]
    if confirmHold { reviews[hold.id] = OwnerReview(.reservation, entry: hold) }
    for (child, parent) in zip(copies, [family, family, focus, focus, board, board]) {
      reviews[child.id] = OwnerReview(.link, entry: child, source: parent)
    }
    (rows, links) = OwnerReview.apply(reviews, entries: originals + copies)
    var allowed = AgendaPolicy()
    for (id, scope) in scopes where includeAdvisory || id != "Advisory" {
      allowed.allow(id, scope: scope, label: .neutral)
    }
    allowed.choose(family, label: .personal)
    allowed.choose(focus, label: .focus)
    allowed.choose(rows[2], label: .reserved)
    allowed.choose(project, label: .project)
    policy = allowed
  }
  var groups: [CalendarGroup] { CalendarIndex.group(rows, linked: links, clock: clock) }
  var report: AgendaReport? {
    AgendaReport.make(
      entries: rows, links: links, policy: policy, scopes: scopes, outputs: [],
      day: day, checked: day, now: day, complete: true, clock: clock)
  }
}
