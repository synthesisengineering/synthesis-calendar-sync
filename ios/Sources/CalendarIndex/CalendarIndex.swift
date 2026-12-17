import CryptoKit
import Foundation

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

struct CalendarEntry: Identifiable, Equatable {
  let id: String
  let calendarID: String
  let calendar: String
  let externalID: String
  let title: String
  let start: Date
  let end: Date
  let allDay: Bool
  let marker: MobileMarker?
  let editable: Bool
  // This marks an invented or verified device-side copy. A source may share a time or subject.
  var isMirror: Bool { marker != nil }

  func sameSlot(_ other: Self, clock: Calendar) -> Bool {
    guard allDay == other.allDay else { return false }
    if allDay {
      return clock.isDate(start, inSameDayAs: other.start)
        && clock.isDate(end, inSameDayAs: other.end)
    }
    return start == other.start && end == other.end
  }
}
struct CalendarGroup: Identifiable {
  let original: CalendarEntry
  var copies: [CalendarEntry]
  var id: String { original.id }
}
enum CalendarIndex {
  static func group(
    _ entries: [CalendarEntry], linked: [String: String] = [:], clock: Calendar = .current
  ) -> [CalendarGroup] {
    let byID = Dictionary(grouping: entries, by: \.id)
    let markerCounts = Dictionary(grouping: entries.compactMap { $0.marker?.key }, by: { $0 })
    let confirmed = linked.filter { pair in
      guard let copies = byID[pair.key], copies.count == 1,
        let parents = byID[pair.value], parents.count == 1,
        linked[pair.value] == nil, !parents[0].isMirror,
        parents[0].calendarID != copies[0].calendarID
      else { return false }
      let parent = parents[0], copy = copies[0]
      // A moved event can leave behind a stale manual association. Keep
      // both rows in view until a matching occurrence is visible again.
      return parent.start <= copy.start && copy.end <= parent.end && copy.start < copy.end
    }
    let sources = entries.filter { !$0.isMirror && confirmed[$0.id] == nil }
    var groups = sources.map { CalendarGroup(original: $0, copies: []) }
    let indices = Dictionary(
      sources.enumerated().map { ($0.element.id, $0.offset) },
      uniquingKeysWith: { first, _ in first })
    for item in entries where item.isMirror || confirmed[item.id] != nil {
      if let id = confirmed[item.id], let i = indices[id] {
        groups[i].copies.append(item)
      } else if let marker = item.marker, markerCounts[marker.key]?.count == 1,
        byID[item.id]?.count == 1 {
        let matches = sources.indices.filter { i in
          let source = sources[i]
          return source.calendarID != item.calendarID && item.sameSlot(source, clock: clock)
            && marker.identifies(source.externalID)
        }
        if matches.count == 1 {
          groups[matches[0]].copies.append(item)
        } else {
          groups.append(CalendarGroup(original: item, copies: []))
        }
      } else {
        groups.append(CalendarGroup(original: item, copies: []))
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
        end: item.end, allDay: item.allDay, marker: marker, editable: false)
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
