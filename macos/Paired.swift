import CryptoKit
import Darwin
import EventKit
import Foundation
import SystemConfiguration

private let directory = FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent("Library/Application Support/org.Synthesis-Work.Calendar-Sync/paired-live")
private let encoder = JSONEncoder()
private let decoder = JSONDecoder()

private struct Work: Codable, Equatable {
    let target: Int
    let action: String
    let slot: String
    let period: Period
    let previous: String
    init(_ change: Change) {
        target = 3
        action = change.kind.rawValue
        slot = change.key
        period = change.period
        previous = change.target?.uid ?? ""
    }
}

private struct Input: Decodable {
    let device, destinationName, sourceName, zone: String
    let destination: String?
    let now: Int64
    let count, lastCount: Int
    let rows: [Original]
    let held: [String]
    let receipts: [String: Receipt]
    let intent: Work?
    let sequence: Int64?
}

private struct Output: Encodable {
    var destination: String
    var receipts: [String: Receipt]
    var changes: [Work]
    var review, kept, covered, delayed: Int
    var reviewItems: [ReviewItem]
    var busy: [[Int64]]
    var verified = false
}

private struct CommandResult: Decodable {
    struct Jobs: Decodable {
        let active, running: Bool
        let holder: String?
        let expires: Int64
        let pending: Work?
    }
    let device: String
    let sequence, now: Int64
    let jobs: Jobs
}

private struct Local: Decodable {
    let profile: String
    let bridgeHash: String
}

private func validate(_ url: URL, directory: Bool) throws {
    let a = try FileManager.default.attributesOfItem(atPath: url.path)
    guard url.resolvingSymlinksInPath().path == url.path,
          (a[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
          (a[.posixPermissions] as? NSNumber)?.intValue == (directory ? 0o700 : 0o600),
          a[.type] as? FileAttributeType == (directory ? .typeDirectory : .typeRegular) else {
        throw Stop.configuration
    }
}

// An invocation delayed in Launch Services must prove it still owns this exact
// issued intent. Only the local Google enrollment can answer this probe.
private func authorize(_ input: Input, _ intended: Work) throws {
    let config = directory.appendingPathComponent("local.json")
    try validate(config, directory: false)
    let local = try decoder.decode(Local.self, from: Data(contentsOf: config))
    let binary = directory.appendingPathComponent("bin/synthesis-calendar-sync")
    let digest = SHA256.hash(data: try Data(contentsOf: binary)).map { String(format: "%02x", $0) }.joined()
    guard digest == local.bridgeHash, binary.resolvingSymlinksInPath().path == binary.path else { throw Stop.identity }
    let proc = Process(), request = Pipe(), response = Pipe()
    proc.executableURL = binary
    proc.arguments = ["--json", "--data-dir", local.profile, "coordination", "workers"]
    proc.standardInput = request
    proc.standardOutput = response
    proc.standardError = FileHandle.nullDevice
    try proc.run()
    try request.fileHandleForWriting.write(contentsOf: Data(#"{"action":{"op":"inspect"}}"#.utf8))
    try request.fileHandleForWriting.close()
    let data = response.fileHandleForReading.readDataToEndOfFile()
    proc.waitUntilExit()
    guard proc.terminationStatus == 0 else { throw Stop.interrupted }
    let r = try decoder.decode(CommandResult.self, from: data)
    guard r.sequence == input.sequence, r.jobs.active, r.jobs.running, r.device == input.device,
          r.jobs.holder == r.device, r.jobs.pending == intended, r.jobs.expires - r.now > 30,
          abs(r.now - Int64(Date().timeIntervalSince1970)) < 30 else { throw Stop.interrupted }
}

private func process(_ input: Input) throws -> Output {
    guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else { throw Stop.access }
    guard SCDynamicStoreCopyLocalHostName(nil) as String? == input.device,
          abs(input.now - Int64(Date().timeIntervalSince1970)) < 240,
          let zone = TimeZone(identifier: input.zone),
          input.sourceName.count == 64, input.destinationName.count == 64,
          input.count >= input.lastCount / 2 else { throw Stop.configuration }
    let store = EKEventStore()
    store.refreshSourcesIfNecessary()
    let options = store.calendars(for: .event).filter {
        $0.type == .calDAV && $0.allowsContentModifications && !$0.isSubscribed && displayKey($0) == input.destinationName
    }
    guard options.count == 1, let target = options.first else { throw Stop.identity }
    let key = calendarKey(target)
    guard input.destination == key || (input.destination == nil && input.intent == nil) else { throw Stop.identity }
    let route = Route(source: String(input.sourceName.prefix(32)), destination: key,
                      sourceName: input.sourceName, destinationName: input.destinationName,
                      zone: input.zone, device: hash(input.device), starts: input.now, connector: nil)
    let reader = try Reader(route: route, now: input.now, zone: zone)
    try reader.acceptPrimary(input.rows, held: input.held, count: input.count)
    reader.store.refreshSourcesIfNecessary()
    var receipts = try input.receipts.mapValues { try $0.portable() }
    guard Set(receipts.values.map(\.uid)).count == receipts.count else { throw Stop.conflict }
    let x = try reader.snapshot()
    let plan = try Plan.make(x.rows, x.targets, receipts, now: input.now, held: x.held)
    guard plan.changes.count <= 12, plan.changes.filter({ $0.kind == .retire }).count <= 3 else { throw Stop.limit }
    // The original profile can hold a review for overlapping busy minutes.
    // A paired writer must never create another overlapping destination entry.
    for change in plan.changes where change.kind != .retire {
        guard !x.targets.contains(where: { $0.busy && $0.uid != change.target?.uid && $0.period.overlaps(change.period) })
            else { throw Stop.conflict }
    }
    if let intended = input.intent {
        guard let change = plan.changes.first, Work(change) == intended, input.destination == key else { throw Stop.changed }
        try authorize(input, intended)
        reader.store.reset()
        let fresh = try reader.snapshot()
        let second = try Plan.make(fresh.rows, fresh.targets, receipts, now: input.now, held: fresh.held)
        guard let exact = second.changes.first, Work(exact) == intended,
              exact.kind == .retire || !fresh.targets.contains(where: {
                  $0.busy && $0.uid != exact.target?.uid && $0.period.overlaps(exact.period)
              }) else { throw Stop.changed }
        let result = try reader.write(exact, in: fresh)
        reader.store.reset()
        let after = try reader.snapshot()
        if let issued = result {
            let stable = try issued.portable()
            guard (exact.kind == .create || stable.uid == intended.previous),
                  after.targets.filter(stable.matches).count == 1,
                  after.targets.contains(where: { stable.matches($0) && $0.untouched && $0.period == exact.period }),
                  !after.targets.contains(where: { !stable.matches($0) && $0.busy && $0.period.overlaps(exact.period) })
                else { throw Stop.verification }
            receipts[exact.key] = stable
        } else {
            guard exact.kind == .retire, let old = receipts[exact.key],
                  !after.targets.contains(where: old.matches) else { throw Stop.verification }
            receipts.removeValue(forKey: exact.key)
        }
    } else {
        for k in plan.presentKeys { receipts[k]?.missingSince = nil }
        for k in plan.missingKeys where receipts[k]?.missingSince == nil { receipts[k]?.missingSince = input.now }
        receipts = receipts.filter { $0.value.period.end > input.now }
    }
    return Output(destination: key, receipts: receipts, changes: plan.changes.map(Work.init),
                  review: plan.review, kept: plan.kept, covered: plan.covered, delayed: plan.missing,
                  reviewItems: plan.reviewItems,
                  busy: x.targets.filter(\.busy).map { [$0.period.start, $0.period.end] },
                  verified: input.intent != nil)
}

@main struct PairedCalendar {
    @MainActor static func main() async {
        _ = umask(0o077)
        let args = Array(CommandLine.arguments.dropFirst())
        do {
            try validate(directory, directory: true)
            if args == ["permission"] {
                guard try await EKEventStore().requestFullAccessToEvents() else { throw Stop.access }
                return
            }
            guard args.count == 1, let token = args.first, token.count == 32,
                  token.allSatisfy({ $0.isHexDigit }) else { throw Stop.arguments }
            let url = directory.appendingPathComponent(token + ".in")
            try validate(url, directory: false)
            let data = try Data(contentsOf: url)
            guard data.count < 2_000_000 else { throw Stop.limit }
            let input = try decoder.decode(Input.self, from: data)
            // Claim exactly one local delivery, including on retries of the OS launch.
            let claim = directory.appendingPathComponent(token + ".claimed")
            try FileManager.default.moveItem(at: url, to: claim)
            let output = directory.appendingPathComponent(token + ".out")
            do {
                let reply = try process(input)
                try encoder.encode(reply).write(to: output, options: .withoutOverwriting)
            } catch {
                let reason = (error as? Stop)?.rawValue ?? "unavailable"
                try encoder.encode(["error": reason]).write(to: output, options: .withoutOverwriting)
                exit(1)
            }
        } catch { exit(2) }
    }
}
