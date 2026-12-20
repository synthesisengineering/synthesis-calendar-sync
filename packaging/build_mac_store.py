"""Compile the Store edition with the locked window backend minus private APIs."""

import argparse
import hashlib
import io
import json
import os
import subprocess
import tarfile
import tempfile
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
VERSION = "0.30.13"
CRATE = f"winit-{VERSION}"
SHA256 = "a6755fa58a9f8350bd1e472d4c3fcc25f824ec358933bba33306d0b63df5978d"
PATCHED = {
    "ffi.rs": "fadf607b96fd391e6ce99bcac628c62dc716be7a200583114070ec2c1e7cbe17",
    "window_delegate.rs": "3ebda5c72fa67745f5e5002934357680c107f30d03cfc974415061d2c78fbb0a",
}


def locked_archive(lock, home):
    entries = [pkg for pkg in lock["package"] if pkg["name"] == "winit"]
    if (
        len(entries) != 1
        or entries[0]["version"] != VERSION
        or entries[0].get("checksum") != SHA256
    ):
        raise ValueError("Recheck the public API status of the new winit version")
    cache = home / "registry" / "cache"
    for path in sorted(cache.glob(f"*/{CRATE}.crate")):
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() == SHA256:
            return data
    raise ValueError("Missing verified winit archive. Run cargo fetch --locked first.")


def unpack_backend(stage, data):
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        archive.extractall(stage, filter="data")
    source = stage / CRATE
    subprocess.run(
        ["patch", "-p1", "-F", "0", "-i", HERE / f"{CRATE}-mac-store.patch"],
        cwd=source,
        check=True,
        stdin=subprocess.DEVNULL,
    )
    for name, expected in PATCHED.items():
        path = source / "src/platform_impl/macos" / name
        if hashlib.sha256(path.read_bytes()).hexdigest() != expected:
            raise ValueError(f"Unexpected Store backend in {name}")
    return source


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", action="store_true", help="Also run the Store tests and Clippy"
    )
    args = parser.parse_args()
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    archive = locked_archive(
        lock, Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    )
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    # Only these Cargo invocations use the override. Never patch the shared cache.
    with tempfile.TemporaryDirectory(prefix="store-source-", dir=target) as tmp:
        backend = unpack_backend(Path(tmp), archive)
        cargo = ["cargo", "--config", "paths=" + json.dumps([str(backend)])]
        flags = ["--frozen", "--workspace", "--features", "mac-app-store"]
        graph = subprocess.check_output(
            [*cargo, "tree", *flags, "-i", "winit"], cwd=ROOT, text=True
        )
        if graph.splitlines()[0] != f"winit v{VERSION} ({backend})":
            raise ValueError("Cargo did not select the patched window backend")
        release = [*flags, "--release", "--target-dir", target]
        subprocess.run([*cargo, "build", *release], cwd=ROOT, check=True)
        if args.check:
            subprocess.run([*cargo, "test", *release], cwd=ROOT, check=True)
            subprocess.run(
                [*cargo, "clippy", *release, "--all-targets", "--", "-D", "warnings"],
                cwd=ROOT,
                check=True,
            )


if __name__ == "__main__":
    main()
