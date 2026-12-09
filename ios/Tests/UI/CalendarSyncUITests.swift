import XCTest

final class CalendarSyncUITests: XCTestCase {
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
      NSPredicate(format: "label CONTAINS %@", "Family commitment — please ask before booking")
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
