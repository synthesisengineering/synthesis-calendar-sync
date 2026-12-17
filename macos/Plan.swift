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
}

struct Change {
    enum Kind: String { case create, move, retire }
    let kind: Kind
    let key: String
    let period: Period
    let target: Target?
}

struct Plan {
    var changes = [Change]()
    var kept = 0, covered = 0, review = 0, missing = 0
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
        var reserved = Set<Period>()
        for source in sorted {
            let period = source.period
            guard period.start < period.end, !source.key.isEmpty else { throw Stop.incomplete }
            result.presentKeys.insert(source.key)
            let own = ownership[source.key]
            if own?.period == period { result.kept += 1; continue }
            if let receipt = receipts[source.key], own == nil, receipt.period.end <= now {
                result.review += 1
                continue
            }
            // Never adopt or edit a matching third-party event. Colliding independent originals
            // require review. Never use a time match as the identity of a moved event.
            guard counts[period]?.count == 1 else { result.review += 1; continue }
            let collisions = targets.filter {
                $0.local != own?.local && ($0.period.overlaps(period) || (!$0.uid.isEmpty && $0.uid == source.uid))
            }
            if collisions.contains(where: { $0.busy && $0.period.start <= period.start && $0.period.end >= period.end }) {
                result.covered += 1
                continue
            }
            if collisions.contains(where: { $0.period == period || (!$0.uid.isEmpty && $0.uid == source.uid) ||
                ($0.busy && !claimed.contains($0.local)) }) || !reserved.insert(period).inserted {
                result.review += 1
                continue
            }
            result.changes.append(Change(kind: own == nil ? .create : .move, key: source.key,
                                         period: period, target: own))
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
