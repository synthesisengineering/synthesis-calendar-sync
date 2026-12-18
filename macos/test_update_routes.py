"""Disposable preflight and recovery checks for the opt-in installer."""

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import google_direction as g
import install_paired as installer
import update_routes as updater


class Install(unittest.TestCase):
    def test_only_bound_idle_worker_and_consistent_consent(self):
        for device in ("home", "travel"):
            status = {
                "mode": "sync",
                "at": 100,
                "expires": 900,
                "primary": True,
                "role": "writer" if device == "home" else "standby",
                "observing": False,
                "pending": 0,
                "writes": 0,
                "google": [
                    {
                        "missing": 0,
                        "new_duplicate_count": 0,
                        "owned_overlap_seconds": 0,
                        "return_copies": 0,
                    }
                ]
                * 3,
            }
            updater.check_window(device, status, 150)
            for change in (
                {"pending": 1},
                {"error": "test"},
                {"at": -100},
                {"primary": False},
                {"settling": True},
            ):
                with self.assertRaises(g.Halt):
                    updater.check_window(device, dict(status, **change), 150)
            hashes = {"modules": {"paired.py": "p"}}
            cfg = dict(
                hashes,
                access="native" if device == "home" else "workspace",
                device=device,
                home="home",
                automaticHandback=device == "home",
                destination="uid",
                accounts=["a", "b", "c", "d"],
                group="g",
                outboundApproval="previous consent",
            )
            updater.check_config(device, cfg, hashes)
            self.assertEqual(cfg["outboundApproval"], "previous consent")
            self.assertNotIn("routing", cfg)
            for change in (
                {"device": "home" if device == "travel" else "travel"},
                {"accounts": ["a", "a"]},
                {"modules": {}},
            ):
                with self.assertRaises(g.Halt):
                    updater.check_config(device, dict(cfg, **change), hashes)

    def test_interface_update_cannot_replace_authorized_helpers(self):
        old = {
            "modules": {name: "same" for name in installer.FILES},
            "bridgeHash": "old",
        }
        updated = dict(old, modules=dict(old["modules"], **{"paired_guard.py": "new"}))
        args = (Path("/fixture"), Path("/saved"), Path("/Calendar.app"), old)
        plan = updater.view_candidates(*args, updated)
        self.assertEqual(
            [a.name for a, b in plan],
            ["Calendar.app", "paired_guard.py", "hashes.json", "local.json"],
        )
        for changed in [
            dict(updated, bridgeHash="new"),
            dict(updated, modules={}),
            dict(updated, modules=dict(updated["modules"], **{"paired.py": "changed"})),
        ]:
            with self.assertRaises(g.Halt):
                updater.view_candidates(*args, changed)

    def test_swap_failure_restores_only_touched_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            backup = root / "backup"
            backup.mkdir()
            pairs = []
            for name in ("ui", "reporter", "worker", "manifest"):
                original = root / name
                candidate = backup / name
                original.write_bytes(b"existing")
                candidate.write_bytes(b"next")
                pairs.append((original, candidate))

            extra = backup / "paired_settings.py"
            extra.write_bytes(b"new module")
            pairs.insert(1, (root / extra.name, extra))

            def swap(a, b):
                if a.name == "worker":
                    raise OSError("test")
                before = a.read_bytes()
                a.write_bytes(b.read_bytes())
                b.write_bytes(before)

            with (
                patch.object(updater.ui, "swap", swap),
                patch.object(installer, "verify_install") as verify,
                self.assertRaises(OSError),
            ):
                updater.exchange(root, backup, pairs, {}, {"old": True})
            verify.assert_called_once_with(root, {"old": True}, upgrading=True)
            self.assertFalse((root / extra.name).exists())
            self.assertEqual(extra.read_bytes(), b"new module")
            self.assertTrue(
                all(
                    a.read_bytes() == b"existing" and b.read_bytes() == b"next"
                    for a, b in pairs
                    if b != extra
                )
            )
