"""Turn the independent provider readbacks into a self-contained, offline walkthrough."""

import argparse
import html
import json
from pathlib import Path


def render(reports, output):
    runs = {r["interrupted_provider"]: r for r in reports}
    primary = runs["outlook"]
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
    rendered = (
        template.replace("@@TRACE@@", trace)
        .replace("@@OPTIONS@@", options)
        .replace("@@ROWS@@", cells)
        .replace("@@PROOFS@@", proofs)
        .replace("@@ATTEMPTS@@", str(attempts))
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
