"""Turn the independent provider readbacks into a self-contained, offline walkthrough."""

import argparse
import html
import json
from pathlib import Path


def render(reports, output):
    transports = {r.get("coordination_transport", "local") for r in reports}
    if len(transports) != 1:
        raise ValueError(
            "Render each coordination transport as a separate walkthrough."
        )
    runs = {r["interrupted_provider"]: r for r in reports}
    primary = runs.get("outlook", reports[0])
    steps = primary["steps"]
    cells = "".join(
        "<tr><th>"
        + html.escape(s["title"])
        + "</th><td>"
        + html.escape((s["writer"] or "Observer").title())
        + f"</td><td>{s['generation']}</td><td>{s['writes']}</td></tr>"
        for s in steps
    )
    attempts = sum(r["lost_receipt_retries"] for r in reports)
    trace = json.dumps(primary, ensure_ascii=False).replace("<", "\\u003c")
    options = "".join(
        f'<option value="{i}">{i + 1}. {html.escape(s["title"])}</option>'
        for i, s in enumerate(steps)
    )
    proofs = "".join(
        f"<tr><th>{name}</th><td>{runs[key]['lost_receipt_retries']}</td><td>{runs[key]['duplicate_creates']}</td><td>{runs[key]['takeover_seconds']:.1f} s</td></tr>"
        for key, name in [
            ("google", "Google"),
            ("icloud", "iCloud"),
            ("outlook", "Outlook"),
        ]
        if key in runs
    )
    template = Path(__file__).with_name("walkthrough.html").read_text(encoding="utf-8")
    google = primary.get("google_coordination")
    title = "When the home Mac goes offline"
    introduction = "Two independent worker profiles ran on one Mac. The home worker stopped after a test calendar saved a block. Follow the traveling worker through takeover, recovery and handback."
    verification = ""
    if google:
        title = "Home and Travel share a private Google Doc"
        introduction = "Three independent profiles used an invented Google account and a loopback Drive and Docs service. Follow the two sync computers through a document outage, a contested edit and calendar recovery. Browser consent on a real Google account is a separate pilot check."
        verification = (
            "<section><h2>What the Google document service recorded</h2>"
            f"<p>Created documents: {google['files_created']}. "
            f"Encrypted updates with distinct nonces: {google['envelopes_with_distinct_nonces']}. "
            f"Stale revision rejections: {len(google['stale_responses'])}. "
            f"Committed updates with a deliberately lost reply: {len(google['lost_responses'])}.</p>"
            "<details><summary>Independent document revision log</summary><pre style='white-space:pre-wrap;overflow-wrap:anywhere'>"
            + html.escape(json.dumps(google, indent=2))
            + "</pre></details></section>"
        )
    rendered = (
        template.replace("@@TRACE@@", trace)
        .replace("@@OPTIONS@@", options)
        .replace("@@ROWS@@", cells)
        .replace("@@PROOFS@@", proofs)
        .replace("@@ATTEMPTS@@", str(attempts))
        .replace("@@TITLE@@", html.escape(title))
        .replace("@@INTRO@@", html.escape(introduction))
        .replace("@@COORDINATION@@", verification)
    )
    output.write_text(rendered, encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", nargs="+", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    render(
        [json.loads(path.read_text(encoding="utf-8")) for path in args.reports],
        args.output,
    )
