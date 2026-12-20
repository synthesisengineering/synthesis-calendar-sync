"""Paired scheduling. The only writable provider path requires a fresh shared send permit."""

import argparse
import base64
import copy
import fcntl
import hashlib
import json
import logging
import os
import secrets
import signal
import subprocess
import sys
import time
from contextlib import ExitStack, contextmanager, nullcontext
from datetime import datetime, timedelta
from itertools import pairwise
from pathlib import Path
from zoneinfo import ZoneInfo

import google_direction as g
import google_mesh as mesh
import google_source
import paired_guard as guard
import paired_settings as settings

BASE = g.BASE.parent
PERSONAL = BASE / "personal-direction"
ROOT = BASE / "paired-live"
BIN = ROOT / "bin" / "synthesis-calendar-sync"
APP = ROOT / "Calendar Sync Paired.app"
LABELS = ("GoogleGroup", "Personal")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def pin(obj):
    return sha(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode())


def original_key(address, eid):
    return sha(("primary\0" + address + "\0" + eid).encode())


def portable_icloud(state):
    g.check(state["enabled"] and not state.get("pending"), "personal state unsettled")
    receipts = {}
    seen = set()
    for key, rec in state["receipts"].items():
        uid = rec["uid"]
        g.check(
            len(uid) == 64 and uid not in seen,
            "missing or ambiguous external iCloud identity",
        )
        seen.add(uid)
        receipts[key] = {"local": "", "uid": uid, "period": rec["period"]}
        if rec.get("missingSince") is not None:
            receipts[key]["missingSince"] = rec["missingSince"]
    return {"receipts": receipts, "lastCount": state["lastCount"]}


def export_state(local, now, source):
    """Read Travel's pinned owner files under both writers' locks. No provider grants leave the device."""
    cfg = mesh.load(mesh.CONFIG)
    emails = local["accounts"]
    g.check(
        cfg["emails"] == emails and cfg["stage"] == 2 and not cfg["paused"],
        "route changed",
    )
    route = mesh.load(PERSONAL / "route.json")
    raw = (PERSONAL / "route.json").read_bytes()
    ownership = mesh.load(PERSONAL / "ownership.json")
    g.check(
        ownership["routeHash"] == sha(base64.b64encode(raw))
        and route["connector"]["account"] == emails[0]
        and route["sourceName"] == sha(("google-primary/" + emails[0]).encode())
        and route["zone"] == cfg["zone"]
        and now - 600 < ownership["lastRead"] <= now + 60,
        "route identity or freshness",
    )
    states = []
    for i in range(3):
        state = mesh.load(mesh.ledger(i))
        g.check(
            state["destination"] == emails[i]
            and state["key"] == mesh.token(cfg, i, "writer")
            and not state.get("pending")
            and not state.get("batch"),
            "Google receipt or pending operation",
        )
        states.append({k: state[k] for k in ("owned", "absent", "generation")})
    # Keep only evidence of earlier recurring placeholders. No recurrence text, titles or guests.
    series = [
        {k: [v[0], v[1], bool(v[2])] for k, v in row.items()}
        for row in mesh.load(mesh.ROOT / "prior-series.json")
    ]
    config = {
        k: cfg[k]
        for k in ("protected", "zone", "key", "at", "reviewed_copy")
        if k in cfg
    }
    zone = ZoneInfo(cfg["zone"])
    start = datetime.fromtimestamp(now, zone).replace(
        hour=0, minute=0, second=0, microsecond=0
    )
    stop = start + timedelta(days=30)
    # Retain decisions only for reviewed occurrences whose original connector
    # stamp still matches. Subsequent versions require a new review.
    reviewed = ownership.get("reviewed", {})
    approvals = {}
    if reviewed:
        reviewed_now = google_source.fetch(
            dict(
                route["connector"],
                start=int(start.timestamp()),
                end=int(stop.timestamp()),
                zone=zone.key,
                now=now,
                reviewed=reviewed,
            )
        )
        for eid, row in source.items():
            key = original_key(emails[0], eid)
            if key in reviewed_now["applied"] and key in reviewed:
                approvals[key] = pin([key, row["etag"]])
    policy = {
        "accounts": pin(emails),
        "sourceName": route["sourceName"],
        "destinationName": route["destinationName"],
        "config": config,
        "before": mesh.load(mesh.BEFORE),
        "series": series,
        "accepted": approvals,
    }
    return {"policy": policy, "google": states, "personal": portable_icloud(ownership)}


def route_pin(config):
    return pin(sorted([a, b] for a, b, _ in config["protected"]))


def bind(journal, local):
    policy = journal["policy"]
    emails = local["accounts"]
    if "routing" in policy:
        plan = policy["routing"]
        g.check(
            local.get("routing") == plan
            and plan.get("proof", "") == policy["accounts"],
            "unapproved settings on this Mac",
        )
        settings.validate(plan, emails)
    else:
        plan = settings.legacy(local, policy)
    g.check(
        len(journal["google"])
        == len(emails)
        == len(policy["before"])
        == len(policy["series"]),
        "missing direction",
    )
    names = [
        mesh.LABELS[i] if i < len(mesh.LABELS) else f"primary-{i}"
        for i in range(len(emails))
    ]
    cfg = dict(
        policy["config"],
        emails=emails,
        routing=plan,
        names=names,
        used=settings.used(plan),
    )
    states = [
        dict(
            state, destination=emails[i], key=mesh.token(cfg, i, "writer"), pending=None
        )
        for i, state in enumerate(journal["google"])
    ]
    return cfg, states, ZoneInfo(cfg["zone"])


def transfer_back(journal, states):
    journal["google"] = [
        {k: s[k] for k in ("owned", "generation", "absent")} for s in states
    ]


def source_rows(source, address, policy, zone, now, *, allow_empty=False):
    """Project the verified Google primary directly, retaining approved overlap identities."""
    day = datetime.fromtimestamp(now, zone).replace(
        hour=0, minute=0, second=0, microsecond=0
    )
    end = int((day + timedelta(days=30)).timestamp())
    rows, held, accepted = [], set(), []
    entries = []
    for eid, item in source.items():
        a, b = g.period(item, zone)
        if a >= end:
            continue
        k = original_key(address, eid)
        all_day = "date" in item["start"]
        placeholder = g.placeholder(item)
        eligible = g.opaque(item) and not placeholder
        g.check(
            placeholder or item.get("etag"),
            "unversioned source requires a fresh calendar read",
        )
        proof = not placeholder and (
            item.get("_decision") == "original"
            or policy["accepted"].get(k) == pin([k, item["etag"]])
        )
        entries.append((a, b, k, all_day, placeholder, eligible, proof))
    for a, b, k, all_day, placeholder, eligible, proof in entries:
        if b <= now:
            continue
        if not eligible:
            if placeholder:
                held.add(k)
            continue
        overlap = [e for e in entries if e[2] != k and e[0] < b and e[1] > a]
        if overlap:
            if (
                proof
                and not all_day
                and all(e[4] or (e[6] and not e[3]) for e in overlap)
            ):
                accepted.append((a, -b, k))
            else:
                held.add(k)
            continue
        rows.append(
            {"key": k, "uid": k, "period": {"start": a, "end": b, "day": all_day}}
        )
    through = 0
    for a, neg, k in sorted(accepted):
        left, b = max(a, through), -neg
        if left >= b:
            held.add(k)
        else:
            rows.append(
                {"key": k, "uid": k, "period": {"start": left, "end": b, "day": False}}
            )
        through = max(through, b)
    g.check((entries or allow_empty) and len(entries) < 1500, "incomplete source")
    return {"rows": rows, "held": sorted(held), "count": len(entries)}


class Bridge:
    def __init__(self, local, *, scheduled=False):
        self.local = local
        self.state = None
        self.scheduled = scheduled

    def call(self, op, **parameters):
        payload = {"action": dict(parameters, op=op)}
        if op != "inspect":
            payload["sequence"] = self.state["sequence"]
        # Existing pairs keep their credential-authorized scheduler. The
        # separate inspection command does not occupy the coordinator lock.
        # Never fall back to the scheduler if the inspector cannot be verified.
        binary, expected = BIN, self.local["bridgeHash"]
        if op == "inspect" and not self.scheduled and "inspectionHash" in self.local:
            binary = ROOT / "bin" / "calendar-inspect"
            expected = self.local["inspectionHash"]
        g.check(
            binary.resolve() == binary
            and binary.is_file()
            and sha(binary.read_bytes()) == expected,
            "coordinator binary changed",
        )
        p = subprocess.run(
            [
                str(binary),
                "--json",
                "--data-dir",
                self.local["profile"],
                "coordination",
                "workers",
            ],
            input=json.dumps(payload).encode(),
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=90,
        )
        g.check(p.returncode == 0, "authority did not confirm " + op)
        r = json.loads(p.stdout)
        g.check(
            r["device"] == self.local["device"]
            and r["group"] == self.local["group"]
            and abs(time.time() - r["now"]) < 30,
            "wrong group, enrollment or clock",
        )
        if op != "inspect":
            g.check(r["sequence"] == self.state["sequence"] + 1, "stale sequence")
        self.state = r
        return r


def apple(local, data):
    token = secrets.token_hex(16)
    incoming, outgoing, claimed = (
        ROOT / (token + ext) for ext in (".in", ".out", ".claimed")
    )
    with incoming.open("xb") as out:
        out.write(json.dumps(data).encode())
        out.flush()
        os.fsync(out.fileno())
    subprocess.run(
        ["/usr/bin/codesign", "--verify", "--strict", "--deep", APP],
        check=True,
        timeout=20,
    )
    g.check(
        sha((APP / "Contents/MacOS/CalendarSyncPaired").read_bytes())
        == local["appleHash"],
        "calendar app changed",
    )
    p = subprocess.run(
        ["/usr/bin/open", "-g", "-n", "-W", APP, "--args", token],
        check=False,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
    )
    g.check(
        claimed.exists() and outgoing.exists(), "paired calendar access unavailable"
    )
    result = mesh.load(outgoing)
    g.check(
        p.returncode == 0 and "error" not in result,
        "calendar identity, access or receipt mismatch",
    )
    # Keep durable proof of a verified EventKit operation until the shared
    # receipt is confirmed. A standby never infers an ID from the interval.
    if data.get("intent"):
        g.check(result["verified"], "unverified calendar application")
        g.atomic(
            ROOT / "eventkit-proof.json",
            {
                "sequence": data["sequence"],
                "intent": data["intent"],
                "receipts": result["receipts"],
                "device": data["device"],
            },
        )
    for file in (claimed, outgoing):
        g.private(file)
        file.unlink()
    return result


def inspect_google(view, journal, cfg, states, services, zone, now):
    before = copy.deepcopy(journal["policy"]["before"])
    if "reviewed_copy" in cfg:
        i, k, a, b = cfg["reviewed_copy"]
        if mesh.baseline(view, cfg, zone, now)[i].get(k) == [a, b, True, True]:
            before[i][k] = [a, b, True, True]
    report = mesh.audit(
        view, cfg, zone, now, before, states, saved=journal["policy"]["series"]
    )
    held = report["protected"]
    g.check(not held.get("ambiguous"), "overlapping protected time")
    if not cfg["routing"]["revision"]:
        # During the original transfer the protected destination must already exist.
        g.check(
            all(
                sum(
                    x <= a and b <= y and op
                    for x, y, _, op in mesh.baseline(view, cfg, zone, now)[2].values()
                )
                == 1
                for a, b, _ in cfg["protected"]
                if b > now
            ),
            "protected time changed",
        )
    sources = mesh.originals(view, cfg, zone, now)
    ops = {
        i: mesh.changes(i, view, sources, states[i], cfg, zone, now, services[i])
        for i in sorted(
            settings.destinations(cfg["routing"]),
            key=lambda idx: -sum(d == idx for _, d in cfg["routing"]["directions"]),
        )
        if i < len(states)
    }
    for index, name in enumerate(cfg["names"]):
        row = report[name]
        g.check(not row["return_copies"], "unexpected additional block")
        if not row["new_duplicate_count"]:
            continue
        # A newly scheduled original can occupy a slot we already hold.
        # Only the already verified, no-longer-needed owned receipt may
        # be retired after the ordinary two observations. Every other
        # extra copy still blocks mutations.
        rows = view[index][0]
        retiring = ops.get(index, ([], [], []))[2]
        # Both physical entries are verified against their receipts above.
        # The guard independently authenticates each marker before selecting
        # a retirement. Unselected pairs are held outside the ordinary plan.
        reviewed_pairs = cfg.get("duplicates", {}).get(index, {})
        covered_by_original = len(reviewed_pairs)
        for slot in retiring:
            if slot in reviewed_pairs:
                continue
            rec = states[index]["owned"][slot]
            same = [
                x
                for key, x in rows.items()
                if key != rec["id"]
                and g.opaque(x)
                and list(g.period(x, zone)) == rec["span"]
            ]
            if len(same) == 1 and not g.placeholder(same[0]):
                covered_by_original += 1
        g.check(
            covered_by_original == row["new_duplicate_count"],
            "unexpected additional block",
        )
        row["awaiting_retirement"] = True
    g.check(
        all(sum(map(len, op)) <= 30 for op in ops.values()),
        "large change requires review",
    )
    return report, ops


def google_work(i, service, zone, states, now, ops, journal, bridge):
    creates, moves, retires = ops
    state = states[i]
    state["absent"] = {k: state["absent"].get(k, now) for k in retires}

    def issue(operation):
        if operation["action"] == "retire":
            matching = [
                (slot, rec)
                for slot, rec in state["owned"].items()
                if slot != operation["slot"]
                and rec["span"] == operation["record"]["span"]
            ]
            if matching:
                g.check(len(matching) == 1, "multiple possible survivors")
                slot, keep = matching[0]
                survivor = g.fetch(service, keep["id"])
                g.check(
                    survivor is not None
                    and g.recover_tag(
                        state["key"], state["destination"], survivor, slot, zone
                    )
                    == keep,
                    "surviving reservation changed",
                )
        # Each request has its own intent. Batch inserts cannot be assumed atomic.
        intent = dict(copy.deepcopy(operation), target=i)
        if "routing" in journal["policy"]:
            intent["provider"] = "google"
        r = bridge.call("issue", intent=intent)
        g.check(
            r["jobs"]["pending"] == intent and r["status"]["role"] == "writer",
            "unconfirmed provider permission",
        )

    changes = [("retire", k, None) for k in retires if now - state["absent"][k] >= 600]
    changes.extend(("move", k, s) for k, s in moves)
    changes.extend(("create", k, s) for k, s in creates)
    for action, key, span in changes:
        g.change(state, service, zone, action, key, span, issue=issue)
        transfer_back(journal, states)
        bridge.call("confirm", journal=journal)
    return len(changes)


def resolve_google(pending, services, states, zone, journal):
    i = pending["target"]
    g.check(
        type(i) is int
        and 0 <= i < len(states) == len(services)
        and services[i] is not None
        and (
            pending.get("provider") == "google"
            if "routing" in journal["policy"]
            else "provider" not in pending
        ),
        "invalid destination",
    )
    state = states[i]
    state["pending"] = {
        k: copy.deepcopy(pending[k]) for k in ("action", "slot", "record")
    }
    g.finish_pending(state, services[i], zone, persist=False)
    transfer_back(journal, states)


def label_pair(local, journal, labels):
    """Allow a different local account caption, never a different calendar title."""
    g.check(
        local["device"] == local["home"]
        and local["access"] == "native"
        and not local.get("destination")
        and "accountLabel" not in local,
        "only an unbound Home may match an account label",
    )
    g.check(
        isinstance(labels, dict)
        and set(labels) == {"original", "local", "title"}
        and all(
            isinstance(s, str) and 0 < len(s) <= 512 and "\0" not in s
            for s in labels.values()
        ),
        "require exact account captions and one calendar title",
    )
    match = {
        key: sha((labels[key] + "\0" + labels["title"]).encode())
        for key in ("original", "local")
    }
    g.check(
        match["original"] == journal["policy"]["destinationName"]
        and match["local"] != match["original"],
        "calendar title or original account mismatch",
    )
    return match


def active_receipts(prior, now):
    live = {k: r for k, r in prior.items() if r["period"]["end"] > now}
    g.check(
        live
        and len({r["uid"] for r in live.values()}) == len(live)
        and all(
            len(r["uid"]) == 64
            and all(c in "0123456789abcdef" for c in r["uid"])
            and not r.get("local")
            and not r.get("missingSince")
            for r in live.values()
        ),
        "need the complete unchanged iCloud ownership record",
    )
    return {k: (r["uid"], r["period"]) for k, r in live.items()}


def shared_icloud_coverage(rows, held, receipts, now):
    """Leave a verified hold in place when adjacent originals fill it.

    A receipt belongs to the worker, not to an external calendar entry.
    The signed reader still verifies every receipt, including reserved ones.
    Split only the requested time left outside those holds so the reader can
    recognize independent coverage of a fragment without moving anything.
    """
    live = {k: r for k, r in receipts.items() if r["period"]["end"] > now}
    if not live:
        return rows
    spans = sorted(
        (r["period"]["start"], r["period"]["end"])
        for r in rows
        if not r["period"]["day"]
    )
    parts = []
    reserved = set()
    for k, receipt in live.items():
        old = receipt["period"]
        if old["day"] or k in held:
            continue
        a, b = old["start"], old["end"]
        sources = [(s, t) for s, t in spans if s < b and t > a]
        if len(sources) < 2 or list(g.missing((a, b), g.union(sources))):
            continue
        g.check(
            not receipt.get("missingSince")
            and all(s < t for s, t in sources)
            and all(x[1] <= y[0] for x, y in pairwise(sources))
            and all(
                j == k or r["period"]["end"] <= a or r["period"]["start"] >= b
                for j, r in live.items()
            ),
            "check shared iCloud time",
        )
        reserved.add(k)
        parts.append((a, b))
    covered = g.union(parts)
    held.update(reserved)
    output = []
    for row in rows:
        k, period = row["key"], row["period"]
        wanted = period["start"], period["end"]
        gaps = list(g.missing(wanted, covered))
        for index, (a, b) in enumerate(gaps):
            # The original key can still be holding the old time. A separate
            # occurrence key keeps its new time stable even when that ends.
            alternate = pin(["shared-icloud-v1", k, index])
            slot = k
            if (
                index
                or k in reserved
                or (
                    alternate in live and (k not in live or live[k]["period"] != period)
                )
            ):
                slot = alternate
            output.append(
                dict(
                    row,
                    key=slot,
                    period={
                        "start": a,
                        "end": b,
                        "day": period["day"] and (a, b) == wanted,
                    },
                )
            )
    keys = {r["key"] for r in output}
    g.check(
        len(keys) == len(output) and not keys.intersection(held),
        "ambiguous iCloud coverage",
    )
    return output


def cloud_input(local, journal, view, zone, now):
    """Use the same ownership rules for original, configured and direct reads."""
    policy = journal["policy"]
    prior = journal["personal"]["receipts"]
    if not isinstance(view, list) or policy.get("routing") is None:
        source = view[0][0] if isinstance(view, list) else view
        part = source_rows(source, local["accounts"][0], policy, zone, now)
        rows, held, count = part["rows"], set(part["held"]), part["count"]
    else:
        rows, held, count = routed_icloud_rows(local, policy, prior, view, zone, now)
    rows = shared_icloud_coverage(rows, held, prior, now)
    return {
        "rows": rows,
        "held": sorted(held),
        "count": max(count, len(rows) + len(held)),
    }


def routed_icloud_rows(local, policy, prior, view, zone, now):
    plan = policy["routing"]
    n = len(local["accounts"])
    rows, held, count = [], set(), 0
    for i, d in plan["directions"]:
        if d == n:
            part = source_rows(
                view[i][0], local["accounts"][i], policy, zone, now, allow_empty=True
            )
            rows.extend(part["rows"])
            held.update(part["held"])
            count += part["count"]
    # The signed helper must never see overlapping new rows from two accounts.
    # Prefer an existing owner for equal times so adding a source cannot churn it.
    ordered = sorted(
        rows,
        key=lambda r: (
            r["key"] not in prior,
            r["period"]["start"],
            -r["period"]["end"],
            r["key"],
        ),
    )
    packed = []
    for row in ordered:
        p = row["period"]
        gaps = list(
            g.missing(
                (p["start"], p["end"]),
                g.union((x["period"]["start"], x["period"]["end"]) for x in packed),
            )
        )
        if not gaps:
            held.add(row["key"])
        else:
            for part, (a, b) in enumerate(gaps):
                key = row["key"] if part == 0 else pin([row["key"], part])
                packed.append(
                    dict(
                        row,
                        key=key,
                        period={
                            "start": a,
                            "end": b,
                            "day": p["day"] and a == p["start"] and b == p["end"],
                        },
                    )
                )
    held.update(set(plan["kept"][n]).intersection(prior) - {r["key"] for r in packed})
    return packed, held, count


def cloud_on(journal):
    graph = journal["policy"].get("routing")
    return graph is None or len(graph["registered"]) in settings.destinations(graph)


def personal_preview(local, journal, view, zone, now, **extra):
    if not cloud_on(journal):
        return {"receipts": {}, "changes": [], "delayed": 0, "review": 0}
    return send_icloud(local, journal, view, zone, now, **extra)


def order_icloud(data):
    """Keep a destination occupied until its verified owner actually moves.

    The signed helper checks *every* proposed interval against the current
    calendar. It receives all receipts and an explicit hold on each dependent
    source. The full demand still goes through the batch and rolling limits.
    """
    receipts = data["receipts"]
    rows = data["rows"]
    wanted = {r["key"]: r["period"] for r in rows}
    live = {k: r for k, r in receipts.items() if r["period"]["end"] > data["now"]}
    moving = {k for k in live if k in wanted and live[k]["period"] != wanted[k]}
    if not moving:
        return {}, set()

    def overlaps(a, b):
        return a["start"] < b["end"] and b["start"] < a["end"]

    waiting = {}
    for k, period in wanted.items():
        blockers = {
            other
            for other in moving
            if k != other and overlaps(period, live[other]["period"])
        }
        if blockers:
            waiting[k] = blockers
    if not waiting:
        return {}, set()

    involved = set(waiting).union(*waiting.values())
    g.check(
        len(involved) <= 12
        and len(wanted) == len(rows)
        and not involved.intersection(data["held"])
        and len({r["uid"] for r in live.values()}) == len(live)
        and all(
            k not in receipts or (k in live and not live[k].get("missingSince"))
            for k in involved
        ),
        "check iCloud move identities",
    )
    # Never vacate an independent hold, rely on a retirement, or move via
    # temporary positions. Ambiguous final occupancy is not an ordering issue.
    for k in involved:
        g.check(
            all(k == j or not overlaps(wanted[k], p) for j, p in wanted.items())
            and all(
                j in moving or not overlaps(wanted[k], r["period"])
                for j, r in live.items()
            ),
            "check iCloud move coverage",
        )
    ready = involved - waiting.keys()
    done = ready.copy()
    later = {}
    while rest := involved - done:
        wave = sorted(k for k in rest if waiting[k] <= done)
        g.check(wave, "cyclic iCloud moves need review")
        for k in wave:
            later[k] = {
                "target": 3,
                "action": "move" if k in live else "create",
                "slot": k,
                "period": wanted[k],
                "previous": live[k]["uid"] if k in live else "",
            }
        done.update(wave)
    data["rows"] = [r for r in rows if r["key"] not in later]
    data["held"] = sorted(set(data["held"]).union(later))
    return later, ready


def send_icloud(
    local,
    journal,
    source,
    zone,
    now,
    *,
    linking=False,
    remember_destination=True,
    **extra,
):
    policy = journal["policy"]
    name = policy["destinationName"]
    if "accountLabel" in local:
        pair = local["accountLabel"]
        g.check(
            pair["original"] == name
            and local["device"] == local["home"]
            and local["access"] == "native"
            and (linking or local.get("destination")),
            "local account binding no longer matches",
        )
        name = pair["local"]
    if linking:
        g.check(
            "accountLabel" in local and not extra and not local.get("destination"),
            "account matching is read only",
        )
        expected = active_receipts(journal["personal"]["receipts"], now)
    data = cloud_input(local, journal, source, zone, now)
    data.update(
        device=local["device"],
        destination=local.get("destination"),
        zone=zone.key,
        now=now,
        destinationName=name,
        sourceName=policy["sourceName"],
        **journal["personal"],
        **extra,
    )
    later, ready = order_icloud(data) if local.get("destination") else ({}, set())
    if later and "intent" in extra:
        g.check(extra["intent"]["slot"] not in later, "iCloud interval still occupied")
    result = apple(local, data)
    if later and "intent" not in extra:
        # Only the signed preview can supply a dependency-free move. Predictions
        # are for the complete preview and limits, never for issuing an intent.
        moves = {c["slot"]: c for c in result["changes"] if c["action"] == "move"}
        rows = {r["key"]: r["period"] for r in data["rows"]}
        g.check(
            all(
                k in moves
                and moves[k]["period"] == rows[k]
                and moves[k]["previous"] == data["receipts"][k]["uid"]
                for k in ready
            )
            and not any(c["slot"] in later for c in result["changes"])
            and len(result["changes"]) + len(later) <= 12,
            "iCloud move not verified",
        )
        result["after_moves"] = sorted(later)
        result["changes"] = [*result["changes"], *later.values()]
    if not local.get("destination"):
        g.check(
            "intent" not in extra
            and len(result["destination"]) == 32
            and not result["changes"]
            and not result["delayed"],
            "cannot verify destination",
        )
        if linking:
            # The signed EventKit reader requires one unmodified target per
            # external UID before returning. Never persist a partial match.
            g.check(
                len(result["receipts"]) == len(expected)
                and expected == active_receipts(result["receipts"], now),
                "incomplete iCloud readback",
            )
            g.check(
                not result["review"] and not result["verified"],
                "review the destination",
            )
        local["destination"] = result["destination"]
        if not linking and remember_destination:
            g.atomic(ROOT / "local.json", local)
    g.check(
        result["destination"] == local["destination"], "destination identity changed"
    )
    return result


def cloud_plan(result):
    return {c["slot"]: c for c in result["changes"]}


def apple_work(local, journal, source, zone, now, bridge, result, *, expected=None):
    total = 0
    if not cloud_on(journal):
        return 0
    if expected is None:
        expected = cloud_plan(result)
    if result.get("after_moves"):
        # Confirm the opening move against the signed reader after preflight.
        # Every subsequent preview uses the preceding move's readback.
        result = send_icloud(local, journal, source, zone, now)
    while result["changes"]:
        change = result["changes"][0]
        g.check(
            len(result["changes"]) == len(expected)
            and cloud_plan(result) == expected
            and change["slot"] not in result.get("after_moves", ()),
            "iCloud plan changed before permit",
        )
        del expected[change["slot"]]
        if "routing" in journal["policy"]:
            change = dict(change, provider="icloud")
        g.check(total < 12 and change["target"] == 3, "personal limit")
        r = bridge.call("issue", intent=change)
        g.check(
            r["jobs"]["pending"] == change and r["status"]["role"] == "writer",
            "no calendar permit",
        )
        output = send_icloud(
            local, journal, source, zone, now, sequence=r["sequence"], intent=change
        )
        g.check(output["verified"], "unverified change")
        journal["personal"]["receipts"] = output["receipts"]
        bridge.call("confirm", journal=journal)
        total += 1
        result = send_icloud(local, journal, source, zone, now)
    g.check(not expected, "iCloud plan changed during verification")
    journal["personal"]["receipts"] = result["receipts"]
    journal["personal"]["lastCount"] = cloud_input(local, journal, source, zone, now)[
        "count"
    ]
    return total


def recover(local, bridge, services, journal, cfg, states, zone, now):
    state = bridge.state
    pending = state["jobs"]["pending"]
    if pending.get("provider") == "icloud" or (
        "routing" not in journal["policy"] and pending["target"] == 3
    ):
        g.check(
            cloud_on(journal) and pending["target"] == 3, "invalid cloud destination"
        )
        # A remote event with a matching time could be someone else's. Require
        # the issuing Mac's positive readback receipt and an independent scan.
        proof = mesh.load(ROOT / "eventkit-proof.json")
        g.check(
            proof["sequence"] == state["sequence"]
            and proof["intent"] == pending
            and proof["device"] == local["device"] == state["jobs"]["holder"],
            "unconfirmed iCloud change",
        )
        journal["personal"]["receipts"] = proof["receipts"]
        source = mesh.read_window(
            services, zone, now, selected=cfg["routing"]["enabled"]
        )
        again = send_icloud(local, journal, source, zone, now)
        g.check(
            not any(c["slot"] == pending["slot"] for c in again["changes"]),
            "iCloud readback changed",
        )
    else:
        resolve_google(pending, services, states, zone, journal)
    bridge.call("confirm", journal=journal)


def measure(report, apple_result):
    keys = (
        "missing",
        "new_duplicate_count",
        "owned_overlap_seconds",
        "return_copies",
        "owned",
    )
    return {
        "google": [
            {k: report[name][k] for k in keys} for name in report if name != "protected"
        ],
        "protected": report["protected"]["covered_once"],
        "personal": len(apple_result["receipts"]),
        "delayed": apple_result["delayed"],
        "review": apple_result["review"],
    }


def covered(report, ops, apple_result):
    return (
        not any(any(v) for v in ops.values())
        and all(
            not report[name]["missing"] and not report[name]["owned_overlap_seconds"]
            for name in report
            if name != "protected"
        )
        and (
            "protected" not in report
            or report["protected"].get("count", 0)
            == report["protected"].get("covered_once", 0)
        )
        and not apple_result["changes"]
        and not apple_result["delayed"]
    )


def ready(report, ops, apple_result):
    g.check(
        covered(report, ops, apple_result), "current coverage requires reconciliation"
    )


def return_home(bridge, snapshot, report, ops, personal):
    """The return tick can transfer the lease, never send calendar operations."""
    jobs = snapshot["jobs"]
    waiting = {"standby": True, "handbackDeferred": True, "writes": 0}
    if (
        not covered(report, ops, personal)
        or personal["review"]
        or any(state["absent"] for state in jobs["journal"]["google"])
    ):
        return waiting
    expected = {
        key: rec
        for key, rec in jobs["journal"]["personal"]["receipts"].items()
        if rec["period"]["end"] > snapshot["now"]
    }
    if cloud_on(jobs["journal"]) and (
        personal["receipts"] != expected
        or any(rec.get("missingSince") is not None for rec in expected.values())
    ):
        return waiting
    # Never rebase a successful comparison onto a newer lease. The Rust bridge
    # also fences the final write against races after this second observation.
    current = bridge.call("inspect")
    if (
        current["sequence"] != snapshot["sequence"]
        or current["jobs"] != jobs
        or not 0 <= current["now"] - snapshot["now"] < 240
        or current["now"] >= jobs["expires"]
    ):
        return waiting
    result = bridge.call("handback")
    returned = result["jobs"]
    g.check(
        result["status"]["role"] == "writer"
        and returned["holder"] == jobs["home"]
        and returned["generation"] == jobs["generation"] + 1
        and not returned["running"]
        and returned["pending"] is None
        and returned["journal"] == jobs["journal"],
        "unconfirmed automatic handback",
    )
    return {"standby": False, "handback": True, "writes": 0}


@contextmanager
def locked(paths):
    with ExitStack() as stack:
        for folder in paths:
            g.private(folder)
            fd = os.open(
                folder / "run.lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600
            )
            stream = stack.enter_context(os.fdopen(fd, "r+"))
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def solo_disabled():
    for suffix in LABELS:
        job = "org.Synthesis-Work.Calendar-Sync." + suffix
        result = subprocess.run(
            ["/bin/launchctl", "print", f"gui/{os.getuid()}/{job}"],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        g.check(
            result.returncode != 0
            and b"Could not find service" in result.stderr
            and not os.path.lexists(
                Path.home() / "Library/LaunchAgents" / (job + ".plist")
            ),
            "standalone timer can still start",
        )
    if (mesh.ROOT / "group.json").exists():
        g.check(
            mesh.load(mesh.ROOT / "group.json")["paused"], "local Google writer enabled"
        )
    if (PERSONAL / "ownership.json").exists():
        g.check(
            not mesh.load(PERSONAL / "ownership.json")["enabled"],
            "local personal writer enabled",
        )


# Only scheduled provider connection and the first calendar read run under
# this timer. Never interrupt lease changes, recovery or a provider write.
READ_SECONDS = 120


class _ReadExpired(BaseException):
    """Escape provider exception handlers without retrying an expired read."""


def read_before_sync(deadline, operation, *args, **kwargs):
    if deadline is None:
        return operation(*args, **kwargs)
    previous = signal.getsignal(signal.SIGALRM)
    g.check(
        previous == signal.SIG_DFL and signal.getitimer(signal.ITIMER_REAL) == (0, 0),
        "another timer is active",
    )
    expired = False
    message = "calendar connection or initial read timed out"

    def interrupt(_signum, _frame):
        nonlocal expired
        expired = True
        raise _ReadExpired

    remaining = deadline - time.monotonic()
    g.check(remaining > 0, message)
    signal.signal(signal.SIGALRM, interrupt)
    try:
        try:
            signal.setitimer(signal.ITIMER_REAL, remaining)
            value = operation(*args, **kwargs)
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
    except _ReadExpired:
        raise g.Halt(message) from None
    finally:
        signal.signal(signal.SIGALRM, previous)
    # An adapter can catch an interrupt or return after the computer slept.
    g.check(not expired and time.monotonic() < deadline, message)
    return value


def cycle(action, local, bridge):
    r = bridge.call("inspect")
    jobs = r["jobs"]
    now = r["now"]
    returning = False
    if action == "status":
        return {}
    if action == "pause":
        bridge.call("pause")
        return {}
    if jobs and "routing" in jobs["journal"]["policy"]:
        local = settings.binding(ROOT, local, jobs["journal"]["policy"])
    if action == "sync":
        if not jobs or not jobs["active"]:
            return {"observing": True}
        returning = (
            local.get("automaticHandback") is True
            and local["device"] == local["home"] == jobs["home"]
            and jobs["holder"] == jobs["origin"] != jobs["home"]
            and jobs["expires"] > now
            and not jobs["running"]
            and jobs["pending"] is None
            and bool(local.get("destination"))
        )
        if (
            not returning
            and jobs["expires"] > now
            and (
                jobs["holder"] != local["device"]
                or (jobs["running"] and not jobs["pending"])
            )
        ):
            return {
                "standby": jobs["holder"] != local["device"],
                "settling": bool(jobs["running"]),
            }
    staging = action in ("stage", "compare-source")
    if staging:
        g.check(
            local["device"] != local["home"] and not (jobs and jobs["active"]),
            "stage only from original writer",
        )
        zone = ZoneInfo(mesh.load(mesh.CONFIG)["zone"])
    else:
        g.check(jobs and jobs["home"] == local["home"], "different group")
        solo_disabled()
        journal = copy.deepcopy(jobs["journal"])
        cfg, states, zone = bind(journal, local)
    if "routing" in local:
        used = settings.used(local["routing"])
        connections = dict(
            local,
            accounts=[
                a if i in used else None for i, a in enumerate(local["accounts"])
            ],
        )
    else:
        connections = local
    deadline = time.monotonic() + READ_SECONDS if action == "sync" else None
    services = read_before_sync(deadline, connect, connections, zone)
    if not staging and jobs["pending"]:
        g.check(action == "sync", "unresolved provider request")
        recover(local, bridge, services, journal, cfg, states, zone, now)
        return {"recovered": True}
    selected = settings.used(local["routing"]) if "routing" in local else None
    view = read_before_sync(
        deadline, mesh.read_window, services, zone, now, selected=selected
    )
    if staging:
        journal = export_state(local, now, view[0][0])
        cfg, states, zone = bind(journal, local)
    safety = (jobs or {}).get("safety", {})
    cfg["review_generation"] = (
        (jobs or {}).get("generation") if (jobs or {}).get("expires", 0) > now else None
    )
    g.check(
        not guard.annotate(view, cfg, journal, safety, zone, now),
        "compare only: another service may be writing",
    )
    report, ops = inspect_google(view, journal, cfg, states, services, zone, now)
    linking = action == "bind-icloud"
    if linking:
        g.check(
            not jobs["active"]
            and not jobs["holder"]
            and not jobs["pending"]
            and not jobs["running"]
            and not jobs["verified"],
            "require an inactive unverified transfer",
        )
        local = dict(
            local,
            accountLabel=label_pair(local, journal, json.loads(sys.stdin.read(12288))),
        )
    personal = personal_preview(
        local,
        journal,
        view,
        zone,
        now,
        linking=linking,
        remember_destination=action not in ("compare", "compare-source"),
    )
    _, counts = guard.review_items(view, cfg, zone, now, guard.cloud_busy(personal))
    summary = dict(measure(report, personal), **counts)
    if returning:
        return dict(summary, **return_home(bridge, r, report, ops, personal))
    if action != "sync":
        ready(report, ops, personal)
        if linking:
            latest = bridge.call("inspect")
            g.check(
                latest["sequence"] == r["sequence"] and latest["jobs"] == jobs,
                "transfer changed during calendar match",
            )
            g.atomic(ROOT / "local.json", local)
        elif action == "stage":
            bridge.call("stage", home=local["home"], journal=journal)
        elif action == "verify":
            g.check(local["device"] == jobs["home"], "only Home can verify")
            bridge.call("verify")
        elif action == "activate":
            g.check(
                local["device"] == jobs["origin"]
                and pin(journal) == local.get("frozen"),
                "no verified stop of both standalone jobs",
            )
            bridge.call("activate")
        elif action == "handback":
            bridge.call("handback")
        return summary
    # All four providers succeeded before this contender may ask for the lease.
    batch = guard.mutations(ops, personal, states, now)
    expected_cloud = cloud_plan(personal)
    guard.preflight(jobs, batch, now)
    guard.protect_plan(view, cfg, zone, services, states, batch, now)
    r = bridge.call("begin")
    g.check(
        r["status"]["role"] == "writer" and r["jobs"]["running"],
        "not authorized to write",
    )
    writes = 0
    for i, work in ops.items():
        writes += google_work(i, services[i], zone, states, now, work, journal, bridge)
    transfer_back(journal, states)
    if writes:
        view = mesh.read_window(services, zone, now, selected=selected)
        g.check(
            not guard.annotate(view, cfg, journal, safety, zone, now),
            "compare only: new echo",
        )
        report, ops = inspect_google(view, journal, cfg, states, services, zone, now)
        personal = personal_preview(local, journal, view, zone, now)
    writes += apple_work(
        local, journal, view, zone, now, bridge, personal, expected=expected_cloud
    )
    if writes:
        personal = personal_preview(local, journal, view, zone, now)
    g.check(
        all(
            not report[k]["missing"]
            and (
                not report[k]["owned_overlap_seconds"]
                or report[k].get("awaiting_retirement")
            )
            for k in cfg["names"]
        )
        and report["protected"]["count"] == report["protected"]["covered_once"]
        and not personal["changes"],
        "check final coverage",
    )
    bridge.call("finish", journal=journal)
    _, counts = guard.review_items(view, cfg, zone, now, guard.cloud_busy(personal))
    return dict(measure(report, personal), writes=writes, **counts)


def connect(local, zone, *, interactive=False):
    accounts = local["accounts"]
    active = [a for a in accounts if a is not None]
    g.check(
        len(set(active)) == len(active) and all(settings.email_ok(a) for a in active),
        "require unique approved primary calendars",
    )
    if not active:
        return [None for _ in accounts]
    if local["access"] == "native":
        from paired_login import connect as authorize

        return [
            authorize(local, email, zone, interactive=interactive) if email else None
            for email in accounts
        ]
    g.check(local["access"] == "workspace" and not interactive, "wrong access mode")
    g.workspace()
    return [g.api(email, True, zone) if email else None for email in accounts]


def check_access(local, interactive):
    services = connect(local, ZoneInfo(local["zone"]), interactive=interactive)
    now = int(time.time())
    for service in filter(None, services):
        # Metadata checks during sign-in do not enumerate event bodies.
        service.events().list(
            calendarId="primary", timeMin=g.stamp(now), maxResults=1, fields="kind"
        ).execute()
        g.availability(service, now, now + 60)
    return {"primaries": sum(s is not None for s in services)}


def stagger_return(local):
    # Equal five-minute schedules can collide on every pass. After a missed
    # return, vary the next poll before reading any authority or provider data.
    # The previous report is only a timing hint, never a grant of authority.
    if local.get("automaticHandback") is not True or local["device"] != local["home"]:
        return
    path = ROOT / "status.json"
    if not path.exists():
        return
    last = mesh.load(path)
    if (
        last.get("role") == "standby"
        and last.get("primary") is False
        and not last.get("observing")
        and last.get("expires", 0) > time.time() + 120
    ):
        time.sleep(30 + secrets.randbelow(61))


def update_agenda(local, info):
    """User-file projection only. Never run in a pilot, a test profile or inside a lease."""
    if ROOT != BASE / "paired-live" or not (ROOT.parent / "state.sqlite").is_file():
        return
    try:
        g.check(
            BIN.resolve() == BIN and sha(BIN.read_bytes()) == local["bridgeHash"],
            "unverified helper",
        )
        operation = "paired-withdraw" if "error" in info else "paired-refresh"
        if info.get("pending") or info.get("settling"):
            operation = "paired-withdraw"
        subprocess.run(
            [str(BIN), "--json", "my-agenda", operation, "--audience", "export"],
            check=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=120,
        )
    except (g.Halt, ValueError, OSError, KeyError, subprocess.SubprocessError):
        # This must never convert an acknowledged provider operation into a retry.
        print("Agenda refresh needs attention", file=sys.stderr)


def last_scheduled_check():
    # This is a passive status read. Never advance a timestamp, acquire
    # the worker lock, or forward provider text from the scheduled result.
    try:
        row = mesh.load(ROOT / "status.json")
        now = int(time.time())
        g.check(
            row["mode"] == "sync" and type(row["at"]) is int and 0 < row["at"] <= now,
            "invalid check",
        )
        result = {"mode": "status", "at": row["at"], "age": now - row["at"]}
        if row.get("error") is not None:
            return dict(result, error="scheduled check failed")
        if result["age"] >= 900 or row.get("expires", now + 1) <= now:
            return dict(result, error="scheduled check overdue")
        if row.get("role") in ("writer", "standby", "viewer"):
            result["role"] = row["role"]
        for field in (
            "generation",
            "observing",
            "pending",
            "expires",
            "primary",
            "settling",
            "writes",
            "delayed",
            "review",
            "unresolved",
            "gap_minutes",
        ):
            if type(row.get(field)) in (int, bool):
                result[field] = row[field]
        if "role" not in result and not result.get("observing"):
            return dict(result, error="incomplete scheduled check")
        return result
    except (g.Halt, OSError, TypeError, ValueError, KeyError):
        return {"mode": "status", "error": "no verified scheduled check"}


def main():
    os.umask(0o077)
    logging.disable(logging.CRITICAL)
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "action",
        choices=(
            "access",
            "settings",
            "sign-in",
            "bind-icloud",
            "status",
            "stage",
            "compare-source",
            "verify",
            "activate",
            "sync",
            "handback",
            "pause",
            "compare",
            "switch",
        ),
    )
    action = parser.parse_args().action
    if action == "status":
        result = last_scheduled_check()
        print(json.dumps(result))
        return int("error" in result)
    # Settings previews do not hold the scheduled worker's lock during account
    # consent or provider reads. The coordinator compares the revision at apply.
    if action == "settings":
        try:
            local = mesh.load(ROOT / "local.json")
            request = json.loads(sys.stdin.buffer.read(131072))
            print(
                json.dumps(
                    settings.control(
                        sys.modules[__name__], local, Bridge(local), request
                    )
                )
            )
            return 0
        except Exception as exc:  # noqa: BLE001 - never expose provider output
            print(
                json.dumps(
                    {
                        "error": str(exc)
                        if isinstance(exc, g.Halt)
                        else "Settings check failed. Check accounts and try again."
                    }
                )
            )
            return 1
    # Diagnostic reads do not own the worker slot, even when a provider
    # stalls. Opt in by action so future mutation types stay serialized.
    observing = action in ("access", "compare", "compare-source")
    with nullcontext() if observing else locked([ROOT]):
        local = mesh.load(ROOT / "local.json")
        bridge = Bridge(local, scheduled=action == "sync")
        info = {"at": int(time.time()), "mode": action}
        if "outboundApproval" in local:
            info["thirdOutbound"] = True
        try:
            if action == "sync":
                stagger_return(local)
            if action in ("access", "sign-in"):
                current = bridge.call("inspect").get("jobs")
                if current and "routing" in current["journal"]["policy"]:
                    local = settings.binding(ROOT, local, current["journal"]["policy"])
                info.update(check_access(local, action == "sign-in"))
            elif observing:
                # Binding an unconfigured destination is an explicit setup
                # operation. A comparison may never change local settings.
                info.update(cycle(action, local, bridge))
                observed_sequence = bridge.state["sequence"]
                latest = bridge.call("inspect")
                g.check(
                    latest["sequence"] == observed_sequence,
                    "scheduled work advanced during comparison",
                )
            elif action in ("stage", "switch"):
                with locked([mesh.ROOT, PERSONAL]):
                    if action == "switch":
                        from paired_switch import switch

                        switch(local, bridge, export_state, connect, solo_disabled)
                    else:
                        info.update(cycle(action, local, bridge))
            else:
                info.update(cycle(action, local, bridge))
            if bridge.state:
                status = bridge.state["status"]
                jobs = bridge.state.get("jobs")
                if jobs and "routing" in jobs["journal"]["policy"]:
                    selected = settings.binding(ROOT, local, jobs["journal"]["policy"])
                    info["routing"] = settings.report(selected["routing"])
                    info.pop("thirdOutbound", None)
                elif jobs and jobs.get("journal") and action == "sync":
                    info["routing"] = settings.report(
                        settings.legacy(local, jobs["journal"]["policy"])
                    )
                info.update(
                    {
                        k: status[k]
                        for k in (
                            "generation",
                            "role",
                            "observing",
                            "pending",
                            "expires",
                        )
                    }
                )
                info["primary"] = status.get("holder") == local["home"]
        except Exception as exc:  # noqa: BLE001 - never persist raw provider errors
            info["error"] = str(exc) if isinstance(exc, g.Halt) else type(exc).__name__
        g.atomic(
            ROOT / ("status.json" if action == "sync" else "inspection.json"), info
        )
    if action == "sync":
        update_agenda(local, info)
    print(json.dumps(info))
    return int("error" in info)


if __name__ == "__main__":
    raise SystemExit(main())
