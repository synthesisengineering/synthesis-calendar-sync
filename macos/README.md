# One-way availability on macOS

This developer pilot runs separately from the released read-only Mac viewer. It maintains generic Busy entries on one selected calendar. It has no Notion integration, sends no invitations and does not copy a source title, description, location, URL or guest list. It does not participate in multi-computer election. Run only one copy on the selected Mac.

The Swift agent uses EventKit on macOS 14 or later. It can read an exact local calendar or the primary calendar of an existing local Google Workspace MCP connection. The latter needs the desktop Python 3.12 framework and the pinned client on loopback. It reads detailed events and checks free/busy separately. The rolling window spans today and the next 29 local dates. It skips past events and likely availability copies, including Notion markers. Overlapping source entries can have ambiguous availability and stay in review. New Google results that the parser cannot verify stop the pass. The generic label has no classification step.

## Operation

Use build.py with an empty output directory and the desktop app’s icon. This produces a separate ad hoc signed app. All machine-specific selectors and receipts stay outside the repository. The user must grant Calendar access. A route needs an owner-only directory under Application Support, a device binding, a timezone, calendar keys and independent name fingerprints from the separate desktop reader. A Google connector additionally pins the account, local client path and SHA-256. Changing this configuration invalidates the route.

The agent has distinct permission, preview, first, enable, sync and pause operations. Preview is read-only with respect to events. First requires the reviewed plan fingerprint and saves one block. Enable requires the new preview fingerprint. It rereads the destination before and after each operation. Only a verified enabled state accepts sync. The default app window shows status and can pause the worker. Re-enabling requires another preview. A user launch agent calls sync periodically. Keep the computer signed in. Refreshing EventKit verifies the local calendar store. A second device is needed for independent confirmation that changes have arrived through the provider.

The private ledger binds an original occurrence to its destination identifiers and last verified interval. An in-flight write is recorded before saving. Resolve an interrupted operation by inspecting the destination and its original receipt. Never discard a ledger to force a replay or claim an entry by matching time. Unverified edits, changed destination labels, ambiguous ownership or unexpectedly large batches stop the pass. Cancellation of a future block needs repeated evidence at least ten minutes apart. A held source cannot trigger deletion. Pause stops further writes and retains the blocks already made.

## Verification

PlanTests.swift runs against Plan.swift using invented appointments and no EventKit connection. test_google_source.py covers the local connector format and incomplete responses offline. Building the app has no effect on the user’s calendars or login items.
