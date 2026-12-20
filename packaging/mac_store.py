"""Build one isolated Store candidate, then sign the verified contents for Apple."""

import argparse
import datetime
import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

import check_sandbox
import prepare_model
from package import CLI, GUI, HERE, ROOT, TITLE, icon

BUNDLE = "org.synthesiswork.SynthesisCalendar.mac"
APP = TITLE + ".app"
READER = "MacCalendarReader"
LANGUAGE = "CalendarLanguageModel"
HELPERS = (CLI, READER, LANGUAGE)
SANDBOX = "com.apple.security.app-sandbox"
APP_RIGHTS = {
    SANDBOX: True,
    "com.apple.security.network.client": True,
    "com.apple.security.personal-information.calendars": True,
}
CHILD_RIGHTS = {SANDBOX: True, "com.apple.security.inherit": True}
APP_ID = "com.apple.application-identifier"
TEAM_ID = "com.apple.developer.team-identifier"
VERSION = "1.0"
PURPOSE = (
    "Show appointments and compare busy times on the calendars you select. "
    "Save individual appointments only when you confirm a change."
)


def run(*args, timeout=240):
    return subprocess.check_output(
        args, cwd=ROOT, stdin=subprocess.DEVNULL, timeout=timeout
    )


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def metadata(build):
    require(re.fullmatch(r"[1-9][0-9]{0,3}", build), "Invalid build number")
    return {
        "CFBundleDisplayName": TITLE,
        "CFBundleName": TITLE,
        "CFBundleIdentifier": BUNDLE,
        "CFBundleExecutable": GUI,
        "CFBundlePackageType": "APPL",
        "CFBundleIconFile": "Calendar.icns",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleShortVersionString": VERSION,
        "CFBundleVersion": build,
        "LSMinimumSystemVersion": "13.0",
        "LSApplicationCategoryType": "public.app-category.productivity",
        "NSHighResolutionCapable": True,
        "NSPrincipalClass": "NSApplication",
        "NSCalendarsUsageDescription": PURPOSE,
        "NSCalendarsFullAccessUsageDescription": PURPOSE,
    }


def privacy():
    reasons = {
        "FileTimestamp": "C617.1",
        "SystemBootTime": "35F9.1",
        "UserDefaults": "CA92.1",
    }
    return {
        "NSPrivacyTracking": False,
        "NSPrivacyTrackingDomains": [],
        "NSPrivacyCollectedDataTypes": [],
        "NSPrivacyAccessedAPITypes": [
            {
                "NSPrivacyAccessedAPIType": "NSPrivacyAccessedAPICategory" + key,
                "NSPrivacyAccessedAPITypeReasons": [value],
            }
            for key, value in reasons.items()
        ],
    }


def compile_helpers(mac):
    common = [
        "xcrun",
        "swiftc",
        "-O",
        "-parse-as-library",
        "-module-cache-path",
        ROOT / "target/store-modules",
        "-target",
        "arm64-apple-macosx13.0",
    ]
    sources = ROOT / "ios/Sources/CalendarIndex"
    run(
        *common,
        "-DCALENDAR_STORE",
        sources / "CalendarIndex.swift",
        sources / "Agenda.swift",
        HERE / "LocalBlockLinks.swift",
        HERE / "StoreEvents.swift",
        HERE / "MacCalendarReader.swift",
        "-o",
        mac / READER,
    )
    run(
        *common,
        sources / "TitleSuggestions.swift",
        HERE / "CalendarLanguageModel.swift",
        "-o",
        mac / LANGUAGE,
    )
    for tool in (READER, LANGUAGE):
        run(mac / tool, "self-check")


def assemble(out, build):
    app = out / APP
    contents = app / "Contents"
    mac, assets = contents / "MacOS", contents / "Resources"
    mac.mkdir(parents=True)
    assets.mkdir()
    binary = ROOT / "target/release"
    for name in (GUI, CLI):
        source = binary / name
        require(
            not source.is_symlink()
            and run(source, "--store-identity").strip() == BUNDLE.encode(),
            "Build both release binaries with mac-app-store enabled",
        )
        shutil.copyfile(source, mac / name)
        (mac / name).chmod(0o755)
    compile_helpers(mac)
    prepare_model.include(binary, assets)
    prepare_model.verify(assets / prepare_model.FOLDER)
    shutil.copyfile(ROOT / "LICENSE", assets / "LICENSE")
    (contents / "Info.plist").write_bytes(plistlib.dumps(metadata(build)))
    (assets / "PrivacyInfo.xcprivacy").write_bytes(plistlib.dumps(privacy()))
    iconset = out / "Calendar.iconset"
    iconset.mkdir()
    for size in (16, 32, 128, 256, 512):
        for factor, suffix in ((1, ""), (2, "@2x")):
            (iconset / f"icon_{size}x{size}{suffix}.png").write_bytes(
                icon(size * factor)
            )
    run("iconutil", "-c", "icns", "-o", assets / "Calendar.icns", iconset)
    return app


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def manifest(app):
    require(
        app.is_dir() and not app.is_symlink() and app.name == APP, "Invalid app root"
    )
    entries = {}
    for path in sorted(app.rglob("*")):
        require(not path.is_symlink(), "Unexpected link in app")
        if path.is_dir():
            continue
        require(path.is_file(), "Unexpected object in app")
        entries[path.relative_to(app).as_posix()] = [
            sha(path),
            path.stat().st_mode & 0o7777,
        ]
    return entries


def fingerprint(app):
    return hashlib.sha256(
        json.dumps(manifest(app), sort_keys=True).encode()
    ).hexdigest()


def check_window_apis(path):
    # Check the full image as well as the imports so a literal symbol lookup
    # or a dependency change cannot quietly bring the rejected calls back.
    image = path.read_bytes()
    imports = run("nm", "-u", path)
    for name in (b"CGSMainConnectionID", b"CGSSetWindowBackgroundBlurRadius"):
        require(
            name not in imports and name not in image,
            f"Private window API in {path.name}: {name.decode()}",
        )
    for lib in run("otool", "-L", path).decode().splitlines()[1:]:
        require(
            lib.strip().startswith(("/usr/lib/", "/System/Library/Frameworks/"))
            and "/PrivateFrameworks/" not in lib,
            f"Unexpected system dependency in {path.name}: {lib.strip()}",
        )


def check_layout(app, distribution):
    contents = app / "Contents"
    resources = contents / "Resources"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    require(info == metadata(info["CFBundleVersion"]), "Wrong product metadata")
    require(
        plistlib.loads((resources / "PrivacyInfo.xcprivacy").read_bytes()) == privacy(),
        "Unexpected privacy manifest",
    )
    prepare_model.verify(resources / prepare_model.FOLDER)
    files = {
        "Info.plist",
        "_CodeSignature/CodeResources",
        "Resources/LICENSE",
        "Resources/Calendar.icns",
        "Resources/PrivacyInfo.xcprivacy",
    }
    files.update("MacOS/" + name for name in (GUI, *HELPERS))
    files.update(
        "Resources/" + prepare_model.FOLDER + "/" + name
        for name in ("model.safetensors", "tokenizer.json", "NOTICE.txt")
    )
    if distribution:
        files.add("embedded.provisionprofile")
    require(
        set(manifest(app)) == {"Contents/" + p for p in files},
        "Unexpected Store payload",
    )
    for name in (GUI, *HELPERS):
        path = contents / "MacOS" / name
        require(
            os.access(path, os.X_OK)
            and run("lipo", "-archs", path).strip() == b"arm64",
            "Unexpected executable",
        )
        check_window_apis(path)
    return info


def rights_for(profile, team, signer):
    require(
        re.fullmatch(r"[A-Z0-9]{10}", team) and re.fullmatch(r"[A-F0-9]{40}", signer),
        "Incorrect team or signing identifier",
    )
    require(
        profile["TeamIdentifier"] == [team]
        and profile["Platform"] == ["OSX"]
        and not profile.get("ProvisionsAllDevices")
        and "ProvisionedDevices" not in profile,
        "Expected Mac App Store distribution profile",
    )
    expires = profile["ExpirationDate"]
    require(
        expires > datetime.datetime.now(datetime.UTC).replace(tzinfo=None),
        "Expired profile",
    )
    rights = profile["Entitlements"]
    expected = {APP_ID: team + "." + BUNDLE, TEAM_ID: team}
    require(
        all(rights.get(k) == v for k, v in expected.items())
        and not rights.get("com.apple.security.get-task-allow")
        and not rights.get("get-task-allow"),
        "Wrong application or debugging profile",
    )
    # Apple identifies Keychain signing identities by the certificate SHA-1 fingerprint.
    require(
        [
            hashlib.sha1(cert).hexdigest().upper()
            for cert in profile["DeveloperCertificates"]
        ]
        == [signer],
        "Application signer differs from profile",
    )
    return {**APP_RIGHTS, **expected}


def identity(digest, role, team):
    require(
        re.fullmatch(r"[A-F0-9]{40}", digest),
        "Specify the signing certificate fingerprint",
    )
    matches = [
        name
        for sha1, name in re.findall(
            r'([0-9A-F]{40}) "([^"]+)"', run("security", "find-identity", "-v").decode()
        )
        if sha1 == digest
        and name.startswith("3rd Party Mac Developer " + role + ": ")
        and name.endswith(" (" + team + ")")
    ]
    require(
        len(matches) == 1, "Expected an unambiguous valid Store " + role + " identity"
    )
    return matches[0]


def sign(app, out, rights, signer):
    parent, child = out / "application.plist", out / "inherit.plist"
    parent.write_bytes(plistlib.dumps(rights))
    child.write_bytes(plistlib.dumps(CHILD_RIGHTS))
    stamp = "--timestamp=none" if signer == "-" else "--timestamp"
    args = ["codesign", "--force", "--sign", signer, stamp, "--options", "runtime"]
    for tool in HELPERS:
        run(
            *args,
            "-i",
            BUNDLE + "." + tool,
            "--entitlements",
            child,
            app / "Contents/MacOS" / tool,
            timeout=900,
        )
    run(*args, "--entitlements", parent, app, timeout=900)


def check_attributes(path):
    # App Store processing rejects quarantine even when codesign accepts the file.
    listing = run("/usr/bin/xattr", "-rs", path)
    for line in listing.splitlines():
        if line.rsplit(b": ", 1)[-1] == b"com.apple.quarantine":
            raise ValueError(f"Store payload has quarantine metadata: {line!r}")


def embed_profile(profile, embedded):
    # Copy only the signed CMS bytes. Keep the original download untouched.
    data = profile.read_bytes()
    with embedded.open("xb") as stream:
        stream.write(data)
    require(embedded.read_bytes() == data, "Embedded provisioning profile changed")
    check_attributes(embedded)


def verify(app, rights):
    check_attributes(app)
    run("codesign", "--verify", "--deep", "--strict", app)
    info = check_layout(app, TEAM_ID in rights)
    for tool in (GUI, *HELPERS):
        exe = app / "Contents/MacOS" / tool
        actual = plistlib.loads(
            run("codesign", "--display", "--entitlements", "-", "--xml", exe)
        )
        require(
            actual == (rights if tool == GUI else CHILD_RIGHTS),
            "Unexpected signed rights",
        )
        if TEAM_ID in rights:
            details = (
                subprocess.check_output(
                    ["codesign", "-dvv", exe], stderr=subprocess.STDOUT, timeout=30
                )
                .decode()
                .splitlines()
            )
            require(
                "TeamIdentifier=" + rights[TEAM_ID] in details
                and any(
                    l.startswith("Authority=3rd Party Mac Developer Application: ")
                    for l in details
                ),
                "Unexpected distribution signer",
            )
    return info


def exercise(app, out):
    verify(app, APP_RIGHTS)
    desktop = app / "Contents/MacOS" / GUI
    result = json.loads(run(desktop, "--verify-store"))
    require(
        result["bundle"] == BUNDLE
        and result["store"] is True
        and result["model"] is True
        and result["provider_writes"] == 0
        and result["startup"] is False
        and result["events"] > 0
        and result["projections"] > 0,
        "Incomplete sandbox exercise",
    )
    check_sandbox.capture_desktop(desktop, out, out / "screenshots")
    receipt = {
        "verified": fingerprint(app),
        "sample": result,
        "screenshots": {
            p.name: sha(p) for p in sorted((out / "screenshots").glob("*.png"))
        },
    }
    (out / "verification.json").write_text(json.dumps(receipt, indent=2) + "\n")
    print(json.dumps(receipt))


def prepare(out, build):
    app = assemble(out, build)
    sign(app, out, APP_RIGHTS, "-")
    exercise(app, out)


def distribute(out, checked, pin, team, profile, application, installer):
    require(
        all((checked, pin, team, profile, application, installer)),
        "Missing distribution inputs",
    )
    source = checked / APP
    receipt = json.loads((checked / "verification.json").read_bytes())
    require(
        re.fullmatch("[0-9a-f]{64}", pin)
        and fingerprint(source) == pin == receipt["verified"],
        "The tested app changed",
    )
    verify(source, APP_RIGHTS)
    identity(application, "Application", team)
    installer_name = identity(installer, "Installer", team)
    require(
        not profile.is_symlink() and profile.is_file(), "Invalid provisioning profile"
    )
    app = out / APP
    shutil.copytree(source, app, symlinks=True)
    require(fingerprint(app) == pin, "Copy changed before signing")
    embedded = app / "Contents/embedded.provisionprofile"
    embed_profile(profile, embedded)
    rights = rights_for(
        plistlib.loads(run("security", "cms", "-D", "-i", embedded)), team, application
    )
    sign(app, out, rights, application)
    info = verify(app, rights)
    pkg = out / (
        "SynthesisCalendar-" + VERSION + "-" + info["CFBundleVersion"] + ".pkg"
    )
    run(
        "productbuild",
        "--sign",
        installer_name,
        "--component",
        app,
        "/Applications",
        pkg,
        timeout=900,
    )
    signature = run("pkgutil", "--check-signature", pkg).decode()
    require(installer_name in signature, "Installer signature mismatch")
    with tempfile.TemporaryDirectory(dir=out) as temp:
        expanded = Path(temp) / "expanded"
        run("pkgutil", "--expand-full", pkg, expanded)
        check_attributes(expanded)
        restored = list(expanded.rglob(APP))
        require(
            len(restored) == 1 and manifest(restored[0]) == manifest(app),
            "Installer payload mismatch",
        )
        verify(restored[0], rights)
    evidence = {
        "source": pin,
        "signed": fingerprint(app),
        "pkg": sha(pkg),
        "version": VERSION,
        "build": info["CFBundleVersion"],
        "bundle": BUNDLE,
        "team": team,
    }
    (out / "distribution.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(json.dumps(evidence))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "sign"])
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--build",
        default=json.loads((HERE / "mac_store_listing.json").read_bytes())["build"],
    )
    parser.add_argument("--checked", type=Path)
    parser.add_argument("--profile", type=Path)
    for key in ("pin", "team", "application", "installer"):
        parser.add_argument("--" + key)
    args = parser.parse_args()
    require(not args.output.is_symlink(), "Output must be new")
    out = args.output.resolve()
    require(
        (ROOT / "dist").resolve() in out.parents,
        "Choose a new release directory under dist",
    )
    out.mkdir(parents=True, mode=0o700)
    if args.action == "prepare":
        prepare(out, args.build)
    else:
        distribute(
            out,
            args.checked.resolve() if args.checked else None,
            args.pin,
            args.team,
            args.profile,
            args.application,
            args.installer,
        )


if __name__ == "__main__":
    main()
