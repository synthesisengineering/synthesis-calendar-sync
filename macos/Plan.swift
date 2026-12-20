import Foundation
import CryptoKit

enum Stop: String, Error {
    case access, configuration, identity, changed, incomplete, conflict, lock, interrupted, verification, limit, paused
    case deviceUnavailable, deviceMismatch, timeZoneMismatch, routeMismatch, selectors, dateRange, arguments
}

func hash(_ text: String) -> String {
    SHA256.hash(data: Data(text.utf8)).map { String(format: "%02x", $0) }.joined()
}

// Match the Mac's configured local name. DHCP and reverse DNS are not
// authorities for the device that owns a write route.
func checkedZone(device: String, zone: String, attempts: inout Int,
                 sample: () -> (String?, String), wait: (UInt64) async throws -> Void) async throws -> TimeZone {
    guard let pinned = TimeZone(identifier: zone) else { throw Stop.timeZoneMismatch }
    let delays: [UInt64] = [2, 5, 15]
    for attempt in 0...delays.count {
        attempts = attempt + 1
        let (local, current) = sample()
        if let name = local, !name.isEmpty {
            guard !name.contains("."), device == hash(name) || device == hash(name + ".local") else {
                throw Stop.deviceMismatch
            }
            guard current == zone else { throw Stop.timeZoneMismatch }
            return pinned
        }
        guard attempt < delays.count else { break }
        try await wait(delays[attempt])
    }
    throw Stop.deviceUnavailable
}

struct Period: Codable, Hashable {
    let start: Int64
    let end: Int64
    let day: Bool

    func overlaps(_ other: Period) -> Bool { start < other.end && end > other.start }
}

struct Original: Codable {
    let key: String
    let period: Period
    let uid: String
}

struct Target {
    let local: String
    let uid: String
    let period: Period
    let untouched: Bool
    let busy: Bool
}

struct Receipt: Codable {
    let local: String
    let uid: String
    let period: Period
    var missingSince: Int64?

    func matches(_ target: Target) -> Bool {
        if !uid.isEmpty && !target.uid.isEmpty && uid == target.uid { return true }
        return !local.isEmpty && local == target.local
    }

    // Mac-local identifiers are never proof on a second computer.
    func portable() throws -> Receipt {
        guard uid.count == 64, uid.allSatisfy({ $0.isHexDigit }) else { throw Stop.identity }
        return Receipt(local: "", uid: uid, period: period, missingSince: missingSince)
    }
}

struct Change {
    enum Kind: String { case create, move, retire }
    let kind: Kind
    let key: String
    let period: Period
    let target: Target?
}

/// Opaque evidence for a single occurrence. No local EventKit record names,
/// account names, titles, or event identifiers leave the planner.
struct ReviewItem: Encodable {
    enum Reason: String, Encodable { case simultaneous, sameEvent, endedReceipt, overlap }
    let occurrence: String
    let source: String
    let revision: String
    let reason: Reason
    let period: Period
}

struct Plan {
    var changes = [Change]()
    var kept = 0, covered = 0, missing = 0
    var reviewItems = [ReviewItem]()
    var review: Int { reviewItems.count }
    var missingKeys = Set<String>()
    var presentKeys = Set<String>()

    // Pausing on any uncertain write prevents a retry from creating a second block.
    var fingerprint: String {
        hash(changes.map { "\($0.kind.rawValue)/\($0.key)/\($0.period.start)/\($0.period.end)/\($0.period.day)/\($0.target?.local ?? "-")" }.joined(separator: "\n"))
    }

    static func make(_ originals: [Original], _ targets: [Target], _ receipts: [String: Receipt],
                     now: Int64, pending: Bool = false, held: Set<String> = []) throws -> Plan {
        guard !pending else { throw Stop.interrupted }
        guard Set(originals.map(\.key)).count == originals.count,
              Set(targets.map(\.local)).count == targets.count else { throw Stop.identity }
        var result = Plan()
        result.presentKeys = held
        var ownership = [String: Target]()
        var claimed = Set<String>()
        for (key, receipt) in receipts where receipt.period.end > now {
            let candidates = targets.filter(receipt.matches)
            guard candidates.count == 1, let target = candidates.first, target.untouched,
                  receipt.period == target.period, claimed.insert(target.local).inserted else { throw Stop.conflict }
            ownership[key] = target
        }
        let sorted = originals.sorted {
            ($0.period.start, $0.period.end, $0.key) < ($1.period.start, $1.period.end, $1.key)
        }
        let counts = Dictionary(grouping: sorted, by: \.period)
        // Only verified receipts can be reused. Subtract every external
        // busy interval before proposing a change, including partial coverage.
        let occupied = targets.filter { $0.busy && !claimed.contains($0.local) }.map(\.period)
        var reserved = [Period]()
        func flag(_ source: Original, _ key: String, _ period: Period, _ reason: ReviewItem.Reason) {
            // Any change in the relevant target set or source grouping must
            // reopen a previous display acknowledgment on both computers.
            let targetsHere = targets.filter { $0.period.overlaps(period) || (!$0.uid.isEmpty && $0.uid == source.uid) }
            let evidence = targetsHere.map { t in
                hash("\(t.uid.isEmpty ? t.local : t.uid)/\(t.busy)/\(t.untouched)/\(t.period.start)/\(t.period.end)/\(t.period.day)")
            }.sorted()
            let sources = (counts[source.period] ?? []).map { hash($0.key + "/" + $0.uid) }.sorted()
            let occurrence = hash("apple-review/1/" + key)
            let revision = hash(([occurrence, reason.rawValue] + sources + evidence).joined(separator: "/"))
            result.reviewItems.append(ReviewItem(occurrence: occurrence, source: hash("apple-source/1/" + source.uid),
                                                revision: revision, reason: reason, period: period))
        }
        var heldPieces = held
        var disputedReceipts = Set<String>()
        for source in sorted {
            let period = source.period
            guard period.start < period.end, !source.key.isEmpty else { throw Stop.incomplete }
            let sameTime = counts[period]?.count != 1
            if sameTime || targets.contains(where: { !$0.uid.isEmpty && $0.uid == source.uid }) {
                result.presentKeys.insert(source.key)
                flag(source, source.key, period, sameTime ? .simultaneous : .sameEvent)
                heldPieces.insert(source.key)
                continue
            }
            var pieces = [period]
            for taken in occupied + reserved where taken.overlaps(period) {
                pieces = pieces.flatMap { piece -> [Period] in
                    guard piece.overlaps(taken) else { return [piece] }
                    var parts = [Period]()
                    if piece.start < taken.start { parts.append(Period(start: piece.start, end: taken.start, day: false)) }
                    if piece.end > taken.end { parts.append(Period(start: taken.end, end: piece.end, day: false)) }
                    return parts
                }
                guard pieces.count <= 32 else { throw Stop.limit }
            }
            if pieces.isEmpty { result.covered += 1 }
            for (number, part) in pieces.enumerated() {
                let key = number == 0 ? source.key : hash(source.key + "/piece/" + String(number))
                guard result.presentKeys.insert(key).inserted else { throw Stop.identity }
                reserved.append(part)
                let own = ownership[key]
                if own?.period == part { result.kept += 1; continue }
                if let receipt = receipts[key], own == nil, receipt.period.end <= now {
                    flag(source, key, part, .endedReceipt)
                    heldPieces.insert(source.key)
                    continue
                }
                guard !ownership.contains(where: { $0.key != key && $0.value.period.overlaps(part) }) else {
                    flag(source, key, part, .overlap)
                    for (other, owned) in ownership where owned.period.overlaps(part) {
                        disputedReceipts.insert(other)
                    }
                    heldPieces.insert(source.key)
                    continue
                }
                result.changes.append(Change(kind: own == nil ? .create : .move, key: key,
                                             period: part, target: own))
            }
        }
        result.presentKeys.formUnion(disputedReceipts)
        // Never age out a split receipt while its parent is under review.
        for parent in heldPieces {
            for index in 1..<32 {
                let split = hash(parent + "/piece/" + String(index))
                if ownership[split] != nil { result.presentKeys.insert(split) }
            }
        }
        for (key, prior) in ownership.sorted(by: { $0.key < $1.key }) where !result.presentKeys.contains(key) {
            result.missingKeys.insert(key)
            // Require independent observations before deleting a still-future owned block.
            guard let since = receipts[key]?.missingSince, now - since >= 600 else {
                result.missing += 1
                continue
            }
            result.changes.append(Change(kind: .retire, key: key, period: prior.period, target: prior))
        }
        return result
    }
}

func isCopy(_ title: String, _ details: String) -> Bool {
    let name = title.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let notes = details.lowercased()
    let markers = ["notion calendar", "calendar.notion.", "cron.com/calendar", "synthesis-calendar-sync",
                   "synthesis calendar sync", "x-synthesis", "synced from", "blocked by", "calendarbridge",
                   "onecal.io", "reclaim.ai/"]
    return markers.contains(where: notes.contains) || name.isEmpty ||
        ["busy", "blocked", "private", "private event", "unavailable", "hold", "reserved"].contains(name) ||
        ["busy ", "busy:", "blocked ", "blocked:", "[busy]", "🔒", "⛔"].contains(where: name.hasPrefix)
}
