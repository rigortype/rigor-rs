#!/usr/bin/env python3
"""E1 gate: freeze legacy control-flow node matches (RFC invariant E1).

Flow facts are produced only under evaluator/, narrowing.rs, scope.rs,
body_fixpoint.rs and exception_flow.rs.  This gate tracks the legacy
walkers that still handle control-flow nodes, as a checked-in per-file
baseline: counts may fall, and may not rise.

Run from the repo root (the script also resolves paths from its own
location):

    python3 harness/flow_freeze.py
    python3 harness/flow_freeze.py --update

Counter
-------
For each of the eleven files below, strip Rust comments (`//`, nested
`/* ... */`) and string/char literals (`"..."`, `b"..."`, `c"..."`,
`r#"..."#`, `br#"..."#`, `cr#"..."#`, and `'x'`), then count matches of
the regex

    \\bNode::(If|Case|Loop|BeginRescue|When|MultiWrite|Logical)\\b

This counts every occurrence of those seven AST node variants as a
pattern in code, including `matches!` arguments and `|` arms, and
excluding comments, string literals, and unrelated names such as
`ScopeNode::Loop`.  It does not count a `Node::Variant` name that is not
a pattern.

The baseline file `harness/flow_freeze.baseline` has one `path count`
line per file, in the order listed here.  A live count `<=` baseline is
fine; a fall is printed, not a failure.  A live count above baseline
exits non-zero and names the file.  `--update` rewrites the baseline and
is not called from any gate.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASELINE = ROOT / "harness" / "flow_freeze.baseline"

# RFC section 3.1, resolved under crates/.
FILES = [
    "crates/rigor-infer/src/flow_eval.rs",
    "crates/rigor-infer/src/flow_writes.rs",
    "crates/rigor-infer/src/dead.rs",
    "crates/rigor-infer/src/def_local_marks.rs",
    "crates/rigor-infer/src/reach.rs",
    "crates/rigor-infer/src/class_narrowing.rs",
    "crates/rigor-infer/src/guard_suppression.rs",
    "crates/rigor-rules/src/scope.rs",
    "crates/rigor-infer/src/nilable.rs",
    "crates/rigor-infer/src/loop_edges.rs",
    "crates/rigor-infer/src/match_globals.rs",
]

COUNT_RE = re.compile(
    r"\bNode::(If|Case|Loop|BeginRescue|When|MultiWrite|Logical)\b"
)
RAW_STRING_RE = re.compile(r'(?:b|c)?r(#*)"')


def mask(text: str) -> str:
    """Replace text with spaces, keeping newlines (only the count matters)."""
    return "".join(ch if ch == "\n" else " " for ch in text)


def strip_rust(src: str) -> str:
    """Remove comments and string/char literals so only code is counted."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        if src.startswith("//", i):
            j = src.find("\n", i)
            if j < 0:
                j = n
            out.append(mask(src[i:j]))
            i = j
            continue
        if src.startswith("/*", i):
            depth = 1
            j = i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            out.append(mask(src[i:j]))
            i = j
            continue

        # Raw string: r"...", r#"..."#, br#"..."#, cr#"..."#.
        m = RAW_STRING_RE.match(src, i)
        if m and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            hashes = m.group(1)
            j = m.end()
            close = '"' + hashes
            end = src.find(close, j)
            j = n if end < 0 else end + len(close)
            out.append(mask(src[i:j]))
            i = j
            continue

        # Normal/byte/C string: "..." (with optional b/c prefix).
        if src[i] == '"' or (
            src[i] in ("b", "c")
            and i + 1 < n
            and src[i + 1] == '"'
            and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_"))
        ):
            j = i + (2 if src[i] != '"' else 1)
            while j < n:
                if src[j] == "\\":
                    j += 2
                elif src[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            out.append(mask(src[i:j]))
            i = j
            continue

        # Char literal ('x', '\n', '\'', '\u{...}') vs lifetime ('a).
        if src[i] == "'":
            j = i + 1
            if j < n and src[j] == "\\":
                j += 2
                while j < n and src[j] != "'":
                    j += 1
                if j < n:
                    j += 1
                out.append(mask(src[i:j]))
                i = j
                continue
            if i + 2 < n and src[i + 2] == "'":
                j = i + 3
                out.append(mask(src[i:j]))
                i = j
                continue
            # Lifetime: leave it as code.
            out.append(src[i])
            i += 1
            continue

        out.append(src[i])
        i += 1
    return "".join(out)


def count_file(path: Path) -> int:
    return len(COUNT_RE.findall(strip_rust(path.read_text(encoding="utf-8"))))


def read_baseline() -> dict[str, int]:
    baseline: dict[str, int] = {}
    for lineno, raw in enumerate(
        BASELINE.read_text(encoding="utf-8").splitlines(), start=1
    ):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) != 2 or not parts[1].isdigit():
            raise ValueError(f"{BASELINE}:{lineno}: expected `path count`: {raw!r}")
        baseline[parts[0]] = int(parts[1])
    return baseline


def measure() -> dict[str, int]:
    counts: dict[str, int] = {}
    for rel in FILES:
        path = ROOT / rel
        if not path.is_file():
            raise FileNotFoundError(f"missing counted file: {rel}")
        counts[rel] = count_file(path)
    return counts


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Freeze per-file control-flow Node matches (RFC E1)."
    )
    parser.add_argument(
        "--update",
        action="store_true",
        help="rewrite harness/flow_freeze.baseline from the live counts",
    )
    args = parser.parse_args(argv)

    counts = measure()
    total = sum(counts.values())

    if args.update:
        lines = [f"{rel} {counts[rel]}" for rel in FILES]
        BASELINE.write_text("\n".join(lines) + "\n", encoding="utf-8")
        print(f"wrote {BASELINE.relative_to(ROOT)} (total {total})")
        for rel in FILES:
            print(f"{rel} {counts[rel]}")
        return 0

    if not BASELINE.is_file():
        print(f"flow_freeze: missing baseline {BASELINE.relative_to(ROOT)}", file=sys.stderr)
        return 2
    baseline = read_baseline()
    unknown = sorted(set(baseline) - set(FILES))
    if unknown:
        print(
            f"flow_freeze: baseline has unexpected paths: {', '.join(unknown)}",
            file=sys.stderr,
        )
        return 2
    missing = [rel for rel in FILES if rel not in baseline]
    if missing:
        print(
            f"flow_freeze: baseline missing paths: {', '.join(missing)}",
            file=sys.stderr,
        )
        return 2

    rose: list[str] = []
    for rel in FILES:
        live = counts[rel]
        base = baseline[rel]
        if live > base:
            print(f"{rel}: {live} > baseline {base} (ROSE)")
            rose.append(rel)
        elif live < base:
            print(f"{rel}: {live} < baseline {base} (fell, allowed)")
        else:
            print(f"{rel}: {live} (baseline {base})")

    base_total = sum(baseline[rel] for rel in FILES)
    print(f"total: {total} (baseline {base_total})")

    if rose:
        print(
            "flow_freeze: control-flow Node matches rose in: " + ", ".join(rose),
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
