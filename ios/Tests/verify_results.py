"""Require the exact simulator cases on the device assigned by this job."""

import argparse
import json
import subprocess
from collections import Counter


UI = (
    "testMonthDayAndAgendaNavigateWithoutChangingTheCalendar",
    "testSearchingByTitleKeepsTheMatchingOriginalAndCanBeCleared",
    "testAccessibilitySizeAllowsReadingAndReturningToTheSameDay",
    "testPrivateSuggestionsCanBeDisabledAcrossLaunches",
    "testInventedAgendaHidesOtherNamesAndKeepsOverlap",
    "testTimelineKeepsBothCommitmentsAndReturnsToTheDay",
    "testResizingDoesNotSwitchToAnotherOccurrence",
    "testInventedDayExpandsToDifferentDestinationLabels",
)
DENIED = "testDeniedAccessKeepsDeviceEventsAndEditorUnavailable"
EDITING = "testEditingOriginalPreservesManuallyLinkedAvailabilityCopy"


def reports(family):
    if family not in ("iPhone", "DUO", "PAD"):
        raise ValueError(f"Unexpected simulator family: {family}")
    yield family, "CalendarSyncUITests", UI
    if family == "iPhone":
        yield "iPhonePermission", "DeviceCalendarIntegrationTests", (DENIED,)
        yield "iPhoneEditing", "DeviceCalendarIntegrationTests", (EDITING,)


def cases(nodes):
    for node in nodes:
        if node["result"] != "Passed":
            raise ValueError(f'{node["name"]}: {node["result"]}')
        if node["nodeType"] == "Test Case":
            yield node["nodeIdentifier"]
        else:
            yield from cases(node.get("children", []))


def verify(report, device_id, suite, methods):
    devices = report["devices"]
    if len(devices) != 1 or devices[0]["deviceId"] != device_id or devices[0]["platform"] != "iOS Simulator":
        raise ValueError("Expected results from the assigned simulator only")
    expected = Counter(f"{suite}/{name}()" for name in methods)
    actual = Counter(cases(report["testNodes"]))
    if actual != expected:
        raise ValueError(
            f"Missing {list((expected - actual).elements())}, "
            f"unexpected or repeated {list((actual - expected).elements())}"
        )


def main(family, device_id):
    for name, suite, methods in reports(family):
        path = f"{name}.xcresult"
        tests = subprocess.check_output(
            ["xcrun", "xcresulttool", "get", "test-results", "tests", "--path", path]
        )
        verify(json.loads(tests), device_id, suite, methods)
        print(f"{path}: verified {len(methods)} named tests on the assigned simulator")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("family", choices=("iPhone", "DUO", "PAD"))
    cli.add_argument("device_id")
    args = cli.parse_args()
    main(args.family, args.device_id)
