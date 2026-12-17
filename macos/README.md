# One-way availability on macOS

This developer pilot runs separately from the released read-only Mac viewer. It maintains generic Busy entries on one selected calendar. It has no Notion integration, sends no invitations and does not copy a source title, description, location, URL or guest list. It does not participate in multi-computer election. Run only one copy on the selected Mac.

The Swift agent uses EventKit on macOS 14 or later. It can read an exact local calendar or the primary calendar of an existing local Google Workspace MCP connection. The latter needs the desktop Python 3.12 framework and the pinned client on loopback. It reads detailed events and checks free/busy separately. The rolling window spans today and the next 29 local dates. It skips past events and likely availability copies, including Notion markers. Overlapping source entries can have ambiguous availability and stay in review. New Google results that the parser cannot verify stop the pass. The generic label has no classification step.

## Operation

The personal job checks the configured local name from macOS System Configuration. Only its exact short name or that name with the Bonjour suffix `.local` can match the saved device fingerprint. Network hostnames cannot authorize a writer. If the name is unavailable, the job waits 2, 5 and 15 seconds before giving up. A different computer name or time zone stops the pass immediately. The check happens before reading a calendar.

Run `preflight` to check an existing route without opening a calendar. The worker saves `preflight.json` with the attempt count and any failed check. It keeps `permission.json`, `preview.json` and `preview-review.json` separate from the running job’s `status.json`. The macOS permission dialog does not hold the worker lock. Verify the scheduled report and the ledger’s last successful read before relying on a run.

Use build.py with an empty output directory and the desktop app’s icon. This produces a separate ad hoc signed app. All machine-specific selectors and receipts stay outside the repository. The user must grant Calendar access. A route needs an owner-only directory under Application Support, a device binding, a timezone, calendar keys and independent name fingerprints from the separate desktop reader. A Google connector additionally pins the account, local client path and SHA-256. Changing this configuration invalidates the route.

The agent has distinct permission, preview, first, enable, sync and pause operations. Preview is read-only with respect to events. First requires the reviewed plan fingerprint and saves one block. Enable requires the new preview fingerprint. It rereads the destination before and after each operation. Only a verified enabled state accepts sync. The default app window shows status and can pause the worker. Re-enabling requires another preview. A user launch agent calls sync periodically. Keep the computer signed in. Refreshing EventKit verifies the local calendar store. A second device is needed for independent confirmation that changes have arrived through the provider.

The private ledger binds an original occurrence to its destination identifiers and last verified interval. An in-flight write is recorded before saving. Resolve an interrupted operation by inspecting the destination and its original receipt. Never discard a ledger to force a replay or claim an entry by matching time. Unverified edits, changed destination labels, ambiguous ownership or unexpectedly large batches stop the pass. Cancellation of a future block needs repeated evidence at least ten minutes apart. A held source cannot trigger deletion. Pause stops further writes and retains the blocks already made.

## Reviewing overlapping Google entries

The Google connector holds overlaps for individual review. Combined free/busy cannot identify which event reserves the time. Check the organizer, the series and independent occurrences, availability, invitation response and evidence of existing mirrors before choosing an original. Never treat a matching time as proof of ownership.

The developer workflow accepts an owner-only file named `review-batch.json` in the route directory. It contains the ledger's `routeHash` and a `stamps` dictionary. Its keys are the same hashed account and occurrence identities used by the reader. Its values come from `review_stamp(key, item)` on the exact reviewed connector records. Keep it and the ledger on the device. The file never contains raw event data.

Use `preview-review` on the enabled route and check the proposed times and counts. Only `apply-review` with the matching digest can activate those decisions. A review batch can add at most 12 blocks, with no moves or removals. A changed record cannot reuse its stamp. The agent retains the accepted decisions in its ledger. Archive the batch after verifying the results. Ordinary sync ignores the staging file.

For overlapping approved originals, the earliest start covers shared minutes. The next occurrence reserves only its uncovered remainder. A contained event needs no extra block. The originals retain their separate identities. A changed record with an unresolved overlap needs another review. A generic placeholder, an unavailable source, a free event or an expired event cannot gain eligibility from a review.

## Verification

PlanTests.swift runs against Plan.swift using invented appointments and no EventKit connection. test_google_source.py covers the local connector format and incomplete responses offline. Building the app has no effect on the user’s calendars or login items.

## Google primary to Google primary

The separate google_direction.py worker uses the local Workspace MCP 2.1.0 library through its authenticated Google service. Each account must own the primary calendar the service returns. Use a single Mac and the configured calendar time zone. This worker does not require access to the iCloud ledger. Keep the Google direction's owner-only directory in Application Support. It contains the account pair, a random key and write receipts. Never put that directory in a repository or copy it to a second writer.

The worker reads expanded occurrences and checks them against Google free/busy over a rolling 30 days. It ignores incoming placeholders. It subtracts existing destination coverage, then allocates overlapping uncovered minutes once. It writes private, opaque Busy events from the destination account with reminders off and no guests. No title guidance or source identifier is sent. A private block appears as busy time to a reader with event details. The owner can see the destination account as creator.

Prepare saves an inactive direction. Preview returns a digest for the proposed changes. First uses that digest to fill one gap. Check all other automation that might copy this block back. A new matching source placeholder stops enablement. Withdraw-first accepts only the ID of the one verified trial event on the disabled direction. It cannot delete a prior block. A separate provider can also copy the event to a third calendar. Inspect that destination within the approved access boundary.

After the former writer is off, preview again and enable only the reviewed digest. The periodic sync command requires an enabled direction. The worker checks each destination slot again and journals the request before writing. On a lost response it reads the known Google ID. An uncertain result stops the run. Moves and removals require matching saved fields, the private ownership tag and a matching Google version. A missing source must stay absent for at least ten minutes before deletion of its future owned block. Pause disables further scheduled writes. It leaves existing events intact.

test_google_direction.py exercises overlapping sources and existing blocks, changed plans, interrupted requests, returned copies, manual edits, moves and cancellations using in-memory calendars.

## Four Google directions on one Mac

When two source calendars block to each other and into a third, the destinations need a shared plan. A private Google event can still trigger an automatic copy by a different service. Switching just one direction can therefore duplicate the event at both sources and at the third calendar.

The Google group worker takes one snapshot per calendar and compares expanded occurrences with free/busy. It identifies incoming placeholders before constructing any outgoing plan. The third calendar receives the union of uncovered source times. A separate list of protected intervals keeps unmatched commitments on that calendar even if the legacy system retracts its copies. The other two destinations use the opposite source and subtract current coverage. Blocks are private and opaque. Only the destination account creates its own events.

1. Run prepare with the three approved primary identities, protected local start times, duration and zone. It records an owner-only baseline with hashed identifiers, recurrence schedules and the three separate receipt files. Check the current writer, downstream rules, declared window and the schedule outside it before stopping the incumbent.
2. Install the group job on exactly one Mac. It runs an audit before registration. The job waits without writing to a calendar in stage zero. Keep the old independent one-direction Google worker disabled.
3. After both rules to the third calendar are off, use third with the reviewed group digest. Verify coverage, preservation of protected times and a readback showing no new overlaps. The two sources remain under their former writer.
4. After both cross-rules are off, use pair with the next digest. Check the three listings, their free/busy unions, any returned placeholders and the next scheduled pass. The two sides never forward a marked incoming block.

The login job runs sync every five minutes while the user is signed in and the Mac is awake. The rolling window includes events beginning within 30 days. The worker checks complete event endpoints and limits coverage comparisons to the interval Google evaluated. It does not recreate infinite recurring rules. Large initial transfers journal disjoint Google IDs before sending batches, then verify each saved event. A failed readback requires investigation before any replay. Audit reports the stage and observed coverage. Pause leaves existing events and ownership files intact.

To inspect the installation, use the group folder in the app's Application Support directory. The scheduled worker writes status.json. Manual operations write last-review.json. Stage receipts record aggregate changes and the verified coverage. Keep those records local. Never replace a missing receipt with an event matched by time or title.
