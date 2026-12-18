"""Owner operations on a disposable Google surface. No network or account."""

import unittest
from copy import deepcopy
from types import SimpleNamespace

import google_direction as g
import owner_events as actions
import paired_guard as guard
from test_google_direction import NOW, ZONE, Request, event

ME = "owner@example.invalid"
GUEST = "guest@example.invalid"
HOST = {"email": ME, "self": True}


class Rejection(RuntimeError):
    def __init__(self, code):
        self.resp = SimpleNamespace(status=code)


class Provider:
    def __init__(self):
        self.data = {}
        self.attempts = []
        self.dropped = False
        self.race = False
        self.unreadable = False
        self.meet = True
        self.pending = False

    def events(self):
        return self

    def calendarList(self):
        calendar = {
            "id": ME,
            "primary": True,
            "accessRole": "owner",
            "conferenceProperties": {
                "allowedConferenceSolutionTypes": ["hangoutsMeet"] if self.meet else []
            },
        }
        return SimpleNamespace(
            get=lambda calendarId: Request(
                lambda _: calendar if calendarId == "primary" else {}
            )
        )

    def get(self, *, eventId, calendarId):
        assert calendarId == "primary"

        def run(_):
            if self.unreadable:
                raise TimeoutError
            if eventId not in self.data:
                raise Rejection(404)
            return deepcopy(self.data[eventId])

        return Request(run)

    def insert(self, **kwargs):
        return self.patch(eventId=None, **kwargs)

    def patch(
        self,
        *,
        eventId,
        calendarId,
        body,
        sendUpdates,
        supportsAttachments,
        conferenceDataVersion,
    ):
        assert (
            calendarId == "primary"
            and supportsAttachments
            and conferenceDataVersion == 1
        )

        def run(headers):
            self.attempts.append((deepcopy(body), headers, sendUpdates))
            if eventId is None:
                if body["id"] in self.data:
                    raise Rejection(409)
                record = self.data[body["id"]] = dict(
                    body, organizer=HOST, status="confirmed"
                )
            else:
                record = self.data[eventId]
                if self.race or headers.get("If-Match") != record["etag"]:
                    raise Rejection(412)
                if body.get("attendeesOmitted"):
                    assert set(body) == {"attendeesOmitted", "attendees"}
                    [reply] = body["attendees"]
                    assert (
                        set(reply) == {"email", "responseStatus"}
                        and reply["email"] == ME
                    )
                    [me] = [g for g in record["attendees"] if g.get("self")]
                    me["responseStatus"] = reply["responseStatus"]
                else:
                    record.update(deepcopy(body))
            if "conferenceData" in body:
                conference = record["conferenceData"]
                conference["createRequest"]["status"] = {
                    "statusCode": "pending" if self.pending else "success"
                }
                if not self.pending:
                    conference["entryPoints"] = [
                        {
                            "entryPointType": "video",
                            "uri": "https://meet.example.invalid/room",
                        }
                    ]
            record["etag"] = "changed-" + str(len(self.attempts))
            if self.dropped:
                raise TimeoutError
            return deepcopy(record)

        return Request(run)


class Owner(unittest.TestCase):
    def setUp(self):
        self.cfg = {
            "emails": [ME],
            "key": "ae" * 32,
            "routing": {"enabled": [0]},
            "protected": [],
        }
        self.service = Provider()
        self.source = event(
            "example_20270316T150000Z",
            180,
            240,
            organizer=HOST,
            description="<p>Keep this</p>",
            recurringEventId="master",
            attendees=[{"email": GUEST, "responseStatus": "tentative"}],
            attachments=[{"title": "Notes.pdf"}],
            conferenceData={"conferenceId": "room"},
        )
        self.service.data[self.source["id"]] = self.source
        self.common = {"account": ME, "zone": ZONE.key}
        self.create = dict(
            self.common,
            mode="create",
            nonce="a3" * 16,
            guests=[],
            notify=False,
            changes={
                "title": "Studio",
                "busy": True,
                "visibility": "private",
                "when": {
                    "day": False,
                    "start": "2027-03-16 16:00",
                    "end": "2027-03-16 16:45",
                },
            },
        )

    def call(self, r):
        return actions.perform(self.service, self.cfg, 0, ZONE, NOW, r, guard)

    def select(self, **kw):
        c = guard.owner_controls(self.source, self.cfg, 0, ZONE)
        return dict(
            self.common,
            mode=c["kind"],
            event=c["event"],
            proof=c["proof"],
            notify=True,
            **kw,
        )

    def invited(self):
        self.source.update(
            organizer={"email": GUEST},
            attendees=[
                {"email": GUEST, "organizer": True, "responseStatus": "accepted"},
                {"email": ME, "self": True, "responseStatus": "needsAction"},
            ],
        )

    def test_new_event_and_timed_out_duplicate_response(self):
        self.service.dropped = True
        self.assertEqual(self.call(self.create)["state"], "saved")
        self.assertEqual(self.call(self.create)["state"], "saved")
        self.assertEqual(len(self.service.data), 2)
        row, headers, notify = self.service.attempts[0]
        self.assertEqual(notify, "none")
        self.assertEqual(headers, {})
        self.assertEqual(row["start"]["dateTime"], "2027-03-16T16:00:00-04:00")
        self.assertEqual(g.provenance(row), "original")
        self.assertNotIn("extendedProperties", row)
        self.assertEqual(self.service.attempts[1][0]["id"], row["id"])

    def test_all_day_new_invitation_requires_explicit_guest_notification(self):
        self.create["changes"]["when"] = {
            "day": True,
            "start": "2027-03-16 00:00",
            "end": "2027-03-18 00:00",
        }
        self.create["guests"] = [GUEST]
        with self.assertRaises(actions.Invalid):
            self.call(self.create)
        self.assertFalse(self.service.attempts)
        self.assertEqual(self.call(dict(self.create, notify=True))["state"], "saved")
        body, _, notify = self.service.attempts[0]
        self.assertEqual(body["end"], {"date": "2027-03-18"})
        self.assertEqual(body["attendees"], [{"email": GUEST}])
        self.assertEqual(notify, "all")

    def test_patch_preserves_series_guests_attachments_notes_and_call(self):
        before = deepcopy(self.source)
        change = self.select(
            changes={"title": "Studio two", "place": "Atrium", "busy": False}
        )
        self.assertEqual(self.call(change)["state"], "saved")
        patch, h, notify = self.service.attempts[0]
        self.assertEqual(
            patch,
            {
                "summary": "Studio two",
                "location": "Atrium",
                "transparency": "transparent",
            },
        )
        self.assertEqual(h, {"If-Match": "initial"})
        self.assertEqual(notify, "all")
        for k in (
            "attendees",
            "recurringEventId",
            "conferenceData",
            "attachments",
            "description",
            "start",
            "end",
        ):
            self.assertEqual(self.source[k], before[k])
        with self.assertRaises(actions.Invalid):
            self.call(change)
        self.assertEqual(len(self.service.attempts), 1)

    def test_guest_reply_patches_only_self_for_this_occurrence(self):
        self.invited()
        others = deepcopy(self.source["attendees"][:1])
        for response in ("accepted", "tentative", "declined"):
            result = self.call(self.select(response=response))
            self.assertEqual(result["state"], "saved")
            self.assertEqual(self.source["attendees"][:1], others)
            self.assertEqual(self.source["attendees"][-1]["responseStatus"], response)
            self.assertEqual(self.source["recurringEventId"], "master")
        self.call(self.select(response="declined"))
        self.assertEqual(len(self.service.attempts), 3)

    def test_stale_selection_wrong_role_omitted_attendees_and_reservations(self):
        edit = self.select(changes={"notes": "Local"})
        for change in [
            {"mode": "respond"},
            {"event": "wrong"},
            {"proof": "other"},
            {"account": GUEST},
            {"notify": False},
            {"zone": "UTC"},
            {"changes": {"attendees": []}},
        ]:
            with self.assertRaises(actions.Invalid):
                self.call(dict(edit, **change))
        for more in [
            {"etag": "other"},
            {"locked": True},
            {"attendeesOmitted": True},
            {"summary": "Busy"},
            {"description": "Event blocked with Notion Calendar"},
            {"extendedProperties": {"private": {g.TAG: "copied"}}},
            {"eventType": "outOfOffice"},
            {"organizer": {"email": GUEST}},
            {"recurrence": ["RRULE:FREQ=WEEKLY"]},
        ]:
            self.service.data[edit["event"]] = dict(self.source, **more)
            with self.assertRaises(actions.Invalid):
                self.call(edit)
        self.service.data[edit["event"]] = self.source
        self.cfg["protected"] = [
            (0, 1, guard.mesh.token(self.cfg, 0, self.source["id"]))
        ]
        with self.assertRaises(actions.Invalid):
            self.call(edit)
        self.assertFalse(self.service.attempts)

    def test_simultaneous_edit_refused_without_retry(self):
        self.service.race = True
        before = deepcopy(self.source)
        with self.assertRaisesRegex(actions.Invalid, "changed"):
            self.call(self.select(changes={"title": "Conflict"}))
        self.assertEqual(self.source, before)
        self.assertEqual(len(self.service.attempts), 1)

    def test_uncertain_insert_never_resubmits(self):
        self.service.dropped = True
        self.service.unreadable = True
        self.assertEqual(self.call(self.create)["state"], "uncertain")
        self.assertEqual(len(self.service.attempts), 1)

    def test_guest_changes_preserve_advanced_data_and_reject_blind_updates(self):
        retained = self.source["attendees"][0]
        retained.update(optional=True, comment="Keep", additionalGuests=1)
        self.source["attendees"].append({"email": "out@example.invalid"})
        request = self.select(
            changes={"guests": [GUEST.upper(), "new@example.invalid"]}
        )
        with self.assertRaises(actions.Invalid):
            self.call(dict(request, notify=False))
        with self.assertRaises(actions.Invalid):
            self.call(self.select(changes={"notes": "Flatten"}))
        self.assertFalse(self.service.attempts)
        self.assertEqual(self.call(request)["state"], "saved")
        self.assertEqual(
            self.source["attendees"], [retained, {"email": "new@example.invalid"}]
        )
        self.assertEqual(self.source["description"], "<p>Keep this</p>")
        self.assertEqual(self.service.attempts[0][2], "all")

    def test_browsing_does_not_expand_edit_or_repeat_window(self):
        change = self.select(changes={"title": "Move"})
        self.source.update(start={"date": "2027-06-01"}, end={"date": "2027-06-02"})
        with self.assertRaises(actions.Invalid):
            self.call(change)
        self.create["changes"].update(weekly=5, reminder=10)
        self.create["changes"]["when"].update(
            start="2027-03-20 09:00", end="2027-03-20 10:00"
        )
        with self.assertRaises(actions.Invalid):
            self.call(self.create)
        self.assertFalse(self.service.attempts)
        self.create["changes"].update(weekly=3)
        self.assertEqual(self.call(self.create)["state"], "saved")
        body = self.service.attempts[0][0]
        self.assertEqual(body["recurrence"], ["RRULE:FREQ=WEEKLY;COUNT=3"])
        self.assertEqual(
            body["reminders"]["overrides"], [{"method": "popup", "minutes": 10}]
        )

    def test_cancel_takes_confirmed_organizer_revision_and_reads_back_tombstone(self):
        cancel = dict(self.select(changes={"confirm": True}), mode="cancel")
        for bad in ({"notify": False}, {"changes": {}}, {"proof": "old"}):
            with self.assertRaises(actions.Invalid):
                self.call(dict(cancel, **bad))
        self.assertFalse(self.service.attempts)
        self.assertEqual(self.call(cancel)["state"], "saved")
        self.assertEqual(
            self.service.attempts,
            [({"status": "cancelled"}, {"If-Match": "initial"}, "all")],
        )
        with self.assertRaises(actions.Invalid):
            self.call(cancel)
        self.assertEqual(len(self.service.attempts), 1)

    def test_meet_permission_and_independent_readback_without_a_second_attempt(self):
        self.create["changes"]["conference"] = True
        self.service.meet = False
        with self.assertRaises(actions.Invalid):
            self.call(self.create)
        self.service.meet = True
        with self.assertRaises(actions.Invalid):
            self.call(self.select(changes={"conference": True}))
        self.assertFalse(self.service.attempts)
        self.service.pending = True
        self.assertEqual(self.call(self.create)["state"], "uncertain")
        self.assertEqual(len(self.service.attempts), 1)
        self.service.pending = False
        self.service.dropped = True
        self.assertEqual(
            self.call(dict(self.create, nonce="cd" * 16))["state"], "saved"
        )
        self.assertEqual(len(self.service.attempts), 2)
        self.assertNotEqual(
            *[
                patch["conferenceData"]["createRequest"]["requestId"]
                for patch, _, _ in self.service.attempts
            ]
        )

    def test_repeat_uses_selected_zone_and_never_expands_the_paired_window(self):
        changes = self.create["changes"]
        changes["event_zone"] = "Europe/London"
        changes["repeat"] = {"frequency": "daily", "count": 3}
        self.assertEqual(self.call(self.create)["state"], "saved")
        body = self.service.attempts[0][0]
        self.assertEqual(body["recurrence"], ["RRULE:FREQ=DAILY;COUNT=3"])
        self.assertEqual(
            body["start"],
            {"dateTime": "2027-03-16T16:00:00+00:00", "timeZone": "Europe/London"},
        )
        for too_many in (True, 1, 30):
            changes["repeat"]["count"] = too_many
            with self.assertRaises(actions.Invalid):
                self.call(self.create)
        changes["repeat"]["count"] = 3
        changes["when"].update(start="2027-03-27 01:30", end="2027-03-27 02:00")
        with self.assertRaises(actions.Invalid):
            self.call(self.create)
        with self.assertRaises(actions.Invalid):
            self.call(self.select(changes=changes))
        self.assertEqual(len(self.service.attempts), 1)

    def test_loss_of_a_retained_response_is_not_a_verified_edit(self):
        expected = {"attendees": [{"email": GUEST, "responseStatus": "accepted"}]}
        self.assertFalse(actions.matches(self.source, expected, ME, guard, ZONE))

    def test_no_invalid_time_or_wrong_guest(self):
        for wall in ["2027-03-14 02:15", "2027-11-07 01:45", "2027-03-35 00:00"]:
            with self.assertRaises(actions.Invalid):
                actions.local_instant(wall, ZONE)
        for guests in [[GUEST, GUEST.upper()], [ME], ["not an address"]]:
            with self.assertRaises(actions.Invalid):
                self.call(dict(self.create, notify=True, guests=guests))
        for key, value in (
            ("title", "Busy"),
            ("title", ""),
            (
                "when",
                {"day": False, "start": "2027-03-16 16:30", "end": "2027-03-16 15:00"},
            ),
        ):
            with self.assertRaises(actions.Invalid):
                self.call(
                    dict(
                        self.create,
                        changes=dict(self.create["changes"], **{key: value}),
                    )
                )
        self.assertFalse(self.service.attempts)
