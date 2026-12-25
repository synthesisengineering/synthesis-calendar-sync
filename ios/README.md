<img src="../packaging/icons/calendar.svg" width="72" height="72" alt="">

# Synthesis Calendar for iPhone and iPad

[Download the free app from the US App Store](https://apps.apple.com/us/app/synthesis-calendar/id6849639503). The same app runs on iPhone with iOS 17 or later and iPad with iPadOS 17 or later.

In version 1.0, choose **Explore invented calendars** to try the app without granting access. Choose **Use my calendars** to see the Google, iCloud and Microsoft calendars you’ve set up on your device. Turn on **Show availability copies** to see the labels your other calendars received.

The app starts in read-only mode. To edit an original, turn off **Read-only on this device** in **Calendars and settings**, then select **Edit original event**. Apple’s editor handles permissions, invitations and recurrence choices. [Get help with version 1.0](https://github.com/synthesisengineering/synthesis-calendar-sync/blob/docs/mac-app-store/docs/mac-support.md#iphone-and-ipad).

## Private category suggestions in development builds

The [newer iPhone and iPad source](https://github.com/synthesisengineering/synthesis-calendar-sync/tree/b8b90219fdbb4a959b4cea584a8f2428cf306191/ios) uses Apple Foundation Models by default on iOS 26 or iPadOS 26 and later when Apple Intelligence is ready and supports your language. Version 1.0 predates these suggestions.

When you open an eligible original event, the on-device model reads only its title. Suggestions leave events and availability unchanged. Turn off **Private category suggestions** in **Calendars and settings** to skip this step. If the model is unavailable, you can still use the calendar.

## How grouping works in this source tree

Calendar Sync writes an opaque, per-mirror matching code on its new busy blocks. The iOS app compares the code against local originals with the same interval. Only one matching original qualifies. A missing source, an ambiguous match or a provider that exposes different external IDs leaves the extra block visible. For an older block, select **Link as an availability copy** and choose the correct original. The manual link is local to the device and can be removed from the original's details. Independent meetings at the same time remain visible.

The mobile app refreshes from EventKit when you open it or iOS reports a change. The desktop worker owns cross-provider reconciliation and local-model classification. The phone can read or edit an original without a running desktop. How quickly its other calendars receive new busy blocks depends on the computer running the configured routes.

## Build and verify

Open [CalendarSync.xcodeproj](CalendarSync.xcodeproj) in Xcode. Use Xcode 26 or newer to compile the app icon. The simulator download and exported device package must include the compiled catalog and register icons for both phone and tablet. Choose the CalendarSync scheme and an iOS 17 or newer iPhone or iPad simulator. The UI test opens an invented family appointment and checks the labels on its copies. The calendar-index tests also run with Swift Package Manager.

The iPhone workflow creates a disposable simulator for the EventKit integration tests. It checks the reader with Calendar access revoked, then grants full access and creates two local fixture calendars. The test opens the original in Apple's event editor, changes its title, and reads both events back from a separate EventKit store. The scheduling copy keeps its label and has no editor, even when its original is filtered out. The workflow removes its simulator after testing.

For device or App Store builds, use your organization's Apple Developer team. App Store and TestFlight distribution require a signed distribution build and the publisher's Apple agreements. No Apple credentials are needed for simulator tests. The generated project is committed. If the target configuration changes, regenerate it from [project.yml](project.yml) with XcodeGen.

The **iPhone calendar** workflow attaches **CalendarSync-iOS-Simulator** to a successful run. The download contains a standalone Release build for Simulator, a PNG of the invented day captured by the UI test, and SHA-256 checksums. The workflow extracts the finished ZIP, checks its app for test bundles, installs it on the disposable iPhone and launches the same executable it packaged. Extract the ZIP and drag **CalendarSync.app** into an open iOS Simulator to install it. The full test results and event-detail screenshot are in the separate **iPhone-calendar-verification** artifact.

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
