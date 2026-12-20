// Only the Store edition links this EventKit editor. Inputs are local pipes,
// prompts are confined to the user's calendar picker, and all changes use
// the same preview and explicit Save steps as connected provider accounts.
import Foundation
import EventKit
import CryptoKit

enum StoreEvents {
    typealias Object = [String: Any]
    enum Failure: Error { case invalid, stale, duplicate, uncertain }
    static func hash(_ bytes: Data) -> String {
        SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
    }
    static func digest(_ value: Any) throws -> String {
        hash(try JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]))
    }
    static func code(_ string: String?) -> String? {
        guard let s = string, s.utf8.count == 32,
              s.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { return nil }
        return s
    }
    static func selection(_ id: String, _ label: String) -> String {
        hash(Data((id + "\u{0}" + label).utf8))
    }
    static func writable(_ cal: EKCalendar) -> Bool {
        cal.allowsContentModifications && !cal.isSubscribed && cal.type != .birthday
    }
    static func label(_ cal: EKCalendar) -> String { "\(cal.source.title) / \(cal.title)" }
    static func formatter(_ zone: TimeZone = .current) -> DateFormatter {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.calendar = Calendar(identifier: .gregorian)
        f.timeZone = zone
        f.dateFormat = "yyyy-MM-dd HH:mm"
        f.isLenient = false
        return f
    }
    // A wall clock time must refer to exactly one instant.
    static func instant(_ text: String, _ zone: TimeZone) throws -> Date {
        let f = formatter(zone)
        guard let d = f.date(from: text), f.string(from: d) == text else { throw Failure.invalid }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = zone
        let parts = cal.dateComponents([.year,.month,.day,.hour,.minute], from: d)
        let start = d.addingTimeInterval(-90000)
        guard cal.nextDate(after: start, matching: parts, matchingPolicy: .strict, repeatedTimePolicy: .first) == d,
              cal.nextDate(after: start, matching: parts, matchingPolicy: .strict, repeatedTimePolicy: .last) == d
        else { throw Failure.invalid }
        return d
    }
    static func eligible(_ e: EKEvent) -> Bool {
        guard let c = e.calendar, writable(c), !e.hasAttendees, !e.hasRecurrenceRules, !e.isDetached,
              e.organizer?.isCurrentUser != false, e.status != .canceled, !e.hasAlarms,
              e.startDate != nil, e.endDate != nil, e.endDate > e.startDate, e.lastModifiedDate != nil,
              e.structuredLocation == nil else { return false }
        return CalendarEvidence.classify(title: e.title ?? "", note: e.notes, uid: e.calendarItemExternalIdentifier ?? "",
            invitation: false, guests: false, url: e.url?.absoluteString) == .appointment
    }
    static func proof(_ e: EKEvent) throws -> String {
        try digest([e.calendarItemIdentifier, e.lastModifiedDate!.timeIntervalSince1970,
            e.startDate.timeIntervalSince1970, e.endDate.timeIntervalSince1970, e.title ?? "",
            e.location ?? "", e.notes ?? "", e.url?.absoluteString ?? "", e.isAllDay, e.availability.rawValue] as [Any])
    }
    static func response(_ person: EKParticipant) -> String {
        switch person.participantStatus {
        case .accepted: return "accepted"
        case .tentative: return "tentative"
        case .declined: return "declined"
        default: return "needsAction"
        }
    }
    static func email(_ person: EKParticipant) -> String {
        let s = person.url.absoluteString
        return s.lowercased().hasPrefix("mailto:") ? String(s.dropFirst(7)) : ""
    }
    static func addDetails(_ fields: inout Object, _ e: EKEvent, _ id: String) {
        let people = e.attendees ?? []
        let guests: [Object] = people.map { p in
            ["name": p.name ?? "", "email": email(p), "owner": p.isCurrentUser,
             "response": response(p), "organizer": p.url == e.organizer?.url, "room": p.participantType == .room,
             "optional": p.participantRole == .optional]
        }
        let organizer = e.organizer.map { $0.name ?? email($0) } ?? ""
        var details: Object = ["guests": guests, "organizer": organizer, "zone": e.timeZone?.identifier ?? "",
                               "repeating": e.hasRecurrenceRules || e.isDetached, "notes": e.notes ?? ""]
        if let url = e.url, url.scheme == "https", url.user == nil && url.password == nil {
            details["links"] = [url.absoluteString]
        }
        if let p = people.first(where: { $0.isCurrentUser }) { fields["response"] = response(p) }
        if eligible(e), let revision = try? proof(e), let eventID = e.eventIdentifier {
            let f = formatter()
            fields["evidence"] = "original"
            details["control"] = ["kind":"edit", "event":eventID, "proof":revision,
                "start":f.string(from:e.startDate), "end":f.string(from:e.endDate)]
        }
        fields["details"] = details
        fields["busy"] = e.availability != .free
        fields["location"] = e.location ?? ""
        fields["organizer"] = organizer
    }
    static func sources(_ calendars: [String:EKCalendar], _ keys: [String]) -> Object {
        var sources = [String:Object]()
        var names = [String:String]()
        for id in keys {
            guard let cal = calendars[id] else {continue}
            let name = label(cal)
            names[id] = name
            if writable(cal) {
                sources[id] = ["kind":"device","label":name,"selection":selection(id,name)]
            }
        }
        return ["owner_providers": sources, "owner_accounts": sources.keys.sorted(),
                "calendars":names, "owner_zone":TimeZone.current.identifier]
    }

    // The preview covers all draft fields, expires, and is consumed before the
    // only save. A lost response cannot be retried using the same create nonce.
    struct Gate {
        let root:URL
        func authorize(_ draft:Object, approval:String?, now:Double) throws -> String {
            let digest = try StoreEvents.digest(draft)
            let file = root.appendingPathComponent("check-" + digest)
            let nonce = draft["mode"] as? String == "create" ? StoreEvents.code(draft["nonce"] as? String) : nil
            guard draft["mode"] as? String != "create" || nonce != nil else {throw Failure.invalid}
            let reservation = nonce.map { root.appendingPathComponent("sent-" + $0) }
            if let target = reservation, FileManager.default.fileExists(atPath:target.path) {throw Failure.duplicate}
            if let token = approval {
                let data = try Data(contentsOf:file)
                guard let row = try JSONSerialization.jsonObject(with:data) as? Object, row["token"] as? String == token,
                      let at = row["at"] as? Double, (0...300).contains(now-at) else {throw Failure.stale}
                try FileManager.default.removeItem(at:file)
                if let target = reservation {try Data().write(to:target,options:.withoutOverwriting)}
                return token
            }
            let token = UUID().uuidString
            try FileManager.default.createDirectory(at:root,withIntermediateDirectories:true,attributes:[.posixPermissions:0o700])
            try JSONSerialization.data(withJSONObject:["token":token,"at":now]).write(to:file,options:.atomic)
            return token
        }
    }
    struct Change {
        let mode:String
        let fields:Object
        var dates:(Date,Date,Bool,TimeZone)?
        init(_ draft:Object) throws {
            guard let m = draft["mode"] as? String, ["create","edit"].contains(m),
                  draft["notify"] as? Bool == false,
                  draft["guests"] == nil || (draft["guests"] as? [String])?.isEmpty == true,
                  let c = draft["changes"] as? Object, !c.isEmpty,
                  Set(c.keys).isSubset(of:["title","place","notes","busy","visibility","when","event_zone"]),
                  c["visibility"] == nil || c["visibility"] as? String == "default",
                  let zoneID = draft["zone"] as? String, zoneID == TimeZone.current.identifier,
                  let zone = TimeZone(identifier:(c["event_zone"] as? String) ?? zoneID),
                  c["busy"] == nil || c["busy"] is Bool else {throw Failure.invalid}
            if m == "create" && (c["title"] == nil || c["when"] == nil) {throw Failure.invalid}
            for k in ["title","place","notes"] where c[k] != nil {
                guard let text = c[k] as? String, !text.contains("\u{0}"),
                      k != "title" || !text.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty else {throw Failure.invalid}
            }
            if let t = c["when"] {
                guard let interval = t as? Object, let a = interval["start"] as? String,
                      let b = interval["end"] as? String, let day = interval["day"] as? Bool,
                      !day || (a.hasSuffix(" 00:00") && b.hasSuffix(" 00:00") && c["event_zone"] == nil)
                else {throw Failure.invalid}
                let start = try instant(a,zone), end = try instant(b,zone)
                guard start < end, end.timeIntervalSince(start) <= 366*86400 else {throw Failure.invalid}
                dates = (start,end,day,zone)
            }
            fields = c
            mode = m
        }
    }

    static func run(_ store: EKEventStore, _ calendars:[String:EKCalendar], saving: Bool) -> Object {
        do {
            let bytes = FileHandle.standardInput.readDataToEndOfFile()
            guard bytes.count <= 120001,
                  let packet = try JSONSerialization.jsonObject(with:bytes) as? Object,
                  let draft = packet["draft"] as? Object,
                  let id = code(draft["account"] as? String),
                  let cal = calendars[id], writable(cal),
                  draft["selection"] as? String == selection(id,label(cal)),
                  saving == (packet["approval"] is String) else {throw Failure.stale}
            let change = try Change(draft)
            let event:EKEvent
            if change.mode == "edit" {
                guard let eid = draft["event"] as? String, let current = store.event(withIdentifier:eid),
                      current.calendar.calendarIdentifier == cal.calendarIdentifier,
                      current.calendar.source.sourceIdentifier == cal.source.sourceIdentifier,
                      eligible(current), try proof(current) == draft["proof"] as? String else {throw Failure.stale}
                event = current
            } else {
                event = EKEvent(eventStore:store)
                event.calendar = cal
            }
            let fields = change.fields
            if let text = fields["title"] as? String {event.title=text}
            if let text = fields["notes"] as? String {event.notes=text}
            if let text = fields["place"] as? String {event.location=text}
            if let busy = fields["busy"] as? Bool {
                guard cal.supportedEventAvailabilities.contains(busy ? .busy : .free) || (busy && cal.supportedEventAvailabilities.isEmpty) else {throw Failure.invalid}
                if !cal.supportedEventAvailabilities.isEmpty {event.availability = busy ? .busy : .free}
            }
            if let (start,end,allDay,zone) = change.dates {
                event.isAllDay = allDay
                event.timeZone = allDay ? nil : zone
                event.startDate = start
                event.endDate = end
            }
            guard let a = event.startDate, let b = event.endDate, b > a else {throw Failure.invalid}
            let predicate = store.predicateForEvents(withStart:a,end:b,calendars:[cal])
            for item in store.events(matching:predicate) where item.status != .canceled &&
                (change.mode == "create" || item.calendarItemIdentifier != event.calendarItemIdentifier) &&
                item.startDate == a && item.endDate == b && item.title == event.title {throw Failure.duplicate}
            let support = try FileManager.default.url(for:.applicationSupportDirectory,in:.userDomainMask,appropriateFor:nil,create:true)
            let gate = Gate(root:support.appendingPathComponent("SynthesisCalendarStore/EventApprovals",isDirectory:true))
            let token = try gate.authorize(draft,approval:packet["approval"] as? String,now:Date().timeIntervalSince1970)
            if !saving {return ["state":"prepared","mode":change.mode,"account":id,"approval":token,"provider":label(cal),"notify":[]]}
            do {
                try store.save(event,span:.thisEvent,commit:true)
                guard let saved = event.eventIdentifier, let checked = store.event(withIdentifier:saved),
                      checked.calendar.calendarIdentifier == cal.calendarIdentifier, checked.startDate == a,
                      checked.endDate == b, checked.title == event.title else {throw Failure.uncertain}
            } catch {throw Failure.uncertain}
            return ["state":"saved","mode":change.mode]
        } catch Failure.invalid {
            return ["state":"invalid","error":"Check the event title, busy setting and times. Choose a time outside the clock change."]
        } catch Failure.duplicate {
            return ["state":"conflict","error":"A matching event or earlier save already exists. Refresh the calendar before editing."]
        } catch Failure.uncertain {
            return ["state":"uncertain","error":"Calendar couldn’t confirm the save. Check the original before trying again."]
        } catch {
            return ["state":"conflict","error":"The calendar or preview changed. Refresh and review this event again."]
        }
    }

    // No EKEventStore is created during this check.
    static func check() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString,isDirectory:true)
        let gate = Gate(root:folder)
        let draft:Object = ["mode":"create","nonce":String(repeating:"b",count:32),
            "zone":TimeZone.current.identifier,"guests":[],"notify":false,"changes":["title":"Sketch",
            "when":["start":"2027-02-16 14:00","end":"2027-02-16 15:00","day":false]]]
        let zone = TimeZone(identifier:"America/New_York")!
        guard try Change(draft).dates != nil,
            (try? instant("2027-03-14 02:30",zone)) == nil,
            (try? instant("2027-11-07 01:30",zone)) == nil else {throw Failure.invalid}
        var other = draft
        other["notify"] = true
        guard (try? Change(other)) == nil else {throw Failure.invalid}
        let token = try gate.authorize(draft,approval:nil,now:10)
        defer {
            // Remove only this check's individual files and the empty, unique directory.
            if let nonce = draft["nonce"] as? String {
                try? FileManager.default.removeItem(at:folder.appendingPathComponent("sent-" + nonce))
            }
            _ = rmdir(folder.path)
        }
        guard (try? gate.authorize(other,approval:token,now:11)) == nil,
            (try? gate.authorize(draft,approval:token,now:311)) == nil,
            (try? gate.authorize(draft,approval:"other",now:11)) == nil,
            try gate.authorize(draft,approval:token,now:11) == token,
            (try? gate.authorize(draft,approval:token,now:12)) == nil,
            (try? gate.authorize(draft,approval:nil,now:12)) == nil else {throw Failure.invalid}
    }
}
