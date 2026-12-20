import SwiftUI

let accent = Color(red: 0.09, green: 0.39, blue: 0.34)

struct EventRow: View {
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

/// A focused day lives in the detail column. The same view can fill a
/// compact window. Only already-grouped originals are laid out here.
struct DayTimeline: View {
  let day: Date
  let groups: [CalendarGroup]
  let clock: Calendar
  let live: Bool
  let incomplete: Bool
  let moveDay: (Int) -> Void
  let open: (String) -> Void

  @ScaledMetric(relativeTo: .body) private var hour: CGFloat = 100
  @ScaledMetric(relativeTo: .caption) private var gutter: CGFloat = 80
  @ScaledMetric(relativeTo: .body) private var card: CGFloat = 48
  @Environment(\.dynamicTypeSize) private var typeSize
  @Environment(\.layoutDirection) private var direction

  private var hourHeight: CGFloat { max(88, hour) }
  private var hitHeight: CGFloat { max(44, card) }

  var body: some View {
    let schedule = DaySchedule(
      day: day, clock: clock, groups: groups,
      minimumHitTime: 3600 * hitHeight / hourHeight)
    VStack(spacing: 0) {
      HStack {
        Button {
          moveDay(-1)
        } label: {
          Image(systemName: "chevron.left").frame(width: 44, height: 44)
        }.accessibilityLabel("Previous day")
        VStack(spacing: 2) {
          Text(day, format: .dateTime.weekday().month().day().year()).font(.headline)
          Text(clock.timeZone.abbreviation(for: day) ?? clock.timeZone.identifier)
            .font(.caption).foregroundStyle(.secondary)
        }.frame(maxWidth: .infinity)
        Button {
          moveDay(1)
        } label: {
          Image(systemName: "chevron.right").frame(width: 44, height: 44)
        }.accessibilityLabel("Next day")
      }.padding(.horizontal, 6).padding(.vertical, 4)
      if incomplete {
        Label(
          "Check calendar selections before relying on free time.",
          systemImage: "exclamationmark.triangle"
        )
        .font(.footnote).padding(.horizontal).padding(.bottom, 8)
      }
      Divider()
      if typeSize.isAccessibilitySize {
        List {
          ForEach(schedule.allDay + schedule.timed.map(\.group)) { group in
            row(group)
          }
          if schedule.allDay.isEmpty && schedule.timed.isEmpty { Text("No events shown") }
        }
      } else {
        GeometryReader { geometry in
          let lanes = schedule.timed.map(\.lanes).max() ?? 1
          let width = max(geometry.size.width, gutter + CGFloat(lanes) * 106 + 12)
          VStack(spacing: 0) {
            if !schedule.allDay.isEmpty {
              ViewThatFits(in: .vertical) {
                allDayRows(schedule).fixedSize(horizontal: false, vertical: true)
                ScrollView { allDayRows(schedule) }
              }
              .frame(maxHeight: min(geometry.size.height * 0.32, 176))
              .accessibilityIdentifier("all-day-events")
              Divider()
            }
            ScrollViewReader { proxy in
              ScrollView([.horizontal, .vertical]) {
                grid(schedule, width: width).frame(width: width)
              }
              .accessibilityIdentifier("day-timeline")
              .onAppear {
                if let target = schedule.initialHour(now: live ? Date() : nil) {
                  proxy.scrollTo(target, anchor: .topLeading)
                }
              }
            }
          }
        }
      }
    }.environment(\.timeZone, clock.timeZone)
  }

  private func allDayRows(_ schedule: DaySchedule) -> some View {
    VStack(spacing: 0) {
      ForEach(schedule.allDay) { group in
        row(group).padding(.horizontal, 12)
      }
    }
  }

  private func row(_ group: CalendarGroup) -> some View {
    Button {
      open(group.id)
    } label: {
      EventRow(
        event: group.original, count: group.copies.count, secondary: group.original.isMirror,
        review: group.needsReview, invitationCount: group.invitations.count)
    }
    .buttonStyle(.plain).accessibilityIdentifier("timeline-" + group.id)
  }

  func grid(_ schedule: DaySchedule, width: CGFloat) -> some View {
    let track = width - gutter - 10
    let length = schedule.hourOffset(schedule.interval.end) * hourHeight
    let changesOffset =
      clock.timeZone.secondsFromGMT(for: schedule.interval.start)
      != clock.timeZone.secondsFromGMT(for: schedule.interval.end.addingTimeInterval(-1))
    return ZStack(alignment: .topLeading) {
      VStack(spacing: 0) {
        ForEach(schedule.hours, id: \.self) { instant in
          HStack(spacing: 8) {
            VStack(alignment: .trailing, spacing: 0) {
              Text(instant, style: .time)
              if changesOffset { Text(clock.timeZone.abbreviation(for: instant) ?? "") }
            }.font(.caption).monospacedDigit().foregroundStyle(.secondary)
              .frame(width: gutter - 8, alignment: .trailing)
            Rectangle().fill(.secondary.opacity(0.22)).frame(width: track, height: 1)
          }
          .frame(height: 36)
          .frame(height: hourHeight, alignment: .top)
          .id(instant)
        }
      }
      ForEach(schedule.timed) { slot in
        let laneWidth = track / CGFloat(slot.lanes)
        let y = schedule.hourOffset(slot.start) * hourHeight
        let duration = slot.end.timeIntervalSince(slot.start) / 3600 * hourHeight
        let x = gutter + CGFloat(slot.lane) * laneWidth
        block(slot, height: duration)
          .frame(width: laneWidth - 4, height: max(hitHeight, duration), alignment: .topLeading)
          .offset(x: direction == .rightToLeft ? -x : x, y: 18 + y)
      }
      if live {
        TimelineView(.periodic(from: .now, by: 60)) { tick in
          if let offset = schedule.currentOffset(tick.date) {
            HStack(spacing: 0) {
              Text(tick.date, style: .time).font(.caption.bold()).monospacedDigit()
                .foregroundStyle(.white).padding(.horizontal, 5).padding(.vertical, 3)
                .background(.red, in: Capsule()).frame(width: gutter)
              Circle().frame(width: 7, height: 7)
              Rectangle().frame(height: 1.5)
            }
            .frame(width: width - 10, height: 36).foregroundStyle(.red)
            .offset(y: offset * hourHeight)
            .allowsHitTesting(false).accessibilityLabel("Current time")
            .accessibilityValue(Text(tick.date, style: .time))
          }
        }
      }
    }
    .frame(width: width, height: length + 18 + hitHeight, alignment: .topLeading)
  }

  private func block(_ slot: DaySchedule.Placement, height: CGFloat) -> some View {
    let event = slot.group.original
    let color: Color = slot.group.needsReview ? .orange : (event.isMirror ? .secondary : accent)
    return Button {
      open(slot.id)
    } label: {
      VStack(alignment: .leading, spacing: 2) {
        Text(event.title).font(.subheadline.weight(.semibold)).lineLimit(
          height >= hourHeight ? 2 : 1)
        HStack(spacing: 3) {
          Text(event.start, style: .time)
          Text("–")
          Text(event.end, style: .time)
        }.lineLimit(1).font(.caption).monospacedDigit().minimumScaleFactor(0.85)
        if height >= hourHeight {
          Text(event.calendar).font(.caption).foregroundStyle(.secondary).lineLimit(1)
        }
      }
      .padding(.horizontal, 7).padding(.vertical, 4)
      .frame(
        maxWidth: .infinity, minHeight: max(hitHeight, height) - 2,
        maxHeight: max(hitHeight, height) - 2, alignment: .topLeading
      )
      .background(alignment: .top) {
        RoundedRectangle(cornerRadius: 7).fill(color.opacity(0.14))
          .frame(height: max(2, height - 2))
      }
      .overlay(alignment: .topLeading) {
        Capsule().fill(color).frame(width: 3, height: max(2, height - 2))
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .accessibilityLabel(Text(event.title))
    .accessibilityValue(
      Text("\(event.start, style: .time) to \(event.end, style: .time), \(event.calendar)")
    )
    .accessibilityIdentifier("timeline-" + slot.id)
  }
}
