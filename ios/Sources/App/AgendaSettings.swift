import SwiftUI

/// Separate, opt-in disclosure for Shortcuts. Never offer raw event titles.
struct AgendaSettings: View {
  @ObservedObject var model: DeviceCalendar
  @State private var draft = AgendaPolicy()
  @State private var sample: AgendaReport?
  @State private var failed = false

  private var labels: [CalendarEntry] {
    model.entries.filter {
      draft.choices[$0.calendarID] != nil && $0.canOwn && $0.kind != .localOnly
        && model.clock.isDate($0.start, inSameDayAs: model.date)
    }.sorted { $0.start < $1.start }
  }
  private var date: Date {
    let now = Date()
    return AgendaReport.requestedDay(model.date, now: now, clock: model.clock) == nil
      ? now : model.date
  }
  private var configured: Bool {
    draft.permits(model.scopes, outputs: model.outputs)
      && Set(draft.choices.keys).isSubset(of: model.selected)
  }

  var body: some View {
    Form {
      Section {
        Label(
          model.voice.enabled ? "Action enabled" : "Action off",
          systemImage: model.voice.enabled ? "checkmark.shield" : "lock")
        if model.voice.enabled {
          Button("Turn off and clear selection", role: .destructive) {
            draft = AgendaPolicy()
            model.setVoice(draft)
          }
        }
      } header: {
        Text("Read my Synthesis day")
      } footer: {
        Text(
          "This action requires device authentication. Editing the selection turns it off until you approve a new preview. Other Siri questions can use other calendars. A shortcut can save or share its result."
        )
      }
      Section {
        ForEach(model.selected.sorted(), id: \.self) { id in
          if let name = model.available[id] {
            VStack(alignment: .leading) {
              Text(name).font(.headline)
              Toggle(
                "Already an agenda output",
                isOn: Binding(
                  get: { model.outputs.contains(id) },
                  set: { value in
                    model.setOutput(id, enabled: value)
                    draft.allow(id, scope: "", label: .exclude)
                  }))
              if !model.outputs.contains(id) {
                Picker(
                  "Spoken label",
                  selection: Binding(
                    get: { draft.choices[id]?.label ?? .exclude },
                    set: { draft.allow(id, scope: model.scopes[id] ?? "", label: $0) })
                ) {
                  ForEach(AgendaLabel.allCases) { Text($0.rawValue).tag($0) }
                }
              }
            }
          }
        }
        if model.selected.isEmpty { Text("Select calendars in the previous screen.") }
      } header: {
        Text("Allowed calendars")
      } footer: {
        Text(
          "Every calendar starts excluded. Mark existing agenda outputs to keep them out of the action and local edits. Nothing is written to a calendar."
        )
      }
      if !labels.isEmpty && model.clock.isDate(date, inSameDayAs: model.date) {
        Section("Change a label for this date") {
          ForEach(labels) { entry in
            VStack(alignment: .leading) {
              Text(entry.title)
              Text(entry.calendar).font(.caption).foregroundStyle(.secondary)
              Picker(
                selection: Binding(
                  get: { draft.overrides[entry.id]?.label },
                  set: { draft.choose(entry, label: $0) })
              ) {
                Text("Calendar default").tag(AgendaLabel?.none)
                ForEach(AgendaLabel.allCases) { Text($0.rawValue).tag(Optional($0)) }
              } label: {
                Text(entry.start, style: .time)
              }
            }
          }
        }
      }
      Section {
        Button("Preview \(date.formatted(date: .abbreviated, time: .omitted))") {
          sample = model.preview(draft, day: date)
          failed = sample == nil
        }.disabled(!configured)
        if failed || (draft.enabled && !configured) {
          Text("Preview unavailable. Check access and calendar selections.")
          Button("Reset selection") {
            draft = AgendaPolicy()
            failed = false
          }
        }
        if let sample {
          Text(sample.summary(clock: model.clock))
          Text("Device read \(sample.checked.formatted(date: .omitted, time: .standard))")
            .font(.caption).foregroundStyle(.secondary)
          Button("Allow these labels in Shortcuts") {
            guard let check = model.preview(draft, day: date), check.day == sample.day,
              check.rows == sample.rows, check.unresolved == sample.unresolved
            else {
              self.sample = nil
              failed = true
              return
            }
            model.setVoice(draft)
            self.sample = nil
          }.disabled(!configured)
        }
      } footer: {
        Text(
          "Approving includes new commitments on the selected calendars. Read one day from yesterday through the next 30 days including today. The action checks this device each time. Changes on the server may take time to appear."
        )
      }
    }
    .navigationTitle("My Agenda and Siri")
    .onAppear { draft = model.voice }
    .onChange(of: draft) { _, selected in
      if model.voice.enabled && model.voice != selected { model.setVoice(AgendaPolicy()) }
      sample = nil
      failed = false
    }
    .onChange(of: model.lastRefresh) { _, _ in sample = nil }
  }
}
