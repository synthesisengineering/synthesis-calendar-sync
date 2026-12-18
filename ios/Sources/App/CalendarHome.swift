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
  case agenda = "Agenda"
}
private struct Selected: Identifiable { let id: String }
private struct EditRequest: Identifiable {
  let id = UUID()
  let event: EKEvent
}
private let accent = Color(red: 0.09, green: 0.39, blue: 0.34)

struct CalendarHome: View {
  @EnvironmentObject private var model: DeviceCalendar
  @Environment(\.scenePhase) private var phase
  @State private var layout = CalendarView.day
  @State private var filters = false
  @State private var datePicker = false
  @State private var expanded = false
  @State private var selected: Selected?
  private var dayStart: Date { model.clock.startOfDay(for: model.date) }
  private var days: [Date] {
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
    let visible = model.groups
    NavigationStack {
      List {
        Section {
          HStack {
            Button {
              move(-1)
            } label: {
              Image(systemName: "chevron.left")
            }.accessibilityLabel("Previous period")
            Spacer()
            Button {
              datePicker = true
            } label: {
              Text(model.date, format: .dateTime.month(.wide).year()).font(.headline)
            }
            Spacer()
            Button {
              move(1)
            } label: {
              Image(systemName: "chevron.right")
            }.accessibilityLabel("Next period")
          }.buttonStyle(.borderless)
          Picker("Calendar view", selection: $layout) {
            ForEach(CalendarView.allCases, id: \.self) { Text($0.rawValue) }
          }.pickerStyle(.segmented)
          if layout == .day {
            HStack {
              ForEach(weekDays, id: \.self) { day in
                Button {
                  model.date = day
                } label: {
                  VStack(spacing: 5) {
                    Text(day, format: .dateTime.weekday(.narrow)).font(.caption)
                    Text(day, format: .dateTime.day()).bold()
                  }
                  .frame(maxWidth: .infinity).padding(.vertical, 6)
                  .foregroundStyle(
                    model.clock.isDate(day, inSameDayAs: model.date) ? Color.white : Color.primary
                  )
                  .background(
                    model.clock.isDate(day, inSameDayAs: model.date) ? accent : Color.clear,
                    in: RoundedRectangle(cornerRadius: 8))
                }.buttonStyle(.plain).accessibilityLabel(
                  day.formatted(date: .complete, time: .omitted))
              }
            }
          }
        }
        if model.mode == .device {
          if model.selected.isEmpty {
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
        ForEach(days, id: \.self) { day in
          let groups = rows(day, among: visible)
          if !groups.isEmpty || layout != .agenda {
            Section {
              if groups.isEmpty && !model.selected.isEmpty {
                Text("No events shown").foregroundStyle(.secondary)
              }
              ForEach(groups) { group in
                Button {
                  selected = Selected(id: group.id)
                } label: {
                  EventRow(
                    event: group.original, count: group.copies.count,
                    secondary: group.original.isMirror, review: group.needsReview,
                    invitationCount: group.invitations.count)
                }
                .buttonStyle(.plain).accessibilityIdentifier("event-" + group.id)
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
        if !model.selected.isEmpty && layout == .agenda
          && days.allSatisfy({ rows($0, among: visible).isEmpty })
        {
          Text("No events shown for these dates").foregroundStyle(.secondary)
        }
      }
      .navigationTitle("Synthesis Calendar").navigationBarTitleDisplayMode(.inline).toolbar {
        ToolbarItem(placement: .topBarLeading) {
          Button("Today") {
            model.date = model.mode == .sample ? InventedCalendar.date(16, 12) : Date()
          }
        }
        ToolbarItem(placement: .topBarTrailing) {
          Button {
            filters = true
          } label: {
            Image(systemName: "calendar.badge.checkmark")
          }.accessibilityLabel("Calendars and settings")
        }
      }
      .safeAreaInset(edge: .bottom) {
        if model.mode == .sample {
          HStack {
            Text("Invented calendars").font(.footnote)
            Spacer()
            Button("Use my calendars") { Task { await model.connect() } }
          }
          .padding(.horizontal).padding(.vertical, 9).background(.regularMaterial)
        }
      }
      .sheet(isPresented: $filters) {
        NavigationStack {
          List {
            if model.mode == .sample {
              Section {
                NavigationLink("Try My Agenda") { TuesdayAgenda() }
                  .accessibilityIdentifier("tuesday-agenda")
              }
            }
            Section("Display") { Toggle("Show availability copies", isOn: $expanded) }
            if model.mode == .device {
              Section {
                NavigationLink("My Agenda and Siri") { AgendaSettings(model: model) }
                Toggle(
                  "Read-only on this device",
                  isOn: Binding(
                    get: { model.observing }, set: { model.setObservation($0) }))
              } footer: {
                Text(
                  "Keep this on while reviewing Notion blocks. You can inspect and group copies here. Your desktop manages synchronization."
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
              if model.mode == .sample {
                Button("Use device calendars") { Task { await model.connect() } }
              } else {
                Button("Explore invented calendars") { model.sample() }
              }
            }
          }.navigationTitle("Calendars").toolbar { Button("Done") { filters = false } }
        }
      }
      .sheet(isPresented: $datePicker) {
        NavigationStack {
          DatePicker("Date", selection: $model.date, displayedComponents: .date).datePickerStyle(
            .graphical
          ).padding().navigationTitle("Go to date").toolbar {
            Button("Done") { datePicker = false }
          }
        }.presentationDetents([.medium, .large])
      }
      .sheet(item: $selected) { item in EventDetails(id: item.id).environmentObject(model) }
      .alert(
        "Calendar access",
        isPresented: Binding(get: { model.message != nil }, set: { if !$0 { model.message = nil } })
      ) {
        Button("OK") { model.message = nil }
      } message: {
        Text(model.message ?? "")
      }
    }.privacySensitive(model.mode == .device)
      .redacted(reason: model.mode == .device && phase != .active ? .privacy : [])
      .tint(accent).environment(\.timeZone, model.clock.timeZone)
      .onChange(of: model.date) { _, _ in model.refresh() }
      .onChange(of: phase) { _, value in if value == .active { model.refresh() } }
      .onReceive(NotificationCenter.default.publisher(for: .EKEventStoreChanged)) { _ in
        if model.mode == .device { model.refresh() }
      }
  }
  private var weekDays: [Date] {
    let start = model.clock.dateInterval(of: .weekOfYear, for: model.date)?.start ?? dayStart
    return (0..<7).compactMap { model.clock.date(byAdding: .day, value: $0, to: start) }
  }
  private func move(_ direction: Int) {
    if let next = model.clock.date(
      byAdding: .day, value: (layout == .day ? 1 : 7) * direction, to: model.date)
    {
      model.date = next
    }
  }
}
private struct EventRow: View {
  let event: CalendarEntry
  let count: Int
  let secondary: Bool
  var review = false
  var invitationCount = 0
  var body: some View {
    HStack(alignment: .top, spacing: 12) {
      RoundedRectangle(cornerRadius: 2).fill(secondary ? Color.secondary.opacity(0.55) : accent)
        .frame(width: 4)
      VStack(alignment: .leading, spacing: 4) {
        if event.allDay {
          Text("All day").font(.caption.weight(.semibold))
        } else {
          HStack(spacing: 3) {
            Text(event.start, style: .time)
            Text("–")
            Text(event.end, style: .time)
          }.font(.caption.weight(.semibold))
        }
        Text(event.title).font(secondary ? .subheadline : .headline)
        Text(event.calendar).font(.caption).foregroundStyle(.secondary)
        if review {
          Label("Review this occurrence", systemImage: "questionmark.circle").font(.caption)
        } else if event.kind != .appointment {
          Text(event.kind.label).font(.caption)
        }
        if invitationCount > 0 {
          Label("\(invitationCount + 1) invited accounts", systemImage: "person.2").font(.caption)
        }
        if count > 0 {
          Label(
            "\(count) availability \(count == 1 ? "copy" : "copies")", systemImage: "square.stack"
          ).font(.caption).foregroundStyle(.secondary)
        }
      }
      Spacer()
    }.padding(.vertical, 3).contentShape(Rectangle()).accessibilityElement(children: .combine)
  }
}
private struct EventDetails: View {
  let id: String
  @EnvironmentObject var model: DeviceCalendar
  @Environment(\.dismiss) var dismiss
  @State private var editor: EditRequest?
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
      Button("Edit original event") { editor = EditRequest(event: event) }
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
    NavigationStack {
      List {
        if let group {
          Section("Calendar event") {
            EventRow(event: group.original, count: 0, secondary: group.original.isMirror)
            if model.mode == .device { metadata(group.original) }
            if group.conflict {
              Text("Conflicting or missing evidence. We kept this item separate.")
            }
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
        Button("Done") { dismiss() }
      }
      .sheet(item: $editor, onDismiss: { model.refresh() }) { request in
        OriginalEditor(event: request.event, store: model.store) { editor = nil }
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
                  dismiss()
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
