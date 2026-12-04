#!/usr/bin/env python3
"""ADR-0047 S4 shadow diff: legacy env vs threaded-scope shadow vs the oracle.

The Rust `shadow_diff` binary emits one JSON line per local read (legacy and
shadow types). This script copies the inputs into a fresh directory, asks the
pinned reference `type-of` for the same positions, and prints the rows where
the three type columns differ. It is a measurement harness, not a gate: S4 is
expected to decline or miss rows owned by later slices.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict

ROOT = Path(__file__).resolve().parents[1]
REFERENCE = ROOT / "reference" / "rigor"
# The stock `type-of` CLI intentionally indexes with plain (unwidened)
# rescue/ensure clause entries. The shadow evaluator is a model of the check
# path, whose ScopeIndexer is built with `widen_clauses: true`; this wrapper
# is the same CLI with only that keyword forced.
ORACLE_EXE = ROOT / "harness" / "shadow_type_of_check.rb"
ORACLE_INCLUDES = [
    REFERENCE / "lib",
    REFERENCE / "plugins" / "rigor-rbs-inline" / "lib",
]
DEFAULT_CORPUS = sorted((ROOT / "harness" / "shadow-corpus").glob("*.rb"))


def run(cmd: list[str], *, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, text=True, capture_output=True, check=False)


def build_shadow_binary() -> Path:
    env = os.environ.copy()
    env.setdefault("CARGO_BUILD_JOBS", "2")
    built = subprocess.run(
        ["cargo", "build", "-q", "-p", "rigor-infer", "--bin", "shadow_diff"],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
        env=env,
    )
    if built.returncode != 0:
        sys.stderr.write(built.stderr)
        raise SystemExit("shadow_diff: cargo build failed")
    binary = ROOT / "target" / "debug" / "shadow_diff"
    if not binary.exists():
        raise SystemExit(f"shadow_diff: expected binary missing: {binary}")
    return binary


def copy_inputs(files: list[Path], scratch: Path) -> tuple[list[Path], dict[str, str]]:
    copied: list[Path] = []
    display: dict[str, str] = {}
    for index, original in enumerate(files):
        original = original.resolve()
        target = scratch / f"{index:02d}_{original.name}"
        shutil.copyfile(original, target)
        copied.append(target)
        try:
            shown = str(original.relative_to(ROOT))
        except ValueError:
            shown = str(original)
        display[str(target)] = shown
    return copied, display


def read_shadow(binary: Path, files: list[Path]) -> tuple[list[dict], Counter]:
    result = run([str(binary), *(str(path) for path in files)])
    if result.returncode != 0:
        sys.stderr.write(result.stderr)
        raise SystemExit("shadow_diff: rust emitter failed")
    rows: list[dict] = []
    deferred: Counter = Counter()
    for line in result.stdout.splitlines():
        if not line.strip():
            continue
        record = json.loads(line)
        if record.get("record_type") == "deferred":
            deferred.update({key: value for key, value in record.get("counts", {}).items()})
        else:
            rows.append(record)
    return rows, deferred


def oracle_types(files: list[Path], rows: list[dict], scratch: Path, batch_size: int) -> dict[tuple[str, int, int], dict]:
    ruby = os.environ.get("RIGOR_RUBY", "ruby")
    by_file: dict[str, list[dict]] = defaultdict(list)
    for row in rows:
        by_file[row["file"]].append(row)

    answers: dict[tuple[str, int, int], dict] = {}
    for file in map(str, files):
        file_rows = by_file.get(file, [])
        for start in range(0, len(file_rows), batch_size):
            batch = file_rows[start : start + batch_size]
            targets = [f"{file}:{row['line']}:{row['column']}" for row in batch]
            cmd = [
                ruby,
                *(f"-I{include}" for include in ORACLE_INCLUDES),
                str(ORACLE_EXE),
                "type-of",
                "--format=json",
                *targets,
            ]
            result = run(cmd, cwd=scratch)
            if result.returncode != 0:
                sys.stderr.write(result.stderr)
                sys.stderr.write(result.stdout)
                raise SystemExit(f"shadow_diff: oracle type-of failed for {file}")
            try:
                payload = json.loads(result.stdout)
            except json.JSONDecodeError as error:
                sys.stderr.write(result.stdout)
                raise SystemExit(f"shadow_diff: oracle JSON did not parse: {error}")
            results = payload.get("results") if isinstance(payload, dict) else None
            if results is None:
                results = [payload] if isinstance(payload, dict) and "file" in payload else []
            for answer in results:
                key = (answer["file"], answer["line"], answer["column"])
                answers[key] = answer
    return answers


def render_report(rows: list[dict], deferred: Counter, show_all: bool, max_rows: int) -> str:
    shown = []
    for row in rows:
        different = len({row["legacy"], row.get("shadow") or "<unrecorded>", row["oracle"]}) != 1
        if show_all or different:
            shown.append(row)

    lines: list[str] = []
    if shown:
        headers = ("location", "name", "legacy", "shadow", "oracle", "notes")
        table = []
        for row in shown[:max_rows]:
            notes = []
            if not row["recorded"]:
                notes.append("unrecorded")
            if row["shadow_declined"]:
                notes.append("declined")
            if row["legacy"] == row["oracle"]:
                notes.append("legacy=oracle")
            if row.get("shadow") == row["oracle"]:
                notes.append("shadow=oracle")
            location = f"{row['display']}:{row['line']}:{row['column']}"
            table.append(
                (
                    location,
                    row["name"],
                    row["legacy"],
                    row.get("shadow") or "<unrecorded>",
                    row["oracle"],
                    ",".join(notes) or "-",
                )
            )
        widths = [max(len(str(item[index])) for item in [headers, *table]) for index in range(len(headers))]
        lines.append("  ".join(headers[index].ljust(widths[index]) for index in range(len(headers))))
        lines.append("  ".join("-" * widths[index] for index in range(len(headers))))
        for item in table:
            lines.append("  ".join(str(item[index]).ljust(widths[index]) for index in range(len(headers))))
        if len(shown) > max_rows:
            lines.append(f"... {len(shown) - max_rows} further differing rows omitted")
    else:
        lines.append("no differing rows")

    if deferred:
        lines.append("")
        lines.append("deferred reference steps:")
        for kind, count in sorted(deferred.items()):
            lines.append(f"  {kind}: {count}")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="*", type=Path, default=None, help="Ruby files; default harness/shadow-corpus/*.rb")
    parser.add_argument("--all", action="store_true", help="show rows whose three type columns agree too")
    parser.add_argument("--max-rows", type=int, default=120)
    parser.add_argument("--batch-size", type=int, default=150, help="oracle type-of positions per invocation")
    parser.add_argument("--json-out", type=Path, help="write the merged rows as JSON")
    args = parser.parse_args()

    files = args.files or DEFAULT_CORPUS
    files = [path for path in files if path.exists()]
    if not files:
        raise SystemExit("shadow_diff: no input files")
    if not (REFERENCE / "exe" / "rigor").exists():
        raise SystemExit("shadow_diff: reference/rigor submodule is not populated")

    binary = build_shadow_binary()
    with tempfile.TemporaryDirectory(prefix="rigor-shadow-diff-") as temp:
        scratch = Path(temp)
        copied, display = copy_inputs(files, scratch)
        rows, deferred = read_shadow(binary, copied)
        oracle = oracle_types(copied, rows, scratch, args.batch_size)

    for row in rows:
        row["display"] = display[row["file"]]
        answer = oracle.get((row["file"], row["line"], row["column"]))
        if answer is None:
            row["oracle"] = "<missing>"
            row["oracle_node"] = None
        else:
            row["oracle"] = answer.get("type", "<missing>")
            row["oracle_node"] = answer.get("node")
            if answer.get("node") != "Prism::LocalVariableReadNode":
                row["oracle"] = f"<{answer.get('node')}> {row['oracle']}"

    total = len(rows)
    recorded = sum(1 for row in rows if row["recorded"])
    oracle_missing = sum(1 for row in rows if row["oracle"].startswith("<missing"))
    shadow_matches = sum(1 for row in rows if row["recorded"] and row.get("shadow") == row["oracle"])
    legacy_matches = sum(1 for row in rows if row["legacy"] == row["oracle"])
    closed = sum(
        1
        for row in rows
        if row["recorded"] and row["legacy"] != row["oracle"] and row.get("shadow") == row["oracle"]
    )
    regressions = sum(
        1
        for row in rows
        if row["recorded"] and row["legacy"] == row["oracle"] and row.get("shadow") != row["oracle"]
    )

    print(
        "rows={total} recorded={recorded} oracle_missing={missing} "
        "shadow=oracle:{shadow} legacy=oracle:{legacy} closed={closed} regressions={regressions}".format(
            total=total,
            recorded=recorded,
            missing=oracle_missing,
            shadow=shadow_matches,
            legacy=legacy_matches,
            closed=closed,
            regressions=regressions,
        )
    )
    print(render_report(rows, deferred, args.all, args.max_rows))

    if args.json_out:
        args.json_out.write_text(json.dumps(rows, indent=2, sort_keys=True) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
