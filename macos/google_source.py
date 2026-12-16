"""Read the selected Google primary via an installed local Workspace MCP client.

No tokens, event text or provider IDs are written to disk. Fail closed on a
partial page, unknown response shape, conflicting identity, or gateway error.
"""
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from zoneinfo import ZoneInfo


def require(ok):
    if not ok:
        raise ValueError("Source could not be verified")


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def query(client, name, data):
    p = subprocess.run(
        [sys.executable, "-I", "-B", str(client), name, json.dumps(data)],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL, timeout=50, check=True,
        env={"WORKSPACE_MCP_URL": "http://127.0.0.1:8765/mcp", "HOME": str(Path.home()), "PATH": "/usr/bin:/bin"})
    require(len(p.stdout) < 8_000_000)
    return p.stdout.decode()


def freebusy(text, start, end):
    require("primary" in text.casefold() and not re.search(
        r"error|forbidden|insufficient|truncated|failed|denied|unavailable", text, re.I))
    windows = []
    for line in text.splitlines():
        stamps = re.findall(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)", line)
        if "time range" in line.lower():
            require([dt.datetime.fromisoformat(v) for v in stamps] == [start, end])
        elif stamps:
            require(len(stamps) == 2 and line.strip().startswith("-"))
            a, b = (dt.datetime.fromisoformat(v) for v in stamps)
            require(start <= a < b <= end)
            windows.append((a.timestamp(), b.timestamp()))
        else:
            require(not re.search(r"\d{4}-\d\d-\d\dT", line))
    require(windows or re.search(r"no busy|free for|no conflicts|no events|available for", text, re.I))
    return windows


def events(text, account, start, end, now, windows):
    header, *blocks = text.rstrip().split('\n- "')
    require(header.strip().casefold().endswith("from calendar 'primary' for " + account.casefold() + ":"))
    count = re.search(r"\b(\d+) events? from calendar", header)
    require(count and int(count[1]) == len(blocks) and 0 < len(blocks) < 500)
    result = {"sourceCount": len(blocks), "copies": 0, "inactive": 0, "review": 0, "rows": [], "held": []}
    records, keys = [], set()
    for item in blocks:
        times = re.match(r'(.*?)" \(Starts: (\S+)(?: \[[^\]\n]*\])?, Ends: ([^\s)]+)(?: \[[^\]\n]*\])?\)\n  Description:', item, re.S)
        ids = re.findall(r"^  ID: (\S+) \| Link: (https://\S+)$", item, re.M)
        require(times and len(ids) == 1 and item.endswith(ids[0][1]))
        title, left, right = times.groups()
        require(left.isascii() and len(left) >= 10 and (len(left) == 10) == (len(right) == 10))
        day = len(left) == 10
        a, b = (dt.datetime.fromisoformat(v) for v in (left, right))
        if day:
            a, b = a.replace(tzinfo=start.tzinfo), b.replace(tzinfo=start.tzinfo)
        require(a.tzinfo and b.tzinfo and a < b and start < b and a < end)
        key = digest("primary\0" + account + "\0" + ids[0][0])
        require(key not in keys)
        keys.add(key)
        label = title.strip().casefold()
        copy = (not label or label in ("busy", "blocked", "private", "private event", "unavailable", "reserved", "hold", "no title")
                or label.startswith(("busy ", "busy:", "blocked ", "blocked:", "[busy]", "🔒", "⛔"))
                or any(token in item.casefold() for token in ("notion calendar", "calendar.notion.", "cron.com/calendar",
                    "synthesis-calendar-sync", "synthesis calendar sync", "x-synthesis", "synced from", "blocked by",
                    "calendarbridge", "onecal.io", "reclaim.ai/")))
        records.append((key, int(a.timestamp()), int(b.timestamp()), day, copy))
    for key, a, b, day, copy in records:
        if b <= now:
            result["inactive"] += 1
        elif copy:
            result["copies"] += 1
            result["held"].append(key)
        elif not any(l <= max(a, start.timestamp()) and min(b, end.timestamp()) <= r for l, r in windows):
            result["inactive"] += 1
        elif any(k != key and s < b and t > a for k, s, t, _, _ in records):
            # The connector can't say which of overlapping events accounts for busy time.
            result["review"] += 1
            result["held"].append(key)
        else:
            result["rows"].append(dict(key=key, uid=key, period=dict(start=a, end=b, day=day)))
    return result


def fetch(request):
    account = request["account"]
    client = Path(request["client"])
    require(client.is_file() and client.resolve() == client and client.is_relative_to(Path.home()))
    require(hashlib.sha256(client.read_bytes()).hexdigest() == request["checksum"])
    start, end = (dt.datetime.fromtimestamp(request[k], ZoneInfo(request["zone"])) for k in ("start", "end"))
    require(end - start == dt.timedelta(days=30))
    common = dict(user_google_email=account, time_min=start.isoformat(), time_max=end.isoformat())
    source = query(client, "get_events", dict(common, calendar_id="primary", detailed=True,
                                           single_events=True, max_results=500))
    busy = query(client, "query_freebusy", dict(common, calendar_ids=["primary"]))
    return events(source, account, start, end, request["now"], freebusy(busy, start, end))


if __name__ == "__main__":
    try:
        record = fetch(json.load(sys.stdin))
        print(json.dumps(record, separators=(",", ":")))
    except Exception:
        sys.exit("Google primary is unavailable or incomplete.")
