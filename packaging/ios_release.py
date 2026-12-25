"""Check iOS release identity before signing and again inside the exported IPA."""

import argparse
import hashlib
import os
import plistlib
import re
import subprocess
import tomllib
import uuid
import zipfile
from datetime import UTC, datetime
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def version_tag():
    tag, build = os.environ["TAG"], os.environ["BUILD"]
    root = Path(__file__).resolve().parents[1]
    version = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    require(
        re.fullmatch(r"\d+\.\d+\.\d+", version) and tag == "v" + version,
        "The tag must match a three-part product version.",
    )
    require(
        os.environ["GITHUB_REF"] == "refs/tags/" + tag,
        "Dispatch the workflow on the selected tag.",
    )
    commit = subprocess.check_output(
        ["git", "rev-parse", "refs/tags/" + tag + "^{commit}"], text=True
    ).strip()
    require(
        commit == os.environ["GITHUB_SHA"],
        "The tag must point to the checked-out commit.",
    )
    require(
        re.fullmatch(r"[1-9]\d{0,3}(?:\.\d{1,2}){0,2}", build),
        "Supply a positive Apple bundle build number.",
    )


def profile(path, keychain, options):
    team, bundle = os.environ["IOS_TEAM_ID"], os.environ["IOS_BUNDLE_ID"]
    data = plistlib.loads(path.read_bytes())
    entitlements = data["Entitlements"]
    require(
        re.fullmatch(r"[A-Z0-9]{10}", team),
        "Supply the organization's ten-character Apple Developer team ID.",
    )
    require(
        re.fullmatch(r"[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", bundle),
        "Supply an explicit registered iOS bundle ID.",
    )
    require(
        team in data["TeamIdentifier"]
        and entitlements["com.apple.developer.team-identifier"] == team,
        "The profile belongs to a different team.",
    )
    identifiers = {
        prefix + "." + bundle for prefix in data["ApplicationIdentifierPrefix"]
    }
    require(
        entitlements["application-identifier"] in identifiers,
        "The profile must match the exact bundle identifier.",
    )
    require(
        "iOS" in data["Platform"]
        and not data.get("ProvisionsAllDevices")
        and "ProvisionedDevices" not in data
        and not entitlements.get("get-task-allow", False),
        "An App Store distribution profile for iOS is required.",
    )
    require(
        data["ExpirationDate"].replace(tzinfo=UTC) > datetime.now(UTC),
        "The provisioning profile has expired.",
    )
    identifier = str(uuid.UUID(data["UUID"])).upper()
    fingerprints = {
        hashlib.sha1(der).hexdigest().upper() for der in data["DeveloperCertificates"]
    }
    installed = subprocess.check_output(
        ["security", "find-identity", "-v", "-p", "codesigning", keychain], text=True
    )
    certificate = next(
        (
            value
            for value in re.findall(
                r'\b([A-F0-9]{40})\s+"Apple Distribution:', installed
            )
            if value in fingerprints
        ),
        None,
    )
    require(
        certificate,
        "The profile must contain the installed Apple Distribution certificate and private key.",
    )
    options.write_bytes(
        plistlib.dumps(
            {
                "method": "app-store-connect",
                "destination": "export",
                "teamID": team,
                "signingStyle": "manual",
                "signingCertificate": certificate,
                "provisioningProfiles": {bundle: identifier},
                "manageAppVersionAndBuildNumber": False,
                "stripSwiftSymbols": True,
            }
        )
    )
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        out.write(f"profile={identifier}\ncertificate={certificate}\n")


def check_app_icon(archive, base, info):
    """Reject an uncompiled Icon Composer folder or an incomplete universal icon."""
    resources = {
        entry.filename[len(base) :]
        for entry in archive.infolist()
        if entry.filename.startswith(base) and entry.file_size > 0
    }
    require("Assets.car" in resources, "Missing compiled icon catalog Assets.car.")
    require(
        info.get("CFBundleDisplayName") == "Synthesis Calendar",
        "Unexpected Calendar display name.",
    )
    for key, name in (
        ("CFBundleIcons", "AppIcon60x60"),
        ("CFBundleIcons~ipad", "AppIcon76x76"),
    ):
        primary = info.get(key, {}).get("CFBundlePrimaryIcon", {})
        require(
            primary.get("CFBundleIconName") == "AppIcon"
            and name in primary.get("CFBundleIconFiles", []),
            f"{key} must register the AppIcon artwork for {name}.",
        )
        require(
            any(
                re.fullmatch(rf"{name}(?:@[123]x)?(?:~ipad)?\.png", resource)
                for resource in resources
            ),
            f"Missing {name} icon in the packaged app.",
        )


def check_simulator(path):
    base = "CalendarSync.app/"
    with zipfile.ZipFile(path) as archive:
        info = plistlib.loads(archive.read(base + "Info.plist"))
        require(
            info.get("CFBundleIdentifier") == "org.synthesiswork.calendar-sync.mobile"
            and "iPhoneSimulator" in info.get("CFBundleSupportedPlatforms", []),
            "Expected the Calendar simulator app.",
        )
        check_app_icon(archive, base, info)


def check_ipa(path):
    with zipfile.ZipFile(path) as archive:
        files = [
            v
            for v in archive.namelist()
            if re.fullmatch(r"Payload/[^/]+\.app/Info\.plist", v)
        ]
        require(len(files) == 1, "Expected one iOS app in the IPA.")
        info = plistlib.loads(archive.read(files[0]))
        check_app_icon(archive, files[0].removesuffix("Info.plist"), info)
    require(
        info["CFBundleIdentifier"] == os.environ["IOS_BUNDLE_ID"],
        "Exported bundle ID differs from the publisher configuration.",
    )
    require(
        info["CFBundleShortVersionString"] == os.environ["TAG"].removeprefix("v"),
        "Exported version differs from the release tag.",
    )
    require(
        info["CFBundleVersion"] == os.environ["BUILD"],
        "Exported build number differs from the requested build.",
    )
    require(
        "iPhoneOS" in info["CFBundleSupportedPlatforms"],
        "Expected an iOS device build.",
    )


def main():
    args = argparse.ArgumentParser(description=__doc__)
    tasks = args.add_subparsers(dest="task", required=True)
    tasks.add_parser("tag")
    setup = tasks.add_parser("profile")
    setup.add_argument("profile", type=Path)
    setup.add_argument("keychain")
    setup.add_argument("options", type=Path)
    simulator = tasks.add_parser("simulator")
    simulator.add_argument("path", type=Path)
    exported = tasks.add_parser("ipa")
    exported.add_argument("path", type=Path)
    value = args.parse_args()
    if value.task == "tag":
        version_tag()
    elif value.task == "profile":
        profile(value.profile, value.keychain, value.options)
    elif value.task == "simulator":
        check_simulator(value.path)
    else:
        check_ipa(value.path)


if __name__ == "__main__":
    main()
