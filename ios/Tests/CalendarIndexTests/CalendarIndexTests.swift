import Foundation
import Testing

@testable import CalendarIndex

struct CalendarIndexTests {
  @Test func testOriginalsAndDifferentAudienceLabels() {
    let rows = CalendarIndex.group(InventedCalendar.entries())
    #expect(rows.count == 6)
    let family = rows.first { $0.id == "band" }!
    #expect(Set(family.copies.map(\.title)) == ["Ask first — family commitment", "Busy"])
    let focus = rows.first { $0.id == "write" }!
    #expect(Set(focus.copies.map(\.title)) == ["May book over — focus time", "Busy"])
    #expect(rows.contains { $0.id == "review" })
    #expect(rows.contains { $0.id == "map" })
  }
  @Test func testMissingOrAmbiguousOriginalKeepsBlockVisible() {
    let all = InventedCalendar.entries()
    let source = all.first { $0.id == "band" }!
    let copy = CalendarIndex.group(all).first { $0.id == source.id }!.copies[0]
    #expect(CalendarIndex.group([copy]).first?.id == copy.id)
    let other = CalendarEntry(
      id: "independent", calendarID: "third", calendar: "third", externalID: source.externalID,
      title: "Different event", start: source.start, end: source.end, allDay: false, marker: nil,
      editable: false)
    #expect(CalendarIndex.group([copy, source, other]).count == 3)
    #expect(CalendarIndex.group([copy, source, other], linked: [copy.id: source.id]).count == 2)
  }
  @Test func testRepeatedMarkerAndMovedOriginalRemainVisible() {
    let all = InventedCalendar.entries()
    let source = all.first { $0.id == "band" }!
    let copy = CalendarIndex.group(all).first { $0.id == source.id }!.copies[0]
    let duplicate = CalendarEntry(
      id: "another", calendarID: copy.calendarID, calendar: copy.calendar, externalID: "different",
      title: copy.title, start: copy.start, end: copy.end, allDay: false, marker: copy.marker,
      editable: false)
    #expect(CalendarIndex.group([source, copy, duplicate]).count == 3)
    let later = all.first { $0.id == "write" }!
    #expect(CalendarIndex.group([later, copy], linked: [copy.id: later.id]).count == 2)
    #expect(CalendarIndex.group([source, copy], linked: [copy.id: source.id]).count == 1)
  }

  @Test func testMalformedNotesCannotHideAnEvent() {
    #expect(MobileMarker(note: "Busy") == nil)
    #expect(MobileMarker(note: "urn:synthesiswork:calendar-sync:v1:x:y") == nil)
    #expect(
      MobileMarker.fingerprint(["a", "b"])
        == "3c9d591045bc8876f9d0399bbfb05c6a412096e906f73278f98406cd5dca86df")
  }
}
