"""Check iOS release identity before signing and again inside the exported IPA."""

import argparse
import hashlib
import json
import os
import plistlib
import re
import subprocess
import tempfile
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
    # Xcode resolves the profile specifier as an exact string. Validate the
    # canonical layout while retaining Apple's spelling for archive and export.
    identifier = data["UUID"]
    require(str(uuid.UUID(identifier)) == identifier.lower(), "Invalid profile UUID.")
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


def check_ipa(path):
    with zipfile.ZipFile(path) as archive:
        files = [
            v
            for v in archive.namelist()
            if re.fullmatch(r"Payload/[^/]+\.app/Info\.plist", v)
        ]
        require(len(files) == 1, "Expected one iOS app in the IPA.")
        info = plistlib.loads(archive.read(files[0]))
        manifest = files[0].removesuffix("Info.plist") + "PrivacyInfo.xcprivacy"
        require(
            archive.namelist().count(manifest) == 1,
            "Expected one app privacy manifest.",
        )
        privacy = plistlib.loads(archive.read(manifest))
        require(
            privacy.get("NSPrivacyTracking") is False
            and privacy.get("NSPrivacyCollectedDataTypes") == []
            and privacy.get("NSPrivacyTrackingDomains", []) == []
            and privacy.get("NSPrivacyAccessedAPITypes")
            == [
                {
                    "NSPrivacyAccessedAPIType": "NSPrivacyAccessedAPICategoryUserDefaults",
                    "NSPrivacyAccessedAPITypeReasons": ["CA92.1"],
                }
            ],
            "Check the exported privacy manifest against the on-device data policy.",
        )
    require(
        info.get("NSCalendarsFullAccessUsageDescription", "").strip()
        and info.get("ITSAppUsesNonExemptEncryption") is False,
        "Check calendar access and export declarations.",
    )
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

    require(
        set(info.get("UIDeviceFamily", [])) == {1, 2},
        "The signed build must include iPhone and iPad.",
    )
    sdk = re.fullmatch(r"iphoneos(\d+)\.(\d+)(?:\.\d+)?", info.get("DTSDKName", ""))
    require(
        sdk and tuple(map(int, sdk.groups())) >= (27, 1),
        "Use an SDK that supports the entire iPhone Duo display.",
    )
    orientations = set(info.get("UISupportedInterfaceOrientations", []))
    tablet = set(info.get("UISupportedInterfaceOrientations~ipad", orientations))
    phone = {
        "UIInterfaceOrientationPortrait",
        "UIInterfaceOrientationLandscapeLeft",
        "UIInterfaceOrientationLandscapeRight",
    }
    require(
        not info.get("UIRequiresFullScreen", False)
        and not info.get("UIRequiresFullScreen~ipad", False)
        and phone <= orientations
        and phone | {"UIInterfaceOrientationPortraitUpsideDown"} <= tablet,
        "Support phone rotation and all four iPad window orientations.",
    )


# These names are the attachments taken on the invented-calendar path only.
# No automatic screenshots of system dialogs, permission requests or failures.
SCREENS = ("overview", "hourly", "detail", "month", "week", "agenda")
DISPLAY_SIZES = {
    "iphone": {(1179, 2556), (1206, 2622)},
    "ipad": {(2064, 2752), (2048, 2732)},
    "duo": {(1398, 2034), (2007, 2853)},
}


def image_properties(image):
    details = subprocess.check_output(
        [
            "/usr/bin/sips",
            "-g",
            "format",
            "-g",
            "pixelWidth",
            "-g",
            "pixelHeight",
            "-g",
            "hasAlpha",
            image,
        ],
        text=True,
    )
    return dict(re.findall(r"^\s*(\w+):\s*(\w+)\s*$", details, re.MULTILINE))


def store_captures(folder, family):
    tests = json.loads((folder / "manifest.json").read_text())
    result = {}
    for test in tests:
        for item in test["attachments"]:
            name = item.get("suggestedHumanReadableName", "")
            match = re.fullmatch(r"calendar-([a-z]+)(?:[ _.-].*)?", name)
            if not match or match[1] not in SCREENS:
                continue
            key = match[1]
            image = folder / item["exportedFileName"]
            require(
                image.resolve().parent == folder.resolve() and not image.is_symlink(),
                "Expected a direct attachment from the result bundle.",
            )
            require(key not in result, f"Ambiguous {key} attachment.")
            fields = image_properties(image)
            require(fields.get("format") == "png", f"Expected an opaque PNG for {key}.")
            dimensions = tuple(
                sorted((int(fields["pixelWidth"]), int(fields["pixelHeight"])))
            )
            require(
                dimensions in DISPLAY_SIZES[family],
                f"Unexpected {family} {key} size {dimensions}.",
            )
            if fields.get("hasAlpha") == "yes":
                # XCTest sometimes exports RGBA from an opaque renderer. Require
                # full opacity and lossless RGB conversion before using the copy.
                opaque = subprocess.check_output(
                    ["magick", "identify", "-format", "%[opaque]", image], text=True
                )
                require(
                    opaque.strip().lower() == "true",
                    f"Expected an opaque PNG for {key}.",
                )
                with tempfile.TemporaryDirectory() as temp:
                    reduced = Path(temp) / (key + ".png")
                    subprocess.run(
                        [
                            "magick",
                            image,
                            "-alpha",
                            "off",
                            "-define",
                            "png:exclude-chunk=date,time",
                            f"PNG24:{reduced}",
                        ],
                        check=True,
                    )
                    subprocess.run(
                        ["magick", "compare", "-metric", "AE", image, reduced, "null:"],
                        check=True,
                        capture_output=True,
                    )
                    clean = image_properties(reduced)
                    require(
                        clean.get("hasAlpha") == "no"
                        and all(
                            clean.get(k) == fields[k]
                            for k in ("format", "pixelWidth", "pixelHeight")
                        ),
                        f"Expected an opaque PNG for {key}.",
                    )
                    result[key] = reduced.read_bytes()
            else:
                require(
                    fields.get("hasAlpha") == "no", f"Expected an opaque PNG for {key}."
                )
                result[key] = image.read_bytes()
    require(
        result.keys() == set(SCREENS),
        f"Missing {family} captures: {sorted(set(SCREENS) - result.keys())}",
    )
    return result


def export_screens(folder, family, output):
    images = store_captures(folder, family)
    output.mkdir(parents=True, exist_ok=False)
    digests = {}
    for index, name in enumerate(SCREENS, start=1):
        data = images[name]
        digest = hashlib.sha256(data).hexdigest()
        # On wide layouts, the timeline can be visible on first launch.
        if digest in digests:
            continue
        target = output / f"{index:02}-{name}.png"
        target.write_bytes(data)
        digests[digest] = target.name
    (output / "SHA256SUMS").write_text(
        "".join(f"{key}  {name}\n" for key, name in digests.items())
    )
    print(f"{family}: {len(digests)} distinct screenshots ready for inspection.")


def main():
    args = argparse.ArgumentParser(description=__doc__)
    tasks = args.add_subparsers(dest="task", required=True)
    tasks.add_parser("tag")
    setup = tasks.add_parser("profile")
    setup.add_argument("profile", type=Path)
    setup.add_argument("keychain")
    setup.add_argument("options", type=Path)
    exported = tasks.add_parser("ipa")
    exported.add_argument("path", type=Path)
    captures = tasks.add_parser("screens")
    captures.add_argument("attachments", type=Path)
    captures.add_argument("family", choices=DISPLAY_SIZES)
    captures.add_argument("output", type=Path)
    value = args.parse_args()
    if value.task == "tag":
        version_tag()
    elif value.task == "profile":
        profile(value.profile, value.keychain, value.options)
    elif value.task == "ipa":
        check_ipa(value.path)
    elif value.task == "screens":
        export_screens(value.attachments, value.family, value.output)


if __name__ == "__main__":
    main()
