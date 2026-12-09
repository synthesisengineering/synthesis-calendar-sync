import XCTest

final class CalendarSyncUITests: XCTestCase {
  func testInventedDayExpandsToDifferentDestinationLabels() {
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    app.launch()
    let view = app.buttons["event-band"]
    XCTAssertTrue(view.waitForExistence(timeout: 15))
    XCTAssertTrue(app.buttons["event-write"].exists)
    view.tap()
    let family = app.descendants(matching: .any).matching(
      NSPredicate(format: "label CONTAINS %@", "Family commitment — please ask before booking")
    ).first
    XCTAssertTrue(family.waitForExistence(timeout: 4))
    XCTAssertTrue(
      app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "Busy"))
        .first.exists)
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
