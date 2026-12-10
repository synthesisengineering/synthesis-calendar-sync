# Use a second computer for automatic takeover

A new installation opens in observation. To use one computer, choose **Single computer** when you are ready to enable sync. For automatic takeover, select **Google account** or **SSH host** in **Sync devices**. Both computers must reach the same authority. You can create original events in any calendar app while the sync computer is running.

## Pair through an existing Google account

1. On the home computer, open **Sync devices**, select **Google account**, and sign in. Select the Google account you want to hold the private coordination document. This asks for access to the app’s own files. Calendar access is a separate sign-in.
2. Choose the option to create a group, give the computer a name, and create the group once. The home computer is enrolled. Observation stays on.
3. Reveal the private pairing code on Home. On the traveling computer, sign in to the same Google account, choose the option to join a group, enter a distinct device name, and paste the code into the password field. Transfer the code privately. It contains the document decryption key.
4. On Home, enroll the traveling computer as a standby. Install background sync on both computers when you want them to check automatically. Continue observing until you have reviewed each calendar direction.

Either computer can create the group. If Travel is available first, create it there, have Home join it, and confirm Home’s enrollment on Travel. Creating the document leaves the group in observation. You can choose Home to handle the first approved direction when both devices are ready.

For a source build, enable the Google Drive and Google Docs APIs in the same desktop OAuth registration and supply its client ID on both devices. If the Google registration supplies a desktop client secret, enter the matching parameter in the native setup. An installed build can include these registration parameters. Both computers must use the same app registration for the app-file permission to recognize the same document. [Google app-file permissions](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)

The CLI provides the same setup. Run the first three commands on Home, the next two on Travel, and the last on Home. Join reads the code privately from the terminal or standard input. The reveal command prints the code, so use a private terminal.

If the default browser opens the wrong profile, add `--manual-browser` to the Google sign-in command. Open the resulting short-lived Google URL in the intended browser profile on that same computer. After pairing, both devices can compare the nonsecret `group_fingerprint` from `coordination profile` to confirm membership in the same group.

```sh
synthesis-calendar-sync coordination google-sign-in
synthesis-calendar-sync coordination google-create --device home
synthesis-calendar-sync coordination google-pair-code

synthesis-calendar-sync coordination google-sign-in
synthesis-calendar-sync coordination google-join --device travel

synthesis-calendar-sync coordination enroll travel
```

### Test the computers before connecting calendars

The `google-coordination-pilot` build pairs through the real Google account and confines calendar operations to invented calendars on the device’s loopback interface. The [two-computer trial](../tests/disposable/physical_pair.md) exercises automatic takeover and an explicit handback. A temporary, mutually authenticated connection on private Wi-Fi or Ethernet can share the invented calendars during the test. The Google coordination service itself requires only internet access.

After both participants finish the trial and you choose to switch to the standard app, use `pilot transition --confirm` on each computer with its pilot binary and profile. It checks the shared group and local state, including observation, the empty configuration and the absence of outstanding operations. Open the same profile with the matching standard build. The Google enrollment stays in that computer’s local vault and the app starts with zero calendar accounts and directions. You can then authorize individual calendar connections when you are ready.

Google stores one encrypted document with the lease, approved settings and pending and confirmed operations. The devices share a key which stays outside that document. Google can see the document and its update times. Editing, copying, deleting or restoring the document can interrupt sync. The app checks its file identity, the authenticated contents, Google's response time and the required document revision. A concurrent edit forces a fresh read. An unavailable account or an uncertain outcome pauses affected writes and preserves existing calendar blocks. A device can resume after it reaches the original document. If consent has expired, use **Reconnect Google** with the same account. This reuses the saved desktop registration and pairing. The app checks document capacity before reserving new operations and stops on Google API quota errors. [Google Docs revision checks](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/batchUpdate) · [Google Docs usage limits](https://developers.google.com/workspace/docs/api/limits)

## Pair through an SSH host

Choose an always-on machine you control that can stay online when either computer sleeps. Install the Calendar Sync CLI there and configure an OpenSSH host alias on both computers. Verify the server’s host key through a trusted channel. Test that the same remote user can run `synthesis-calendar-sync --version` without an interactive password prompt.

On the first computer, run the following commands. Change the device name and SSH host alias to yours.

```sh
synthesis-calendar-sync coordination attach --device home --ssh calendar-authority
synthesis-calendar-sync coordination enroll home
```

On the second computer, attach to that same SSH host and user.

```sh
synthesis-calendar-sync coordination attach --device travel --ssh calendar-authority
```

From the enrolled first computer, run `synthesis-calendar-sync coordination enroll travel`. Sign in to the same provider accounts on the second computer. Use the same local account names on both. Each device verifies the signed-in account's provider identity. Review the first computer's privacy settings and calendar directions before leaving observation and enabling a direction. An enrolled computer can retrieve the approved settings with `synthesis-calendar-sync coordination pull`. Its own observation preference still controls whether it participates. Install background sync on each computer that should check for takeover.

## Watch progress and choose which computer continues

`synthesis-calendar-sync coordination status` shows the current syncing computer, standbys, ownership generation, outstanding operations and the last completed coverage check. The authority measures lease expiry on its own clock. The default lease is 15 minutes. The first registration can choose a different window with `--lease-seconds`. Allow time for the scheduled interval and a full provider pass. After an expiry, an enrolled standby verifies provider access before taking over. A provider-wide outage leaves coverage delayed.

When the previous computer returns, the current one keeps syncing. To keep the traveling computer and dismiss the choice, run `synthesis-calendar-sync coordination handback travel`. To return responsibility to the home computer, run `synthesis-calendar-sync coordination handback home`. A change of holder increments the generation and fences earlier workers. The service also records an outstanding choice when contenders race for ownership.

If a provider accepted a write but lost its reply, the next worker checks the owned resource. It can resume once the resource proves the intended result. An uncertain operation remains pending across restarts and handbacks. Other keys can proceed. An authenticated refusal, such as a provider rejecting an expired credential, allows the operation to be attempted again after the underlying problem is resolved. The last full coverage check remains stale while a write is unsettled. Before it lets a Google-coordinated calendar request leave the computer, the app reads back the current holder, policy and exact send permission. If a handoff or observation switch occurred while the Google reply was on its way, the old worker withdraws its unsent request. Entering observation stops new sends. The authority shows already-issued requests under `in_flight` and reports `settling` while their outcome remains unknown. An enrolled device can run `synthesis-calendar-sync coordination settle` to verify those requests with read-only provider lookups. An ordinary sync in shared observation can perform the same check. The observation switch stays on.

## What each machine stores

Provider credentials stay on each enrolled computer. Approved directions, verified account identities, confirmed migration relationships, pending mirror operations and confirmed receipts are recorded on the authority. The journal encrypts policy snapshots, operation payloads and receipts with AES-256-GCM. Its database also contains device names, opaque mirror keys, generation numbers and timestamps used for election. Original event subjects and notes are excluded from the coordination protocol.

The SSH connection uses the owner’s configured credentials, strict host-key verification and noninteractive authentication. Each device also has a separate random identity token. The authority stores its digest. A registered viewer needs an enrolled computer to authorize it as a standby after the first enrollment. Access to the authority host and its operating-system user is an administrative capability. Use a dedicated user and encrypted storage on that host. Restrict an SSH key to the fixed remote command `synthesis-calendar-sync --json coordination serve` when the same key does not need an interactive login.

Back up the authority directory securely, including `authority.sqlite` and `authority-journal.key`, while the authority is stopped or using a consistent filesystem snapshot. A backup of the database alone cannot decrypt its journal. Protect the local device's data directory, which holds its independent token. Reusing the same directory on two computers would copy their identity. Each computer needs its own profile.

For a single computer or a disposable test, `coordination attach --device home --local /absolute/authority-directory` starts the installed CLI as a separate process for each request. A directory on either laptop shares that laptop’s availability. For independent failover, use Google account coordination or the SSH authority. Give each authority one live database on local storage and restore a backup only after all earlier authority instances are stopped.

## Verify the SSH transport with invented calendars

On macOS or Linux with the OpenSSH client and server installed, create a private test directory below your home directory. OpenSSH checks the ownership and permissions of the authorized-key file and its parent directories. From the repository root, run the rehearsal with the disposable-provider build.

```sh
cargo build --locked -p synthesis-calendar-sync --features disposable-providers
mkdir -p -m 700 "$HOME/calendar-sync-tests"
python3 -B tests/disposable/ssh_authority.py --binary target/debug/synthesis-calendar-sync --key-root "$HOME/calendar-sync-tests"
```

The rehearsal starts a loopback SSH server with fresh keys, an isolated client configuration, two app profiles and invented Google and Outlook calendars. It verifies a normal sync, rejection of a changed SSH host key, and read-only recovery while observation remains enabled after a worker loses a provider reply. It removes the temporary credentials and profiles when it finishes.
