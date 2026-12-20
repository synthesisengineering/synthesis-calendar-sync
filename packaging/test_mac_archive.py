"""Verify both Mac installation paths with invented package contents."""

import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import smoke


class MacArchive(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.app = self.root / (smoke.TITLE + ".app")
        self.mac = Path("Contents/MacOS")
        (self.app / self.mac).mkdir(parents=True)
        for name in (smoke.CLI, smoke.GUI):
            path = self.app / self.mac / name
            path.write_bytes(name.encode())
            path.chmod(0o755)
        self.zip = self.root / "archive.zip"
        self.out = self.root / "portable"
        self.target = "aarch64-apple-darwin"
        self.consumer = self.root / "installer.py"
        native = patch.object(smoke, "load_installer")
        self.native = native.start().return_value
        self.addCleanup(native.stop)
        self.native.extract.side_effect = self.unpack
        self.native.independent.return_value = True

    def unpack(self, archive, dest, stem, suffix):
        return shutil.copytree(self.app, dest / self.app.name)

    def check(self):
        with patch.object(smoke, "command") as command:
            smoke.check_mac_archive(
                self.zip, self.out, self.app, self.target, self.consumer
            )
            command.assert_called_once_with(
                "codesign", "--verify", "--deep", "--strict", self.out / self.app.name
            )

    def test_installer_opens_the_zip_instead_of_relying_on_path(self):
        self.check()
        self.native.extract.assert_called_once_with(
            self.zip, self.out, "archive", ".zip"
        )
        self.native.independent.assert_called_once_with(
            [self.out / self.app.name], self.target
        )

    def test_former_bundle_name_is_not_a_match(self):
        self.native.extract.side_effect = None
        self.native.extract.return_value = self.out / "Synthesis Calendar Sync.app"
        with self.assertRaisesRegex(ValueError, "did not recognize"):
            self.check()

    def test_installer_refuses_the_extracted_app(self):
        self.native.independent.return_value = False
        with self.assertRaisesRegex(ValueError, "did not recognize"):
            self.check()

    def test_changed_download_executable_fails_even_if_signed(self):
        def changed(*args):
            app = self.unpack(*args)
            (app / self.mac / smoke.GUI).write_bytes(b"different release")
            return app

        self.native.extract.side_effect = changed
        with self.assertRaisesRegex(ValueError, "disagree"):
            self.check()

    def test_missing_executable_bit_fails(self):
        (self.app / self.mac / smoke.CLI).chmod(0o644)
        with self.assertRaisesRegex(ValueError, "Missing Mac executable"):
            self.check()
