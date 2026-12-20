import Foundation

/// Calendar dates, not screen dimensions, define the day. Repeated hours have
/// distinct instants and an overnight commitment is clipped at each midnight.
struct DaySchedule {
  /// The schedule needs the selected month and a complete seven-day agenda, even
  /// in the last week. Walk calendar days so DST and variable months work.
  static func monthDays(containing date: Date, clock: Calendar) -> [Date] {
    guard let month = clock.dateInterval(of: .month, for: date),
      let count = clock.range(of: .day, in: .month, for: date)?.count
    else { return [] }
    return (0..<count).compactMap { clock.date(byAdding: .day, value: $0, to: month.start) }
  }

  static func readRange(containing date: Date, clock: Calendar) -> DateInterval? {
    guard let month = clock.dateInterval(of: .month, for: date),
      let opening = clock.dateInterval(of: .weekOfYear, for: month.start)?.start,
      let end = clock.date(byAdding: .day, value: 6, to: month.end)
    else { return nil }
    return DateInterval(start: opening, end: end)
  }

  /// Round up by elapsed minutes. Late at night, show the actual next date
  /// in the editor instead of silently suggesting a time earlier today.
  static func draftInterval(day: Date, now: Date, clock: Calendar) -> DateInterval? {
    let first = clock.startOfDay(for: day)
    guard let morning = clock.date(bySettingHour: 9, minute: 0, second: 0, of: first) else {
      return nil
    }
    let start: Date
    if clock.isDate(day, inSameDayAs: now) {
      let quarter = floor(now.timeIntervalSince(first) / 900) + 1
      start = first.addingTimeInterval(quarter * 900)
    } else {
      start = morning
    }
    return DateInterval(start: start, duration: 1800)
  }

  static func search(_ query: String, in groups: [CalendarGroup]) -> [CalendarGroup] {
    let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !term.isEmpty else { return groups }
    return groups.filter { group in
      ([group.original] + group.invitations).contains { row in
        [row.title, row.calendar, row.organizer ?? ""].contains {
          $0.localizedStandardContains(term)
        }
      }
    }
  }

  struct Placement: Identifiable {
    let group: CalendarGroup
    let start: Date
    let end: Date
    let lane: Int
    var lanes: Int = 1
    var id: String { group.id }
  }

  let interval: DateInterval
  let allDay: [CalendarGroup]
  let hours: [Date]
  let timed: [Placement]

  init(day: Date, clock: Calendar, groups: [CalendarGroup], minimumHitTime: TimeInterval = 0) {
    let start = clock.startOfDay(for: day)
    let end = clock.dateInterval(of: .day, for: day)?.end ?? start
    interval = DateInterval(start: start, end: end)
    hours = stride(from: start, to: end, by: 3600).map { $0 }
    let visible = groups.filter {
      $0.original.start < end && $0.original.end > start && $0.original.end > $0.original.start
    }
    allDay = visible.filter { $0.original.allDay }
    let ordered = visible.filter { !$0.original.allDay }.sorted {
      ($0.original.start, $0.original.end, $0.id) < ($1.original.start, $1.original.end, $1.id)
    }

    // Each cluster uses just its own peak concurrency. A short item's tap area
    // gets a lane of its own without changing the actual interval it shades.
    var placed = [Placement]()
    var cluster = 0
    var occupiedUntil = [Date]()
    func finishCluster() {
      for index in cluster..<placed.count { placed[index].lanes = occupiedUntil.count }
      cluster = placed.count
      occupiedUntil.removeAll(keepingCapacity: true)
    }
    for group in ordered {
      let from = max(start, group.original.start)
      let to = min(end, group.original.end)
      if occupiedUntil.allSatisfy({ $0 <= from }) { finishCluster() }
      let lane = occupiedUntil.firstIndex { $0 <= from } ?? occupiedUntil.count
      let hitEnd = max(to, from.addingTimeInterval(minimumHitTime))
      if lane == occupiedUntil.count {
        occupiedUntil.append(hitEnd)
      } else {
        occupiedUntil[lane] = hitEnd
      }
      placed.append(Placement(group: group, start: from, end: to, lane: lane))
    }
    finishCluster()
    timed = placed
  }

  func hourOffset(_ instant: Date) -> Double {
    instant.timeIntervalSince(interval.start) / 3600
  }

  func currentOffset(_ instant: Date) -> Double? {
    guard instant >= interval.start, instant < interval.end else { return nil }
    return hourOffset(instant)
  }

  func initialHour(now: Date?) -> Date? {
    let anchor = now.flatMap(currentOffset) ?? timed.first.map { hourOffset($0.start) } ?? 8
    guard !hours.isEmpty else { return nil }
    return hours[min(hours.count - 1, max(0, Int(anchor) - 1))]
  }

  /// A device calendar can change while an item is selected. Never let a
  /// recycled list position display a different event on resize or refresh.
  static func resolve(id: String?, in groups: [CalendarGroup], days: [Date], clock: Calendar)
    -> CalendarGroup?
  {
    guard let id else { return nil }
    let matches = groups.filter { $0.id == id }
    guard matches.count == 1, let match = matches.first,
      days.contains(where: { day in
        guard let interval = clock.dateInterval(of: .day, for: day) else { return false }
        return match.original.start < interval.end && match.original.end > interval.start
      })
    else { return nil }
    return match
  }
}
