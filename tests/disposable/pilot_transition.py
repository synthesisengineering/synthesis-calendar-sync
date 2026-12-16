"""Exercise the profile transition after a complete two-worker invented-calendar rehearsal."""

import argparse
import json
import os
import sqlite3
import tempfile
import threading
from pathlib import Path

from calendars import Calendars
from physical_pair import check_build, cli, make_directory, rehearsal_round


def refuse(call, reason):
    try:
        call()
    except RuntimeError as error:
        if reason.lower() not in str(error).lower():
            raise AssertionError(
                "The transition failed for an unexpected reason."
            ) from error
    else:
        raise AssertionError("The transition accepted an ineligible profile.")


def protect_enrollment(profile):
    # SQLite itself will reject any attempt to replace/remove the enrolled
    # identity or vault reference. The test never extracts either credential.
    with sqlite3.connect(profile / "state.sqlite") as db:
        for action in ("UPDATE", "DELETE"):
            db.execute(
                f"CREATE TRIGGER preserve_grant_{action} BEFORE {action} ON settings "
                "WHEN OLD.key IN ('vault_namespace','google_coord_owner','google_coord_identity') "
                "BEGIN SELECT RAISE(ABORT,'modified enrollment'); END"
            )
        db.execute(
            "INSERT INTO classifications VALUES('rehearsal-cache','invented',unixepoch())"
        )
        db.execute(
            "INSERT INTO migration_relations VALUES('example',1,'route','source','dest','remote','independent')"
        )
    with sqlite3.connect(profile / "device-coordination.sqlite") as db:
        for action in ("UPDATE OF settings", "DELETE"):
            db.execute(
                f"CREATE TRIGGER preserve_enrollment_{action.split()[0]} BEFORE {action} ON local_profile "
                "BEGIN SELECT RAISE(ABORT,'modified device binding'); END"
            )


def verify(binary, root, standard=None):
    check_build(binary, os.environ, "rehearsal")
    profiles = {name: make_directory(root / name) for name in ("home", "travel")}
    trial = make_directory(root / "calendar-trial")
    documents = rehearsal_round(binary, trial, profiles)
    completed = json.loads((trial / "result.json").read_text())
    assert completed["outcome"] == "passed" and completed["calendar_writes"]
    service = Calendars()
    service.documents = documents
    thread = threading.Thread(target=service.serve_forever, daemon=True)
    thread.start()
    try:
        env = dict(os.environ, SCS_DISPOSABLE_PORT=str(service.server_port))

        def run(role, *args):
            return cli(
                binary, profiles[role], dict(env, SCS_DISPOSABLE_WORKER=role), *args
            )

        before = documents.audit()
        enrolled = {role: run(role, "coordination", "profile") for role in profiles}
        home = profiles["home"]
        operation = ("pilot", "transition", "--confirm")
        refuse(lambda: run("home", "pilot", "transition"), "--confirm")
        documents.online = False
        try:
            refuse(lambda: run("home", *operation), "Google")
        finally:
            documents.online = True
        witness = home / "physical-pair-clean.json"
        original = json.loads(witness.read_text())
        witness.write_text(
            json.dumps({**original, "generation": original["generation"] + 1})
        )
        try:
            refuse(lambda: run("home", *operation), "generation")
        finally:
            witness.write_text(json.dumps(original))
        with sqlite3.connect(home / "state.sqlite") as db:
            db.execute("INSERT INTO accounts VALUES('fixture-only','{}')")
        refuse(lambda: run("home", *operation), "local retirement")
        with sqlite3.connect(home / "state.sqlite") as db:
            db.execute("DELETE FROM accounts WHERE id='fixture-only'")

        for role, profile in profiles.items():
            protect_enrollment(profile)
            assert (profile / ".disposable-calendar-fixture").is_file()
            result = run(role, *operation)
            assert result["changed"] and result["profile_mode"] == "disposable"
            assert result["observation"] and result["enrolled"]
            assert all(
                result[k] == 0
                for k in (
                    "accounts",
                    "routes",
                    "pending",
                    "in_flight",
                    "confirmed_mirrors",
                )
            )
            assert result["group_fingerprint"] == enrolled[role]["group_fingerprint"]
            assert run(role, "coordination", "profile") == enrolled[role]
            assert run(role, "coordination", "status")["enrolled"]
            assert run(role, "sync")["observation"]
            assert run(role, *operation) == {
                "already_transitioned": True,
                "changed": False,
            }
            assert (profile / ".retired-disposable-calendar-fixture").is_file()
            assert not (profile / ".disposable-calendar-fixture").exists()
            if standard is not None:
                refuse(
                    lambda profile=profile: cli(standard, profile, env, "accounts"),
                    "invented rehearsal data",
                )
            with sqlite3.connect(profile / "state.sqlite") as db:
                for table in (
                    "classifications",
                    "migration_evidence",
                    "migration_relations",
                    "tracked",
                    "previews",
                    "health",
                ):
                    assert (
                        db.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0] == 0
                    )
        after = documents.audit()
        assert (
            before["documents"] == after["documents"]
            and before["files_created"] == after["files_created"] == 1
        )
        assert not service.mutation_requests
        return {
            "invented_calendar_writes_before_retirement": len(
                completed["calendar_writes"]
            ),
            "enrolled_profiles_transitioned": len(profiles),
            "unmodified_google_documents": after["files_created"],
            "google_document_writes_during_transition": 0,
            "calendar_mutations_during_transition": len(service.mutation_requests),
            "negative_cases": [
                "missing confirmation",
                "Google outage",
                "stale retirement",
                "local account",
            ],
            "both_reopened_under_observation": True,
            "fixture_profiles_rejected_by_standard_binary": standard is not None,
        }
    finally:
        service.shutdown()
        thread.join(timeout=10)
        service.server_close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, required=True, help="Fully disposable CLI executable"
    )
    parser.add_argument(
        "--standard-binary",
        type=Path,
        help="Check that standard mode rejects both retired fixture profiles",
    )
    parser.add_argument(
        "--report", type=Path, help="Save the credential-free verification counts here"
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="calendar-profile-transition-") as tmp:
        result = json.dumps(
            verify(
                args.binary.resolve(strict=True),
                Path(tmp),
                (
                    args.standard_binary.resolve(strict=True)
                    if args.standard_binary
                    else None
                ),
            ),
            indent=2,
        )
        if args.report:
            args.report.write_text(result + "\n", encoding="utf-8")
        print(result)
