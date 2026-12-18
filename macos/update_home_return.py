"""Opt in on the already bound Home between scheduled runs. No provider calls."""

import copy
import os
import tempfile
import time
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_paired as installer
import paired

PREVIOUS = "dacf6e417b135a7279af5532aaa96f47393c268d8287e53b6d11f6a0759f6f90"
UPDATED = "bb63d97d070757c2397e472463f43ecbef79448e5ff7e87e85a05ebabae84a5b"
FILES = ("paired.py", "hashes.json", "local.json")


def check_window(root):
    # The job records its start time after acquiring the same exclusive lock.
    # Leave at least a minute before the next five-minute launch.
    status = mesh.load(root / "status.json")
    now = int(time.time())
    g.check(
        status["mode"] == "sync"
        and 0 <= now - status["at"] < 240
        and status["expires"] > now + 60
        and status["role"] == "writer"
        and status["primary"] is True
        and not status["observing"]
        and not status["pending"]
        and not status.get("settling")
        and "error" not in status
        and "writes" in status,
        "wait for a completed primary Home pass",
    )


def install():
    root = paired.ROOT
    with paired.locked([root]):
        config = mesh.load(root / "local.json")
        manifest = mesh.load(root / "hashes.json")
        g.check(
            config["device"] == config["home"]
            and config["access"] == "native"
            and config.get("destination")
            and all(config[k] == v for k, v in manifest.items())
            and config["modules"] == manifest["modules"],
            "require the bound Home",
        )
        installer.verify_install(root, config)
        if (
            config["modules"]["paired.py"] == UPDATED
            and config.get("automaticHandback") is True
        ):
            print("Home already has the verified automatic return module.")
            return
        g.check(config["modules"]["paired.py"] == PREVIOUS, "wrong installed revision")
        source = Path(__file__).resolve().parent
        replacement = (source / "paired.py").read_bytes()
        g.check(paired.sha(replacement) == UPDATED, "wrong return module")
        for name in installer.FILES:
            if name != "paired.py":
                g.check(
                    paired.sha((source / name).read_bytes())
                    == manifest["modules"][name],
                    "different package source",
                )
        check_window(root)
        backup = Path(tempfile.mkdtemp(dir=root, prefix="before-automatic-return-"))
        for name in FILES:
            g.private(root / name)
            installer.checked_file(backup / name, (root / name).read_bytes())
        next_config = copy.deepcopy(config)
        next_config["automaticHandback"] = True
        next_config["modules"]["paired.py"] = UPDATED
        manifest["modules"]["paired.py"] = UPDATED
        candidate = backup / "replacement.py"
        installer.checked_file(candidate, replacement)
        check_window(root)
        try:
            # The old module ignores the opt-in. Replace the entry point last.
            g.atomic(root / "hashes.json", manifest)
            g.atomic(root / "local.json", next_config)
            candidate.replace(root / "paired.py")
            installer.verify_install(root, next_config)
            g.check(
                mesh.load(root / "hashes.json") == manifest
                and mesh.load(root / "local.json") == next_config,
                "installation readback",
            )
        except BaseException:
            for name in FILES:
                restore = backup / ("restore-" + name)
                installer.checked_file(restore, (backup / name).read_bytes())
                restore.replace(root / name)
            installer.verify_install(root, config)
            raise
        print("Verified automatic return on Home. Timer and signed helpers unchanged.")


if __name__ == "__main__":
    os.umask(0o077)
    install()
