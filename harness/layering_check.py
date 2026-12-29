#!/usr/bin/env python3
"""Layering check gate for RFC invariant A5 (issue #1418).

A5: `rigor-index` answers what is declared, never what a call returns.
No function on the facade takes argument types, counts, block flags, or
binding switches.

Scanned facade:
  - Until `crates/rigor-index/src/rbs/loader.rs` exists, the facade is the
    call-selecting / call-answering functions in
    `crates/rigor-index/src/rbs.rs` and `crates/rigor-index/src/lib.rs`:
    functions whose names contain `overload`, `_return`, `arity`, or
    `for_call`, plus `shape_type_vars` itself. This covers the named stems
    `shape_type_vars`, `select_*overload*`, `*_for_call`, `method_arity`,
    `qualified_method_return*`, `instance_overloads*`,
    `singleton_method_arity`, and the sibling call-answering queries found
    by reading (`method_return*`, `receiver_*_return*`, `declared_*_return`,
    `overload_*` selection helpers, `singleton_base_method_return_shape`).
    Public, pub(crate) and private functions in those two files are scanned;
    `#[cfg(test)]` modules and functions are skipped.
  - When `crates/rigor-index/src/rbs/loader.rs` exists, the facade is that
    file only: every function defined there is scanned (`#[cfg(test)]`
    skipped).

Denylist, on function signature parameters only (never body text):
  names: arg_classes, arg_shapes, arg_count, argc, n_args, has_block,
         block_given, block_flag, with_block, arg_binding_permitted,
         binding_switch, binding_permitted
  types: &[&str], &[String], Vec<&str> in a parameter position (whitespace
         ignored).

Baseline: harness/layering_check.baseline, one hit per line as
`file:line:function:param` (line is the function declaration line).

Run from the repo root: python3 harness/layering_check.py [--update]
Exit codes:
  0  live scan equals the baseline
  1  a new hit is present (printed by name)
  2  a baseline hit disappeared (baseline update required; printed)
`--update` rewrites the baseline from the live scan and exits 0. Never wire
`--update` into a gate.
"""

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASELINE = ROOT / "harness" / "layering_check.baseline"
LOADER = "crates/rigor-index/src/rbs/loader.rs"
PRELOADER_FILES = [
    "crates/rigor-index/src/rbs.rs",
    "crates/rigor-index/src/lib.rs",
]

DENIED_PARAM_NAMES = {
    "arg_classes",
    "arg_shapes",
    "arg_count",
    "argc",
    "n_args",
    "has_block",
    "block_given",
    "block_flag",
    "with_block",
    "arg_binding_permitted",
    "binding_switch",
    "binding_permitted",
}

DENIED_TYPE_RES = [
    re.compile(r"&\[\s*&\s*str\s*\]"),
    re.compile(r"&\[\s*(?:std::string::)?String\s*\]"),
    re.compile(r"Vec\s*<\s*&\s*str\s*>"),
]

CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
FN_NAME_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")


def is_facade_name(name, loader_mode):
    if loader_mode:
        return True
    return (
        name == "shape_type_vars"
        or "overload" in name
        or "_return" in name
        or "arity" in name
        or "for_call" in name
    )


def mask_source(src):
    """Blank comments and string/char literals, preserving offsets/newlines."""
    out = list(src)
    n = len(src)

    def blank(a, b):
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    i = 0
    while i < n:
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            j = i + 2
            while j < n and src[j] != "\n":
                j += 1
            blank(i, j)
            i = j
        elif c == "/" and i + 1 < n and src[i + 1] == "*":
            start = i
            i += 2
            depth = 1
            while i < n and depth > 0:
                if src.startswith("/*", i):
                    depth += 1
                    i += 2
                elif src.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
            blank(start, i)
        elif c == '"':
            start = i
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            blank(start, i)
        elif c == "'":
            # Char literal, not a lifetime such as 'static / 'a.
            if i + 2 < n and src[i + 1] != "\\" and src[i + 2] == "'":
                blank(i, i + 3)
                i += 3
            elif i + 1 < n and src[i + 1] == "\\":
                j = i + 2
                while j < n and src[j] != "'" and j - i <= 6:
                    j += 1
                if j < n and src[j] == "'":
                    blank(i, j + 1)
                    i = j + 1
                else:
                    i += 1
            else:
                i += 1
        else:
            i += 1
    return "".join(out)


def cfg_test_skip_ranges(masked):
    """Byte ranges of #[cfg(test)] modules/impls/fns (brace-matched)."""
    ranges = []
    for m in CFG_TEST_RE.finditer(masked):
        pos = m.end()
        while True:
            while pos < len(masked) and masked[pos].isspace():
                pos += 1
            if pos < len(masked) and masked[pos] == "#":
                end = masked.find("]", pos)
                if end == -1:
                    break
                pos = end + 1
                continue
            break
        item = re.match(
            r'(?:pub(?:\([^)]*\))?\s+)?'
            r'(?:async\s+|unsafe\s+|const\s+|extern\s+"[^"]*"\s+)*'
            r"(mod|impl|fn)\b",
            masked[pos:],
        )
        if not item:
            continue
        j = pos + item.end()
        depth_par = depth_br = depth_ang = 0
        while j < len(masked):
            ch = masked[j]
            if ch == "-" and j + 1 < len(masked) and masked[j + 1] == ">":
                j += 2
                continue
            if ch == "(":
                depth_par += 1
            elif ch == ")":
                depth_par = max(0, depth_par - 1)
            elif ch == "[":
                depth_br += 1
            elif ch == "]":
                depth_br = max(0, depth_br - 1)
            elif ch == "<":
                depth_ang += 1
            elif ch == ">":
                if depth_ang > 0:
                    depth_ang -= 1
            elif ch in "{};" and depth_par == 0 and depth_br == 0 and depth_ang == 0:
                break
            j += 1
        if j >= len(masked):
            continue
        if masked[j] == ";":
            ranges.append((m.start(), j + 1))
        else:
            depth = 0
            k = j
            while k < len(masked):
                if masked[k] == "{":
                    depth += 1
                elif masked[k] == "}":
                    depth -= 1
                    if depth == 0:
                        k += 1
                        break
                k += 1
            ranges.append((m.start(), k))
    return ranges


def find_open_paren(masked, pos):
    n = len(masked)
    while pos < n and masked[pos].isspace():
        pos += 1
    if pos < n and masked[pos] == "<":
        depth = 0
        i = pos
        while i < n:
            if masked[i] == "-" and i + 1 < n and masked[i + 1] == ">":
                i += 2
                continue
            if masked[i] == "<":
                depth += 1
            elif masked[i] == ">":
                depth -= 1
                if depth == 0:
                    i += 1
                    break
            i += 1
        pos = i
        while pos < n and masked[pos].isspace():
            pos += 1
    if pos < n and masked[pos] == "(":
        return pos
    return None


def find_matching_paren(masked, open_idx):
    depth = 0
    i = open_idx
    while i < len(masked):
        if masked[i] == "(":
            depth += 1
        elif masked[i] == ")":
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return None


def split_params(text):
    parts = []
    cur = []
    depth_par = depth_br = depth_brace = depth_ang = 0
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "-" and i + 1 < n and text[i + 1] == ">":
            cur.append("->")
            i += 2
            continue
        if ch == "(":
            depth_par += 1
        elif ch == ")":
            depth_par -= 1
        elif ch == "[":
            depth_br += 1
        elif ch == "]":
            depth_br -= 1
        elif ch == "{":
            depth_brace += 1
        elif ch == "}":
            depth_brace -= 1
        elif ch == "<":
            depth_ang += 1
        elif ch == ">" and depth_ang > 0:
            depth_ang -= 1
        if (
            ch == ","
            and depth_par == 0
            and depth_br == 0
            and depth_brace == 0
            and depth_ang == 0
        ):
            parts.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
        i += 1
    if "".join(cur).strip():
        parts.append("".join(cur))
    return parts


def parse_param(param):
    p = param.strip()
    while p.startswith("#"):
        if not re.match(r"#\s*\[", p):
            break
        depth = 0
        i = p.find("[")
        while i < len(p):
            if p[i] == "[":
                depth += 1
            elif p[i] == "]":
                depth -= 1
                if depth == 0:
                    i += 1
                    break
            i += 1
        p = p[i:].strip()
    if not p or ":" not in p:
        return None, None
    left, right = p.split(":", 1)
    left = left.strip()
    m = re.match(
        r"^(?:mut\s+|ref\s+|ref\s+mut\s+|mut\s+ref\s+)*"
        r"([A-Za-z_][A-Za-z0-9_]*)$",
        left,
    )
    if not m:
        return None, None
    name = m.group(1)
    if name == "self":
        return None, None
    return name, right.strip()


def scan_file(rel, src, loader_mode):
    masked = mask_source(src)
    skip = cfg_test_skip_ranges(masked)
    hits = []
    for m in FN_NAME_RE.finditer(masked):
        off = m.start()
        if any(a <= off < b for a, b in skip):
            continue
        name = m.group(1)
        if not is_facade_name(name, loader_mode):
            continue
        open_idx = find_open_paren(masked, m.end())
        if open_idx is None:
            continue
        close_idx = find_matching_paren(masked, open_idx)
        if close_idx is None:
            continue
        line = src.count("\n", 0, off) + 1
        for param in split_params(masked[open_idx + 1 : close_idx]):
            pname, ptype = parse_param(param)
            if pname is None:
                continue
            if pname in DENIED_PARAM_NAMES or any(
                rx.search(ptype) for rx in DENIED_TYPE_RES
            ):
                hits.append((rel, line, name, pname))
    return hits


def scan():
    loader_path = ROOT / LOADER
    if loader_path.is_file():
        targets = [(LOADER, True)]
    else:
        targets = [(rel, False) for rel in PRELOADER_FILES]
    hits = []
    for rel, loader_mode in targets:
        path = ROOT / rel
        try:
            src = path.read_text(encoding="utf-8")
        except OSError as e:
            raise RuntimeError(f"cannot read {rel}: {e}") from e
        hits.extend(scan_file(rel, src, loader_mode))
    return hits


def hit_key(hit):
    return (hit[0], hit[1], hit[2], hit[3])


def format_hit(hit):
    return f"{hit[0]}:{hit[1]}:{hit[2]}:{hit[3]}"


def read_baseline():
    if not BASELINE.is_file():
        return set()
    hits = set()
    for lineno, raw in enumerate(
        BASELINE.read_text(encoding="utf-8").splitlines(), start=1
    ):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(":")
        if len(parts) != 4:
            raise RuntimeError(
                f"{BASELINE.relative_to(ROOT)}:{lineno}: malformed hit {line!r}"
            )
        rel, line_s, fn, param = parts
        try:
            line_no = int(line_s)
        except ValueError as e:
            raise RuntimeError(
                f"{BASELINE.relative_to(ROOT)}:{lineno}: malformed line {line_s!r}"
            ) from e
        hits.add((rel, line_no, fn, param))
    return hits


def main():
    parser = argparse.ArgumentParser(
        description="RFC invariant A5 layering check (denylist on the facade)."
    )
    parser.add_argument(
        "--update",
        action="store_true",
        help="rewrite harness/layering_check.baseline from the live scan",
    )
    args = parser.parse_args()

    try:
        live = sorted(set(scan()), key=hit_key)
        baseline = read_baseline()
    except RuntimeError as e:
        print(f"layering_check: ERROR: {e}")
        return 2

    live_set = set(live)
    new = sorted(live_set - baseline, key=hit_key)
    gone = sorted(baseline - live_set, key=hit_key)

    if args.update:
        BASELINE.write_text(
            "".join(format_hit(h) + "\n" for h in live), encoding="utf-8"
        )
        print(
            f"layering_check: updated {BASELINE.relative_to(ROOT)} "
            f"({len(live)} hits)"
        )
        for h in new:
            print(f"  + {format_hit(h)}")
        for h in gone:
            print(f"  - {format_hit(h)}")
        return 0

    if new:
        print("layering_check: FAIL - new A5 violation(s):")
        for h in new:
            print(f"  new hit: {format_hit(h)}")
    if gone:
        print("layering_check: FAIL - baseline hit(s) disappeared (run --update):")
        for h in gone:
            print(f"  disappeared: {format_hit(h)}")
    if new or gone:
        return 1 if new else 2

    print(f"layering_check: PASS ({len(live)} baseline exceptions)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
