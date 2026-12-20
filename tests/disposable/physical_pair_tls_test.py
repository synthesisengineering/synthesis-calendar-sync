"""Exercise the two TLS identities, fixed destination and route restrictions on loopback."""

import http.client
import json
import ssl
import tempfile
from contextlib import closing
from pathlib import Path

from physical_pair_service import require
from physical_pair_tls import (
    LOOPBACK,
    create_identity,
    home_gateway,
    private_address,
    running,
    secure_connection,
    tls_context,
    travel_gateway,
)


def rehearse_transport(stack, service):
    folder = Path(
        stack.enter_context(tempfile.TemporaryDirectory(prefix="calendar-fixture-tls-"))
    )
    keys = {name: folder / name for name in ("home", "travel", "unpaired")}
    pins = {
        name: create_identity("travel" if name == "travel" else "home", dest)["sha256"]
        for name, dest in keys.items()
    }
    travel_cert = keys["travel"] / "public.pem"
    gateway = travel_gateway(
        service,
        LOOPBACK,
        0,
        keys["travel"],
        keys["home"] / "public.pem",
        pins["home"],
        5,
    )
    stack.enter_context(running(gateway))

    def request(context, target, method="GET", data=None):
        with closing(
            secure_connection(LOOPBACK, gateway.server_port, context, pins["travel"])
        ) as connection:
            connection.request(
                method, target, body=data, headers={"Content-Type": "application/json"}
            )
            with connection.getresponse() as response:
                response.read()
                return response.status

    phase = "/physical-pair/" + service.run_id
    actual = tls_context("home", keys["home"], travel_cert, pins["travel"])
    require(
        request(actual, phase) == 200, "The enrolled TLS pair could not read its trial."
    )

    def refused_certificate(context):
        try:
            request(context, phase)
        except (ssl.SSLError, http.client.RemoteDisconnected, ConnectionResetError):
            return True
        raise AssertionError("An unapproved peer authenticated.")

    stranger = tls_context("home", keys["unpaired"], travel_cert, pins["travel"])
    untrusted_travel = tls_context(
        "home", keys["home"], keys["unpaired"] / "public.pem", pins["unpaired"]
    )
    missing = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    missing.minimum_version = ssl.TLSVersion.TLSv1_3
    missing.load_verify_locations(cafile=str(travel_cert))
    result = {
        "paired_identity": True,
        "unpaired_home_refused": refused_certificate(stranger),
        "untrusted_travel_refused": refused_certificate(untrusted_travel),
        "missing_client_certificate_refused": refused_certificate(missing),
        "denied_routes": {
            "fixture_audit": request(actual, "/audit"),
            "coordination_document": request(actual, "/drive/v3/files"),
            "unrelated_run": request(actual, "/physical-pair/" + "0" * 32),
            "superseded_source": request(
                actual, "/google/calendars/studio/events/studio-a"
            ),
            "unrelated_source": request(
                actual, "/google/calendars/studio/events/studio-b"
            ),
            "source_lookup_arguments": request(
                actual,
                "/google/calendars/studio/events/moved-source-object?fields=summary",
            ),
            "source_change": request(
                actual,
                "/google/calendars/studio/events/moved-source-object",
                "PATCH",
                b"{}",
            ),
            "source_delete": request(
                actual, "/google/calendars/studio/events/moved-source-object", "DELETE"
            ),
            "google_calendar_write": request(
                actual, "/google/calendars/studio/events", "POST", b"{}"
            ),
            "foreign_destination_edit": request(
                actual, "/outlook/me/calendars/office/events/legacy", "PATCH", b"{}"
            ),
            "home_claiming_travel_phase": request(
                actual,
                phase,
                "POST",
                json.dumps({"role": "travel", "phase": "admit", "result": {}}).encode(),
            ),
        },
    }
    require(
        set(result["denied_routes"].values()) == {403}
        and not service.mutation_requests
        and not service.receipts,
        "A denied operation reached the fixture.",
    )
    denied = []
    for address in ("0.0.0.0", "224.0.0.1", "8.8.8.8", "example.invalid"):
        try:
            private_address(address)
        except ValueError:
            denied.append(address)
    require(len(denied) == 4, "A disallowed listener address was accepted.")
    result["invalid_addresses_rejected_before_binding"] = len(denied)
    result["calendar_writes_during_refusals"] = len(service.mutation_requests)
    home = home_gateway(
        LOOPBACK,
        gateway.server_port,
        0,
        service.run_id,
        keys["home"],
        travel_cert,
        pins["travel"],
        5,
        rehearsal=service.documents,
    )
    stack.enter_context(running(home))
    return home, gateway, result
