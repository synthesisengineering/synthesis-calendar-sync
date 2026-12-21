"""Choose a supported device type for each layout, then create fresh CI devices."""

import argparse
import json
import os
import re
import subprocess
import uuid
from pathlib import Path

FAMILIES = {"iPhone": "DEVICE", "DUO": "DUO", "PAD": "PAD"}


def display_priority(name):
    # Prefer the required Dynamic Island (medium) and 13-inch tablet sizes.
    # A simulator name can be customized, so rank using the device type ID.
    if re.search(r"\.iPhone-1[4-9]-Pro$", name):
        return 3
    if "Pro-Max" in name or "iPad-Pro-13-inch" in name:
        return 2
    if "iPad-Air-13-inch" in name or "12-9-inch" in name:
        return 1
    return 0


def templates(installed, sdk, only=None, *, match_sdk=False):
    # Xcode can list runtimes newer than its SDK. Some releases supply the
    # foldable runtime separately from the one for conventional phones/tablets.
    required = set(FAMILIES.values()) if only is None else {FAMILIES[only]}
    targets = {}
    for runtime, devices in installed.items():
        match = re.fullmatch(
            r"com\.apple\.CoreSimulator\.SimRuntime\.iOS-(\d+)-(\d+)"
            r"(?:-\d+)?(?:-iPhone\d+-\d+)?",
            runtime,
        )
        if not match:
            continue
        version = tuple(map(int, match.groups()))
        if version > sdk or version < (17, 0) or (match_sdk and version != sdk):
            continue
        for device in devices:
            kind = device.get("deviceTypeIdentifier", "")
            if not device.get("isAvailable", True):
                continue
            if kind.endswith(".iPhone-Duo") or device["name"] == "iPhone Duo":
                if version < (27, 1):
                    continue
                key = "DUO"
            elif ".iPhone-" in kind:
                key = "DEVICE"
            elif ".iPad-" in kind:
                key = "PAD"
            else:
                continue
            if key not in required:
                continue
            priority = (version, display_priority(kind))
            if key not in targets or targets[key][0] < priority:
                targets[key] = priority, kind, runtime
    missing = required - targets.keys()
    if missing:
        message = "Missing simulator families: " + ", ".join(sorted(missing))
        if match_sdk:
            message += f" for iOS {sdk[0]}.{sdk[1]} SDK"
        raise ValueError(message)
    return {key: record[1:] for key, record in targets.items()}


def main(only=None, *, match_sdk=False):
    simctl = ["xcrun", "simctl"]
    output = subprocess.check_output(
        ["xcrun", "--sdk", "iphonesimulator", "--show-sdk-version"], text=True
    )
    sdk = tuple(map(int, output.strip().split(".")[:2]))
    if sdk < (27, 1):
        raise SystemExit("Use the iOS 27.1 SDK or later for iPhone Duo.")
    installed = json.loads(
        subprocess.check_output(simctl + ["list", "devices", "available", "-j"])
    )
    choices = templates(installed["devices"], sdk, only, match_sdk=match_sdk)
    run = os.environ["GITHUB_RUN_ID"] + "-" + os.environ["GITHUB_RUN_ATTEMPT"]
    for key, (device, runtime) in choices.items():
        name = "Calendar Sync CI " + run + " " + key
        identifier = subprocess.check_output(
            simctl + ["create", name, device, runtime], text=True
        ).strip()
        # Validate the UUID but keep the spelling returned by simctl. Xcode's
        # destination selector does not match a case-normalized identifier.
        if str(uuid.UUID(identifier)) != identifier.lower():
            raise ValueError("Unexpected simulator identifier format")
        # Record each new ID immediately for the cleanup step, even on a partial setup.
        with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as env:
            print(f"{key}={identifier}", file=env)
        print(key, device, runtime)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--only", choices=FAMILIES, help="Create only this job's device")
    cli.add_argument(
        "--match-sdk",
        action="store_true",
        help="Require the simulator runtime to match the SDK major and minor versions",
    )
    args = cli.parse_args()
    main(args.only, match_sdk=args.match_sdk)
