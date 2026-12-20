import CryptoKit
import Foundation

enum CalendarMode {
  case setup, device, sample

  static func launch(optedIn: Bool, allowed: Bool) -> CalendarMode {
    optedIn && allowed ? .device : .setup
  }

  func resuming(_ selected: Date, since previous: Date, now: Date, clock: Calendar) -> Date {
    guard self != .sample, clock.isDate(selected, inSameDayAs: previous),
      !clock.isDate(previous, inSameDayAs: now)
    else { return selected }
    return now
  }
}

struct MobileMarker: Equatable {
  let key: String
  let digest: String
  init?(note: String?) {
    guard let note else { return nil }
    let pieces = note.trimmingCharacters(in: .whitespacesAndNewlines).components(separatedBy: ":")
    guard pieces.count == 6,
      Array(pieces.prefix(4)) == ["urn", "synthesiswork", "calendar-sync", "v1"]
    else { return nil }
    let key = pieces[4]
    let parts = key.components(separatedBy: "-")
    func hex(_ text: String, _ size: Int) -> Bool {
      text.utf8.count == size
        && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
    guard parts.count == 3, parts[0] == "scs1", hex(parts[1], 24), hex(parts[2], 32),
      hex(pieces[5], 64)
    else { return nil }
    self.key = key
    self.digest = pieces[5]
  }

  static func fingerprint(_ fields: [String]) -> String {
    var hash = SHA256()
    for field in fields {
      let bytes = Data(field.utf8)
      var count = UInt64(bytes.count).bigEndian
      withUnsafeBytes(of: &count) { hash.update(data: Data($0)) }
      hash.update(data: bytes)
    }
    return hash.finalize().map { String(format: "%02x", $0) }.joined()
  }
  func identifies(_ uid: String) -> Bool {
    !uid.isEmpty && Self.fingerprint(["mobile-v1", key, uid]) == digest
  }
}

// Evidence and owner decisions are local. They never authorize a provider write.
enum EntryKind: String {
  case appointment, reservation, uncertain, legacy, damaged, agenda, confirmedCopy, localOnly,
    sampleCopy
  var canOwn: Bool { self == .appointment || self == .reservation || self == .localOnly }
  var review: Bool { self == .uncertain || self == .damaged || self == .legacy }
  var label: String {
    switch self {
    case .appointment: return "Original event"
    case .reservation: return "My reservation"
    case .uncertain: return "Needs review"
    case .legacy: return "Possible availability copy"
    case .damaged: return "Unverified link"
    case .agenda: return "Agenda output"
    case .confirmedCopy: return "Linked on this device"
    case .localOnly: return "Keep only here"
    case .sampleCopy: return "Invented availability copy"
    }
  }
}
enum Attendance: String {
  case none, accepted, tentative, declined, pending, organizer
  var attending: Bool { self == .accepted || self == .tentative || self == .organizer }
}

struct CalendarEntry: Identifiable, Equatable {
  var id: String
  let calendarID: String
  let calendar: String
  let externalID: String
  let title: String
  let start: Date
  let end: Date
  let allDay: Bool
  let marker: MobileMarker?
  let editable: Bool
  var kind: EntryKind = .appointment
  var attendance: Attendance = .none
  var organizer: String?
  var occurrence: String = ""
  var revision: String = ""
  var busy: Bool? = true
  var recurring = false
  var hasGuests = false
  var allowsLink = true
  var isMirror: Bool {
    marker != nil || kind == .confirmedCopy || kind == .sampleCopy || kind == .agenda
  }
  var canOwn: Bool { !isMirror && kind.canOwn }
  var suggestible: Bool {
    kind == .appointment && !isMirror && busy == true && attendance != .declined
      && TitleSuggestions.permitted(title)
  }
  var canEdit: Bool { canOwn && kind != .localOnly && editable && attendance != .declined }
  var version: String {
    MobileMarker.fingerprint([
      id, calendarID, externalID, title, occurrence,
      String(start.timeIntervalSince1970), String(end.timeIntervalSince1970), String(allDay),
      organizer ?? "", attendance.rawValue, revision, String(recurring), String(hasGuests),
      busy.map(String.init) ?? "?", marker?.key ?? "", marker?.digest ?? "",
    ])
  }
  var invitationKey: String? {
    guard canOwn, kind == .appointment, attendance.attending, hasGuests, !externalID.isEmpty,
      let organizer, !organizer.isEmpty, !recurring || !occurrence.isEmpty
    else { return nil }
    return MobileMarker.fingerprint([externalID, organizer, occurrence, String(recurring)])
  }
  func sameSlot(_ other: Self, clock: Calendar) -> Bool {
    guard allDay == other.allDay else { return false }
    if allDay {
      return clock.isDate(start, inSameDayAs: other.start)
        && clock.isDate(end, inSameDayAs: other.end)
    }
    return start == other.start && end == other.end
  }
}

enum CalendarEvidence {
  static func classify(
    title: String, note: String?, uid: String, invitation: Bool, guests: Bool,
    altered: Bool = false, url: String? = nil
  ) -> EntryKind {
    let raw = ((note ?? "") + "\n" + (url ?? "")).lowercased()
    if uid.lowercased().hasSuffix("@agenda.invalid") || raw.contains("x-synthesis-agenda:1") {
      return .agenda
    }
    // A legacy marker in visible notes can be copied or edited. Never let it hide a real event.
    if raw.contains("urn:synthesiswork:calendar-sync:") {
      return MobileMarker(note: note) == nil || guests || altered ? .damaged : .legacy
    }
    let foreign =
      raw.contains("event blocked with notion calendar")
      || raw.contains("source=blockedevent")
        && (raw.contains("notion.") || raw.contains("cron.com"))
      || raw.contains("event blocked with") && raw.contains("notion calendar")
      || raw.contains("blockedevent")
        && (raw.contains("calendar.notion.") || raw.contains("cron.com"))
    if foreign { return guests || altered ? .damaged : .legacy }
    if invitation { return .appointment }
    let name = title.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    if [
      "", "busy", "blocked", "hold", "reserved", "private", "private event", "unavailable",
      "family commitment", "focus time", "flexible", "ask if this time is needed", "may book over",
      "ask if needed — flexible", "family commitment — please ask before booking",
      "focus time — may book over", "flexible — ask if this time is needed",
      "no title", "occupé", "ocupado", "reservado", "belegt", "besetzt", "忙碌",
    ].contains(name)
      || [
        "busy ", "busy:", "blocked ", "[busy]", "🔒", "⛔", "hold ", "reserved ", "ask first — ",
        "may book over — ",
        "please ask before booking",
      ].contains(where: name.hasPrefix)
    {
      return .uncertain
    }
    return .appointment
  }
}

struct OwnerReview: Codable, Equatable {
  enum Action: String, Codable { case reservation, here, link }
  let action: Action
  let version: String
  let parent: String?
  let parentVersion: String?
  init(_ action: Action, entry: CalendarEntry, source: CalendarEntry? = nil) {
    self.action = action
    version = entry.version
    parent = source?.id
    parentVersion = source?.version
  }
  static func apply(_ reviews: [String: Self], entries: [CalendarEntry]) -> (
    [CalendarEntry], [String: String]
  ) {
    var links = [String: String]()
    let byID = Dictionary(grouping: entries, by: \.id)
    let items = entries.map { entry in
      var row = entry
      guard let choice = reviews[entry.id] else { return row }
      guard choice.version == entry.version, byID[entry.id]?.count == 1, row.kind != .agenda else {
        if row.kind != .agenda { row.kind = .damaged }
        return row
      }
      switch choice.action {
      case .reservation, .here:
        guard entry.marker == nil, entry.kind == .uncertain || entry.kind == .appointment else {
          return row
        }
        row.kind = choice.action == .reservation ? .reservation : .localOnly
      case .link:
        guard entry.allowsLink, let id = choice.parent, let candidates = byID[id],
          candidates.count == 1, let source = candidates.first,
          source.version == choice.parentVersion, source.calendarID != row.calendarID,
          reviews[id]?.action != .link, reviews[id]?.action != .here,
          source.start <= row.start, source.end >= row.end,
          source.canOwn
            || (reviews[id]?.action == .reservation && reviews[id]?.version == source.version
              && source.kind == .uncertain && source.marker == nil)
        else {
          row.kind = .damaged
          return row
        }
        row.kind = .confirmedCopy
        links[row.id] = source.id
      }
      return row
    }
    return (items, links)
  }
}

struct CalendarGroup: Identifiable {
  let original: CalendarEntry
  var copies: [CalendarEntry]
  var invitations: [CalendarEntry] = []
  var conflict = false
  var id: String { original.id }
  var needsReview: Bool {
    conflict || original.kind.review || original.kind == .confirmedCopy
      || original.marker != nil && original.kind != .sampleCopy
  }
}

enum CalendarIndex {
  // A local comparison of visible time, never an authorization to write.
  static func uncoveredMinutes(
    _ entry: CalendarEntry, on destination: String, in entries: [CalendarEntry]
  ) -> Int? {
    var cursor = entry.start
    var gap: TimeInterval = 0
    let overlaps = entries.filter {
      $0.calendarID == destination && $0.kind != .agenda && $0.attendance != .declined
        && $0.start < entry.end && $0.end > entry.start && $0.busy != false
    }.sorted { $0.start < $1.start }
    for other in overlaps {
      guard other.busy != nil else { return nil }
      gap += max(0, other.start.timeIntervalSince(cursor))
      cursor = max(cursor, other.end)
    }
    gap += max(0, entry.end.timeIntervalSince(cursor))
    return Int(ceil(gap / 60))
  }

  static func group(
    _ entries: [CalendarEntry], linked: [String: String] = [:], clock: Calendar = .current
  ) -> [CalendarGroup] {
    let byID = Dictionary(grouping: entries, by: \.id)
    let markerCounts = Dictionary(grouping: entries.compactMap { $0.marker?.key }, by: { $0 })
    let confirmed = linked.filter { pair in
      guard let copies = byID[pair.key], copies.count == 1, copies[0].allowsLink,
        let parents = byID[pair.value], parents.count == 1,
        linked[pair.value] == nil, parents[0].canOwn,
        parents[0].calendarID != copies[0].calendarID
      else { return false }
      let parent = parents[0]
      let copy = copies[0]
      return parent.start <= copy.start && copy.end <= parent.end && copy.start < copy.end
    }
    let sources = entries.filter { !$0.isMirror && confirmed[$0.id] == nil }
    let invitations = Dictionary(grouping: sources.filter { $0.invitationKey != nil }) {
      $0.invitationKey!
    }
    var groups = [CalendarGroup]()
    var indices = [String: Int]()
    for source in sources.sorted(by: { ($0.calendarID, $0.id) < ($1.calendarID, $1.id) }) {
      var conflict = byID[source.id]?.count != 1
      if let key = source.invitationKey, let same = invitations[key], same.count > 1 {
        let coherent =
          Set(same.map(\.calendarID)).count == same.count
          && same.allSatisfy {
            $0.title == source.title && $0.sameSlot(source, clock: clock) && byID[$0.id]?.count == 1
              && $0.busy == source.busy && $0.attendance == source.attendance
          }
        if coherent, let i = same.compactMap({ indices[$0.id] }).first {
          groups[i].invitations.append(source)
          indices[source.id] = i
          continue
        }
        if !coherent { conflict = true }
      }
      indices[source.id] = groups.count
      groups.append(CalendarGroup(original: source, copies: [], conflict: conflict))
    }
    for item in entries where item.isMirror || confirmed[item.id] != nil {
      if let id = confirmed[item.id], let i = indices[id] {
        groups[i].copies.append(item)
      } else if item.kind == .sampleCopy, let marker = item.marker,
        markerCounts[marker.key]?.count == 1, byID[item.id]?.count == 1
      {
        // The fixture is built in this process. EventKit never gets this authority.
        let matches = sources.filter { source in
          source.canOwn && source.calendarID != item.calendarID
            && item.sameSlot(source, clock: clock)
            && marker.identifies(source.externalID)
        }
        if matches.count == 1, let i = indices[matches[0].id] {
          groups[i].copies.append(item)
        } else {
          groups.append(CalendarGroup(original: item, copies: [], conflict: true))
        }
      } else {
        groups.append(CalendarGroup(original: item, copies: [], conflict: item.kind != .agenda))
      }
    }
    for index in groups.indices where groups[index].copies.count > 1 {
      let copies = groups[index].copies.sorted { $0.start < $1.start }
      var occupiedUntil = [String: Date]()
      for copy in copies {
        if let end = occupiedUntil[copy.calendarID], end > copy.start {
          groups[index].conflict = true
          break
        }
        occupiedUntil[copy.calendarID] = copy.end
      }
    }
    return groups.sorted {
      ($0.original.start, $0.original.end, $0.id) < ($1.original.start, $1.original.end, $1.id)
    }
  }
}
enum InventedCalendar {
  static let clock: Calendar = {
    var c = Calendar(identifier: .gregorian)
    c.timeZone = TimeZone(identifier: "America/New_York")!
    return c
  }()
  static func date(_ day: Int, _ hour: Int = 0, _ minute: Int = 0) -> Date {
    clock.date(from: DateComponents(year: 2027, month: 3, day: day, hour: hour, minute: minute))!
  }
  static func entries() -> [CalendarEntry] {
    func source(
      _ id: String, _ cal: String, _ title: String, _ start: Date, _ end: Date, allDay: Bool = false
    ) -> CalendarEntry {
      CalendarEntry(
        id: id, calendarID: cal, calendar: cal, externalID: id + "@example.invalid", title: title,
        start: start, end: end, allDay: allDay, marker: nil, editable: false)
    }
    let family = source(
      "band", "iCloud · Home", "School band instrument fitting", date(16, 9), date(16, 9, 45))
    let focus = source(
      "write", "Google · Studio", "Write the coast trail handbook", date(16, 10), date(16, 11, 30))
    func copy(_ item: CalendarEntry, _ label: String, _ cal: String) -> CalendarEntry {
      let key =
        "scs1-" + String(MobileMarker.fingerprint([cal]).prefix(24)) + "-"
        + String(MobileMarker.fingerprint([item.id]).prefix(32))
      let digest = MobileMarker.fingerprint(["mobile-v1", key, item.externalID])
      let marker = MobileMarker(note: "urn:synthesiswork:calendar-sync:v1:" + key + ":" + digest)!
      return CalendarEntry(
        id: key, calendarID: cal, calendar: cal, externalID: key, title: label, start: item.start,
        end: item.end, allDay: item.allDay, marker: marker, editable: false, kind: .sampleCopy)
    }
    var result = [
      family, focus,
      source("review", "Outlook · Work", "Catalogue review", date(16, 13, 30), date(16, 14)),
      source(
        "map", "Google · Studio", "Draw the gallery floor plan", date(16, 13, 45), date(16, 14, 15)),
      source("fair", "iCloud · Home", "Community print fair", date(15), date(16), allDay: true),
      source("press", "Google · Studio", "Press check at the studio", date(17, 10), date(17, 11)),
    ]
    for (item, title) in [
      (family, "Ask first — family commitment"),
      (focus, "May book over — focus time"),
    ] {
      result += [
        copy(item, title, "Outlook · Scheduling desk"),
        copy(item, "Busy", "Google · Shared planning"),
      ]
    }
    return result
  }
}
