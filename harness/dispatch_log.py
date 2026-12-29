#!/usr/bin/env python3
"""RFC §4.2 dispatch answer log harness.

The Rust `dispatch_log` binary emits one JSON line per call node (anchor
position, call span end, receiver type, answer type, rung, declined). This
script either diffs two such logs by answer type, or runs the binary over a
small corpus and compares each call's answer with the pinned reference
`type-of` at the same position through `shadow_type_of_check.rb`.

  python3 harness/dispatch_log.py diff A.jsonl B.jsonl
  python3 harness/dispatch_log.py oracle [FILE...]
  python3 harness/dispatch_log.py --self-test

`diff` prints rows whose `answer` differs and exits 1 when any differ; a `null`
rung on both sides is not a difference. A missing required key is a usage
error (exit 2), never a silent skip. `oracle` is a measurement: it writes a
classification count and exits 0 regardless of the classifications.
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
ORACLE_EXE = ROOT / "harness" / "shadow_type_of_check.rb"
ORACLE_INCLUDES = [
    REFERENCE / "lib",
    REFERENCE / "plugins" / "rigor-rbs-inline" / "lib",
]
DEFAULT_CORPUS = [
    ROOT / "harness" / "clusters" / "dispatch" / "1395-1.rb",
    ROOT / "harness" / "clusters" / "dispatch" / "1395-11.rb",
    ROOT / "harness" / "clusters" / "dispatch" / "1395-15.rb",
    ROOT / "harness" / "clusters" / "dispatch" / "1395-16.rb",
    ROOT / "harness" / "corpus" / "10_realistic_valid.rb",
]
SELFTEST_DIR = ROOT / "harness" / "dispatch-log-selftest"
REQUIRED_KEYS = (
    "file",
    "line",
    "col",
    "end_line",
    "end_col",
    "receiver",
    "answer",
    "rung",
    "declined",
)
CLASSIFICATIONS = (
    "match",
    "port Dynamic where oracle is static",
    "port static where oracle is Dynamic",
    "different",
    "oracle miss",
)


class UsageError(Exception):
    pass


def run(cmd: list[str], *, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, text=True, capture_output=True, check=False)


def build_binary() -> Path:
    env = os.environ.copy()
    env.setdefault("CARGO_BUILD_JOBS", "1")
    built = subprocess.run(
        ["cargo", "build", "-q", "--locked", "-p", "rigor-infer", "--bin", "dispatch_log"],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
        env=env,
    )
    if built.returncode != 0:
        sys.stderr.write(built.stderr)
        raise SystemExit("dispatch_log: cargo build failed")
    binary = ROOT / "target" / "debug" / "dispatch_log"
    if not binary.exists():
        raise SystemExit(f"dispatch_log: expected binary missing: {binary}")
    return binary


def parse_jsonl(text: str, label: str) -> list[dict]:
    rows: list[dict] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        if not line.strip():
            continue
        try:
            row = json.loads(line)
        except json.JSONDecodeError as error:
            raise UsageError(f"{label}:{lineno}: invalid JSON: {error}") from error
        if not isinstance(row, dict):
            raise UsageError(f"{label}:{lineno}: row is not a JSON object")
        missing = [key for key in REQUIRED_KEYS if key not in row]
        if missing:
            raise UsageError(f"{label}:{lineno}: missing required key(s): {', '.join(missing)}")
        for key in ("line", "col", "end_line", "end_col"):
            if not isinstance(row[key], int) or isinstance(row[key], bool):
                raise UsageError(f"{label}:{lineno}: `{key}` must be an integer")
        if not isinstance(row["file"], str):
            raise UsageError(f"{label}:{lineno}: `file` must be a string")
        rows.append(row)
    return rows


def load_rows(path: Path) -> list[dict]:
    try:
        text = path.read_text()
    except OSError as error:
        raise UsageError(f"cannot read {path}: {error}") from error
    return parse_jsonl(text, str(path))


def row_key(row: dict) -> tuple[str, int, int]:
    return (row["file"], row["line"], row["col"])


def cmd_diff(a_path: Path, b_path: Path) -> int:
    try:
        a_rows = load_rows(a_path)
        b_rows = load_rows(b_path)
    except UsageError as error:
        sys.stderr.write(f"dispatch_log diff: {error}\n")
        return 2

    a_by_key: dict[tuple[str, int, int], dict] = {}
    b_by_key: dict[tuple[str, int, int], dict] = {}
    for label, rows, table in ((a_path, a_rows, a_by_key), (b_path, b_rows, b_by_key)):
        for row in rows:
            key = row_key(row)
            if key in table:
                sys.stderr.write(f"dispatch_log diff: {label}: duplicate call key {key}\n")
                return 2
            table[key] = row

    differing = 0
    for key in sorted(set(a_by_key) | set(b_by_key)):
        a = a_by_key.get(key)
        b = b_by_key.get(key)
        if a is not None and b is not None and a["answer"] == b["answer"]:
            continue
        file, line, col = key
        a_answer = a["answer"] if a is not None else "<missing>"
        b_answer = b["answer"] if b is not None else "<missing>"
        print(
            f"{file}:{line}:{col}: answer {json.dumps(a_answer)} -> {json.dumps(b_answer)}"
        )
        differing += 1
    return 1 if differing else 0


def copy_inputs(files: list[Path], scratch: Path) -> list[Path]:
    copied: list[Path] = []
    for index, original in enumerate(files):
        original = original.resolve()
        target = scratch / f"{index:02d}_{original.name}"
        shutil.copyfile(original, target)
        copied.append(target)
    return copied


def oracle_types(
    files: list[Path], rows: list[dict], scratch: Path, batch_size: int
) -> dict[tuple[str, int, int], dict]:
    ruby = os.environ.get("RIGOR_RUBY", "ruby")
    by_file: dict[str, list[dict]] = defaultdict(list)
    for row in rows:
        by_file[row["file"]].append(row)

    answers: dict[tuple[str, int, int], dict] = {}
    for file in map(str, files):
        file_rows = by_file.get(file, [])
        for start in range(0, len(file_rows), batch_size):
            batch = file_rows[start : start + batch_size]
            targets = [f"{file}:{row['line']}:{row['col']}" for row in batch]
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
                # A normal miss leaves no results and exits 1 ("no expression
                # found"); those rows classify as `oracle miss`.
                if not result.stdout.strip() and "no expression found" in result.stderr:
                    continue
                sys.stderr.write(result.stderr)
                sys.stderr.write(result.stdout)
                raise SystemExit(f"dispatch_log: oracle type-of failed for {file}")
            try:
                payload = json.loads(result.stdout)
            except json.JSONDecodeError as error:
                sys.stderr.write(result.stdout)
                raise SystemExit(f"dispatch_log: oracle JSON did not parse: {error}")
            results = payload.get("results") if isinstance(payload, dict) else None
            if results is None:
                results = [payload] if isinstance(payload, dict) and "file" in payload else []
            for answer in results:
                key = (answer["file"], answer["line"], answer["column"])
                answers[key] = answer
    return answers


def is_dynamic(rendered: object) -> bool:
    return isinstance(rendered, str) and rendered.startswith("Dynamic[")


def cmd_oracle(files: list[Path], binary_override: Path | None, batch_size: int) -> int:
    inputs = files or DEFAULT_CORPUS
    missing = [str(path) for path in inputs if not path.is_file()]
    if missing:
        sys.stderr.write(f"dispatch_log oracle: missing input file(s): {', '.join(missing)}\n")
        return 2
    if not (REFERENCE / "exe" / "rigor").exists():
        raise SystemExit("dispatch_log: reference/rigor submodule is not populated")

    if binary_override is not None:
        binary = binary_override
        if not binary.exists():
            raise SystemExit(f"dispatch_log: expected binary missing: {binary}")
    else:
        binary = build_binary()

    with tempfile.TemporaryDirectory(prefix="rigor-dispatch-log-") as temp:
        scratch = Path(temp)
        copied = copy_inputs(inputs, scratch)
        result = run([str(binary), *(str(path) for path in copied)])
        if result.returncode != 0:
            sys.stderr.write(result.stderr)
            raise SystemExit("dispatch_log: rust emitter failed")
        try:
            rows = parse_jsonl(result.stdout, "dispatch_log")
        except UsageError as error:
            sys.stderr.write(f"dispatch_log oracle: {error}\n")
            return 2
        oracle = oracle_types(copied, rows, scratch, batch_size)

    counts: Counter[str] = Counter()
    for row in rows:
        answer = oracle.get(row_key(row))
        oracle_type = answer.get("type") if isinstance(answer, dict) else None
        if not isinstance(oracle_type, str):
            counts["oracle miss"] += 1
            continue
        port_type = row["answer"]
        if port_type == oracle_type:
            counts["match"] += 1
        elif is_dynamic(port_type) and not is_dynamic(oracle_type):
            counts["port Dynamic where oracle is static"] += 1
        elif is_dynamic(oracle_type) and not is_dynamic(port_type):
            counts["port static where oracle is Dynamic"] += 1
        else:
            counts["different"] += 1

    print(f"rows: {len(rows)}")
    for label in CLASSIFICATIONS:
        print(f"{label}: {counts[label]}")
    return 0


def self_test() -> int:
    script = Path(__file__).resolve()
    a = SELFTEST_DIR / "a.jsonl"
    b = SELFTEST_DIR / "b.jsonl"
    missing_key = SELFTEST_DIR / "missing_key.jsonl"
    failures: list[str] = []

    def run_self(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(script), *args], text=True, capture_output=True, check=False
        )

    differing = run_self("diff", str(a), str(b))
    if differing.returncode != 1:
        failures.append(f"diff of differing fixtures exited {differing.returncode}, expected 1")
    for needle in ("a.rb:1:1", "HI", "String"):
        if needle not in differing.stdout:
            failures.append(f"diff output missing {needle!r}: {differing.stdout!r}")
    if differing.stderr:
        failures.append(f"diff of differing fixtures wrote stderr: {differing.stderr!r}")

    identical = run_self("diff", str(a), str(a))
    if identical.returncode != 0:
        failures.append(f"diff of identical fixtures exited {identical.returncode}, expected 0")
    if identical.stdout:
        failures.append(f"diff of identical fixtures printed rows: {identical.stdout!r}")

    missing = run_self("diff", str(a), str(missing_key))
    if missing.returncode != 2:
        failures.append(f"diff with a missing key exited {missing.returncode}, expected 2")
    if "missing required key" not in missing.stderr:
        failures.append(f"missing-key error was not reported: {missing.stderr!r}")

    anchor = call_operator_anchor_failure()
    if anchor:
        failures.append(anchor)

    if failures:
        for failure in failures:
            sys.stderr.write(f"dispatch_log self-test: {failure}\n")
        return 1
    print(
        "dispatch_log self-test: ok (diff exit 1 with differing row printed, "
        "identical exit 0, missing key exit 2)"
    )
    return 0


def call_operator_anchor_failure() -> str | None:
    """Check call-operator anchors when a binary newer than the emitter exists.

    Missing or stale binary: skip, so the recorded diff self-test still exits 0
    without a build. A fresh binary that anchors `o.()` on the receiver fails.
    """
    binary = ROOT / "target" / "debug" / "dispatch_log"
    source = ROOT / "crates" / "rigor-infer" / "src" / "bin" / "dispatch_log.rs"
    fixture = SELFTEST_DIR / "call_operator.rb"
    expected_path = SELFTEST_DIR / "call_operator.expect.json"
    if not binary.is_file() or not source.is_file() or not fixture.is_file():
        return None
    if binary.stat().st_mtime < source.stat().st_mtime:
        return None
    expected = json.loads(expected_path.read_text())
    want = [tuple(pair) for pair in expected["anchors"]]
    result = run([str(binary), str(fixture)])
    if result.returncode != 0:
        return f"call_operator fixture emitter exited {result.returncode}: {result.stderr.strip()}"
    try:
        rows = parse_jsonl(result.stdout, fixture.name)
    except UsageError as error:
        return f"call_operator fixture: {error}"
    got = [(row["line"], row["col"]) for row in rows]
    if got != want:
        return (
            "call_operator anchors "
            f"{got} != {want} (a call-operator row on the receiver is the review bug)"
        )
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="run the diff fixture self-test")
    sub = parser.add_subparsers(dest="command")
    diff_parser = sub.add_parser("diff", help="print rows whose answer differs")
    diff_parser.add_argument("a", type=Path)
    diff_parser.add_argument("b", type=Path)
    oracle_parser = sub.add_parser("oracle", help="compare the binary with reference type-of")
    oracle_parser.add_argument("files", nargs="*", type=Path)
    oracle_parser.add_argument("--binary", type=Path)
    oracle_parser.add_argument("--batch-size", type=int, default=150)
    args = parser.parse_args()

    if args.self_test:
        return self_test()
    if args.command == "diff":
        return cmd_diff(args.a, args.b)
    if args.command == "oracle":
        return cmd_oracle(args.files, args.binary, args.batch_size)
    parser.print_usage(sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
