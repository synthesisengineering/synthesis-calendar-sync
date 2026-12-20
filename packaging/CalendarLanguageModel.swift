// This process never prints prompts, diagnostic text or free-form model output.
import Foundation

@main
enum CalendarLanguageModel {
  static func main() async {
    let args = Array(CommandLine.arguments.dropFirst())
    if args == ["self-check"] {
      guard TitleSuggestions.permitted("Deep work"),
        !TitleSuggestions.permitted("Leave\nFocus time"),
        !TitleSuggestions.permitted(String(repeating: "a", count: 513))
      else { exit(1) }
      print("ok")
      return
    }
    guard TitleSuggestions.available else { exit(2) }
    if args == ["available"] {
      print("available")
      return
    }
    guard args == ["infer"], let title = readLine(), TitleSuggestions.permitted(title),
      readLine() == nil
    else { exit(3) }
    do {
      let category = try await TitleSuggestions.category(title)
      print("\"\(category.rawValue)\"")
    } catch {
      exit(4)
    }
  }
}
