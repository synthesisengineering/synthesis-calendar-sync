// EventKit reader. The separate Store edition can also open its confirmed editor.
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
    var kind: EntryKind = .appointment
    var organizer: String? = nil
    var attendance: Attendance = .none
    var occurrence: String = ""
    var recurring: Bool = false
    var hasGuests: Bool = false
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

// The same invitation and receipt checks apply on the Mac and phone.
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
            marker:entry.marker, editable:false, kind:entry.kind, attendance:entry.attendance,
            organizer:entry.organizer, occurrence:entry.occurrence, busy:entry.busy,
            recurring:entry.recurring, hasGuests:entry.hasGuests, allowsLink:entry.marker == nil && !entry.hasGuests))
    }
    let projected = CalendarIndex.group(items, linked: linked).compactMap { group -> Record? in
        guard let entry = lookup[group.original.id] else { return nil }
        var fields = entry.fields
        fields["copies"] = group.copies.compactMap { lookup[$0.id]?.fields }
        fields["invitations"] = group.invitations.compactMap { lookup[$0.id]?.fields }
        fields["standalone_copy"] = group.original.isMirror
        if group.needsReview { fields["review"] = "Unverified availability or invitation" }
        return fields
    }
    return projected.sorted {
        let l = ($0["start"] as? String ?? "", $0["id"] as? String ?? "")
        let r = ($1["start"] as? String ?? "", $1["id"] as? String ?? "")
        return l < r
    }
}

private func check() -> Never {
    func sample(_ name: String, _ start: Int, _ end: Int, _ uid: String = "", _ busy: Bool = true) -> Entry {
        Entry(calendar: name, slot: Slot(start: Date(timeIntervalSince1970: Double(start)),
            end: Date(timeIntervalSince1970: Double(end)), allDay: false),
            busy: busy, uid: uid, fields: ["id": name + String(start), "title": "Private example"])
    }
    var first = sample("a",16,19,"shared")
    var second = sample("b",16,19,"shared")
    guard agenda([first,second]).count == 2 else { exit(1) }
    first.organizer = "organizer@example.invalid"
    second.organizer = first.organizer
    first.hasGuests = true
    second.hasGuests = true
    first.attendance = .accepted
    second.attendance = .accepted
    let data = [sample("a", 1, 5), sample("b", 1, 3), sample("b", 3, 5),
                sample("a", 6, 9), sample("b", 7, 11), sample("a", 12, 14),
                sample("b", 12, 14, "", false), first, second,
                sample("a", 21, 30), sample("b", 21, 30)]
    let report = coverage(data, keys: ["a", "b"])
    let rows = report["coverage"] as? [Record]
    guard rows?[1]["covered"] as? Int == 3, rows?[1]["partial"] as? Int == 1,
          rows?[1]["missing"] as? Int == 1, report["unconfirmed_matches"] as? Int == 1,
          agenda(data).count == 10, report["items"] == nil,
          !String(describing: report).contains("Private example") else { exit(1) }
    let examples = InventedCalendar.entries().map { row in
        Entry(calendar:row.calendarID, slot:Slot(start:row.start,end:row.end,allDay:row.allDay),
              busy:true, uid:row.externalID, fields:["id":row.id, "title":row.title], marker:row.marker, kind:row.kind)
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
    private static func hasCalendarAccess(_ store: EKEventStore, listing: Bool) async -> Bool {
        #if CALENDAR_STORE
        // Only an explicit list request may prompt in the Store edition.
        if !listing {
            if #available(macOS 14.0, *) {
                return EKEventStore.authorizationStatus(for: .event) == .fullAccess
            }
            return EKEventStore.authorizationStatus(for: .event) == .authorized
        }
        #endif
        if #available(macOS 14.0, *) {
            return (try? await store.requestFullAccessToEvents()) == true
        }
        return (try? await store.requestAccess(to: .event)) == true
    }

    static func main() async {
        let args = Array(CommandLine.arguments.dropFirst())
        #if CALENDAR_STORE
        if args == ["self-check"] {
            do { try StoreEvents.check() } catch { refuse("Editor self-check failed.") }
            check()
        }
        let editing = args == ["device-action"] || args == ["device-action", "--confirm"]
        if args.first == "linked-agenda" { refuse("Local pairing is unavailable here.") }
        #else
        if args == ["self-check"] { check() }
        let editing = false
        #endif
        let listing = args == ["list"]
        let matchLocal = args.first == "linked-agenda"
        let showAgenda = args.first == "agenda" || matchLocal
        let day = DateFormatter()
        day.locale = Locale(identifier: "en_US_POSIX")
        day.calendar = Calendar(identifier: .gregorian)
        day.timeZone = TimeZone.current
        day.dateFormat = "yyyy-MM-dd"
        let keys = Array(args.dropFirst(3))
        guard editing || listing || ((showAgenda || args.first == "compare") && !keys.isEmpty &&
            keys.count == Set(keys).count && (1...93).contains(Int(args[2]) ?? 0) &&
            day.date(from: args[1]).map({ day.string(from: $0) == args[1] }) == true) else {
            refuse("Choose a date range and distinct calendar keys.")
        }
        let store = EKEventStore()
        guard await hasCalendarAccess(store, listing: listing) else {
            refuse("To compare calendars, allow Calendar access in System Settings → Privacy & Security → Calendars.")
        }
        var calendars = [String: EKCalendar]()
        for cal in store.calendars(for: .event) {
            let id = key(cal.source.sourceIdentifier + "\u{0}" + cal.calendarIdentifier)
            guard calendars.updateValue(cal, forKey: id) == nil else { refuse("Calendar identity is ambiguous.") }
        }
        #if CALENDAR_STORE
        if editing { reply(StoreEvents.run(store,calendars,saving:args.count == 2)) }
        #endif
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
            #if CALENDAR_STORE
            if showAgenda { StoreEvents.addDetails(&fields,event,id) }
            #endif
            let marker = showAgenda && busy ? MobileMarker(note:event.notes) : nil
            let recurring = event.hasRecurrenceRules || event.isDetached
            let attendance: Attendance
            switch event.attendees?.first(where: { $0.isCurrentUser })?.participantStatus {
            case .accepted: attendance = .accepted
            case .tentative: attendance = .tentative
            default: attendance = event.organizer?.isCurrentUser == true && event.hasAttendees ? .organizer : .none
            }
            let evidence = showAgenda ? CalendarEvidence.classify(title: event.title ?? "",
                note: event.notes, uid: uid, invitation: attendance.attending, guests: event.hasAttendees,
                altered: event.hasAlarms || event.hasRecurrenceRules, url: event.url?.absoluteString) : .appointment
            var local: LocalRow?
            if matchLocal, let rowID = fields["id"] as? String {
                let plain = event.title == "Busy" && busy && !recurring && !event.hasAttendees && !event.hasAlarms
                    && event.url == nil && (event.notes ?? "").isEmpty && (event.location ?? "").isEmpty
                let anchor = event.occurrenceDate ?? a
                let suffix = recurring ? "_" + (allDay ? day.string(from:anchor).replacingOccurrences(of:"-",with:"") : occurrence.string(from:anchor)) : ""
                local = LocalRow(id:rowID, calendar:id, primary:cal.title.lowercased(), uid:uid,
                    local:event.calendarItemIdentifier, start:Int64(a.timeIntervalSince1970),
                    end:Int64(b.timeIntervalSince1970), day:allDay, plain:plain,
                    original:busy && !plain && marker == nil && evidence.canOwn, suffix:suffix)
            }
            entries.append(Entry(calendar: id, slot: Slot(start: a, end: b, allDay: allDay),
                                 busy: busy, uid: uid, fields: fields, marker:marker, local:local, kind:evidence,
                                 organizer:showAgenda ? event.organizer?.url.absoluteString : nil, attendance:attendance,
                                 occurrence:event.occurrenceDate.map { String($0.timeIntervalSince1970) } ?? "",
                                 recurring:recurring, hasGuests:event.hasAttendees))
        }
        var report = coverage(entries, keys: keys)
        report["days"] = days
        if showAgenda {
            let receipts = matchLocal ? LocalBlockLinks(entries.compactMap(\.local)) : LocalBlockLinks()
            let items = agenda(entries, linked:receipts.links)
            #if CALENDAR_STORE
            report.merge(StoreEvents.sources(calendars,keys)) { current, _ in current }
            #endif
            report["items"] = items
            report["linked_blocks"] = entries.count - items.count
            report["missing_receipts"] = receipts.unavailable
        }
        reply(report)
    }
}
