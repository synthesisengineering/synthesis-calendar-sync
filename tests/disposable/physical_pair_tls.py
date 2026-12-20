"""One-run, mutually pinned TLS transport for the invented two-computer trial."""

import argparse
import hashlib
import hmac
import http.client
import ipaddress
import json
import os
import re
import socket
import ssl
import subprocess
import threading
import time
from contextlib import closing, contextmanager
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from calendars import Handler
from physical_pair_service import STEPS, require

LOOPBACK = "127.0.0.1"
SERVER_NAME = "travel.calendar-fixture.invalid"
PRIVATE_NETWORKS = tuple(
    ipaddress.ip_network(n) for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
)
OUTLOOK_EVENTS = "/outlook/me/calendars/office/events"
MOVED_SOURCE = "/google/calendars/studio/events/moved-source-object"
READ_PATHS = {
    "/google/users/me/calendarList",
    "/google/users/me/calendarList/primary",
    "/google/calendars/studio/acl",
    "/google/calendars/studio/events",
    "/outlook/me",
    "/outlook/me/calendars",
    "/outlook/me/calendars/office/calendarPermissions",
    "/outlook/me/calendars/office/calendarView",
    OUTLOOK_EVENTS,
}
HOME_PHASES = {name for name, roles in STEPS if "home" in roles}
MAX_BODY = 65536


def private_address(value):
    address = ipaddress.IPv4Address(value)
    require(
        str(address) == LOOPBACK
        or any(
            address in block
            and address not in (block.network_address, block.broadcast_address)
            for block in PRIVATE_NETWORKS
        ),
        "Choose one explicit private IPv4 interface address or the loopback rehearsal address.",
    )
    return str(address)


def fingerprint(pem):
    return hashlib.sha256(
        ssl.PEM_cert_to_DER_cert(Path(pem).read_text(encoding="ascii"))
    ).hexdigest()


def create_identity(role, directory):
    require(role in ("home", "travel"), "Choose Home or Travel.")
    directory.mkdir(mode=0o700, parents=True, exist_ok=False)
    certificate = directory / "public.pem"
    key = directory / "private.pem"
    name = f"{role}.calendar-fixture.invalid"
    # A self-signed, purpose-limited leaf acts as the single peer's explicit trust anchor.
    # Configuration input also works with macOS's system LibreSSL command.
    config = f"""[req]
prompt=no
distinguished_name=identity
[identity]
CN={name}
[leaf]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage={"serverAuth" if role == "travel" else "clientAuth"}
subjectAltName=DNS:{name}
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid:always
"""
    settings = directory / "request.cnf"
    settings.write_text(config, encoding="ascii")
    subprocess.run(
        [
            "openssl",
            "req",
            "-new",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-sha256",
            "-days",
            "1",
            "-config",
            str(settings),
            "-extensions",
            "leaf",
            "-keyout",
            str(key),
            "-out",
            str(certificate),
        ],
        capture_output=True,
        timeout=20,
        check=True,
    )
    os.chmod(key, 0o600)
    return {"public_certificate": str(certificate), "sha256": fingerprint(certificate)}


def tls_context(role, keys, peer, expected):
    require(
        bool(re.fullmatch(r"[0-9a-f]{64}", expected))
        and hmac.compare_digest(fingerprint(peer), expected),
        "The peer certificate does not match its separately verified SHA-256 fingerprint.",
    )
    key = keys / "private.pem"
    require(
        key.is_file()
        and not key.is_symlink()
        and (os.name == "nt" or key.stat().st_mode & 0o077 == 0),
        "The local private key must be a private file.",
    )
    context = ssl.SSLContext(
        ssl.PROTOCOL_TLS_SERVER if role == "travel" else ssl.PROTOCOL_TLS_CLIENT
    )
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.verify_mode = ssl.CERT_REQUIRED
    context.load_verify_locations(cafile=str(peer))
    context.load_cert_chain(str(keys / "public.pem"), str(key))
    return context


def verify_socket(sock, expected):
    actual = hashlib.sha256(sock.getpeercert(binary_form=True)).hexdigest()
    if not hmac.compare_digest(actual, expected):
        raise ssl.SSLError("Unexpected fixture peer certificate")


def request_allowed(run, method, raw_path, body):
    if (
        not raw_path.startswith("/")
        or raw_path.startswith("//")
        or len(raw_path) > 8192
    ):
        return False
    url = urlsplit(raw_path)
    if url.scheme or url.netloc or url.fragment:
        return False
    path = url.path
    if path == "/physical-pair/" + run and not url.query:
        if method == "GET":
            return not body
        if method != "POST" or len(body) > 4096:
            return False
        try:
            payload = json.loads(body)
        except (TypeError, ValueError):
            return False
        return (
            isinstance(payload, dict)
            and payload.get("role") == "home"
            and payload.get("phase") in HOME_PHASES
        )
    item = re.fullmatch(
        re.escape(OUTLOOK_EVENTS) + r"/outlook-item-[1-9][0-9]{0,8}", path
    )
    if method == "GET":
        # The returning worker must look up the current provider ID.
        # An old ID could return 404 while the moved event still exists.
        if raw_path == MOVED_SOURCE:
            return not body
        return not body and (path in READ_PATHS or bool(item))
    if method == "POST":
        return path == OUTLOOK_EVENTS and bool(body) and not url.query
    return bool(item) and (
        (method == "PATCH" and bool(body)) or (method == "DELETE" and not body)
    )


class FixtureGateway(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, bind, run, minutes, handler):
        require(
            1 <= minutes <= 60 and re.fullmatch(r"[0-9a-f]{32}", run),
            "Use a current fixture run and a duration of 1–60 minutes.",
        )
        self.run = run
        self.deadline = time.monotonic() + 60 * minutes
        self.stopped = threading.Event()
        self.closed = threading.Event()
        self.requests = {}
        self.cancellation_lookups = 0
        self.count_lock = threading.Lock()
        super().__init__(bind, handler)
        self.timeout = 0.25

    def run_until_closed(self):
        try:
            while not self.stopped.is_set() and time.monotonic() < self.deadline:
                self.handle_request()
        finally:
            self.server_close()
            self.closed.set()


class GatewayHandler(Handler):
    timeout = 12

    def handle_api(self):
        if time.monotonic() >= self.server.deadline:
            return self.reply(410)
        try:
            lengths = self.headers.get_all("Content-Length", [])
            require(
                not self.headers.get("Transfer-Encoding") and len(lengths) <= 1,
                "Unsupported framing",
            )
            length = int(lengths[0]) if lengths else 0
            require(0 <= length <= MAX_BODY, "Body too large")
            body = self.rfile.read(length)
            path = urlsplit(self.path)
            # The fully disposable rehearsal handles its Google authority inside Home's
            # process. No coordination, authorization or audit endpoint crosses TLS.
            docs = getattr(self.server, "rehearsal_documents", None)
            parts = path.path.strip("/").split("/")
            if docs and parts[:2] in (["drive", "v3"], ["v1", "documents"]):
                return docs.serve(self, parts, parse_qs(path.query), body)
            if not request_allowed(self.server.run, self.command, self.path, body):
                return self.reply(403)
            if self.headers.get("Authorization") not in (None, "Bearer disposable"):
                return self.reply(403)
            headers = {"X-Fixture-Device": "home"}
            if not path.path.startswith("/physical-pair/"):
                headers["Authorization"] = "Bearer disposable"
            if body:
                headers["Content-Type"] = "application/json"
            if revision := self.headers.get("If-Match"):
                headers["If-Match"] = revision
            with closing(self.server.destination()) as dest:
                dest.request(
                    self.command, self.path, body=body or None, headers=headers
                )
                with dest.getresponse() as response:
                    data = response.read(1024 * 1024 + 1)
                    require(len(data) <= 1024 * 1024, "Oversized fixture reply")
                    with self.server.count_lock:
                        key = (
                            "phase"
                            if path.path.startswith("/physical-pair/")
                            else path.path.split("/")[1]
                        )
                        self.server.requests[key] = self.server.requests.get(key, 0) + 1
                        if self.path == MOVED_SOURCE and response.status == 404:
                            self.server.cancellation_lookups += 1
                    self.reply(
                        response.status,
                        data,
                        response.getheader("Content-Type", "application/json"),
                        response.getheader("ETag"),
                    )
                    if (
                        getattr(self.server, "close_after_home_finishes", False)
                        and key == "phase"
                        and response.status == 200
                        and json.loads(data).get("phase") in ("complete", "aborted")
                    ):
                        # A concurrent human status check may be the first final reply.
                        # Leave both participants time to receive their own completion.
                        self.server.deadline = min(
                            self.server.deadline, time.monotonic() + 5
                        )
        except (ValueError, KeyError, TypeError):
            self.reply(400)
        except (OSError, http.client.HTTPException):
            self.reply(502)


class TravelHandler(GatewayHandler):
    def handle(self):
        try:
            self.connection.settimeout(12)
            self.connection.do_handshake()
            verify_socket(self.connection, self.server.peer_pin)
        except (ValueError, OSError):
            return
        return super().handle()


def travel_gateway(fixture, address, port, keys, peer, pin, minutes):
    context = tls_context("travel", keys, peer, pin)
    gateway = FixtureGateway(
        (private_address(address), port), fixture.run_id, minutes, TravelHandler
    )
    gateway.peer_pin = pin
    gateway.socket = context.wrap_socket(
        gateway.socket, server_side=True, do_handshake_on_connect=False
    )
    # Only this live in-process PairService can be a destination. The operator cannot choose a backend.
    gateway.destination = lambda: http.client.HTTPConnection(
        LOOPBACK, fixture.server_port, timeout=12
    )
    return gateway


def secure_connection(address, port, context, pin):
    conn = http.client.HTTPConnection(SERVER_NAME, port, timeout=12)
    raw = socket.create_connection((address, port), timeout=12)
    try:
        conn.sock = context.wrap_socket(raw, server_hostname=SERVER_NAME)
        verify_socket(conn.sock, pin)
    except BaseException:
        raw.close()
        conn.close()
        raise
    return conn


def home_gateway(
    address, tls_port, local_port, run, keys, peer, pin, minutes, *, rehearsal=None
):
    address = private_address(address)
    require(
        0 < tls_port <= 65535 and re.fullmatch(r"[0-9a-f]{32}", run),
        "Supply Travel's TLS port and run ID.",
    )
    context = tls_context("home", keys, peer, pin)

    def destination():
        return secure_connection(address, tls_port, context, pin)

    with closing(destination()) as conn:
        conn.request("GET", "/physical-pair/" + run)
        with conn.getresponse() as response:
            require(
                response.status == 200,
                "The pinned Travel peer did not recognize this trial.",
            )
            state = json.loads(response.read(65536))
    require(
        state["run_id"] == run and state["phase"] == "admit",
        "Use a new trial awaiting both approvals.",
    )
    if rehearsal is None:
        require(
            state["mode"] == "physical"
            and state["port"] == local_port
            and 0 < local_port <= 65535,
            "Home and Travel must use the same loopback fixture port in a physical trial.",
        )
    else:
        require(
            state["mode"] == "rehearsal" and address == LOOPBACK and local_port == 0,
            "Local rehearsal only.",
        )
    gateway = FixtureGateway((LOOPBACK, local_port), run, minutes, GatewayHandler)
    gateway.destination = destination
    gateway.rehearsal_documents = rehearsal
    gateway.close_after_home_finishes = True
    return gateway


@contextmanager
def running(gateway):
    thread = threading.Thread(target=gateway.run_until_closed, daemon=True)
    thread.start()
    try:
        yield gateway
    finally:
        gateway.stopped.set()
        thread.join(timeout=3)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    keys = sub.add_parser(
        "keys", help="Create this Mac's one-day certificate and private key"
    )
    keys.add_argument("--role", required=True, choices=("home", "travel"))
    keys.add_argument("--dir", type=Path, required=True)
    home = sub.add_parser("home", help="Start Home's fixed loopback fixture adapter")
    home.add_argument("--travel-address", required=True)
    home.add_argument("--tls-port", type=int, required=True)
    home.add_argument("--port", type=int, required=True)
    home.add_argument("--run-id", required=True)
    home.add_argument("--keys", type=Path, required=True)
    home.add_argument("--travel-cert", type=Path, required=True)
    home.add_argument("--travel-sha256", required=True)
    home.add_argument("--minutes", type=int, default=30)
    args = parser.parse_args()
    if args.command == "keys":
        print(json.dumps(create_identity(args.role, args.dir), indent=2))
    else:
        gateway = home_gateway(
            args.travel_address,
            args.tls_port,
            args.port,
            args.run_id,
            args.keys,
            args.travel_cert,
            args.travel_sha256,
            args.minutes,
        )
        print(
            f"Home fixture ready on loopback port {gateway.server_port} for up to {args.minutes} minutes.",
            flush=True,
        )
        gateway.run_until_closed()


if __name__ == "__main__":
    main()
