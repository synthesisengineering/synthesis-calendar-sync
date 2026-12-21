import EventKit
import SwiftUI
import UIKit

@main struct CalendarSyncApp: App {
  @StateObject private var model = DeviceCalendar()
  var body: some Scene { WindowGroup { CalendarHome().environmentObject(model) } }
}
private enum CalendarView: String, CaseIterable {
  case day = "Day"
  case week = "Week"
  case month = "Month"
  case agenda = "Agenda"
}

private struct EditRequest: Identifiable {
  let id = UUID()
  let event: EKEvent
}

private struct SuggestionStatus: View {
  @Environment(\.scenePhase) private var phase
  @State private var available = false

  var body: some View {
    Text(
      available
        ? "Apple Intelligence uses the title of the event you open on this device. Suggestions never change events or availability."
        : "Suggestions use Apple Intelligence when available on this device. Your calendar works without it."
    )
    .task(id: phase) {
      guard phase == .active else { return }
      // Keep model discovery off the main actor. The switch must work even
      // while the system is determining whether a model is available.
      let ready = await Task.detached(priority: .utility) { TitleSuggestions.available }.value
      guard !Task.isCancelled else { return }
      available = ready
    }
  }
}

struct CalendarHome: View {
  @EnvironmentObject private var model: DeviceCalendar
  @Environment(\.scenePhase) private var phase
  @State private var layout = CalendarView.day
  @State private var filters = false
  @AppStorage("privateTitleSuggestions") private var privateSuggestions = true
  @State private var search = ""
  @State private var reviewOnly = false
  @State private var choosingCalendar = false
  @State private var enableEditing = false
  @State private var datePicker = false
  @State private var expanded = false
  @State private var selectedID: String?
  @State private var compactColumn: NavigationSplitViewColumn = .sidebar
  @State private var columns: NavigationSplitViewVisibility = .all
  @State private var editor: EditRequest?
  @Environment(\.dynamicTypeSize) private var typeSize
  @Environment(\.horizontalSizeClass) private var sizeClass
  @State private var returnToTimeline = false

  private func show(_ id: String? = nil, fromTimeline: Bool = false) {
    returnToTimeline = fromTimeline
    selectedID = id
    compactColumn = .detail
  }

  private func backToSchedule() {
    selectedID = nil
    returnToTimeline = false
    compactColumn = .sidebar
    columns = .all
  }
  private var dayStart: Date { model.clock.startOfDay(for: model.date) }
  private var days: [Date] {
    if layout == .month { return DaySchedule.monthDays(containing: model.date, clock: model.clock) }
    let base =
      layout == .week
      ? model.clock.dateInterval(of: .weekOfYear, for: model.date)?.start ?? dayStart : dayStart
    return (0..<(layout == .day ? 1 : 7)).compactMap {
      model.clock.date(byAdding: .day, value: $0, to: base)
    }
  }
  private func rows(_ day: Date, among groups: [CalendarGroup]) -> [CalendarGroup] {
    guard let next = model.clock.date(byAdding: .day, value: 1, to: day) else { return [] }
    return groups.filter { $0.original.start < next && $0.original.end > day }
  }
  var body: some View {
    let visible = DaySchedule.search(search, in: model.groups).filter {
      !reviewOnly || $0.needsReview
    }
    let selection = DaySchedule.resolve(id: selectedID, in: visible, days: days, clock: model.clock)
    NavigationSplitView(columnVisibility: $columns, preferredCompactColumn: $compactColumn) {
      schedule(visible)
        .navigationSplitViewColumnWidth(min: 310, ideal: 375, max: 510)
    } detail: {
      if model.mode == .setup {
        ContentUnavailableView(
          model.reconnecting ? "Reconnect your calendars" : "Your calendar",
          systemImage: "calendar",
          description: Text("Select calendars in the schedule to see your day here."))
      } else if let selection {
        EventDetails(id: selection.id, editor: $editor) {
          if returnToTimeline { show() } else { backToSchedule() }
        }
        .id(selection.id)
      } else {
        DayTimeline(
          day: model.date, groups: visible, clock: model.clock,
          live: model.mode == .device,
          incomplete: model.missing > 0 || model.selected.isEmpty || !search.isEmpty || reviewOnly,
          moveDay: { delta in
            if let next = model.clock.date(byAdding: .day, value: delta, to: model.date) {
              model.date = next
            }
          },
          open: { show($0, fromTimeline: true) }
        )
        .id(dayStart)
        .navigationTitle(model.mode == .sample ? "Sample timeline" : "Day timeline")
        .navigationBarTitleDisplayMode(.inline)
      }
    }
    .navigationSplitViewStyle(.balanced)
    .sheet(item: $editor, onDismiss: { model.refresh() }) { request in
      OriginalEditor(event: request.event, store: model.store) { editor = nil }
        .interactiveDismissDisabled()
    }
    .onChange(of: selection?.id) { _, current in
      if current == nil && selectedID != nil { backToSchedule() }
    }
    .onChange(of: compactColumn) { _, column in
      if column == .sidebar { selectedID = nil }
    }
    .onChange(of: model.mode) { _, mode in
      backToSchedule()
      search = ""
      reviewOnly = false
      if mode == .device && model.selected.isEmpty && !model.available.isEmpty {
        filters = true
      } else if mode == .setup {
        filters = false
      }
    }
    .onChange(of: layout) { _, _ in backToSchedule() }
    .sheet(isPresented: $filters) { settings }
    .sheet(isPresented: $datePicker) {
      NavigationStack {
        DatePicker("Date", selection: $model.date, displayedComponents: .date).datePickerStyle(
          .graphical
        ).padding().navigationTitle("Go to date").toolbar {
          Button("Done") { datePicker = false }
        }
      }.presentationDetents([.medium, .large])
    }
    .alert(
      "Calendar access",
      isPresented: Binding(get: { model.message != nil }, set: { if !$0 { model.message = nil } })
    ) {
      Button("OK") { model.message = nil }
    } message: {
      Text(model.message ?? "")
    }
    .privacySensitive(model.mode == .device)
    .redacted(reason: model.mode == .device && phase != .active ? .privacy : [])
    .tint(accent).environment(\.timeZone, model.clock.timeZone)
    .onChange(of: model.date) { _, _ in
      if selectedID != nil { backToSchedule() }
      model.refresh()
    }
    .onChange(of: phase) { _, value in if value == .active { model.resume() } }
    .onReceive(
      NotificationCenter.default.publisher(for: UIApplication.significantTimeChangeNotification)
    ) { _ in
      if phase == .active { model.resume() }
    }
    .onReceive(NotificationCenter.default.publisher(for: .EKEventStoreChanged)) { _ in
      if model.mode == .device { model.refresh() }
    }
  }

  private var settings: some View {
    NavigationStack {
      List {
        if model.mode == .sample {
          Section {
            NavigationLink("Try My Agenda") { TuesdayAgenda() }
              .accessibilityIdentifier("tuesday-agenda")
          }
        }
        Section("Display") {
          Toggle("Show availability copies", isOn: $expanded)
          if model.mode == .device {
            Toggle("Only items needing review", isOn: $reviewOnly)
          }
        }
        Section {
          Toggle("Private category suggestions", isOn: $privateSuggestions)
            .accessibilityIdentifier("private-title-suggestions")
        } footer: {
          if privateSuggestions {
            SuggestionStatus()
          } else {
            Text("Private suggestions are off. Calendar won’t use event titles to suggest categories.")
              .accessibilityIdentifier("private-title-suggestions-off")
          }
        }
        if model.mode == .device {
          Section {
            NavigationLink("My Agenda and Siri") { AgendaSettings(model: model) }
            Toggle(
              "Read-only on this device",
              isOn: Binding(
                get: { model.observing }, set: { model.setObservation($0) }))
          } footer: {
            Text(
              "Turn off read-only mode to create and edit original events. You can review and group busy time in either mode. The desktop handles synchronization."
            )
          }
        }
        Section("Calendars") {
          ForEach(model.available.keys.sorted(), id: \.self) { key in
            Toggle(
              model.available[key] ?? key,
              isOn: Binding(
                get: { model.selected.contains(key) },
                set: { model.setCalendar(key, included: $0) }))
          }
        }
        Section {
          if model.mode != .device {
            Button("Use device calendars") { Task { await model.connect() } }
          }
          if model.mode != .sample {
            Button("Explore invented calendars") {
              filters = false
              model.sample()
            }
          }
        }
        Section("Privacy and help") {
          Text(
            "Events are read on this device. Saved changes go to your calendar provider. Review choices stay here. The optional Siri action uses the calendars and labels you approve."
          )
          .font(.footnote).foregroundStyle(.secondary)
          if let privacy = URL(
            string:
              "https://github.com/synthesisengineering/synthesis-calendar-sync/blob/docs/mac-app-store/docs/mac-privacy.md#iphone-and-ipad"
          ) {
            Link("Privacy policy", destination: privacy)
          }
          if let help = URL(
            string:
              "https://github.com/synthesisengineering/synthesis-calendar-sync/blob/docs/mac-app-store/docs/mac-support.md#iphone-and-ipad"
          ) {
            Link("Calendar help", destination: help)
          }
        }
      }.navigationTitle("Calendars").toolbar { Button("Done") { filters = false } }
    }
  }

  @ViewBuilder private func schedule(_ visible: [CalendarGroup]) -> some View {
    if model.mode == .setup {
      scheduleList(visible)
    } else {
      scheduleList(visible)
        .searchable(
          text: $search, placement: .navigationBarDrawer(displayMode: .automatic),
          prompt: "Events, calendars or organizer")
    }
  }

  private var scheduleTitle: String {
    if typeSize.isAccessibilitySize && model.mode == .sample { return "Sample" }
    return sizeClass == .regular ? "Calendar" : "Synthesis Calendar"
  }

  private func scheduleList(_ visible: [CalendarGroup]) -> some View {
    List {
      if model.mode != .setup {
        Section {
          HStack {
            Button {
              move(-1)
            } label: {
              Image(systemName: "chevron.left").frame(minWidth: 44, minHeight: 44)
            }.accessibilityLabel("Previous period").keyboardShortcut(
              .leftArrow, modifiers: .command)
            Spacer()
            Button {
              datePicker = true
            } label: {
              if layout == .day && typeSize.isAccessibilitySize {
                Text(model.date, format: .dateTime.weekday(.abbreviated).month(.abbreviated).day())
                  .font(.headline)
                  .accessibilityLabel(
                    Text(model.date, format: .dateTime.weekday(.wide).month(.wide).day().year())
                  )
                  .accessibilityHint("Choose another date")
              } else {
                Text(model.date, format: .dateTime.month(.wide).year()).font(.headline)
              }
            }
            Spacer()
            Button {
              move(1)
            } label: {
              Image(systemName: "chevron.right").frame(minWidth: 44, minHeight: 44)
            }.accessibilityLabel("Next period").keyboardShortcut(.rightArrow, modifiers: .command)

          }.buttonStyle(.borderless)
          Picker("Calendar view", selection: $layout) {
            ForEach(CalendarView.allCases, id: \.self) { Text($0.rawValue) }
          }.pickerStyle(.segmented)
          if layout == .day && !typeSize.isAccessibilitySize {
            ViewThatFits(in: .horizontal) {
              dayStrip
              ScrollView(.horizontal) { dayStrip }
            }
          }
        }
      }
      if model.mode == .setup {
        Section {
          Label(
            model.reconnecting ? "Reconnect your calendars" : "Your day, in one place",
            systemImage: "calendar.badge.clock"
          ).font(.headline)
          if model.reconnecting {
            Button("Open Settings") {
              if let url = URL(string: UIApplication.openSettingsURLString) {
                UIApplication.shared.open(url)
              }
            }
          } else {
            Button("Use my calendars") { Task { await model.connect() } }
              .accessibilityIdentifier("connect-calendars")
          }
          Button("Explore invented calendars") { model.sample() }
            .accessibilityIdentifier("try-sample")
        } footer: {
          Text(
            model.reconnecting
              ? "Calendar access is off. Restore access in Settings to see your schedule."
              : "Choose the calendars to show. You can review your schedule before enabling edits."
          ).foregroundStyle(.secondary)
        }
      }
      if model.mode == .device {
        if model.available.isEmpty {
          ContentUnavailableView(
            "No device calendars", systemImage: "calendar.badge.exclamationmark",
            description: Text("Add a calendar in Apple Calendar, then return here."))
        } else if model.selected.isEmpty {
          Button("Choose calendars to show") { filters = true }
        }
        if model.missing > 0 {
          Label(
            "Incomplete read · \(model.missing) missing or unverified",
            systemImage: "exclamationmark.triangle")
        }
        if model.entries.contains(where: { $0.kind == .legacy }) {
          Text(
            "Possible older copies. Another calendar service may still be blocking time. Review on the desktop before turning on sync."
          )
          .font(.footnote)
        }
        if let checked = model.lastRefresh, !model.selected.isEmpty {
          HStack {
            Text("On this device")
            Text(checked, style: .time)
            Spacer()
            Button("Refresh") { model.refresh() }
          }.font(.footnote).foregroundStyle(.secondary)
        }
      }
      if reviewOnly || !search.isEmpty {
        Button("Show full schedule") {
          search = ""
          reviewOnly = false
        }
        .accessibilityHint("Clears the search and review filter.")
      }
      if layout == .month {
        Section {
          MonthDates(month: days, clock: model.clock, date: $model.date, groups: visible)
        }
      }
      ForEach(layout == .month && search.isEmpty && !reviewOnly ? [dayStart] : days, id: \.self) {
        day in
        let groups = rows(day, among: visible)
        if !groups.isEmpty || (layout != .agenda && !reviewOnly && search.isEmpty) {
          Section {
            if groups.isEmpty && !model.selected.isEmpty {
              Text("No events shown").foregroundStyle(.secondary)
            }
            ForEach(groups) { group in
              Button {
                show(group.id)
              } label: {
                EventRow(
                  event: group.original, count: group.copies.count,
                  secondary: group.original.isMirror, review: group.needsReview,
                  invitationCount: group.invitations.count)
              }
              .buttonStyle(.plain).accessibilityIdentifier("event-" + group.id)
              .listRowBackground(selectedID == group.id ? accent.opacity(0.13) : nil)
              if expanded {
                ForEach(group.copies) { copy in
                  EventRow(event: copy, count: 0, secondary: true).padding(.leading, 12)
                }
              }
            }
          } header: {
            Text(day, format: .dateTime.weekday(.wide).month().day())
          }
        }
      }
      if !model.selected.isEmpty && (layout == .agenda || reviewOnly || !search.isEmpty)
        && days.allSatisfy({ rows($0, among: visible).isEmpty })
      {
        Text(
          reviewOnly || !search.isEmpty
            ? "No matches in this period" : "No events shown for these dates"
        ).foregroundStyle(.secondary)
      }
      if model.mode == .sample && typeSize.isAccessibilitySize {
        Section("Invented calendars") {
          Button("Use my calendars") { Task { await model.connect() } }
        }
      }
    }
    .listStyle(.insetGrouped)
    .alert("Enable editing on this device?", isPresented: $enableEditing) {
      Button("Enable editing") {
        model.setObservation(false)
        newEvent()
      }
      Button("Cancel", role: .cancel) {}
    } message: {
      Text(
        "You can create and edit events on writable calendars. You’ll review the details before saving. Turn read-only mode back on in Calendars and settings."
      )
    }
    .confirmationDialog(
      "New event · Choose a calendar", isPresented: $choosingCalendar, titleVisibility: .visible
    ) {
      ForEach(model.destinations, id: \.self) { id in
        Button(model.available[id] ?? "Calendar") { compose(id) }
      }
      Button("Cancel", role: .cancel) {}
    }
    .navigationTitle(scheduleTitle).navigationBarTitleDisplayMode(.inline).toolbar {
      ToolbarItem(placement: .topBarLeading) {
        if model.mode != .setup {
          Button("Today") {
            backToSchedule()
            model.date = model.mode == .sample ? InventedCalendar.date(16, 12) : Date()
          }.keyboardShortcut("t", modifiers: .command)
        }
      }
      ToolbarItemGroup(placement: .topBarTrailing) {
        if model.mode == .device {
          Button(action: newEvent) { Image(systemName: "plus") }
            .accessibilityLabel("New event").keyboardShortcut("n", modifiers: .command)
        }
        if model.mode != .setup {
          Button {
            show()
          } label: {
            Image(systemName: "clock")
          }.accessibilityLabel("Show day timeline").keyboardShortcut(
            "t", modifiers: [.command, .shift])
        }
        Button {
          filters = true
        } label: {
          Image(systemName: "calendar.badge.checkmark")
        }.accessibilityLabel("Calendars and settings")
      }
    }
    .safeAreaInset(edge: .bottom) {
      if model.mode == .sample && !typeSize.isAccessibilitySize {
        HStack {
          Text("Invented calendars").font(.footnote)
          Spacer()
          Button("Use my calendars") { Task { await model.connect() } }
        }
        .padding(.horizontal).padding(.vertical, 9).background(.regularMaterial)
      }
    }
  }

  private func newEvent() {
    guard model.mode == .device else { return }
    if model.selected.isEmpty {
      filters = true
    } else if model.writableSelection.isEmpty {
      model.message =
        "Choose a writable calendar in Calendars and settings. Agenda outputs cannot take new events."
    } else if model.observing {
      enableEditing = true
    } else if model.destinations.count == 1, let only = model.destinations.first {
      compose(only)
    } else {
      choosingCalendar = true
    }
  }

  private func compose(_ id: String) {
    guard let draft = model.draft(in: id) else {
      model.refresh()
      model.message = "That calendar is unavailable. Select a writable calendar to continue."
      return
    }
    editor = EditRequest(event: draft)
  }

  private var dayStrip: some View {
    HStack(spacing: 2) {
      ForEach(weekDays, id: \.self) { day in
        let selected = model.clock.isDate(day, inSameDayAs: model.date)
        Button {
          backToSchedule()
          model.date = day
        } label: {
          VStack(spacing: 4) {
            Text(day, format: .dateTime.weekday(.narrow)).font(.caption)
            Text(day, format: .dateTime.day()).bold()
          }
          .fixedSize().frame(minWidth: 34, maxWidth: .infinity, minHeight: 46)
          .foregroundStyle(selected ? Color.white : Color.primary)
          .background(selected ? accent : Color.clear, in: RoundedRectangle(cornerRadius: 9))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(day, format: .dateTime.weekday(.wide).month(.wide).day().year()))
        .accessibilityAddTraits(selected ? .isSelected : [])
      }
    }
  }

  private var weekDays: [Date] {
    let start = model.clock.dateInterval(of: .weekOfYear, for: model.date)?.start ?? dayStart
    return (0..<7).compactMap { model.clock.date(byAdding: .day, value: $0, to: start) }
  }
  private func move(_ direction: Int) {
    if let next = model.clock.date(
      byAdding: layout == .month ? .month : .day,
      value: (layout == .day || layout == .month ? 1 : 7) * direction, to: model.date)
    {
      backToSchedule()
      model.date = next
    }
  }
}

private struct MonthDates: View {
  let month: [Date]
  let clock: Calendar
  @Binding var date: Date
  let groups: [CalendarGroup]
  @Environment(\.dynamicTypeSize) private var typeSize

  private func events(on day: Date) -> Int {
    guard let range = clock.dateInterval(of: .day, for: day) else { return 0 }
    return groups.filter { $0.original.start < range.end && $0.original.end > range.start }.count
  }

  var body: some View {
    if typeSize.isAccessibilitySize {
      DatePicker("Selected date", selection: $date, displayedComponents: .date)
    } else if let beginning = month.first {
      let indent = (clock.component(.weekday, from: beginning) - clock.firstWeekday + 7) % 7
      LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 0), count: 7), spacing: 3)
      {
        ForEach(0..<7, id: \.self) { index in
          Text(clock.veryShortStandaloneWeekdaySymbols[(index + clock.firstWeekday - 1) % 7])
            .font(.caption).foregroundStyle(.secondary).accessibilityHidden(true)
        }
        ForEach(0..<indent, id: \.self) { _ in Color.clear.accessibilityHidden(true) }
        ForEach(month, id: \.self) { day in
          let count = events(on: day)
          let chosen = clock.isDate(day, inSameDayAs: date)
          Button {
            date = day
          } label: {
            VStack(spacing: 3) {
              Text(day, format: .dateTime.day()).font(.callout.weight(chosen ? .bold : .regular))
                .minimumScaleFactor(0.7)
              Capsule().fill(chosen ? Color.white : accent)
                .frame(width: CGFloat(min(count, 4)) * 4, height: 3)
            }
            .foregroundStyle(chosen ? Color.white : .primary)
            .frame(maxWidth: .infinity, minHeight: 44)
            .background(chosen ? accent : .clear, in: RoundedRectangle(cornerRadius: 10))
            .contentShape(Rectangle())
          }
          .buttonStyle(.plain)
          .accessibilityLabel(Text(day, format: .dateTime.weekday(.wide).month(.wide).day().year()))
          .accessibilityValue(Text("\(count) events shown"))
          .accessibilityAddTraits(chosen ? .isSelected : [])
          .accessibilityIdentifier("month-day-\(clock.component(.day, from: day))")
        }
      }
    }
  }
}

/// Read through the selected EventKit object. Never persist notes or participants
/// in the occurrence index or pass them to the spoken agenda.
private struct OriginalInformation: View {
  let event: EKEvent
  private func reply(_ participant: EKParticipant) -> String {
    switch participant.participantStatus {
    case .accepted: return "Going"
    case .tentative: return "Maybe"
    case .declined: return "Declined"
    case .pending: return "Awaiting reply"
    case .delegated: return "Delegated"
    case .completed: return "Completed"
    case .inProcess: return "In progress"
    default: return "Unknown"
    }
  }
  var body: some View {
    if let room = event.location, !room.isEmpty {
      Section("Location") { Text(verbatim: room).textSelection(.enabled) }
    }
    if let url = event.url, let scheme = url.scheme?.lowercased(),
      ["https", "http"].contains(scheme), let host = url.host, !host.isEmpty
    {
      Section("Event link") {
        Link(destination: url) { Label(host, systemImage: "arrow.up.right.square") }
      }
    }
    if let guests = event.attendees, !guests.isEmpty {
      Section("Guests · \(guests.count)") {
        ForEach(Array(guests.enumerated()), id: \.offset) { _, guest in
          LabeledContent {
            Text(reply(guest)).foregroundStyle(.secondary)
          } label: {
            Text(
              verbatim: guest.isCurrentUser
                ? "You"
                : (guest.name
                  ?? guest.url.absoluteString.replacingOccurrences(of: "mailto:", with: "")))
          }
        }
      }
    }
    if let note = event.notes, !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
      Section("Notes") { Text(verbatim: note).textSelection(.enabled) }
    }
    if !event.isAllDay, let zone = event.timeZone {
      Section("Event time zone") {
        Text(verbatim: zone.identifier.replacingOccurrences(of: "_", with: " "))
      }
    }
  }
}

private struct EventDetails: View {
  let id: String
  @AppStorage("privateTitleSuggestions") private var privateSuggestions = true
  @Environment(\.scenePhase) private var phase
  @State private var hint: (version: String, label: String)?
  @EnvironmentObject var model: DeviceCalendar
  @Binding var editor: EditRequest?
  let done: () -> Void
  @State private var choosingOriginal = false
  private var group: CalendarGroup? { model.groups.first { $0.id == id } }
  @ViewBuilder private func metadata(_ entry: CalendarEntry) -> some View {
    LabeledContent("Evidence", value: entry.kind.label)
    LabeledContent("Availability", value: entry.busy.map { $0 ? "Busy" : "Free" } ?? "Unknown")
    if let organizer = entry.organizer {
      LabeledContent("Organizer", value: organizer)
    }
    if entry.attendance != .none {
      LabeledContent("Response", value: entry.attendance.rawValue.capitalized)
    }
    if entry.isMirror || entry.kind.review {
      Text(
        "Device copy. Creator, privacy and audience are unverified. Check the destination to see who can read the title."
      )
      .font(.footnote).foregroundStyle(.secondary)
    }
    if let refreshed = model.lastRefresh {
      LabeledContent("Device read") { Text(refreshed, style: .time) }
    }
  }
  @ViewBuilder private func editButton(_ entry: CalendarEntry) -> some View {
    if let event = model.edit(entry) {
      if entry.recurring {
        Text("Check the date in Apple’s editor and choose which occurrences to change.")
          .font(.footnote)
      }
      if entry.hasGuests {
        Text("Check the selected account. Saving invitation changes may notify guests.")
          .font(.footnote)
      }
      Button("Edit original event") {
        guard let current = model.edit(entry), current === event else {
          model.refresh()
          model.message = "This event changed. Check its current details and try again."
          return
        }
        editor = EditRequest(event: current)
      }
    }
  }
  @ViewBuilder private func decisions(_ group: CalendarGroup) -> some View {
    let entry = group.original
    if entry.kind.review {
      Section("Check busy time") {
        Text(
          "This may be someone’s reservation or an older copy. We left it alone. Other calendars may have gaps."
        )
        ForEach(model.selected.subtracting(model.outputs).sorted(), id: \.self) { key in
          if key != entry.calendarID, let name = model.available[key] {
            let gap = CalendarIndex.uncoveredMinutes(entry, on: key, in: model.entries)
            LabeledContent(
              name,
              value: (model.missing == 0 ? gap : nil).map {
                $0 == 0 ? "Covered here" : "\($0) min unprotected"
              } ?? "Unknown")
          }
        }
      }
    }
    if entry.kind != .agenda {
      Section {
        if model.reviewed(entry) {
          Button("Undo local decision") { model.unlink(entry) }
        } else if entry.marker == nil && (entry.kind == .uncertain || entry.kind == .appointment) {
          if entry.kind == .uncertain {
            Button("My reservation") { model.classify(entry, as: .reservation) }
          }
          Button("Keep only here") { model.classify(entry, as: .here) }
        }
        if entry.allowsLink && group.copies.isEmpty && !model.reviewed(entry) {
          Button("Copy of another event…") { choosingOriginal = true }
        }
      } header: {
        Text("On this device")
      } footer: {
        Text(
          "Decisions affect this occurrence here and turn off the spoken agenda for review. The desktop manages sync. No calendar event changes."
        )
      }
    }
  }
  var body: some View {
    List {
      if let group {
        Section("Calendar event") {
          EventRow(event: group.original, count: 0, secondary: group.original.isMirror)
          if model.mode == .device { metadata(group.original) }
          if privateSuggestions, !group.conflict, group.original.suggestible,
            let hint, hint.version == group.original.version
          {
            LabeledContent("Private suggestion", value: hint.label)
              .accessibilityHint("Only visible to you. Availability is unchanged.")
          }
          if group.conflict {
            Text("Conflicting or missing evidence. We kept this item separate.")
          }
        }
        .task(id: privateSuggestions && phase == .active && !group.conflict
          ? group.original.version : nil)
        {
          hint = nil
          let event = group.original
          guard privateSuggestions, phase == .active, !group.conflict, event.suggestible,
            let category = try? await TitleSuggestions.category(event.title),
            let label = category.label, !Task.isCancelled
          else { return }
          hint = (event.version, label)
        }
        if model.mode == .device, !group.conflict, let event = model.details(group.original) {
          OriginalInformation(event: event)
        }
        if !group.invitations.isEmpty {
          Section("Same invitation on other accounts") {
            ForEach(group.invitations) { invitation in
              EventRow(event: invitation, count: 0, secondary: false)
              metadata(invitation)
              editButton(invitation)
            }
          }
        }
        if !group.copies.isEmpty {
          Section("Availability copies") {
            ForEach(group.copies) { copy in
              EventRow(event: copy, count: 0, secondary: true)
              if model.mode == .device { metadata(copy) }
              if model.links[copy.id] != nil { Button("Unlink this copy") { model.unlink(copy) } }
            }
          }
        }
        if model.mode == .device {
          decisions(group)
          if !group.conflict {
            Section {
              editButton(group.original)
            }
          }
        }
      } else {
        Text("The event moved or is no longer visible.")
      }
    }.navigationTitle("Event details").navigationBarTitleDisplayMode(.inline).toolbar {
      Button("Done", action: done).keyboardShortcut(.cancelAction)
    }
    .sheet(isPresented: $choosingOriginal) {
      NavigationStack {
        List {
          if let original = group?.original {
            let candidates = model.entries.filter {
              $0.id != original.id && $0.canOwn && $0.kind != .localOnly
                && $0.calendarID != original.calendarID && model.links[$0.id] == nil
                && $0.start <= original.start && $0.end >= original.end
            }
            if candidates.isEmpty { Text("No other original occupies this interval.") }
            ForEach(candidates) { candidate in
              Button {
                model.link(original, to: candidate)
                choosingOriginal = false
                done()
              } label: {
                EventRow(event: candidate, count: 0, secondary: false)
              }
            }
          }
        }.navigationTitle("Choose the original").toolbar {
          Button("Cancel") { choosingOriginal = false }
        }
      }
    }
  }
}

private struct TuesdayAgenda: View {
  @State private var confirmHold = true
  @State private var includeAdvisory = true

  var body: some View {
    let example = TuesdayExample(confirmHold: confirmHold, includeAdvisory: includeAdvisory)
    List {
      Section {
        Toggle("Treat Hold as my reservation", isOn: $confirmHold)
        Toggle("Include Advisory in the action", isOn: $includeAdvisory)
      } header: {
        Text("Tuesday, March 16, 2027 · Eastern")
      } footer: {
        Text("Invented events. These switches affect this preview only.")
      }
      Section("Owner view") {
        ForEach(example.groups) { group in
          let event = group.original
          if group.copies.isEmpty {
            EventRow(event: event, count: 0, secondary: false, review: group.needsReview)
            if group.needsReview {
              Text("Hold stays busy on Work. It is omitted from the action until reviewed.")
                .font(.footnote).foregroundStyle(.secondary)
            }
          } else {
            DisclosureGroup {
              ForEach(group.copies) { copy in
                EventRow(event: copy, count: 0, secondary: true)
                Text(
                  "Simulated · Private · Created by \(copy.calendar) · No guests, notes or reminders"
                )
                .font(.caption).foregroundStyle(.secondary)
              }
              if group.copies.contains(where: { $0.end < event.end }) {
                Text(
                  "The project meeting covers the last half hour on Personal. On Work the same Busy block covers both commitments."
                )
                .font(.footnote)
              }
            } label: {
              EventRow(event: event, count: group.copies.count, secondary: false)
            }
          }
        }
      }
      Section("Read my Synthesis day") {
        if let report = example.report {
          Text(report.summary(clock: example.clock))
            .accessibilityIdentifier("tuesday-answer")
        }
      }
    }
    .navigationTitle("My Agenda")
    .environment(\.timeZone, example.clock.timeZone)
  }
}
