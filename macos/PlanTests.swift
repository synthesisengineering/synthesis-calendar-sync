import Foundation

@main struct Verification {
    static func main() throws {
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
        precondition(initial.changes.count == 1 && initial.changes[0].kind == .create)
        let repeated = try plan([item], [actual], ["a":receipt])
        precondition(repeated.kept == 1 && repeated.changes.isEmpty)
        let foreign = try plan([item], [actual])
        precondition(foreign.changes.isEmpty && foreign.covered == 1)
        let twin = try plan([item, Original(key:"b",period:window,uid:"uid-b")])
        precondition(twin.review == 2 && twin.changes.isEmpty)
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
