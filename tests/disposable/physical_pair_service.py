"""Travel's loopback calendar fixture and ordered evidence for the two-computer trial."""

import hashlib
import json
import os
import plistlib
import re
import secrets
import subprocess
import sys
import time
from copy import deepcopy
from pathlib import Path
from urllib.parse import urlsplit

from calendars import Calendars, Handler, cloud_event, instant, marker

STEPS = [
    ("admit", ("home", "travel")),
    ("seed", ("home", "travel")),
    ("start-home", ("home",)),
    ("start-standby", ("travel",)),
    ("stop-home", ("home",)),
    ("takeover", ("travel",)),
    ("return-home", ("home",)),
    ("choose-home", ("travel",)),
    ("sync-home", ("home",)),
    ("retire", ("home",)),
    ("finish", ("home", "travel")),
]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def write_json(path, value):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    temporary.replace(path)


def host_tag(run):
    # Retain only a run-specific digest; an identifier never leaves the local machine.
    if sys.platform == "darwin":
        raw = subprocess.check_output(
            ["/usr/sbin/ioreg", "-a", "-r", "-c", "IOPlatformExpertDevice"], timeout=10
        )
        identity = plistlib.loads(raw)[0]["IOPlatformUUID"]
    elif sys.platform.startswith("linux"):
        identity = Path("/etc/machine-id").read_text().strip()
    elif os.name == "nt":
        import winreg

        with winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Cryptography",
            access=winreg.KEY_READ | winreg.KEY_WOW64_64KEY,
        ) as key:
            identity = winreg.QueryValueEx(key, "MachineGuid")[0]
    else:
        raise ValueError(
            "No platform identifier is available to distinguish the two computers."
        )
    require(bool(identity.strip()), "The physical host identifier was unavailable.")
    return hashlib.sha256((run + "/" + identity).encode()).hexdigest()[:24]


class PairHandler(Handler):
    def handle_api(self):
        if urlsplit(self.path).path != "/physical-pair/" + self.server.run_id:
            return super().handle_api()
        try:
            with self.server.lock:
                if self.command == "GET":
                    return self.reply(200, self.server.phase())
                require(
                    self.command == "POST"
                    and self.headers.get_content_type() == "application/json",
                    "Expected a JSON confirmation.",
                )
                size = int(self.headers.get("Content-Length", "0"))
                require(0 < size <= 4096, "Invalid confirmation size.")
                payload = json.loads(self.rfile.read(size))
                return self.reply(200, self.server.confirm(payload))
        except (ValueError, KeyError, TypeError) as error:
            self.server.abort("The fixture could not verify the current phase.")
            self.reply(409, {"error": str(error)})


class PairService(Calendars):
    def __init__(self, evidence, port, mode, home, travel):
        require(
            home != travel and home and travel,
            "Use two distinct enrolled device names.",
        )
        super().__init__(port, handler=PairHandler)
        self.evidence = evidence
        self.run_id = secrets.token_hex(16)
        self.mode = mode
        self.names = {"home": home, "travel": travel}
        self.travel_host = host_tag(self.run_id)
        self.started = time.monotonic()
        self.index = 0
        self.receipts = {}
        self.finished = None
        self.expires = None
        self.error = None
        self.original_ids = []
        self.initial_foreign = deepcopy(self.records["outlook"])
        self.records["google"] = {}
        for key, hour in [("studio-a", 9), ("studio-b", 11)]:
            event = cloud_event(
                "google",
                key,
                f"Invented studio workshop {self.run_id[:12]}",
                instant(hour),
                instant(hour + 1),
                "fixture-series@example.invalid",
            )
            event.update(
                recurringEventId="fixture-series",
                originalStartTime={"dateTime": instant(hour), "timeZone": "UTC"},
            )
            self.records["google"][key] = event
        self.save()

    def owned(self):
        return sorted(
            (e["start"]["dateTime"][:19], ident)
            for ident, e in self.records["outlook"].items()
            if marker(e)
        )

    def phase(self):
        stage = (
            "aborted"
            if self.error
            else "complete" if self.index == len(STEPS) else STEPS[self.index][0]
        )
        needed = (
            []
            if self.finished
            else [
                r for r in STEPS[self.index][1] if r not in self.receipts.get(stage, {})
            ]
        )
        return {
            "run_id": self.run_id,
            "mode": self.mode,
            "port": self.server_port,
            "fixture_host": self.travel_host,
            "names": self.names,
            "phase": stage,
            "needed": needed,
            "owned": self.owned(),
            "scope": self.run_id[:12],
            "moved_start": instant(10)[:19],
            "error": self.error,
        }

    def save(self):
        view = self.phase()
        write_json(
            self.evidence / "result.json",
            {
                **view,
                "outcome": (
                    "passed"
                    if view["phase"] == "complete"
                    else "failed" if self.error else "in_progress"
                ),
                "verification": (
                    "two distinct platform identifiers"
                    if self.mode == "physical" and view["phase"] == "complete"
                    else (
                        "two profiles on one computer"
                        if self.mode == "rehearsal"
                        else "physical verification incomplete"
                    )
                ),
                "stages": self.receipts,
                "original_destination_ids": self.original_ids,
                "calendar_writes": list(self.history),
                "calendar_mutation_requests": list(self.mutation_requests),
            },
        )

    def abort(self, message):
        with self.lock:
            if self.finished is None:
                self.error = message
                self.finished = time.monotonic()
                self.save()

    def confirm(self, payload):
        stage, role, result = payload["phase"], payload["role"], payload["result"]
        require(role in self.names and isinstance(result, dict), "Invalid participant.")
        if payload.get("failed"):
            self.abort(
                f"{role} stopped in {stage}. Check that computer's local diagnostic."
            )
            return self.phase()
        if stage in self.receipts and role in self.receipts[stage]:
            require(
                self.receipts[stage][role]["evidence"] == result,
                "The repeated confirmation differs.",
            )
            return self.phase()
        now = self.phase()
        require(
            stage == now["phase"] and role in now["needed"],
            "This phase has not been authorized.",
        )
        self.receipts.setdefault(stage, {})[role] = {
            "seconds": round(time.monotonic() - self.started, 3),
            "evidence": result,
            "calendar_mutation_requests": len(self.mutation_requests),
            "calendar_writes": len(self.history),
        }
        if len(self.receipts[stage]) == len(STEPS[self.index][1]):
            self.advance(stage)
            self.index += 1
            if self.index == len(STEPS):
                self.finished = time.monotonic()
        self.save()
        return self.phase()

    def advance(self, stage):
        evidence = {k: v["evidence"] for k, v in self.receipts[stage].items()}
        if stage == "admit":
            home, travel = evidence["home"], evidence["travel"]
            require(
                not self.mutation_requests,
                "A calendar write preceded participant admission.",
            )
            require(
                home["group"] == travel["group"]
                and re.fullmatch("[0-9a-f]{64}", home["group"]),
                "The two profiles belong to different Google groups.",
            )
            require(
                travel["host"] == self.travel_host, "The fixture must run on Travel."
            )
            require(
                (home["host"] != travel["host"]) == (self.mode == "physical"),
                "Physical mode needs distinct computers. Rehearsal uses two profiles on the same computer.",
            )
            require(
                home["policy"] == travel["policy"]
                and home["generation"] == travel["generation"],
                "The devices disagree on the starting group.",
            )
        elif stage == "start-home":
            actual = self.owned()
            require(
                [start for start, _ in actual] == [instant(9)[:19], instant(11)[:19]],
                "Home did not create both recurring occurrences.",
            )
            require(
                all(
                    e.get("subject") == "Busy"
                    for e in self.records["outlook"].values()
                    if marker(e)
                ),
                "An availability copy exposed a private source title.",
            )
            require(
                [w["device"] for w in self.history] == ["home", "home"],
                "The initial writes must come from Home.",
            )
            self.original_ids = [ident for _, ident in actual]
        elif stage == "start-standby":
            require(
                evidence["travel"]["role"] == "standby"
                and len(self.mutation_requests) == 2,
                "Travel must complete its first poll as a read-only standby.",
            )
        elif stage == "stop-home":
            require(
                evidence["home"]["worker_stopped"] is True,
                "Home's worker did not stop.",
            )
            changed = self.records["google"].pop("studio-a")
            changed.update(
                id="moved-source-object",
                start={"dateTime": instant(10), "timeZone": "UTC"},
                end={"dateTime": instant(10, 45), "timeZone": "UTC"},
            )
            self.records["google"][changed["id"]] = changed
        elif stage == "takeover":
            require(
                self.owned()
                == [
                    (instant(10)[:19], self.original_ids[0]),
                    (instant(11)[:19], self.original_ids[1]),
                ],
                "Travel did not move the same occurrence in place.",
            )
            require(
                self.history[-1]["device"] == "travel"
                and self.history[-1]["action"] == "update",
                "Travel must be the computer that updates the block.",
            )
            require(
                self.records["outlook"][self.original_ids[0]]["end"]["dateTime"][:19]
                == instant(10, 45)[:19],
                "The moved occurrence has the wrong end time.",
            )
        elif stage == "return-home":
            require(
                evidence["home"]["role"] == "standby"
                and len(self.mutation_requests) == 3,
                "Home must respect Travel's lease without sending a calendar write.",
            )
        elif stage == "choose-home":
            require(
                evidence["travel"]["holder"] == self.names["home"]
                and len(self.mutation_requests) == 3,
                "The explicit handback must precede Home's next calendar request.",
            )
            self.records["google"].pop("moved-source-object")
        elif stage == "sync-home":
            require(
                self.owned() == [(instant(11)[:19], self.original_ids[1])],
                "Home did not cancel only the moved occurrence.",
            )
            require(
                self.history[-1]["device"] == "home"
                and self.history[-1]["action"] == "remove",
                "Home must perform the cancellation.",
            )
        elif stage == "finish":
            require(
                not self.owned() and self.records["outlook"] == self.initial_foreign,
                "Fixture cleanup did not preserve the unrelated destination entries.",
            )
            moved, sibling = self.original_ids
            expected_writes = [
                ("home", "create", moved),
                ("home", "create", sibling),
                ("travel", "update", moved),
                ("home", "remove", moved),
                ("home", "remove", sibling),
            ]
            require(
                [(w["device"], w["action"], w["id"]) for w in self.history]
                == expected_writes
                and len(self.mutation_requests) == len(expected_writes),
                "The calendar service observed an unexpected mutation request.",
            )
            require(
                all(
                    v["observing"]
                    and v["pending"] == 0
                    and v["routes"] == 0
                    and v["accounts"] == 0
                    and v["confirmed_links"] == 0
                    and v["enrolled"]
                    and not v["holder"]
                    and not v["in_flight"]
                    for v in evidence.values()
                ),
                "Both devices must finish in empty observation.",
            )
            require(
                evidence["home"]["policy"] == evidence["travel"]["policy"],
                "The final approved configurations differ.",
            )

    def serve(self):
        self.timeout = 0.5
        try:
            while self.finished is None or time.monotonic() - self.finished < 5:
                if self.expires is not None and time.monotonic() >= self.expires:
                    self.abort("The private fixture session expired.")
                self.handle_request()
        finally:
            self.server_close()
