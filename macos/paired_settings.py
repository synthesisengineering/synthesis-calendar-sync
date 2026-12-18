"""Versioned, two-device settings for the paired busy-only worker.

Email addresses stay in the local configuration. Provider journals use stable
append-only identities. A proposal never changes the active routing graph.
"""

import copy
import hashlib
import json
import re

import google_direction as g
import google_mesh as mesh

CLOUD = "icloud"


def digest(value):
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def identity(address):
    return hashlib.sha256(("google-primary/" + address).encode()).hexdigest()


def email_ok(value):
    return (
        isinstance(value, str)
        and len(value) <= 254
        and value == value.lower()
        and re.fullmatch(r"[a-z0-9][a-z0-9._%+\-]*@[a-z0-9][a-z0-9.\-]*\.[a-z]+", value)
        is not None
    )


def choice(root, proof):
    g.check(
        isinstance(proof, str) and re.fullmatch("[0-9a-f]{64}", proof),
        "invalid settings fingerprint",
    )
    return root / ("choice-" + proof + ".json")


def validate(plan, addresses):
    n = len(addresses)
    enabled = plan["enabled"]
    allowed = set(enabled)
    g.check(
        0 < n <= 128
        and len(plan["registered"]) == n
        and len(set(plan["registered"])) == n
        and all(re.fullmatch("[0-9a-f]{64}", k) for k in plan["registered"])
        and enabled == sorted(allowed)
        and all(type(i) is int and 0 <= i < n for i in enabled)
        and all(
            (email_ok(a) and identity(a) == plan["registered"][i])
            if i in allowed
            else a is None
            for i, a in enumerate(addresses)
        )
        and len(plan["directions"]) <= 1024
        and plan["directions"]
        == [list(p) for p in sorted({tuple(p) for p in plan["directions"]})]
        and all(
            type(s) is int
            and type(d) is int
            and s in allowed
            and s != d
            and (d in allowed or d == n)
            for s, d in plan["directions"]
        )
        and sorted(set(plan["protected"])) == plan["protected"]
        and all(type(i) is int and i in allowed for i in plan["protected"])
        and len(plan["kept"]) == n + 1
        and all(
            v == sorted(set(v)) and all(re.fullmatch("[0-9a-f]{64}", k) for k in v)
            for v in plan["kept"]
        ),
        "calendar identity, direction or protection mismatch",
    )


def binding(root, local, policy):
    plan = policy["routing"]
    stored = mesh.load(choice(root, policy["accounts"]))
    g.check(
        stored["group"] == local["group"]
        and stored["plan"] == plan
        and plan["proof"] == policy["accounts"],
        "this Mac has not approved the active settings",
    )
    validate(plan, stored["addresses"])
    return dict(local, accounts=stored["addresses"], routing=plan)


def legacy(local, policy):
    """Translate the retired fixed-size pilot once, without granting a single new route."""
    accounts = local["accounts"]
    expanded = "outboundApproval" in local
    g.check(
        len(accounts) == 3
        and digest(accounts) == policy["accounts"]
        and len(set(accounts)) == len(accounts)
        and identity(accounts[0]) == policy["sourceName"],
        "different source or destination",
    )
    if expanded:
        times = sorted([a, b] for a, b, _ in policy["config"]["protected"])
        g.check(
            local["outboundApproval"]
            == digest([local["group"], accounts, digest(times)]),
            "different outbound destinations or protected times",
        )
    return {
        "registered": list(map(identity, accounts)),
        "enabled": list(range(len(accounts))),
        "directions": sorted(
            [[i, j] for i in range(3 if expanded else 2) for j in range(3) if i != j]
            + [[0, 3]]
        ),
        "protected": [0, 1, 2] if expanded else [2],
        "revision": 0,
        "kept": [[], [], [], []],
    }


def describe(plan, addresses):
    validate(plan, addresses)
    names = [*addresses, CLOUD]
    return {
        "calendars": [names[i] for i in plan["enabled"]],
        "directions": [[names[s], names[d]] for s, d in plan["directions"]],
        "protected": [names[i] for i in plan["protected"]],
    }


def compile_choices(old, values):
    g.check(
        isinstance(values, dict)
        and set(values) == {"calendars", "directions", "protected"},
        "select calendars, directions and protected destinations",
    )
    calendars = values["calendars"]
    g.check(
        isinstance(calendars, list)
        and all(email_ok(x) for x in calendars)
        and len(calendars) == len(set(calendars)),
        "use distinct primary addresses",
    )
    ids = old["registered"].copy()
    for entry in sorted(calendars):
        if identity(entry) not in ids:
            ids.append(identity(entry))
    by_id = {identity(x): x for x in calendars}
    addresses = [by_id.get(k) for k in ids]
    lookup = {a: i for i, a in enumerate(addresses) if a}
    n = len(ids)
    g.check(
        isinstance(values["directions"], list)
        and all(
            isinstance(p, list)
            and len(p) == 2
            and p[0] in lookup
            and p[0] != p[1]
            and (p[1] == CLOUD or p[1] in lookup)
            for p in values["directions"]
        ),
        "choose different connected calendars for each direction",
    )
    g.check(
        isinstance(values["protected"], list)
        and all(a in lookup for a in values["protected"]),
        "choose a connected Google destination for reservations",
    )
    routes = sorted(
        [lookup[s], n if d == CLOUD else lookup[d]] for s, d in values["directions"]
    )
    protected = sorted(lookup[x] for x in values["protected"])
    frozen = copy.deepcopy(old["kept"])
    frozen[-1:-1] = [[] for _ in range(n - len(old["registered"]))]
    plan = {
        "registered": ids,
        "enabled": sorted(lookup.values()),
        "directions": routes,
        "protected": protected,
        "revision": old["revision"] + 1,
        "kept": frozen,
    }
    validate(plan, addresses)
    return plan, addresses


def destinations(plan):
    return set(plan["protected"]) | {dst for _, dst in plan["directions"]}


def used(plan):
    n = len(plan["registered"])
    return (destinations(plan) | {src for src, _ in plan["directions"]}) - {n}


def report(plan):
    # No addresses, event identity, protected time or policy secret in health.
    return {
        "revision": plan["revision"],
        "calendars": len(plan["registered"]),
        "directions": plan["directions"],
        "protected": plan["protected"],
    }


def expand(journal, plan):
    result = copy.deepcopy(journal)
    policy = result["policy"]
    policy["routing"] = plan
    policy["accounts"] = plan.get("proof", "")
    while len(result["google"]) < len(plan["registered"]):
        result["google"].append({"owned": {}, "absent": {}, "generation": {}})
        for k in ("before", "series"):
            policy[k].append({})
    return result


def preview(worker, local, session, old, values):
    """Read each proposed provider without acquiring a lease or issuing a write."""
    jobs = session["jobs"]
    g.check(
        local.get("destination"),
        "verify the existing device calendar before changing settings",
    )
    now = session["now"]
    plan, addresses = compile_choices(old, values)
    trial = expand(jobs["journal"], plan)
    n = len(addresses)
    cfg, states, zone = worker.bind(
        trial, dict(local, accounts=addresses, routing=plan)
    )
    # Check every explicitly selected account for ownership once on each Mac.
    services = worker.connect(dict(local, accounts=addresses), zone)
    view = mesh.read_window(services, zone, now, selected=plan["enabled"])
    g.check(len(view) == n, "provider registry mismatch")
    g.check(
        not worker.guard.annotate(view, cfg, trial, jobs.get("safety", {}), zone, now),
        "compare only: another service may be writing",
    )
    old_n = len(old["registered"])

    def incoming(graph, dst):
        return {s for s, d in graph["directions"] if d == dst}

    sources = mesh.originals(view, cfg, zone, now)
    for i, state in enumerate(states):
        removed = i < old_n and (
            incoming(old, i) - incoming(plan, i)
            or (i in old["protected"] and i not in plan["protected"])
        )
        # Freeze only holds no longer explained by an active source. A
        # surviving route must continue tracking its own future cancellations.
        demanded = {key for _, _, key in mesh.relevant(cfg, sources, i, now)}
        previous = set(plan["kept"][i])
        plan["kept"][i] = sorted(
            worker.sha(k.encode())
            for k, rec in state["owned"].items()
            if rec["span"][1] > now
            and k.rsplit(".", 1)[0] not in demanded
            and (removed or worker.sha(k.encode()) in previous)
        )
    if incoming(old, old_n) - incoming(plan, n) or plan["kept"][n]:
        remaining = {
            worker.original_key(addresses[i], eid)
            for i in incoming(plan, n)
            for eid in view[i][0]
        }
        retained = set(plan["kept"][n])
        if incoming(old, old_n) - incoming(plan, n):
            retained.update(trial["personal"]["receipts"])
        plan["kept"][n] = sorted(retained - remaining)
    _, ops = worker.inspect_google(view, trial, cfg, states, services, zone, now)
    checked = dict(local, accounts=addresses, routing=plan)
    apple = worker.personal_preview(checked, trial, view, zone, now)
    g.check(
        not any(m or r for _, m, r in ops.values())
        and all(c["action"] == "create" for c in apple["changes"])
        and not apple["delayed"]
        and not apple["review"],
        "wait for a clean pass or review existing blocks before changing settings",
    )
    # The approval binds the account graph, exceptions, authority generation
    # and proposed operations. It survives a check-in but not a different plan.
    impacts = [
        sorted((i, creates) for i, (creates, _, _) in ops.items()),
        apple["changes"],
    ]
    plan["proof"] = digest(
        [
            "settings-v1",
            local["group"],
            jobs["generation"],
            jobs["journal"]["policy"]["accounts"],
            worker.route_pin(cfg),
            plan,
            impacts,
        ]
    )
    return (
        plan,
        addresses,
        {
            "additions": sum(len(c) for c, _, _ in ops.values())
            + len(apple["changes"]),
            "preserved": sum(map(len, plan["kept"])),
            "directions": len(plan["directions"]),
            "protected": len(plan["protected"]),
            "deletions": 0,
        },
    )


def control(worker, local, bridge, request):
    action = request["action"]
    if action == "sign-in":
        address = request["calendar"]
        g.check(
            local["access"] == "native" and email_ok(address),
            "use the signed-in Google connector on this Mac",
        )
        return worker.check_access(dict(local, accounts=[address]), True)
    snap = bridge.call("inspect")
    j = snap["jobs"]
    g.check(j and j["home"] == local["home"], "different pair")
    policy = j["journal"]["policy"]
    if "routing" in policy:
        local = binding(worker.ROOT, local, policy)
        old = local["routing"]
    else:
        old = legacy(local, policy)
    if action in (
        "review",
        "classify",
        "pause-writes",
        "agenda",
        "preview-batch",
        "approve-batch",
    ):
        return worker.guard.control(worker, local, bridge, snap, old, request)
    proposal = j.get("proposal")
    if proposal and proposal["until"] <= snap["now"]:
        proposal = None
    if action == "show":
        current = describe(old, local["accounts"])
        result = {
            "settings": current,
            "native": local.get("access") == "native",
            "revision": old["revision"],
            "pending": bool(proposal),
        }
        if proposal:
            plan = proposal["plan"]
            lookup = {identity(a): a for a in local["accounts"] if a}
            addresses = [
                lookup.get(k) if i in plan["enabled"] else None
                for i, k in enumerate(plan["registered"])
            ]
            result.update(
                mine=proposal["by"] == local["device"],
                expires=proposal["until"],
                approval=plan["proof"],
                unknown=sum(not addresses[i] for i in plan["enabled"]),
            )
            if not result["unknown"]:
                result["suggested"] = describe(plan, addresses)
        return result
    if action == "cancel":
        g.check(
            proposal and proposal["plan"]["proof"] == request["approval"],
            "proposal changed",
        )
        bridge.call("cancel_configuration", proof=request["approval"])
        return {"cancelled": True}
    g.check(
        action in ("preview", "approve")
        and j["active"]
        and not j["running"]
        and not j["pending"]
        and j["expires"] > snap["now"],
        "wait for an idle, active pair",
    )
    g.check(
        not proposal or proposal["by"] != local["device"], "review on the other Mac"
    )
    plan, addresses, impact = preview(worker, local, snap, old, request["settings"])
    g.check(
        not proposal or plan == proposal["plan"],
        "the other Mac must see the same change and effects",
    )
    result = {
        "impact": impact,
        "approval": plan["proof"],
        "accept": bool(proposal),
        "revision": old["revision"],
    }
    if action == "preview":
        return result
    g.check(
        request.get("approval") == plan["proof"]
        and request.get("accept") is bool(proposal),
        "preview has changed",
    )
    path = choice(worker.ROOT, plan["proof"])
    record = {"group": local["group"], "plan": plan, "addresses": addresses}
    g.atomic(path, record)
    g.check(mesh.load(path) == record, "settings readback failed")
    updated = bridge.call("configure", plan=plan, accept=bool(proposal))["jobs"]
    if proposal:
        g.check(updated["journal"]["policy"]["routing"] == plan, "unconfirmed settings")
    else:
        g.check(updated["proposal"]["plan"] == plan, "unconfirmed proposal")
    return {"active": bool(proposal), "revision": plan["revision"], "impact": impact}
