"""Loopback Drive file discovery and revision-checked Google Docs editing.

The service records its own observations. It has no device keys and never
decodes a coordination snapshot.
"""

import base64
import hashlib
import json
import socket
import threading
from collections import Counter

DOC_TYPE = "application/vnd.google-apps.document"
TAB = "t.0"


def issue(message, code="INVALID_ARGUMENT"):
    return {"error": {"status": code, "message": message}}


def utf16_units(text):
    return len(text.encode("utf-16-le")) // 2


class GoogleDocuments:
    def __init__(self):
        self.lock = threading.RLock()
        self.files = {}
        self.online = True
        self.visible = True
        self.lose_reply_for = None
        self.barrier = None
        self.contending = set()
        self.raced_reads = []
        self.rejections = []
        self.lost = []
        self.delay_device = None
        self.delay_after = 0
        self.ack_committed = threading.Event()
        self.release_ack = threading.Event()
        self.delayed_ack = None
        self.writes = Counter()
        self.calls = Counter()
        self.outage = Counter()
        self.revoked = set()
        self.denied = Counter()
        self.reads = Counter()
        self.nonces = set()
        self.privacy_failures = 0
        self.sensitive = {
            "School band instrument fitting",
            "Write the coast trail handbook",
            "Museum trustee meeting",
            "desk@example.invalid",
            "Take my child to a family appointment",
            "calendar.notion.so",
        }

    def race_next_writes(self, devices):
        with self.lock:
            self.contending = set(devices)
            self.barrier = threading.Barrier(len(self.contending), timeout=7)

    def delay_success(self, device, ordinal):
        with self.lock:
            self.delay_device = device
            self.delay_after = ordinal
            self.ack_committed.clear()
            self.release_ack.clear()

    def audit(self):
        with self.lock:
            return {
                "files_created": len(self.files),
                "documents": [
                    {
                        "id": ident,
                        "revision": doc["revision"],
                        "bytes": len(doc["text"].encode()),
                        "sha256": hashlib.sha256(doc["text"].encode()).hexdigest(),
                    }
                    for ident, doc in self.files.items()
                ],
                "applied_by_device": dict(self.writes),
                "reads_by_device": dict(self.reads),
                "endpoint_requests": dict(self.calls),
                "contending_writes": list(self.raced_reads),
                "stale_responses": list(self.rejections),
                "lost_responses": list(self.lost),
                "delayed_successful_response": (
                    dict(self.delayed_ack) if self.delayed_ack else None
                ),
                "rejected_during_outage": dict(self.outage),
                "expired_grant_requests": dict(self.denied),
                "envelopes_with_distinct_nonces": len(self.nonces),
                "privacy_failures": self.privacy_failures,
            }

    def note_ciphertext(self, text):
        prefix = "scs-coord-v1."
        if not text.startswith(prefix) or any(item in text for item in self.sensitive):
            self.privacy_failures += 1
            return
        try:
            payload = text[len(prefix) :]
            raw = base64.b64decode(
                payload + "=" * (-len(payload) % 4), altchars=b"-_", validate=True
            )
        except ValueError:
            self.privacy_failures += 1
            return
        if (
            len(raw) < 28
            or raw[:12] in self.nonces
            or any(item.encode() in raw for item in self.sensitive)
        ):
            self.privacy_failures += 1
        self.nonces.add(raw[:12])

    def serve(self, handler, parts, query, raw):
        method = handler.command
        device = handler.headers.get("X-Fixture-Device")
        if not device or handler.headers.get("Authorization") != "Bearer disposable":
            return handler.reply(
                401, issue("Use the disposable group credential.", "UNAUTHENTICATED")
            )
        try:
            body = json.loads(raw) if raw else {}
        except ValueError:
            return handler.reply(400, issue("Malformed JSON."))
        batch = (
            len(parts) == 3
            and parts[:2] == ["v1", "documents"]
            and parts[2].endswith(":batchUpdate")
        )
        wait = None
        with self.lock:
            if device in self.revoked:
                self.denied[device] += 1
                return handler.reply(
                    403, issue("Device permission was revoked.", "PERMISSION_DENIED")
                )
            if not self.online:
                self.outage[device] += 1
                return handler.reply(
                    503, issue("Simulated document outage.", "UNAVAILABLE")
                )
            if batch and method == "POST" and device in self.contending:
                self.contending.remove(device)
                self.raced_reads.append(
                    {
                        "device": device,
                        "required": body.get("writeControl", {}).get(
                            "requiredRevisionId"
                        ),
                    }
                )
                wait = self.barrier
        if wait:
            # Both real clients submit a write from the same read before either is applied.
            try:
                wait.wait()
            except threading.BrokenBarrierError:
                return handler.reply(
                    503,
                    issue("The other contender did not submit a write.", "UNAVAILABLE"),
                )
        with self.lock:
            if parts[:2] == ["drive", "v3"]:
                status, value = self.drive(method, parts[2:], query, body)
            elif len(parts) == 3 and parts[:2] == ["v1", "documents"]:
                ident = parts[2].removesuffix(":batchUpdate")
                status, value = self.document(device, method, ident, batch, query, body)
            else:
                status, value = 404, issue("Unknown resource.", "NOT_FOUND")
            drop = status == 200 and batch and device == self.lose_reply_for
            delay = False
            if status == 200 and batch and device == self.delay_device:
                self.delay_after -= 1
                if self.delay_after == 0:
                    delay = True
                    self.delay_device = None
                    self.delayed_ack = {
                        "device": device,
                        "required": body["writeControl"]["requiredRevisionId"],
                        "committed": value["writeControl"]["requiredRevisionId"],
                        "delivered": False,
                    }
            if drop:
                self.lose_reply_for = None
                self.lost.append(
                    {
                        "device": device,
                        "required": body["writeControl"]["requiredRevisionId"],
                        "committed": value["writeControl"]["requiredRevisionId"],
                    }
                )
        if drop:
            # The independent server has committed; the requesting process receives no response.
            handler.close_connection = True
            try:
                handler.connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            handler.connection.close()
        else:
            if delay:
                self.ack_committed.set()
                self.release_ack.wait(15)
            handler.reply(status, value)
            if delay:
                handler.wfile.flush()
                with self.lock:
                    self.delayed_ack["delivered"] = True

    def drive(self, method, path, query, body):
        self.calls[f"Drive {method} /{'/'.join(path)}"] += 1
        if (
            method == "GET"
            and path == ["about"]
            and query == {"fields": ["user(permissionId)"]}
        ):
            return 200, {"user": {"permissionId": "fixture-document-owner"}}
        if path != ["files"]:
            return 404, issue("Unknown Drive resource.", "NOT_FOUND")
        if method == "GET":
            expression = query.get("q", [""])[0]
            if not all(
                term in expression
                for term in (
                    "trashed = false",
                    "'me' in owners",
                    DOC_TYPE,
                    "scsCoordinator",
                )
            ):
                return 400, issue(
                    "The file discovery query is missing its owner or application scope."
                )
            files = self.files.items() if self.visible else []
            return 200, {
                "files": [
                    {"id": ident, "appProperties": doc["properties"]}
                    for ident, doc in files
                ]
            }
        if method == "POST" and body.get("mimeType") == DOC_TYPE:
            props = body.get("appProperties", {})
            if props.get("scsCoordinator") != "v1" or not props.get("scsSetup"):
                return 400, issue("Missing coordination file properties.")
            ident = f"fixture-coordination-{len(self.files) + 1}"
            self.files[ident] = {"properties": dict(props), "text": "", "revision": 1}
            return 200, {"id": ident}
        return 400, issue("Unsupported file operation.")

    def document(self, device, method, ident, batch, query, body):
        doc = self.files.get(ident)
        if doc is None:
            return 404, issue("The document could not be found.", "NOT_FOUND")
        text = doc["text"]
        revision = f"r{doc['revision']}"
        end = 1 + utf16_units(text)
        if not batch and method == "GET":
            self.calls["Docs GET document"] += 1
            self.reads[device] += 1
            if query.get("includeTabsContent") != ["true"]:
                return 400, issue("This document requires tab content.")
            element = {
                "startIndex": 1,
                "endIndex": end + 1,
                "textRun": {"content": text + "\n"},
            }
            paragraph = {
                "startIndex": 1,
                "endIndex": end + 1,
                "paragraph": {"elements": [element]},
            }
            return 200, {
                "documentId": ident,
                "revisionId": revision,
                "tabs": [
                    {
                        "tabProperties": {"tabId": TAB},
                        "documentTab": {
                            "body": {
                                "content": [
                                    {"endIndex": 1, "sectionBreak": {}},
                                    paragraph,
                                ]
                            }
                        },
                    }
                ],
            }
        if not batch or method != "POST":
            return 405, issue("Unknown document operation.")
        self.calls["Docs POST batchUpdate"] += 1
        required = body.get("writeControl", {}).get("requiredRevisionId")
        if not required:
            return 400, issue("A required revision is missing.")
        if required != revision:
            self.rejections.append(
                {"device": device, "required": required, "current": revision}
            )
            return 400, issue(
                "The provided revision ID does not match the current revision of the document."
            )
        operations = body.get("requests", [])
        updated = text
        for op in operations:
            if "deleteContentRange" in op:
                valid = {"startIndex": 1, "endIndex": end, "tabId": TAB}
                if op["deleteContentRange"].get("range") != valid or not updated:
                    return 400, issue("Invalid content range.")
                updated = ""
            elif "insertText" in op:
                insert = op["insertText"]
                if insert.get("location") != {
                    "index": 1,
                    "tabId": TAB,
                } or not isinstance(insert.get("text"), str):
                    return 400, issue("Invalid insertion.")
                updated = insert["text"] + updated
            else:
                return 400, issue("Unsupported document editing operation.")
        if not operations:
            return 400, issue("Missing document operations.")
        doc["text"] = updated
        doc["revision"] += 1
        self.note_ciphertext(updated)
        self.writes[device] += 1
        return 200, {
            "documentId": ident,
            "replies": [{} for _ in operations],
            "writeControl": {"requiredRevisionId": f"r{doc['revision']}"},
        }
