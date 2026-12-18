"""One local writer per Google destination. Expand only for a verified paired opt-in."""

import argparse
import fcntl
import hashlib
import json
import logging
import os
import secrets
import sys
import time
from collections import Counter
from datetime import datetime, timedelta
from zoneinfo import ZoneInfo

import google_direction as g

ROOT = g.BASE.parent / "google-group"
CONFIG = ROOT / "group.json"
BEFORE = ROOT / "before.json"
LABELS = ("personal", "work", "third")
SOURCES = {0: (1,), 1: (0,), 2: (0, 1)}
ACTIVE = {0: (), 1: (2,), 2: (2, 0, 1)}


def ledger(i):
    return ROOT / f"{LABELS[i]}.json"


def load(path):
    g.private(path)
    return json.loads(path.read_text())


def read_window(services, zone, now, *, selected=None):
    today = datetime.fromtimestamp(now, zone)
    start = int(today.replace(hour=0, minute=0, second=0, microsecond=0).timestamp())
    stop = int((today + timedelta(days=30)).timestamp())
    all_rows = [
        g.read_calendar(s, start, stop, zone)
        if selected is None or i in selected
        else ({}, [])
        for i, s in enumerate(services)
    ]
    if selected is None:
        # The original handover has an inventoried, nonempty pair.
        g.check(all(rows for rows, _ in all_rows[:2]), "empty primary")
    return all_rows


def token(config, index, eid):
    return g.digest(config["key"], "calendar", str(index), eid)


def originals(view, config, zone, now):
    out = []
    count = (
        len(config["emails"])
        if "routing" in config
        else (3 if config.get("thirdOutbound") is True else 2)
    )
    g.check(len(view) >= count, "missing source calendar")
    for i, (rows, _) in enumerate(view[:count]):
        out.append(
            [
                (a, b, token(config, i, eid))
                for eid, item in rows.items()
                if g.opaque(item) and not g.placeholder(item)
                for a, b in [g.period(item, zone)]
                if b > now
            ]
        )
    return out


def relevant(config, sources, i, now):
    # Owned blocks and legacy placeholders are excluded on all source calendars.
    if "routing" in config:
        routing = config["routing"]
        indexes = [j for j, d in routing["directions"] if d == i]
        protected = i in routing["protected"]
    else:
        expanded = config.get("thirdOutbound") is True
        indexes = (j for j in range(3) if j != i) if expanded else SOURCES[i]
        protected = i == 2 or expanded
    req = [row for j in indexes for row in sources[j]]
    # The exceptions are explicit owner reservations, independent of any
    # provider copies. Use the original key for existing third-calendar holds.
    if protected:
        for a, b, _ in config["protected"]:
            if b > now:
                req.append((a, b, token(config, i, "protected" + str(a))))
    # A deliberate deletion changes demand for only that occurrence on
    # that destination. It cannot free an independent overlapping commitment.
    for dst, slot, span in config.get("exceptions", []):
        if i == dst:
            identity = slot.split(".")[0]
            pieces = []
            for a, b, k in req:
                if k != identity or not (a <= span[0] < span[1] <= b):
                    pieces.append((a, b, k))
                    continue
                for number, (s, t) in enumerate(g.missing((a, b), [span])):
                    pieces.append(
                        (
                            s,
                            t,
                            k
                            if not number
                            else token(config, i, k + "/remaining/" + str(t)),
                        )
                    )
            req = pieces
    return req


def baseline(view, config, zone, now):
    return [
        {
            token(config, i, eid): [a, b, g.notion(item), g.opaque(item)]
            for eid, item in rows.items()
            for a, b in [g.period(item, zone)]
            if b > now
        }
        for i, (rows, _) in enumerate(view)
    ]


def recurring_overlaps(rows, original, index, config, zone, series):
    """Identify previously observed Notion series recurring beyond the snapshot."""
    if not series or "at" not in config:
        return {}
    cutoff = int(
        (datetime.fromtimestamp(config["at"], zone) + timedelta(days=30)).timestamp()
    )
    prior, later = {}, {}
    for eid, item in rows.items():
        parent = item.get("recurringEventId")
        if not parent or not g.notion(item) or not g.opaque(item):
            continue
        master = token(config, index, parent)
        saved = series.get(master)
        if not saved or not saved[2]:
            continue
        a, b = g.period(item, zone)
        if a >= cutoff:
            later.setdefault((a, b), set()).add(master)
        elif original.get(token(config, index, eid)) == [a, b, True, True]:
            prior.setdefault((a, b), set()).add(master)
    carried = {}
    for (a, b), parents in later.items():
        if len(parents) < 2:
            continue
        start = datetime.fromtimestamp(a, zone)
        end = datetime.fromtimestamp(b, zone)
        for (c, d), observed in prior.items():
            offset = start - datetime.fromtimestamp(c, zone)
            if (
                offset.total_seconds() > 0
                and not offset.seconds
                and offset.days % 7 == 0
                and end - datetime.fromtimestamp(d, zone) == offset
                and parents <= observed
            ):
                carried[(a, b)] = len(parents) - 1
                break
    return carried


def prior_occurrence(item, config, zone, index, series):
    """An unchanged instance of a series inventoried before the handover."""
    parent = item.get("recurringEventId")
    if not parent or not series or "at" not in config:
        return False
    saved = series.get(token(config, index, parent))
    if not saved or not saved[2] or not item.get("originalStartTime"):
        return False
    start, end = g.period(item, zone)
    cutoff = (
        datetime.fromtimestamp(config["at"], zone) + timedelta(days=30)
    ).timestamp()
    if start < cutoff or start != g.instant(item["originalStartTime"], zone):
        return False
    saved_start, saved_end = g.period({"start": saved[0], "end": saved[1]}, zone)
    return end - start == saved_end - saved_start and all(
        item.get(field)
        and datetime.fromisoformat(item[field]).timestamp() < config["at"]
        for field in ("created", "updated")
    )


def return_copies(rows, config, zone, now, original, states, index, series=None):
    """Flag new Notion copies of holds on another calendar, even past the old cutoff."""
    imported = {
        tuple(receipt["span"])
        for j, state in enumerate(states)
        if j != index
        for receipt in state["owned"].values()
        if receipt["span"][1] > now
    }
    return {
        eid: item
        for eid, item in rows.items()
        if g.notion(item)
        and g.opaque(item)
        and g.period(item, zone) in imported
        and token(config, index, eid) not in original
        and not prior_occurrence(item, config, zone, index, series)
    }


def audit(view, config, zone, now, before, states, *, saved=None):
    sources = originals(view, config, zone, now)
    current = baseline(view, config, zone, now)
    stop = int((datetime.fromtimestamp(now, zone) + timedelta(days=30)).timestamp())
    out = {}
    if saved is None:
        schedule = ROOT / "prior-series.json"
        saved = load(schedule) if schedule.exists() else [{}, {}, {}]
    names = config.get("names", LABELS)
    enabled = config.get("used", range(len(view)))
    for i, (rows, busy) in enumerate(view):
        if i not in enabled:
            out[names[i]] = dict.fromkeys(
                (
                    "owned",
                    "missing",
                    "new_duplicate_count",
                    "return_copies",
                    "owned_overlap_seconds",
                ),
                0,
            )
            continue
        state = states[i]
        g.check(
            state["destination"] == config["emails"][i]
            and state["key"] == token(config, i, "writer"),
            "wrong ownership file",
        )
        existing = current[i]
        orig = before[i]
        req = relevant(config, sources, i, now)
        # Google clips free/busy to the request, while events retain their full
        # length. Compare the same interval. Preserve exact endpoints for writes.
        gaps = g.plan([(max(a, now), min(b, stop), key) for a, b, key in req], busy)
        original_busy = g.union(
            (max(a, now), min(b, stop))
            for a, b, _, op in orig.values()
            if b > now and op
        )
        lost = [s for span in original_busy for s in g.missing(span, busy)]

        def duplicates(mapping):
            c = Counter((a, b) for a, b, _, op in mapping.values() if op and b > now)
            return {p: n - 1 for p, n in c.items() if n > 1}

        old, new = duplicates(orig), duplicates(existing)
        repeats = recurring_overlaps(rows, orig, i, config, zone, saved[i])
        for span, count in repeats.items():
            old[span] = max(old.get(span, 0), count)
        extra = sum(max(n - old.get(p, 0), 0) for p, n in new.items())
        frozen = config.get("frozen", {}).get(i, set())
        ids = {
            rec["id"]
            for k, rec in state["owned"].items()
            if k not in frozen and rec["span"][1] > now
        }
        nonowned = g.union(
            g.period(x, zone)
            for eid, x in rows.items()
            if eid not in ids and g.opaque(x)
        )
        owned = []
        for slot, rec in state["owned"].items():
            a, b = rec["span"]
            if slot in frozen or b <= now:
                continue
            x = rows.get(rec["id"])
            g.check(x is not None, "missing owned event")
            g.verify(x, rec, config["emails"][i], zone)
            owned.append((a, b))
        merged = g.union(owned)
        collisions = sum(b - a for a, b in owned) - sum(
            y - x for s in merged for x, y in g.missing(s, nonowned)
        )
        out[names[i]] = {
            "originals": len(sources[i]) if i < len(sources) else 0,
            "missing": len(gaps),
            "minutes": sum(b - a for a, b in gaps.values()) // 60,
            "legacy": sum(v[2] for v in existing.values()),
            "lost_minutes": sum(b - a for a, b in lost) // 60,
            "new_duplicate_count": extra,
            "return_copies": len(
                return_copies(rows, config, zone, now, orig, states, i, saved[i])
            ),
            "recurring_overlaps_outside_snapshot": sum(repeats.values()),
            "owned_overlap_seconds": collisions,
            "owned": len(owned),
            "prior_removed": sum(
                k not in existing and v[1] > now for k, v in orig.items()
            ),
            "new_legacy": sum(
                k not in orig
                and v[2]
                and v[0]
                < int(
                    (
                        datetime.fromtimestamp(config.get("at", now), zone)
                        + timedelta(days=30)
                    ).timestamp()
                )
                for k, v in existing.items()
            ),
            "originals_lost": sum(
                k not in existing and not v[2] and v[1] > now for k, v in orig.items()
            ),
        }
    held = [(a, b, key) for a, b, key in config["protected"] if b > now]
    if "routing" in config:
        targets = config["routing"]["protected"]

        def hits(i, a, b):
            intervals = [
                (x, y) for x, y, _, op in current[i].values() if op and x < b and a < y
            ]
            return (
                not list(g.missing((a, b), g.union(intervals)))
                and sum(min(b, y) - max(x, a) for x, y in intervals) == b - a
            )

        out["protected"] = {
            "count": len(held) if targets else 0,
            "covered_once": sum(all(hits(i, a, b) for i in targets) for a, b, _ in held)
            if targets
            else 0,
            "ambiguous": any(
                sum(
                    min(b, y) - max(x, a)
                    for x, y, _, op in current[i].values()
                    if op and x < b and a < y
                )
                > b - a
                for i in targets
                for a, b, _ in held
            ),
        }
        return out
    out["protected"] = {
        "count": len(held),
        "same_ids": sum(
            current[2].get(key) == [a, b, True, True] for a, b, key in held
        ),
        "covered_once": sum(
            sum(x <= a and b <= y and op for x, y, _, op in current[2].values()) == 1
            for a, b, _ in held
        ),
    }
    return out


def review_copy(config, view, services, zone, digest):
    """Verify a copy seen between the initial snapshot and the first switch."""
    stage = load(ROOT / "stage-1.json")
    for i, (rows, _) in enumerate(view[:2]):
        for eid, item in rows.items():
            if not g.notion(item) or not g.opaque(item):
                continue
            a, b = g.period(item, zone)
            if hashlib.sha256(f"{eid}|{a}|{b}".encode()).hexdigest() != digest:
                continue
            # This is an observation of a pre-cutover copy, never ownership.
            stamp = (
                services[i]
                .events()
                .get(
                    calendarId="primary", eventId=eid, fields="id,etag,created,updated"
                )
                .execute()
            )
            g.check(
                stage["review"][LABELS[i]]["new_legacy"] > 0
                and stamp["id"] == eid
                and stamp["etag"] == item["etag"]
                and all(
                    datetime.fromisoformat(stamp[k]).timestamp() < stage["at"]
                    for k in ("created", "updated")
                )
                and any(
                    g.opaque(x) and not g.placeholder(x) and g.period(x, zone) == (a, b)
                    for x in view[1 - i][0].values()
                ),
                "copy must predate the transfer and match an original",
            )
            return [i, token(config, i, eid), a, b]
    raise g.Halt("reviewed copy not found")


def fit_window(desired, owned, dest, stop):
    # A final all-day occurrence can extend beyond the last event-list page.
    # Check only availability for its tail. Never start a block outside the
    # observed window. The next rolling scan will see any later gaps.
    fitted = {}
    for slot, (a, b) in desired.items():
        if a >= stop:
            continue
        if b > stop:
            g.check(b - stop <= 14 * 86400, "long event requires review")
            lo = stop
            previous = owned.get(slot)
            if previous and previous["span"][0] <= stop:
                lo = max(lo, previous["span"][1])
            if lo < b:
                tail = g.availability(dest, lo, b)
                if tail:
                    b = min(b, tail[0][0])
        if a < b:
            fitted[slot] = (a, b)
    return fitted


def remaining_slots(desired, owned, retained, now):
    """Match the unelapsed portions before assigning any split number.

    The same long event can be split seven ways in the morning and six
    ways at noon. A piece number is never authority to move a past event.
    """
    active = {
        key: tuple(rec["span"])
        for key, rec in owned.items()
        if key not in retained and rec["span"][1] > now
    }
    by_time = {}
    for key, (start, end) in active.items():
        span = max(start, now), end
        g.check(span not in by_time, "ambiguous owned intervals")
        by_time[span] = key
    result = {}
    unmatched = {}
    for key, (start, end) in desired.items():
        if end <= now:
            continue
        span = max(now, start), end
        match = by_time.get(span)
        if match is not None:
            result[match] = active[match]
        else:
            unmatched[key] = span
    # Keep future identities stable even if an earlier piece disappeared
    # outside the scan. Preserve the recorded beginning of a running hold.
    reserved = set(owned) | set(desired)
    for key, (start, end) in unmatched.items():
        base = key.split(".")[0]
        if start == now:
            running = [
                k
                for k, (a, b) in active.items()
                if a <= now < b and k not in result and k.split(".")[0] == base
            ]
            g.check(len(running) <= 1, "ambiguous in-progress hold")
            if running:
                key = running[0]
                start = active[key][0]
        if key in result or (
            key in owned and (key not in active or active[key][0] < now < start)
        ):
            number = 0
            while f"{base}.{number}" in reserved:
                number += 1
            key = f"{base}.{number}"
            reserved.add(key)
        result[key] = (start, end)
    return result


def changes(i, view, sources, state, config, zone, now, dest):
    rows, _ = view[i]
    owned = state["owned"]
    frozen = config.get("frozen", {}).get(i, set())
    duplicate = config.get("duplicates", {}).get(i, {})
    # Leave both copies in place unless the owner approved the exact pair.
    reserved = set(duplicate) | {keep for keep, _ in duplicate.values()}
    verified = set()
    for slot, rec in owned.items():
        if rec["span"][1] <= now:
            continue
        item = rows.get(rec["id"])
        g.check(item is not None, "missing saved item")
        if slot not in frozen:
            g.verify(item, rec, state["destination"], zone)
        verified.add(rec["id"])
    others = []
    for eid, item in rows.items():
        if eid in verified or not g.opaque(item):
            continue
        span = g.period(item, zone)
        if span[1] <= now:
            continue
        g.check(
            g.TAG not in item.get("extendedProperties", {}).get("private", {}),
            "foreign Synthesis item",
        )
        others.append(span)
    desired = g.plan(relevant(config, sources, i, now), others)
    # A removed connection freezes its surviving blocks. Count them as
    # occupied time unless their exact source slot has become active again.
    retained = set(frozen) | reserved
    if "routing" in config:
        kept = set(config["routing"]["kept"][i])
        retained |= {
            k
            for k, r in owned.items()
            if k not in desired
            and r["span"][1] > now
            and hashlib.sha256(k.encode()).hexdigest() in kept
        }
        retained.update(
            k for k in owned if k.split(".")[0] in config.get("uncertain_sources", ())
        )
        if retained:
            others.extend(tuple(owned[k]["span"]) for k in retained - frozen)
            others.extend(
                g.period(rows[owned[k]["id"]], zone)
                for k in frozen
                if g.opaque(rows[owned[k]["id"]])
            )
            desired = g.plan(relevant(config, sources, i, now), others)
    desired = remaining_slots(desired, owned, retained, now)
    if "routing" in config:
        # Two sources may be responsible for the same interval at different
        # times. Keep the verified existing block instead of overlapping it
        # for the entire retirement grace period.
        existing = {
            tuple(r["span"]): k
            for k, r in owned.items()
            if k not in desired and k not in retained and r["span"][1] > now
        }
        for slot, span in list(desired.items()):
            alias = existing.get(tuple(span))
            if alias is None and slot not in owned:
                # If a covering original was cancelled, shrink its verified
                # hold to the remaining commitment without a delete/create gap.
                matches = [
                    k
                    for (a, b), k in existing.items()
                    if a <= span[0] and span[1] <= b and k not in desired
                ]
                if len(matches) == 1:
                    alias = matches[0]
            if alias is not None and slot not in owned:
                desired[alias] = desired.pop(slot)
    stop = int((datetime.fromtimestamp(now, zone) + timedelta(days=30)).timestamp())
    desired = fit_window(desired, owned, dest, stop)
    creates, moves = [], []
    removals = [k for k, (_, approved) in duplicate.items() if approved]
    for slot, pair in sorted(desired.items(), key=lambda kv: kv[1]):
        if slot not in owned:
            creates.append((slot, pair))
        elif list(pair) != owned[slot]["span"]:
            moves.append((slot, pair))
    for slot, rec in owned.items():
        if slot not in desired and slot not in retained and rec["span"][0] > now:
            removals.append(slot)
    if "routing" in config:
        # Never send mutations that overlap another still-existing receipt,
        # including one awaiting a second observation before retirement.
        def safe(item):
            slot, (a, b) = item
            return all(
                k == slot or k in frozen or r["span"][1] <= a or r["span"][0] >= b
                for k, r in owned.items()
            )

        if any(not safe(item) for item in moves):
            raise g.Halt("overlapping move requires review")
        creates = [item for item in creates if safe(item)]
    return creates, moves, removals


def prepare(args, now):
    emails = (args.personal, args.work, args.third)
    g.check(
        all(emails) and len({v.casefold() for v in emails}) == 3,
        "three distinct primaries required",
    )
    g.check(
        not CONFIG.exists()
        and not BEFORE.exists()
        and not any(ledger(i).exists() for i in range(3)),
        "group already exists",
    )
    zone = ZoneInfo(args.zone)
    config = {
        "emails": list(emails),
        "key": secrets.token_hex(32),
        "stage": 0,
        "zone": zone.key,
        "protected": [],
        "at": now,
        "paused": False,
    }
    services = [g.api(email, True, zone) for email in emails]
    view = read_window(services, zone, now)
    before = baseline(view, config, zone, now)
    for day in sorted(set(args.protect or [])):
        a = int(
            datetime.strptime(day, "%Y-%m-%dT%H:%M").replace(tzinfo=zone).timestamp()
        )
        b = a + args.duration * 60
        hits = [key for key, v in before[2].items() if v == [a, b, True, True]]
        g.check(len(hits) == 1 and a > now, "protected block changed")
        config["protected"].append([a, b, hits[0]])
    g.check(
        args.protect and len(config["protected"]) == len(args.protect),
        "protection list incomplete",
    )
    states = [
        {
            "key": token(config, i, "writer"),
            "destination": email,
            "generation": {},
            "absent": {},
            "owned": {},
            "pending": None,
        }
        for i, email in enumerate(emails)
    ]
    review = audit(view, config, zone, now, before, states)
    g.check(
        review["protected"]["covered_once"] == len(args.protect), "protection check"
    )
    config["approval"] = g.digest(
        config["key"], "prepare", json.dumps(before, sort_keys=True)
    )
    # Save complete future series definitions as hashed identities and scheduling
    # fields only. This includes recurring series continuing beyond the live window.
    series = []
    for i, service in enumerate(services):
        page, found = None, {}
        while True:
            batch = (
                service.events()
                .list(
                    calendarId="primary",
                    timeMin=g.stamp(now),
                    singleEvents=False,
                    showDeleted=False,
                    maxResults=1500,
                    pageToken=page,
                    fields="nextPageToken,items(id,description,start,end,recurrence,recurringEventId,originalStartTime,status)",
                )
                .execute()
            )
            for row in batch["items"]:
                if g.notion(row):
                    found[token(config, i, row["id"])] = [
                        row.get(k)
                        for k in ("start", "end", "recurrence", "originalStartTime")
                    ]
            page = batch.get("nextPageToken")
            if not page:
                break
        series.append(found)
    g.atomic(ROOT / "prior-series.json", series)
    g.atomic(BEFORE, before)
    for i, state in enumerate(states):
        g.atomic(ledger(i), state)
    g.atomic(CONFIG, config)
    return {
        "stage": 0,
        "review": review,
        "series": [len(v) for v in series],
        "approval": config["approval"],
    }


def settle(state, dest, zone, path):
    if state.get("pending"):
        g.finish_pending(state, dest, zone, path)
    staged = state.get("batch")
    if not staged:
        return
    lo = min(v["span"][0] for v in staged.values())
    hi = max(v["span"][1] for v in staged.values())
    actual = g.events(dest, lo, hi)
    for slot, rec in staged.items():
        row = actual.get(rec["id"]) or g.fetch(dest, rec["id"])
        g.check(row is not None, "unconfirmed batch, stopped before retry")
        rec["etag"] = g.verify(row, rec, state["destination"], zone)
        state["owned"][slot] = rec
    state.pop("batch")
    g.atomic(path, state)


def fill(dest, state, zone, path, creates):
    if len(creates) < 4:
        for slot, span in creates:
            g.change(state, dest, zone, "create", slot, span, ledger=path)
        return
    # Bounded, disjoint inserts. Journal every planned Google ID before dispatch.
    for offset in range(0, len(creates), 20):
        chunk = creates[offset : offset + 20]
        lo = min(a for _, (a, b) in chunk)
        hi = max(b for _, (a, b) in chunk)
        _, busy = g.read_calendar(dest, lo, hi, zone)
        pending = {}
        request = dest.new_batch_http_request()
        for slot, span in chunk:
            g.check(
                list(g.missing(span, busy)) == [span] and slot not in state["owned"],
                "new coverage before insert",
            )
            busy = g.union([*busy, span])
            gen = str(state["generation"].get(slot, 0))
            rec = {
                "id": "5c5" + g.digest(state["key"], "id", slot, gen),
                "tag": g.bound_tag(
                    state["key"],
                    state["destination"],
                    "5c5" + g.digest(state["key"], "id", slot, gen),
                    slot,
                    gen,
                    span,
                ),
                "span": list(span),
            }
            pending[slot] = rec
            request.add(
                dest.events().insert(
                    calendarId="primary", body=g.body(rec), sendUpdates="none"
                )
            )
        state["batch"] = pending
        g.atomic(path, state)
        request.execute()
        settle(state, dest, zone, path)


def apply(i, dest, ops, state, zone, now, transfer):
    creates, moves, retires = ops
    path = ledger(i)
    if transfer:
        g.check(
            not moves and not retires and len(creates) <= 500,
            "first transfer has changed",
        )
    else:
        g.check(
            len(creates) + len(moves) + len(retires) <= 30,
            "large change requires review",
        )
    state["absent"] = {k: state["absent"].get(k, now) for k in retires}
    g.atomic(path, state)
    for slot in retires:
        if now - state["absent"][slot] >= 600:
            g.change(state, dest, zone, "retire", slot, ledger=path)
    for slot, pair in moves:
        g.change(state, dest, zone, "move", slot, pair, ledger=path)
    fill(dest, state, zone, path, creates)


def run(args, now):
    if args.action == "prepare":
        g.workspace()
        return prepare(args, now)
    config = load(CONFIG)
    phase = config["stage"]
    if args.action == "pause":
        config["paused"] = True
        g.atomic(CONFIG, config)
        return {"stage": phase, "paused": True}
    transfer = args.action in ("third", "pair")
    active = phase
    if transfer:
        active = {"third": 1, "pair": 2}[args.action]
        g.check(
            active == phase + 1 and args.approve == config["approval"],
            "wrong transition",
        )
    write = transfer or args.action == "sync"
    if write:
        g.check(not config["paused"], "paused")
    if args.action == "sync" and phase == 0:
        return {"stage": 0, "waiting": True}
    g.workspace()
    zone = ZoneInfo(config["zone"])
    states = [load(ledger(i)) for i in range(3)]
    before = load(BEFORE)
    services = [
        g.api(email, write and i in ACTIVE[active], zone)
        for i, email in enumerate(config["emails"])
    ]
    covered_only = getattr(args, "require_covered", False)
    if covered_only:
        g.check(args.action == "pair", "covered activation is for the pair only")
        g.check(
            all(not s.get("batch") and not s.get("pending") for s in states),
            "unsettled change before activation",
        )
    if write:
        for i in ACTIVE[active]:
            settle(states[i], services[i], zone, ledger(i))
    view = read_window(services, zone, now)
    prior = getattr(args, "prior_copy", None)
    if prior:
        g.check(args.action == "pair", "pre-cutover review only during handover")
        config["reviewed_copy"] = review_copy(config, view, services, zone, prior)
    if "reviewed_copy" in config:
        i, key, a, b = config["reviewed_copy"]
        g.check(key not in before[i], "already present in original snapshot")
        # Keep the original snapshot immutable. Never exempt a changed interval.
        if baseline(view, config, zone, now)[i].get(key) == [a, b, True, True]:
            before[i][key] = [a, b, True, True]
    report = audit(view, config, zone, now, before, states)
    if not write:
        return {
            "stage": phase,
            "review": report,
            "paused": config["paused"],
            "approval": config.get("approval"),
        }
    if active == 2:
        g.check(
            not any(report[name]["return_copies"] for name in LABELS),
            "unexpected copy: another calendar copied a managed hold",
        )
    if transfer:
        for label in LABELS:
            g.check(
                report[label]["originals_lost"] == 0,
                "an original disappeared during transfer",
            )
        if active == 1:
            g.check(
                not any(report[k]["prior_removed"] for k in LABELS[:2]),
                "unexpected change outside stage one",
            )
        for i in ACTIVE[active]:
            row = report[LABELS[i]]
            g.check(
                not row["new_legacy"] and not row["new_duplicate_count"],
                "unexpected copy before transfer",
            )
    sources = originals(view, config, zone, now)
    operations = {
        i: changes(i, view, sources, states[i], config, zone, now, services[i])
        for i in ACTIVE[active]
    }
    updates = {LABELS[i]: [len(v) for v in ops] for i, ops in operations.items()}
    if covered_only:
        g.check(not any(any(v) for v in updates.values()), "coverage changed")
    for i, ops in operations.items():
        apply(
            i,
            services[i],
            ops,
            states[i],
            zone,
            now,
            transfer and i not in ACTIVE[phase],
        )
    if transfer or any(any(v) for v in updates.values()):
        view = read_window(services, zone, now)
        report = audit(view, config, zone, now, before, states)
        if active == 2:
            g.check(
                not any(report[name]["return_copies"] for name in LABELS),
                "unexpected copy: another calendar copied a managed hold",
            )
    for i in ACTIVE[active]:
        row = report[LABELS[i]]
        g.check(
            not row["missing"] and not row["owned_overlap_seconds"],
            "verify current coverage",
        )
        if transfer:
            g.check(
                not row["new_duplicate_count"]
                and not row["lost_minutes"]
                and not row["new_legacy"],
                "transfer readback needs review",
            )
    held = report["protected"]
    g.check(held["covered_once"] == held["count"], "protected time needs review")
    if transfer:
        config["stage"] = active
        config["approval"] = (
            g.digest(config["key"], "next", config["approval"]) if active == 1 else None
        )
        g.atomic(
            ROOT / f"stage-{active}.json",
            {"at": now, "review": report, "changes": updates},
        )
        g.atomic(CONFIG, config)
    return {
        "stage": active,
        "review": report,
        "changes": updates,
        "approval": config.get("approval") if transfer else None,
    }


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "action", choices=["prepare", "audit", "third", "pair", "sync", "pause"]
    )
    for arg in LABELS:
        p.add_argument("--" + arg)
    p.add_argument(
        "--zone", default=g.default_zone(), required=g.default_zone() is None
    )
    p.add_argument("--protect", nargs="+")
    p.add_argument("--duration", type=int, default=30)
    p.add_argument("--approve")
    p.add_argument("--prior-copy")
    p.add_argument("--require-covered", action="store_true")
    args = p.parse_args()
    os.umask(0o077)
    logging.disable(logging.CRITICAL)
    if args.action == "prepare":
        ROOT.mkdir(exist_ok=True, mode=0o700)
    g.private(ROOT)
    with (ROOT / "run.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        now = int(time.time())
        try:
            result = run(args, now)
        except Exception as exc:  # noqa: BLE001 - redact provider errors
            result = {
                "error": str(exc) if isinstance(exc, g.Halt) else type(exc).__name__,
                "http": getattr(exc, "status_code", None),
            }
        result.update(at=now, mode=args.action)
        g.atomic(
            ROOT / ("status.json" if args.action == "sync" else "last-review.json"),
            result,
        )
        print(json.dumps(result, sort_keys=True))
        return int("error" in result)


if __name__ == "__main__":
    sys.exit(main())
