"""Verify fenced writes and read-only settlement using a real loopback-only OpenSSH authority."""

import argparse
import contextlib
import getpass
import os
import shlex
import shutil
import socket
import subprocess
import tempfile
import threading
from pathlib import Path

from calendars import Calendars, instant
from failover import Device, check, stop, until


def key_entry(path):
    return " ".join(path.read_text().split()[:2])


@contextlib.contextmanager
def authority(root, binary):
    ssh, sshd, keygen = (shutil.which(name) for name in ("ssh", "sshd", "ssh-keygen"))
    if not all((ssh, sshd, keygen)):
        raise RuntimeError(
            "Install OpenSSH client and server to run the loopback check"
        )
    for name in ("host", "device"):
        subprocess.run(
            [keygen, "-q", "-N", "", "-t", "ed25519", "-f", root / name], check=True
        )
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    # Validate the real command emitted by the product before isolating the server's data directory.
    service = root / "serve"
    service.write_text(
        '#!/bin/sh\n[ "$SSH_ORIGINAL_COMMAND" = "synthesis-calendar-sync --json coordination serve" ] || exit 47\nexec '
        + shlex.join(
            [
                str(binary),
                "--json",
                "--data-dir",
                str(root / "authority"),
                "coordination",
                "serve",
            ]
        )
        + "\n"
    )
    service.chmod(0o700)
    server_conf = root / "sshd.conf"
    server_conf.write_text(
        f'Port {port}\nListenAddress 127.0.0.1\nHostKey "{root / "host"}"\nPidFile "{root / "sshd.pid"}"\n'
        f'AuthorizedKeysFile "{root / "device.pub"}"\nAllowUsers {getpass.getuser()}\nForceCommand {shlex.quote(str(service))}\n'
        "AuthenticationMethods publickey\nStrictModes yes\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n"
        "UsePAM no\nDisableForwarding yes\nPermitTTY no\nPermitUserRC no\n"
    )
    known = root / "known_hosts"
    prefix = f"[127.0.0.1]:{port} "
    known.write_text(prefix + key_entry(root / "host.pub") + "\n")
    client_conf = root / "ssh.conf"
    client_conf.write_text(
        f"Host fixture-authority\n HostName 127.0.0.1\n Port {port}\n User {getpass.getuser()}\n"
        f' IdentityFile "{root / "device"}"\n IdentitiesOnly yes\n IdentityAgent none\n'
        f' UserKnownHostsFile "{known}"\n GlobalKnownHostsFile /dev/null\n'
    )
    shim_dir = root / "bin"
    shim_dir.mkdir()
    shim = shim_dir / "ssh"
    shim.write_text(
        "#!/bin/sh\nexec " + shlex.join([ssh, "-F", str(client_conf)]) + ' "$@"\n'
    )
    shim.chmod(0o700)
    with (root / "server.log").open("w") as log:
        proc = subprocess.Popen(
            [sshd, "-D", "-e", "-f", server_conf], stdout=log, stderr=log
        )
        try:

            def ready():
                if proc.poll() is not None:
                    raise RuntimeError((root / "server.log").read_text())
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        return True
                except OSError:
                    return False

            until(ready, "Local OpenSSH server did not start", 8)
            yield (
                str(shim_dir) + os.pathsep + os.environ["PATH"],
                known,
                prefix + key_entry(root / "device.pub") + "\n",
            )
        finally:
            proc.terminate()
            proc.wait(timeout=5)


def verify(binary, root):
    calendars = Calendars()
    threading.Thread(target=calendars.serve_forever, daemon=True).start()
    worker = None
    try:
        with authority(root, binary) as (path, known, wrong_host):
            home, travel = [
                Device(binary, root / "profiles", name, calendars)
                for name in ("home", "travel")
            ]
            for device in (home, travel):
                device.env["PATH"] = path
            route = home.run(
                "route", "add", "--from", "google/studio", "--to", "outlook/office"
            )["id"]
            home.run("migration", "leave", "--confirm")
            home.run(
                "enable", route, "--approval", home.run("preview", route)["approval"]
            )
            for device in (home, travel):
                state = device.run(
                    "coordination",
                    "attach",
                    "--ssh",
                    "fixture-authority",
                    "--device",
                    device.name,
                )
                check(state["role"] == "viewer", "An attached device became a writer")
            for name in ("home", "travel"):
                home.run("coordination", "enroll", name)
            home.run("migration", "leave", "--confirm")
            travel.run("coordination", "pull")
            travel.run("migration", "leave", "--confirm")
            result = home.run("sync")
            check(
                result["synced"]
                and not result["errors"]
                and len(calendars.history) == 1,
                "Ordinary SSH-coordinated sync failed",
            )
            expected = known.read_text()
            known.write_text(wrong_host)
            try:
                check(
                    "error" in home.run("sync", ok=False),
                    "A changed SSH host key was trusted",
                )
                check(
                    len(calendars.history) == 1,
                    "A device wrote without its authenticated authority",
                )
            finally:
                known.write_text(expected)
            with calendars.lock:
                calendars.cloud_original(
                    "google",
                    "garden",
                    "Community garden rota",
                    instant(10),
                    instant(10, 30),
                )
                calendars.capture = "outlook"
            worker = home.start("sync")
            check(
                calendars.committed.wait(25),
                "The second real provider request did not arrive",
            )
            stop(worker)
            worker = None
            calendars.release_response.set()
            key = calendars.history[-1]["key"]
            calendars.invisible.add(key)
            home.run("migration", "observe")
            before = len(calendars.history)
            pending = travel.run("coordination", "settle")["coordination"]
            check(
                pending["in_flight"] == 1 and pending["settling"],
                "Ambiguous outcome cleared in observation",
            )
            calendars.invisible.remove(key)
            result = travel.run("sync")
            check(
                result["settled"] == 1 and result["coordination"]["observing"],
                "Read-only sync did not settle the exact provider receipt",
            )
            check(
                result["coordination"]["in_flight"] == 0
                and len(calendars.history) == before == 2,
                "Readback caused an additional write",
            )
            print(
                "Real OpenSSH verified two devices, a normal provider write, changed-host-key refusal, and passive settlement of a lost reply. Two provider writes total."
            )
    finally:
        calendars.release_response.set()
        if worker is not None:
            stop(worker)
        calendars.shutdown()
        calendars.server_close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, required=True, help="CLI built with disposable-providers"
    )
    parser.add_argument(
        "--key-root",
        type=Path,
        required=True,
        help="Existing private directory with trusted ownership from the root; OpenSSH checks each ancestor",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(
        prefix="calendar-ssh-", dir=args.key_root.resolve()
    ) as work:
        verify(args.binary.resolve(), Path(work))


if __name__ == "__main__":
    main()
