"""Mac-only Google Calendar sign-in for paired jobs without a Workspace server."""

import hashlib
import json
import re
import secrets
import subprocess
import time
import webbrowser
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlsplit

import google_direction as g

SCOPES = [
    "https://www.googleapis.com/auth/calendar." + s
    for s in ("events.owned", "calendarlist.readonly", "freebusy")
]
SERVICE = "org.synthesiswork.calendar-sync.paired-calendars"
CALLBACK = "http://localhost:8765/oauth2callback"


class Profile:
    def __init__(self, directory):
        g.check(
            re.fullmatch(r"Default|Profile [0-9]+", directory),
            "verify the local Chrome profile",
        )
        self.directory = directory

    def open(self, url, new=0, autoraise=True):
        parts = urlsplit(url)
        fields = parse_qs(parts.query)
        redirect = urlsplit(fields["redirect_uri"][0])
        g.check(
            parts.scheme == "https"
            and parts.netloc == "accounts.google.com"
            and redirect.scheme == "http"
            and (redirect.hostname == "127.0.0.1" or redirect.geturl() == CALLBACK)
            and redirect.port
            and fields.get("code_challenge_method") == ["S256"]
            and set(fields["scope"][0].split()) == set(SCOPES),
            "invalid Google sign-in request",
        )
        subprocess.run(
            [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "--profile-directory=" + self.directory,
                url,
            ],
            check=True,
            timeout=10,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        return True


def receive(path, host, state):
    target = urlsplit(path)
    fields = parse_qs(target.query, max_num_fields=25)
    if not (
        host == "localhost:8765"
        and not target.netloc
        and not target.scheme
        and target.path == "/oauth2callback"
        and not target.fragment
        and len(fields.get("state", [])) == 1
        and secrets.compare_digest(fields["state"][0].encode(), state.encode())
    ):
        return None
    if "error" in fields or len(fields.get("code", [])) != 1:
        return False
    return fields["code"][0]


def web_consent(flow, profile, email):
    flow.redirect_uri = CALLBACK
    url, state = flow.authorization_url(
        access_type="offline",
        prompt="select_account consent",
        login_hint=email,
        include_granted_scopes="false",
    )
    reply = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            code = receive(self.path, self.headers.get("Host"), state)
            if code is None:
                self.send_error(400)
                return
            reply.append(code)
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.end_headers()
            self.wfile.write(b"Return to Calendar Sync to check the selected account.")

    class Loopback(HTTPServer):
        def get_request(self):
            connection, address = super().get_request()
            connection.settimeout(5)
            return connection, address

        def handle_error(self, *args):
            pass

    with Loopback(("127.0.0.1", 8765), Handler) as listener:
        listener.timeout = 2
        profile.open(url)
        deadline = time.monotonic() + 900
        while not reply and time.monotonic() < deadline:
            listener.handle_request()
    g.check(reply and reply[0], "calendar consent was not completed")
    flow.fetch_token(code=reply[0])
    return flow.credentials


def principal(service, email, zone):
    row = (
        service.calendarList()
        .get(calendarId="primary", fields="id,primary,accessRole,timeZone")
        .execute()
    )
    g.check(
        row["id"] == email
        and row["accessRole"] == "owner"
        and row["primary"]
        and row["timeZone"] == zone.key,
        "wrong primary identity, timezone or role",
    )
    return service


def connect(local, email, zone, *, interactive=False):
    from pathlib import Path

    from google.auth.transport.requests import Request
    from google.oauth2.credentials import Credentials
    from google_auth_oauthlib.flow import InstalledAppFlow
    from googleapiclient.discovery import build
    from googleapiclient.errors import HttpError
    from keyring.backends.macOS import Keyring

    path = Path(local["registration"])
    g.private(path)
    raw = path.read_bytes()
    g.check(
        hashlib.sha256(raw).hexdigest() == local["registrationHash"],
        "desktop registration changed",
    )
    saved = json.loads(raw)
    kind = "web" if "web" in saved else "installed"
    client = saved[kind]
    g.check(
        kind == "installed" or CALLBACK in client["redirect_uris"],
        "unregistered local callback",
    )
    registration = {
        kind: {
            "client_id": client["client_id"],
            "client_secret": client["client_secret"],
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token",
            "redirect_uris": [CALLBACK if kind == "web" else "http://127.0.0.1"],
        }
    }
    vault = Keyring()
    name = hashlib.sha256(
        (local["group"] + "\0" + client["client_id"] + "\0" + email).encode()
    ).hexdigest()
    refresh = vault.get_password(SERVICE, name)
    if not refresh:
        g.check(interactive, "calendar sign-in required")
        webbrowser.register("calendar-profile", None, Profile(local["chromeProfile"]))
        flow = InstalledAppFlow.from_client_config(
            registration, SCOPES, autogenerate_code_verifier=True
        )
        creds = (
            web_consent(flow, Profile(local["chromeProfile"]), email)
            if kind == "web"
            else flow.run_local_server(
                host="127.0.0.1",
                port=0,
                browser="calendar-profile",
                timeout_seconds=900,
                login_hint=email,
                prompt="select_account consent",
                access_type="offline",
                include_granted_scopes="false",
                authorization_prompt_message=None,
                success_message="Return to Calendar Sync to verify the selected account.",
            )
        )
        g.check(
            creds.refresh_token
            and set(creds.granted_scopes or creds.scopes) == set(SCOPES),
            "unexpected calendar scopes",
        )
    else:
        creds = Credentials(
            None,
            refresh_token=refresh,
            token_uri="https://oauth2.googleapis.com/token",
            client_id=client["client_id"],
            client_secret=client["client_secret"],
            scopes=SCOPES,
        )
        creds.refresh(Request())
    try:
        service = principal(
            build("calendar", "v3", credentials=creds, cache_discovery=False),
            email,
            zone,
        )
    except HttpError as err:
        if err.resp.status == 403:
            raise g.Halt(
                "Google denied Calendar access. Verify API enablement, consent and organization policy."
            ) from None
        raise
    if not refresh or creds.refresh_token != refresh:
        vault.set_password(SERVICE, name, creds.refresh_token)
        g.check(
            vault.get_password(SERVICE, name) == creds.refresh_token,
            "grant storage failed",
        )
    return service
