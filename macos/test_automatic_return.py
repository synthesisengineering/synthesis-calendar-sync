"""Run the scheduled entry point using a disposable clock, authority and providers."""

import json
import logging
import os
import sys
import tempfile
import unittest
from copy import deepcopy
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import google_direction as g
import google_mesh as mesh
import install_paired
import paired
import test_paired
import update_home_return as updater
from test_google_direction import NOW, event


class Scheduled(unittest.TestCase):
    def setUp(self):
        self.addCleanup(os.umask, os.umask(0o077))
        self.addCleanup(logging.disable, logging.root.manager.disable)
        fixture = test_paired.Paired()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        self.calendars = fixture.services
        self.now = NOW
        self.sequence = 1
        self.group = "example"
        self.actions = []
        self.cloud = {}
        self.cloud_writes = 0
        self.race = None
        journal = fixture.original
        journal["policy"]["destinationName"] = "d" * 64
        self.jobs = {
            "home": "home",
            "origin": "travel",
            "holder": "home",
            "active": True,
            "running": False,
            "generation": 23,
            "expires": NOW + 900,
            "pending": None,
            "journal": journal,
        }
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        binary = root / "fake"
        binary.write_bytes(b"offline")
        self.enterContext(patch.object(paired, "BIN", binary))
        self.enterContext(patch.object(paired.subprocess, "run", self.authority))
        self.enterContext(patch.object(paired.time, "time", lambda: self.now))
        self.wait = self.enterContext(patch.object(paired.time, "sleep"))
        self.enterContext(patch.object(paired, "solo_disabled"))
        self.connect = self.enterContext(
            patch.object(paired, "connect", return_value=self.calendars)
        )
        self.enterContext(patch.object(paired, "apple", self.apple))
        self.enterContext(patch.object(sys, "argv", ["paired.py", "sync"]))
        self.enterContext(patch("builtins.print"))
        self.roots = {}
        for device in ("home", "travel"):
            folder = self.roots[device] = root / device
            folder.mkdir()
            g.atomic(
                folder / "local.json",
                dict(
                    fixture.local,
                    device=device,
                    home="home",
                    profile=device,
                    group=self.group,
                    bridgeHash=paired.sha(binary.read_bytes()),
                    destination=device[0] * 32,
                    automaticHandback=device == "home",
                ),
            )

    def authority(self, command, *, input, **kwargs):
        # Intercept only the test binary. Every other process would fail the test.
        self.assertEqual(command[0], str(paired.BIN))
        self.assertEqual(command[-2:], ["coordination", "workers"])
        device = command[3]
        self.assertIn(device, self.roots)
        request = json.loads(input)
        action = request["action"]
        op = action["op"]
        j = self.jobs
        if op == "handback" and self.race == "cas":
            self.sequence += 1
            j["running"] = True
        if op != "inspect":
            if request["sequence"] != self.sequence:
                return SimpleNamespace(returncode=1)
            self.sequence += 1
            self.actions.append((device, op))
            if op == "approve_batch":
                j.setdefault("safety", {})["bulk"] = {
                    "ops": action["ops"],
                    "until": self.now + 600,
                    "generation": j["generation"],
                }
            elif op == "missing":
                ex = j.setdefault("safety", {}).setdefault("exceptions", {})
                k = action["key"]
                if k in ex:
                    del ex[k]
                else:
                    dst = action["target"]
                    slot = action["slot"]
                    state = j["journal"]["google"][dst]
                    self.assertEqual(state["owned"].pop(slot), action["record"])
                    state["generation"][slot] = state["generation"].get(slot, 0) + 1
                    if action["decision"] == "suppress":
                        ex[k] = [dst, slot, action["record"]["span"]]
            elif op == "review":
                choices = j.setdefault("safety", {}).setdefault("choices", {})
                if action["decision"] == "undo":
                    del choices[action["key"]]
                else:
                    choices[action["key"]] = action["decision"]
            elif op == "hold_writes":
                j.setdefault("safety", {})["paused"] = action["paused"]
                j.update(active=not action["paused"])
            elif op == "begin":
                self.assertIsNone(j["pending"])
                if self.now >= j["expires"]:
                    j.update(
                        holder=device,
                        generation=j["generation"] + 1,
                        expires=self.now + 900,
                        running=False,
                    )
                self.assertFalse(j["running"])
                self.assertEqual(j["holder"], device)
                j["running"] = True
            elif op == "handback":
                self.assertEqual((device, j["holder"]), ("home", "travel"))
                self.assertFalse(j["running"])
                self.assertIsNone(j["pending"])
                j.update(
                    holder=device,
                    generation=j["generation"] + 1,
                    expires=self.now + 900,
                )
            else:
                self.assertTrue(j["running"])
                self.assertEqual(device, j["holder"])
                self.assertLess(self.now, j["expires"])
                if op == "issue":
                    self.assertIsNone(j["pending"])
                    j["pending"] = action["intent"]
                elif op == "confirm":
                    self.assertIsNotNone(j["pending"])
                    j.update(journal=action["journal"], pending=None)
                else:
                    self.assertEqual(op, "finish")
                    j.get("safety", {}).pop("bulk", None)
                    self.assertIsNone(j["pending"])
                    j.update(
                        journal=action["journal"], expires=self.now + 900, running=False
                    )
        status = {
            "holder": j["holder"],
            "generation": j["generation"],
            "observing": not j["active"],
            "expires": j["expires"],
            "pending": int(j["pending"] is not None),
            "role": "writer"
            if device == j["holder"] and self.now < j["expires"]
            else "standby",
        }
        response = {
            "jobs": j,
            "status": status,
            "sequence": self.sequence,
            "now": self.now,
            "group": self.group,
            "device": device,
        }
        return SimpleNamespace(returncode=0, stdout=json.dumps(response).encode())

    def apple(self, local, data):
        changes = [
            {
                "target": 3,
                "action": "create",
                "slot": row["key"],
                "period": row["period"],
            }
            for row in data["rows"]
            if row["key"] not in self.cloud
        ]
        if "intent" in data:
            change = changes.pop(0)
            if "routing" in self.jobs["journal"]["policy"]:
                change["provider"] = "icloud"
            self.assertEqual(change, data["intent"])
            self.assertEqual(change, self.jobs["pending"])
            self.assertEqual(data["sequence"], self.sequence)
            self.cloud_writes += 1
            self.cloud[change["slot"]] = {
                "local": "",
                "uid": paired.pin(change),
                "period": change["period"],
            }
        if self.race == "renew":
            self.sequence += 1
            self.jobs["expires"] += 300
        if self.race == "slow":
            self.now += 241
        return {
            "receipts": deepcopy(self.cloud),
            "changes": changes,
            "delayed": 0,
            "review": int(self.race == "review"),
            "verified": "intent" in data,
            "destination": local["destination"],
        }

    def settings(self, action, **kw):
        local = mesh.load(self.roots["home"] / "local.json")
        return paired.settings.control(
            paired, local, paired.Bridge(local), dict(action=action, **kw)
        )

    def tick(self, device, *, fail=False):
        root = self.roots[device]
        with patch.object(paired, "ROOT", root):
            code = paired.main()
        report = mesh.load(root / "status.json")
        self.assertEqual((code, report["mode"]), (int(fail), "sync"), report)
        return report

    def decide(self, item, action):
        return self.settings(
            "classify",
            id=item["id"],
            decision=action,
            issued=item["issued"],
            proof=item["proofs"][action],
        )

    def managed_fixture(self):
        self.calendars[1].items["office"] = event("office", 500, 550)
        self.assertEqual(self.tick("home")["writes"], 2)
        state = self.jobs["journal"]["google"][0]
        slot, rec = next(
            (key, r)
            for key, r in state["owned"].items()
            if g.stamp(r["span"][0]) == event("office", 500, 550)["start"]["dateTime"]
        )
        return state, slot, self.calendars[0].items[rec["id"]]

    def test_changed_hold_stays_independent_and_only_uncovered_interval_is_replaced(
        self,
    ):
        _, _, item = self.managed_fixture()
        item.update(
            etag="human",
            summary="Private human change",
            end=event("x", 500, 525)["end"],
        )
        before = deepcopy(item)
        [case] = self.settings("review")["items"]
        self.assertEqual((case["kind"], case["gap_minutes"]), ("changed", 25))
        self.assertNotIn(item["summary"], json.dumps(case))
        self.assertEqual(set(case["proofs"]), {"independent", "replace"})
        self.assertEqual(self.tick("home")["writes"], 0)
        with self.assertRaises(g.Halt):
            self.decide(case, "independent")
        self.decide(self.settings("review")["items"][0], "independent")
        self.assertEqual(self.tick("home")["writes"], 0)
        self.decide(self.settings("review")["items"][0], "undo")
        [case] = self.settings("review")["items"]
        item["etag"] = "later"
        with self.assertRaises(g.Halt):
            self.decide(case, "replace")
        item["etag"] = "human"
        self.decide(case, "replace")
        self.assertEqual(self.tick("home")["writes"], 1)
        self.assertEqual(self.tick("home")["writes"], 0)
        self.assertEqual(item, before)
        self.assertEqual(self.settings("review")["items"][0]["gap_minutes"], 0)
        self.assertTrue(
            any(
                x["start"] == item["end"] and x["end"] == event("x", 525, 550)["end"]
                for x in self.calendars[0].items.values()
            )
        )

    def test_unversioned_changed_record_is_visible_without_authority(self):
        _, _, item = self.managed_fixture()
        item.pop("etag")
        [case] = self.settings("review")["items"]
        self.assertEqual(case["kind"], "changed")
        self.assertIn("blocked", case)
        self.assertNotIn("proofs", case)
        self.assertEqual(self.tick("home")["writes"], 0)

    def test_duplicate_requires_two_independent_receipts_and_unchanged_survivor(self):
        from test_google_direction import ZONE

        state, slot, first = self.managed_fixture()
        key = slot.split(".")[0] + ".31"
        account = self.calendars[0].name
        writer = mesh.token(self.jobs["journal"]["policy"]["config"], 0, "writer")
        eid = "5c5" + g.digest(writer, "id", key, "0")
        span = state["owned"][slot]["span"]
        rec = state["owned"][key] = {
            "id": eid,
            "span": span,
            "etag": "second",
            "tag": g.bound_tag(writer, account, eid, key, "0", span),
        }
        self.calendars[0].items[eid] = dict(
            g.body(rec),
            etag="second",
            status="confirmed",
            creator={"email": account},
            organizer={"email": account},
        )
        self.assertEqual(
            g.recover_tag(writer, account, self.calendars[0].items[eid], key, ZONE), rec
        )
        [case] = self.settings("review")["items"]
        self.assertEqual((case["kind"], case["gap_minutes"]), ("duplicate", 0))
        self.assertIn("retire", case["proofs"])
        self.assertEqual(self.tick("home")["writes"], 0)
        first["etag"] = "changed"
        with self.assertRaises(g.Halt):
            self.decide(case, "retire")
        first["etag"] = "new"
        self.decide(self.settings("review")["items"][0], "retire")
        self.assertEqual(self.tick("home")["writes"], 0)
        self.now += 601
        self.assertEqual(self.tick("home")["writes"], 1)
        self.assertNotIn(eid, self.calendars[0].items)
        self.assertIn(first["id"], self.calendars[0].items)
        self.assertTrue(
            set(case["verify"]).issubset(self.settings("review")["verified"])
        )
        self.assertEqual(self.tick("home")["writes"], 0)

    def test_icloud_delay_uses_the_receipt_and_never_infers_permission(self):
        period = {"start": self.now + 3600, "end": self.now + 7200, "day": False}
        cloud = {
            "receipts": {"pending": {"period": period, "missingSince": self.now - 5}},
            "review": 0,
            "delayed": 1,
            "busy": [[period["start"], period["end"]]],
        }
        with patch.object(paired, "personal_preview", return_value=cloud):
            [case] = self.settings("review")["items"]
            self.assertEqual((case["kind"], case["calendar"]), ("checking", "iCloud"))
            self.assertNotIn("proofs", case)
            self.assertEqual(case["start"], g.stamp(period["start"]))
            cloud["receipts"] = {}
            report = self.settings("review")
            self.assertTrue(report["errors"])
            self.assertFalse(report["items"])
        self.assertFalse(self.actions)

    def test_icloud_cases_require_complete_evidence_and_reopen_on_change(self):
        row = event("apple-source", 340, 370)
        self.calendars[0].items[row["id"]] = row
        address = mesh.load(self.roots["home"] / "local.json")["accounts"][0]
        source_key = paired.original_key(address, row["id"])
        start = g.timestamp(row["start"]["dateTime"])
        end = g.timestamp(row["end"]["dateTime"])
        detail = {
            "source": paired.sha(("apple-source/1/" + source_key).encode()),
            "occurrence": "d" * 64,
            "revision": "e" * 64,
            "reason": "overlap",
            "period": {"start": start, "end": end, "day": False},
        }
        cloud = {
            "receipts": {},
            "review": 1,
            "delayed": 0,
            "reviewItems": [detail],
            "busy": [[start, start + 900]],
        }
        with patch.object(paired, "personal_preview", return_value=cloud):
            page = self.settings("agenda", days=3, owner_details=True)
            [case] = page["review_queue"]["items"]
            original = next(e for e in page["items"] if e["start"] == g.stamp(start))
            self.assertEqual(case["source_id"], original["id"])
            self.assertEqual((case["kind"], case["gap_minutes"]), ("icloud-review", 15))
            self.assertEqual(page["review_queue"]["unique_minutes"], 15)
            self.assertNotIn("proofs", case)
            self.assertNotIn(source_key, json.dumps(case))
            self.assertNotIn(detail["source"], json.dumps(case))
            cloud["busy"].append([start + 900, end])
            [covered] = self.settings("review")["items"]
            self.assertEqual((covered["gap_minutes"], covered["id"]), (0, case["id"]))
            self.assertNotEqual(covered["revision"], case["revision"])
            row["etag"] = "revised"
            [changed] = self.settings("review")["items"]
            self.assertNotEqual(changed["revision"], covered["revision"])
            for count, records in [
                (1, None),
                (1, []),
                (2, [detail, detail]),
                (1, [dict(detail, source="0" * 64)]),
                (1, [dict(detail, reason="unknown")]),
                (1, [dict(detail, period=dict(detail["period"], end=end + 60))]),
            ]:
                cloud.update(review=count, reviewItems=records)
                report = self.settings("review")
                self.assertTrue(report["errors"])
                self.assertFalse(report["items"])
        self.assertFalse(self.actions)
        self.assertEqual(self.cloud_writes, 0)

    def test_risk_totals_union_intersecting_reservations_on_each_destination(self):
        self.calendars[1].items["first"] = event("first", 300, 330, summary="Hold")
        self.calendars[1].items["second"] = event("second", 315, 345, summary="Hold")
        result = self.settings("review")
        self.assertEqual(
            (
                result["unresolved"],
                result["affected_calendars"],
                result["unique_minutes"],
                result["gap_minutes"],
            ),
            (2, 2, 45, 90),
        )

    def test_bulk_reviews_compare_every_member_before_submitting(self):
        for i in range(3):
            self.calendars[1].items[str(i)] = event(
                str(i), 300 + i * 60, 345 + i * 60, summary="Hold"
            )
        a, b, c = self.settings("review")["items"]
        selected = [
            {
                "id": x["id"],
                "issued": x["issued"],
                "proof": x["proofs"]["local"],
                "decision": "local",
            }
            for x in [a, c]
        ]

        def commit(rows):
            return self.settings(
                "classify", issued=a["issued"], decision="local", selected=rows
            )

        with self.assertRaises(g.Halt):
            commit([selected[0], selected[0]])
        self.calendars[1].items["2"]["etag"] = "changed"
        with self.assertRaises(g.Halt):
            commit(selected)
        self.assertFalse(self.actions)
        self.calendars[1].items["2"]["etag"] = "initial"
        self.assertEqual(len(commit(selected)["selected"]), 2)
        choices = self.jobs["safety"]["choices"]
        self.assertEqual(choices, {a["id"]: "local", c["id"]: "local"})
        self.assertNotIn(b["id"], choices)
        with self.assertRaises(g.Halt):
            commit(selected)

    def test_review_from_event_counts_distinct_time_and_binds_each_destination(self):
        # At 11am local, one existing quarter-hour already covers Personal.
        self.calendars[1].items["solo"] = event("solo", 180, 210, summary="Hold")
        self.calendars[0].items["part"] = event("part", 180, 195, summary="Personal")
        page = self.settings("agenda", days=3, owner_details=True)
        item = next(x for x in page["review_queue"]["items"] if x["title"] == "Hold")
        self.assertEqual(
            item["id"], next(e["id"] for e in page["items"] if e["title"] == "Hold")
        )
        self.assertEqual((item["gap_minutes"], item["unique_minutes"]), (45, 30))
        self.assertEqual(sorted(x["minutes"] for x in item["destinations"]), [15, 30])
        for dest in item["destinations"]:
            self.assertEqual(
                (dest["creator"], dest["organizer"], dest["title"], dest["visibility"]),
                (dest["calendar"], dest["calendar"], "Busy", "Private"),
            )
        self.assertFalse(self.actions)
        with self.assertRaises(g.Halt):
            self.settings(
                "classify",
                id=item["id"],
                decision="local",
                issued=item["issued"],
                proof=item["proofs"]["original"],
            )
        with self.assertRaises(g.Halt):
            self.settings("classify", id=item["id"], decision="original")
        self.calendars[0].items["part"]["etag"] = "different"
        with self.assertRaises(g.Halt):
            self.decide(item, "original")
        self.calendars[0].items["part"]["etag"] = "initial"
        self.jobs["generation"] += 1
        with self.assertRaises(g.Halt):
            self.decide(item, "original")
        self.jobs["generation"] -= 1
        self.now += 181
        with self.assertRaises(g.Halt):
            self.decide(item, "original")
        self.assertFalse(self.actions)

    def test_standby_can_answer_but_only_owner_writes(self):
        self.calendars[1].items["manual"] = event("manual", 420, 450, summary="Hold")
        travel = mesh.load(self.roots["travel"] / "local.json")

        def request(action, **kw):
            return paired.settings.control(
                paired, travel, paired.Bridge(travel), dict(action=action, **kw)
            )

        [item] = request("review")["items"]
        with self.assertRaises(g.Halt):
            self.decide(item, "original")
        req = {
            "id": item["id"],
            "decision": "original",
            "issued": item["issued"],
            "proof": item["proofs"]["original"],
        }
        before = deepcopy([s.items for s in self.calendars])
        self.assertEqual(request("classify", **req)["state"], "waiting")
        with self.assertRaises(g.Halt):
            request("classify", **req)
        self.assertEqual(before, [s.items for s in self.calendars])
        self.assertEqual(self.tick("home")["writes"], 2)
        for _ in range(100):
            self.assertEqual(self.tick("home")["writes"], 0)
        [done] = request("review")["items"]
        self.assertEqual((done["decision"], done["gap_minutes"]), ("original", 0))

    def test_incomplete_suspended_or_busy_snapshots_cannot_authorize_actions(self):
        self.calendars[1].items["ambiguous"] = event(
            "ambiguous", 420, 450, summary="Hold"
        )
        for k, v in (
            ("running", True),
            ("pending", {"uncertain": True}),
            ("active", False),
        ):
            original = self.jobs[k]
            self.jobs[k] = v
            [item] = self.settings("review")["items"]
            self.assertNotIn("proofs", item)
            self.jobs[k] = original
        self.calendars[1].items["ambiguous"]["locked"] = True
        [item] = self.settings("review")["items"]
        self.assertNotIn("proofs", item)
        self.calendars[1].items["ambiguous"]["attendeesOmitted"] = True
        with self.assertRaisesRegex(g.Halt, "incomplete event list"):
            self.settings("review")
        self.assertFalse(self.actions)

    def test_browsing_cannot_expand_the_scheduled_scope(self):
        self.calendars[1].items["distant"] = event(
            "distant",
            60 * 24 * 54,
            60 * 24 * 54 + 45,
            organizer={"self": True, "email": self.calendars[1].name},
        )
        before = deepcopy(self.jobs)
        page = self.settings(
            "agenda", days=44, owner_details=True, **{"from": "2027-04-25"}
        )
        self.assertTrue(page["items"])
        self.assertTrue(
            all(not e.get("details", {}).get("control") for e in page["items"])
        )
        self.assertEqual(self.jobs, before)
        self.assertFalse(self.actions)
        with self.assertRaises(g.Halt):
            self.settings("agenda", days=45)

    def test_requested_manual_decision_rechecked_on_every_calendar(self):
        from test_google_direction import ZONE

        hold = event("human", 400, 445, summary="Hold")
        self.calendars[0].items["human"] = hold
        result = self.tick("home")
        self.assertEqual(
            (result["writes"], result["unresolved"], result["gap_minutes"]), (0, 1, 135)
        )
        [item] = self.settings("review")["items"]
        self.assertEqual(len(item["gaps"]), 3)
        self.decide(item, "local")
        self.assertEqual(self.tick("home")["writes"], 0)
        agenda = self.settings("agenda", days=3)
        held = next(x for x in agenda["items"] if x["title"] == "Hold")
        self.assertTrue(held["exclude_from_agenda"])
        self.decide(self.settings("review")["items"][0], "undo")
        self.decide(self.settings("review")["items"][0], "original")
        self.assertEqual(self.tick("home")["writes"], 3)
        self.assertEqual(self.tick("home")["writes"], 0)
        agenda = self.settings("agenda", days=3)
        human = next(x for x in agenda["items"] if x["title"] == "Hold")
        self.assertEqual(len(human["copies"]), 3)
        self.assertTrue(
            all(x["verified"] and x["title"] == "Busy" for x in human["copies"])
        )
        self.assertEqual(len({x["endpoint"] for x in human["copies"]}), 3)
        hold["etag"] = "edited"
        with self.assertRaises(g.Halt):
            self.decide(item, "original")
        [revised] = self.settings("review")["items"]
        self.assertIsNone(revised["decision"])
        self.assertNotEqual(revised["id"], item["id"])
        self.assertEqual(g.period(hold, ZONE), g.period(event("test", 400, 445), ZONE))
        self.assertNotIn("Hold", json.dumps(self.jobs))

    def test_actual_timer_full_mesh_one_hundred_times_then_key_loss(self):
        for root in self.roots.values():
            local = mesh.load(root / "local.json")
            cfg = self.jobs["journal"]["policy"]["config"]
            local["outboundApproval"] = paired.pin(
                [local["group"], local["accounts"], paired.route_pin(cfg)]
            )
            g.atomic(root / "local.json", local)
        self.tick("home")
        original = event("advisory", 360, 420, summary="Advisory meeting")
        self.calendars[2].items["advisory"] = original
        self.assertEqual(self.tick("home")["writes"], 2)
        stable = deepcopy([s.items for s in self.calendars])
        for _ in range(99):
            self.assertEqual(self.tick("home")["writes"], 0)
        self.assertEqual(stable, [s.items for s in self.calendars])
        self.assertEqual(self.cloud_writes, 0)
        for state in self.jobs["journal"]["google"]:
            state["owned"].clear()

        def meeting():
            return next(
                e
                for e in self.settings("agenda", days=3)["items"]
                if e["title"] == "Advisory meeting"
            )

        children = meeting()["copies"]
        self.assertEqual(len(children), 2)
        self.assertTrue(all(c["evidence"] == "verified_marker" for c in children))
        self.jobs["journal"]["policy"]["config"]["key"] = "cd" * 32
        self.assertFalse(meeting()["copies"])
        self.tick("home", fail=True)
        self.assertEqual(stable, [s.items for s in self.calendars])

    def test_only_exact_reviewed_marker_is_exempt(self):
        from test_google_direction import ZONE
        from test_google_mesh import block

        hold = block("echo", 460, 520)
        self.calendars[2].items["echo"] = hold
        cfg = self.jobs["journal"]["policy"]["config"]
        cfg["reviewed_copy"] = [2, mesh.token(cfg, 2, "echo"), *g.period(hold, ZONE)]
        self.assertEqual(self.settings("review")["coexistence"], 0)
        self.assertEqual(self.tick("home")["writes"], 0)
        self.calendars[2].items["echo"] = block("echo", 460, 525)
        self.assertEqual(self.settings("review")["coexistence"], 1)
        self.calendars[2].items["echo"] = hold
        self.calendars[2].items["new"] = block("new", 460, 520)
        self.assertEqual(self.settings("review")["coexistence"], 1)
        self.assertEqual(self.actions, [("home", "begin"), ("home", "finish")])
        self.assertEqual(self.cloud_writes, 0)

    def test_owner_details_are_local_and_only_on_the_original(self):
        record = event(
            "roundtable",
            460,
            520,
            organizer={"email": "chair@example.org"},
            attendees=[
                {"self": True, "email": "a@example.org", "responseStatus": "accepted"},
                {
                    "displayName": "Guest",
                    "email": "guest@example.org",
                    "responseStatus": "tentative",
                    "optional": True,
                },
            ],
            description='<p>Roadmap &amp; next steps</p><a href="https://example.org/one">Agenda</a><script>private-wrong</script><img src="https://tracker.invalid/t"><a href="javascript:run()">bad</a>',
            attachments=[
                {"title": "Summary", "fileUrl": "https://example.org/file"},
                {"title": "Blocked", "fileUrl": "file:///tmp/unsafe"},
            ],
        )
        self.calendars[0].items["roundtable"] = record
        self.tick("home")
        before = deepcopy(self.jobs)
        pages = self.settings("agenda", days=3, owner_details=True)
        [row] = [
            x
            for x in pages["items"]
            if x.get("details", {}).get("organizer") == "chair@example.org"
        ]
        info = row["details"]
        self.assertEqual(
            [p["response"] for p in info["guests"]], ["accepted", "tentative"]
        )
        self.assertIn("Roadmap & next steps", info["notes"])
        self.assertNotIn("private-wrong", info["notes"])
        self.assertEqual(info["links"], ["https://example.org/one"])
        self.assertEqual(info["files"][0]["url"], "https://example.org/file")
        self.assertIsNone(info["files"][1]["url"])
        self.assertTrue(row["copies"])
        for output in (row["copies"], self.settings("agenda", days=3), self.jobs):
            self.assertNotIn("guest@example.org", json.dumps(output))
            self.assertNotIn("Roadmap & next steps", json.dumps(output))
            self.assertNotIn("https://example.org/file", json.dumps(output))
        self.assertEqual(before, self.jobs)
        self.assertNotIn("details", record)

    def test_marked_history_is_grouped_only_in_the_owner_view(self):
        from test_google_mesh import block

        self.calendars[2].items["echo"] = block("echo", 460, 520)
        self.calendars[0].items["day"] = event(
            "day",
            460,
            520,
            location="Room 1",
            htmlLink="https://calendar.google.com/calendar/event?eid=example",
            conferenceData={
                "entryPoints": [
                    {"entryPointType": "video", "uri": "https://example.org/join"}
                ]
            },
        )
        rows = self.settings("agenda", days=5)["items"]
        original = next(x for x in rows if x.get("location") == "Room 1")
        self.assertEqual(original["video"], "https://example.org/join")
        self.assertTrue(original["open_url"].startswith("https://calendar.google.com/"))
        [child] = [
            c
            for c in original["copies"]
            if c["evidence"] == "historical_block_same_time"
        ]
        self.assertFalse(child["verified"])
        self.assertNotIn("video", child)
        self.assertNotIn("location", child)
        self.assertNotIn("open_url", child)
        self.calendars[1].items["other"] = event("other", 460, 520)
        self.assertTrue(
            any(
                e["evidence"] == "notion" and e["standalone_copy"]
                for e in self.settings("agenda", days=5)["items"]
            )
        )
        self.assertEqual(self.settings("review")["coexistence"], 1)
        self.assertFalse(self.actions)

    def test_owner_day_groups_reviewed_and_historical_coverage_without_writes(self):
        from test_google_mesh import block

        # Two destination calendars, two adjacent originals, partial coverage
        # and overlapping historical blocks. All people and times are invented.
        originals = [(300, 355), (425, 495), (495, 635), (635, 670), (700, 715)]
        for n, (a, b) in enumerate(originals):
            key = f"appointment-{n}"
            self.calendars[0].items[key] = event(key, a, b, summary=f"Visit {n}")
        for index in (1, 2):
            for n, (a, b) in enumerate(
                [(300, 355), (425, 455), (635, 670), (700, 715)]
            ):
                key = f"local-{index}-{n}"
                self.calendars[index].items[key] = event(key, a, b, summary="Busy")
        holds = [x for x in self.settings("review")["items"] if x["kind"] == "hold"]
        self.assertEqual(len(holds), 8)
        self.jobs["safety"] = {"choices": {x["id"]: "local" for x in holds}}
        policy = self.jobs["journal"]["policy"]
        for index in (1, 2):
            periods = [(455, 530), (550, 565), (550, 565)]
            if index == 2:
                periods.append((455, 530))
            for n, (a, b) in enumerate(periods):
                key = f"history-{index}-{n}"
                row = self.calendars[index].items[key] = block(key, a, b)
                token = mesh.token(policy["config"], index, key)
                policy["before"][index][token] = [
                    g.timestamp(row["start"]["dateTime"]),
                    g.timestamp(row["end"]["dateTime"]),
                    True,
                    True,
                ]
        before = deepcopy([s.items for s in self.calendars])
        before_jobs = deepcopy(self.jobs)
        low = event("boundary", 300, 715)["start"]["dateTime"]
        for root in self.roots.values():
            local = mesh.load(root / "local.json")
            page = paired.settings.control(
                paired,
                local,
                paired.Bridge(local),
                {"action": "agenda", "days": 3, "owner_details": True},
            )
            queue = page["review_queue"]
            rows = [r for r in page["items"] if r["start"] >= low]
            extra = sum(r["title"] == "Busy" for r in rows)
            unresolved = sum(r["start"] >= low for r in queue["history"])
            self.assertEqual((extra, unresolved), (0, 0))
            self.assertEqual(
                [r["title"] for r in rows], [f"Visit {n}" for n in range(5)]
            )
            self.assertEqual(queue["errors"], [])
            self.assertEqual(sum(r["decision"] == "local" for r in queue["items"]), 8)
            children = {c["id"]: c for r in rows for c in r["copies"]}
            self.assertEqual(len(children), 15)
            self.assertEqual(
                sum(c["evidence"] == "covered_local_hold" for c in children.values()), 8
            )
            self.assertTrue(
                all(c["busy"] and not c["verified"] for c in children.values())
            )
            self.assertTrue(
                all(
                    "details" not in c and "open_url" not in c
                    for c in children.values()
                )
            )
            self.assertEqual(
                len(
                    {c["id"] for c in rows[1]["copies"]}
                    & {c["id"] for c in rows[2]["copies"]}
                ),
                3,
            )
        self.assertEqual(before, [s.items for s in self.calendars])
        self.assertEqual(before_jobs, self.jobs)
        self.assertFalse(self.actions)
        self.assertEqual(self.cloud_writes, 0)

    def test_exact_history_precedes_overlap_across_the_whole_review_window(self):
        from test_google_mesh import block

        a, b, c = (s.items for s in self.calendars)
        baseline = {row["id"] for row in self.settings("agenda", days=30)["items"]}
        for day in (1, 5, 18, 23, 26):
            for i, (start, end) in enumerate(((150, 210), (180, 240), (180, 210))):
                key = f"{day}-{i}"
                lo, hi = day * 1440 + start, day * 1440 + end
                a[key] = event(key, lo, hi)
                b[key] = block(key, lo, hi)
                if i != 1:
                    c[key] = block(key, lo, hi)
        before = deepcopy([s.items for s in self.calendars])
        page = self.settings("agenda", days=30, owner_details=True)
        meetings = [p for p in page["items"] if p["id"] not in baseline]
        self.assertEqual(len(meetings), 15)
        self.assertEqual(page["review_queue"]["history"], [])
        children = [c for p in meetings for c in p["copies"]]
        self.assertEqual(len({c["id"] for c in children}), 25)
        self.assertTrue(
            all(c["evidence"] == "historical_block_same_time" for c in children)
        )
        self.assertTrue(all(not c["verified"] for c in children))
        self.assertEqual(before, [s.items for s in self.calendars])
        self.assertFalse(self.actions)

    def test_explicit_display_choices_override_grouping_until_undone(self):
        from test_google_mesh import block

        a, b, _ = (s.items for s in self.calendars)
        baseline = len(self.settings("agenda", days=3)["items"])
        b["older"] = block("older", 415, 435)
        page = self.settings("agenda", days=3, owner_details=True)
        [item] = page["review_queue"]["history"]
        keys = ("id", "calendar", "start", "end", "revision", "title", "reason")
        raw = json.dumps([item.get(k) for k in keys], separators=(",", ":"))
        fp = paired.sha(raw.encode())
        a["visit"] = event("visit", 400, 470)
        self.assertEqual(len(self.settings("agenda", days=3)["items"]), baseline + 1)
        parent = self.roots["home"].parent
        path = parent / ("view-" + "b" * 32 + "-v2.json")
        with patch.object(paired, "ROOT", self.roots["home"]):
            local = mesh.load(paired.ROOT / "local.json")
            local["group"] = self.group = "a" * 64
            g.atomic(paired.ROOT / "local.json", local)
            for choice, count in (
                ("separate", 2),
                ("link", 2),
                ("hide", 2),
                ("undo", 1),
            ):
                g.atomic(path, {"entries": {fp: {"choice": {"action": choice}}}})
                page = self.settings("agenda", days=3, owner_details=True)
                self.assertEqual(len(page["items"]), baseline + count)
                self.assertEqual(len(page["review_queue"]["history"]), count - 1)
            g.atomic(path, {"entries": []})
            self.assertIsNone(paired.guard._view_choices(parent))
            self.assertIn(
                item["id"], [r["id"] for r in self.settings("agenda", days=3)["items"]]
            )
        self.assertFalse(self.actions)
        self.assertEqual(self.cloud_writes, 0)

    def test_covered_hold_reappears_on_gap_overlap_or_change_of_decision(self):
        from test_google_mesh import block

        a, b, c = (s.items for s in self.calendars)
        a["first"] = event("first", 380, 425)
        a["last"] = event("last", 425, 470)
        b["private"] = event("private", 405, 455, summary="Busy")
        [case] = self.settings("review")["items"]
        self.decide(case, "local")
        c["legacy"] = block("legacy", 405, 455)
        policy = self.jobs["journal"]["policy"]
        policy["before"][2][mesh.token(policy["config"], 2, "legacy")] = [
            g.timestamp(c["legacy"][p]["dateTime"]) for p in ("start", "end")
        ] + [True, True]

        def count():
            page = self.settings("agenda", days=3, owner_details=True)
            return sum(
                r["start"] == b["private"]["start"]["dateTime"] and r["title"] == "Busy"
                for r in page["items"]
            )

        self.assertEqual(count(), 0)
        for start in (424, 426):
            a["last"] = event("last", start, 470)
            self.assertEqual(count(), 2)
        for props in (
            {"transparency": "transparent"},
            {"attendees": [{"self": True, "responseStatus": "declined"}]},
            {"status": "cancelled"},
        ):
            a["last"] = event("last", 425, 470, **props)
            self.assertEqual(count(), 2)
        a["last"] = event("last", 425, 470)
        self.assertEqual(count(), 0)
        b["private"]["etag"] = "changed"
        self.assertEqual(count(), 1)
        for field, value in (
            ("attendees", [{"email": "guest@example.invalid"}]),
            ("locked", True),
        ):
            c["legacy"][field] = value
            self.assertEqual(count(), 2)
            del c["legacy"][field]
        c["legacy"]["attendeesOmitted"] = True
        with self.assertRaisesRegex(g.Halt, "incomplete event list"):
            count()
        del c["legacy"]["attendeesOmitted"]
        del a["last"]
        self.assertEqual(count(), 2)
        self.assertEqual(self.cloud_writes, 0)

    def test_busy_title_or_timing_does_not_authorize_grouping(self):
        from test_google_mesh import block

        a, b, c = (s.items for s in self.calendars)
        a["visit"] = event("visit", 400, 470)
        a["same"] = block("same", 410, 435)
        b["unknown"] = event("unknown", 410, 435, summary="Busy")
        c["invitation"] = event(
            "invitation",
            410,
            435,
            summary="Busy",
            organizer={"email": "guest@example.invalid"},
            attendees=[
                {"self": True, "responseStatus": "accepted"},
                {"email": "guest@example.invalid"},
            ],
        )
        page = self.settings("agenda", days=3, owner_details=True)
        kept = [
            r for r in page["items"] if r["start"] == b["unknown"]["start"]["dateTime"]
        ]
        self.assertCountEqual(
            [r["evidence"] for r in kept], ["notion", "review", "original"]
        )
        self.assertFalse(self.actions)

    def test_suspicious_return_keeps_agenda_available_and_prevents_any_send(self):
        from test_google_mesh import block

        self.calendars[2].items["echo"] = block("echo", 460, 520)
        self.calendars[1].items["ok"] = event("ok", 460, 520)
        self.assertIn("compare only", self.tick("home", fail=True)["error"])
        self.assertEqual(self.settings("review")["coexistence"], 1)
        self.assertFalse(self.actions)
        self.assertTrue(self.settings("pause-writes", paused=True)["paused"])
        self.assertTrue(self.tick("home")["observing"])
        self.assertTrue(self.settings("agenda", days=5)["items"])
        del self.calendars[2].items["echo"]
        self.assertFalse(self.settings("pause-writes", paused=False)["paused"])
        self.assertEqual(self.tick("home")["writes"], 2)

    def test_deleted_google_hold_stays_gone_until_explicit_restore(self):
        self.calendars[1].items["keep"] = event("keep", 500, 550)
        self.assertEqual(self.tick("home")["writes"], 2)
        primary = self.calendars[0].items
        marker = next(
            r
            for r in primary.values()
            if g.marker_kind(r) == "paired"
            and r["start"] == event("keep", 500, 550)["start"]
        )
        del primary[marker["id"]]
        self.tick("home", fail=True)
        [item] = self.settings("review")["items"]
        self.assertEqual(item["kind"], "missing")
        self.decide(item, "suppress")
        self.assertEqual(self.tick("home")["writes"], 0)
        self.assertNotIn(marker["id"], primary)
        self.decide(self.settings("review")["items"][0], "restore")
        self.assertEqual(self.tick("home")["writes"], 1)
        self.assertNotIn(marker["id"], primary)
        self.assertEqual(self.tick("home")["writes"], 0)
        self.assertIn("keep", self.calendars[1].items)

    def test_surge_and_independent_input_evidence(self):
        self.assertEqual(self.tick("home")["writes"], 0)
        prior = deepcopy([s.items for s in self.calendars])
        for i in range(50):
            self.calendars[1].items[str(i)] = event(str(i), 500 + 5 * i, 503 + 5 * i)
        self.tick("home", fail=True)
        self.assertEqual(prior[0], self.calendars[0].items)
        self.assertEqual(prior[2], self.calendars[2].items)
        self.assertFalse(self.jobs["pending"])

    def test_invited_busy_differs_from_an_unconfirmed_copy(self):
        values = {
            "summary": "Busy",
            "organizer": {"email": "organizer@example.invalid"},
            "iCalUID": "same",
            "attendees": [
                {"self": True, "responseStatus": "accepted"},
                {"email": "organizer@example.invalid"},
            ],
        }
        for i in (0, 1):
            self.calendars[i].items["guest"] = event("guest", 550, 580, **values)
        self.calendars[1].items["room"] = event("room", 550, 580, summary="Reserved")
        agenda = self.settings("agenda", days=3)
        meeting = next(x for x in agenda["items"] if "invitations" in x)
        self.assertEqual(len(meeting["invitations"]), 1)
        self.assertIn(
            "Reserved", [x["title"] for x in agenda["items"] if x.get("review")]
        )
        self.assertTrue(all(x["title"] == "Busy" for x in meeting["invitations"]))

    def test_finished_split_does_not_block_a_different_destination(self):
        from test_google_direction import START

        personal, work, third = self.calendars
        work.items["long"] = event("long", 180, 1620)
        for i, (a, b) in enumerate(
            ((585, 615), (615, 645), (645, 675), (675, 720), (720, 795))
        ):
            key = f"manual-{i}"
            personal.items[key] = event(key, a, b, summary="Busy")
        self.tick("home")
        original = deepcopy(personal.items)
        self.now = START + 750 * 60
        work.items["new"] = event("new", 1680, 1770)
        personal.items["covered"] = event("covered", 1680, 1770, summary="Busy")
        before = len(third.writes)
        self.assertEqual(self.tick("travel")["writes"], 1)
        self.assertEqual(len(third.writes), before + 1)
        self.assertEqual({k: personal.items[k] for k in original}, original)
        self.assertEqual(self.tick("travel")["writes"], 0)
        self.assertTrue(self.tick("home")["handback"])
        self.assertEqual(self.tick("home")["writes"], 0)
        self.assertIsNone(self.jobs["pending"])

    def protect_week(self):
        from test_google_direction import START

        cfg = self.jobs["journal"]["policy"]["config"]
        for j in range(1, 7):
            a = START + j * 86400 + 3600
            name = f"old-{j}"
            k = mesh.token(cfg, 2, name)
            cfg["protected"].append([a, a + 1800, k])
            self.jobs["journal"]["policy"]["before"][2][k] = [a, a + 1800, True, True]
            self.calendars[2].items[name] = event(
                name,
                j * 1440 + 60,
                j * 1440 + 90,
                summary="Busy",
                description="Event blocked with Notion Calendar.",
            )
        for root in self.roots.values():
            local = mesh.load(root / "local.json")
            local["outboundApproval"] = paired.pin(
                [local["group"], local["accounts"], paired.route_pin(cfg)]
            )
            g.atomic(root / "local.json", local)

    def managed_week(self):
        self.protect_week()
        # The approved interval survives retirement of its legacy placeholder.
        for key in ["special", *(f"old-{j}" for j in range(1, 7))]:
            self.calendars[2].items.pop(key)
        # The transfer starts with one protected destination already covered.
        # Recreate its signed receipts before adding the two outbound routes.
        journal = self.jobs["journal"]
        local = mesh.load(self.roots["home"] / "local.json")
        cfg, states, zone = paired.bind(journal, local)
        for a, b, _ in cfg["protected"]:
            slot = mesh.token(cfg, 2, "protected" + str(a)) + ".0"
            g.change(
                states[2],
                self.calendars[2],
                zone,
                "create",
                slot,
                (a, b),
                issue=lambda _: None,
            )
        paired.transfer_back(journal, states)
        preview = self.settings("preview-batch")
        self.assertEqual(preview["count"], 14)
        self.settings("approve-batch", approval=preview["approval"])
        self.assertEqual(self.tick("home")["writes"], 14)
        self.assertTrue(self.tick("travel")["standby"])

    def test_reserved_groups_without_legacy_parent_are_read_only_on_both_macs(self):
        self.managed_week()
        from test_google_mesh import block

        for j in range(20):
            key = f"historic-{j}"
            item = block(key, 300 + j * 15, 315 + j * 15)
            self.calendars[1].items[key] = item
            policy = self.jobs["journal"]["policy"]
            k = mesh.token(policy["config"], 1, key)
            policy["before"][1][k] = [
                g.timestamp(item["start"]["dateTime"]),
                g.timestamp(item["end"]["dateTime"]),
                True,
                True,
            ]
        before = deepcopy([s.items for s in self.calendars])
        snapshot = deepcopy(self.jobs)
        for root in self.roots.values():
            local = mesh.load(root / "local.json")
            page = paired.settings.control(
                paired,
                local,
                paired.Bridge(local),
                {"action": "agenda", "owner_details": True, "days": 30},
            )
            groups = [x for x in page["items"] if x["title"] == "Reserved"]
            self.assertEqual(len(groups), 7)
            members = []
            for parent in groups:
                self.assertTrue(parent["exclude_from_agenda"])
                self.assertFalse(parent["standalone_copy"])
                cases = [parent, *parent["copies"]]
                self.assertEqual({x["calendar"] for x in cases}, set(local["accounts"]))
                for x in cases:
                    self.assertTrue(x["verified"] and x["busy"])
                    self.assertNotIn("details", x)
                    self.assertNotIn("review", x)
                    members.append(x["id"])
            self.assertEqual(len(members), 21)
            self.assertEqual(len(set(members)), 21)
            history = page["review_queue"]["history"]
            self.assertEqual(
                sum(
                    x["evidence"] == "notion"
                    and x["calendar"] == local["accounts"][1]
                    and x["start"] >= g.stamp(NOW + 86400 + 300 * 60)
                    for x in history
                ),
                20,
            )
            self.assertFalse(any(x["id"] in members for x in history))
        self.assertEqual([s.items for s in self.calendars], before)
        self.assertEqual(self.jobs, snapshot)
        self.assertEqual(self.tick("home")["writes"], 0)

    def test_protected_requires_matching_receipts_or_signed_markers_on_each_destination(
        self,
    ):
        self.managed_week()

        def count():
            return sum(
                x["title"] == "Reserved"
                for x in self.settings("agenda", days=30)["items"]
            )

        state = self.jobs["journal"]["google"][1]
        cfg = self.jobs["journal"]["policy"]["config"]
        a, _, _ = cfg["protected"][0]
        key = mesh.token(cfg, 1, "protected" + str(a))
        slot, rec = next(
            (k, v) for k, v in state["owned"].items() if k.startswith(key + ".")
        )
        account = self.calendars[1].items
        item = account.pop(rec["id"])
        self.assertEqual(count(), 6)
        account["manual"] = event("manual", 60, 90, summary="Busy")
        self.assertEqual(count(), 6)
        del account["manual"]
        account[rec["id"]] = dict(item, etag="changed")
        self.assertEqual(count(), 6)
        account[rec["id"]] = item
        self.assertEqual(count(), 7)
        del state["owned"][slot]
        self.assertEqual(count(), 7)
        item["extendedProperties"]["private"][g.TAG] = "v2.invalid"
        self.assertEqual(count(), 6)

    def test_seven_directions_private_exceptions_takeover_and_no_echo(self):
        self.protect_week()
        before = [set(s.items) for s in self.calendars]
        self.assertTrue(self.tick("travel")["thirdOutbound"])
        self.assertIn("rolling", self.tick("home", fail=True)["error"])
        self.assertEqual(before, [set(s.items) for s in self.calendars])
        preview = self.settings("preview-batch")
        self.assertEqual(preview["count"], 14)
        self.settings("approve-batch", approval=preview["approval"])
        result = self.tick("home")
        self.assertTrue(result["thirdOutbound"])
        self.assertEqual(result["writes"], 14)
        for index, c in enumerate(self.calendars):
            new = set(c.items) - before[index]
            self.assertEqual(len(new), 7 if index != 2 else 0)
            for eid in new:
                x = c.items[eid]
                self.assertEqual(
                    (x["summary"], x["visibility"], x["transparency"]),
                    ("Busy", "private", "opaque"),
                )
                self.assertEqual(x["creator"]["email"], c.name)
                self.assertEqual(x["organizer"]["email"], c.name)
                self.assertFalse(
                    set(x)
                    & {
                        "description",
                        "location",
                        "conferenceData",
                        "attendees",
                        "source",
                    }
                )
        self.assertEqual(self.tick("home")["writes"], 0)
        self.now += 901
        self.calendars[2].items["original"] = event(
            "original", 330, 360, summary="Test title", location="Example"
        )
        self.assertEqual(self.tick("travel")["writes"], 2)
        self.assertEqual(self.cloud_writes, 0)
        self.assertTrue(self.tick("home")["handback"])
        self.assertEqual(self.tick("home")["writes"], 0)
        self.assertIsNone(self.jobs["pending"])

    def test_scheduled_takeover_renewal_automatic_return_and_repeat(self):
        self.assertEqual(self.tick("home")["writes"], 0)
        self.now += 899
        self.assertTrue(self.tick("travel")["standby"])
        self.calendars[0].items["one"] = event("one", 240, 270)
        self.calendars[1].items["two"] = event("two", 290, 310)
        self.now += 1
        takeover = self.tick("travel")
        self.assertEqual((takeover["generation"], takeover["writes"]), (24, 5))
        self.assertEqual(self.cloud_writes, 1)
        before = deepcopy([s.items for s in self.calendars] + [self.cloud])
        self.now += 300
        renewal = self.tick("travel")
        self.assertEqual((renewal["expires"], renewal["writes"]), (self.now + 900, 0))
        journal = deepcopy(self.jobs["journal"])
        self.now += 10
        returned = self.tick("home")
        self.assertEqual(
            (returned["handback"], returned["generation"], returned["writes"]),
            (True, 25, 0),
        )
        self.assertTrue(returned["primary"])
        self.assertEqual(self.jobs["journal"], journal)
        self.assertEqual(returned["protected"], 1)
        for row in returned["google"]:
            for key in (
                "missing",
                "new_duplicate_count",
                "owned_overlap_seconds",
                "return_copies",
            ):
                self.assertEqual(row[key], 0)
        # Reopen from persisted data across a handoff. Keep the same time
        # window for the repeated passes so a new occurrence cannot enter it.
        for index in range(100):
            if index < 3:
                self.now += 300
            if index == 50:
                self.jobs["journal"] = json.loads(json.dumps(self.jobs["journal"]))
            self.assertTrue(self.tick("travel")["standby"])
            result = self.tick("home")
            self.assertEqual(result["writes"], 0)
            self.assertEqual(result["protected"], 1)
            self.assertEqual(result["gap_minutes"], 0)
            for row in result["google"]:
                self.assertEqual(
                    row["missing"] + row["new_duplicate_count"] + row["return_copies"],
                    0,
                )
        self.assertEqual(self.actions.count(("home", "handback")), 1)
        self.assertEqual((self.jobs["generation"], self.jobs["holder"]), (25, "home"))
        self.assertEqual(before, [s.items for s in self.calendars] + [self.cloud])
        self.assertEqual(self.cloud_writes, 1)

    def test_busy_pending_and_disabled_return_do_not_touch_providers(self):
        self.jobs["holder"] = "travel"
        for running, pending in [
            (True, None),
            (True, {"target": 3}),
            (False, {"target": 0}),
        ]:
            self.jobs.update(running=running, pending=pending)
            self.assertTrue(self.tick("home")["standby"])
        self.jobs.update(running=False, pending=None)
        config = self.roots["home"] / "local.json"
        g.atomic(config, dict(mesh.load(config), automaticHandback=False))
        self.assertTrue(self.tick("home")["standby"])
        self.jobs["active"] = False
        self.assertTrue(self.tick("home")["observing"])
        self.connect.assert_not_called()
        self.assertFalse(self.actions)

    def test_stale_observation_and_race_at_commit(self):
        self.jobs["holder"] = "travel"
        for self.race in ("renew", "slow", "review"):
            self.assertTrue(self.tick("home")["handbackDeferred"])
        self.race = "cas"
        self.assertIn("handback", self.tick("home", fail=True)["error"])
        self.assertEqual(self.jobs["holder"], "travel")
        self.assertFalse(self.actions)
        self.assertTrue(self.tick("home")["standby"])

    def test_coincident_timers_recheck_after_travel_finishes(self):
        self.jobs.update(holder="travel", running=True)
        self.assertTrue(self.tick("home")["standby"])
        self.wait.assert_not_called()
        self.now += 300

        def finish(seconds):
            self.assertTrue(30 <= seconds <= 90)
            self.now += seconds
            self.jobs.update(running=False, expires=self.now + 900)
            self.sequence += 1

        self.wait.side_effect = finish
        self.assertTrue(self.tick("home")["handback"])
        self.wait.assert_called_once()
        self.assertEqual(self.actions, [("home", "handback")])

    def test_no_transfer_when_unhealthy_or_receipts_or_coverage_differ(self):
        self.jobs["holder"] = "travel"
        self.connect.side_effect = TimeoutError
        self.assertEqual(self.tick("home", fail=True)["error"], "TimeoutError")
        self.connect.side_effect = None
        self.cloud["unmatched"] = {
            "uid": "a" * 64,
            "local": "",
            "period": {"end": NOW + 1},
        }
        self.assertTrue(self.tick("home")["handbackDeferred"])
        self.cloud.clear()
        self.calendars[1].items["new"] = event("new", 150, 180)
        self.assertTrue(self.tick("home")["handbackDeferred"])
        self.assertFalse(self.actions)
        self.assertEqual(self.tick("travel")["writes"], 2)
        self.assertTrue(self.tick("home")["handback"])


class Installation(unittest.TestCase):
    def test_only_idle_bound_home_can_update_and_failed_update_restores(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            old = b"original module"
            config = {
                "device": "home",
                "home": "home",
                "destination": "d" * 32,
                "access": "native",
                "modules": {"paired.py": paired.sha(old)},
            }
            original = {
                "paired.py": old,
                "local.json": json.dumps(config).encode(),
                "hashes.json": json.dumps({"modules": config["modules"]}).encode(),
            }
            for name, data in original.items():
                install_paired.checked_file(root / name, data)
            status = {
                "mode": "sync",
                "at": NOW,
                "role": "writer",
                "primary": True,
                "observing": False,
                "pending": 0,
                "expires": NOW + 900,
                "writes": 0,
            }
            with (
                patch.object(paired, "ROOT", root),
                patch.object(updater, "PREVIOUS", paired.sha(old)),
                patch.object(
                    updater, "UPDATED", paired.sha(Path(paired.__file__).read_bytes())
                ),
                patch.object(install_paired, "FILES", ("paired.py",)),
                patch.object(install_paired, "verify_install") as verify,
                patch.object(updater.time, "time", return_value=NOW + 50),
                patch("builtins.print"),
            ):
                for unsafe in (
                    {"pending": 1},
                    {"role": "standby"},
                    {"at": NOW - 200},
                ):
                    install_status = root / "status.json"
                    install_status.write_text(json.dumps(dict(status, **unsafe)))
                    install_status.chmod(0o600)
                    with self.assertRaises(g.Halt):
                        updater.install()
                install_status.write_text(json.dumps(status))
                with paired.locked([root]), self.assertRaises(BlockingIOError):
                    updater.install()
                verify.side_effect = [None, RuntimeError(), None]
                with self.assertRaises(RuntimeError):
                    updater.install()
                self.assertEqual(
                    {n: (root / n).read_bytes() for n in original}, original
                )
                verify.side_effect = None
                previous = os.umask(0o077)
                try:
                    updater.install()
                    updater.install()
                finally:
                    os.umask(previous)
                self.assertEqual(
                    paired.sha((root / "paired.py").read_bytes()), updater.UPDATED
                )
                self.assertTrue(mesh.load(root / "local.json")["automaticHandback"])
                for backup in root.glob("before-automatic-return-*"):
                    self.assertEqual(
                        {n: (backup / n).read_bytes() for n in original}, original
                    )
