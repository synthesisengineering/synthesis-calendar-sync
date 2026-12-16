"""Recover a real interrupted pair of disposable workers without any calendar write."""

import argparse
import hashlib
import os
import shutil
import sqlite3
import tempfile
import threading
from pathlib import Path

from physical_pair import (
    Control,
    PairService,
    Participant,
    check_build,
    cli,
    make_directory,
    rehearsal_round,
)
from pilot_transition import protect_enrollment, refuse


def fingerprint(*fields):
    digest = hashlib.sha256()
    for field in fields:
        raw = field.encode()
        digest.update(len(raw).to_bytes(8, "big"))
        digest.update(raw)
    return digest.hexdigest()


def verify(binary, root):
    # Concurrent cargo test invocations can replace the shared target binary
    # with the standard build. Pin a private copy for every child process.
    binary = Path(shutil.copy2(binary, root / binary.name))
    check_build(binary, os.environ, "rehearsal")
    profiles = {role: make_directory(root / role) for role in ("home", "travel")}
    completed = make_directory(root / "completed")
    try:
        previous = rehearsal_round(binary, completed, profiles)
    except ValueError:
        for log in completed.glob("*.log"):
            if log.stat().st_size:
                print(log.stem, log.read_text().splitlines()[-1].split(":")[0])
        raise
    service = PairService(
        make_directory(root / "aborted"), 0, "rehearsal", "home", "travel"
    )
    service.documents = previous
    thread = threading.Thread(target=service.serve_forever, daemon=True)
    thread.start()
    members = {}
    try:
        control = Control(service.server_port, service.run_id)
        env = dict(os.environ, SCS_DISPOSABLE_PORT=str(service.server_port))
        old = {}
        for role, profile in profiles.items():
            group = cli(binary, profile, env, "coordination", "profile")[
                "group_fingerprint"
            ]
            old[role] = (profile / "physical-pair-clean.json").read_bytes()
            members[role] = Participant(
                binary,
                profile,
                role,
                control,
                group,
                make_directory(root / (role + "-log")),
            )
        for phase, roles in [
            ("admit", members),
            ("seed", members),
            ("start-home", ["home"]),
            ("start-standby", ["travel"]),
        ]:
            for role in roles:
                result = members[role].phase(phase)
                control.exchange({"role": role, "phase": phase, "result": result})
        home, travel = members.values()
        for m in members.values():
            m.stop_watch()
        assert len(service.history) == 2
        service.abort("Induced interruption after both creations")
        for m in members.values():
            m.run("migration", "observe")
            protect_enrollment(m.profile)
        generation = home.state()["generation"]
        keys = sorted(row["key"] for row in service.history)
        proof = fingerprint("interrupted-fixture-v1", home.route, *keys)
        cmd = [
            "pilot",
            "retire-interrupted",
            "--generation",
            str(generation),
            "--evidence",
            proof,
        ]

        def apply(m):
            return m.run(*cmd, "--confirm")

        for role, m in members.items():
            view = m.run(*cmd)
            assert (
                view["verified"] == 2
                and view["owner"] == (role == "home")
                and not view["changed"]
            )
        refuse(lambda: home.run(*cmd[:-1], "0" * 64, "--confirm"), "archived provider")
        refuse(
            lambda: home.run(*cmd[:3], str(generation + 2), *cmd[4:], "--confirm"),
            "interrupted writer",
        )
        refuse(lambda: apply(travel), "last writer")
        assert len(home.run("status")["accounts"]) == 2
        dbfile = home.profile / "state.sqlite"
        with sqlite3.connect(dbfile) as db:
            db.execute(
                "CREATE TRIGGER interrupt_commit BEFORE DELETE ON accounts BEGIN SELECT RAISE(ABORT,'injected local failure'); END"
            )
        refuse(lambda: apply(home), "injected local failure")
        assert len(home.run("status")["routes"]) == 1 and home.state()["observing"]
        with sqlite3.connect(dbfile) as db:
            db.execute("DROP TRIGGER interrupt_commit")
        for role, m in members.items():
            assert m.run(*cmd)["retired"]
            result = apply(m)
            assert result["changed"] and result["retired"] and result["observation"]
            local = m.run("status")
            assert (
                not local["accounts"]
                and not local["routes"]
                and local["migration"]["observation"]
            )
            state = m.state()
            assert (
                state["generation"] == generation
                and state["observing"]
                and state["enrolled"]
            )
            assert not any(
                state[k] for k in ("pending", "holder", "in_flight", "conflict")
            )
            assert m.stamp.read_bytes() == old[role]
        assert len(service.mutation_requests) == 2
        assert len(service.owned()) == 2
        print(
            "Verified exact receipts, owner restriction, interrupted local commit, both empty observers and zero cleanup calendar writes."
        )
    finally:
        for member in members.values():
            member.stop_watch()
        service.shutdown()
        service.server_close()
        thread.join(5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="interrupted-calendar-") as folder:
        verify(args.binary.resolve(strict=True), Path(folder))
