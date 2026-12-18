"""Two Mac ownership and receipt recovery on disposable calendars."""

import copy
import io
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import google_direction as g
import google_mesh as mesh
import install_paired
import paired
import paired_login
import test_google_mesh as fixture
import update_home_label
from test_google_direction import NOW, ZONE, event


class Authority:
    def __init__(self, journal):
        self.journal = copy.deepcopy(journal)
        self.pending = None
        self.issued = 0

    def call(self, op, **args):
        if op == "issue" and self.pending is None:
            self.issued += 1
            self.pending = copy.deepcopy(args["intent"])
            return {"jobs": {"pending": self.pending}, "status": {"role": "writer"}}
        if op == "confirm" and self.pending is not None:
            self.journal = copy.deepcopy(args["journal"])
            self.pending = None
            return None
        raise g.Halt("stale group")


class Paired(unittest.TestCase):
    def setUp(self):
        self.old = fixture.Transfer("test_two_stages_then_idempotent")
        self.old.setUp()
        self.addCleanup(self.old.doCleanups)
        approval = self.old.run_group("third", "one")
        self.old.run_group("pair", approval["approval"])
        self.services = self.old.services
        self.local = {"accounts": self.old.config["emails"]}
        states = [mesh.load(mesh.ledger(i)) for i in range(3)]
        policy = {
            "config": {
                k: v
                for k, v in self.old.config.items()
                if k in ("key", "zone", "protected")
            },
            "before": mesh.load(mesh.BEFORE),
            "series": [{}, {}, {}],
            "accounts": paired.pin(self.local["accounts"]),
            "sourceName": paired.sha(
                ("google-primary/" + self.local["accounts"][0]).encode()
            ),
            "accepted": {},
        }
        self.original = {
            "google": [],
            "policy": policy,
            "personal": {"receipts": {}, "lastCount": 1},
        }
        paired.transfer_back(self.original, states)
        self.bridge = Authority(self.original)

    def pass_on_other_mac(self, now=NOW):
        journal = copy.deepcopy(self.bridge.journal)
        cfg, states, zone = paired.bind(journal, self.local)
        view = mesh.read_window(self.services, zone, now)
        report, ops = paired.inspect_google(
            view, journal, cfg, states, self.services, zone, now
        )
        writes = sum(
            paired.google_work(
                i, self.services[i], zone, states, now, ops[i], journal, self.bridge
            )
            for i in ops
        )
        paired.transfer_back(journal, states)
        self.bridge.journal = journal
        return writes, report

    def test_takeover_handback_and_retry_do_not_add_extra_blocks(self):
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        self.assertNotIn("@", json.dumps(self.original))
        self.old.personal.items["one"] = event("one", 240, 270)
        self.old.work.items["two"] = event("two", 290, 310)
        self.assertEqual(self.pass_on_other_mac()[0], 4)
        before = [set(s.items) for s in self.services]
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        self.old.personal.items["one"] = event("one", 250, 280)
        self.assertEqual(self.pass_on_other_mac()[0], 2)
        writes, readback = self.pass_on_other_mac()
        self.assertEqual(writes, 0)
        self.assertEqual(before, [set(s.items) for s in self.services])
        self.assertEqual(readback["protected"]["covered_once"], 1)
        for name in mesh.LABELS:
            self.assertFalse(
                any(
                    readback[name][k]
                    for k in (
                        "missing",
                        "new_duplicate_count",
                        "owned_overlap_seconds",
                        "return_copies",
                    )
                )
            )
        self.assertEqual(self.bridge.issued, 6)

    def test_third_original_only_with_local_consent_and_matching_spans(self):
        self.old.third.items["appointment"] = event(
            "appointment", 350, 380, summary="Appointment", location="Test room"
        )
        self.old.third.items["mirror"] = fixture.block("mirror", 500, 540)
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        cfg = self.original["policy"]["config"]
        self.local["group"] = "fixture"
        self.local["outboundApproval"] = paired.pin(
            ["fixture", self.local["accounts"], paired.route_pin(cfg)]
        )
        self.assertEqual(self.pass_on_other_mac()[0], 4)
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        self.old.third.items["appointment"] = event("appointment", 365, 395)
        self.assertEqual(self.pass_on_other_mac()[0], 2)
        self.old.third.items.pop("appointment")
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        self.assertEqual(self.pass_on_other_mac(NOW + 601)[0], 2)
        self.bridge.journal["policy"]["config"]["protected"][0][0] += 60
        with self.assertRaises(g.Halt):
            self.pass_on_other_mac()

    def test_lost_reply_recovers_exactly_one_id(self):
        self.old.third.interrupt = True
        self.old.personal.items["one"] = event("one", 240, 270)
        with self.assertRaises(TimeoutError):
            self.pass_on_other_mac()
        self.assertEqual(self.bridge.issued, 1)
        pending = copy.deepcopy(self.bridge.pending)
        saved = copy.deepcopy(self.bridge.journal)
        _, states, zone = paired.bind(saved, self.local)
        self.old.third.interrupt = False
        # The mock timed out before its per-account creator override. Verify a
        # mismatched identity cannot recover, then simulate positive readback.
        with self.assertRaises(g.Halt):
            paired.resolve_google(pending, self.services, states, zone, saved)
        item = self.old.third.items[pending["record"]["id"]]
        item["creator"] = item["organizer"] = {"email": self.old.third.name}
        paired.resolve_google(pending, self.services, states, zone, saved)
        self.bridge.call("confirm", journal=saved)
        self.assertEqual(self.pass_on_other_mac()[0], 1)
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        self.assertEqual(
            len([k for k in self.old.third.items if k == pending["record"]["id"]]), 1
        )

    def test_rejected_permit_no_writes(self):
        self.old.personal.items["new"] = event("new", 390, 420)
        previous = [copy.deepcopy(s.items) for s in self.services]
        with (
            patch.object(self.bridge, "call", side_effect=g.Halt("another writer")),
            self.assertRaises(g.Halt),
        ):
            self.pass_on_other_mac()
        self.assertEqual(previous, [s.items for s in self.services])

    def test_recipient_and_edited_block_guards(self):
        with self.assertRaises(g.Halt):
            paired.bind(self.original, {"accounts": self.local["accounts"][::-1]})
        eid = next(iter(self.original["google"][1]["owned"].values()))["id"]
        self.old.work.items[eid]["etag"] = "edited"
        with self.assertRaises(g.Halt):
            self.pass_on_other_mac()
        self.assertEqual(self.bridge.issued, 0)

    def test_google_absence_requires_two_observations_even_after_takeover(self):
        self.old.work.items["extra"] = event("extra", 360, 390)
        self.assertEqual(self.pass_on_other_mac()[0], 2)
        self.old.work.items.pop("extra")
        self.assertEqual(self.pass_on_other_mac()[0], 0)
        self.assertEqual(self.pass_on_other_mac(NOW + 599)[0], 0)
        self.assertEqual(self.pass_on_other_mac(NOW + 601)[0], 2)
        self.assertEqual(self.pass_on_other_mac(NOW + 905)[0], 0)

    def test_apple_never_adopts_by_local_key_and_cannot_clear_inflight(self):
        ledger = {
            "enabled": True,
            "lastCount": 10,
            "receipts": {
                "one": {
                    "local": "local",
                    "uid": "1" * 64,
                    "period": {"start": NOW, "end": NOW + 90, "day": False},
                }
            },
        }
        rec = paired.portable_icloud(ledger)["receipts"]["one"]
        self.assertEqual(rec["local"], "")
        ledger["receipts"]["two"] = rec
        with self.assertRaises(g.Halt):
            paired.portable_icloud(ledger)
        del ledger["receipts"]["two"]
        ledger["pending"] = "one"
        with self.assertRaises(g.Halt):
            paired.portable_icloud(ledger)
        del ledger["pending"]
        ledger["receipts"]["one"]["uid"] = ""
        with self.assertRaises(g.Halt):
            paired.portable_icloud(ledger)

    def test_google_primary_to_apple_never_reissues_own_copies(self):
        a, b = event("a", 0, 45), event("b", 30, 60)
        address = self.local["accounts"][0]
        items = {"a": a, "b": b, "legacy": fixture.block("legacy", 75, 90)}
        policy = self.original["policy"]
        self.assertFalse(paired.source_rows(items, address, policy, ZONE, NOW)["rows"])
        for key in ("a", "b"):
            k = paired.original_key(address, key)
            policy["accepted"][k] = paired.pin([k, items[key]["etag"]])
        rows = paired.source_rows(items, address, policy, ZONE, NOW)
        self.assertEqual(len(rows["rows"]), 2)
        self.assertEqual(
            rows["rows"][0]["period"]["end"], rows["rows"][1]["period"]["start"]
        )
        self.assertNotIn("Original", json.dumps(rows))
        a["etag"] = "different"
        self.assertFalse(paired.source_rows(items, address, policy, ZONE, NOW)["rows"])

    def test_same_calendar_under_distinct_account_captions(self):
        local = dict(self.local, device="home", home="home", access="native")
        labels = {"original": "Example account", "local": "iCloud", "title": "Family"}
        policy = self.original["policy"]
        policy["destinationName"] = paired.sha(b"Example account\0Family")
        receipt = {
            "uid": "a" * 64,
            "local": "",
            "period": {"start": NOW, "end": NOW + 600, "day": False},
        }
        prior = self.original["personal"]["receipts"] = {"one": receipt}
        result = {
            "destination": "d" * 32,
            "changes": [],
            "delayed": 0,
            "review": 0,
            "verified": False,
            "receipts": copy.deepcopy(prior),
        }
        state = {
            "sequence": 3,
            "now": NOW,
            "jobs": {
                "journal": self.original,
                "home": "home",
                "active": False,
                "holder": None,
                "pending": None,
                "running": False,
                "verified": None,
            },
        }

        def attempt(apple_result, change=False):
            with (
                patch.object(paired, "solo_disabled"),
                patch.object(paired, "connect", return_value=self.services),
                patch.object(
                    self.bridge,
                    "call",
                    side_effect=[
                        state,
                        dict(state, sequence=4) if change else state,
                    ],
                ) as authority,
                patch("sys.stdin", io.StringIO(json.dumps(labels))),
                patch.object(paired, "apple", return_value=apple_result) as reader,
                patch.object(g, "atomic") as save,
            ):
                try:
                    paired.cycle("bind-icloud", local, self.bridge)
                except g.Halt:
                    save.assert_not_called()
                    raise
                self.assertEqual(
                    [c.args[0] for c in authority.call_args_list],
                    ["inspect", "inspect"],
                )
                payload = reader.call_args.args[1]
                self.assertNotIn("intent", payload)
                self.assertEqual(
                    payload["destinationName"], paired.sha(b"iCloud\0Family")
                )
                save.assert_called_once()
                return save.call_args.args[1]

        for bad in (
            {"receipts": {}},
            {"receipts": {"one": dict(receipt, uid="b" * 64)}},
            {
                "receipts": {
                    "one": dict(receipt, period=dict(receipt["period"], end=NOW + 610))
                }
            },
            {"changes": [{}]},
            {"delayed": 1},
            {"review": 1},
            {"verified": True},
        ):
            with self.assertRaises(g.Halt):
                attempt(dict(result, **bad))
        with self.assertRaises(g.Halt):
            attempt(result, change=True)
        assigned = attempt(result)
        self.assertEqual(assigned["destination"], result["destination"])
        self.assertNotIn("Family", json.dumps(assigned))
        self.assertNotIn("destination", local)
        with patch.object(paired, "apple", return_value=result) as reader:
            paired.send_icloud(
                assigned, self.original, self.old.personal.items, ZONE, NOW
            )
            self.assertEqual(
                reader.call_args.args[1]["destination"], result["destination"]
            )
            self.assertEqual(
                reader.call_args.args[1]["destinationName"],
                paired.sha(b"iCloud\0Family"),
            )

    def test_account_label_cannot_replace_an_identity_or_accept_empty_proof(self):
        local = dict(self.local, device="home", home="home", access="native")
        labels = {"original": "Original", "local": "iCloud", "title": "Family"}
        self.original["policy"]["destinationName"] = paired.sha(b"Original\0Family")
        for invalid in (
            dict(labels, title="Work"),
            dict(labels, original="Other"),
            dict(labels, local="Original"),
            dict(labels, local="bad\0name"),
        ):
            with self.assertRaises(g.Halt):
                paired.label_pair(local, self.original, invalid)
        for wrong in (dict(local, device="travel"), dict(local, destination="pinned")):
            with self.assertRaises(g.Halt):
                paired.label_pair(wrong, self.original, labels)
        receipt = {
            "uid": "a" * 64,
            "local": "",
            "period": {"start": NOW, "end": NOW + 600, "day": False},
        }
        for invalid in (
            {},
            {"one": dict(receipt, period={"end": NOW})},
            {"one": receipt, "two": receipt},
            {"one": dict(receipt, local="local")},
            {"one": dict(receipt, missingSince=NOW)},
        ):
            with self.assertRaises(g.Halt):
                paired.active_receipts(invalid, NOW)

    def test_inactive_module_update_and_restore_without_touching_the_system(self):
        old = b"previous example"
        new = b"new example"
        config = {"device": "home", "home": "home", "access": "native"}
        manifest = {"modules": {"paired.py": paired.sha(old)}}
        config.update(manifest)
        jobs = {
            "home": "home",
            "active": False,
            "holder": None,
            "pending": None,
            "verified": None,
            "running": False,
        }
        for fail in (True, False):
            with tempfile.TemporaryDirectory() as d:
                root = Path(d).resolve()
                source = root / "source"
                source.mkdir()
                (source / "paired.py").write_bytes(new)
                for f, data in (
                    ("local.json", json.dumps(config).encode()),
                    ("hashes.json", json.dumps(manifest).encode()),
                    ("paired.py", old),
                ):
                    install_paired.checked_file(root / f, data)
                with (
                    patch.object(paired, "ROOT", root),
                    patch.object(install_paired, "FILES", ("paired.py",)),
                    patch.object(install_paired, "JOB", root / "absent.plist"),
                    patch.object(
                        update_home_label, "__file__", str(source / "fixture.py")
                    ),
                    patch.object(update_home_label, "PREVIOUS", paired.sha(old)),
                    patch.object(update_home_label, "UPDATED", paired.sha(new)),
                    patch.object(
                        update_home_label.subprocess,
                        "run",
                        return_value=SimpleNamespace(
                            returncode=1, stderr=b"Could not find service"
                        ),
                    ),
                    patch.object(
                        install_paired,
                        "verify_install",
                        side_effect=[None, RuntimeError(), None]
                        if fail
                        else [None, None],
                    ),
                    patch.object(
                        paired.Bridge, "call", return_value={"jobs": jobs}
                    ) as bridge,
                    patch("builtins.print"),
                ):
                    if fail:
                        with self.assertRaises(RuntimeError):
                            update_home_label.install()
                    else:
                        update_home_label.install()
                    bridge.assert_called_once_with("inspect")
                    self.assertEqual(
                        (root / "paired.py").read_bytes(), old if fail else new
                    )
                    self.assertEqual(
                        (root / "before-account-label" / "paired.py").read_bytes(), old
                    )
                    self.assertEqual(
                        mesh.load(root / "before-account-label" / "local.json"), config
                    )
                    for file in ("hashes.json", "local.json"):
                        self.assertEqual(
                            mesh.load(root / file)["modules"]["paired.py"],
                            paired.sha(old if fail else new),
                        )

    def test_oauth_reply_bound_to_state_and_loopback(self):
        url = "/oauth2callback?state=paired&code=grant"
        self.assertEqual(paired_login.receive(url, "localhost:8765", "paired"), "grant")
        self.assertIsNone(paired_login.receive(url, "elsewhere", "paired"))
        self.assertIsNone(paired_login.receive(url, "localhost:8765", "other"))
        self.assertFalse(
            paired_login.receive(url + "&code=two", "localhost:8765", "paired")
        )
        self.assertFalse(
            paired_login.receive(
                url + "&error=access_denied", "localhost:8765", "paired"
            )
        )
