import EventKit
import SwiftUI

#if os(iOS)
  import EventKitUI
#endif

@MainActor final class DeviceCalendar: ObservableObject {
  enum Mode { case sample, device }
  @Published var mode: Mode = .sample
  @Published var entries: [CalendarEntry] = []
  @Published var date = InventedCalendar.date(16, 12)
  @Published var selected = Set<String>()
  @Published var available: [String: String] = [:]
  @Published var message: String?
  @Published private(set) var links: [String: String] = [:]
  @Published private(set) var voice: AgendaPolicy
  @Published private(set) var outputs: Set<String>
  @Published private(set) var scopes: [String: String] = [:]
  @Published private(set) var lastRefresh: Date?
  @Published private(set) var missing = 0
  private var reviews: [String: OwnerReview]
  @Published private(set) var observing: Bool
  let store = EKEventStore()
  private var originals: [String: EKEvent] = [:]
  private let defaults: UserDefaults
  init(defaults: UserDefaults = .standard) {
    self.defaults = defaults
    observing = !defaults.bool(forKey: "allow-original-edits")
    reviews = OwnerPreferences.reviews(in: defaults)
    voice = OwnerPreferences.voice(in: defaults)
    outputs = OwnerPreferences.outputs(in: defaults)
    if defaults.bool(forKey: "use-device-calendars"),
      EKEventStore.authorizationStatus(for: .event) == .fullAccess
    {
      mode = .device
      date = Date()
    }
    refresh()
  }
  func setObservation(_ enabled: Bool) {
    observing = enabled
    defaults.set(!enabled, forKey: "allow-original-edits")
  }
  var clock: Calendar { mode == .sample ? InventedCalendar.clock : Calendar.autoupdatingCurrent }
  var groups: [CalendarGroup] {
    CalendarIndex.group(
      entries.filter { selected.contains($0.calendarID) },
      linked: mode == .sample ? [:] : links, clock: clock)
  }
  private var preferenceKey: String { mode == .sample ? "sample-calendars" : "device-calendars" }
  func setCalendar(_ id: String, included: Bool) {
    if included { selected.insert(id) } else { selected.remove(id) }
    defaults.set(Array(selected), forKey: preferenceKey)
    if mode == .device {
      if !included && voice.choices[id] != nil { setVoice(AgendaPolicy()) }
      refresh()
    }
  }
  func connect() async {
    do {
      guard try await store.requestFullAccessToEvents() else {
        message = "You can enable Calendar access in Settings, or explore the sample."
        return
      }
      mode = .device
      date = Date()
      defaults.set(true, forKey: "use-device-calendars")
      refresh()
    } catch { message = error.localizedDescription }
  }
  func sample() {
    mode = .sample
    date = InventedCalendar.date(16, 12)
    defaults.set(false, forKey: "use-device-calendars")
    setVoice(AgendaPolicy())
    refresh()
  }
  func refresh() {
    entries = []
    links = [:]
    scopes = [:]
    originals = [:]
    lastRefresh = nil
    missing = 0
    if mode == .sample {
      entries = InventedCalendar.entries()
      available = Dictionary(
        entries.map { ($0.calendarID, $0.calendar) }, uniquingKeysWith: { a, _ in a })
      selected = Set(defaults.stringArray(forKey: preferenceKey) ?? Array(available.keys))
        .intersection(available.keys)
      return
    }
    guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else {
      available = [:]
      selected = []
      setVoice(AgendaPolicy())
      message = "Calendar access is off. You can enable it in Settings."
      return
    }
    guard let week = clock.dateInterval(of: .weekOfYear, for: date) else { return }
    let end = clock.date(byAdding: .day, value: 7, to: week.end) ?? week.end
    let calendars = store.calendars(for: .event).filter { $0.source != nil }
    available = Dictionary(
      calendars.map { ($0.calendarIdentifier, $0.source.title + " · " + $0.title) },
      uniquingKeysWith: { a, _ in a })
    scopes = Dictionary(
      calendars.map { ($0.calendarIdentifier, DeviceRows.scope($0)) },
      uniquingKeysWith: { _, _ in "" })
    let requested = Set(defaults.stringArray(forKey: preferenceKey) ?? [])
    selected = requested.intersection(available.keys)
    if voice.enabled
      && (!voice.permits(scopes, outputs: outputs)
        || !Set(voice.choices.keys).isSubset(of: selected))
    {
      setVoice(AgendaPolicy())
    }
    let data = DeviceRows.read(
      store, calendars: calendars.filter { selected.contains($0.calendarIdentifier) },
      range: DateInterval(start: week.start, end: end), outputs: outputs)
    missing = requested.subtracting(selected).count + data.invalid
    originals = data.items
    let (items, resolved) = OwnerPreferences.choices(
      reviews, defaults: defaults, entries: data.entries)
    entries = items
    links = resolved
    lastRefresh = Date()
  }

  func setOutput(_ id: String, enabled: Bool) {
    guard mode == .device, available[id] != nil else { return }
    if enabled {
      outputs.insert(id)
    } else {
      outputs.remove(id)
    }
    if voice.enabled { setVoice(AgendaPolicy()) }
    defaults.set(Array(outputs), forKey: OwnerPreferences.outputKey)
    refresh()
  }
  func preview(_ policy: AgendaPolicy, day: Date) -> AgendaReport? {
    AgendaReader.read(day: day, defaults: defaults, preview: policy)
  }
  func setVoice(_ policy: AgendaPolicy) {
    if !policy.enabled {
      defaults.removeObject(forKey: OwnerPreferences.voiceKey)
      voice = AgendaPolicy()
      return
    }
    guard mode == .device, policy.permits(scopes, outputs: outputs),
      Set(policy.choices.keys).isSubset(of: selected),
      let evidence = OwnerPreferences.evidence(in: defaults),
      let data = try? JSONEncoder().encode(
        OwnerPreferences.VoiceApproval(policy: policy, evidence: evidence))
    else { return }
    defaults.set(data, forKey: OwnerPreferences.voiceKey)
    voice = OwnerPreferences.voice(in: defaults)
  }
  func reviewed(_ entry: CalendarEntry) -> Bool { reviews[entry.id] != nil }
  private func record(_ choice: OwnerReview?, for entry: CalendarEntry) {
    guard mode == .device, entries.contains(entry) else { return }
    if voice.enabled { setVoice(AgendaPolicy()) }
    reviews[entry.id] = choice
    if let data = try? JSONEncoder().encode(reviews) {
      defaults.set(data, forKey: OwnerPreferences.reviewKey)
    }
    refresh()
  }
  func classify(_ entry: CalendarEntry, as action: OwnerReview.Action) {
    guard action != .link, entry.marker == nil,
      entry.kind == .uncertain || entry.kind == .appointment
    else { return }
    record(OwnerReview(action, entry: entry), for: entry)
  }
  func link(_ copy: CalendarEntry, to original: CalendarEntry) {
    guard entries.contains(original), copy.allowsLink, copy.kind != .agenda,
      copy.calendarID != original.calendarID, original.canOwn, original.kind != .localOnly,
      !links.values.contains(copy.id), original.start <= copy.start, copy.end <= original.end
    else { return }
    record(OwnerReview(.link, entry: copy, source: original), for: copy)
  }
  func unlink(_ copy: CalendarEntry) { record(nil, for: copy) }
  func edit(_ row: CalendarEntry) -> EKEvent? {
    guard !observing, mode == .device, EKEventStore.authorizationStatus(for: .event) == .fullAccess,
      entries.contains(row), row.canEdit, links[row.id] == nil, !outputs.contains(row.calendarID),
      let event = originals[row.id], event.calendar.allowsContentModifications,
      DeviceRows.entry(event)?.version == row.version
    else { return nil }
    return event
  }
}

#if os(iOS)
  struct OriginalEditor: UIViewControllerRepresentable {
    let event: EKEvent
    let store: EKEventStore
    let closed: () -> Void
    final class Coordinator: NSObject, EKEventEditViewDelegate {
      var closed: () -> Void
      init(_ closed: @escaping () -> Void) { self.closed = closed }
      func eventEditViewController(
        _ controller: EKEventEditViewController, didCompleteWith action: EKEventEditViewAction
      ) { closed() }
    }
    func makeCoordinator() -> Coordinator { Coordinator(closed) }
    func makeUIViewController(context: Context) -> EKEventEditViewController {
      makeController(delegate: context.coordinator)
    }
    func makeController(delegate: Coordinator) -> EKEventEditViewController {
      let controller = EKEventEditViewController()
      controller.eventStore = store
      controller.event = event
      controller.editViewDelegate = delegate
      return controller
    }
    func updateUIViewController(_ uiViewController: EKEventEditViewController, context: Context) {}
  }
#endif
