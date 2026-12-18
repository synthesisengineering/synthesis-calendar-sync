import EventKit
import Foundation

struct Route: Codable {
    let source: String
    let destination: String
    let sourceName: String
    let destinationName: String
    let zone: String
    let device: String
    let starts: Int64
    let connector: Connector?
}

struct Connector: Codable {
    let account, client, checksum: String
}

private struct Imported: Decodable {
    let rows: [Original]
    let held: [String]
    let sourceCount, copies, inactive, review, covered: Int
    let applied: [String]
}

struct Snapshot {
    var rows = [Original]()
    var held = Set<String>()
    var targets = [Target]()
    var sourceCount = 0, copies = 0, inactive = 0, unidentified = 0
    var applied = Set<String>()
    var coveredBySource = 0
    var destinationEvents = [String: EKEvent]()
}

func calendarKey(_ cal: EKCalendar) -> String {
    String(hash(cal.source.sourceIdentifier + "\u{0}" + cal.calendarIdentifier).prefix(32))
}

func displayKey(_ cal: EKCalendar) -> String {
    hash(cal.source.title + "\u{0}" + cal.title)
}

private func occurrence(_ e: EKEvent) -> String {
    guard e.hasRecurrenceRules || e.isDetached else { return "" }
    return "/" + String(Int64((e.occurrenceDate ?? e.startDate).timeIntervalSince1970))
}

private func interval(_ event: EKEvent) throws -> Period {
    guard let start = event.startDate, let end = event.endDate, end > start else { throw Stop.incomplete }
    return Period(start: Int64(start.timeIntervalSince1970), end: Int64(end.timeIntervalSince1970), day: event.isAllDay)
}

private func serverID(_ event: EKEvent) -> String {
    guard let uid = event.calendarItemExternalIdentifier, !uid.isEmpty else { return "" }
    return hash(uid)
}

private func targetInfo(_ e: EKEvent) throws -> Target {
    let id = e.calendarItemIdentifier
    guard !id.isEmpty else { throw Stop.identity }
    let plain = e.title == "Busy" && !e.hasAttendees && !e.hasAlarms && !e.hasRecurrenceRules &&
        !e.isDetached && e.url == nil && (e.notes ?? "").isEmpty && (e.location ?? "").isEmpty &&
        e.structuredLocation == nil && e.availability == .busy && e.status != .canceled
    return Target(local: hash(id + occurrence(e)), uid: serverID(e), period: try interval(e),
                  untouched: plain, busy: e.availability != .free && e.status != .canceled)
}

final class Reader {
    let store = EKEventStore()
    let route: Route
    let now: Int64
    let begin: Date
    let end: Date
    private var imported: Imported?
    private var pairedTarget = false

    func acceptPrimary(_ originals: [Original], held: [String], count: Int) throws {
        guard route.connector == nil, count > 0, count >= originals.count + held.count,
              originals.allSatisfy({ $0.key.count == 64 && $0.period.end > now &&
                  $0.period.start < Int64(end.timeIntervalSince1970) }) else { throw Stop.incomplete }
        imported = Imported(rows: originals, held: held, sourceCount: count, copies: 0,
                            inactive: 0, review: 0, covered: 0, applied: [])
        pairedTarget = true
    }

    init(route: Route, now: Int64, zone: TimeZone) throws {
        self.route = route
        self.now = now
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        begin = calendar.startOfDay(for: Date(timeIntervalSince1970: Double(now)))
        guard let limit = calendar.date(byAdding: .day, value: 30, to: begin) else { throw Stop.dateRange }
        end = limit
    }

    func readGoogle(reviewed: [String: String]) throws {
        guard let connector = route.connector else { return }
        guard hash("google-primary/" + connector.account) == route.sourceName,
              route.source == String(route.sourceName.prefix(32)),
              let script = Bundle.main.url(forResource: "google_source", withExtension: "py") else { throw Stop.identity }
        let request: [String: Any] = ["account": connector.account, "checksum": connector.checksum,
            "client": connector.client, "start": Int64(begin.timeIntervalSince1970),
            "end": Int64(end.timeIntervalSince1970), "now": now, "zone": route.zone, "reviewed": reviewed]
        let process = Process()
        let input = Pipe(), output = Pipe()
        process.executableURL = URL(fileURLWithPath: "/Library/Frameworks/Python.framework/Versions/3.12/bin/python3.12")
        process.arguments = ["-I", "-B", script.path]
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        try process.run()
        try input.fileHandleForWriting.write(contentsOf: JSONSerialization.data(withJSONObject: request))
        try input.fileHandleForWriting.close()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { throw Stop.incomplete }
        let response = try JSONDecoder().decode(Imported.self, from: data)
        guard response.sourceCount == response.copies + response.inactive + response.review + response.covered + response.rows.count,
              response.covered <= response.applied.count, Set(response.applied).isSubset(of: Set(reviewed.keys)),
              response.rows.allSatisfy({ $0.key.count == 64 && $0.period.end > now &&
                                         $0.period.start < Int64(end.timeIntervalSince1970) }) else { throw Stop.incomplete }
        imported = response
    }

    func calendars() throws -> (EKCalendar?, EKCalendar) {
        let list = store.calendars(for: .event)
        let from = list.filter { calendarKey($0) == route.source && displayKey($0) == route.sourceName }
        let to = list.filter { calendarKey($0) == route.destination && displayKey($0) == route.destinationName }
        guard to.count == 1, let target = to.first, target.allowsContentModifications,
              !target.isSubscribed, target.type == .calDAV else { throw Stop.identity }
        if route.connector != nil || pairedTarget { return (nil, target) }
        guard from.count == 1, let source = from.first, source.type == .calDAV,
              source.source.sourceIdentifier != target.source.sourceIdentifier else {
            throw Stop.identity
        }
        return (source, target)
    }

    func snapshot() throws -> Snapshot {
        guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else { throw Stop.access }
        let (from, to) = try calendars()
        let range = store.predicateForEvents(withStart: begin, end: end, calendars: [from, to].compactMap { $0 })
        var result = Snapshot()
        if from == nil {
            guard let imported else { throw Stop.incomplete }
            result.rows = imported.rows
            result.held = Set(imported.held)
            result.sourceCount = imported.sourceCount
            result.copies = imported.copies
            result.inactive = imported.inactive
            result.unidentified = imported.review
            result.applied = Set(imported.applied)
            result.coveredBySource = imported.covered
        }
        for event in store.events(matching: range) {
            guard let cal = event.calendar else { throw Stop.identity }
            let period = try interval(event)
            if calendarKey(cal) == route.destination {
                let target = try targetInfo(event)
                result.targets.append(target)
                result.destinationEvents[target.local] = event
                continue
            }
            guard calendarKey(cal) == route.source else { throw Stop.identity }
            result.sourceCount += 1
            if period.end <= now || event.status == .canceled || event.availability == .free ||
                event.attendees?.contains(where: { $0.isCurrentUser && $0.participantStatus == .declined }) == true {
                result.inactive += 1
                continue
            }
            let text = [event.notes, event.url?.absoluteString, event.location].compactMap { $0 }.joined(separator: "\n")
            if isCopy(event.title ?? "", text) {
                let uid = serverID(event)
                if !uid.isEmpty { result.held.insert(hash(route.source + "/" + uid + occurrence(event))) }
                result.copies += 1
                continue
            }
            let uid = serverID(event)
            guard !uid.isEmpty else { result.unidentified += 1; continue }
            result.rows.append(Original(key: hash(route.source + "/" + uid + occurrence(event)), period: period, uid: uid))
        }
        return result
    }

    // Only this function can perform a write. The calendar is chosen by the pinned
    // destination key, never by a label or by an event obtained from the source.
    func write(_ change: Change, in snapshot: Snapshot) throws -> Receipt? {
        let (_, destination) = try calendars()
        let event: EKEvent
        if let owned = change.target {
            guard let prior = snapshot.destinationEvents[owned.local], calendarKey(prior.calendar) == route.destination,
                  try targetInfo(prior).untouched, try interval(prior) == owned.period else { throw Stop.conflict }
            event = prior
        } else {
            guard change.kind == .create else { throw Stop.conflict }
            event = EKEvent(eventStore: store)
            event.calendar = destination
        }
        if change.kind == .retire {
            try store.remove(event, span: .thisEvent, commit: true)
            return nil
        }
        event.title = "Busy"
        event.isAllDay = change.period.day
        event.startDate = Date(timeIntervalSince1970: Double(change.period.start))
        event.endDate = Date(timeIntervalSince1970: Double(change.period.end))
        event.availability = .busy
        event.alarms = []
        guard calendarKey(event.calendar) == route.destination, !event.hasAttendees else { throw Stop.conflict }
        try store.save(event, span: .thisEvent, commit: true)
        let live = try targetInfo(event)
        guard live.untouched, live.period == change.period else { throw Stop.verification }
        return Receipt(local: live.local, uid: live.uid, period: live.period)
    }
}
