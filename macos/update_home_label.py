"""Install the label-aware module on an unbound, inactive Home only."""

import copy
import os
import subprocess
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_paired as installer
import paired

PREVIOUS = "456162cc307dc8e0787c2c7bd7ae23de7116964eadacddca1caa69242772f166"
UPDATED = "dacf6e417b135a7279af5532aaa96f47393c268d8287e53b6d11f6a0759f6f90"


def install():
    root = paired.ROOT
    with paired.locked([root]):
        config = mesh.load(root / "local.json")
        manifest = mesh.load(root / "hashes.json")
        job = subprocess.run(
            ["/bin/launchctl", "print", f"gui/{os.getuid()}/{installer.LABEL}"],
            check=False,
            capture_output=True,
            timeout=20,
        )
        g.check(
            not os.path.lexists(installer.JOB)
            and job.returncode
            and b"Could not find service" in job.stderr
            and config["device"] == config["home"]
            and config["access"] == "native"
            and "destination" not in config
            and "accountLabel" not in config,
            "require an unbound Home without a job",
        )
        installer.verify_install(root, config)
        g.check(
            manifest["modules"]["paired.py"] == PREVIOUS
            and all(config[k] == v for k, v in manifest.items()),
            "wrong installed version",
        )
        source = Path(__file__).resolve().parent
        for name in installer.FILES:
            digest = UPDATED if name == "paired.py" else manifest["modules"][name]
            g.check(paired.sha((source / name).read_bytes()) == digest, "wrong source")
        replacement = (source / "paired.py").read_bytes()
        g.check(paired.sha(replacement) == UPDATED, "changed module")
        jobs = paired.Bridge(config).call("inspect")["jobs"]
        g.check(
            jobs
            and jobs["home"] == config["home"]
            and not any(
                jobs[k] for k in ("active", "holder", "running", "pending", "verified")
            ),
            "require an inactive, unverified transfer",
        )
        backup = root / "before-account-label"
        backup.mkdir(mode=0o700)
        for name in ("paired.py", "hashes.json", "local.json"):
            g.private(root / name)
            installer.checked_file(backup / name, (root / name).read_bytes())
        new = copy.deepcopy(config)
        new["modules"]["paired.py"] = UPDATED
        manifest["modules"]["paired.py"] = UPDATED
        candidate = backup / "replacement.py"
        installer.checked_file(candidate, replacement)
        try:
            candidate.replace(root / "paired.py")
            g.atomic(root / "hashes.json", manifest)
            g.atomic(root / "local.json", new)
            installer.verify_install(root, mesh.load(root / "local.json"))
            g.check(
                mesh.load(root / "hashes.json") == manifest
                and mesh.load(root / "local.json") == new,
                "readback",
            )
        except Exception:
            for name in ("paired.py", "hashes.json", "local.json"):
                restore = backup / ("restore-" + name)
                installer.checked_file(restore, (backup / name).read_bytes())
                restore.replace(root / name)
            installer.verify_install(root, config)
            raise
        print(
            "Updated the Home module and verified all installed signatures and hashes. No job or calendar changes."
        )


if __name__ == "__main__":
    os.umask(0o077)
    install()
