import AppKit
import CryptoKit
import Darwin
import EventKit
import Foundation
import SystemConfiguration

struct Ledger: Codable {
    var routeHash: String
    var enabled = false
    var pending: String?
    var receipts = [String: Receipt]()
    var reviewed: [String: String]?
    var lastRead: Int64 = 0
    var lastCount = 0
}

struct Report: Codable {
    var mode: String
    var at = Int64(Date().timeIntervalSince1970)
    var error: String?
    var enabled = false
    var total = 0, excluded = 0, inactive = 0, review = 0, kept = 0, covered = 0
    var proposed = 0, moves = 0, retirements = 0, delayed = 0, targetCount = 0
    var created = 0, updated = 0, retired = 0, verified = 0
    var digest: String?
    var reviewed: Int?
    var attempts: Int?
}

private let root = FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent("Library/Application Support/org.Synthesis-Work.Calendar-Sync/personal-direction")
private let statePath = root.appendingPathComponent("ownership.json")
private let routePath = root.appendingPathComponent("route.json")
private let statusPath = root.appendingPathComponent("status.json")
private let encoder: JSONEncoder = {
    let e = JSONEncoder()
    e.outputFormatting = [.sortedKeys]
    return e
}()

private func save<T: Encodable>(_ value: T, _ url: URL) throws {
    let data = try encoder.encode(value)
    try data.write(to: url, options: .atomic)
    guard try Data(contentsOf: url) == data else { throw Stop.verification }
}

private func update(_ r: inout Report, _ reader: Reader, _ ledger: inout Ledger, _ routeHash: String) throws -> Plan {
    let x = try reader.snapshot()
    guard x.sourceCount > 0 || ledger.receipts.isEmpty else { throw Stop.incomplete }
    let plan = try Plan.make(x.rows, x.targets, ledger.receipts, now: reader.now, pending: ledger.pending != nil, held: x.held)
    r.total = x.sourceCount
    r.targetCount = x.targets.count
    r.excluded = x.copies
    r.inactive = x.inactive
    r.review = x.unidentified + plan.review
    r.kept = plan.kept
    r.covered = plan.covered + x.coveredBySource
    r.reviewed = x.applied.count
    r.proposed = plan.changes.filter { $0.kind == .create }.count
    r.moves = plan.changes.filter { $0.kind == .move }.count
    r.retirements = plan.changes.filter { $0.kind == .retire }.count
    r.delayed = plan.missing
    let reviews = try encoder.encode(ledger.reviewed ?? [:])
    r.digest = hash(routeHash + hash(reviews.base64EncodedString()) + plan.fingerprint +
                    String(r.targetCount) + "/" + String(r.total))
    return plan
}

private func run(_ report: inout Report, _ args: [String]) async throws {
    let file = try Data(contentsOf: routePath)
    let route = try JSONDecoder().decode(Route.self, from: file)
    let pin = hash(file.base64EncodedString())
    var state: Ledger
    if FileManager.default.fileExists(atPath: statePath.path) {
        state = try JSONDecoder().decode(Ledger.self, from: Data(contentsOf: statePath))
    } else {
        guard report.mode == "preview" else { throw Stop.configuration }
        state = Ledger(routeHash: pin)
        try save(state, statePath)
    }
    guard state.routeHash == pin else { throw Stop.routeMismatch }
    report.enabled = state.enabled
    if report.mode == "pause" {
        state.enabled = false
        report.enabled = false
        try save(state, statePath)
        return
    }
    guard report.mode != "sync" || state.enabled else { throw Stop.paused }
    guard route.source != route.destination, route.source.count == 32, route.destination.count == 32 else {
        throw Stop.selectors
    }
    guard state.pending == nil else { throw Stop.interrupted }
    var attempts = 0
    defer { report.attempts = attempts }
    let zone = try await checkedZone(device: route.device, zone: route.zone, attempts: &attempts,
        sample: { (SCDynamicStoreCopyLocalHostName(nil) as String?, TimeZone.autoupdatingCurrent.identifier) },
        wait: { seconds in try await Task.sleep(nanoseconds: seconds * 1_000_000_000) })
    guard try Data(contentsOf: routePath) == file else { throw Stop.changed }
    report.at = Int64(Date().timeIntervalSince1970)
    if report.mode == "preflight" { return }
    guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else { throw Stop.access }
    let reviewing = report.mode == "preview-review" || report.mode == "apply-review"
    var added = Set<String>()
    if reviewing {
        struct Batch: Decodable { let routeHash: String; let stamps: [String: String] }
        let url = root.appendingPathComponent("review-batch.json")
        let info = try FileManager.default.attributesOfItem(atPath: url.path)
        guard state.enabled, route.connector != nil, state.pending == nil,
              url.resolvingSymlinksInPath().path == url.path, info[.type] as? FileAttributeType == .typeRegular,
              (info[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
              (info[.posixPermissions] as? NSNumber)?.intValue == 0o600,
              (info[.size] as? NSNumber)?.intValue ?? Int.max < 100_000 else { throw Stop.configuration }
        let batch = try JSONDecoder().decode(Batch.self, from: Data(contentsOf: url))
        guard batch.routeHash == pin, !batch.stamps.isEmpty else { throw Stop.identity }
        var active = state.reviewed ?? [:]
        for (key, stamp) in batch.stamps {
            guard active[key] == nil, state.receipts[key] == nil else { throw Stop.conflict }
            active[key] = stamp
            added.insert(key)
        }
        state.reviewed = active
    }
    let reader = try Reader(route: route, now: report.at, zone: zone)
    reader.store.refreshSourcesIfNecessary()
    try reader.readGoogle(reviewed: state.reviewed ?? [:])
    let plan = try update(&report, reader, &state, pin)
    if reviewing {
        let snapshot = try reader.snapshot()
        guard added.isSubset(of: snapshot.applied), report.delayed == 0,
              plan.changes.allSatisfy({ $0.kind == .create && added.contains($0.key) }),
              report.proposed <= 12, report.total >= state.lastCount / 2,
              plan.changes.allSatisfy({ change in
                  !snapshot.targets.contains { $0.busy && $0.period.overlaps(change.period) }
              }) else { throw Stop.changed }
        if report.mode == "preview-review" { return }
        guard args.count == 2, args.last == report.digest else { throw Stop.changed }
    }
    if report.mode == "preview" { return }
    let activation = report.mode == "first" || report.mode == "enable"
    if activation {
        guard !state.enabled, args.count == 2, args.last == report.digest,
              report.total > 0, plan.changes.count <= 225, report.retirements == 0 else { throw Stop.changed }
        if report.mode == "first" {
            guard report.proposed > 0, state.receipts.isEmpty, plan.changes.first?.kind == .create else { throw Stop.changed }
        }
    } else if !reviewing {
        guard report.mode == "sync", state.enabled, args.count == 1 else { throw Stop.arguments }
        guard report.total > 0, plan.changes.count <= 12, report.retirements <= 3,
              report.total >= state.lastCount / 2 else { throw Stop.limit }
    }
    if report.retirements > 0 {
        guard plan.missingKeys.count <= 3, report.total > 0,
              route.connector != nil || report.review == 0 else { throw Stop.incomplete }
    }
    var verified = [String: Receipt]()
    let batch = report.mode == "first" ? Array(plan.changes.prefix(1)) : plan.changes
    for change in batch {
        reader.store.reset()
        let fresh = try reader.snapshot()
        if reviewing && fresh.targets.contains(where: { $0.busy && $0.period.overlaps(change.period) }) {
            throw Stop.changed
        }
        let current = try Plan.make(fresh.rows, fresh.targets, state.receipts, now: report.at, held: fresh.held)
        guard fresh.sourceCount == report.total, current.changes.contains(where: {
            $0.key == change.key && $0.period == change.period && $0.kind == change.kind &&
                $0.target?.local == change.target?.local
        }), try Data(contentsOf: routePath) == file else { throw Stop.changed }
        state.pending = change.kind.rawValue + "/" + change.key
        try save(state, statePath)
        let receipt = try reader.write(change, in: fresh)
        reader.store.reset()
        let after = try reader.snapshot()
        if let receipt {
            let hits = after.targets.filter(receipt.matches)
            guard hits.count == 1, hits.first?.untouched == true, hits.first?.period == change.period,
                  after.targets.filter({ $0.period == change.period }).count == 1 else { throw Stop.verification }
            verified[change.key] = receipt
            state.receipts[change.key] = receipt
            if change.kind == .create { report.created += 1 } else { report.updated += 1 }
        } else {
            guard let old = state.receipts[change.key], !after.targets.contains(where: old.matches) else { throw Stop.verification }
            state.receipts[change.key] = nil
            report.retired += 1
        }
        state.pending = nil
        report.verified += 1
        try save(state, statePath)
    }
    for key in plan.presentKeys { state.receipts[key]?.missingSince = nil }
    for key in plan.missingKeys where state.receipts[key]?.missingSince == nil {
        state.receipts[key]?.missingSince = report.at
    }
    state.receipts = state.receipts.filter { $0.value.period.end > report.at }
    state.lastRead = report.at
    state.lastCount = report.total
    reader.store.reset()
    let remaining = try update(&report, reader, &state, pin)
    guard remaining.changes.allSatisfy({ verified[$0.key] == nil }) else { throw Stop.verification }
    if report.mode == "enable" {
        guard remaining.changes.isEmpty else { throw Stop.changed }
        state.enabled = true
        report.enabled = true
    }
    try save(state, statePath)
}

@main struct Agent {
    @MainActor static func main() async {
        _ = umask(0o077)
        let args = Array(CommandLine.arguments.dropFirst())
        guard root.resolvingSymlinksInPath().path == root.path, let attributes = try? FileManager.default.attributesOfItem(atPath: root.path),
              (attributes[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
              (attributes[.posixPermissions] as? NSNumber)?.intValue == 0o700 else { exit(2) }
        if args.isEmpty {
            let app = NSApplication.shared
            app.setActivationPolicy(.accessory)
            let alert = NSAlert()
            alert.messageText = "Calendar Sync · Personal"
            if let data = try? Data(contentsOf: statusPath),
               let last = try? JSONDecoder().decode(Report.self, from: data) {
                let when = Date(timeIntervalSince1970: Double(last.at)).formatted()
                let status = last.error != nil ? "Check required" : (last.enabled ? "Running" : "Paused")
                alert.informativeText = "\(status) · \(when)\nPersonal Google → iCloud · Busy only\n\(last.kept) synced · \(last.excluded) possible copies skipped · \(last.review) to review"
                alert.addButton(withTitle: "Close")
                if last.enabled { alert.addButton(withTitle: "Pause sync") }
                if alert.runModal() != .alertSecondButtonReturn { return }
            } else { return }
        }
        // A macOS consent dialog may wait indefinitely. It has no write path
        // and must never block the scheduled worker or change its status.
        if args == ["permission"] {
            var report = Report(mode: "permission")
            do {
                if !(try await EKEventStore().requestFullAccessToEvents()) { report.error = Stop.access.rawValue }
            } catch { report.error = Stop.access.rawValue }
            do { try save(report, root.appendingPathComponent("permission.json")) }
            catch { exit(4) }
            exit(report.error == nil ? 0 : 1)
        }
        let lock = open(root.appendingPathComponent("run.lock").path, O_CREAT | O_RDWR | O_NOFOLLOW, 0o600)
        guard lock >= 0, flock(lock, LOCK_EX | LOCK_NB) == 0 else { exit(3) }
        defer { close(lock) }
        var report = Report(mode: args.first ?? "pause")
        do { try await run(&report, args) }
        catch let fault as Stop { report.error = fault.rawValue }
        catch { report.error = "operation" }
        do {
            let diagnostic = ["preflight", "preview", "preview-review"].contains(report.mode)
            let output = diagnostic ? root.appendingPathComponent(report.mode + ".json") : statusPath
            try save(report, output)
            try FileHandle.standardOutput.write(contentsOf: encoder.encode(report))
        } catch { exit(4) }
        if report.error != nil { exit(1) }
    }
}
