"""Install paired helpers, independently of the active login jobs."""

import argparse
import json
import os
import plistlib
import shutil
import subprocess
import tempfile
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import paired

SOURCE = Path(__file__).resolve().parent
FILES = (
    "google_mesh.py",
    "google_direction.py",
    "google_source.py",
    "paired_login.py",
    "paired.py",
    "paired_settings.py",
    "paired_guard.py",
    "paired_switch.py",
    "install_paired.py",
)
LABEL = "org.Synthesis-Work.Calendar-Sync.Paired"
JOB = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")


def checked_file(path, data, mode=0o600):
    with path.open("xb") as out:
        out.write(data)
        out.flush()
        os.fsync(out.fileno())
    path.chmod(mode)
    g.check(
        path.read_bytes() == data and path.resolve() == path, "installation readback"
    )


def build(output, bridge):
    output.mkdir(mode=0o700, parents=False, exist_ok=False)
    (output / "bin").mkdir(mode=0o700)
    app = output / paired.APP.name
    contents = app / "Contents"
    mac = contents / "MacOS"
    mac.mkdir(parents=True)
    info = {
        "CFBundleName": "Calendar Sync Paired",
        "CFBundleDisplayName": "Calendar Sync Paired",
        "CFBundleExecutable": "CalendarSyncPaired",
        "CFBundleIdentifier": "org.Synthesis-Work.Calendar-Sync.Paired",
        "CFBundleShortVersionString": "0.1.0",
        "CFBundleVersion": "2",
        "CFBundlePackageType": "APPL",
        "LSMinimumSystemVersion": "14.0",
        "LSUIElement": True,
        "NSCalendarsFullAccessUsageDescription": "Check the approved iCloud calendar and maintain only its verified Busy blocks while this Mac owns sync.",
    }
    checked_file(contents / "Info.plist", plistlib.dumps(info))
    subprocess.run(
        [
            "/usr/bin/swiftc",
            "-warnings-as-errors",
            "-parse-as-library",
            "-O",
            *(
                SOURCE / k
                for k in ("Plan.swift", "CalendarStore.swift", "Paired.swift")
            ),
            "-o",
            mac / "CalendarSyncPaired",
        ],
        check=True,
    )
    checked_file(output / "bin" / paired.BIN.name, bridge.read_bytes(), 0o700)
    for path in (app, output / "bin" / paired.BIN.name):
        subprocess.run(
            ["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", path],
            check=True,
        )
        subprocess.run(
            ["/usr/bin/codesign", "--verify", "--deep", "--strict", path], check=True
        )
    cli = output / "bin" / paired.BIN.name
    result = subprocess.check_output([cli, "--version"], text=True)
    g.check(
        result.strip() == "synthesis-calendar-sync 0.1.0-preview.3",
        "unexpected binary version",
    )
    for file in FILES:
        checked_file(output / file, (SOURCE / file).read_bytes())
    e = mac / "CalendarSyncPaired"
    hashes = {f: paired.sha((output / f).read_bytes()) for f in FILES}
    return {
        "bridgeHash": paired.sha(cli.read_bytes()),
        "appleHash": paired.sha(e.read_bytes()),
        "modules": hashes,
    }


def install(args):
    root = paired.ROOT
    g.check(
        not os.path.lexists(root) and root.resolve() == root,
        "destination already exists",
    )
    base = paired.BASE.stat()
    g.check(
        base.st_uid == os.getuid() and not base.st_mode & 0o022,
        "unsafe application support directory",
    )
    profile = args.profile
    g.private(profile)
    witness = mesh.load(profile / "physical-pair-clean.json")
    name = subprocess.check_output(
        ["/usr/sbin/scutil", "--get", "LocalHostName"], text=True
    ).strip()
    g.check(
        name == witness["device"] and witness["generation"] > 0 and args.home,
        "wrong computer",
    )
    g.check(
        args.uv.is_absolute() and args.uv.is_file() and os.access(args.uv, os.X_OK),
        "missing uv",
    )
    g.check(
        args.python.is_absolute()
        and args.python.is_file()
        and subprocess.check_output(
            [
                args.python,
                "-I",
                "-B",
                "-c",
                "import sys;print(sys.version_info[:2] == (3,12))",
            ],
            text=True,
        ).strip()
        == "True",
        "expected Python 3.12",
    )
    local = {
        "profile": str(profile),
        "home": args.home,
        "device": name,
        "group": witness["group"],
        "zone": args.zone,
        "uv": str(args.uv.resolve()),
        "uvHash": paired.sha(args.uv.read_bytes()),
        "python": str(args.python),
    }
    if name == args.home:
        g.check(
            args.registration and args.accounts and args.chrome_profile,
            "need calendar registration and local identities",
        )
        g.private(args.registration)
        raw = args.registration.read_bytes()
        registration = json.loads(raw)
        g.check(
            len(set(args.accounts)) == len(args.accounts)
            and all(paired.settings.email_ok(a) for a in args.accounts)
            and "web" in registration
            and "http://localhost:8765/oauth2callback"
            in registration["web"]["redirect_uris"],
            "use the existing multi-account application registration",
        )
        local.update(
            accounts=args.accounts,
            access="native",
            registration=str(args.registration),
            registrationHash=paired.sha(raw),
            chromeProfile=args.chrome_profile,
        )
    else:
        cfg = mesh.load(mesh.CONFIG)
        g.check(
            cfg["stage"] == 2 and not cfg["paused"] and len(cfg["emails"]) == 3,
            "expected current Google worker",
        )
        route = mesh.load(paired.PERSONAL / "route.json")
        g.check(
            route["zone"] == cfg["zone"] == args.zone
            and route["connector"]["account"] == cfg["emails"][0],
            "mismatched routes",
        )
        local.update(
            accounts=cfg["emails"], access="workspace", destination=route["destination"]
        )
    package = args.package
    g.check(
        package.is_dir() and package.resolve() == package and not package.is_symlink(),
        "invalid helper package",
    )
    hashes = mesh.load(package / "hashes.json")
    for f in FILES:
        g.check(
            paired.sha((package / f).read_bytes())
            == hashes["modules"][f]
            == paired.sha((SOURCE / f).read_bytes()),
            "source mismatch",
        )
    with tempfile.TemporaryDirectory(dir=paired.BASE, prefix=".paired-") as temp:
        candidate = Path(temp) / "new"
        shutil.copytree(package, candidate, symlinks=True)
        g.check(
            not any(p.is_symlink() for p in candidate.rglob("*")), "unexpected link"
        )
        verify_install(candidate, hashes)
        checked_file(
            candidate / "local.json", json.dumps(dict(local, **hashes)).encode()
        )
        g.check(not os.path.lexists(root), "concurrent install")
        candidate.rename(root)
    print("Installed paired helpers. No scheduled service or profile change.")


def verify_install(root, local, *, upgrading=False):
    g.private(root)
    cli = root / "bin" / paired.BIN.name
    app = root / paired.APP.name
    g.check(
        paired.sha(cli.read_bytes()) == local["bridgeHash"]
        and paired.sha((app / "Contents/MacOS/CalendarSyncPaired").read_bytes())
        == local["appleHash"],
        "helper changed",
    )
    files = set(FILES)
    for module in ("paired_settings.py", "paired_guard.py"):
        if upgrading and module not in local["modules"]:
            g.check(not os.path.lexists(root / module), "unexpected settings file")
            files.remove(module)
    g.check(set(local["modules"]) == files, "unrecognized modules")
    for f in files:
        g.check(
            (root / f).resolve() == root / f
            and paired.sha((root / f).read_bytes()) == local["modules"][f],
            "module changed",
        )
    for target in (cli, app):
        subprocess.run(
            ["/usr/bin/codesign", "--verify", "--deep", "--strict", target], check=True
        )


def arguments(local):
    uv = Path(local["uv"])
    g.check(
        uv.resolve() == uv and paired.sha(uv.read_bytes()) == local["uvHash"],
        "uv changed",
    )
    args = [
        str(uv),
        "tool",
        "run",
        "--offline",
        "--python",
        local["python"],
        "--from",
        "workspace-mcp@2.1.0",
    ]
    if local["access"] == "native":
        args.extend(["--with", "keyring==25.6.0"])
    return [*args, "python", "-E", "-s", "-B", str(paired.ROOT / "paired.py"), "sync"]


def register():
    local = mesh.load(paired.ROOT / "local.json")
    verify_install(paired.ROOT, local)
    g.check(
        JOB.parent.resolve() == JOB.parent and not os.path.lexists(JOB),
        "job already exists",
    )
    g.check(
        (Path(local["profile"]) / ".standard-after-calendar-pilot").is_file(),
        "verify retirement first",
    )
    current = paired.Bridge(local).call("inspect")
    g.check(
        current["jobs"]
        and not current["jobs"]["active"]
        and not current["jobs"]["pending"]
        and current["jobs"]["home"] == local["home"],
        "expected a staged group",
    )
    spec = {
        "Label": LABEL,
        "ProgramArguments": arguments(local),
        "RunAtLoad": True,
        "StartInterval": 300,
        "ProcessType": "Background",
        "LimitLoadToSessionType": "Aqua",
    }
    checked_file(JOB, plistlib.dumps(spec))
    subprocess.run(["/usr/bin/plutil", "-lint", JOB], check=True)
    domain = f"gui/{os.getuid()}"
    subprocess.run(["/bin/launchctl", "bootstrap", domain, JOB], check=True)
    subprocess.run(
        ["/bin/launchctl", "print", domain + "/" + LABEL],
        check=True,
        stdout=subprocess.DEVNULL,
    )


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="action", required=True)
    p = commands.add_parser("build")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--bridge", type=Path, required=True)
    p = commands.add_parser("install")
    p.add_argument("--profile", type=Path, required=True)
    p.add_argument("--package", type=Path, required=True)
    p.add_argument("--home", required=True)
    p.add_argument("--uv", type=Path, required=True)
    p.add_argument("--python", type=Path, required=True)
    p.add_argument(
        "--zone", default=g.default_zone(), required=g.default_zone() is None
    )
    p.add_argument("--registration", type=Path)
    p.add_argument("--chrome-profile")
    p.add_argument("--accounts", nargs="+")
    commands.add_parser("register")
    args = parser.parse_args()
    if args.action == "build":
        hashes = build(args.output, args.bridge)
        checked_file(args.output / "hashes.json", json.dumps(hashes).encode())
        print(json.dumps(hashes))
    elif args.action == "install":
        install(args)
    else:
        register()


if __name__ == "__main__":
    main()
