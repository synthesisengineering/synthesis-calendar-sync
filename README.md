# Synthesis Calendar

See your availability from any of your calendars. Calendar Sync places busy blocks across Google Calendar, iCloud and Outlook. You choose which calendars receive them and whether their readers can see a booking instruction.

A scheduling assistant might see **Ask first — family commitment** at 9:00, **May book over — focus time** at 10:00 and **Ask if needed — flexible** at 12:30. The instruction comes first so it fits in a narrow calendar column. Someone checking free/busy sees **Busy** for all three. The invitation, guests, location and meeting link stay on the source calendar. Google may show the creating account’s email address to people who can open event details.

**Preview 3** combines the owner calendar, review controls, privacy filters and sync protection. Calendar Sync is the service name. Package IDs and the existing command stay the same. [Review and recovery guide](docs/calendar-safety.md) · [iPhone and iPad](ios/README.md).

## Try it

Choose **Five commitments** in the calendar to see an invented day. Expand the advisory call and compare it with the overlapping project meeting. On the command line the same view is `synthesis-calendar-sync --json agenda --story --from 2027-03-16 --days 1`. The sample makes no network calls.

First launch opens account setup. **Try a sample** is optional. When you return, Calendar opens the current date in your chosen view. The sample runs without an account or network connection. The command-line equivalent is `synthesis-calendar-sync demo`.

In a source build, open **Assistant view → Google Calendar demo**. The six events on March 16, 2027 use Eastern time. Start with **No approval** and compare **Owner only** with **Approve both readers**. The owner and scheduler can both see a shared title, so both must be approved before scheduling instructions appear. Switch between **Google events**, **Title reader** and **Free/busy only**. The last view always shows six Busy blocks. **Withdraw approval** returns the saved titles to Busy. No change leaves the simulation.

For the isolated desktop view, launch `synthesis-calendar-sync-desktop --view google-demo`. In the CLI, `demo --google-view calendar --google-audience approved --json` shows the simulated Google summaries under `google_events`. Use `titles` or `free-busy` for the two viewer projections. Omitting the audience keeps the titles private. The other audience choices are `unapproved`, `incomplete` and `withdrawn`.

You can [build from source](#build-from-source) today. Desktop packages contain the native app and CLI together. Builds support Apple silicon and Intel Macs, Windows x64, and Linux x64 and ARM64. Linux also has a portable archive with a per-user installer and uninstaller. Published installers and their checksums appear on [GitHub Releases](https://github.com/synthesisengineering/synthesis-calendar-sync/releases). The standalone product needs no coding agent.

### Keep a day organized

Choose **Day**, **Week**, **Month** or **Agenda**. Press **T** to return to today, **R** to review the selected event, or use the arrows to navigate. The display menu includes text zoom, higher contrast and local reminders. Provider reminders work independently.

**Invitations** lists replies. **Review** shows unresolved decisions separately from service health. Inspect the affected minutes and current evidence. A matching time alone cannot authorize removing a block. Use the change preview to see who could be notified. An interrupted submission stays blocked until its outcome is known.

Choose **Protect draft on this device** to keep a draft after quitting. The app uses the operating system credential store to protect a local key. An unsaved choice stays in memory. Reconnecting does not send anything. See the [review and recovery guide](docs/calendar-safety.md).

### Check what is running

Open **Sync health** or start the desktop with `--view health`. Each account route shows its last report, an overdue check, a pause, or an action such as reviewing title access. The open panel refreshes automatically. A fifteen-minute gap is a warning to check the sync computer. The calendar may still contain older holds.

On a Mac with the [single-computer jobs](macos/README.md) already installed, the default profile also shows their separate coverage, duplicate, protected-time and review counts. Read the same summary with `synthesis-calendar-sync status --json` under `local_workers`. The summary excludes event titles, names of accounts, raw errors, identifiers and approval digests. The jobs only write Busy. Starting the app never installs another job. Keep each direction under one writer.

### Inspect your copies on a Mac

Choose **Calendar → Calendars on this Mac**, select both sides of a direction and choose **Group Busy blocks using local sync records**. Open the original to inspect each actual destination title. Filter to one calendar to see just its entries. This optional lookup compares selected occurrences against locally saved source and destination identities and block times. Missing or ambiguous evidence keeps the entries separate. A scheduling instruction in the demo has no effect on a real block.

The corresponding Mac command is `mac compare --include-agenda --match-local-blocks` with a `--calendar` key for each selected calendar. Use `mac list` to choose keys. The agenda includes private titles in its output. Omit the two agenda flags to compare just availability. Neither summary checks nor the comparison change any calendar.

## Set up your calendars

1. **Choose local suggestions.** On a new Mac profile, Automatic uses Apple’s on-device model when the system reports it ready for your language. Calendar Lite is included and works offline if Apple’s model is unavailable. Windows and Linux start with Calendar Lite. In Manage you can select a specific model, pause suggestions, or choose an installed local Ollama model, including OpenAI gpt-oss. No model download or paid API account is needed to begin.
2. **Connect accounts.** Name each account. Google and Microsoft open the system browser in builds with publisher sign-in enabled. If the sign-in button is unavailable, choose a supported connection or a registered build. Remote iCloud uses an app-specific password. On macOS you can also select calendars already on this Mac for viewing. [Provider setup](docs/accounts.md)
3. **Choose calendars.** Two-way availability starts each selected pair with two paused Busy-only directions. You can pick **One direction** for a calendar that should only send or receive. Each direction has its own audience and policy. In the paired Mac setup, iCloud can receive availability. It cannot send it.
4. **Preview the route.** Compare the proposed titles and the free/busy view. You can authorize the reason and the booking instruction separately, then explicitly allow book-over guidance for focus time. Check the people who can read titles on the destination. A group, unknown reader or unverified sharing arrangement gives everyone the generic Busy title. Booking advice does not grant editing rights.
5. **Choose the sync computer and enable the reviewed direction.** New profiles start in read-only observation. In **Migration**, choose a single sync computer, or enroll your computers with an independent authority under **Devices**. After leaving observation, grant event write access and enable the reviewed route. A preview approval lasts 30 minutes. Install the optional background worker on each enrolled computer that should check for takeover.

### Moving from another blocking tool

Open **Migration** and compare one source and destination. Practice with the invented calendars or select a connected route. The report shows the original, the actual destination title, uncovered times, and possible duplicate or stale blocks. Overlapping appointments and shared invitations remain visible. You can ask the local model which entry to inspect, confirm a copy, mark an independent appointment, or undo a decision. Confirmation groups the events locally. A confirmed foreign copy remains under its original owner. While observing, the desktop, CLI and scheduled worker issue no new calendar changes, including for previously enabled routes.

In **Migration → Coverage over time**, save a baseline while your existing blocking rule is active. Choose **Compare** after changing one direction in your blocking tool. Calendar Sync rereads both calendars over the saved dates and time zone. The report shows which originals appeared, moved or disappeared and which gained or lost a destination block. A simultaneous invitation can be marked independent. In the invented example, simulate the loss of a block to practice the comparison. [Notion Calendar event blocking](https://www.notion.com/help/blocking)

The baseline stays on the computer where you saved it. It holds times, coverage states and hashed event references. The app fetches current titles when you open the comparison. If either calendar cannot return every page, the app keeps the previous baseline and reports the failed read.

To switch, review the matches and gaps, turn off the old rule for that direction, and compare again before enabling the reviewed Calendar Sync direction. To switch back, pause the direction. **Preview route retirement** lists the owned destination blocks and shows whether each has a visible marker or a saved receipt. The preview works in observation as well. After checking any pending operations, use `route remove ROUTE --confirm --keep-route` while the destination is connected. This removes Synthesis’s blocks and keeps the paused direction, its reviewed relationships and its baseline. Restore your old rule and choose **Compare current coverage** to check those same dates. A fresh preview is required before Synthesis can resume writing. Existing invitations and confirmed foreign blocks remain with their original owner.

## Command line

The native owner calendar shows Day, Week or Agenda. Open an original to see its owned copies, including the exact title on each destination. Overlapping originals remain separate. Use the desktop reader to rename a writable, non-recurring appointment without guests, or open a supported provider editor. The [iPhone and iPad app](ios/README.md) uses device calendars and Apple's event editor. A desktop computer handles background cross-provider writes.

Commands accept `--json` for scripts. Account names below are examples. Replace the calendar IDs and event references with values from your own local output.

```sh
synthesis-calendar-sync demo
synthesis-calendar-sync demo --fresh
synthesis-calendar-sync --json agenda --sample --from 2027-03-15 --days 7
synthesis-calendar-sync migration review --sample
synthesis-calendar-sync migration review --sample --suggest
synthesis-calendar-sync migration baseline --sample
synthesis-calendar-sync migration compare --sample --simulate-unblock
synthesis-calendar-sync agenda
synthesis-calendar-sync model status
synthesis-calendar-sync model setup --model qwen2.5:1.5b
synthesis-calendar-sync connect google --name studio
synthesis-calendar-sync connect outlook --name office
synthesis-calendar-sync connect icloud --name home --username "person@example.com"
synthesis-calendar-sync calendars studio
synthesis-calendar-sync calendars office
synthesis-calendar-sync route add --from studio/source-id --to office/destination-id
synthesis-calendar-sync route mesh --calendar studio/source-id --calendar office/destination-id --calendar home/home-id
synthesis-calendar-sync --json preview ROUTE
synthesis-calendar-sync preview ROUTE --viewer availability
synthesis-calendar-sync migration baseline ROUTE --days 30
synthesis-calendar-sync migration compare ROUTE
synthesis-calendar-sync route remove ROUTE --dry-run
synthesis-calendar-sync migration leave --confirm --single-computer home
synthesis-calendar-sync authorize-writes office
synthesis-calendar-sync enable ROUTE --approval TOKEN_FROM_PREVIEW
synthesis-calendar-sync sync
synthesis-calendar-sync status
synthesis-calendar-sync service install
```

Use `route policy` for destination visibility, `route override` for one event’s category, and `route exclude` for a confirmed legacy block. Each command has `--help`. Use `service uninstall` to remove the background worker. Run the native window or use the same commands directly from a terminal.

## Privacy and reliability

- **What leaves your computer.** The source provider supplies the event. The built-in language model receives only a title. Optional local services can also receive evidence when you ask for a comparison. The chosen destination receives date or time, a fixed approved label, and a technical ownership marker. The app creates a non-inviting busy event. There is no hosted classification service or usage analytics.
- **Local information.** Account credentials are stored in macOS Keychain, Windows Credential Manager, or the Linux Secret Service. A local SQLite database holds your account aliases, calendar IDs, policy, owned block receipts, timestamps, and classification fingerprints and categories. Cached decisions expire after 90 days. Original titles and descriptions are not stored in that database. The operating system and provider still govern who can read your calendars.
- **What a scheduler sees.** An unavailable local model or an uncertain result produces Busy. iCloud destinations always use Busy. Google and Microsoft destinations can show richer labels only when their title readers can be individually verified and meet your policy. Calendar Sync rechecks sharing during sync. Changes made while the device is offline take effect when the next successful pass runs. Access a reader already had cannot be recalled.
- **Catch-up.** On Windows, Task Scheduler runs a sync at sign-in and every five minutes while you are signed in. Each pass exits when it finishes. On macOS and Linux, a per-user service starts at sign-in and checks every five minutes by default. Calendar Sync covers the preceding 30 days and following 366 days. It follows provider pages before treating any event as absent, preserves date-only events, and tracks recurring occurrences separately. A moved occurrence updates its own block. Other meetings in the same interval retain their identity. Incomplete snapshots preserve the last verified blocks and the status view reports the error.
- **Device ownership.** Use an existing Google account or a private SSH host to coordinate two computers, or keep sync on one computer. The shared authority chooses one sync computer. An enrolled standby takes over when its lease expires and the standby can read the calendars. A returning computer offers a handback choice. Each device keeps its provider credentials locally. If the result of a provider write is uncertain, the new writer checks the exact block before sending another change. An unreachable authority stops new writes. [Set up device failover](docs/coordination.md)

## Build from source

Install a current stable Rust toolchain with Cargo. Linux also needs a native C toolchain, D-Bus/Secret Service, and the Wayland or X11 and OpenGL desktop libraries. The CI workflow records the Debian packages used for reproducible builds.

```sh
cargo build --locked --release --workspace
cargo test --locked --workspace
cargo run --locked -p synthesis-calendar-sync -- demo
cargo run --locked -p calendar-sync-desktop
```

Calendar Sync is part of the [synthesis work system](https://synthesiswork.org/). [Apache License 2.0](LICENSE).

### Reproduce the failover walkthrough

The acceptance harness launches separate Home, Travel and Viewer profiles, an independent local authority or a revision-checked Google Docs and Drive fixture, and three loopback calendar services. The disposable CLI uses invented credentials and accepts calendar traffic only on loopback. Python 3.12 or newer runs the harness. The regular release CLI and your account configuration stay separate.

```sh
cargo install --locked --path crates/cli --features disposable-providers --root target/fixture-cli
python3 -B tests/disposable/failover.py --binary target/fixture-cli/bin/synthesis-calendar-sync --report target/outlook.json
python3 -B tests/disposable/failover.py --transport google --binary target/fixture-cli/bin/synthesis-calendar-sync --report target/google-account.json
python3 -B tests/disposable/failover.py --binary target/fixture-cli/bin/synthesis-calendar-sync --interrupt-provider google --report target/google.json
python3 -B tests/disposable/failover.py --binary target/fixture-cli/bin/synthesis-calendar-sync --interrupt-provider icloud --report target/icloud.json
python3 -B tests/disposable/report.py target/outlook.json target/google.json target/icloud.json --output target/handoff.html
```

On Windows, use `python` and include `.exe` in the binary path. Each run interrupts a different provider after it saves a real HTTP request, verifies 100 inconclusive readbacks, and checks the same remote object after recovery. With a supported local Ollama model the two sample appointments receive their classified labels. Without one they receive Busy.
