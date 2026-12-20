"""Rehearse or run an approved, two-computer trial against Travel's loopback calendars."""

import argparse
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import ExitStack, closing, contextmanager
from pathlib import Path
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from failover import Device, completed_writer_poll, stop
from physical_pair_service import PairService, host_tag, require, write_json


def cli(binary, profile, env, *args, stdin=None):
    result = subprocess.run(
        [str(binary), "--json", "--data-dir", str(profile), *args],
        input=stdin,
        text=True,
        capture_output=True,
        env=env,
        timeout=180,
        check=False,
    )
    # All commands using this runner are local. Suppress any private sign-in or pairing diagnostics.
    if result.returncode:
        message = (
            ""
            if args[0] == "coordination" and args[1].startswith("google-")
            else (result.stdout or result.stderr).strip()[:800]
        )
        raise RuntimeError(
            f"The CLI could not complete {' '.join(args[:2])}. {message}"
        )
    return json.loads(result.stdout)


def check_build(binary, env, mode):
    require(mode in ("physical", "rehearsal"), "Unknown trial mode.")
    with tempfile.TemporaryDirectory(prefix="calendar-pair-build-") as empty:
        status = cli(binary, empty, env, "status")
    expected = "google_coordination_pilot" if mode == "physical" else "disposable"
    require(
        status.get("build_mode") == expected
        and status.get("disposable_calendars") is True
        and status.get("disposable_providers") is (mode == "rehearsal"),
        f"This operation requires the {expected} build with loopback-only calendars.",
    )


def wait_for(read, seconds, description, child=None, interval=1):
    limit = time.monotonic() + seconds
    while time.monotonic() < limit:
        if child and child.poll() is not None:
            raise RuntimeError(f"The worker stopped before {description}.")
        result = read()
        if result:
            return result
        time.sleep(interval)
    raise TimeoutError(f"Timed out waiting for {description}.")


class KeepLoopback(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


@contextmanager
def locked_accounts(profile):
    # Use the same non-blocking file lock and foreign-key rules as the shipping CLI.
    with (profile / "sync.lock").open("a+b") as lock:
        if os.name == "nt":
            import msvcrt

            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with closing(sqlite3.connect(profile / "state.sqlite", timeout=15)) as db:
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("BEGIN IMMEDIATE")
            yield db
            db.commit()


class Control:
    def __init__(self, port, run):
        require(
            0 < port <= 65535 and re.fullmatch("[0-9a-f]{32}", run),
            "Supply Travel's loopback port and run ID.",
        )
        self.url = f"http://127.0.0.1:{port}/physical-pair/{run}"
        self.opener = build_opener(ProxyHandler({}), KeepLoopback())
        self.run = run
        self.port = port

    def exchange(self, payload=None):
        request = Request(
            self.url,
            data=json.dumps(payload).encode() if payload else None,
            headers={"Content-Type": "application/json"},
        )
        with self.opener.open(request, timeout=8) as response:
            state = json.load(response)
        require(
            state["run_id"] == self.run
            and (state["port"] == self.port or state["mode"] == "rehearsal"),
            "Use the identical loopback port on Home and Travel.",
        )
        return state


class Participant(Device):
    def __init__(self, binary, profile, role, control, group, work_dir):
        self.binary = binary.resolve(strict=True)
        self.profile = profile.resolve(strict=True)
        self.name = role
        self.control = control
        self.group = group
        self.work_dir = work_dir
        self.child = None
        self.log = None
        self.armed = False
        self.route = None
        self.start_proof = None
        self.clean = None
        self.known_policies = set()
        self.fixture_decisions = set()
        self.info = control.exchange()
        self.host = host_tag(control.run)
        self.env = dict(
            os.environ,
            SCS_DISPOSABLE_PORT=str(control.port),
            SCS_DISPOSABLE_WORKER=role,
        )
        self.command = [str(self.binary), "--data-dir", str(self.profile), "--json"]
        self.accounts = {
            f"pair-{self.info['scope']}-{kind}": kind for kind in ("google", "outlook")
        }
        google, outlook = self.accounts
        self.source, self.target = google + "/studio", outlook + "/office"
        self.stamp = self.profile / "physical-pair-clean.json"
        check_build(self.binary, self.env, self.info["mode"])

    def identity(self):
        local = self.run("coordination", "profile")
        require(
            local.get("group_fingerprint") == self.group
            and re.fullmatch("[0-9a-f]{64}", self.group)
            and local.get("attached")
            and local.get("transport") == "google"
            and local.get("device") == self.info["names"][self.name],
            "The selected local profile is not the explicitly identified Google group and device.",
        )

    def group_state(self):
        self.identity()
        state = self.state()
        expected = set(self.info["names"].values())
        require(
            state.get("transport") == "google"
            and state.get("enrolled")
            and len(state["devices"]) == 2
            and {d["device"] for d in state["devices"] if d["enrolled"]} == expected,
            "This test requires exactly the two intended enrolled computers.",
        )
        return state

    def own_routes(self):
        rows = self.run("route", "list")["routes"]
        require(
            len(rows) <= 1
            and all(
                r["from"] == self.source
                and r["to"] == self.target
                and r["policy"] == "busy"
                for r in rows
            ),
            "An unrelated route is present. This profile is ineligible.",
        )
        if rows:
            require(
                self.route is None or self.route == rows[0]["id"],
                "The approved fixture route changed.",
            )
            self.route = rows[0]["id"]
        return rows

    def admit(self):
        state = self.group_state()
        status = self.run("status")
        require(
            not status["accounts"]
            and not status["routes"]
            and status["migration"]["observation"]
            and status["migration"]["confirmed_count"] == 0,
            "The pilot profile must be empty and in observation.",
        )
        require(
            state["observing"]
            and not state["holder"]
            and state["pending"] == 0
            and not state["in_flight"]
            and not state["conflict"],
            "This Google group already has sync activity.",
        )
        proof = {
            "group": self.group,
            "generation": state["generation"],
            "policy": state.get("policy"),
            "host": self.host,
        }
        fresh = (
            state["generation"] == 0
            and state.get("policy") is None
            and not state.get("last_progress")
        )
        previous = json.loads(self.stamp.read_text()) if self.stamp.is_file() else {}
        # The host tag rotates each run. Prior completion is bound to the same local profile,
        # group, device and exact final generation/policy; it confers no new consent.
        repeated = (
            previous.get("group") == self.group
            and previous.get("device") == state["device"]
            and previous.get("generation") == state["generation"]
            and previous.get("policy") == state.get("policy")
        )
        require(
            fresh or repeated,
            "Use a newly paired observation-only group or one left empty by this verifier.",
        )
        self.start_proof = proof
        self.known_policies.add(state.get("policy"))
        return proof

    def seed(self, remove=False):
        with locked_accounts(self.profile) as db:
            existing = dict(db.execute("SELECT id,value FROM accounts"))
            rows = {
                ident: json.dumps({"id": ident, "provider": kind})
                for ident, kind in self.accounts.items()
            }
            require(
                db.execute("SELECT COUNT(*) FROM routes").fetchone()[0] == 0,
                "A route is still present.",
            )
            if remove:
                require(
                    existing == rows,
                    "The seeded account rows changed. Nothing was removed.",
                )
                for ident, value in rows.items():
                    require(
                        db.execute(
                            "DELETE FROM accounts WHERE id=? AND value=?",
                            (ident, value),
                        ).rowcount
                        == 1,
                        "The fixture account changed.",
                    )
                db.executemany(
                    "DELETE FROM classifications WHERE key=? AND value=?",
                    self.fixture_decisions,
                )
            else:
                require(
                    not existing, "This profile already contains calendar accounts."
                )
                db.executemany(
                    "INSERT INTO accounts(id,value) VALUES(?,?)", rows.items()
                )

    def preview_fixture(self):
        def cached():
            with closing(sqlite3.connect(self.profile / "state.sqlite")) as db:
                return dict(db.execute("SELECT key,value FROM classifications"))

        # This profile contains only the invented route. Its two occurrences share one
        # unique per-trial title. Remember an inserted cache row only around this preview.
        before = cached()
        preview = self.run("preview", self.route)
        after = cached()
        added = after.keys() - before.keys()
        if len(added) == 1:
            key = next(iter(added))
            self.fixture_decisions.add((key, after[key]))
        return preview

    def start_watch(self):
        self.log = self.work_dir / "watch.jsonl"
        with self.log.open("x", encoding="utf-8") as log:
            self.child = self.start("watch", "--interval", "15", stdout=log)

    def stop_watch(self):
        if self.child is not None:
            stop(self.child)
            self.child = None

    def phase(self, stage):
        if stage == "admit":
            return self.admit()
        state = self.group_state()
        rows = self.own_routes()
        if stage == "seed":
            require(
                self.start_proof == self.admit(),
                "The initial verified state changed before both consents arrived.",
            )
            self.seed()
            self.armed = True
            return {"seeded_accounts": len(self.accounts)}
        require(self.armed, "This process did not admit and seed the profile.")
        if stage == "start-home":
            require(
                not rows and state["observing"],
                "Home is no longer in the approved initial state.",
            )
            self.run("migration", "leave", "--confirm")
            self.known_policies.add(self.group_state()["policy"])
            self.route = self.run(
                "route",
                "add",
                "--from",
                self.source,
                "--to",
                self.target,
                "--policy",
                "busy",
            )["id"]
            self.known_policies.add(self.group_state()["policy"])
            preview = self.preview_fixture()
            self.run("enable", self.route, "--approval", preview["approval"])
            self.known_policies.add(self.group_state()["policy"])
            self.run("coordination", "claim")
            self.start_watch()
            result = wait_for(
                lambda: completed_writer_poll(self.log),
                180,
                "Home's first worker poll",
                self.child,
            )
            require(
                result.get("synced") and not result.get("errors"),
                "Home's worker could not complete its initial poll.",
            )
        elif stage == "start-standby":
            require(
                state["holder"] == self.info["names"]["home"] and not rows,
                "The expected Home worker is not active.",
            )
            self.run("coordination", "pull")
            require(
                self.own_routes(), "Travel did not receive the sole invented route."
            )
            self.known_policies.add(state["policy"])
            self.run("migration", "leave", "--confirm")
            self.preview_fixture()
            self.start_watch()
            wait_for(
                lambda: self.log.is_file() and "\n" in self.log.read_text(),
                180,
                "Travel's initial standby poll",
                self.child,
            )
        elif stage == "stop-home":
            require(
                self.child is not None and self.child.poll() is None,
                "Home's worker must be running before the stop.",
            )
            self.stop_watch()
            return {"worker_stopped": True, "generation": state["generation"]}
        elif stage == "takeover":

            def moved():
                current = self.control.exchange()
                require(
                    current["phase"] == stage, "The fixture stopped the takeover trial."
                )
                return any(t == current["moved_start"] for t, _ in current["owned"])

            wait_for(
                moved,
                state["lease_seconds"] + 210,
                "Travel's automatic recurring update",
                self.child,
            )
            elected = self.group_state()
            require(
                elected["holder"] == self.info["names"]["travel"]
                and elected["role"] == "writer",
                "Travel did not take over automatically.",
            )
            return {
                "writer": "travel",
                "generation": elected["generation"],
                "automatic": True,
            }
        elif stage == "return-home":
            self.run("sync", ok=False)
            require(
                self.group_state()["holder"] == self.info["names"]["travel"],
                "Home displaced the active traveling worker.",
            )
        elif stage == "choose-home":
            self.stop_watch()
            require(
                state["holder"] == self.info["names"]["travel"],
                "Travel is not the current writer.",
            )
            self.run("coordination", "handback", self.info["names"]["home"])
        elif stage == "sync-home":
            require(
                state["holder"] == self.info["names"]["home"],
                "The explicit handback has not completed.",
            )
            result = self.run("sync", self.route)
            require(
                result.get("synced") and not result.get("errors"),
                "The returning Home worker could not sync the cancellation.",
            )
            require(
                result["synced"][0].get("withheld") == 1,
                "An absent occurrence must wait for confirmation.",
            )
            if self.info["mode"] == "rehearsal":
                # Only a disposable rehearsal owns this simulated clock. A physical
                # person's pilot must wait for a real independent observation.
                with closing(sqlite3.connect(self.profile / "state.sqlite")) as db, db:
                    changed = db.execute(
                        "UPDATE source_proofs SET missing_since=missing_since-61 WHERE route=? AND missing_since IS NOT NULL",
                        (self.route,),
                    )
                    require(
                        changed.rowcount == 1, "One cancellation proof was expected."
                    )
            else:
                time.sleep(61)
            result = self.run("sync", self.route)
            require(
                result.get("synced") and not result.get("errors"),
                "Cancellation failed independent verification.",
            )
        elif stage == "retire":
            require(
                state["holder"] == self.info["names"]["home"] and len(rows) == 1,
                "Home must own exactly the fixture direction before retirement.",
            )
            self.run("pause", self.route)
            self.known_policies.add(self.group_state()["policy"])
            preview = self.run("route", "remove", self.route, "--dry-run")
            require(
                preview["coverage_complete"] and preview["count"] == 1,
                "Preview must contain only the remaining invented occurrence.",
            )
            self.run("route", "remove", self.route, "--confirm")
            self.known_policies.add(self.group_state()["policy"])
            require(
                not self.own_routes(),
                "Home did not publish an empty route configuration.",
            )
            self.run("migration", "observe")
        elif stage == "finish":
            require(
                state["observing"] and not state["pending"] and not state["in_flight"],
                "The shared group is not in settled observation.",
            )
            self.run("coordination", "pull")
            self.run("migration", "observe")
            require(
                not self.own_routes(),
                "The authority still contains a fixture direction.",
            )
            self.seed(remove=True)
            status = self.run("status")
            checked = self.group_state()
            self.clean = {
                "group": self.group,
                "device": checked["device"],
                "generation": checked["generation"],
                "policy": checked["policy"],
            }
            return {
                "observing": status["migration"]["observation"]
                and checked["observing"],
                "pending": checked["pending"],
                "in_flight": checked["in_flight"],
                "enrolled": checked["enrolled"],
                "holder": checked["holder"],
                "routes": len(status["routes"]),
                "accounts": len(status["accounts"]),
                "confirmed_links": status["migration"]["confirmed_count"],
                "policy": checked["policy"],
            }
        else:
            raise ValueError("Unexpected trial phase.")
        final = self.group_state()
        return {
            "holder": final.get("holder"),
            "role": final["role"],
            "generation": final["generation"],
            "observing": final["observing"],
        }

    def execute(self):
        current = self.control.exchange()
        stage = current["phase"]
        try:
            while current["phase"] not in ("aborted", "complete"):
                stage = current["phase"]
                if self.name in current["needed"]:
                    evidence = self.phase(stage)
                    current = self.control.exchange(
                        {"role": self.name, "phase": stage, "result": evidence}
                    )
                else:
                    time.sleep(0.6)
                    current = self.control.exchange()
            require(
                current["phase"] == "complete" and self.clean,
                current.get("error") or "The fixture did not verify completion.",
            )
            write_json(self.stamp, self.clean)
        except BaseException:
            self.stop_watch()
            try:
                self.control.exchange(
                    {"role": self.name, "phase": stage, "result": {}, "failed": True}
                )
            except OSError:
                pass
            if self.armed:
                recovery = {"phase": stage, "observation_verified": False}
                try:
                    # An unrelated policy must never be changed to make a test pass.
                    state = self.group_state()
                    self.own_routes()
                    if (
                        not state["observing"]
                        and state.get("policy") in self.known_policies
                    ):
                        self.run("migration", "observe")
                    recovery["observation_verified"] = self.group_state()["observing"]
                finally:
                    write_json(self.work_dir / "interruption.json", recovery)
            raise
        finally:
            self.stop_watch()


def make_directory(path):
    path = path.resolve()
    path.mkdir(mode=0o700, parents=True, exist_ok=False)
    return path


def fixture_group(binary, profiles, envs, creator):
    joining = "home" if creator == "travel" else "travel"
    for role, profile in profiles.items():
        cli(
            binary,
            profile,
            envs[role],
            "coordination",
            "google-sign-in",
            "--client-id",
            "fixture",
        )
    cli(
        binary,
        profiles[creator],
        envs[creator],
        "coordination",
        "google-create",
        "--device",
        creator,
        "--lease-seconds",
        "12",
    )
    code = cli(
        binary, profiles[creator], envs[creator], "coordination", "google-pair-code"
    )["pairing_code"]
    cli(
        binary,
        profiles[joining],
        envs[joining],
        "coordination",
        "google-join",
        "--device",
        joining,
        stdin=code,
    )
    cli(binary, profiles[creator], envs[creator], "coordination", "enroll", joining)


def rejected(check, reason):
    try:
        check()
    except ValueError as error:
        require(
            reason in str(error), "An admission check failed for a different reason."
        )
        return True
    raise AssertionError("An ineligible participant was admitted.")


def rehearsal_round(binary, output, profiles, previous_documents=None, tls=False):
    service = PairService(output, 0, "rehearsal", "home", "travel")
    if previous_documents is not None:
        # The fixture-owned Google service persists between trials as the actual service would.
        service.documents = previous_documents
    thread = threading.Thread(target=service.serve, daemon=True)
    thread.start()
    processes = []
    logs = []
    endpoints = ExitStack()
    try:
        ports = dict.fromkeys(profiles, service.server_port)
        if tls:
            from physical_pair_tls_test import rehearse_transport

            gateway, travel_gateway, guard_results = rehearse_transport(
                endpoints, service
            )
            ports["home"] = gateway.server_port
        envs = {
            role: dict(
                os.environ,
                SCS_DISPOSABLE_PORT=str(ports[role]),
                SCS_DISPOSABLE_WORKER=role,
            )
            for role in profiles
        }
        # This is the only automatic sign-in path. Fixture grants cannot reach Google or an OS vault.
        check_build(binary, envs["home"], "rehearsal")
        creator = "travel" if tls else "home"
        if previous_documents is None:
            fixture_group(binary, profiles, envs, creator)
        group = cli(binary, profiles["home"], envs["home"], "coordination", "profile")[
            "group_fingerprint"
        ]
        control = Control(ports["home"], service.run_id)
        probe = Participant(binary, profiles["home"], "home", control, "0" * 64, output)
        admission = {
            "original_group_creator": creator,
            "disposable_binary_rejected_for_physical_use": rejected(
                lambda: check_build(binary, envs["home"], "physical"),
                "requires the google_coordination_pilot build",
            ),
            "incorrect_group_rejected": rejected(
                probe.identity, "explicitly identified"
            ),
        }
        if previous_documents is not None:
            probe.group = group
            # Point this read-only probe at a missing witness. Keep the real witness intact.
            probe.stamp = output / "absent-completion-marker"
            admission["prior_use_without_witness_rejected"] = rejected(
                probe.admit, "or one left empty by this verifier"
            )
        require(not service.mutation_requests, "Admission checks altered a calendar.")
        write_json(output / "admission.json", admission)
        for role, profile in profiles.items():
            log = (output / f"{role}.log").open("x", encoding="utf-8")
            logs.append(log)
            processes.append(
                subprocess.Popen(
                    [
                        sys.executable,
                        "-B",
                        str(Path(__file__).resolve()),
                        "worker",
                        "--role",
                        role,
                        "--binary",
                        str(binary),
                        "--profile",
                        str(profile),
                        "--port",
                        str(ports[role]),
                        "--run-id",
                        service.run_id,
                        "--group",
                        group,
                        "--work-dir",
                        str(output / f"{role}-worker"),
                        "--approve-fixture-run",
                    ],
                    stdout=log,
                    stderr=log,
                )
            )
        limit = time.monotonic() + 240
        while not all(p.poll() is not None for p in processes):
            require(
                all(p.poll() in (None, 0) for p in processes),
                "A participant stopped; inspect its local worker log.",
            )
            require(time.monotonic() < limit, "The local rehearsal timed out.")
            time.sleep(0.4)
        require(
            all(p.returncode == 0 for p in processes)
            and service.phase()["phase"] == "complete",
            "The workers did not verify a complete run.",
        )
        require(
            service.documents.audit()["files_created"] == 1,
            "A second Google document was created.",
        )
        if tls:
            counts = dict(travel_gateway.requests)
            require(
                travel_gateway.cancellation_lookups == 1,
                "Home must verify the current source after handback.",
            )
            require(
                set(counts) == {"phase", "google", "outlook"} and all(counts.values()),
                "Home's real worker did not use all three permitted TLS route families.",
            )
            require(
                gateway.closed.wait(7),
                "Home's loopback adapter stayed open after the verified trial.",
            )
            # Exercise expiry without extending the rehearsal by its full five-minute lifetime.
            travel_gateway.deadline = time.monotonic()
            require(
                travel_gateway.closed.wait(2),
                "Travel's TLS listener stayed open past its deadline.",
            )
            write_json(
                output / "mutual-tls.json",
                {
                    **guard_results,
                    "accepted_tls_requests": counts,
                    "verified_moved_source": travel_gateway.cancellation_lookups,
                    "loopback_only": True,
                    "calendar_mutations": len(service.mutation_requests),
                    "home_adapter_closed_after_trial": True,
                    "travel_listener_closed_at_deadline": True,
                },
            )
        print(f"Local rehearsal passed. Evidence: {output / 'result.json'}")
        return service.documents
    finally:
        if service.finished is None:
            service.abort("The local rehearsal stopped.")
        for process in processes:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=15)
        for log in logs:
            log.close()
        endpoints.close()
        thread.join(timeout=8)


def rehearse(binary, output, repeat, tls):
    output = make_directory(output)
    profiles = {
        role: make_directory(output / f"{role}-profile") for role in ("home", "travel")
    }
    documents = rehearsal_round(binary, output, profiles, tls=tls)
    if repeat:
        second = make_directory(output / "same-enrollment")
        rehearsal_round(binary, second, profiles, documents, tls=tls)
        print(
            "The second trial reused both local enrollments and the same Google document."
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    serve = commands.add_parser(
        "serve", help="Host the invented calendars on Travel's loopback interface"
    )
    serve.add_argument(
        "--run-dir",
        type=Path,
        required=True,
        help="A new private directory for the trial evidence",
    )
    serve.add_argument("--port", type=int, required=True)
    serve.add_argument("--home-name", required=True)
    serve.add_argument("--travel-name", required=True)
    serve.add_argument(
        "--tls-address", help="Opt in on Travel's explicit private IPv4 interface"
    )
    serve.add_argument("--tls-port", type=int)
    serve.add_argument("--tls-keys", type=Path)
    serve.add_argument("--tls-home-cert", type=Path)
    serve.add_argument("--tls-home-sha256")
    serve.add_argument("--tls-minutes", type=int, default=30)
    worker = commands.add_parser(
        "worker", help="Participate with this computer's already-enrolled profile"
    )
    worker.add_argument("--binary", type=Path, required=True)
    worker.add_argument("--profile", type=Path, required=True)
    worker.add_argument("--work-dir", type=Path, required=True)
    worker.add_argument("--role", choices=("home", "travel"), required=True)
    worker.add_argument(
        "--group",
        required=True,
        help="The nonsecret group_fingerprint from coordination profile",
    )
    worker.add_argument(
        "--approve-fixture-run",
        action="store_true",
        required=True,
        help="Approve the one invented route, automatic takeover, handback, fixture removal and return to observation",
    )
    show = commands.add_parser("status", help="Read this fixture's current phase")
    for sub in (worker, show):
        sub.add_argument("--port", type=int, required=True)
        sub.add_argument("--run-id", required=True)
    dry = commands.add_parser(
        "rehearse",
        help="Verify the same two worker processes on one computer with fully invented Google credentials",
    )
    dry.add_argument("--binary", type=Path, required=True)
    dry.add_argument("--output", type=Path, required=True)
    dry.add_argument(
        "--tls",
        action="store_true",
        help="Use mutually authenticated TLS and test peer and route refusal entirely on loopback",
    )
    dry.add_argument(
        "--repeat",
        action="store_true",
        help="Run again with the same enrolled profiles and simulated Google document",
    )
    args = parser.parse_args()
    if args.command == "rehearse":
        rehearse(args.binary.resolve(strict=True), args.output, args.repeat, args.tls)
    elif args.command == "serve":
        require(
            0 < args.port <= 65535, "Choose a fixed loopback port for both computers."
        )
        tls_options = (
            args.tls_address,
            args.tls_port,
            args.tls_keys,
            args.tls_home_cert,
            args.tls_home_sha256,
        )
        require(
            all(tls_options) or not any(tls_options),
            "Specify the complete private TLS transport or use loopback alone.",
        )
        if args.tls_address:
            require(
                0 < args.tls_port <= 65535 and args.tls_port != args.port,
                "Select a separate TLS port.",
            )
        evidence = make_directory(args.run_dir)
        service = PairService(
            evidence, args.port, "physical", args.home_name, args.travel_name
        )
        try:
            with ExitStack() as resources:
                if args.tls_address:
                    from physical_pair_tls import running, travel_gateway

                    endpoint = travel_gateway(
                        service,
                        args.tls_address,
                        args.tls_port,
                        args.tls_keys,
                        args.tls_home_cert,
                        args.tls_home_sha256,
                        args.tls_minutes,
                    )
                    resources.enter_context(running(endpoint))
                    service.expires = endpoint.deadline
                print(
                    json.dumps(
                        {
                            "run_id": service.run_id,
                            "loopback_port": service.server_port,
                            "mode": "physical",
                            "transport": (
                                "mutual_tls" if args.tls_address else "loopback"
                            ),
                            "evidence": str(evidence / "result.json"),
                        }
                    ),
                    flush=True,
                )
                service.serve()
        except KeyboardInterrupt:
            service.abort("The person running the fixture stopped it.")
            raise
        finally:
            service.server_close()
        require(
            service.phase()["phase"] == "complete",
            "The fixture did not verify completion.",
        )
    else:
        control = Control(args.port, args.run_id)
        if args.command == "status":
            print(json.dumps(control.exchange(), indent=2))
        else:
            participant = Participant(
                args.binary,
                args.profile,
                args.role,
                control,
                args.group,
                make_directory(args.work_dir),
            )
            participant.execute()
            print(
                f"{args.role} finished with its Google enrollment and empty observation configuration."
            )


if __name__ == "__main__":
    main()
