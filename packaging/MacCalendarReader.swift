// EventKit reader. No provider credentials, network client or mutation API.
import CryptoKit
import EventKit
import Foundation

private typealias Record = [String: Any]

private func key(_ text: String) -> String {
    SHA256.hash(data: Data(text.utf8)).prefix(16).map { String(format: "%02x", $0) }.joined()
}

private func reply(_ record: Record, status: Int32 = 0) -> Never {
    guard let data = try? JSONSerialization.data(withJSONObject: record, options: [.sortedKeys]) else { exit(1) }
    FileHandle.standardOutput.write(data)
    exit(status)
}

private func refuse(_ reason: String) -> Never { reply(["error": reason], status: 1) }

private struct Slot: Hashable {
    let start: Date
    let end: Date
    let allDay: Bool
}

private struct Entry {
    let calendar: String
    let slot: Slot
    let busy: Bool
    let uid: String
    let fields: Record
    var marker: MobileMarker? = nil
    var local: LocalRow? = nil
}

// Each distinct interval is counted once, even when several calendars carry it.
// Split and overlapping blocks can together cover one appointment.
private func coverage(_ entries: [Entry], keys: [String]) -> Record {
    let busy = entries.filter(\.busy)
    let windows = Dictionary(grouping: busy, by: \.slot)
    var rows: [Record] = []
    for id in keys {
        let own = busy.filter { $0.calendar == id }.map(\.slot).sorted { $0.start < $1.start }
        var merged: [(Date, Date)] = []
        for interval in own {
            if let last = merged.last, last.1 >= interval.start {
                merged[merged.count - 1].1 = max(last.1, interval.end)
            } else {
                merged.append((interval.start, interval.end))
            }
        }
        var covered = 0, partial = 0, missing = 0, index = 0
        for (slot, events) in windows.sorted(by: { $0.key.start < $1.key.start }) {
            guard events.contains(where: { $0.calendar != id }) else { continue }
            while index < merged.count && merged[index].1 <= slot.start { index += 1 }
            if index == merged.count || merged[index].0 >= slot.end { missing += 1 }
            else if merged[index].0 <= slot.start && merged[index].1 >= slot.end { covered += 1 }
            else { partial += 1 }
        }
        rows.append(["key": id, "busy": own.count, "covered": covered, "partial": partial, "missing": missing])
    }
    let sameTime = windows.values.filter { Set($0.map(\.calendar)).count > 1 }
    let uncertain = sameTime.filter { group in
        group.contains { $0.uid.isEmpty } || Set(group.map(\.uid)).count > 1
    }
    return ["read_only": true, "events": entries.count, "busy_intervals": windows.count,
            "matching_times": sameTime.count, "unconfirmed_matches": uncertain.count,
            "coverage": rows]
}

// Only equal external identity, occurrence, availability and one item per calendar
// support collapsing a shared meeting. Time alone never identifies a mirror.
private func sharedMeetings(_ entries: [Entry]) -> [Record] {
    var result: [Record] = []
    let groups = Dictionary(grouping: entries) { item in
        item.uid.isEmpty || item.marker != nil ? "item:" + (item.fields["id"] as? String ?? UUID().uuidString)
            : "uid:\(item.uid):\(item.slot.start.timeIntervalSince1970):\(item.slot.end.timeIntervalSince1970):\(item.slot.allDay):\(item.busy)"
    }
    for group in groups.values {
        if group.count == 1 || Set(group.map(\.calendar)).count != group.count {
            result.append(contentsOf: group.map(\.fields))
        } else {
            let sorted = group.sorted { $0.calendar < $1.calendar }
            var first = sorted[0].fields
            var copies = [Record]()
            for (i, entry) in sorted.enumerated() {
                var fields = entry.fields
                let linked = fields.removeValue(forKey: "copies") as? [Record] ?? []
                if i > 0 { copies.append(fields) }
                copies += linked
            }
            first["copies"] = copies
            result.append(first)
        }
    }
    return result.sorted {
        let l = ($0["start"] as? String ?? "", $0["id"] as? String ?? "")
        let r = ($1["start"] as? String ?? "", $1["id"] as? String ?? "")
        return l < r
    }
}

private func agenda(_ entries: [Entry], linked: [String:String] = [:]) -> [Record] {
    var lookup = [String:Entry]()
    var items = [CalendarEntry]()
    for entry in entries {
        guard let id = entry.fields["id"] as? String, lookup[id] == nil
        else { return entries.map(\.fields) }
        lookup[id] = entry
        items.append(CalendarEntry(id:id, calendarID:entry.calendar, calendar:entry.calendar,
            externalID:entry.busy ? entry.uid : "", title:entry.fields["title"] as? String ?? "",
            start:entry.slot.start, end:entry.slot.end, allDay:entry.slot.allDay,
            marker:entry.marker, editable:false))
    }
    var projected = [Entry]()
    for group in CalendarIndex.group(items, linked:linked) {
        guard let row = lookup[group.original.id] else { return entries.map(\.fields) }
        var fields = row.fields
        if !group.copies.isEmpty {
            fields["copies"] = group.copies.compactMap { lookup[$0.id]?.fields }
        }
        if row.marker != nil { fields["standalone_copy"] = true }
        projected.append(Entry(calendar:row.calendar, slot:row.slot, busy:row.busy, uid:row.uid,
            fields:fields, marker:row.marker))
    }
    return sharedMeetings(projected)
}

private func check() -> Never {
    func sample(_ name: String, _ start: Int, _ end: Int, _ uid: String = "", _ busy: Bool = true) -> Entry {
        Entry(calendar: name, slot: Slot(start: Date(timeIntervalSince1970: Double(start)),
            end: Date(timeIntervalSince1970: Double(end)), allDay: false),
            busy: busy, uid: uid, fields: ["id": name + String(start), "title": "Private example"])
    }
    let data = [sample("a", 1, 5), sample("b", 1, 3), sample("b", 3, 5),
                sample("a", 6, 9), sample("b", 7, 11), sample("a", 12, 14),
                sample("b", 12, 14, "", false), sample("a", 16, 19, "shared"), sample("b", 16, 19, "shared"),
                sample("a", 21, 30), sample("b", 21, 30)]
    let report = coverage(data, keys: ["a", "b"])
    let rows = report["coverage"] as? [Record]
    guard rows?[1]["covered"] as? Int == 3, rows?[1]["partial"] as? Int == 1,
          rows?[1]["missing"] as? Int == 1, report["unconfirmed_matches"] as? Int == 1,
          agenda(data).count == 10, report["items"] == nil,
          !String(describing: report).contains("Private example") else { exit(1) }
    let examples = InventedCalendar.entries().map { row in
        Entry(calendar:row.calendarID, slot:Slot(start:row.start,end:row.end,allDay:row.allDay),
              busy:true, uid:row.externalID, fields:["id":row.id, "title":row.title], marker:row.marker)
    }
    let visible = agenda(examples)
    let family = visible.first { $0["id"] as? String == "band" }
    guard LocalBlockLinks.check(), visible.count == 6,
          (family?["copies"] as? [Record])?.count == 2,
          agenda(data, linked:["b21":"a21"]).count == 9 else { exit(1) }
    reply(["self_check": true])
}

@main
private struct Reader {
    static func main() async {
        let args = Array(CommandLine.arguments.dropFirst())
        if args == ["self-check"] { check() }
        let listing = args == ["list"]
        let matchLocal = args.first == "linked-agenda"
        let showAgenda = args.first == "agenda" || matchLocal
        let day = DateFormatter()
        day.locale = Locale(identifier: "en_US_POSIX")
        day.calendar = Calendar(identifier: .gregorian)
        day.timeZone = TimeZone.current
        day.dateFormat = "yyyy-MM-dd"
        let keys = Array(args.dropFirst(3))
        guard listing || ((showAgenda || args.first == "compare") && !keys.isEmpty &&
            keys.count == Set(keys).count && (1...93).contains(Int(args[2]) ?? 0) &&
            day.date(from: args[1]).map({ day.string(from: $0) == args[1] }) == true) else {
            refuse("Choose a date range and distinct calendar keys.")
        }
        let store = EKEventStore()
        let granted: Bool
        if #available(macOS 14.0, *) {
            granted = (try? await store.requestFullAccessToEvents()) == true
        } else {
            granted = (try? await store.requestAccess(to: .event)) == true
        }
        guard granted else { refuse("To compare calendars, allow Calendar access in System Settings → Privacy & Security → Calendars.") }
        var calendars = [String: EKCalendar]()
        for cal in store.calendars(for: .event) {
            let id = key(cal.source.sourceIdentifier + "\u{0}" + cal.calendarIdentifier)
            guard calendars.updateValue(cal, forKey: id) == nil else { refuse("Calendar identity is ambiguous.") }
        }
        if listing {
            let rows: [Record] = calendars.map { id, cal in
                ["key": id, "account": cal.source.title, "name": cal.title]
            }.sorted { ($0["key"] as? String ?? "") < ($1["key"] as? String ?? "") }
            reply(["read_only": true, "calendars": rows])
        }
        let selected = keys.compactMap { calendars[$0] }
        guard selected.count == keys.count, !selected.isEmpty, let start = day.date(from: args[1]),
              let days = Int(args[2]), let end = day.calendar.date(byAdding: .day, value: days, to: start) else {
            refuse("A selected calendar is unavailable. Refresh the list and check your selection.")
        }
        let predicate = store.predicateForEvents(withStart: start, end: end, calendars: selected)
        let stamp = ISO8601DateFormatter()
        let occurrence = DateFormatter()
        occurrence.locale = Locale(identifier: "en_US_POSIX")
        occurrence.timeZone = TimeZone(secondsFromGMT: 0)
        occurrence.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        var entries = [Entry]()
        for event in store.events(matching: predicate) {
            guard let cal = event.calendar else { refuse("An event has no calendar.") }
            let id = key(cal.source.sourceIdentifier + "\u{0}" + cal.calendarIdentifier)
            guard keys.contains(id) else { refuse("Calendar selection changed. Refresh and try again.") }
            guard event.status != .canceled, event.attendees?.contains(where: {
                $0.isCurrentUser && $0.participantStatus == .declined
            }) != true, let a = event.startDate, let b = event.endDate, b > a, b > start, a < end else { continue }
            let allDay = event.isAllDay
            let uid = event.calendarItemExternalIdentifier ?? ""
            var fields = Record()
            if showAgenda {
                fields = ["id": key(id + "\u{0}" + event.calendarItemIdentifier + "\u{0}" + stamp.string(from: a)),
                          "endpoint": id, "calendar": "\(cal.source.title) / \(cal.title)",
                          "start": allDay ? day.string(from: a) : stamp.string(from: a),
                          "end": allDay ? day.string(from: b) : stamp.string(from: b),
                          "title": event.title ?? "Busy", "all_day": allDay, "editable": false]
            }
            let busy = event.availability != .free
            let marker = showAgenda && busy ? MobileMarker(note:event.notes) : nil
            var local: LocalRow?
            if matchLocal, let rowID = fields["id"] as? String {
                let recurring = event.hasRecurrenceRules || event.isDetached
                let plain = event.title == "Busy" && busy && !recurring && !event.hasAttendees
                    && event.url == nil && (event.notes ?? "").isEmpty && (event.location ?? "").isEmpty
                let anchor = event.occurrenceDate ?? a
                let suffix = recurring ? "_" + (allDay ? day.string(from:anchor).replacingOccurrences(of:"-",with:"") : occurrence.string(from:anchor)) : ""
                local = LocalRow(id:rowID, calendar:id, primary:cal.title.lowercased(), uid:uid,
                    local:event.calendarItemIdentifier, start:Int64(a.timeIntervalSince1970),
                    end:Int64(b.timeIntervalSince1970), day:allDay, plain:plain,
                    original:busy && !plain && marker == nil, suffix:suffix)
            }
            entries.append(Entry(calendar: id, slot: Slot(start: a, end: b, allDay: allDay),
                                 busy: busy, uid: uid, fields: fields, marker:marker, local:local))
        }
        var report = coverage(entries, keys: keys)
        report["days"] = days
        if showAgenda {
            let receipts = matchLocal ? LocalBlockLinks(entries.compactMap(\.local)) : LocalBlockLinks()
            let items = agenda(entries, linked:receipts.links)
            report["items"] = items
            report["linked_blocks"] = entries.count - items.count
            report["missing_receipts"] = receipts.unavailable
        }
        reply(report)
    }
}
