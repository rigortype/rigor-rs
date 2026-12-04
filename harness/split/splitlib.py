"""Shared helpers for the harness/split scripts (see README.md).

The item lister is the Rust tool in `rsitems/`, built on first use into
`target/split-tools` (release, `--offline`) and rebuilt when its source is
newer than the binary.
"""
import json
import os
import re
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TOOL_DIR = os.path.join(REPO, "harness", "split", "rsitems")
TARGET = os.path.join(REPO, "target", "split-tools")
BIN = os.path.join(TARGET, "release", "rsitems")

# A file whose `mod x;` resolves to a sibling `x.rs` rather than `<stem>/x.rs`.
ROOT_FILES = ("lib.rs", "main.rs", "mod.rs")


def _tool():
    srcs = [os.path.join(TOOL_DIR, "Cargo.toml"), os.path.join(TOOL_DIR, "Cargo.lock"),
            os.path.join(TOOL_DIR, "src", "main.rs")]
    if not os.path.exists(BIN) or os.path.getmtime(BIN) < max(map(os.path.getmtime, srcs)):
        subprocess.run(["cargo", "build", "-q", "--offline", "--release", "--locked",
                        "--manifest-path", os.path.join(TOOL_DIR, "Cargo.toml"),
                        "--target-dir", TARGET], check=True)
    return BIN


class Item:
    """One rsitems row. `start` includes attributes and doc comments; `vis`
    is the written visibility (`pub`, `pub(crate)`, …) or `-`; `kw`/`brace`
    locate an impl's `impl` keyword and body `{` (0 for other rows)."""

    def __init__(self, depth, kind, name, start, end, parent, vis="-", kw=0, brace=0,
                 attr_spans="-"):
        self.depth, self.kind, self.name = int(depth), kind, name
        self.start, self.end, self.parent, self.vis = int(start), int(end), int(parent), vis
        # impls only: the `impl` keyword line and the body's opening-brace line
        self.kw, self.brace = int(kw), int(brace)
        # non-doc outer attribute line spans, as closed 1-based ranges
        self.attr_spans = [] if attr_spans == "-" else [
            tuple(int(x) for x in span.split("-", 1)) for span in attr_spans.split(",")
        ]

    def __repr__(self):
        return f"Item({self.depth} {self.kind} {self.name} {self.start}-{self.end} {self.vis})"


def items(path):
    out = subprocess.check_output([_tool(), path], text=True)
    return [Item(*l.split("\t")) for l in out.splitlines()]


def literals(path):
    """Multi-line literals as (start_line, start_col, end_line, end_col)."""
    out = subprocess.check_output([_tool(), path, "--literals"], text=True)
    return [tuple(int(x) for x in l.split("\t")) for l in out.splitlines()]


def literal_interior(path):
    """Lines (1-based) that sit inside a multi-line literal: every line after
    its first. No edit may add, drop or re-indent these blindly."""
    keep = set()
    for sl, _, el, _ in literals(path):
        keep.update(range(sl + 1, el + 1))
    return keep


def use_items(path):
    """Top-level `use` items as (start, end, vis), in file order."""
    return [(r.start, r.end, r.vis) for r in items(path) if r.depth == 0 and r.kind == "use"]


def parse_use(text):
    """`use P::{a, b};` / `use P::a;` / `use a;` -> (P or None, [names]),
    or None for any other shape (renames, nested braces, globs)."""
    t = " ".join(text.split())
    m = re.match(r"^use ([\w:]+)::\{([\w, ]*)\};$", t)
    if m:
        return m.group(1), [x.strip() for x in m.group(2).split(",") if x.strip()]
    m = re.match(r"^use ([\w:]+)::(\w+);$", t)
    if m:
        return m.group(1), [m.group(2)]
    m = re.match(r"^use (\w+);$", t)
    if m:
        return None, [m.group(1)]
    return None


def _string_body_keeps_indent(text):
    """True when re-indenting the lines inside this literal changes its value.

    Only a plain (non-raw) string or byte string whose every newline is a
    `\\`-newline continuation is indent-free: the escape drops the newline and
    the next line's leading whitespace. Anything else — a raw string, a
    newline taken literally, a doc comment block — keeps its indentation.
    """
    m = re.match(r'^(?:b|c)?"', text)
    if not m:
        return True
    i = m.end()
    while i < len(text):
        ch = text[i]
        if ch == "\\":
            i += 2
            continue
        if ch == "\n":
            return True
        i += 1
    return False


def verbatim_lines(path):
    """Lines (1-based) that must not be re-indented: the interior lines of
    every multi-line literal whose value depends on their indentation."""
    src = open(path).read().split("\n")
    keep = set()
    for sl, sc, el, ec in literals(path):
        text = "\n".join([src[sl - 1][sc:]] + src[sl:el - 1] + [src[el - 1][:ec]])
        if _string_body_keeps_indent(text):
            keep.update(range(sl + 1, el + 1))
    return keep


def child_dir(path):
    """Where `mod x;` declared in `path` looks for `x.rs`."""
    d, base = os.path.split(path)
    return d if base in ROOT_FILES else os.path.join(d, base[:-3])


def cargo_messages(crate):
    """rustc's JSON diagnostics for `cargo check -p CRATE --all-targets`.

    Dies when cargo itself fails without a compiler error to show for it (a
    stale lockfile, an unknown package): an empty diagnostic list must mean
    a clean build, never "cargo did not run"."""
    p = subprocess.run(["cargo", "check", "-q", "-p", crate, "--all-targets", "--locked",
                        "--message-format=json"], capture_output=True, text=True, cwd=REPO)
    msgs = []
    for line in p.stdout.splitlines():
        try:
            j = json.loads(line)
        except ValueError:
            continue
        if j.get("reason") == "compiler-message":
            msgs.append(j["message"])
    if p.returncode != 0 and not any(m["level"] == "error" for m in msgs):
        die(f"cargo check -p {crate} failed without a compiler error:\n{p.stderr.strip()}")
    return msgs


def header_end(lines):
    """Number of leading lines that are the file's inner docs / attributes
    (`//!`, `#![…]`) or blanks among them — never part of an item's gap."""
    n = 0
    for i, l in enumerate(lines):
        if l.startswith("//!") or l.startswith("#!["):
            n = i + 1
        elif l.strip():
            break
    return n


def primary_span(msg):
    for s in msg["spans"]:
        if s["is_primary"]:
            return s
    return msg["spans"][0] if msg["spans"] else None


def code(msg):
    return (msg.get("code") or {}).get("code")


def backticked(text):
    return re.findall(r"`([^`]+)`", text)


def name_key(name):
    """rustfmt's (style edition 2021) `use` list order: snake_case, then
    CamelCase, then SCREAMING_CASE — the order the codebase is written in."""
    return (0 if name[0].islower() else 2 if name.upper() == name else 1, name)


def fmt_use(prefix, names, width=100):
    """A rustfmt-shaped `use PREFIX::{…};` wrapped at `width` columns."""
    names = sorted(set(names), key=lambda n: (n != "self", name_key(n)))
    if names == ["self"]:
        return f"use {prefix};"
    if len(names) == 1:
        return f"use {prefix}::{names[0]};"
    one = f"use {prefix}::{{{', '.join(names)}}};"
    if len(one) <= width:
        return one
    lines, cur = [], "   "
    for n in names:
        if len(cur) + len(n) + 2 > width:
            lines.append(cur)
            cur = "   "
        cur += f" {n},"
    lines.append(cur)
    return f"use {prefix}::{{\n" + "\n".join(lines) + "\n};"


def ignored(paths):
    """The subset of `paths` git would ignore (repo or global excludes): a
    new file there is silently skipped by `git add`.

    Callers pass paths in their own cwd's terms (split_mod commonly runs from
    the directory being split), while `git check-ignore` runs at the repo root.
    Normalise through absolute paths so the two cwd interpretations cannot
    drift apart. The returned paths keep the caller's original spelling.
    """
    if not paths:
        return []
    repo = os.path.realpath(REPO)
    pairs = [(os.path.relpath(os.path.realpath(os.path.abspath(p)), repo), p) for p in paths]
    p = subprocess.run(["git", "check-ignore", "--stdin"], input="\n".join(rel for rel, _ in pairs),
                       text=True, capture_output=True, cwd=repo)
    ignored_rels = set(p.stdout.splitlines())
    return [orig for rel, orig in pairs if rel in ignored_rels]


def impl_attr_lines(L, imp):
    """An impl's non-doc outer attribute lines (1-based).

    rsitems reports the exact spans syn parsed, so block docs and plain
    comments in the attribute area are never mistaken for attributes. `L` is
    kept in the signature for the callers that already have the file in memory.
    """
    del L  # the parsed spans, not the text shape, decide what is an attribute
    lines = set()
    for start, end in imp.attr_spans:
        lines.update(range(start, min(end, imp.kw - 1) + 1))
    return sorted(lines)


def rel(path):
    """`path` relative to the repo when inside it, else as given."""
    r = os.path.relpath(path, REPO)
    return path if r.startswith("..") else r


def die(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)
