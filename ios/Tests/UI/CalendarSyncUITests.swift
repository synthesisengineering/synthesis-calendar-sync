import XCTest

final class CalendarSyncUITests: XCTestCase {
  func testInventedAgendaHidesOtherNamesAndKeepsOverlap() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    app.launch()
    app.buttons["Calendars and settings"].tap()
    let open = app.buttons["tuesday-agenda"]
    XCTAssertTrue(open.waitForExistence(timeout: 5))
    open.tap()
    let answer = app.staticTexts["tuesday-answer"]
    for _ in 0..<4 where !answer.exists { app.swipeUp() }
    XCTAssertTrue(answer.waitForExistence(timeout: 5))
    for allowed in [
      "Personal appointment", "Focus time", "Reserved", "Appointment", "Project meeting",
    ] {
      XCTAssertTrue(answer.label.contains(allowed))
    }
    for hidden in ["Family", "Board", "Advisory", "Busy"] {
      XCTAssertFalse(answer.label.contains(hidden))
    }
  }

  func testInventedDayExpandsToDifferentDestinationLabels() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    app.launch()
    let view = app.buttons["event-band"]
    XCTAssertTrue(view.waitForExistence(timeout: 15))
    XCTAssertTrue(app.buttons["event-write"].exists)
    let overview = XCTAttachment(
      data: app.screenshot().pngRepresentation, uniformTypeIdentifier: "public.png")
    overview.name = "calendar-overview"
    overview.lifetime = .keepAlways
    add(overview)
    view.tap()
    let family = app.descendants(matching: .any).matching(
      NSPredicate(format: "label CONTAINS %@", "Ask first — family commitment")
    ).firstMatch
    XCTAssertTrue(family.waitForExistence(timeout: 4))
    XCTAssertTrue(
      app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "Busy"))
        .firstMatch.exists)
    let screenshot = XCTAttachment(screenshot: app.screenshot())
    screenshot.name = "iPhone calendar details"
    screenshot.lifetime = .keepAlways
    add(screenshot)
    app.buttons["Done"].tap()
    app.buttons["Week"].tap()
    XCTAssertTrue(
      app.buttons["event-fair"].exists || app.staticTexts["Community print fair"].exists)
  }
}
