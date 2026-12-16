"""Verify that a delayed successful Docs dispatch acknowledgement cannot cross observation."""

import argparse
import json
import subprocess
import tempfile
import threading
from pathlib import Path
from urllib.request import ProxyHandler, build_opener

from calendars import Calendars, instant
from failover import Device, check, stop


def verify(binary, root, service, capture=None):
    opener = build_opener(ProxyHandler({}))

    def audit(path):
        with opener.open(service.root + path, timeout=4) as response:
            return json.load(response)

    home, travel = [Device(binary, root, name, service) for name in ("home", "travel")]
    route = home.run(
        "route",
        "add",
        "--from",
        "google/studio",
        "--to",
        "outlook/office",
        "--policy",
        "busy",
    )["id"]
    home.run("migration", "leave", "--confirm")
    home.run("enable", route, "--approval", home.run("preview", route)["approval"])
    travel.run("migration", "leave", "--confirm")
    for device in home, travel:
        device.run("coordination", "google-sign-in", "--client-id", "fixture")
    home.run(
        "coordination", "google-create", "--device", "home", "--lease-seconds", "60"
    )
    code = home.run("coordination", "google-pair-code")["pairing_code"]
    # Verify the unsuccessful private path independently before attaching Travel.
    group, key = code.rsplit(".", 1)
    wrong = group + "." + ("B" if key.startswith("A") else "A") + key[1:]
    failed = travel.run(
        "coordination", "google-join", "--device", "travel", stdin=wrong, ok=False
    )
    check(
        "error" in failed and not travel.state()["attached"],
        "The wrong key registered a device",
    )
    travel.run("coordination", "google-join", "--device", "travel", stdin=code)
    denied = travel.run("coordination", "google-pair-code", ok=False)
    check(
        "error" in denied and code not in json.dumps(denied),
        "A viewer could reveal the group key",
    )
    del code
    home.run("coordination", "enroll", "travel")
    home.run("migration", "leave", "--confirm")
    travel.run("coordination", "pull")
    home.run("coordination", "claim")
    home.run("sync", route)
    before = audit("/audit")
    check(
        travel.state()["holder"] == "home" and before["writes"],
        "Home must have written the first real test block",
    )
    check(
        all(
            w["provider"] == "outlook" and w["device"] == "home"
            for w in before["writes"]
        ),
        "The warmup used another writer or destination",
    )
    service.cloud_original(
        "google",
        "new-event",
        "Invented afternoon pottery lesson",
        instant(12),
        instant(13),
    )
    with_original = audit("/audit")["events"]

    # An already-elected writer sends Reserve and then Dispatch for this one new event.
    # The viewer-visible state below independently identifies the held write as Dispatch.
    service.documents.delay_success("home", 2)
    worker = home.start("sync", route)
    try:
        check(
            service.documents.ack_committed.wait(25),
            "The fixture never reached the committed dispatch",
        )
        issued = travel.state()
        check(
            issued["holder"] == "home"
            and issued["in_flight"] == 1
            and issued["pending"] == 1,
            "The held response was not the single committed dispatch",
        )
        check(
            audit("/audit")["mutation_requests"] == before["mutation_requests"],
            "Home sent a calendar mutation ahead of its dispatch acknowledgement",
        )
        travel.run("migration", "observe")
        observing = travel.state()
        check(
            observing["observing"] and observing["generation"] > issued["generation"],
            "Travel did not fence the previous authorization",
        )
        service.documents.release_ack.set()
        worker.communicate(timeout=25)
        after = audit("/audit")
        check(
            after["mutation_requests"] == before["mutation_requests"],
            "The old writer sent a calendar mutation after shared observation",
        )
        check(
            after["events"] == with_original and after["writes"] == before["writes"],
            "Provider state changed beyond the test original",
        )
        travel.run("coordination", "settle")
        final = travel.state()
        check(
            final["observing"] and final["pending"] == 0 and final["in_flight"] == 0,
            "The definitively unsent reservation did not settle",
        )
        proof = audit("/audit/coordination")["delayed_successful_response"]
        check(
            proof and proof["delivered"],
            "The happy-path HTTP acknowledgement was not delivered",
        )
        prior_documents = audit("/audit/coordination")["documents"]
        service.documents.revoked.add("home")
        try:
            refused = home.run("coordination", "status", ok=False)
            denied = audit("/audit/coordination")["expired_grant_requests"].get(
                "home", 0
            )
            check(
                "error" in refused and denied,
                "Revocation did not prevent remote coordination",
            )
            saved = home.run("coordination", "profile")
            check(
                saved["attached"]
                and saved["transport"] == "google"
                and saved["device"] == "home",
                "The local connection could not identify its saved Google group",
            )
            check(
                audit("/audit/coordination")["expired_grant_requests"]["home"]
                == denied,
                "Reading the saved profile contacted Google",
            )
            if capture:
                desktop, screenshot = capture
                check(
                    desktop.with_name(binary.name).samefile(binary),
                    "The desktop must run beside the same disposable CLI",
                )
                subprocess.run(
                    [
                        str(desktop),
                        "--data-dir",
                        str(home.profile),
                        "--view",
                        "devices",
                        "--screenshot",
                        str(screenshot),
                    ],
                    env=home.env,
                    check=True,
                    timeout=125,
                )
        finally:
            service.documents.revoked.discard("home")
        renewed = home.run("coordination", "google-sign-in")
        check(
            renewed["attached"]
            and renewed["device"] == "home"
            and renewed["transport"] == "google",
            "Renewed consent did not retain the original paired device",
        )
        check(
            audit("/audit/coordination")["documents"] == prior_documents
            and audit("/audit")["mutation_requests"] == before["mutation_requests"],
            "Coordination reauthorization changed the Google group or a calendar",
        )
        return {
            "transport": "Loopback Google Drive, Docs and calendar HTTP services",
            "held_response": proof,
            "positive_control_calendar_writes": len(before["writes"]),
            "in_flight_before_observation": issued["in_flight"],
            "generation_before_observation": issued["generation"],
            "generation_after_observation": observing["generation"],
            "calendar_mutation_requests_after_new_original": len(
                after["mutation_requests"]
            )
            - len(before["mutation_requests"]),
            "calendar_writes_after_new_original": len(after["writes"])
            - len(before["writes"]),
            "final_pending": final["pending"],
            "final_in_flight": final["in_flight"],
            "final_shared_observation": final["observing"],
            "wrong_key_rejected": True,
            "viewer_reveal_rejected": True,
            "local_profile_available_during_revocation": True,
            "same_group_after_renewal": True,
        }
    finally:
        service.documents.release_ack.set()
        stop(worker)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument(
        "--capture-desktop",
        type=Path,
        help="Capture the native reconnect screen while the invented Google grant is revoked",
    )
    args = parser.parse_args()
    server = Calendars()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(prefix="calendar-delayed-dispatch-") as root:
            capture = None
            if args.capture_desktop:
                capture = (
                    args.capture_desktop.resolve(),
                    args.report.with_suffix(".png").resolve(),
                )
            result = verify(args.binary.resolve(), Path(root), server, capture)
            args.report.write_text(
                json.dumps(result, indent=2) + "\n", encoding="utf-8"
            )
            print(
                "The delayed dispatch reached observation with zero outbound calendar mutations."
            )
    finally:
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
