"""Exercise the user-domain installer on isolated app and enrollment fixtures."""

import base64
import hashlib
import json
import os
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import install_health as health


class InstallHealth(unittest.TestCase):
    def setUp(self):
        self.addCleanup(os.umask, os.umask(0o077))
        base = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        for name, value in {
            "BASE": base,
            "CLOUD": base / "drive",
            "APP": base / "Applications/Example.app",
            "PAIR": base / "paired-live",
            "HEALTH": base / "paired-health",
            "JOB": base / "LaunchAgents/Health.plist",
        }.items():
            self.enterContext(patch.object(health, name, value))
        self.bins = base / "build"
        self.profile = base / "pilots/example"
        for folder in (
            self.profile,
            health.CLOUD,
            health.APP / "Contents/MacOS",
            health.PAIR,
            health.JOB.parent,
            self.bins,
        ):
            folder.mkdir(parents=True)
        self.local = {"home": "A", "device": "A", "profile": str(self.profile)}
        fingerprint = hashlib.sha256()
        for field in [b"google-coordination-group-v1", b"owner", b"example"]:
            fingerprint.update(len(field).to_bytes(8, "big") + field)
        self.local["group"] = fingerprint.hexdigest()
        self.db = self.profile / "device-coordination.sqlite"
        connection = sqlite3.connect(self.db)
        with connection:
            connection.execute("CREATE TABLE local_profile(id integer,settings text)")
            connection.execute(
                "INSERT INTO local_profile VALUES(1,?)",
                (
                    json.dumps(
                        {
                            "device": "A",
                            "transport": {
                                "Google": {
                                    "owner": "owner",
                                    "document": "example",
                                    "key": base64.urlsafe_b64encode(bytes(32))
                                    .decode()
                                    .rstrip("="),
                                }
                            },
                        }
                    ),
                ),
            )
        connection.close()
        (health.PAIR / "local.json").write_text(json.dumps(self.local))
        self.labels = ["personal", "work", "third", "cloud"]

    def test_bound_key_is_independent_and_enrollment_is_read_only(self):
        before = health.digest(self.db)
        profile = health.provision(self.local)
        self.assertEqual(profile, health.provision(self.local))
        self.assertNotEqual(base64.b64decode(profile["key"]), bytes(32))
        self.assertEqual(profile["home"], True)
        self.assertEqual(len(profile["channel"]), 32)
        for bad in (dict(self.local, device="B"), dict(self.local, group="wrong")):
            with self.assertRaises(RuntimeError):
                health.provision(bad)
        self.assertEqual(health.digest(self.db), before)
        self.assertEqual(list(self.profile.iterdir()), [self.db])

    @unittest.skipUnless(sys.platform == "darwin", "macOS atomic exchange")
    def test_swaps_and_restores_without_a_sync_command(self):
        def fake_app(path, text):
            folder = path / "Contents/MacOS"
            folder.mkdir(parents=True, exist_ok=True)
            for name in (health.CLI, health.GUI):
                (folder / name).write_text(text)

        fake_app(health.APP, "old")
        (self.bins / health.REPORTER).write_text("test")
        self.enterContext(
            patch.object(health, "package", lambda path, _: fake_app(path, "new"))
        )
        self.enterContext(patch.object(health, "verify"))
        self.enterContext(patch("builtins.print"))
        boot = []

        def run(*args):
            if args[0] == "/usr/sbin/scutil":
                return b"A"
            if args[0] == "/bin/launchctl":
                self.assertEqual(args[1], "bootstrap")
                self.assertEqual(args[-1], health.JOB)
                boot.append(health.job_spec())
                if len(boot) == 1:
                    raise RuntimeError("test failure")
            else:
                self.assertIn(args[0], ["/usr/bin/codesign", "/usr/bin/plutil"])

        self.enterContext(patch.object(health, "run", run))
        with self.assertRaisesRegex(RuntimeError, "test failure"):
            health.install(self.bins, self.labels)
        self.assertEqual(
            (health.APP / "Contents/MacOS" / health.GUI).read_text(), "old"
        )
        self.assertFalse(health.JOB.exists())
        health.install(self.bins, self.labels)
        self.assertEqual(
            (health.APP / "Contents/MacOS" / health.GUI).read_text(), "new"
        )
        self.assertEqual(
            boot[-1]["ProgramArguments"], [str(health.HEALTH / health.REPORTER)]
        )
        self.assertEqual(boot[-1]["StartInterval"], 60)
        self.assertEqual(list(health.CLOUD.iterdir()), [])
        with self.assertRaisesRegex(RuntimeError, "already exists"):
            health.install(self.bins, self.labels)
