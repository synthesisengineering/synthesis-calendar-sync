# Installing Synthesis Calendar

## Mac App Store distribution

The Store target is a separate Apple silicon app for macOS 13 and later. It runs from its own sandbox and uses the calendars selected in Accounts. See [Store support](../docs/mac-support.md) and [privacy](../docs/mac-privacy.md). The signed direct app and its private workers do not participate in the Store build. Do not run an overlapping direction in two apps.

Run `cargo fetch --locked` and `python3.12 packaging/build_mac_store.py --check` from the repository root. Omit publisher OAuth environment variables. The Store build unpacks the checksum-verified winit crate in a temporary directory, removes its private macOS blur calls, and verifies that Cargo selected that copy. The build uses the frozen dependency graph. Other builds and the shared registry are unaffected. Recheck the backend when changing winit. Retire the patch when the upstream library provides a public implementation.

Prepare the pinned model in the release directory as described below. Use `mac_store.py prepare` with a fresh output directory under `dist` and the next numeric build. It compiles the two Swift helpers, signs a test copy inside out, checks the four executables for the rejected window APIs and private frameworks, verifies the effective entitlements and runs the packaged sample in a disposable profile. Review the four native screenshots and the [listing metadata](mac_store_listing.json) together.

Use `mac_store.py sign` on the same checked directory and fingerprint. Supply a new distribution directory, team ID, the Mac App Store profile and the Mac App Distribution and Mac Installer Distribution certificate fingerprints. The private keys stay in the signing Mac’s Keychain. The script compares the restored installer payload with the signed bundle. Keep the package digest with the processing receipt. Submit only after the app information, pricing, availability, help, privacy and export questions have been verified in App Store Connect. Select manual release.

## Direct downloads

Each native package contains the desktop app and the `synthesis-calendar-sync` command. Open the app to explore the invented calendar. In **Assistant view**, compare the exact titles displayed on each sample destination. Connecting an account and enabling a route are separate actions.

| Platform | Install | Remove |
| --- | --- | --- |
| macOS 13 or later | Open the `.pkg` for Apple Silicon or Intel and launch **Synthesis Calendar** from Applications. The installer puts its CLI link in `/usr/local/bin`. For an account without administrator access, extract the `.zip` and move the app into your own Applications folder. The command is inside the app under `Contents/MacOS`. | In **Sync health**, choose **Remove background startup** if enabled. Quit the app and move it to the Trash. If you used the package, remove the `/usr/local/bin/synthesis-calendar-sync` link pointing to that app. |
| Windows x64 | Open the `-setup.exe`. The user installer adds the desktop app to Start and its CLI directory to the user’s PATH. New terminals pick up the change. For a portable copy, extract both executables from the `.zip` to the same folder. | Select **Synthesis Calendar** under **Settings → Apps → Installed apps** and choose **Uninstall**. For a portable copy, turn off background startup in the app, quit and remove the extracted folder. |
| Debian or Ubuntu, x64 or ARM64 | Open the `.deb` with the system package installer. The app appears in the applications menu. The package declares its required graphics libraries and glibc version. | Turn off background startup in **Sync health**, then remove the package using the system package manager. |
| Other glibc Linux desktops, x64 or ARM64 | Extract the `.tar.gz` and run its `install.sh` as your regular user. The script installs the desktop launcher and puts command links in `~/.local/bin`. The app uses the desktop’s X11 or Wayland, OpenGL and Secret Service facilities. | Run the supplied `uninstall.sh` from `${XDG_DATA_HOME:-$HOME/.local/share}/synthesis-calendar-sync`. |

To remove synced copies from connected calendars, pause and remove each route in the app before uninstalling. Disconnect the accounts in **Accounts** to remove their stored credentials. A reinstall can reuse the local database and settings.

## Building and checking a package

Use stable Rust, Python 3.11 or later and the packaging utilities for the target OS. macOS uses `iconutil`, `codesign`, `pkgbuild` and `ditto`. Windows uses Inno Setup 6. Linux uses GNU `readelf` and `dpkg-deb`.

```sh
cargo build --locked --workspace --release
python3 packaging/package.py --bin-dir target/release --target aarch64-apple-darwin --output artifacts
python3 packaging/smoke.py --packages artifacts --target aarch64-apple-darwin --screenshot captures/calendar.png
```

Substitute the Rust target matching the machine. The smoke check renders the owner calendar and assistant view in real native windows. Its `--install` mode exercises the system installer on a disposable runner. The packaged demo uses invented calendars and an isolated data directory.

For an offline edition, run `python3 packaging/prepare_model.py --bin-dir target/release` before packaging. To build without network access, add `--source DIRECTORY` with the pinned tokenizer and model weights. This stages only the files verified against the manifest and their Apache 2.0 notice. Keep the signed in-app manifest and the model revision together. Test using `python3 packaging/verify_model.py --cli target/release/synthesis-calendar-sync --source target/release/smollm2-135m-12fd25f7`, adding the Windows executable extension where needed. It uses temporary profiles, invented titles and a corrupted copy. This check is independent of the desktop publisher signature.

## Release configuration

The **Release native downloads** workflow accepts an existing tag matching the workspace version. Use a prerelease version such as `0.1.0-preview.1` with tag `v0.1.0-preview.1` for a developer preview. Reserve `v0.1.0` for the stable release that ecosystem onboarding installs. The workflow checks this pairing before it builds and tests five native targets. Stable builds require both desktop OAuth registrations and verified platform signatures.

| Purpose | GitHub Actions configuration |
| --- | --- |
| Desktop OAuth | Set repository variables `SCS_GOOGLE_CLIENT_ID` and `SCS_MICROSOFT_CLIENT_ID`, and the Google desktop-client parameter in the `SCS_GOOGLE_DESKTOP_SECRET` secret. Use desktop/native registrations that support the loopback redirect. Installed-app credentials are distributed with the application. |
| macOS publisher | Store the Developer ID Application and Installer identities as `MAC_APP_IDENTITY` and `MAC_INSTALLER_IDENTITY`, with base64 PKCS#12 files in `MAC_APP_P12` and `MAC_INSTALLER_P12`, and their password in `MAC_P12_PASSWORD`. Store the base64 notarization key, its ID and its issuer as `APPLE_NOTARY_P8`, `APPLE_NOTARY_KEY_ID` and `APPLE_NOTARY_ISSUER`. These are GitHub Actions secrets. |
| Windows publisher using Microsoft Artifact Signing | Configure an organization-owned public-trust certificate profile and a GitHub federated identity for its release tags. Grant the identity the certificate profile signer role. Set repository variables `WINDOWS_SIGNING_CLIENT_ID`, `WINDOWS_SIGNING_TENANT_ID`, `WINDOWS_SIGNING_SUBSCRIPTION_ID`, `WINDOWS_SIGNING_ENDPOINT`, `WINDOWS_SIGNING_ACCOUNT` and `WINDOWS_SIGNING_PROFILE`. The tagged release requests a short-lived token, timestamps its signatures and verifies the two binaries and installer. [Microsoft signing integrations](https://learn.microsoft.com/en-us/azure/artifact-signing/how-to-signing-integrations) |
| Windows publisher using a certificate | Leave `WINDOWS_SIGNING_ENDPOINT` unset and store the base64 Authenticode PFX and its password in the `WINDOWS_AUTHENTICODE_PFX` and `WINDOWS_PFX_PASSWORD` secrets. The same signature verification applies. |

Versioned downloads use `synthesis-calendar-sync-{version}-{rust-target}` with the platform extension. Each target includes SHA-256 digests for its installer and portable archive. A stable release also includes unversioned native installer names for product-page links, the Homebrew formula and a combined `SHA256SUMS` covering all three.

## Updating the Homebrew tap for a stable release

The stable workflow generates `synthesis-calendar-sync.rb` from the two macOS zip files and two Linux tarballs after the native builds pass. It checks each archive’s SHA-256 against the release manifest and checks that the GUI and CLI are present. The formula downloads the versioned archive for the user’s system. macOS installs the signed app bundle, and Linux installs the desktop launcher and icon alongside the two commands. Users receive the same OAuth configuration as the direct downloads.

1. Download `synthesis-calendar-sync.rb` and `SHA256SUMS` from the same stable GitHub release. From their directory, verify the formula with the command below.

   ```sh
   awk '$2 == "synthesis-calendar-sync.rb" { print }' SHA256SUMS | shasum -a 256 -c -
   ```

2. Copy the verified file to `Formula/synthesis-calendar-sync.rb` in the official tap and open the usual tap pull request. Its install and test checks exercise the published archives on macOS and Linux. [Synthesis Engineering Homebrew tap](https://github.com/synthesisengineering/homebrew-tap)
3. After the tap update lands, users can install the pair with `brew install synthesisengineering/tap/synthesis-calendar-sync` or update an existing installation with `brew upgrade synthesis-calendar-sync`. The first stable `0.1.0` formula uses Homebrew revision 1 so this also upgrades the source-built `0.1.0` preview. The CLI command is `synthesis-calendar-sync` and the GUI launcher is `synthesis-calendar-sync-desktop`.
