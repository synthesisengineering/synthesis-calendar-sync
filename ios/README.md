# Calendar Sync for iPhone and iPad

See the original invitation once, then expand it to inspect the labels your other calendars actually received. The native SwiftUI app opens with an invented day. Switch among Day, Week and Agenda, choose a date or a calendar, or turn on **Show availability copies**.

**Use my calendars** requests access to the calendars already configured in iOS. You can include Google, iCloud and Microsoft accounts that the device has synchronized. The app reads and edits through Apple's EventKit. Select **Edit original event** to open Apple's editor, which handles the person's permissions, invitations and recurrence choices. Closing the editor without saving leaves the event alone.

## How grouping works

Calendar Sync writes an opaque, per-mirror matching code on its new busy blocks. The iOS app compares the code against local originals with the same interval. Only one matching original qualifies. A missing source, an ambiguous match or a provider that exposes different external IDs leaves the extra block visible. For an older block, select **Link as an availability copy** and choose the correct original. The manual link is local to the device and can be removed from the original's details. Independent meetings at the same time remain visible.

The mobile app refreshes from EventKit when you open it or iOS reports a change. The desktop worker owns cross-provider reconciliation and local-model classification. The phone can read or edit an original without a running desktop. How quickly its other calendars receive new busy blocks depends on the computer running the configured routes.

## Build and verify

Open [CalendarSync.xcodeproj](CalendarSync.xcodeproj) in Xcode. Choose the CalendarSync scheme and an iOS 17 or newer iPhone or iPad simulator. The project includes the calendar-index and UI tests. The UI test opens a synthetic family appointment and checks the differently labeled copies without requesting a real calendar.

For device or App Store builds, use your organization's Apple Developer team. App Store and TestFlight distribution require a signed distribution build and the publisher's Apple agreements. No Apple credentials are needed for simulator tests. The generated project is committed. If the target configuration changes, regenerate it from [project.yml](project.yml) with XcodeGen.
