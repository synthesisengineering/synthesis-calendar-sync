# Synthesis Calendar for iPhone and iPad

The app opens on today. Choose **Use my calendars** to connect, or **Explore invented calendars** for a demonstration. A demonstration stays in the current session. Entering it turns off your voice approval until you preview and approve the labels again. Reopening returns to your selected calendars or setup. If access is lost, the app shows a reconnect message and clears the displayed events. It never substitutes an invented schedule.

In the demonstration, open **Calendars and settings → Try My Agenda** to see how five commitments fit into Tuesday, March 16. At 1 p.m. a board call begins. A separate project meeting starts at 1:30. Expand the call to see why one of its Busy blocks lasts only half an hour. Toggle the reservation or exclude Advisory from the spoken agenda and compare the answer with the owner's view. The example needs no calendar access.

## Your calendars

When you open an original busy event, Synthesis Calendar can suggest a private category using Apple’s on-device model. Only the title goes to the model. Suggestions are automatic when the device, system language and model are ready. If the model is unavailable, the calendar still works without a download. Turn off **Private category suggestions** in **Calendars and settings**. Suggestions never edit an event, decide whether a block is a copy or change the time others see as free.

**Use my calendars** requests access to calendars configured in iOS. Select the calendars to read. The app refreshes from the device when you open it, tap **Refresh** or receive a change from Apple’s calendar framework, EventKit. The last read time refers to the device. Provider updates may still be in transit.

Choose Day, Week, Month or Agenda. In Month, tap a date to see that day’s appointments. Agenda starts with the selected date and covers seven days. Search by event, calendar or organizer in the selected period. **Only items needing review** narrows the list to uncertain entries. Use **Show full schedule** to clear both filters before checking for free time. Tap the clock for an hourly view. The line follows the current time on today’s live schedule. All-day events stay above the hours. Tap an event to see its details and tap **Done** to return. Larger accessibility text sizes switch to a list.

Open the iPhone Duo or widen an iPad window to see your calendar and the selected event side by side when space permits. Folding or narrowing the window keeps the same selection. With a keyboard, use Command-T for today, Command-Shift-T for the timeline and Command-Left or Command-Right to move between periods.

Expand an event or turn on **Show availability copies**. A shared invitation can appear once when the organizer, invitation ID, occurrence, response, title and time agree across accounts. Check each account before editing. Different events can occupy the same interval.

### When a block needs review

An older note or a title like Busy can suggest a copy. Anyone can paste a note, and the phone cannot verify the desktop’s private provider metadata through EventKit. Uncertain holds stay visible. Open one to check how many minutes other selected calendars leave unprotected on this device. The phone cannot confirm another viewer’s permissions.

- **My reservation** includes a genuine hold in your agenda.
- **Copy of another event** links a block to an original that covers its interval on another calendar.
- **Keep only here** preserves a local entry and excludes it from the spoken agenda.

These decisions apply to one occurrence on this device. They never create, remove or update a calendar block. A changed or missing original puts a linked copy back in view. After losing device settings, select your calendars again and review uncertain holds. The desktop handles cross-calendar synchronization.

**Read-only on this device** starts on. Tap **+** or press Command-N to create an event. Enable editing if you choose, select a writable calendar and review the details in Apple’s editor. The initial time is the next quarter hour for today or 9 a.m. on another date. You can change it. A draft never changes availability until you save. Cancel to leave the calendar untouched.

Open an original for the location, event link, attendee responses, time zone and notes supplied by the calendar. To change an original, turn off read-only mode in **Calendars and settings**, open the correct account and choose **Edit original event**. Apple’s editor handles invitations and recurrence scope. Copies, unknown holds and agenda outputs have no editor. The same settings screen links to the support and privacy pages.

## Read my Synthesis day

Open **Calendars and settings → My Agenda and Siri**. Every calendar starts excluded. Mark any existing agenda output so it stays out of the action. Choose a generic label for each calendar you allow. You can change a label or exclude an occurrence on the displayed date. Preview the answer, then tap **Allow these labels in Shortcuts**. Approval includes future commitments on the selected calendars.

Choose **Read my Synthesis day** in Shortcuts or try “Read my day in Synthesis Calendar.” The action requires local device authentication. It reads one day, defaulting to today, from yesterday through 29 days ahead. It returns times, approved labels and counts. Raw titles, organizer addresses, calendar names, notes, meeting links and guests stay out of the answer. A shortcut can save or forward the result. Ordinary Siri questions can use other calendars.

The action checks the selection and access on each invocation. It requests no additional permissions, writes no events and keeps no cached answer. If a selected account is unavailable, the read takes over 30 seconds or the snapshot fails validation, it returns an unavailable message. Unknown items are counted separately. A quiet agenda never proves that time is free.

**Turn off and clear selection** revokes the action on this device. Editing the selection or making a new local review decision also turns the action off pending another preview. Copies of earlier answers held by other apps may remain.

## Build and verify

Open [CalendarSync.xcodeproj](CalendarSync.xcodeproj) in Xcode. Choose the CalendarSync scheme and an iOS 17 or newer iPhone or iPad simulator. The UI test opens an invented family appointment and checks the labels on its copies. The calendar-index tests also run with Swift Package Manager.

Build with the iOS 27.1 SDK or newer for the full iPhone Duo display. The minimum deployment target remains iOS 17. The workflow uses a disposable phone for the EventKit integration tests. It checks the reader with Calendar access revoked, then grants full access and creates two local fixture calendars. The test opens the original in Apple's event editor, changes its title, and reads both events back from a separate EventKit store. The scheduling copy keeps its label and has no editor, even when its original is filtered out. The same test build runs interface checks on a fresh iPhone Duo and iPad. The workflow removes the three devices it created.

Before release, open an invented appointment on the outer display. Unfold, rotate, and fold again. Check that the same appointment stays selected and **Done** returns to the same day. On iPad, resize the window from wide to narrow with another app alongside it. Check the date, selection and calendar filters. Check the timeline with overlapping commitments and the largest accessibility text size. Rotation alone cannot establish continuity through a fold.

For device or App Store builds, use your organization's Apple Developer team. App Store and TestFlight distribution require a signed distribution build and the publisher's Apple agreements. No Apple credentials are needed for simulator tests. The generated project is committed. If the target configuration changes, regenerate it from [project.yml](project.yml) with XcodeGen.

The **iPhone calendar** workflow attaches **CalendarSync-iOS-Simulator** to a successful run. The download contains a standalone Release build for Simulator, a PNG of the invented day captured by the UI test, and SHA-256 checksums. The workflow extracts the finished ZIP, checks its app for test bundles, installs it on the disposable iPhone and launches the same executable it packaged. Extract the ZIP and drag **CalendarSync.app** into an open iOS Simulator to install it. The full test results and event-detail screenshot are in the separate **iPhone-calendar-verification** artifact.

## Store screenshots

The UI tests attach full-size PNGs of the invented schedule in six views. Export the attachments from a passing result with Xcode’s xcresulttool. Use the `screens` command in [ios_release.py](../packaging/ios_release.py) with the exported attachments folder, device family (`iphone`, `ipad` or `duo`) and a fresh destination. The check accepts the supported display sizes in either orientation, rejects transparency and omits other attachments. When XCTest includes an unused alpha channel, the export requires ImageMagick 7 on the packaging Mac. It verifies that every pixel is opaque and compares the RGB copy with the original, rejecting any pixel difference. Inspect the actual screenshots before submission. The [Apple specifications](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications/) describe each display size.

## Signing an IPA

**Sign iOS build or deliver to TestFlight** is a separate manual GitHub Actions workflow. Select the existing product tag and enter the same tag in the form, together with a new Apple build number. The checked-out commit, workspace version, simulator tests, signing identity and exported app must all match. The workflow builds an iOS device archive with the App Store distribution method and attaches the signed IPA and its checksum to the run. Apple’s supported upload tools and minimum SDK requirements are published in its upload guide. [Apple build uploads](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds)

Prepare the organization’s Apple Developer Program membership, accepted agreements, explicit App ID and matching iOS app record in App Store Connect. The project’s default bundle ID is `org.synthesiswork.calendar-sync.mobile`. Register the intended identifier under the organization’s team. Create an **Apple Distribution** certificate with its private key and an unexpired **App Store Connect** iOS provisioning profile containing that certificate for the exact bundle ID. [Apple provisioning profiles](https://developer.apple.com/help/account/provisioning-profiles/create-an-app-store-provisioning-profile)

Create two GitHub environments, **ios-signing** and **ios-testflight**, with required reviewers and deployment rules admitting only protected release tags. Give each environment only its listed credentials. The numeric app ID identifies the App Store Connect app record. The team ID identifies the Apple Developer organization.

| Environment | Type | Name | Value |
| --- | --- | --- | --- |
| ios-signing | Variable | `IOS_TEAM_ID` | Organization’s ten-character Apple Developer team ID |
| ios-signing | Variable | `IOS_BUNDLE_ID` | Explicit registered iOS bundle ID |
| ios-signing | Secret | `IOS_DISTRIBUTION_P12` | Base64 PKCS#12 export of the Apple Distribution certificate and private key |
| ios-signing | Secret | `IOS_P12_PASSWORD` | Password for that PKCS#12 export |
| ios-signing | Secret | `IOS_APPSTORE_PROFILE` | Base64 contents of the matching App Store distribution mobileprovision file |
| ios-testflight | Variable | `IOS_BUNDLE_ID` | Same bundle ID as the signed application |
| ios-testflight | Variable | `IOS_APP_STORE_ID` | Numeric Apple ID from the app’s App Information page |
| ios-testflight | Variables | `ASC_ISSUER_ID`, `ASC_KEY_ID` | Organization’s App Store Connect team-key issuer UUID and key ID |
| ios-testflight | Secret | `ASC_PRIVATE_KEY_P8` | Base64 contents of the matching App Store Connect API private key |

Create a team API key authorized to read the intended app record and upload builds, with the organization’s least-privileged eligible role. Keep the signing key material in **ios-signing** and the upload key in **ios-testflight**. Use a fresh build number for each delivery of a given version. [Apple API key management](https://developer.apple.com/help/app-store-connect/get-started/app-store-connect-api), [Apple upload permissions](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds)

**Upload to TestFlight** defaults to off. When selected and approved in **ios-testflight**, the workflow retrieves the exact signed artifact, verifies its checksum and bundle identity, checks the numeric app record and bundle ID against App Store Connect, and submits the binary. Apple processes an accepted upload before it appears in TestFlight. Manage tester groups and App Store review separately in App Store Connect.
