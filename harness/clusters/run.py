#!/usr/bin/env python3
"""Run a cluster repro-row corpus through harness/probe.py.

Usage: python3 harness/clusters/run.py <cluster> [--json] [--issue N] [--jobs N]

Row files live in harness/clusters/<cluster>/<N>.rb (one row for issue N) or
<N>-<k>.rb (several). Every row is probed with harness/probe.py -f, so the
comparison is probe.py's full diagnostic tuple (rule, line, column, severity,
message) plus the exit code. Divergence is data, not a harness failure: this
script exits non-zero only when the harness itself cannot run or interpret a
probe.
"""
import argparse
import concurrent.futures
import json
import re
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve()
REPO_ROOT = SCRIPT.parents[2]
PROBE = REPO_ROOT / "harness" / "probe.py"

ROW_RE = re.compile(r"^(\d+)(?:-(\d+))?\.rb$")
RESULT_RE = re.compile(r"^    (both|ref|port)\s+exit=(-?\d+)\s+(.*)$")


class HarnessError(Exception):
    pass


def load_manifest(cluster_dir):
    path = cluster_dir / "manifest.json"
    if not path.exists():
        raise HarnessError(f"missing cluster manifest: {path}")
    try:
        data = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as e:
        raise HarnessError(f"cannot read {path}: {e}") from e
    issues = data.get("issues")
    if not isinstance(issues, list) or not issues:
        raise HarnessError(f"{path} has no issues list")
    out = {}
    for item in issues:
        try:
            n = int(item["number"])
            sub = str(item["subcluster"])
        except (KeyError, TypeError, ValueError) as e:
            raise HarnessError(f"{path} has a malformed issue entry: {item!r}") from e
        if n in out:
            raise HarnessError(f"{path} repeats issue {n}")
        out[n] = {"number": n, "subcluster": sub}
    skipped = data.get("skipped", {})
    if not isinstance(skipped, dict):
        raise HarnessError(f"{path} skipped must be an object")
    return out, skipped


def row_issue(path):
    m = ROW_RE.match(path.name)
    if not m:
        return None
    return int(m.group(1))


def parse_row_header(text):
    """Read optional metadata from the leading comment block.

    `# probe-project: <path>` names a project directory, relative to the
    cluster directory, which probe.py copies with --dir before writing the row
    as a.rb. This is how rows that need project sig/, config, or support files
    are represented without hand-rolling engine invocations.
    """
    meta = {}
    for line in text.splitlines():
        if line.startswith("#"):
            body = line[1:].strip()
            if body.startswith("probe-project:"):
                meta["project"] = body.split(":", 1)[1].strip()
            continue
        if line.strip() == "":
            continue
        break
    return meta


def parse_probe_output(output):
    rows = {}
    for line in output.splitlines():
        m = RESULT_RE.match(line)
        if m:
            rows[m.group(1)] = {"exit": int(m.group(2)), "rendered": m.group(3)}
    return rows


def probe_row(cluster_dir, path):
    rel = path.relative_to(REPO_ROOT).as_posix()
    base = {"file": path.name, "path": rel}
    try:
        raw = path.read_bytes()
    except OSError as e:
        return {**base, "status": "harness-error", "error": f"cannot read row: {e}"}
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as e:
        return {
            **base,
            "status": "skipped",
            "skip_reason": f"invalid UTF-8 at byte {e.start}; probe.py cannot read this row",
        }

    meta = parse_row_header(text)
    cmd = [sys.executable, str(PROBE)]
    if meta.get("project"):
        project = (cluster_dir / meta["project"]).resolve()
        try:
            project.relative_to(REPO_ROOT)
        except ValueError:
            return {**base, "status": "harness-error", "error": "probe-project escapes the repository"}
        if not project.is_dir():
            return {**base, "status": "harness-error", "error": f"probe-project is missing: {meta['project']}"}
        cmd += ["--dir", str(project)]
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
    if result["status"] == "harness-error":
        # probe.py's ordinary resolution note is noise in the epic JSON; keep stderr
        # and stdout only where they explain a harness failure.
        if r.stderr.strip():
            result["probe_stderr"] = r.stderr.strip()[-1000:]
        result["probe_output"] = r.stdout[-2000:]
    return result


def issue_status(row_results, manifest_skips):
    if not row_results:
        return "skipped" if manifest_skips else "no-row"
    if any(r["status"] == "harness-error" for r in row_results):
        return "harness-error"
    if any(r["status"] == "diverges" for r in row_results):
        return "diverges"
    # A match on only the measured subset is not evidence for issue closure.
    if manifest_skips or any(r["status"] == "skipped" for r in row_results):
        return "skipped"
    return "all-match"


def run_cluster(cluster, selected, jobs):
    cluster_dir = REPO_ROOT / "harness" / "clusters" / cluster
    if not cluster_dir.is_dir():
        raise HarnessError(f"unknown cluster directory: {cluster_dir}")
    issues, skipped = load_manifest(cluster_dir)
    row_files = sorted(
        (p for p in cluster_dir.iterdir() if p.is_file() and row_issue(p) is not None),
        key=lambda p: (row_issue(p), p.name),
    )
    unknown = sorted({row_issue(p) for p in row_files if row_issue(p) not in issues})
    if unknown:
        raise HarnessError(f"row files for issues absent from the manifest: {unknown}")

    by_issue = {n: [] for n in issues}
    for p in row_files:
        by_issue[row_issue(p)].append(p)
    if selected:
        missing = sorted(set(selected) - set(issues))
        if missing:
            raise HarnessError(f"--issue values absent from the manifest: {missing}")
        issue_numbers = sorted(selected)
    else:
        issue_numbers = sorted(issues)

    work = []
    for n in issue_numbers:
        for p in by_issue[n]:
            work.append((n, p))

    results = {}
    harness_errors = []
    if work:
        # probe.py auto-builds/resolves the port binary. Do the first row serially so
        # parallel workers cannot race that one-time build.
        first_n, first_path = work[0]
        first = probe_row(cluster_dir, first_path)
        results[(first_n, first_path.name)] = first
        rest = work[1:]
        if rest:
            if jobs < 1:
                raise HarnessError("--jobs must be at least 1")
            with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as ex:
                futs = {ex.submit(probe_row, cluster_dir, p): (n, p) for n, p in rest}
                for fut in concurrent.futures.as_completed(futs):
                    n, p = futs[fut]
                    try:
                        results[(n, p.name)] = fut.result()
                    except Exception as e:  # defensive: a worker exception is a harness error
                        results[(n, p.name)] = {
                            "file": p.name,
                            "path": p.relative_to(REPO_ROOT).as_posix(),
                            "status": "harness-error",
                            "error": repr(e),
                        }

    issue_reports = []
    counts = {"all-match": 0, "diverges": 0, "no-row": 0, "skipped": 0, "harness-error": 0}
    for n in issue_numbers:
        rows = [results[(n, p.name)] for p in by_issue[n] if (n, p.name) in results]
        rows.sort(key=lambda r: r["file"])
        manifest_skips = skipped.get(str(n), skipped.get(n, []))
        status = issue_status(rows, manifest_skips)
        counts[status] += 1
        if status == "harness-error":
            harness_errors.extend(r for r in rows if r["status"] == "harness-error")
        measured = [r for r in rows if r["status"] in ("match", "diverges")]
        matched = sum(1 for r in measured if r["status"] == "match")
        row_file_skips = sum(1 for r in rows if r["status"] == "skipped")
        issue_reports.append({
            "issue": n,
            "subcluster": issues[n]["subcluster"],
            "status": status,
            "rows": len(rows),
            "measured_rows": len(measured),
            "rows_matching_oracle": matched,
            "skipped_rows": row_file_skips + len(manifest_skips),
            "manifest_skipped": manifest_skips,
            "results": rows,
        })

    return {
        "cluster": cluster,
        "issues": issue_reports,
        "summary": counts,
        "row_files": len(row_files),
        "harness_error": bool(harness_errors),
    }


def print_table(report):
    print(f"cluster: {report['cluster']}")
    print("issue  subcluster  rows  measured  matching  skipped  status")
    for i in report["issues"]:
        print(
            f"#{i['issue']:<5} {i['subcluster']:<10} {i['rows']:>4}  "
            f"{i['measured_rows']:>8}  {i['rows_matching_oracle']:>8}  "
            f"{i['skipped_rows']:>7}  {i['status']}"
        )
    s = report["summary"]
    print(
        "summary: "
        f"all-match={s['all-match']} diverges={s['diverges']} "
        f"no-row={s['no-row']} skipped={s['skipped']} harness-error={s['harness-error']}"
    )
    print(f"row files: {report['row_files']}")


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("cluster", help="cluster name, for example: flow")
    ap.add_argument("--json", action="store_true", help="print the full machine-readable report")
    ap.add_argument("--issue", action="append", type=int, default=[], help="run only this issue (repeatable)")
    ap.add_argument("--jobs", type=int, default=4, help="parallel row probes after the first warm-up row")
    ns = ap.parse_args()
    try:
        report = run_cluster(ns.cluster, ns.issue, ns.jobs)
    except HarnessError as e:
        print(f"cluster harness error: {e}", file=sys.stderr)
        return 2
    if ns.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print_table(report)
    return 2 if report["harness_error"] else 0


if __name__ == "__main__":
    sys.exit(main())
