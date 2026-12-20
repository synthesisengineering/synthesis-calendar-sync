// Offline packaging test. The host has only App Sandbox. Each included tool
// inherits the container and receives only the built-in test arguments below.
import Foundation

private func stop(_ message: String) -> Never {
  FileHandle.standardError.write(Data((message + "\n").utf8))
  exit(1)
}

private func run(_ name: String, _ args: [String]) -> Data {
  let child = Process()
  guard let here = Bundle.main.executableURL?.deletingLastPathComponent() else {
    stop("Missing test executable")
  }
  child.executableURL = here.appendingPathComponent(name)
  child.arguments = args
  child.standardInput = FileHandle.nullDevice
  let output = Pipe()
  child.standardOutput = output
  do {
    try child.run()
  } catch {
    stop("Cannot start \(name) in container")
  }
  let data = output.fileHandleForReading.readDataToEndOfFile()
  child.waitUntilExit()
  guard child.terminationReason == .exit, child.terminationStatus == 0 else {
    stop("Sandbox check failed in \(name) (\(child.terminationStatus))")
  }
  return data
}

@main
struct CalendarSandboxCheck {
  static func main() throws {
    let files = FileManager.default
    let bundle = "org.synthesiswork.CalendarSandboxCheck"
    guard Bundle.main.bundleIdentifier == bundle,
      NSHomeDirectory().hasSuffix("/Library/Containers/\(bundle)/Data")
    else { stop("Test host is outside its own sandbox container") }

    let data = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
    try files.createDirectory(at: data, withIntermediateDirectories: false)
    defer {
      do { try files.removeItem(at: data) } catch { stop("Could not remove temporary test data") }
    }
    func cli(_ args: String...) throws -> [String: Any] {
      let bytes = run("synthesis-calendar-sync", ["--data-dir", data.path, "--json"] + args)
      guard let value = try JSONSerialization.jsonObject(with: bytes) as? [String: Any] else {
        stop("Expected structured sample results")
      }
      return value
    }

    for name in ["MacCalendarReader", "CalendarLanguageModel"] {
      _ = run(name, ["self-check"])
      print("Container passed \(name) self-check")
    }
    guard let rows = try cli("demo")["rows"] as? [[String: Any]], rows.count >= 4,
      let items = try cli("agenda", "--sample", "--from", "2027-03-15", "--days", "7")["items"]
        as? [[String: Any]],
      items.contains(where: { !(($0["copies"] as? [Any]) ?? []).isEmpty })
    else { stop("Missing sample projections or linked copies") }
    _ = try cli("migration", "baseline", "--sample")
    let comparison = try cli("migration", "compare", "--sample", "--simulate-unblock")
    guard let summary = comparison["summary"] as? [String: Any],
      summary["coverage_changed"] as? Int == 1,
      summary["unchanged"] as? Int == 5,
      comparison["provider_writes"] as? Int == 0
    else { stop("Unexpected sample coverage or write count") }
    print(
      "Sandbox passed \(rows.count) projections, \(items.count) agenda items, 1 changed and 5 unchanged intervals, 0 provider writes"
    )
  }
}
