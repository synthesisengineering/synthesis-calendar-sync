import Foundation
import CryptoKit

// Use the same occurrence hashes and receipt shapes as the scheduled jobs,
// in a private temporary directory with no access to the user's state.
private func receiptChecks() throws {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString)
    let mesh = root.appendingPathComponent("google-group")
    let personal = root.appendingPathComponent("personal-direction")
    try fm.createDirectory(at: root, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    defer { try? fm.removeItem(at: root) }
    for dir in [mesh, personal] {
        try fm.createDirectory(at: dir, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    }
    func write(_ value: [String:Any], _ folder: URL, _ file: String) throws {
        let path = folder.appendingPathComponent(file)
        let bytes = try JSONSerialization.data(withJSONObject:value)
        try bytes.write(to:path)
        try fm.setAttributes([.posixPermissions:0o600], ofItemAtPath:path.path)
    }
    let accounts = ["a@example.invalid","b@example.invalid","c@example.invalid"]
    let id = "5c5" + String(repeating:"a",count:64)
    let suffix = "_20270316T130000Z"
    let sourceID = "event" + suffix
    let key = SymmetricKey(data: Data(repeating:0,count:32))
    let slot = HMAC<SHA256>.authenticationCode(for: Data(("calendar\0" + "0\0" + sourceID).utf8), using:key)
        .map { String(format:"%02x", $0) }.joined() + ".0"
    try write(["emails":accounts, "key":String(repeating:"0",count:64),"stage":2],mesh,"group.json")
    try write(["destination":accounts[1],"owned":[slot:["id":id, "span":[10,25]]]],mesh,"work.json")
    try write(["destination":"home","connector":["account":accounts[0]]],personal,"route.json")
    let src = hash("primary\0" + accounts[0] + "\0" + sourceID)
    let receipt:[String:Any] = ["local":hash("local"),"uid":hash("home-event"),"period":["start":10,"end":30,"day":false]]
    try write(["receipts":[src:receipt]],personal,"ownership.json")
    func selected(_ name:String, _ account:String, _ uid:String, _ end:Int64, _ original:Bool = false) -> LocalRow {
        LocalRow(id:name, calendar:account, primary:account, uid:uid, local:name,
            start:10,end:end,day:false,plain:!original,original:original,suffix:original ? suffix : "")
    }
    let source = selected("original",accounts[0],"event@google.com",30,true)
    let work = selected("copy",accounts[1],id + "@google.com",25)
    let home = selected("local","home","home-event",30)
    let other = selected("unrelated",accounts[1],"other@google.com",25)
    let rows = [source,work,home,other]
    let linked = LocalBlockLinks(rows,root:root)
    precondition(!linked.unavailable && linked.links == ["copy":"original","local":"original"])
    precondition(LocalBlockLinks([other,work,home],root:root).links.isEmpty)
    precondition(LocalBlockLinks(rows + [source],root:root).links["copy"] == nil)
    try fm.setAttributes([.posixPermissions:0o644],ofItemAtPath:mesh.appendingPathComponent("group.json").path)
    let unavailable = LocalBlockLinks(rows,root:root)
    precondition(unavailable.unavailable && unavailable.links == ["local":"original"])
}

@main struct Verification {
    static func main() async throws {
        try receiptChecks()
        func check(_ names: [String?], pin: String = "travel.local",
                   current: String = "UTC", delays: [UInt64] = [], failure: Stop? = nil) async throws {
            var index = 0, attempts = 0
            var waits = [UInt64]()
            do {
                let zone = try await checkedZone(device: hash(pin), zone: "UTC", attempts: &attempts,
                    sample: { defer { index += 1 }; return (names[index], current) },
                    wait: { waits.append($0) })
                precondition(failure == nil && zone == TimeZone(identifier: "UTC"))
            } catch let cause as Stop { precondition(cause == failure) }
            precondition(waits == delays && attempts == index && index == names.count)
        }
        try await check(["travel"])
        try await check(["travel"], pin: "travel")
        try await check([nil, "", "travel"], delays: [2, 5])
        try await check([nil, nil, nil, nil], delays: [2, 5, 15], failure: .deviceUnavailable)
        try await check(["home"], failure: .deviceMismatch)
        try await check([nil, "home"], delays: [2], failure: .deviceMismatch)
        try await check(["travel.example"], failure: .deviceMismatch)
        try await check(["travel"], current: "Asia/Tokyo", failure: .timeZoneMismatch)
        let window = Period(start: 1000, end: 2000, day: false)
        let later = Period(start: 2200, end: 2400, day: false)
        let item = Original(key: "a", period: window, uid: "uid-a")
        let moved = Original(key: "a", period: later, uid: "uid-a")
        let actual = Target(local: "one", uid: "uid-target", period: window, untouched: true, busy: true)
        let receipt = Receipt(local: actual.local, uid: actual.uid, period: window, missingSince: 1)
        func plan(_ src: [Original], _ dst: [Target] = [], _ receipts: [String: Receipt] = [:],
                  at: Int64 = 100, held: Set<String> = []) throws -> Plan {
            try Plan.make(src, dst, receipts, now: at, held: held)
        }
        let initial = try plan([item])
        let stableUID = hash("external")
        let travel = try Receipt(local: "travel", uid: stableUID, period: window).portable()
        let home = Target(local: "home", uid: stableUID, period: window, untouched: true, busy: true)
        let otherUID = Target(local: "travel", uid: hash("other"), period: window, untouched: true, busy: true)
        precondition(travel.local.isEmpty && travel.matches(home) && !travel.matches(otherUID))
        let recovered = try plan([item], [home], ["a":travel])
        precondition(recovered.kept == 1 && recovered.changes.isEmpty)
        do {
            _ = try plan([item], [otherUID], ["a":travel])
            preconditionFailure("adopted a different event by local ID")
        } catch Stop.conflict {}
        do {
            _ = try Receipt(local:"one", uid:"", period:window).portable()
            preconditionFailure("accepted an unreplicated receipt")
        } catch Stop.identity {}
        precondition(initial.changes.count == 1 && initial.changes[0].kind == .create)
        let repeated = try plan([item], [actual], ["a":receipt])
        precondition(repeated.kept == 1 && repeated.changes.isEmpty)
        let foreign = try plan([item], [actual])
        precondition(foreign.changes.isEmpty && foreign.covered == 1)
        let middle = Target(local:"manual",uid:"manual",period:Period(start:1200,end:1800,day:false),untouched:false,busy:true)
        let split = try plan([item],[middle])
        precondition(split.changes.map(\.period) == [Period(start:1000,end:1200,day:false), Period(start:1800,end:2000,day:false)])
        let pieces = split.changes.map { Target(local:$0.key,uid:"u-"+$0.key,period:$0.period,untouched:true,busy:true) }
        let claims = Dictionary(uniqueKeysWithValues:pieces.map{ ($0.local,Receipt(local:$0.local,uid:$0.uid,period:$0.period,missingSince:1)) })
        let replay = try plan([item],pieces+[middle],claims)
        precondition(replay.changes.isEmpty && replay.kept == 2)
        let unlinked = try plan([item],pieces+[middle])
        precondition(unlinked.changes.isEmpty && unlinked.covered == 1)
        let cancelled = try plan([],pieces+[middle],claims,at:611)
        precondition(cancelled.changes.count == 2 && cancelled.changes.allSatisfy{ $0.kind == .retire && $0.target?.local != "manual" })
        let twin = try plan([item, Original(key:"b",period:window,uid:"uid-b")])
        precondition(twin.review == 2 && twin.changes.isEmpty)
        precondition(Set(twin.reviewItems.map(\.occurrence)).count == 2)
        precondition(twin.reviewItems.allSatisfy { $0.reason == .simultaneous && $0.period == window })
        let splitHeld = try plan([item, Original(key:"b",period:window,uid:"uid-b")],
                                 pieces + [middle], claims, at: 611)
        precondition(splitHeld.missingKeys.isEmpty && splitHeld.changes.isEmpty)
        let same = Target(local:"elsewhere",uid:item.uid,period:window,untouched:false,busy:true)
        let linked = try plan([item], [same])
        precondition(linked.reviewItems.first?.reason == .sameEvent)
        let movedLink = try plan([item],[Target(local:same.local, uid:same.uid, period:later, untouched:false,busy:true)])
        precondition(movedLink.reviewItems.first?.revision != linked.reviewItems.first?.revision)
        let expired = try plan([moved], [], ["a":receipt], at: 2100)
        precondition(expired.reviewItems.first?.reason == .endedReceipt && expired.changes.isEmpty)
        let occupied = try plan([item],[actual],["other":receipt],at:611)
        precondition(occupied.reviewItems.first?.reason == .overlap && occupied.changes.isEmpty)
        let serialized = String(decoding: try JSONEncoder().encode(linked.reviewItems), as: UTF8.self)
        precondition(!serialized.contains(item.uid) && !serialized.contains(same.local))
        let change = try plan([moved], [actual], ["a":receipt])
        precondition(change.changes.count == 1 && change.changes[0].kind == .move)
        let missing = try plan([], [actual], ["a":receipt])
        precondition(missing.changes.isEmpty && missing.missing == 1)
        let removed = try plan([], [actual], ["a":receipt], at: 611)
        precondition(removed.changes.count == 1 && removed.changes[0].kind == .retire)
        let uncertain = try plan([], [actual], ["a":receipt], at: 611, held: ["a"])
        precondition(uncertain.changes.isEmpty)
        do { _ = try Plan.make([item], [], [:], now: 50, pending: true); fatalError("replayed pending write") }
        catch Stop.interrupted {}
        do { _ = try plan([item], [], ["a":receipt]); fatalError("lost receipt replayed") }
        catch Stop.conflict {}
        do { _ = try plan([item,item]); fatalError("duplicate identity") }
        catch Stop.identity {}
        do {
            let edited = Target(local: actual.local, uid: actual.uid, period: window, untouched: false, busy:true)
            _ = try plan([], [edited], ["a":receipt], at: 700)
            fatalError("edited destination removed")
        } catch Stop.conflict {}
        precondition(isCopy("Office","Blocked by Notion Calendar"))
        print("Pass: creation, replay, foreign coverage, simultaneous items, move, delayed retirement, review, missing receipt, interrupted write, duplicate identity and user edit.")
    }
}
