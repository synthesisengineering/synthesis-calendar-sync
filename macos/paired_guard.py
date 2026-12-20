"""Gate the scheduled pair and build the owner's view from provider evidence.

No titles or account names are sent to the shared authority. A reviewer can
identify a human hold, never promote an automation marker into an original.
"""

import copy
import hashlib
import hmac
import json
import re
from collections import Counter, defaultdict
from datetime import date, datetime, timedelta
from html.parser import HTMLParser
from urllib.parse import urlsplit

import google_direction as g
import google_mesh as mesh


def key_for(cfg, i, row, zone):
    return g.digest(
        cfg["key"],
        "review-v1",
        cfg["emails"][i],
        row["id"],
        row.get("etag") or "unversioned",
        *map(str, g.period(row, zone)),
        str(row.get("originalStartTime", {})),
    )


def annotate(view, cfg, journal, safety, zone, now):
    choices = safety.get("choices", {})
    cfg["exceptions"] = list(safety.get("exceptions", {}).values())
    conflicts = 0
    cfg["uncertain_sources"] = set()
    for i, (rows, _) in enumerate(view):
        before = journal["policy"]["before"][i]
        series = journal["policy"]["series"][i]
        for eid, row in rows.items():
            row.pop("_decision", None)
            if not g.opaque(row) or g.period(row, zone)[1] <= now:
                continue
            kind = g.provenance(row)
            if kind in ("notion", "foreign"):
                key = mesh.token(cfg, i, eid)
                # Use the same single, owner-reviewed exception as inspect_google.
                # It stays a copy. Another ID, calendar or interval must still stop writes.
                if kind == "notion" and cfg.get("reviewed_copy") == [
                    i,
                    key,
                    *g.period(row, zone),
                ]:
                    continue
                prior = before.get(key)
                if not (
                    prior
                    and prior[:2] == list(g.period(row, zone))
                    and (kind != "notion" or prior[2])
                ) and not (
                    kind == "notion"
                    and mesh.prior_occurrence(row, cfg, zone, i, series)
                ):
                    conflicts += 1
            if kind == "review":
                answer = choices.get(key_for(cfg, i, row, zone))
                if answer in ("original", "copy", "local"):
                    row["_decision"] = answer
                else:
                    cfg["uncertain_sources"].add(mesh.token(cfg, i, eid))
    managed_reviews(view, cfg, journal, choices, zone, now)
    return conflicts


def managed_reviews(view, cfg, journal, choices, zone, now):
    """Use the journal as evidence, never as permission to overwrite a change.

    Keep the receipt even after a human edit. Frozen slots remain reserved so
    a later replacement gets a different identity. The shared Review register
    carries only domain-separated, keyed decisions, never calendar content.
    """
    cfg["managed_cases"] = {}
    cfg["frozen"] = defaultdict(set)
    cfg["duplicates"] = defaultdict(dict)
    for i, state in enumerate(journal.get("google", [])):
        if i not in cfg["used"]:
            continue
        _managed_destination(view, cfg, i, state, choices, zone, now)


def _managed_destination(view, cfg, i, state, choices, zone, now):
    account = cfg["emails"][i]
    rows, busy = view[i]
    owned = state["owned"]
    by_span = defaultdict(list)
    writer = mesh.token(cfg, i, "writer")
    sources = {
        mesh.token(cfg, src, eid): (cfg["emails"][src], event)
        for src, dst in cfg["routing"]["directions"]
        if dst == i
        for eid, event in view[src][0].items()
        if g.opaque(event) and g.provenance(event) == "original"
    }

    def identify(slot, record):
        match = sources.get(slot.split(".")[0])
        if match:
            start, end = g.period(match[1], zone)
            left, right = record["span"]
            if start <= left < right <= end and match[1].get("etag"):
                return match
        return None, {}

    def add(kind, slot, survivor=None, eligible=False):
        record = owned[slot]
        entry = rows[record["id"]]
        left, right = record["span"]
        address, event = identify(slot, record)
        other_address, other = (
            identify(survivor, owned[survivor]) if survivor else (None, {})
        )
        current = g.period(entry, zone)
        gap = list(g.missing((max(left, now), right), g.union(busy)))
        dest = impact(account, gap)
        # The receipt, current revision and active source must all remain
        # identical. A newly discovered match never inherits an old answer.
        basis = [
            kind,
            account,
            cfg["routing"],
            slot,
            record,
            entry.get("etag"),
            current,
            event.get("etag"),
            address,
            survivor,
            owned.get(survivor),
            other.get("etag"),
            other_address,
        ]
        if survivor:
            basis.append(cfg.get("review_generation"))
        else:
            # Issued replacement coverage may appear on the next read. A
            # change to any *other* occupant invalidates the decision.
            siblings = {
                rec["id"]
                for k, rec in owned.items()
                if k != slot and k.split(".")[0] == slot.split(".")[0]
            }
            basis.append(
                sorted(
                    (eid, row.get("etag"), g.period(row, zone), g.opaque(row))
                    for eid, row in rows.items()
                    if eid not in siblings
                    and g.period(row, zone)[0] < right
                    and left < g.period(row, zone)[1]
                )
            )
        key = g.marker_mac(
            cfg["key"], "managed-review-v1", json.dumps(basis, sort_keys=True)
        )
        decision = {
            "local": "independent",
            "original": "replace",
            "copy": "retire",
        }.get(choices.get(key))
        available = ["independent"]
        if survivor:
            if eligible and address and other_address and left > now:
                available.append("retire")
        elif eligible and address and gap and left > now:
            available.append("replace")
        if decision:
            available.append("undo")
        data = {
            "id": key_for(cfg, i, entry, zone),
            "kind": kind,
            "calendar": account,
            "title": "Two matching Busy blocks" if survivor else "Changed Busy block",
            "start": g.stamp(left),
            "end": g.stamp(right),
            "current_start": g.stamp(current[0]),
            "current_end": g.stamp(current[1]),
            "changed": entry.get("updated"),
            "creator": (entry.get("creator") or {}).get("email"),
            "organizer": (entry.get("organizer") or {}).get("email"),
            "source_title": event.get("summary"),
            "source_calendar": address,
            "decision": decision,
            "incomplete": not entry.get("etag") or not record.get("etag"),
            "destinations": [dest],
            "gaps": [dest] if gap else [],
            "gap_minutes": minutes(gap),
            "unique_minutes": minutes(gap),
            "case": key,
            "allowed": available,
            "reason": "Both records occupy the same interval."
            if survivor
            else "This entry differs from its saved revision. Its current version will stay untouched.",
        }
        if survivor:
            data.update(
                survivor_calendar=other_address,
                survivor_title=other.get("summary"),
                survivor=owned[survivor]["id"][-8:],
                candidate=record["id"][-8:],
                removal_verified="retire" in available,
                verify=[
                    g.marker_mac(
                        cfg["key"],
                        "survivor",
                        str(i),
                        survivor,
                        owned[survivor]["id"],
                        owned[survivor].get("etag") or "unversioned",
                    ),
                    g.marker_mac(
                        cfg["key"],
                        "retired",
                        str(i),
                        slot,
                        str(state["generation"].get(slot, 0) + 1),
                    ),
                ],
            )
            cfg["duplicates"][i][slot] = (
                survivor,
                decision == "retire" and "retire" in available,
            )
        else:
            cfg["frozen"][i].add(slot)
            # No additional demand from this source until the owner asks.
            # An already-created replacement keeps covering the interval.
            if not (decision == "replace" and "replace" in available) and gap:
                cfg["exceptions"].append([i, slot, [left, right]])
        cfg["managed_cases"][data["id"]] = data

    for slot, record in owned.items():
        if record["span"][1] <= now or record["id"] not in rows:
            continue
        entry = rows[record["id"]]
        try:
            g.verify(entry, record, account, zone)
        except (KeyError, TypeError, ValueError, g.Halt):
            # An edited or stripped marker must never become fresh demand.
            entry["_decision"] = "copy"
            generation = str(state["generation"].get(slot, 0))
            can_replace = (
                record.get("etag")
                and record["id"] == "5c5" + g.digest(writer, "id", slot, generation)
                and hmac.compare_digest(
                    record["tag"],
                    g.bound_tag(
                        writer, account, record["id"], slot, generation, record["span"]
                    ),
                )
                and entry.get("etag")
                and entry.get("extendedProperties", {}).get("private", {}).get(g.TAG)
                == record["tag"]
                and not entry.get("locked")
                and not entry.get("attendeesOmitted")
            )
            add("changed", slot, eligible=can_replace)
        else:
            by_span[tuple(record["span"])].append(slot)
    for span, slots in by_span.items():
        if len(slots) < 2:
            continue
        exact_pair = len(slots) == 2 and len({owned[k]["id"] for k in slots}) == 2
        occupants = [
            row
            for row in rows.values()
            if g.opaque(row)
            and g.period(row, zone)[0] < span[1]
            and span[0] < g.period(row, zone)[1]
        ]
        exact_pair = (
            exact_pair
            and len(occupants) == 2
            and not list(g.missing(span, g.union(busy)))
        )
        for slot in slots:
            record = owned[slot]
            try:
                exact_pair = (
                    exact_pair
                    and g.recover_tag(writer, account, rows[record["id"]], slot, zone)
                    == record
                )
            except (KeyError, ValueError, TypeError, g.Halt):
                exact_pair = False
        survivor, *rest = sorted(slots)
        for slot in rest:
            add("duplicate", slot, survivor, exact_pair)


def review_items(view, cfg, zone, now, cloud=()):
    # Union the uncovered intervals for a route before counting them. Two
    # uncertain holds in the same half hour do not mean an hour at risk.
    gaps = defaultdict(list)
    items = []
    excluded = 0
    unresolved = 0
    for i, (rows, _) in enumerate(view):
        for row in rows.values():
            a, b = g.period(row, zone)
            if b <= now or not g.opaque(row):
                continue
            kind = g.provenance(row)
            excluded += int(kind != "original")
            if kind != "review" and not row.get("_decision"):
                continue
            if key_for(cfg, i, row, zone) in cfg.get("managed_cases", {}):
                continue
            addresses = [*cfg["emails"], "icloud"]
            destinations = []
            impacts = []
            unique = []
            for src, dst in cfg["routing"]["directions"]:
                if src != i:
                    continue
                busy = view[dst][1] if dst < len(view) else cloud
                missing = list(g.missing((max(now, a), b), g.union(busy)))
                change = impact(addresses[dst], missing, apple=dst == len(view))
                impacts.append(change)
                if missing:
                    destinations.append(change)
                    unique.extend(missing)
                    if kind == "review":
                        gaps[(src, dst)].extend(missing)
            unresolved += int(kind == "review")
            items.append(
                {
                    "id": key_for(cfg, i, row, zone),
                    "kind": "hold",
                    "occurrence": g.marker_mac(
                        cfg["key"], "agenda-occurrence", cfg["emails"][i], row["id"]
                    ),
                    "changed": row.get("updated"),
                    "creator": (row.get("creator") or {}).get("email"),
                    "organizer": (row.get("organizer") or {}).get("email"),
                    "attending": next(
                        (
                            x.get("responseStatus")
                            for x in row.get("attendees", [])
                            if x.get("self")
                        ),
                        None,
                    ),
                    "recurring": bool(row.get("recurringEventId")),
                    "incomplete": bool(
                        row.get("attendeesOmitted")
                        or row.get("locked")
                        or not row.get("etag")
                        or row.get("recurringEventId")
                        and not row.get("originalStartTime")
                    ),
                    "destinations": impacts,
                    "unique_minutes": minutes(unique),
                    "calendar": cfg["emails"][i],
                    "title": row.get("summary") or "Untitled",
                    "start": g.stamp(a),
                    "end": g.stamp(b),
                    "decision": row.get("_decision"),
                    "reason": "Unconfirmed reservation"
                    if kind == "review"
                    else "Your decision for this occurrence",
                    "gap_minutes": sum(d["minutes"] for d in destinations),
                    "gaps": destinations,
                }
            )
    for case in cfg.get("managed_cases", {}).values():
        items.append(dict(case))
        if case["decision"] is None:
            unresolved += 1
            if case.get("source_calendar") in cfg["emails"] and case["gaps"]:
                source = cfg["emails"].index(case["source_calendar"])
                target = cfg["emails"].index(case["calendar"])
                gaps[(source, target)].extend(
                    (g.timestamp(a), g.timestamp(b))
                    for dest in case["gaps"]
                    for a, b in dest["intervals"]
                )
    return sorted(
        items, key=lambda item: (item["decision"] is not None, item["start"])
    ), {
        "unresolved": unresolved,
        "excluded": excluded,
        "gap_minutes": risk_totals(items)["gap_minutes"],
        "review_routes": sorted([i, d] for i, d in gaps),
    }


def risk_totals(items):
    # Occupied minutes are a union per destination. Two coincident sources
    # on different routes cannot double this person's exposure.
    locations = defaultdict(list)
    for case in items:
        if case.get("decision") is not None:
            continue
        for dest in case.get("gaps", []):
            locations[dest["calendar"]].extend(
                (g.timestamp(a), g.timestamp(b)) for a, b in dest["intervals"]
            )
    return {
        "gap_minutes": sum(minutes(parts) for parts in locations.values()),
        "unique_minutes": minutes(
            [span for parts in locations.values() for span in parts]
        ),
        "affected_calendars": len(locations),
    }


def protect_plan(view, cfg, zone, services, states, plan, now):
    """Independently require the exact reread and current demand before issuing.

    The batch size and send limits apply across destinations. This read uses
    the actual providers, not the change planner's list of owned slots.
    """
    if not plan:
        return
    fresh = mesh.read_window(services, zone, now, selected=cfg["used"])
    for i in cfg["used"]:
        original, busy = view[i]
        current, confirmed = fresh[i]
        g.check(
            busy == confirmed and current.keys() == original.keys(),
            "provider changed before reservation",
        )
        for eid, x in current.items():
            entry = original[eid]
            g.check(
                {k: v for k, v in entry.items() if k != "_decision"} == x,
                "event changed before reservation",
            )
            if entry.get("_decision"):
                x["_decision"] = entry["_decision"]
    sources = mesh.originals(fresh, cfg, zone, now)
    for i, action, slot, (a, b) in plan:
        if i == len(view):
            continue  # The signed helper independently reconstructs the EventKit plan.
        demand = mesh.relevant(cfg, sources, i, now)
        existing = states[i]["owned"].get(slot)
        g.check((existing is None) == (action == "create"), "missing ownership")
        if action != "retire":
            g.check(
                any(s <= a < b <= t for s, t, _ in demand),
                "no eligible original for requested period",
            )
        if not existing:
            continue
        left, right = existing["span"]
        # Never remove the last copy of a still-needed minute.
        remaining = [
            g.period(r, zone)
            for eid, r in fresh[i][0].items()
            if eid != existing["id"] and g.opaque(r)
        ]
        if action == "move":
            remaining.append((a, b))
        g.check(
            all(
                not list(g.missing((max(left, s), min(right, t)), g.union(remaining)))
                for s, t, _ in demand
                if s < right and left < t
            ),
            "would lose shared coverage",
        )


def minutes(spans):
    return (sum(b - a for a, b in g.union(spans)) + 59) // 60


def cloud_busy(result):
    return result.get(
        "busy",
        [
            [r["period"]["start"], r["period"]["end"]]
            for r in result["receipts"].values()
            if "start" in r["period"]
        ],
    )


def mutations(ops, personal, states, now):
    changes = []
    for i, (creates, moves, retires) in ops.items():
        state = states[i]
        for k in retires:
            if now - state["absent"].get(k, now) >= 600:
                changes.append([i, "retire", k, state["owned"][k]["span"]])
        for action, batch in (("move", moves), ("create", creates)):
            changes.extend([i, action, k, list(span)] for k, span in batch)
    for intent in personal["changes"]:
        p = intent["period"]
        changes.append(
            [len(states), intent["action"], intent["slot"], [p["start"], p["end"]]]
        )
    g.check(len({(i, k) for i, _, k, _ in changes}) == len(changes), "repeated request")
    return sorted(changes)


def preflight(jobs, plan, now):
    safety = jobs.get("safety", {})
    g.check(not safety.get("paused"), "writes paused")
    grant = safety.get("bulk")
    if (
        grant
        and grant["until"] > now
        and grant["generation"] == jobs["generation"]
        and jobs["expires"] > now
    ):
        g.check(
            sorted(grant["ops"]) == plan and 0 < len(plan) <= 60,
            "approved batch changed",
        )
        return
    if not plan:
        return
    records = [
        (i, deleted) for at, i, deleted in safety.get("spend", []) if now - at < 600
    ]
    records.extend((i, action == "retire") for i, action, _, _ in plan)
    moves = Counter(i for i, deleted in records if not deleted)
    g.check(
        max(moves.values(), default=0) <= 5
        and sum(moves.values()) <= 12
        and sum(deleted for _, deleted in records) <= 2,
        "review the rolling change limit",
    )


def scan_links(view, cfg, states, zone, now):
    """Read only. Reconstruct signed links even without the local receipt cache.
    A missing reference or a mismatched body cannot be used to edit an event.
    """
    sources = mesh.originals(view, cfg, zone, now)
    links = {}
    for i, (rows, _) in enumerate(view):
        state = states[i]
        keys = state["owned"]
        byid = {r["id"]: (k, r) for k, r in keys.items()}
        markers = {eid for eid, x in rows.items() if g.marker_kind(x) == "paired"}
        if not markers:
            continue
        occupied = [
            g.period(x, zone)
            for eid, x in rows.items()
            if eid not in markers and g.opaque(x)
        ]
        desired = g.plan(mesh.relevant(cfg, sources, i, now), occupied)
        account = cfg["emails"][i]
        refs = {g.reference(state["key"], account, k): k for k in desired}
        for eid in markers:
            row = rows[eid]
            try:
                tag = row["extendedProperties"]["private"][g.TAG]
                if eid in byid:
                    slot, rec = byid[eid]
                    g.verify(row, rec, account, zone)
                    if tag.startswith("v2."):
                        g.recover_tag(state["key"], account, row, slot, zone)
                    evidence = "verified_receipt"
                else:
                    slot = refs[tag.split(".")[2]]
                    rec = g.recover_tag(state["key"], account, row, slot, zone)
                    if list(desired[slot]) != rec["span"] or slot in keys:
                        continue
                    evidence = "verified_marker"
                links[(i, eid)] = (slot.split(".")[0], evidence)
            except (
                KeyError,
                IndexError,
                TypeError,
                ValueError,
                AttributeError,
                g.Halt,
            ):
                continue
    return links


def invitation(x, a, b):
    org = x.get("organizer", {}).get("email")
    if (
        org
        and x.get("iCalUID")
        and not x.get("attendeesOmitted")
        and any(
            p.get("self") and p.get("responseStatus") in ("accepted", "tentative")
            for p in x.get("attendees", [])
        )
        and (not x.get("recurringEventId") or x.get("originalStartTime"))
    ):
        return (
            org.lower(),
            x["iCalUID"],
            json.dumps(x.get("originalStartTime"), sort_keys=True),
            a,
            b,
        )
    return None


def _owner_link(raw):
    """Never render HTML or fetch remote content on behalf of an invitation."""
    if (
        not isinstance(raw, str)
        or any(c.isspace() or ord(c) < 32 for c in raw)
        or "\\" in raw
    ):
        return None
    try:
        url = urlsplit(raw)
        if (
            url.scheme == "https"
            and url.hostname
            and not url.username
            and not url.password
        ):
            return raw
    except ValueError:
        pass
    return None


class _Notes(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.body = []
        self.skip = 0
        self.links = []

    def handle_starttag(self, tag, attrs):
        if tag in {"style", "script", "iframe", "object", "svg", "template"}:
            self.skip += 1
        if self.skip:
            return
        if tag in {"p", "li", "div", "br", "tr", "h1", "h2", "h3"}:
            self.body.append("\n")
        if tag == "li":
            self.body.append("• ")
        if tag == "a":
            link = _owner_link(dict(attrs).get("href"))
            if link and link not in self.links:
                self.links.append(link)

    def handle_endtag(self, tag):
        if tag in {"style", "script", "iframe", "object", "svg", "template"}:
            self.skip = max(0, self.skip - 1)
        if not self.skip and tag in {"p", "li", "div", "tr", "h1", "h2", "h3"}:
            self.body.append("\n")

    def handle_data(self, data):
        if not self.skip:
            self.body.append(data)


def _owner_details(event):
    # Local UI only. Keep this detached from the source record, projections,
    # sync protocol, and destination copies, including filtered calendar views.
    notes = _Notes()
    description = event.get("description") or ""
    try:
        notes.feed(description)
        notes.close()
    except (ValueError, AssertionError):
        notes = _Notes()
        notes.body = [description]
    plain = "\n".join(
        line.strip() for line in "".join(notes.body).splitlines() if line.strip()
    )
    for raw in re.findall(r'https://[^\s<>"\']+', plain):
        link = _owner_link(raw.rstrip(".,;)"))
        if link and link not in notes.links:
            notes.links.append(link)
    host = event.get("organizer") or {}
    people = []
    for guest in event.get("attendees") or []:
        email = guest.get("email") or ""
        people.append(
            {
                "name": guest.get("displayName") or email or "Guest",
                "email": email,
                "response": guest.get("responseStatus") or "unknown",
                "owner": bool(guest.get("self")),
                "organizer": bool(
                    guest.get("organizer")
                    or (
                        email
                        and email.casefold() == (host.get("email") or "").casefold()
                    )
                ),
                "optional": bool(guest.get("optional")),
                "room": bool(guest.get("resource")),
                "comment": guest.get("comment") or "",
                "additional": guest.get("additionalGuests") or 0,
            }
        )
    return {
        "organizer": host.get("displayName") or host.get("email") or "",
        "guests": people,
        "notes": plain,
        "links": notes.links,
        "files": [
            {
                "name": f.get("title") or "Attachment",
                "kind": f.get("mimeType") or "",
                "url": _owner_link(f.get("fileUrl")),
            }
            for f in event.get("attachments") or []
        ],
        "conference": (
            (event.get("conferenceData") or {}).get("conferenceSolution") or {}
        ).get("name")
        or "",
        "repeating": bool(event.get("recurringEventId") or event.get("recurrence")),
        "zone": event.get("start", {}).get("timeZone") or "",
    }


def owner_controls(event, cfg, i, zone):
    """Bind a UI selection to this account, occurrence and provider revision."""
    address = cfg["emails"][i]
    if (
        event.get("eventType", "default") != "default"
        or event.get("status") == "cancelled"
        or event.get("attendeesOmitted")
        or event.get("locked")
        or event.get("endTimeUnspecified")
        or event.get("recurrence")
        or not event.get("etag")
        or not event.get("id")
        or g.provenance(event) != "original"
        or any(mesh.token(cfg, i, event["id"]) == key for _, _, key in cfg["protected"])
    ):
        return None
    host = event.get("organizer") or {}
    if not host.get("email"):
        return None
    organizer = (
        host.get("self") is True and host["email"].casefold() == address.casefold()
    )
    if not organizer:
        guests = [x for x in event.get("attendees", []) if x.get("self")]
        if (
            host.get("self")
            or host["email"].casefold() == address.casefold()
            or len(guests) != 1
            or guests[0].get("organizer")
            or guests[0].get("resource")
            or guests[0].get("email", "").casefold() != address.casefold()
        ):
            return None
    a, b = g.period(event, zone)
    return {
        "kind": "edit" if organizer else "respond",
        "event": event["id"],
        "proof": g.marker_mac(
            cfg["key"], "owner-change-v1", address, event["id"], event["etag"]
        ),
        "start": datetime.fromtimestamp(a, zone).strftime("%Y-%m-%d %H:%M"),
        "end": datetime.fromtimestamp(b, zone).strftime("%Y-%m-%d %H:%M"),
        "shared": any(not x.get("self") for x in event.get("attendees", [])),
        "rich": bool(re.search(r"<[a-zA-Z/][^>]*>", event.get("description") or "")),
    }


def impact(address, spans, *, apple=False):
    return {
        "calendar": address,
        "minutes": minutes(spans),
        "intervals": [[g.stamp(s), g.stamp(e)] for s, e in spans],
        "creator": None if apple else address,
        "organizer": None if apple else address,
        "title": "Busy",
        "visibility": "Unverified" if apple else "Private",
    }


def bounds(request, zone, now):
    today = datetime.fromtimestamp(now, zone).date()
    days = request.get("days", 1)
    start = date.fromisoformat(request.get("from", today.isoformat()))
    g.check(
        type(days) is int and 1 <= days <= 44 and 1900 <= start.year <= 9998,
        "Select up to 44 days",
    )
    midnight = datetime.combine(start, datetime.min.time(), tzinfo=zone)
    return int(midnight.timestamp()), int((midnight + timedelta(days=days)).timestamp())


def case_proofs(
    worker, snap, cfg, view, zone, items, problems, conflicts, personal, issued
):
    """Bind each possible answer to the screen and to this device and writer.
    Nothing in this response is an authority to edit a provider event.
    """
    jobs = snap["jobs"]
    safety = jobs.get("safety", {})
    ready = (
        jobs.get("active")
        and not jobs.get("pending")
        and not jobs.get("running")
        and not jobs.get("proposal")
        and not safety.get("paused")
        and not problems
        and not conflicts
        and not personal.get("review")
        and not personal.get("delayed")
        and jobs.get("holder")
        and jobs.get("expires", 0) > snap["now"]
        and snap.get("status", {}).get("role") in ("writer", "standby")
        and snap["device"] in (jobs.get("home"), jobs.get("origin"))
    )
    revision = worker.pin(
        [
            snap["device"],
            snap["group"],
            snap["sequence"],
            jobs["generation"],
            jobs.get("holder"),
            cfg["routing"],
            jobs["journal"],
            safety,
            issued,
        ]
    )
    for item in items:
        start, end = g.timestamp(item["start"]), g.timestamp(item["end"])
        rows = [
            sorted(
                (eid, row.get("etag"), g.opaque(row), g.period(row, zone))
                for eid, row in entries.items()
                if g.period(row, zone)[0] < end and g.period(row, zone)[1] > start
            )
            for entries, _ in view
        ]
        apple = sorted((s, t) for s, t in cloud_busy(personal) if s < end and t > start)
        item["scope"] = "This occurrence"
        item["zone"] = zone.key
        item["issued"] = issued
        choices = item.get("allowed") or (
            ("restore", "suppress")
            if item.get("kind") == "missing"
            else ("original", "local", "copy", "undo")
        )
        if not ready or item.get("incomplete"):
            item["blocked"] = (
                "Check sync and refresh before deciding. This entry will stay in place."
            )
            continue
        evidence = worker.pin([revision, rows, apple, item])
        item["proofs"] = {
            answer: g.marker_mac(cfg["key"], "review-v2", evidence, answer)
            for answer in choices
            if not (answer == "undo" and not item.get("decision"))
            and answer != item.get("decision")
        }


def historic_cases(worker, view, cfg, states, zone, now, personal):
    """Use the same grouping as the owner calendar, without persisting any details."""
    page = agenda(worker, {"days": 30}, view, cfg, states, zone, now, personal, [])
    return [
        {
            "id": e["id"],
            "title": "Busy",
            "start": e["start"],
            "end": e["end"],
            "calendar": e["calendar"],
            "kind": "historical",
            "reason": e["review"],
            "all_day": e["all_day"],
            "evidence": e["evidence"],
            "decision": None,
        }
        for e in page["items"]
        if e.get("standalone_copy")
        and e.get("review")
        and e.get("evidence") != "copy"
        and e["id"] not in cfg.get("managed_cases", {})
    ]


_APPLE_REASONS = {
    "simultaneous": "Two originals occupy the same time. Both stay separate until their coverage is clear.",
    "sameEvent": "This appointment also appears on iCloud. Another copy could reserve the time twice.",
    "endedReceipt": "The previous reservation ended. It cannot be extended across earlier appointments.",
    "overlap": "A different managed block overlaps this time. It must stay in place while coverage is checked.",
}


def apple_review(worker, personal, view, cfg, zone, now):
    """Match a complete helper result to this read. Never grant write authority."""
    count = personal.get("review", 0)
    records = personal.get("reviewItems", [])
    if type(count) is not int or not isinstance(records, list) or len(records) != count:
        return None
    if not count:
        return []
    busy = personal.get("busy")
    if not isinstance(busy, list) or not all(
        isinstance(span, list)
        and len(span) == 2
        and all(type(t) is int for t in span)
        and span[0] < span[1]
        for span in busy
    ):
        return None
    sources = {}
    for i, dest in cfg["routing"]["directions"]:
        if dest != len(view):
            continue
        for eid, event in view[i][0].items():
            key = worker.original_key(cfg["emails"][i], eid)
            sources[worker.sha(("apple-source/1/" + key).encode())] = (i, event)
    rows, seen = [], set()
    for case in records:
        if not isinstance(case, dict) or not all(
            isinstance(case.get(k), str) and re.fullmatch("[0-9a-f]{64}", case[k])
            for k in ("source", "revision", "occurrence")
        ):
            return None
        occurrence = case["occurrence"]
        reason = case.get("reason")
        period = case.get("period")
        if (
            occurrence in seen
            or not isinstance(reason, str)
            or reason not in _APPLE_REASONS
            or not isinstance(period, dict)
            or type(period.get("day")) is not bool
            or case["source"] not in sources
        ):
            return None
        seen.add(occurrence)
        i, source = sources[case["source"]]
        start, end = period.get("start"), period.get("end")
        left, right = g.period(source, zone)
        if (
            type(start) is not int
            or type(end) is not int
            or not left <= start < end <= right
            or end <= now
            or not source.get("etag")
            or not g.opaque(source)
            or g.placeholder(source)
        ):
            return None
        source_id = key_for(cfg, i, source, zone)
        # Keep the evidence stable as the clock moves. Even a changing partial
        # gap must not acquire the status of an acknowledged, covered case.
        gap = list(g.missing((max(start, now), end), g.union(busy)))
        destination = impact("icloud", gap, apple=True)
        rows.append(
            {
                "id": g.digest(cfg["key"], "apple-case", occurrence),
                "kind": "icloud-review",
                "revision": g.digest(
                    cfg["key"],
                    "apple-evidence",
                    source_id,
                    case["revision"],
                    reason,
                    str(start),
                    str(end),
                    str(period["day"]),
                    str(bool(gap)),
                ),
                "source_id": source_id,
                "source_calendar": cfg["emails"][i],
                "calendar": "iCloud",
                "title": "Check iCloud coverage",
                "all_day": period["day"],
                "start": g.stamp(start),
                "end": g.stamp(end),
                "zone": zone.key,
                "reason": _APPLE_REASONS[reason],
                "decision": None,
                "gap_minutes": minutes(gap),
                "unique_minutes": minutes(gap),
                "destinations": [destination],
                "gaps": [destination] if gap else [],
            }
        )
    return rows


def review_snapshot(
    worker,
    snap,
    view,
    cfg,
    states,
    safety,
    services,
    zone,
    now,
    personal,
    conflicts,
    problems,
    issued,
):
    items, counts = review_items(view, cfg, zone, now, cloud_busy(personal))
    missing = missing_items(worker, view, cfg, states, safety, services, zone, now)
    items.extend(item for item, _ in missing.values())
    case_proofs(
        worker, snap, cfg, view, zone, items, problems, conflicts, personal, issued
    )
    issues = list(problems)
    apple = apple_review(worker, personal, view, cfg, zone, now)
    if apple is None:
        count = personal.get("review")
        total = str(count) if type(count) is int and count > 0 else "unconfirmed"
        issues.append(
            f"iCloud reported {total} cases without complete matching evidence. "
            "Refresh evidence and check the iCloud reader in Sync health before changing coverage."
        )
    else:
        items.extend(apple)
        counts["unresolved"] += len(apple)
    if personal.get("delayed"):
        delayed = [
            (k, r)
            for k, r in personal["receipts"].items()
            if r.get("missingSince") is not None and r["period"]["end"] > now
        ]
        if len(delayed) != personal["delayed"]:
            issues.append(
                f"iCloud reported {personal['delayed']} delayed blocks. Refresh calendar evidence before deciding."
            )
        else:
            for key, receipt in delayed:
                period = receipt["period"]
                items.append(
                    {
                        "id": g.digest(cfg["key"], "cloud-output", key),
                        "kind": "checking",
                        "title": "Checking the original",
                        "calendar": "iCloud",
                        "start": g.stamp(period["start"]),
                        "end": g.stamp(period["end"]),
                        "reason": "The original was absent on the last check. The saved block stays in place while the writer checks again.",
                        "blocked": "Check the next scheduled result in Sync health. No manual removal is available.",
                        "changed": g.stamp(receipt["missingSince"]),
                        "decision": None,
                    }
                )
    if conflicts:
        issues.append(
            "Another service may still be creating copies. Check its rules before resuming."
        )
    if snap["jobs"].get("pending"):
        issues.append(
            "Checking whether a change was saved. Leave the existing copy in place until confirmed."
        )
    if safety.get("paused"):
        issues.append(
            "Protection is paused. Resume it in Sync health after checking the affected accounts."
        )
    history = historic_cases(worker, view, cfg, states, zone, now, personal)
    # A vanished case is not proof of restoration. Require the replacement's
    # body and opaque ownership marker on the intended calendar and interval.
    verified = []
    for i, state in enumerate(states):
        for slot, generation in state["generation"].items():
            if generation and slot not in state["owned"]:
                verified.append(
                    g.marker_mac(cfg["key"], "retired", str(i), slot, str(generation))
                )
        for slot, receipt in state["owned"].items():
            a, b = receipt["span"]
            row = view[i][0].get(receipt["id"])
            if b <= now or not row:
                continue
            try:
                g.verify(row, receipt, cfg["emails"][i], zone)
            except (KeyError, TypeError, ValueError, g.Halt):
                continue
            if receipt.get("etag"):
                verified.append(
                    g.marker_mac(
                        cfg["key"],
                        "survivor",
                        str(i),
                        slot,
                        receipt["id"],
                        receipt["etag"],
                    )
                )
            verified.append(
                g.marker_mac(
                    cfg["key"], "restore-v1", str(i), slot.split(".")[0], str(a), str(b)
                )
            )
    for item, _ in missing.values():
        if not item.get("decision"):
            counts["unresolved"] += 1
    counts.update(risk_totals(items))
    return dict(
        items=items,
        history=history,
        verified=verified,
        checked_at=g.stamp(now),
        paused=bool(safety.get("paused")),
        coexistence=conflicts,
        errors=issues,
        **counts,
    ), missing


def _group_protected(cfg, rows, children, originals):
    """Show one reservation when the approved hold itself is the source.

    The planner derives a different source key for every destination. It may
    outlive the legacy placeholder. Only join complete verified groups here,
    without creating a provider event, a sync source or an owner decision.
    """
    targets = cfg["routing"]["protected"]
    if not targets:
        return children
    by_key = defaultdict(list)
    for key, item in children:
        by_key[key].append(item)
    blocked = {
        slot.split(".")[0]
        for kind in ("frozen", "duplicates")
        for slots in cfg.get(kind, {}).values()
        for slot in slots
    }
    blocked.update(slot.split(".")[0] for _, slot, _ in cfg.get("exceptions", []))
    starts = defaultdict(int)
    for a, _, _ in cfg["protected"]:
        starts[a] += 1
    joined = set()
    for a, b, source in cfg["protected"]:
        if source in originals or starts[a] != 1:
            continue
        members = []
        for i in targets:
            key = mesh.token(cfg, i, "protected" + str(a))
            if key in blocked or key in originals or len(by_key[key]) != 1:
                break
            item = by_key[key][0]
            if (
                not item["verified"]
                or item["endpoint"] != cfg["emails"][i]
                or item["all_day"]
                or not item["busy"]
                or item["declined"]
                or (item["start"], item["end"]) != (g.stamp(a), g.stamp(b))
                or item["id"] in cfg.get("managed_cases", {})
            ):
                break
            members.append((key, item))
        else:
            # Retain the real occurrence on the first configured calendar and
            # the other destination identities in Show copies. No edit controls.
            primary = members[0][1]
            primary.update(
                title="Reserved",
                standalone_copy=False,
                exclude_from_agenda=True,
                copies=[item for _, item in members[1:]],
            )
            rows.append(primary)
            joined.update(key for key, _ in members)
    return [(key, item) for key, item in children if key not in joined]


def _view_choices(root):
    """Read only local display choices. Never use these for provider decisions."""
    try:
        stores = [
            p
            for p in root.glob("view-*-v2.json")
            if re.fullmatch(r"view-(?:[0-9a-f]{32}|local)-v2\.json", p.name)
        ]
        if not stores:
            return set()
        if len(stores) != 1:
            return None
        path = stores[0]
        st = path.lstat()
        if not path.is_file() or st.st_nlink != 1 or st.st_size > 4 * 1024 * 1024:
            return None
        entries = mesh.load(path)["entries"]
        return {
            key for key, entry in entries.items() if entry["choice"]["action"] != "undo"
        }
    except (g.Halt, OSError, ValueError, KeyError, AttributeError, TypeError):
        return None


def _view_key(item):
    # Same fields and compact UTF-8 representation as the desktop's fingerprint.
    keys = ("id", "calendar", "start", "end", "revision", "title", "review")
    raw = json.dumps(
        [item.get(k) for k in keys], ensure_ascii=False, separators=(",", ":")
    )
    return hashlib.sha256(raw.encode()).hexdigest()


def _group_covered(rows, reservations, originals, cfg):
    """Collapse redundant display rows, never adopt a provider object.

    A hold can fill part of a meeting or straddle two adjacent meetings.
    Require one unambiguous source calendar and an uninterrupted span. Keep
    the full occurrence on every contributing original so inspecting either
    one explains the coverage. Calendar views deduplicate by destination ID.
    """
    routes = set(map(tuple, cfg["routing"]["directions"]))
    ordered = sorted(originals, key=lambda entry: entry[0])
    exact = defaultdict(list)
    for a, b, origin, parent in ordered:
        exact[a, b, parent["all_day"]].append((origin, parent))
    choices = cfg.get("view_choices", set())
    grouped = set()
    for start, end, dest, item in reservations:
        if item["evidence"] == "notion" and (
            choices is None or _view_key(item) in choices
        ):
            continue
        # A unique exact match takes precedence over shorter or longer meetings
        # that happen to intersect the interval. Two exact matches remain ambiguous.
        same = [
            parent
            for origin, parent in exact[start, end, item["all_day"]]
            if (origin, dest) in routes
        ]
        if len(same) > 1:
            continue
        cursor = end if same else start
        parents = same
        source = None
        for left, right, origin, original in () if same else ordered:
            if left >= end:
                break
            if right <= start or (origin, dest) not in routes:
                continue
            if (
                original["all_day"] != item["all_day"]
                or (item["all_day"] and (left, right) != (start, end))
                or (source is not None and source != origin)
                or max(left, start) != cursor
            ):
                parents.clear()
                break
            source = origin
            parents.append(original)
            cursor = min(right, end)
        if not parents or cursor != end:
            continue
        child = {
            k: v
            for k, v in item.items()
            if k not in ("review", "copies", "standalone_copy")
        }
        if item["evidence"] == "local":
            evidence = "covered_local_hold"
        elif len(parents) == 1 and all(
            parents[0][key] == item[key] for key in ("start", "end")
        ):
            evidence = "historical_block_same_time"
        else:
            evidence = "covered_historical_block"
        child.update(
            evidence=evidence,
            verified=False,
            coverage="Time already reserved. This entry remains independent.",
        )
        for parent in parents:
            parent["copies"].append(child)
        grouped.add(item["id"])
    return [row for row in rows if row["id"] not in grouped]


def agenda(worker, request, view, cfg, states, zone, now, personal, problems):
    days = request.get("days", 1)
    today = datetime.fromtimestamp(now, zone).date()
    start = date.fromisoformat(request.get("from", today.isoformat()))
    lo, hi = bounds(request, zone, now)
    editable_lo = int(
        datetime.combine(today, datetime.min.time(), tzinfo=zone).timestamp()
    )
    editable_hi = int(
        (datetime.fromtimestamp(now, zone) + timedelta(days=30)).timestamp()
    )
    links = scan_links(view, cfg, states, zone, now)
    rows, children, originals, clouds = [], [], {}, {}
    groups = defaultdict(list)
    occupied, reservations = [], []
    protected = {key: (a, b) for a, b, key in cfg["protected"]}
    calendars = {cfg["emails"][i]: cfg["emails"][i] for i in cfg["routing"]["enabled"]}
    for i, (entries, _) in enumerate(view):
        address = cfg["emails"][i]
        for eid, event in entries.items():
            a, b = g.period(event, zone)
            if not (lo < b and a < hi) or event.get("status") == "cancelled":
                continue
            source = mesh.token(cfg, i, eid)
            approved = source in protected and protected[source] == (a, b)
            kind = "local" if approved else g.provenance(event)
            all_day = "date" in event["start"]
            response = next(
                (
                    x.get("responseStatus")
                    for x in event.get("attendees", [])
                    if x.get("self")
                ),
                None,
            )
            row = {
                "id": key_for(cfg, i, event, zone),
                "occurrence": g.marker_mac(
                    cfg["key"], "agenda-occurrence", address, eid
                ),
                "exclude_from_agenda": event.get("_decision") in ("local", "copy")
                or kind == "notion"
                or str(event.get("iCalUID", "")).casefold().endswith("@agenda.invalid"),
                "calendar": address,
                "endpoint": address,
                "title": "Reserved" if approved else event.get("summary") or "Untitled",
                "start": event["start"]["date"] if all_day else g.stamp(a),
                "end": event["end"]["date"] if all_day else g.stamp(b),
                "all_day": all_day,
                "declined": response == "declined",
                "response": response,
                "busy": g.opaque(event),
                "checked_at": g.stamp(now),
                "evidence": kind,
                "privacy": event.get("visibility", "default"),
                "creator": event.get("creator", {}).get("email"),
                "organizer": event.get("organizer", {}).get("email"),
            }
            if (i, eid) in links and not approved:
                key, evidence = links[(i, eid)]
                row.update(evidence=evidence, verified=True)
                children.append((key, row))
                continue
            copy_like = kind not in ("review", "original", "local")
            row.update(standalone_copy=copy_like, copies=[], verified=False)
            if kind == "review":
                row["review"] = "Unconfirmed reservation"
            if copy_like:
                row["title"] = "Busy"
                row["review"] = "Unlinked copy. Ownership unknown."
            if (
                (kind == "notion" or event.get("_decision") == "local")
                and not approved
                and (event.get("summary") or "").strip().casefold() == "busy"
                and row["busy"]
                and not row["declined"]
                and not event.get("attendees")
                and not event.get("attendeesOmitted")
                and not event.get("locked")
                and event.get("etag")
                and row["id"] not in cfg.get("managed_cases", {})
            ):
                reservations.append((a, b, i, row))
            if kind == "original":
                if row["busy"] and not row["declined"] and event.get("etag"):
                    occupied.append((a, b, i, row))
                # Owner view only. These details never become part of a Busy block.
                if request.get("owner_details") is True:
                    row["details"] = _owner_details(event)
                    row["details"]["control"] = (
                        owner_controls(event, cfg, i, zone)
                        if editable_lo <= a and b <= editable_hi and b > now
                        else None
                    )
                url = event.get("htmlLink") or ""
                if url.startswith(
                    ("https://calendar.google.com/", "https://www.google.com/calendar/")
                ):
                    row["open_url"] = url
                row["location"] = event.get("location")
                row["video"] = next(
                    (
                        p["uri"]
                        for p in (event.get("conferenceData") or {}).get(
                            "entryPoints", []
                        )
                        if p.get("entryPointType") == "video"
                        and _owner_link(p.get("uri"))
                    ),
                    None,
                )
            if kind == "original" or approved:
                originals[source] = row
                first = worker.original_key(address, eid)
                clouds[first] = row
                for part in range(1, 32):
                    clouds[worker.sha((first + "/piece/" + str(part)).encode())] = row
                    clouds[worker.pin([first, part])] = row
                if approved:
                    for d in cfg["routing"]["protected"]:
                        originals[mesh.token(cfg, d, "protected" + str(a))] = row
                identity = invitation(event, a, b)
                if identity:
                    groups[identity].append(row)
            rows.append(row)
    if not problems:
        rows = _group_covered(rows, reservations, occupied, cfg)
    for key, item in _group_protected(cfg, rows, children, originals):
        if key in originals:
            originals[key]["copies"].append(item)
        else:
            item.update(
                standalone_copy=True,
                copies=[],
                title="Busy",
                review="The original is unavailable",
            )
            rows.append(item)
    if len(view) in {d for _, d in cfg["routing"]["directions"]}:
        calendars["icloud"] = "iCloud"
        for key, receipt in personal["receipts"].items():
            p = receipt["period"]
            if p["end"] <= lo or p["start"] >= hi:
                continue

            def fmt(t, p=p):
                return (
                    datetime.fromtimestamp(t, zone).date().isoformat()
                    if p["day"]
                    else g.stamp(t)
                )

            item = {
                "id": g.digest(cfg["key"], "cloud-output", key),
                "endpoint": "icloud",
                "calendar": "iCloud",
                "start": fmt(p["start"]),
                "end": fmt(p["end"]),
                "all_day": p["day"],
                "title": "Busy",
                "busy": True,
                "privacy": "unknown",
                "creator": "destination",
                "verified": True,
                "evidence": "verified_receipt",
                "checked_at": g.stamp(now),
            }
            if key in clouds:
                clouds[key]["copies"].append(item)
            else:
                item.update(
                    standalone_copy=True,
                    copies=[],
                    review="The original is unavailable",
                )
                rows.append(item)
    for group in groups.values():
        if len(group) > 1 and len({x["endpoint"] for x in group}) == len(group):
            group[0]["invitations"] = group[1:]
            for extra in group[1:]:
                rows.remove(extra)
    return {
        "from": start.isoformat(),
        "days": days,
        "calendars": calendars,
        **(
            {
                "owner_zone": zone.key,
                "owner_accounts": [cfg["emails"][i] for i in cfg["routing"]["enabled"]],
            }
            if request.get("owner_details") is True
            else {}
        ),
        "items": sorted(rows, key=lambda x: x["start"]),
        "errors": problems,
        "checked_at": g.stamp(now),
        "invented": False,
    }


def missing_items(worker, view, cfg, states, safety, services, zone, now):
    choices = {}

    def add(key, i, slot, span, record):
        a, b = span
        if b <= now or i not in cfg["used"]:
            return
        title = "Removed Busy block" if record else "Kept exception"
        gap = list(g.missing((max(now, a), b), g.union(view[i][1])))
        destination = impact(cfg["emails"][i], gap)
        source = slot.split(".")[0]
        candidates = [
            (src, row)
            for src, d in cfg["routing"]["directions"]
            if d == i
            for eid, row in view[src][0].items()
            if mesh.token(cfg, src, eid) == source
            and g.opaque(row)
            and g.provenance(row) == "original"
            and g.period(row, zone)[0] <= a
            and g.period(row, zone)[1] >= b
        ]
        primary = candidates[0] if len(candidates) == 1 else None
        choices[key] = (
            {
                "id": key,
                "kind": "missing",
                "title": title,
                "calendar": cfg["emails"][i],
                "start": g.stamp(a),
                "end": g.stamp(b),
                "decision": None if record else "suppress",
                "reason": "Missing on the destination. The original is unchanged."
                if record
                else "Intentionally left open.",
                "gap_minutes": minutes(gap),
                "unique_minutes": minutes(gap),
                "incomplete": not primary,
                "verify": [
                    g.marker_mac(
                        cfg["key"], "restore-v1", str(i), source, str(left), str(right)
                    )
                    for left, right in gap
                ],
                "source_title": primary[1].get("summary") if primary else None,
                "source_calendar": cfg["emails"][primary[0]] if primary else None,
                "destinations": [destination],
                "gaps": [destination] if gap else [],
            },
            {"target": i, "slot": slot, "record": record, "key": key},
        )

    for i, state in enumerate(states):
        for slot, record in state["owned"].items():
            _, b = record["span"]
            if i not in cfg["used"] or b <= now or record["id"] in view[i][0]:
                continue
            if g.fetch(services[i], record["id"]) is None:
                key = g.marker_mac(
                    cfg["key"], "missing", str(i), slot, worker.pin(record)
                )
                add(key, i, slot, record["span"], record)
    for key, (i, slot, span) in safety.get("exceptions", {}).items():
        add(key, i, slot, span, None)
    return choices


def control(worker, local, bridge, snap, old, request):
    action = request["action"]
    jobs = snap["jobs"]
    now = snap["now"]
    safety = jobs.get("safety", {})
    if action == "pause-writes":
        paused = request["paused"]
        g.check(type(paused) is bool, "expected pause or resume")
        if bool(safety.get("paused")) != paused:
            g.check(
                not jobs["running"] and not jobs["pending"], "wait for a settled check"
            )
            bridge.call("hold_writes", paused=paused)
        return {"paused": paused}
    journal = copy.deepcopy(jobs["journal"])
    cfg, states, zone = worker.bind(journal, local)
    selected = set(old["enabled"]) if action == "agenda" else cfg["used"]
    connections = dict(
        local,
        accounts=[
            a if i in selected else None for i, a in enumerate(local["accounts"])
        ],
    )
    services = worker.connect(connections, zone)
    view = mesh.read_window(services, zone, now, selected=selected)
    cfg["review_generation"] = jobs["generation"]
    conflicts = annotate(view, cfg, journal, safety, zone, now)
    problems = []
    try:
        personal = worker.personal_preview(local, journal, view, zone, now)
    except g.Halt:
        if action not in ("agenda", "review"):
            raise
        personal = {"receipts": {}}
        problems.append("iCloud coverage unavailable")
    if action in ("agenda", "review", "classify"):
        if re.fullmatch("[0-9a-f]{64}", local.get("group", "")):
            cfg["view_choices"] = _view_choices(worker.ROOT.parent)
        issued = request.get("issued") if action == "classify" else now
        g.check(
            type(issued) is int and 0 <= now - issued <= 180,
            "Preview expired. Check this occurrence again.",
        )
        queue, missing = review_snapshot(
            worker,
            snap,
            view,
            cfg,
            states,
            safety,
            services,
            zone,
            now,
            personal,
            conflicts,
            problems,
            issued,
        )
        items = queue["items"]
        if action == "review":
            return queue
        if action == "agenda":
            # The scheduled scan and decisions above always use the same
            # rolling window. Extra navigation reads never enter the planner.
            lo, hi = bounds(request, zone, now)
            floor, _ = bounds({}, zone, now)
            if lo < floor or hi > int(
                (datetime.fromtimestamp(now, zone) + timedelta(days=30)).timestamp()
            ):
                view = [
                    g.read_calendar(s, lo, hi, zone) if i in selected else ({}, [])
                    for i, s in enumerate(services)
                ]
                annotate(view, cfg, journal, safety, zone, now)
            page = agenda(
                worker, request, view, cfg, states, zone, now, personal, problems
            )
            if request.get("owner_details") is True:
                page["review_queue"] = queue
            return page
    g.check(not jobs["pending"] and not jobs["running"], "wait for a settled check")
    if action == "classify" and "selected" in request:
        # One full reread, then one compare-and-swap per selected answer. If
        # another writer intervenes, never retry or guess which answers landed.
        selection = request["selected"]
        answer = request["decision"]
        g.check(
            type(selection) is list
            and 2 <= len(selection) <= 12
            and answer in ("original", "local", "copy"),
            "Review selected reservations again",
        )
        keys = set()
        for entry in selection:
            key = entry["id"]
            matches = [v for v in items if v["id"] == key]
            g.check(
                key not in keys
                and len(matches) == 1
                and not matches[0].get("decision")
                and matches[0].get("kind", "hold") == "hold"
                and entry.get("decision") == answer
                and entry.get("issued") == issued
                and isinstance(entry.get("proof"), str)
                and hmac.compare_digest(
                    entry["proof"], matches[0].get("proofs", {}).get(answer) or "!"
                )
                and answer in matches[0].get("proofs", {}),
                "The selection or coverage changed. Compare all reservations again.",
            )
            keys.add(key)
        g.check(
            len(keys | set(safety.get("choices", {}))) <= 2000, "Review storage is full"
        )
        saved = []
        for entry in selection:
            bridge.call("review", key=entry["id"], decision=answer)
            saved.append({"id": entry["id"], "decision": answer, "submitted_at": now})
        return {"selected": saved, "submitted_at": now, "state": "waiting"}
    if action == "classify":
        key = request["id"]
        answer = request["decision"]
        matches = [item for item in items if item["id"] == key]
        expected = (
            matches[0].get("proofs", {}).get(answer) if len(matches) == 1 else None
        )
        g.check(
            expected
            and isinstance(request.get("proof"), str)
            and hmac.compare_digest(request["proof"], expected),
            "The event, coverage or writer changed. Refresh and review again.",
        )
        if key in cfg["managed_cases"]:
            case = cfg["managed_cases"][key]
            g.check(answer in case["allowed"], "review this block again")
            answer_code = {
                "replace": "original",
                "independent": "local",
                "retire": "copy",
                "undo": "undo",
            }[answer]
            bridge.call("review", key=case["case"], decision=answer_code)
            return {
                "updated": True,
                "id": key,
                "case": case["case"],
                "decision": answer,
                "verify": case.get("verify", []),
                "submitted_at": now,
                "state": "waiting",
            }
        if key in missing:
            g.check(
                answer in ("restore", "suppress")
                and (missing[key][1]["record"] or answer == "restore"),
                "invalid deletion decision",
            )
            bridge.call("missing", decision=answer, **missing[key][1])
            return {
                "updated": True,
                "id": key,
                "decision": answer,
                "issued": issued,
                "submitted_at": now,
                "verify": matches[0]["verify"],
                "state": "waiting",
            }
        g.check(
            answer in ("original", "copy", "local", "undo")
            and any(x["id"] == key for x in items),
            "this occurrence changed or is a marked copy",
        )
        bridge.call("review", key=key, decision=answer)
        return {
            "updated": True,
            "id": key,
            "decision": answer,
            "issued": issued,
            "submitted_at": now,
            "state": "waiting",
        }
    g.check(not conflicts, "another calendar service may be writing")
    _report, ops = worker.inspect_google(
        view, journal, cfg, states, services, zone, now
    )
    plan = mutations(ops, personal, states, now)
    proof = worker.pin([jobs["generation"], worker.pin(journal), plan])
    if action == "preview-batch":
        addresses = [*cfg["emails"], "icloud"]
        return {
            "approval": proof,
            "count": len(plan),
            "items": [
                {
                    "action": act,
                    "calendar": addresses[i],
                    "start": g.stamp(span[0]),
                    "end": g.stamp(span[1]),
                }
                for i, act, _, span in plan
            ],
        }
    g.check(
        action == "approve-batch"
        and jobs["active"]
        and request["approval"] == proof
        and 0 < len(plan) <= 60,
        "review a fresh bounded preview",
    )
    bridge.call("approve_batch", ops=plan)
    return {"approved": True, "count": len(plan)}
