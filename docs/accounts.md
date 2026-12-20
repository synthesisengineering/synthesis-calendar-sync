# Account setup and provider permissions

## Compare calendars already on a Mac

In the packaged Mac app, open **Calendar → Calendars on this Mac → Choose calendars**. Apple requires full Calendar access to read events. This reader uses it only to list calendar names and read events on the calendars you select. It has no save or delete operation. It uses the Mac's local calendar store and never sends events to a model. Check in Apple Calendar that each account is up to date before relying on the results.

Select calendars and choose **View and compare selected calendars**. The date controls set the interval. Each row shows how many distinct busy times on the other calendars have full, partial or missing coverage here. Adjacent blocks can cover a single longer appointment. Free events, cancellations and invitations you declined contribute no busy time. A gap can be intentional. Two unrelated appointments at the same time can also cover one another.

The viewer groups a meeting across calendars only when the external identifier, occurrence, duration and busy status match unambiguously. Expand it to inspect each calendar's title. Unconfirmed matches stay visible. No existing block is claimed, rewritten or deleted. To enable background sync you still need the provider connections below and a separately approved route.

For a local report, `mac list` lists calendar keys without reading events. Use `mac compare --calendar KEY1 --calendar KEY2` for a 30-day count. Set `--from YYYY-MM-DD` and `--days 1` through `--days 93` to choose a different range. Only `--include-agenda` returns private event titles and dates. The packaged reader works with the standard Mac build and is disabled in the test builds. [Apple's calendar permissions](https://developer.apple.com/documentation/eventkit/accessing-the-event-store)

## Google Calendar

The desktop flow opens Google sign-in and uses PKCE on a temporary loopback port. In observation, Calendar Sync requests read-only access to events, the calendar list and sharing rules. After leaving observation, choose **Authorize writing…** or use `authorize-writes ACCOUNT` for each account that will receive blocks. The app verifies that the browser returned the same Google account before replacing its saved grant. A Workspace administrator may restrict the app. Without evidence for every title reader, a destination uses Busy. [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) · [Calendar permissions](https://developers.google.com/workspace/calendar/api/auth)

For an independently built copy, enable the Calendar API in the project that owns your app, configure its consent screen and create a **Desktop app** OAuth client. Pass the client ID in the native dialog. If Google requires its desktop client parameter, enter it in the credential field. The CLI accepts the parameter through standard input with `--secret-stdin`. Personal refresh tokens belong in the operating system credential vault.

## Microsoft Outlook and Microsoft 365

Observation requests delegated `User.Read`, `Calendars.Read`, `Calendars.Read.Shared` and `offline_access`. Granting access for writes requests the corresponding `Calendars.ReadWrite` scopes on the same Microsoft account. Graph supplies calendar views for bounded time windows. If a destination shares titles with an unresolved user, a group or an organization-wide audience, the app writes Busy. [Desktop app registration](https://learn.microsoft.com/en-us/entra/identity-platform/scenario-desktop-app-registration) · [Microsoft calendar permissions](https://learn.microsoft.com/en-us/graph/permissions-reference#calendarsreadshared)

For an independently built copy, register a public native client in Microsoft Entra. Select the work, school and personal account types you intend to support. Configure the application's loopback redirect according to Microsoft's desktop guidance and the URI used by this client. Enter its application ID in the dialog or use `--client-id`. Organization policy may require an administrator’s consent.

The optional **Verify named coworkers** setting asks a Microsoft work or school account for the delegated `User.ReadBasic.All` permission. Calendar Sync needs this to tell an individually named coworker from an unresolved account or group. Use `authorize-readers ACCOUNT` to add it to an existing account. The consent must return to the same Microsoft user. Generic Busy sharing works without the directory permission. [Microsoft Graph user lookup](https://learn.microsoft.com/en-us/graph/api/user-get?view=graph-rest-1.0)

## Apple iCloud

Use an Apple Account with two-factor authentication, generate an app-specific password and enter it in the native dialog. The CLI prompts without echoing it. Calendar Sync discovers calendars with CalDAV and checks destination write privileges. An iCloud destination receives Busy because a complete list of title readers is unavailable. Revoke an app-specific password in your Apple Account settings. [Apple app-specific passwords](https://support.apple.com/en-us/102654)

## Operating systems and local models

On Linux, unlock a Secret Service keyring in your desktop session. Use a separate operating system login for each person. Calendar Lite is included. The optional [SmolLM2 135M Instruct model](https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct/tree/12fd25f77366fa6b3b4b768ec3050bf629380bac) uses the bundled CPU runtime and a local tokenizer. Allow 272 MB for the download. The offline package already has these files. The device recommendation uses storage, memory and processor count. Selection requires a successful local example. Pausing suggestions keeps the files. To reclaim a separate download, switch to Lite and remove the download in Manage. Removing a selection leaves the app’s own resources intact.

On Mac, **Automatic** checks Apple's on-device model when a title needs classification. If it is unavailable, Automatic uses Calendar Lite for the rest of that pass and tries Apple again on the next pass. An uncertain answer stays uncertain. A model you chose explicitly stays selected. Pausing or removing suggestions stops inference.

The desktop can use a trusted local Ollama installation. **Manage** lists supported models, including OpenAI gpt-oss 20B and 120B. These require local weights already installed in Ollama. Calendar checks an invented example before switching. It does not send calendar data to an OpenAI API. Suggestions cannot approve a route or a removal.

## Distributing a build

Release builds get the publisher’s registered IDs from the `SCS_GOOGLE_CLIENT_ID` and `SCS_MICROSOFT_CLIENT_ID` GitHub Actions variables and the Google installed-app parameter from `SCS_GOOGLE_DESKTOP_SECRET`. A native client cannot keep a shared parameter secret from its installer recipients. PKCE protects each individual sign-in. Never embed a user's credentials, refresh token, web-server client secret or service account in a release.

Publisher signing identities are kept in the release workflow's GitHub Actions secrets. macOS uses Developer ID application and installer identities plus Apple notarization. Windows uses Authenticode. The release contains per-architecture packages and SHA-256 checksums. The stable release and a developer preview have different signing requirements.
