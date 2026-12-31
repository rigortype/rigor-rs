#!/usr/bin/env python3
"""Run the all-severity probe set through harness/probe.py.

Usage: python3 harness/severity_probes.py [--json] [--repeat N]

Rows live in harness/severity_probes/*.rb (sorted). Every row is probed with
harness/probe.py -f, so the comparison is probe.py's full diagnostic tuple
(rule, line, column, severity, message) plus the exit code, with NO severity
filter — info rows are part of the parity surface here while the fixture gate
(harness/lib.rb PARITY_SEVERITIES) stays error/warning.

A comment line in a row may carry metadata (kept at the end of the row so the
source line numbers stay identical to the measured standalone program):

  `# probe-project: <dir>`   project directory under harness/severity_probes/,
                              passed to probe.py as --dir (it holds .rigor.yml
                              config such as severity_profile/overrides)
  `# check-arg: <arg>`       repeatable; passed to probe.py --check-arg, which
                              inserts it into both engines' `check` argv before
                              a.rb (e.g. --fail-on=warning)
  `# expected-gap: <reason>` marks a known ref-fires/port-silent divergence.
                              Only that direction is excused (ref rendered not
                              `silent`, port `silent`); a port-only row or a
                              row that starts matching (stale marker) fails.

Verdict: exit 0 when every row is `match` or an excused `expected-gap`; exit 1
on any divergence (either direction, any tuple/severity/message/exit mismatch,
any port-only row) or a stale `expected-gap`; exit 2 on a harness error
(probe.py exit 2, no JSON, missing project, unstable --repeat run).

`--repeat N` probes each row N times; a row whose tuples or exit code disagree
across those runs is marked unstable and the process exits 2.
"""
import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve()
REPO_ROOT = SCRIPT.parents[1]
PROBE = REPO_ROOT / "harness" / "probe.py"
ROWS_DIR = REPO_ROOT / "harness" / "severity_probes"

RESULT_RE = re.compile(r"^    (both|ref|port)\s+exit=(-?\d+)\s+(.*)$")


class HarnessError(Exception):
    pass


def parse_row_header(text):
    """Read optional metadata from the row's comment lines.

    Same key parser as harness/clusters/run.py's parse_row_header, extended
    with the repeatable `# check-arg:` and the `# expected-gap:` marker. It
    scans every comment-only line rather than just the leading block so the
    metadata can sit after the program without shifting its line numbers.
    """
    meta = {"check_args": []}
    for line in text.splitlines():
        if not line.startswith("#"):
            continue
        body = line[1:].strip()
        if body.startswith("probe-project:"):
            meta["project"] = body.split(":", 1)[1].strip()
        elif body.startswith("check-arg:"):
            meta["check_args"].append(body.split(":", 1)[1].strip())
        elif body.startswith("expected-gap:"):
            meta["expected_gap"] = body.split(":", 1)[1].strip()
    return meta


def parse_probe_output(output):
    rows = {}
    for line in output.splitlines():
        m = RESULT_RE.match(line)
        if m:
            rows[m.group(1)] = {"exit": int(m.group(2)), "rendered": m.group(3)}
    return rows


def probe_row(path):
    rel = path.relative_to(REPO_ROOT).as_posix()
    base = {"file": path.name, "path": rel}
    try:
        text = path.read_bytes().decode("utf-8")
    except (OSError, UnicodeDecodeError) as e:
        return {**base, "status": "harness-error", "error": f"cannot read row: {e}"}

    meta = parse_row_header(text)
    cmd = [sys.executable, str(PROBE)]
    if meta.get("project"):
        project = (ROWS_DIR / meta["project"]).resolve()
        try:
            project.relative_to(REPO_ROOT)
        except ValueError:
            return {**base, "status": "harness-error", "error": "probe-project escapes the repository"}
        if not project.is_dir():
            return {**base, "status": "harness-error", "error": f"probe-project is missing: {meta['project']}"}
        cmd += ["--dir", str(project)]
    for arg in meta["check_args"]:
        # `--check-arg=<arg>`: an option value that itself starts with `--`
        # (`--fail-on=warning`) cannot be passed as a separate argv token.
        cmd += [f"--check-arg={arg}"]
    cmd += ["-f", str(path)]

    try:
        r = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as e:
        return {**base, "status": "harness-error", "error": f"probe.py did not complete: {e}"}

    parsed = parse_probe_output(r.stdout)
    result = {
        **base,
        "probe_exit": r.returncode,
        "reference": parsed.get("ref") or parsed.get("both"),
        "port": parsed.get("port") or parsed.get("both"),
    }
    if meta.get("project"):
        result["project"] = meta["project"]
    if meta["check_args"]:
        result["check_args"] = meta["check_args"]
    if "expected_gap" in meta:
        result["expected_gap"] = meta["expected_gap"]

    if r.returncode == 0:
        result["status"] = "match"
    elif r.returncode == 1:
        result["status"] = "diverges"
    else:
        result["status"] = "harness-error"
        result["error"] = "probe.py exited 2 (no parseable JSON or another probe harness error)"
    if "(no JSON)" in r.stdout and result["status"] != "harness-error":
        result["status"] = "harness-error"
        result["error"] = "probe.py reported no parseable JSON"
    if result["status"] == "match" and (not result.get("reference") or not result.get("port")):
        result["status"] = "harness-error"
        result["error"] = "probe.py exited 0 without a parseable both/ref/port line"
    if result["status"] == "harness-error":
        if r.stderr.strip():
            result["probe_stderr"] = r.stderr.strip()[-1000:]
        result["probe_output"] = r.stdout[-2000:]

    if result["status"] == "diverges" and "expected_gap" in meta:
        ref = result.get("reference") or {}
        port = result.get("port") or {}
        if ref.get("rendered") not in (None, "silent") and port.get("rendered") == "silent":
            result["status"] = "expected-gap"
    if result["status"] == "match" and "expected_gap" in meta:
        result["status"] = "stale-expected-gap"
    return result


def diagnostic_signature(result):
    """Identity of one probe's full tuples and exit code, for --repeat."""
    if result.get("status") in ("harness-error",):
        return f"harness-error: {result.get('error')}"
    ref = result.get("reference") or {}
    port = result.get("port") or {}
    return (
        f"probe_exit={result.get('probe_exit')} "
        f"ref exit={ref.get('exit')} {ref.get('rendered')} | "
        f"port exit={port.get('exit')} {port.get('rendered')}"
    )


def probe_repeated(path, repeat):
    runs = [probe_row(path) for _ in range(repeat)]
    result = dict(runs[0])
    signatures = [diagnostic_signature(run) for run in runs]
    if len(set(signatures)) > 1:
        result["unstable"] = True
        result["run_signatures"] = signatures
    return result


def run_probes(repeat=None):
    if repeat is not None and repeat < 1:
        raise HarnessError("--repeat must be at least 1")
    if not ROWS_DIR.is_dir():
        raise HarnessError(f"missing probe row directory: {ROWS_DIR}")
    row_files = sorted(ROWS_DIR.glob("*.rb"))
    if not row_files:
        raise HarnessError(f"no probe rows in {ROWS_DIR}")
    results = []
    for path in row_files:
        results.append(probe_row(path) if repeat is None else probe_repeated(path, repeat))
    counts = {
        "match": 0,
        "expected-gap": 0,
        "diverges": 0,
        "stale-expected-gap": 0,
        "harness-error": 0,
    }
    for r in results:
        counts[r["status"]] = counts.get(r["status"], 0) + 1
    report = {
        "rows": results,
        "summary": counts,
        "row_files": len(row_files),
        "harness_error": bool(counts["harness-error"]),
    }
    if repeat is not None:
        report["repeat"] = repeat
        report["unstable"] = any(r.get("unstable") for r in results)
    return report


def print_table(report):
    print("row  status  result")
    for row in report["rows"]:
        ref = row.get("reference") or {}
        port = row.get("port") or {}
        if row["status"] == "match":
            detail = f"both exit={ref.get('exit')}  {ref.get('rendered')}"
        else:
            detail = (
                f"ref exit={ref.get('exit')} {ref.get('rendered')} | "
                f"port exit={port.get('exit')} {port.get('rendered')}"
            )
        if row.get("expected_gap"):
            detail += f"  (expected-gap: {row['expected_gap']})"
        if row.get("unstable"):
            detail += "  (unstable)"
        print(f"  {row['file']}  {row['status']}  {detail}")
    s = report["summary"]
    print(
        "summary: "
        f"match={s['match']} expected-gap={s['expected-gap']} "
        f"diverges={s['diverges']} stale-expected-gap={s['stale-expected-gap']} "
        f"harness-error={s['harness-error']}"
    )
    print(f"row files: {report['row_files']}")
    if report.get("repeat"):
        print(f"repeat: {report['repeat']}")
        print(f"unstable rows: {sum(1 for r in report['rows'] if r.get('unstable'))}")
    for row in report["rows"]:
        if row["status"] == "harness-error":
            print(f"  {row['path']}: {row.get('error')}")
        if row.get("unstable"):
            for index, sig in enumerate(row.get("run_signatures", []), 1):
                print(f"    {row['path']} run {index}: {sig}")


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--json", action="store_true", help="print the full machine-readable report")
    ap.add_argument(
        "--repeat",
        type=int,
        default=None,
        metavar="N",
        help="run each row N times and mark a row whose diagnostic tuples disagree",
    )
    ns = ap.parse_args()
    try:
        report = run_probes(ns.repeat)
    except HarnessError as e:
        print(f"severity_probes harness error: {e}", file=sys.stderr)
        return 2
    if ns.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print_table(report)
    if report["harness_error"] or report.get("unstable"):
        return 2
    if report["summary"]["diverges"] or report["summary"]["stale-expected-gap"]:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
