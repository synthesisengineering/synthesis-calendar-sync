# Synthesis Calendar Sync

See your availability from any of your calendars. Calendar Sync places busy blocks across Google Calendar, iCloud and Outlook. You choose which calendars receive them and whether their readers can see a booking instruction.

A scheduling assistant might see **Family commitment — please ask before booking** at 9:00 and **Focus time — may book over** at 10:00. Someone checking free/busy sees **Busy** for both. The invitation, guests, location and meeting link stay on the source calendar.

## Try it

Open **Synthesis Calendar Sync** to explore an invented day. Switch between the scheduling desk and the shared calendars. The sample runs without an account, network connection or model. The command-line equivalent is `synthesis-calendar-sync demo`.

You can [build from source](#build-from-source) today. Desktop packages contain the native app and CLI together. Builds support Apple silicon and Intel Macs, Windows x64, and Linux x64 and ARM64. Linux also has a portable archive with a per-user installer and uninstaller. Published installers and their checksums appear on [GitHub Releases](https://github.com/synthesisengineering/synthesis-calendar-sync/releases). The standalone product needs no coding agent.

## Set up your calendars

1. **Set up local inference.** Install and start [Ollama](https://ollama.com/download), then open the app’s model controls. Choose a supported model and download it. Calendar Sync uses an installed local model for your events. The smaller Qwen2.5 1.5B is an option for limited memory. Gemma 4 12B is preferred when installed. A download requires internet access and disk space. Classifying calendar text uses no paid tokens.
2. **Connect accounts.** Choose a recognizable local name for each account. Google and Microsoft use your system browser. Apple uses your Apple Account email and an app-specific password. Accounts must permit the calendar access you request. For builds without a registered sign-in client, expand the connection settings and use your organization’s own registration. [Provider setup](docs/accounts.md)
3. **Choose calendars.** Pick one source and one destination, or select several calendars to create paused Busy-only routes in both directions. A route controls one direction. Each direction can have its own audience and policy.
4. **Preview the route.** Compare the proposed titles and the free/busy view. You can authorize the reason and the booking instruction separately, then explicitly allow book-over guidance for focus time. Check the people who can read titles on the destination. A group, unknown reader or unverified sharing arrangement gives everyone the generic Busy title. Booking advice does not grant editing rights.
5. **Enable the reviewed direction.** The preview approval expires after 30 minutes. Changing the route or title-reading audience requires review for richer labels. Use **Sync** for an immediate pass. Install the optional background worker for catch-up while logged in.

### Moving from another blocking tool

Keep the existing tool active while comparing one direction. The owner preview flags matching busy intervals on the destination. Independent appointments can occupy exactly the same time, so inspect the candidate in its original calendar. Exclude a confirmed legacy copy by its event reference on any route where it would be a source. Calendar Sync never takes ownership of an unrelated event. Once the comparison matches your expectations, change the old blocking rule yourself and enable the reviewed replacement direction. Keep its old settings for a possible rollback.

To stop a route, pause it. Pausing keeps the existing blocks. To remove its owned blocks, pause the route and choose removal while the destination is still connected. Disconnecting an account removes its saved credentials after its routes are removed. You can also revoke the app with the provider.

## Command line

The native owner calendar shows Day, Week or Agenda. Open an original to see its owned copies, including the exact title on each destination. Overlapping originals remain separate. Use the desktop reader to rename a writable, non-recurring appointment without guests, or open a supported provider editor. The [iPhone and iPad app](ios/README.md) uses device calendars and Apple's event editor. A desktop computer handles background cross-provider writes.

Commands accept `--json` for scripts. Account names below are examples. Replace the calendar IDs and event references with values from your own local output.

```sh
synthesis-calendar-sync demo
synthesis-calendar-sync demo --fresh
synthesis-calendar-sync --json agenda --sample --from 2027-03-15 --days 7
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
synthesis-calendar-sync enable ROUTE --approval TOKEN_FROM_PREVIEW
synthesis-calendar-sync sync
synthesis-calendar-sync status
synthesis-calendar-sync service install
```

Use `route policy` for destination visibility, `route override` for one event’s category, and `route exclude` for a confirmed legacy block. Each command has `--help`. Use `service uninstall` to remove the background worker. Run the native window or use the same commands directly from a terminal.

## Privacy and reliability

- **What leaves your computer.** The source provider supplies the event. The local model sees its title and notes. The chosen destination receives date or time, a fixed approved label, and a technical ownership marker. The app creates a non-inviting busy event. There is no hosted classification service or usage analytics.
- **Local information.** Account credentials are stored in macOS Keychain, Windows Credential Manager, or the Linux Secret Service. A local SQLite database holds your account aliases, calendar IDs, policy, owned block receipts, timestamps, and classification fingerprints and categories. Cached decisions expire after 90 days. Original titles and descriptions are not stored in that database. The operating system and provider still govern who can read your calendars.
- **What a scheduler sees.** An unavailable local model or an uncertain result produces Busy. iCloud destinations always use Busy. Google and Microsoft destinations can show richer labels only when their title readers can be individually verified and meet your policy. Calendar Sync rechecks sharing during sync. Changes made while the device is offline take effect when the next successful pass runs. Access a reader already had cannot be recalled.
- **Catch-up.** On Windows, Task Scheduler runs a sync at sign-in and every five minutes while you are signed in. Each pass exits when it finishes. On macOS and Linux, a per-user service starts at sign-in and checks every five minutes by default. Calendar Sync covers the preceding 30 days and following 366 days. It follows provider pages before treating any event as absent, preserves date-only events, and tracks recurring occurrences separately. A moved occurrence updates its own block. Other meetings in the same interval retain their identity. Incomplete snapshots preserve the last verified blocks and the status view reports the error.
- **Device ownership.** Use one active Calendar Sync installation for a set of routes. The local lock coordinates desktop, command-line and background activity using the same state directory. Independent installations have independent credentials, approvals and journals.

## Build from source

Install a current stable Rust toolchain with Cargo. Linux also needs a native C toolchain, D-Bus/Secret Service, and the Wayland or X11 and OpenGL desktop libraries. The CI workflow records the Debian packages used for reproducible builds.

```sh
cargo build --locked --release --workspace
cargo test --locked --workspace
cargo run --locked -p synthesis-calendar-sync -- demo
cargo run --locked -p calendar-sync-desktop
```

Calendar Sync is part of the [synthesis work system](https://synthesiswork.org/). [Apache License 2.0](LICENSE).
