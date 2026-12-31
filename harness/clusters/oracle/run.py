#!/usr/bin/env python3
"""Run the imported v0.5.1 oracle-row corpus through harness/probe.py.

Usage:
  python3 harness/clusters/oracle/run.py [--json] [--jobs N] [--repeat N]

Every row in `manifest.json` is probed with
`harness/probe.py [-f row] [--dir projects/<id>]`. The runner parses probe.py's
rendered diagnostic tuples and judges the filtered tuples itself; it does NOT
key on probe.py's exit code (the reference's `dump.type` info rows make plain
probe.py diverge on almost every row).

Structural exclusion: `dump.type` tuples are filtered off the reference side
(the port has no `dump.type` emitter and no `Rigor::Testing` universe). If the
port ever emits a `dump.type` row the run fails loudly, so the exclusion cannot
silently rot. On mut/run_point rows the sentinel line (`call.wrong-arity` from
`def __matrix_sentinel = 1.succ(1)`) is verified on the port as an anti-vacuity
control and then stripped from both sides' findings (upstream rejects it from
`reported` the same way); a missing port sentinel is a harness error.

Verdicts:
  match         filtered tuple sets equal (including both silent)
  ref-only      reference fires, port silent — FP-safe, listed, NEVER coverage (I14)
  future-fp     stale(#N) rows where both engines fire the same tuples: parity
                today, a scheduled FP at the bump; listed loudly (I14)
  gap           control: must-report rows where the port is silent (coverage loss)
  drift         both fire, tuples differ (message drift at the same key)
  fp            port fires where the pin reference is silent — exit 1 (hard bar)
  harness-error probe.py exit 2 / no JSON / missing project / a sentinel row
                where the port reports no sentinel — exit 2

`--repeat N` probes each row N times; a row whose diagnostic signatures disagree
is marked unstable and exits 2.
"""
import argparse
import concurrent.futures
import json
import re
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve()
ORACLE_DIR = SCRIPT.parent
REPO_ROOT = SCRIPT.parents[3]
PROBE = REPO_ROOT / "harness" / "probe.py"
MANIFEST = ORACLE_DIR / "manifest.json"

RESULT_RE = re.compile(r"^    (both|ref|port)\s+exit=(-?\d+)\s+(.*)$")
TUPLE_RE = re.compile(r"(?:^|; )([a-z][a-z0-9._-]*)@(\d+):(\d+) \[([a-z]+)\] ")

STATUSES = ("match", "ref-only", "future-fp", "gap", "drift", "fp", "harness-error")
SENTINEL_LINE = "def __matrix_sentinel = 1.succ(1)"


class HarnessError(Exception):
    pass


def load_manifest():
    if not MANIFEST.is_file():
        raise HarnessError(f"missing manifest: {MANIFEST}")
    try:
        data = json.loads(MANIFEST.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise HarnessError(f"cannot read {MANIFEST}: {exc}") from exc
    rows = data.get("rows")
    if not isinstance(rows, list) or not rows:
        raise HarnessError(f"{MANIFEST} has no rows list")
    return data


def parse_row_header(text):
    """Read the leading `# key: value` metadata block of a generated row."""
    meta = {}
    for line in text.splitlines():
        if line.startswith("#"):
            body = line[1:].strip()
            if ":" in body:
                key, value = body.split(":", 1)
                meta[key.strip()] = value.strip()
            continue
        if line.strip() == "":
            continue
        break
    return meta


def parse_probe_output(output):
    rows = {}
    for line in output.splitlines():
        match = RESULT_RE.match(line)
        if match:
            rows[match.group(1)] = {
                "exit": int(match.group(2)),
                "rendered": match.group(3),
            }
    return rows


def parse_tuples(rendered):
    if rendered == "silent":
        return []
    matches = list(TUPLE_RE.finditer(rendered))
    if not matches or matches[0].start() != 0:
        raise HarnessError(f"cannot parse diagnostic line: {rendered!r}")
    tuples = []
    for index, match in enumerate(matches):
        end = matches[index + 1].start() if index + 1 < len(matches) else len(rendered)
        message = rendered[match.end() : end]
        tuples.append(
            (
                match.group(1),
                int(match.group(2)),
                int(match.group(3)),
                match.group(4),
                message,
            )
        )
    return tuples


def sort_tuples(tuples):
    return sorted(tuples, key=lambda item: (item[1], item[2], item[0], item[3], item[4]))


def fmt_tuples(tuples):
    ordered = sort_tuples(tuples)
    if not ordered:
        return "silent"
    return "; ".join(f"{r}@{l}:{c} [{s}] {m}" for r, l, c, s, m in ordered)


def sentinel_line(text):
    lines = text.splitlines()
    if not lines or lines[-1] != SENTINEL_LINE:
        return None
    return len(lines)


def base_result(row):
    return {
        "file": row.get("file"),
        "path": f"harness/clusters/oracle/{row.get('file')}",
        "harness": row.get("harness"),
        "id": row.get("id"),
        "state": row.get("state"),
        "kind": row.get("kind"),
        "issue": row.get("issue"),
        "rule": row.get("rule"),
        "must_report": bool(row.get("must_report")),
        "project": row.get("project"),
    }


def probe_row(row):
    result = base_result(row)
    rel_file = row.get("file")
    if not isinstance(rel_file, str):
        return {**result, "status": "harness-error", "error": "manifest row has no file"}
    path = (ORACLE_DIR / rel_file).resolve()
    try:
        path.relative_to(ORACLE_DIR)
    except ValueError:
        return {**result, "status": "harness-error", "error": "row path escapes the corpus"}
    if not path.is_file():
        return {**result, "status": "harness-error", "error": f"missing row file: {rel_file}"}
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        return {**result, "status": "harness-error", "error": f"cannot read row: {exc}"}

    header = parse_row_header(text)
    expected_id = f"{row.get('harness')}/{row.get('id')}"
    if header.get("oracle-id") != expected_id:
        return {
            **result,
            "status": "harness-error",
            "error": f"row header oracle-id {header.get('oracle-id')!r} != {expected_id!r}",
        }

    cmd = [sys.executable, str(PROBE)]
    project = row.get("project")
    if project:
        project_path = (ORACLE_DIR / project).resolve()
        try:
            project_path.relative_to(ORACLE_DIR)
        except ValueError:
            return {
                **result,
                "status": "harness-error",
                "error": f"project escapes the corpus: {project}",
            }
        if not project_path.is_dir():
            return {
                **result,
                "status": "harness-error",
                "error": f"missing project: {project}",
            }
        cmd += ["--dir", str(project_path)]
    cmd += ["-f", str(path)]

    try:
        proc = subprocess.run(
            cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=120
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {**result, "status": "harness-error", "error": f"probe.py did not complete: {exc}"}

    if proc.returncode == 2 or "(no JSON)" in proc.stdout:
        out = {**result, "status": "harness-error", "error": "probe.py reported no parseable JSON or another probe harness error"}
        if proc.stderr.strip():
            out["probe_stderr"] = proc.stderr.strip()[-1000:]
        out["probe_output"] = proc.stdout[-2000:]
        return out
    if proc.returncode not in (0, 1):
        out = {**result, "status": "harness-error", "error": f"probe.py exited {proc.returncode}"}
        if proc.stderr.strip():
            out["probe_stderr"] = proc.stderr.strip()[-1000:]
        out["probe_output"] = proc.stdout[-2000:]
        return out

    parsed = parse_probe_output(proc.stdout)
    ref_line = parsed.get("ref") or parsed.get("both")
    port_line = parsed.get("port") or parsed.get("both")
    if ref_line is None or port_line is None:
        out = {**result, "status": "harness-error", "error": "probe.py output has no parseable ref/port line"}
        if proc.stderr.strip():
            out["probe_stderr"] = proc.stderr.strip()[-1000:]
        out["probe_output"] = proc.stdout[-2000:]
        return out

    try:
        ref_raw = parse_tuples(ref_line["rendered"])
        port_raw = parse_tuples(port_line["rendered"])
    except HarnessError as exc:
        return {**result, "status": "harness-error", "error": str(exc)}

    if any(tuple_[0] == "dump.type" for tuple_ in port_raw):
        return {
            **result,
            "status": "harness-error",
            "error": "port emitted dump.type; re-visit the structural exclusion",
            "port": {
                "exit": port_line["exit"],
                "rendered": fmt_tuples(port_raw),
                "tuples": [list(item) for item in sort_tuples(port_raw)],
            },
        }

    sentinel = None
    if row.get("sentinel"):
        sentinel = sentinel_line(text)
        if sentinel is None:
            return {
                **result,
                "status": "harness-error",
                "error": "sentinel row has no sentinel line at the end",
            }
        if not any(
            tuple_[0] == "call.wrong-arity" and tuple_[1] == sentinel
            for tuple_ in port_raw
        ):
            return {
                **result,
                "status": "harness-error",
                "error": f"port reports no sentinel call.wrong-arity on line {sentinel}",
            }

    # The reference's dump.type info rows are the structural exclusion. The
    # sentinel line is the anti-vacuity control, not a row finding (upstream
    # rejects it from `reported` the same way), so strip it from both sides
    # after checking the port reported it.
    ref_tuples = [
        tuple_
        for tuple_ in ref_raw
        if tuple_[0] != "dump.type" and (sentinel is None or tuple_[1] != sentinel)
    ]
    port_tuples = [
        tuple_ for tuple_ in port_raw if sentinel is None or tuple_[1] != sentinel
    ]
    filtered_dump_count = sum(1 for tuple_ in ref_raw if tuple_[0] == "dump.type")

    ref_set = set(ref_tuples)
    port_set = set(port_tuples)
    if not port_tuples and not ref_tuples:
        status = "gap" if row.get("must_report") else "match"
    elif not port_tuples and ref_tuples:
        status = "gap" if row.get("must_report") else "ref-only"
    elif port_tuples and not ref_tuples:
        status = "fp"
    elif ref_set == port_set:
        status = "future-fp" if row.get("kind") == "stale" else "match"
    else:
        status = "drift"

    return {
        **result,
        "status": status,
        "probe_exit": proc.returncode,
        "reference_dump_type_filtered": filtered_dump_count,
        "reference": {
            "exit": ref_line["exit"],
            "rendered": fmt_tuples(ref_tuples),
            "tuples": [list(item) for item in sort_tuples(ref_tuples)],
        },
        "port": {
            "exit": port_line["exit"],
            "rendered": fmt_tuples(port_tuples),
            "tuples": [list(item) for item in sort_tuples(port_tuples)],
        },
    }


def diagnostic_signature(result):
    if result.get("status") == "harness-error":
        return f"harness-error: {result.get('error')}"
    ref = result.get("reference") or {}
    port = result.get("port") or {}
    return (
        f"status={result.get('status')} probe_exit={result.get('probe_exit')} "
        f"ref exit={ref.get('exit')} {ref.get('rendered')} | "
        f"port exit={port.get('exit')} {port.get('rendered')}"
    )


def probe_repeated(row, repeat):
    runs = [probe_row(row) for _ in range(repeat)]
    result = dict(runs[0])
    signatures = [diagnostic_signature(run) for run in runs]
    if len(set(signatures)) > 1:
        result["unstable"] = True
        result["run_signatures"] = signatures
    return result


def run_corpus(jobs, repeat):
    if repeat is not None and repeat < 1:
        raise HarnessError("--repeat must be at least 1")
    if jobs < 1:
        raise HarnessError("--jobs must be at least 1")
    manifest = load_manifest()
    rows = manifest["rows"]

    def measure(row):
        if repeat is None:
            return probe_row(row)
        return probe_repeated(row, repeat)

    results = [None] * len(rows)
    if rows:
        # probe.py auto-builds/resolves the port binary. Do the first row
        # serially so parallel workers cannot race that one-time build.
        results[0] = measure(rows[0])
        rest = list(enumerate(rows))[1:]
        if rest:
            with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as executor:
                futures = {executor.submit(measure, row): index for index, row in rest}
                for future in concurrent.futures.as_completed(futures):
                    index = futures[future]
                    row = rows[index]
                    try:
                        results[index] = future.result()
                    except Exception as exc:  # defensive: worker failure is a harness error
                        results[index] = {
                            **base_result(row),
                            "status": "harness-error",
                            "error": repr(exc),
                        }

    summary = {status: 0 for status in STATUSES}
    by_harness = {}
    for row, result in zip(rows, results):
        harness = row.get("harness")
        by_harness.setdefault(harness, {status: 0 for status in STATUSES})
        status = result["status"]
        summary[status] += 1
        by_harness[harness][status] += 1
        if repeat is not None and result.get("unstable"):
            summary["unstable"] = summary.get("unstable", 0) + 1
            by_harness[harness]["unstable"] = by_harness[harness].get("unstable", 0) + 1

    report = {
        "corpus": "oracle",
        "manifest": MANIFEST.relative_to(REPO_ROOT).as_posix(),
        "rows": results,
        "summary": summary,
        "by_harness": by_harness,
        "row_count": len(rows),
        "fp": summary["fp"] > 0,
        "harness_error": summary["harness-error"] > 0,
    }
    if repeat is not None:
        report["repeat"] = repeat
        report["unstable"] = summary.get("unstable", 0) > 0
    return report


def row_lines(report, status):
    return [row for row in report["rows"] if row.get("status") == status]


def print_table(report):
    print("oracle-row corpus (v0.5.1 yml, pin oracle)")
    headers = ["harness", "rows", "match", "ref-only", "future-fp", "gap", "drift", "fp", "harness-error"]
    print("  ".join(f"{header:<13}" for header in headers))
    for harness in sorted(report["by_harness"]):
        counts = report["by_harness"][harness]
        row_count = sum(counts.get(status, 0) for status in STATUSES)
        values = [harness, str(row_count)] + [str(counts.get(s, 0)) for s in STATUSES]
        print("  ".join(f"{value:<13}" for value in values))
    summary = report["summary"]
    values = ["total", str(report["row_count"])] + [str(summary.get(s, 0)) for s in STATUSES]
    print("  ".join(f"{value:<13}" for value in values))
    print(
        "summary: "
        + " ".join(f"{status}={summary.get(status, 0)}" for status in STATUSES)
    )
    if "unstable" in summary:
        print(f"unstable={summary['unstable']}")
    print(f"row files: {report['row_count']}")

    sections = [
        ("ref-only", "reference fires, port silent — FP-safe, never coverage (I14)"),
        ("future-fp", "stale(#N) rows where the port fires — parity today, a scheduled FP at the bump (I14)"),
        ("gap", "control: must-report rows where the port is silent — coverage loss"),
        ("drift", "both fire, tuples differ"),
        ("fp", "HARD FAILURE: port fires where the pin reference is silent"),
        ("harness-error", "probe/harness error"),
    ]
    for status, label in sections:
        rows = sorted(row_lines(report, status), key=lambda item: item["path"])
        print(f"{status} rows ({len(rows)}) — {label}:")
        for row in rows:
            ref = row.get("reference") or {}
            port = row.get("port") or {}
            if status == "ref-only":
                print(f"  {row['path']} [{row['state']}] ref: {ref.get('rendered')}")
            elif status == "future-fp":
                if ref.get("rendered") == port.get("rendered"):
                    print(f"  {row['path']} [{row['state']}] both: {ref.get('rendered')}")
                else:
                    print(
                        f"  {row['path']} [{row['state']}] ref: {ref.get('rendered')} "
                        f"| port: {port.get('rendered')}"
                    )
            elif status == "gap":
                print(f"  {row['path']} [{row['state']}] ref: {ref.get('rendered')}")
            elif status == "drift":
                print(f"  {row['path']} [{row['state']}]")
                print(f"    ref:  {ref.get('rendered')}")
                print(f"    port: {port.get('rendered')}")
            elif status == "fp":
                print(f"  {row['path']} [{row['state']}] port: {port.get('rendered')}")
            elif status == "harness-error":
                print(f"  {row['path']}: {row.get('error')}")
    if report.get("repeat"):
        unstable = [row for row in report["rows"] if row.get("unstable")]
        print(f"repeat: {report['repeat']}")
        print(f"unstable rows: {len(unstable)}")
        for row in unstable:
            print(f"  {row['path']}")
            for index, signature in enumerate(row.get("run_signatures", []), 1):
                print(f"    run {index}: {signature}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--json", action="store_true", help="print the full machine-readable report")
    parser.add_argument(
        "--jobs",
        type=int,
        default=4,
        help="parallel row probes after the first serial warm-up row",
    )
    parser.add_argument(
        "--repeat",
        type=int,
        default=None,
        metavar="N",
        help="run each row N times and mark a row whose diagnostic tuples disagree",
    )
    args = parser.parse_args()
    try:
        report = run_corpus(args.jobs, args.repeat)
    except HarnessError as exc:
        print(f"oracle-row harness error: {exc}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print_table(report)
    if report["harness_error"]:
        return 2
    if report["fp"]:
        return 1
    if report.get("unstable"):
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
