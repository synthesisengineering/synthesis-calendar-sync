"""Check macOS desktop identity without reading contacts, grants or Keychain items.

Signing takes place once on a build copy. Installation verifies the exact sealed
app again. A matching identity is necessary but cannot prove account consent.
"""

import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

APP_ID = "org.synthesiswork.CalendarSync"
CODESIGN = "/usr/bin/codesign"
EXECUTABLE = "synthesis-calendar-sync-desktop"
EMBEDDED = {
    "synthesis-calendar-sync": APP_ID + ".CLI",
    "CalendarLanguageModel": APP_ID + ".LanguageModel",
    "MacCalendarReader": APP_ID + ".Reader",
}


class IncompatibleIdentity(RuntimeError):
    pass


def codesign(*args):
    # Only a publisher signing operation can wait for the owner at Keychain.
    # Verification during an upgrade must keep its short, noninteractive limit.
    signing = "--sign" in args and "--timestamp" in args
    try:
        completed = subprocess.run(
            [CODESIGN, *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=900 if signing else 90,
            check=False,
        )
    except subprocess.TimeoutExpired:
        message = (
            "Signing timed out. Check Keychain access and Apple timestamp service."
            if signing
            else "Signature verification timed out. Keep the installed app."
        )
        raise IncompatibleIdentity(message) from None
    if completed.returncode:
        raise IncompatibleIdentity(
            "The Mac could not verify this signing identity. Keep the installed app."
        )
    return completed.stdout + b"\n" + completed.stderr


def requirement(app, identifier=APP_ID):
    codesign("--verify", "--deep", "--strict", "--all-architectures", app)
    description = codesign("--display", "--verbose=4", "-r-", app).decode("utf-8")
    identifiers = re.findall(r"^Identifier=(.+)$", description, re.MULTILINE)
    rules = re.findall(r"^(?:# )?designated => (.+)$", description, re.MULTILINE)
    if identifiers != [identifier] or len(rules) != 1 or len(rules[0]) > 4096:
        raise IncompatibleIdentity("Missing or ambiguous desktop identity.")
    return rules[0]


def requires(app, expression):
    codesign("--verify", "--strict", "--all-architectures", "-R=" + expression, app)


def team_id():
    team = os.environ.get("CALENDAR_MAC_TEAM_ID", "")
    if not re.fullmatch("[A-Z0-9]{10}", team):
        raise IncompatibleIdentity(
            "Set the approved Developer ID team before preparing this update."
        )
    return team


def developer_id(app, team, identifier=APP_ID):
    # Validate the certificate policy, identifier and team independently of
    # any custom requirement supplied by a candidate package.
    requires(
        app,
        f'identifier "{identifier}" and anchor apple generic and '
        "certificate 1[field.1.2.840.113635.100.6.2.6] exists and "
        "certificate leaf[field.1.2.840.113635.100.6.1.13] exists and "
        f'certificate leaf[subject.OU] = "{team}"',
    )


def verify_first_signing(previous, candidate, preview_hash, team):
    """Admit only a pinned ad hoc preview to a pre-signed Developer ID release.

    This transition cannot attest to continuity of Contacts or Keychain grants.
    The caller also binds the full old bundle and the sealed input to this Mac's
    installation digest. Once signed, this route must reject the new baseline.
    """
    if (
        team != team_id()
        or not re.fullmatch(r"[0-9a-f]{40}", preview_hash)
        or requirement(previous) != f'cdhash H"{preview_hash}"'
    ):
        raise IncompatibleIdentity(
            "The selected build is not the approved local preview."
        )
    details = codesign("--display", "--verbose=4", previous).decode("utf-8")
    if (
        re.findall(r"^Signature=(.+)$", details, re.MULTILINE) != ["adhoc"]
        or re.findall(r"^CDHash=(.+)$", details, re.MULTILINE) != [preview_hash]
        or re.findall(r"^TeamIdentifier=(.+)$", details, re.MULTILINE) != ["not set"]
    ):
        raise IncompatibleIdentity("The old app must be the exact ad hoc preview.")

    # A matching product name or a self-declared identity is insufficient.
    # Check the OS certificate policy independently and require a stable rule.
    rule = requirement(candidate)
    if "cdhash" in rule.lower():
        raise IncompatibleIdentity(
            "The replacement still has a build-specific identity."
        )
    developer_id(candidate, team)
    requires(candidate, rule)
    runtime(candidate, team)


def runtime(candidate, team):
    details = codesign("--display", "--verbose=4", candidate).decode("utf-8")
    if (
        re.findall(r"^TeamIdentifier=(.+)$", details, re.MULTILINE) != [team]
        or not re.search(
            r"^CodeDirectory .*flags=0x[0-9a-fA-F]+\(runtime\)", details, re.MULTILINE
        )
        or not re.search(r"^Timestamp=.+$", details, re.MULTILINE)
    ):
        raise IncompatibleIdentity(
            "Expected a timestamped, hardened desktop from the approved team."
        )


def verify_upgrade(previous, candidate):
    old = requirement(previous)
    new = requirement(candidate)
    if "cdhash" in old.lower() or "cdhash" in new.lower():
        raise IncompatibleIdentity(
            "This preview identifies a specific build. A replacement could ask again for Contacts "
            "or Keychain access. The installed app must stay in place."
        )
    team = team_id()
    for app in (previous, candidate):
        developer_id(app, team)
    requires(candidate, old)
    requires(previous, new)


def components(app):
    directory = app / "Contents/MacOS"
    if (
        app.resolve(strict=True) != app
        or directory.resolve(strict=True) != directory
        or {item.name for item in directory.iterdir()} != {*EMBEDDED, EXECUTABLE}
    ):
        raise IncompatibleIdentity("Unexpected desktop executable layout.")
    for item in directory.iterdir():
        if item.is_symlink() or not item.is_file() or not os.access(item, os.X_OK):
            raise IncompatibleIdentity("Expected a regular desktop executable.")
    return [(directory / name, identifier) for name, identifier in EMBEDDED.items()]


def verify_distribution(app):
    """Check every independent executable, including the bundle's main program."""
    team = team_id()
    for path, identifier in [*components(app), (app, APP_ID)]:
        rule = requirement(path, identifier)
        if "cdhash" in rule.lower():
            raise IncompatibleIdentity(
                "A program still uses a build-specific identity."
            )
        developer_id(path, team, identifier)
        requires(path, rule)
        runtime(path, team)


def same_payload(previous, candidate):
    """Compare entire disposable images with equivalent local signatures."""
    with tempfile.TemporaryDirectory(prefix="calendar-payload-") as scratch:
        originals = (previous, candidate)
        copies = [Path(scratch) / name for name in ("old", "new")]
        for source, target in zip(originals, copies, strict=True):
            shutil.copyfile(source, target, follow_symlinks=False)
            if target.is_symlink() or not target.is_file():
                raise IncompatibleIdentity("Unexpected helper copy.")
            target.chmod(0o700)
            codesign("--remove-signature", target)
        if copies[0].read_bytes() == copies[1].read_bytes():
            return True
        # Removing a larger signature can leave __LINKEDIT.vmsize rounded
        # to an extra page. Let Apple's signer recompute the layout under an
        # identical envelope. Compare every byte, including the Mach-O header.
        for target in copies:
            codesign(
                "--force",
                "--sign",
                "-",
                "--timestamp=none",
                "--identifier",
                APP_ID + ".PayloadCheck",
                "--options",
                "runtime",
                target,
            )
        return copies[0].read_bytes() == copies[1].read_bytes()


def verify_notarization(app):
    """Require both a locally stapled ticket and Gatekeeper acceptance before swapping."""
    for args, label in (
        (["/usr/bin/xcrun", "stapler", "validate", app], "stapled ticket"),
        (["/usr/sbin/spctl", "--assess", "--type", "execute", app], "Gatekeeper"),
    ):
        try:
            result = subprocess.run(
                args,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=90,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise IncompatibleIdentity(
                f"Cannot confirm {label}. Keep the installed app."
            ) from exc
        if result.returncode:
            raise IncompatibleIdentity(f"Failed {label} check. Keep the installed app.")


def sign_copy(app: Path):
    """Called only on an explicitly requested, newly staged desktop copy."""
    team = team_id()
    identity = os.environ.get("CALENDAR_MAC_APP_IDENTITY", "").strip()
    if not (
        re.fullmatch("[0-9A-Fa-f]{40}", identity)
        or re.fullmatch(
            r"Developer ID Application: [^\r\n]+ \(" + team + r"\)", identity
        )
    ):
        raise IncompatibleIdentity(
            "Select the approved Developer ID Application certificate."
        )
    # Sign in dependency order. Never apply a recursive signing command to
    # the installed app or to any of the separately authorized paired workers.
    for path, identifier in [*components(app), (app, APP_ID)]:
        codesign(
            "--force",
            "--sign",
            identity,
            "--identifier",
            identifier,
            "--options",
            "runtime",
            "--timestamp",
            path,
        )
    verify_distribution(app)
