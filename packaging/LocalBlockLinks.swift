// Read-only identity matching for explicit linked-agenda requests. The two
// scheduled workers have different receipt formats. No credential, event ID,
// account address or receipt is returned by this matcher.
import CryptoKit
import Foundation
import Darwin

struct LocalRow {
    let id, calendar, primary, uid, local: String
    let start, end: Int64
    let day, plain, original: Bool
    let suffix: String

    var googleIDs: Set<String> {
        guard !uid.isEmpty else { return [] }
        let stem = uid.hasSuffix("@google.com") ? String(uid.dropLast(11)) : uid
        guard !stem.isEmpty else { return [] }
        return [stem + suffix, uid + suffix]
    }
}

struct LocalBlockLinks {
    private struct Group: Decodable { let emails: [String]; let key: String; let stage: Int }
    private struct Block: Decodable { let id: String; let span: [Int64] }
    private struct Destination: Decodable {
        let destination: String
        let owned: [String: Block]
    }
    private struct Personal: Decodable {
        struct Connector: Decodable { let account: String }
        let destination: String
        let connector: Connector?
    }
    private struct Ownership: Decodable {
        struct Receipt: Decodable {
            struct Period: Decodable { let start, end: Int64; let day: Bool }
            let local, uid: String
            let period: Period
        }
        let receipts: [String: Receipt]
    }
    private var candidates = [String: Set<String>]()
    private(set) var unavailable = false

    var links: [String: String] {
        // Both sides must exist in the current selection. Chains, cycles and
        // ambiguous sources stay visible as separate rows.
        candidates.compactMapValues { ids in
            guard ids.count == 1, let first = ids.first, candidates[first] == nil else { return nil }
            return first
        }
    }

    private static func hash(_ raw: String) -> String {
        SHA256.hash(data: Data(raw.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    private static func read<T: Decodable>(_ dir: URL, _ name: String) -> T? {
        let url = dir.appendingPathComponent(name)
        guard url.resolvingSymlinksInPath().path == url.path else { return nil }
        for item in [dir, url] {
            guard let attr = try? FileManager.default.attributesOfItem(atPath: item.path),
                  (attr[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
                  let mode = attr[.posixPermissions] as? NSNumber, mode.uint32Value & 0o077 == 0,
                  attr[.type] as? FileAttributeType == (item == dir ? .typeDirectory : .typeRegular),
                  let bytes = attr[.size] as? NSNumber, bytes.intValue <= 16 * 1024 * 1024 else { return nil }
        }
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(T.self, from: data)
    }

    init() {}

    init(_ rows: [LocalRow], root: URL = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/org.Synthesis-Work.Calendar-Sync")) {
        let google = root.appendingPathComponent("google-group")
        let personal = root.appendingPathComponent("personal-direction")
        let hasGoogle = FileManager.default.fileExists(atPath: google.path)
        let hasPersonal = FileManager.default.fileExists(atPath: personal.path)
        if hasGoogle { linkGoogle(rows, dir: google) }
        if hasPersonal { linkPersonal(rows, dir: personal) }
        if !hasGoogle && !hasPersonal { unavailable = true }
    }

    private mutating func consider(_ source: LocalRow, _ target: LocalRow, _ a: Int64, _ b: Int64) {
        guard source.original, target.plain, source.calendar != target.calendar,
              a == target.start, b == target.end, source.start <= a, a < b, b <= source.end else { return }
        candidates[target.id, default: []].insert(source.id)
    }

    private mutating func linkPersonal(_ rows: [LocalRow], dir: URL) {
        guard let route: Personal = Self.read(dir, "route.json"), let account = route.connector?.account,
              let ledger: Ownership = Self.read(dir, "ownership.json") else { unavailable = true; return }
        let targets = rows.filter { $0.plain && $0.calendar == route.destination }
        for source in rows where source.original && source.primary == account.lowercased() {
            for id in source.googleIDs {
                guard let block = ledger.receipts[Self.hash("primary\0" + account + "\0" + id)] else { continue }
                let matched = targets.filter { row in
                    let same = !row.uid.isEmpty && !block.uid.isEmpty
                        ? Self.hash(row.uid) == block.uid
                        : !row.local.isEmpty && Self.hash(row.local) == block.local
                    return same && row.day == block.period.day
                }
                if matched.count == 1 {
                    consider(source, matched[0], block.period.start, block.period.end)
                }
            }
        }
    }

    private static func token(_ key: SymmetricKey, _ index: Int, _ id: String) -> String {
        let input = Data("calendar\0\(index)\0\(id)".utf8)
        return HMAC<SHA256>.authenticationCode(for: input, using: key)
            .map { String(format:"%02x", $0) }.joined()
    }

    private mutating func linkGoogle(_ rows: [LocalRow], dir: URL) {
        guard let group: Group = Self.read(dir, "group.json"), group.emails.count == 3,
              Set(group.emails.map { $0.lowercased() }).count == 3,
              [1, 2].contains(group.stage), group.key.utf8.count == 64,
              group.key.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { unavailable = true; return }
        let bytes = Array(group.key.utf8)
        let keyData = stride(from: 0, to: bytes.count, by: 2).compactMap {
            UInt8(String(decoding: bytes[$0..<($0+2)], as: UTF8.self), radix: 16)
        }
        guard keyData.count == 32 else { unavailable = true; return }
        let key = SymmetricKey(data: keyData)
        var sources = [String: [LocalRow]]()
        for (i, account) in group.emails.prefix(2).enumerated() {
            for source in rows where source.original && source.primary == account.lowercased() {
                for id in source.googleIDs {
                    sources[Self.token(key, i, id), default: []].append(source)
                }
            }
        }
        for (index, name) in ["personal", "work", "third"].enumerated() where group.stage == 2 || index == 2 {
            let primary = group.emails[index].lowercased()
            let dest = rows.filter { $0.primary == primary && $0.plain }
            if dest.isEmpty { continue }
            guard let ledger: Destination = Self.read(dir, name + ".json"),
                  ledger.destination.lowercased() == primary else { unavailable = true; continue }
            for (slot, receipt) in ledger.owned {
                let parts = slot.split(separator: ".", omittingEmptySubsequences: false)
                guard parts.count == 2, UInt(parts[1]) != nil, let possible = sources[String(parts[0])],
                      possible.count == 1, possible[0].primary != primary, receipt.span.count == 2,
                      receipt.id.hasPrefix("5c5"), receipt.id.utf8.count == 67 else { continue }
                let matched = dest.filter { $0.googleIDs.contains(receipt.id) }
                if matched.count == 1 {
                    consider(possible[0], matched[0], receipt.span[0], receipt.span[1])
                }
            }
        }
    }

    static func check() -> Bool {
        func row(_ name: String, _ cal: String, _ plain: Bool) -> LocalRow {
            LocalRow(id:name, calendar:cal, primary:cal, uid:name + "@google.com", local:name,
                start:10, end:30, day:false, plain:plain, original:!plain, suffix:"")
        }
        let src = row("source", "a", false), dest = row("dest", "b", true)
        var map = LocalBlockLinks()
        map.consider(src, dest, 10, 29)
        map.consider(src, row("same", "a", true), 10, 30)
        guard map.links.isEmpty, src.googleIDs.contains("source") else { return false }
        map.consider(src, dest, 10, 30)
        guard map.links == ["dest":"source"] else { return false }
        map.consider(row("other", "c", false), dest, 10, 30)
        return map.links.isEmpty
    }
}
