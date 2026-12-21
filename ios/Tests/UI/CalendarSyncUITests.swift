import UIKit
import XCTest

final class CalendarSyncUITests: XCTestCase {
  // The schedule uses a lazy List. At large text sizes and on shorter displays,
  // rows become available to VoiceOver and XCTest as the owner scrolls.
  private func reveal(_ button: XCUIElement, in app: XCUIApplication) {
    let list = app.collectionViews.firstMatch
    for _ in 0..<4 {
      if button.exists { return }
      list.swipeUp(velocity: .slow)
    }
    XCTAssertTrue(button.waitForExistence(timeout: 5))
  }

  private func openSample(_ app: XCUIApplication) {
    app.launch()
    let explore = app.buttons["try-sample"]
    XCTAssertTrue(app.buttons["connect-calendars"].waitForExistence(timeout: 8))
    reveal(explore, in: app)
    XCTAssertFalse(app.buttons["event-band"].exists)
    explore.tap()
    XCTAssertTrue(app.buttons["Show day timeline"].waitForExistence(timeout: 6))
    reveal(app.buttons["event-band"], in: app)
  }

  private func capture(_ app: XCUIApplication, name: String) {
    // Export the complete simulator window at its original pixel size. The Store
    // rejects captures that include an alpha channel, even if all pixels are opaque.
    let screenshot = app.screenshot().image
    let format = UIGraphicsImageRendererFormat()
    format.scale = screenshot.scale
    format.opaque = true
    let png = UIGraphicsImageRenderer(size: screenshot.size, format: format).pngData { _ in
      screenshot.draw(at: .zero)
    }
    let attachment = XCTAttachment(data: png, uniformTypeIdentifier: "public.png")
    attachment.name = name
    attachment.lifetime = .keepAlways
    add(attachment)
  }

  func testMonthDayAndAgendaNavigateWithoutChangingTheCalendar() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    openSample(app)
    XCTAssertFalse(app.buttons["New event"].exists)
    app.buttons["Month"].tap()
    let day = app.buttons["month-day-16"]
    XCTAssertTrue(day.waitForExistence(timeout: 6))
    XCTAssertTrue(day.isSelected)
    capture(app, name: "calendar-month")
    app.buttons["month-day-17"].tap()
    XCTAssertTrue(app.buttons["event-press"].waitForExistence(timeout: 6))
    XCTAssertFalse(app.buttons["event-band"].exists)
    app.buttons["Next period"].tap()
    XCTAssertFalse(app.buttons["event-press"].exists)
    app.buttons["Today"].tap()
    XCTAssertTrue(day.waitForExistence(timeout: 6))
    XCTAssertTrue(day.isSelected)
    app.buttons["Agenda"].tap()
    XCTAssertTrue(app.buttons["event-band"].waitForExistence(timeout: 6))
    capture(app, name: "calendar-agenda")
    reveal(app.buttons["event-press"], in: app)
    XCTAssertFalse(app.buttons["event-fair"].exists)
  }

  func testSearchingByTitleKeepsTheMatchingOriginalAndCanBeCleared() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    openSample(app)
    let search = app.searchFields.firstMatch
    if !search.isHittable { app.swipeDown() }
    XCTAssertTrue(search.waitForExistence(timeout: 5))
    search.tap()
    search.typeText("handbook")
    XCTAssertTrue(app.buttons["event-write"].waitForExistence(timeout: 5))
    XCTAssertFalse(app.buttons["event-band"].exists)
    app.buttons["Show full schedule"].tap()
    XCTAssertTrue(app.buttons["event-band"].waitForExistence(timeout: 5))
  }

  func testAccessibilitySizeAllowsReadingAndReturningToTheSameDay() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = [
      "-use-device-calendars", "NO",
      "-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL",
    ]
    openSample(app)
    app.buttons["Show day timeline"].tap()
    let item = app.buttons["timeline-band"]
    XCTAssertTrue(item.waitForExistence(timeout: 6))
    item.tap()
    XCTAssertTrue(app.buttons["Done"].waitForExistence(timeout: 6))
    app.buttons["Done"].tap()
    XCTAssertTrue(item.waitForExistence(timeout: 6))
  }

  func testPrivateSuggestionsCanBeDisabledAcrossLaunches() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    for expected in ["1", "0"] {
      openSample(app)
      app.buttons["Calendars and settings"].tap()
      let control = app.switches["private-title-suggestions"].firstMatch
      XCTAssertTrue(control.waitForExistence(timeout: 6))
      XCTAssertEqual(control.value as? String, expected)
      let off = app.staticTexts["private-title-suggestions-off"]
      if expected == "0" { XCTAssertTrue(off.waitForExistence(timeout: 6)) }
      // SwiftUI exposes the full labeled row as well as the switch at its
      // trailing edge. A tap on the center of the row misses the control.
      let thumb = control.switches.firstMatch
      if thumb.exists {
        thumb.tap()
      } else {
        control.coordinate(withNormalizedOffset: CGVector(dx: 0.93, dy: 0.5)).tap()
      }
      XCTAssertEqual(control.value as? String, expected == "1" ? "0" : "1")
      if expected == "1" { XCTAssertTrue(off.waitForExistence(timeout: 6)) }
      app.terminate()
    }
  }

  func testInventedAgendaHidesOtherNamesAndKeepsOverlap() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    openSample(app)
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

  func testTimelineKeepsBothCommitmentsAndReturnsToTheDay() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    openSample(app)
    let clock = app.buttons["Show day timeline"]
    XCTAssertTrue(clock.waitForExistence(timeout: 10))
    clock.tap()
    let family = app.buttons["timeline-band"]
    XCTAssertTrue(family.waitForExistence(timeout: 6))
    XCTAssertTrue(app.buttons["timeline-write"].exists)
    XCTAssertTrue(app.buttons["timeline-map"].exists)
    XCTAssertTrue(app.buttons["timeline-review"].exists)
    let pair = [app.buttons["timeline-map"].frame, app.buttons["timeline-review"].frame]
    XCTAssertFalse(pair[0].intersects(pair[1]))
    capture(app, name: "calendar-hourly")
    family.tap()
    XCTAssertTrue(app.buttons["Done"].waitForExistence(timeout: 5))
    app.buttons["Done"].tap()
    let next = app.buttons["Next day"]
    XCTAssertTrue(next.waitForExistence(timeout: 5))
    next.tap()
    XCTAssertTrue(app.buttons["timeline-press"].waitForExistence(timeout: 5))
    XCTAssertFalse(family.exists)
    app.buttons["Previous day"].tap()
    XCTAssertTrue(family.waitForExistence(timeout: 5))
  }

  func testResizingDoesNotSwitchToAnotherOccurrence() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    openSample(app)
    let device = XCUIDevice.shared
    defer { device.orientation = .portrait }
    let event = app.buttons["event-band"]
    XCTAssertTrue(event.waitForExistence(timeout: 10))
    event.tap()
    let label = app.descendants(matching: .any).matching(
      NSPredicate(format: "label CONTAINS %@", "Ask first — family commitment")
    ).firstMatch
    XCTAssertTrue(label.waitForExistence(timeout: 5))
    for orientation in [UIDeviceOrientation.landscapeLeft, .portrait] {
      device.orientation = orientation
      XCTAssertTrue(label.waitForExistence(timeout: 5))
      XCTAssertTrue(app.buttons["Done"].isHittable)
      let frame = XCTAttachment(screenshot: app.screenshot())
      frame.name = "Selected occurrence \(orientation.rawValue)"
      frame.lifetime = .keepAlways
      add(frame)
    }
    app.buttons["Done"].tap()
    XCTAssertTrue(event.waitForExistence(timeout: 5))
  }

  func testInventedDayExpandsToDifferentDestinationLabels() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-use-device-calendars", "NO"]
    openSample(app)
    let view = app.buttons["event-band"]
    XCTAssertTrue(view.waitForExistence(timeout: 15))
    XCTAssertTrue(app.buttons["event-write"].exists)
    capture(app, name: "calendar-overview")
    view.tap()
    let family = app.descendants(matching: .any).matching(
      NSPredicate(format: "label CONTAINS %@", "Ask first — family commitment")
    ).firstMatch
    XCTAssertTrue(family.waitForExistence(timeout: 4))
    XCTAssertTrue(
      app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "Busy"))
        .firstMatch.exists)
    capture(app, name: "calendar-detail")
    app.buttons["Done"].tap()
    app.buttons["Week"].tap()
    XCTAssertTrue(
      app.buttons["event-fair"].exists || app.staticTexts["Community print fair"].exists)
    capture(app, name: "calendar-week")
  }
}
