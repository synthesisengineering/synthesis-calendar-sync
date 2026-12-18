import AppIntents
import EventKit
import Foundation

#if os(iOS)
  import UIKit
#endif

@MainActor enum AgendaReader {
  private static var permitted: Bool {
    #if os(iOS)
      guard UIApplication.shared.isProtectedDataAvailable else { return false }
    #endif
    return EKEventStore.authorizationStatus(for: .event) == .fullAccess
  }

  // Read directly from the device. Do not create a model, request access, reuse
  // a cached response, open an editor or obtain credentials in the action.
  static func read(day: Date, defaults: UserDefaults = .standard, preview: AgendaPolicy? = nil)
    -> AgendaReport?
  {
    let now = Date()
    let clock = Calendar.current
    let policy = preview ?? OwnerPreferences.voice(in: defaults)
    guard permitted, defaults.bool(forKey: "use-device-calendars"), policy.enabled,
      let evidence = OwnerPreferences.evidence(in: defaults),
      let range = AgendaReport.requestedDay(day, now: now, clock: clock)
    else { return nil }
    let store = EKEventStore()
    let outputs = OwnerPreferences.outputs(in: defaults)
    let reviews = OwnerPreferences.reviews(in: defaults)
    func sources() -> [EKCalendar]? {
      let selected = Set(defaults.stringArray(forKey: "device-calendars") ?? [])
      guard Set(policy.choices.keys).isSubset(of: selected) else { return nil }
      let included = store.calendars(for: .event).filter {
        policy.choices[$0.calendarIdentifier] != nil
      }
      let scopes = Dictionary(
        included.map { ($0.calendarIdentifier, DeviceRows.scope($0)) },
        uniquingKeysWith: { _, _ in "" })
      guard policy.permits(scopes, outputs: outputs) else { return nil }
      return included
    }
    guard let calendars = sources() else { return nil }
    let scopes = Dictionary(
      uniqueKeysWithValues: calendars.map { ($0.calendarIdentifier, DeviceRows.scope($0)) })
    let snapshot = DeviceRows.read(store, calendars: calendars, range: range, outputs: outputs)
    let (items, links) = OwnerPreferences.choices(
      reviews, defaults: defaults, entries: snapshot.entries)
    guard permitted, sources() != nil, defaults.bool(forKey: "use-device-calendars"),
      OwnerPreferences.evidence(in: defaults) == evidence,
      OwnerPreferences.outputs(in: defaults) == outputs,
      OwnerPreferences.reviews(in: defaults) == reviews,
      preview != nil || policy == OwnerPreferences.voice(in: defaults)
    else { return nil }
    return AgendaReport.make(
      entries: items, links: links, policy: policy, scopes: scopes,
      outputs: outputs, day: day, checked: now, now: Date(), complete: snapshot.invalid == 0,
      clock: clock)
  }
}

struct ReadSynthesisDay: AppIntent {
  static var title: LocalizedStringResource = "Read my Synthesis day"
  static var description = IntentDescription(
    "Read times and approved labels from selected calendars on this device.")
  static var authenticationPolicy: IntentAuthenticationPolicy = .requiresLocalDeviceAuthentication
  static var openAppWhenRun = false

  @Parameter(title: "Day") var day: Date?

  @MainActor func perform() async throws -> some IntentResult & ReturnsValue<String>
    & ProvidesDialog
  {
    let result = AgendaReader.read(day: day ?? Date())
    let text =
      result?.summary(clock: .current)
      ?? "Agenda unavailable. Check your selection in Synthesis Calendar."
    return .result(value: text, dialog: "\(text)")
  }
}

struct CalendarShortcuts: AppShortcutsProvider {
  static var appShortcuts: [AppShortcut] {
    AppShortcut(
      intent: ReadSynthesisDay(),
      phrases: [
        "Read my day in \(.applicationName)", "What's on my agenda in \(.applicationName)",
      ],
      shortTitle: "Read my Synthesis day", systemImageName: "calendar")
  }
}
