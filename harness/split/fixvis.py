#!/usr/bin/env python3
"""Fix imports and visibility after split_mod.py, driven by rustc's errors.

Usage: harness/split/fixvis.py --crate CRATE MODFILE [--prune]

Loops `cargo check -p CRATE --all-targets` and, until nothing changes:

  * a name MODFILE cannot resolve       -> added to MODFILE's
                                           `use crate::{…};` (or `super::`
                                           when the parent is not a crate root)
  * an item, method, field or type of MODFILE that rustc calls private
    anywhere, or that another file can no longer resolve  -> `pub(crate)`
    on its definition in MODFILE
  * a type a `private_interfaces` warning names (a moved signature that
    mentions it)  -> `pub(crate)` on it, in MODFILE or in the parent

It never picks a visibility by hand: every `pub(crate)` it adds answers an
error. With --prune it then removes the imports rustc reports unused, in
MODFILE always, and in the parent only when EVERY target reports them (the
glob re-export `pub(crate) use MOD::*;` included). An import unused only
outside the test build is still reached by the tests through `use super::*`:
it is reported as test-only, and `testimports.py` moves it into the test
files that use it.

Only top-level `use` items are edited, located by the syn lister (and, for
the glob, the exact `pub(crate) use MOD::*;` line split_mod wrote), so string
literals and code are never touched.
Anything it cannot fix is printed; the exit status is 1 while errors remain.
"""
import argparse
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import splitlib  # noqa: E402

UNRESOLVED = {"E0425", "E0412", "E0422", "E0433", "E0531", "E0532", "E0574", "E0423"}
KEYWORD = {"fn": "fn", "const": "const", "static": "static", "struct": "struct", "enum": "enum",
           "type": "type", "trait": "trait", "union": "union"}


def parent_of(modfile):
    d = os.path.dirname(modfile)
    for cand in (d + ".rs", os.path.join(d, "mod.rs"), os.path.join(d, "lib.rs"),
                 os.path.join(d, "main.rs")):
        if os.path.exists(cand) and os.path.abspath(cand) != modfile:
            return os.path.abspath(cand)
    splitlib.die(f"cannot find the file declaring {modfile}")


def read_lines(path):
    with open(path) as f:
        return f.read().split("\n")


def write_lines(path, L):
    with open(path, "w") as f:
        f.write("\n".join(L))


def defined(modfile):
    out = {}
    for r in splitlib.items(modfile):
        if r.kind in KEYWORD:
            out.setdefault(r.name, []).append(r)
    return out


TYPE_KINDS = ("struct", "enum", "union", "type", "trait")


def make_pub(modfile, name, top_level_kinds=None):
    """`pub(crate)` on the first private definition of `name` in `modfile`;
    with `top_level_kinds`, only a top-level item of one of those kinds."""
    L = read_lines(modfile)
    for r in defined(modfile).get(name, []):
        if top_level_kinds and (r.depth != 0 or r.kind not in top_level_kinds):
            continue
        if r.vis != "-":
            continue
        kw = KEYWORD[r.kind]
        for i in range(r.start - 1, r.end):
            m = re.match(r"^(\s*)(?:(?:const|async|unsafe|extern \"C\") )*" + kw + r" " + re.escape(name) + r"\b",
                         L[i])
            if m:
                L[i] = m.group(1) + "pub(crate) " + L[i][len(m.group(1)):]
                write_lines(modfile, L)
                print(f"  pub(crate) {r.kind} {name}  ({splitlib.rel(modfile)}:{i + 1})")
                return True
    return False


def make_field_pub(modfile, struct, field):
    """`pub(crate)` on a named field (`name: T`) or, for a tuple struct, on
    the positional field `field` (`0`, `1`, …) of `struct S(A, B);`."""
    L = read_lines(modfile)
    for r in defined(modfile).get(struct, []):
        if r.kind != "struct":
            continue
        if field.isdigit():
            text = "\n".join(L[r.start - 1:r.end])
            m = re.search(r"\bstruct " + re.escape(struct) + r"\b[^(;{]*\(", text)
            if not m:
                continue
            depth, k, i = 0, 0, m.end()
            starts = [i]
            while i < len(text):
                ch = text[i]
                if ch in "(<[":
                    depth += 1
                elif ch in ")>]":
                    if depth == 0:
                        break
                    depth -= 1
                elif ch == "," and depth == 0:
                    starts.append(i + 1)
                i += 1
            if int(field) >= len(starts):
                continue
            at = starts[int(field)]
            while text[at] in " \n":
                at += 1
            if text[at:].startswith("pub"):
                return False
            text = text[:at] + "pub(crate) " + text[at:]
            L[r.start - 1:r.end] = text.split("\n")
            write_lines(modfile, L)
            print(f"  pub(crate) field {struct}.{field}  ({splitlib.rel(modfile)}:{r.start})")
            return True
        for i in range(r.start - 1, r.end):
            m = re.match(r"^(\s+)" + re.escape(field) + r":", L[i])
            if m:
                L[i] = m.group(1) + "pub(crate) " + L[i][len(m.group(1)):]
                write_lines(modfile, L)
                print(f"  pub(crate) field {struct}.{field}  ({splitlib.rel(modfile)}:{i + 1})")
                return True
    return False


def replace_use(path, start, end, new_text):
    """Replace a top-level use item's lines; when it is deleted and leaves a
    doubled blank line behind, drop one of the two blanks."""
    L = read_lines(path)
    new = new_text.split("\n") if new_text else []
    L[start - 1:end] = new
    if not new:
        i = start - 1
        if 0 < i < len(L) and L[i] == "" and L[i - 1] == "":
            del L[i]
    write_lines(path, L)


def find_use(path, prefix):
    """The first private top-level `use PREFIX::…;` item, parsed."""
    L = read_lines(path)
    for s, e, vis in splitlib.use_items(path):
        p = splitlib.parse_use("\n".join(L[s - 1:e]))
        if vis == "-" and p and p[0] == prefix:
            return s, e, p[1]
    return None


def add_imports(modfile, prefix, names):
    hit = find_use(modfile, prefix)
    if hit:
        s, e, have = hit
        replace_use(modfile, s, e, splitlib.fmt_use(prefix, set(have) | set(names)))
    else:
        L = read_lines(modfile)
        uses = splitlib.use_items(modfile)
        at = uses[-1][1] if uses else next((i for i, l in enumerate(L) if not l.startswith("//!")), 0)
        L[at:at] = [""] + splitlib.fmt_use(prefix, names).split("\n")
        write_lines(modfile, L)
        have = []
    added = sorted(set(names) - set(have), key=splitlib.name_key)
    print(f"  import {prefix}::" + (added[0] if len(added) == 1 else "{" + ", ".join(added) + "}"))


def remove_imports(path, entries):
    """Drop several names from one private top-level use item in one rewrite.

    `entries` are `(name, line)` pairs as rustc worded and located them. They
    must belong to the same use item; pruning groups them that way so several
    removals cannot invalidate each other's line numbers halfway through.
    Returns the rustc-worded names actually removed.
    """
    if not entries:
        return []
    L = read_lines(path)
    line = entries[0][1]
    for s, e, vis in splitlib.use_items(path):
        if vis != "-" or not s <= line <= e:
            continue
        p = splitlib.parse_use("\n".join(L[s - 1:e]))
        if not p:
            return []
        prefix, names = p
        rest = list(names)
        removed = []
        for name, _ in entries:
            last = name.split("::")[-1]
            if last not in names or last not in rest:
                continue
            if "::" in name and f"{prefix}::{last}" != name:
                continue
            rest.remove(last)
            removed.append(name)
        if not removed:
            return []
        replace_use(path, s, e, splitlib.fmt_use(prefix, rest) if rest else "")
        return removed
    return []


def import_groups(candidates):
    """Group `(file, name, line)` prune candidates by their use item.

    The groups come back bottom-up within each file. Editing a lower use item
    cannot move the lines of an unprocessed upper one, and all names inside
    one multi-line item are removed in the same rewrite.
    """
    uses_by_file = {}
    groups = {}
    for f, name, line in candidates:
        if f not in uses_by_file:
            uses_by_file[f] = splitlib.use_items(f)
        owner = next(((s, e) for s, e, vis in uses_by_file[f]
                      if vis == "-" and s <= line <= e), None)
        key = (f, owner or (line, line))
        groups.setdefault(key, []).append((name, line))
    ordered = sorted(groups.items(), key=lambda item: (item[0][0], -item[0][1][0], -item[0][1][1]))
    for _, entries in ordered:
        entries.sort(key=lambda entry: (-entry[1], entry[0]))
    return ordered


def unused_import_entries(m):
    """`(name, span)` for every import named by one unused_imports message."""
    if m["level"] != "warning" or splitlib.code(m) != "unused_imports" or not m["spans"]:
        return []
    names = splitlib.backticked(m["message"])
    # rustc gives one span per unused name, in the message's order
    spans = m["spans"] if len(m["spans"]) == len(names) else [splitlib.primary_span(m)] * len(names)
    return [(n, sp) for n, sp in zip(names, spans) if sp]


def unused_import_key(name, sp):
    f = os.path.abspath(os.path.join(splitlib.REPO, sp["file_name"]))
    return f, name, sp["line_start"]


def unused_import_counts(msgs):
    """(file, name, line) -> the number of cargo targets reporting it."""
    counts = {}
    for m in msgs:
        for name, sp in unused_import_entries(m):
            key = unused_import_key(name, sp)
            counts[key] = counts.get(key, 0) + 1
    return counts


def one_build_only(m, counts):
    """True when exactly one cargo target reported every import in `m`."""
    entries = unused_import_entries(m)
    return bool(entries) and all(counts.get(unused_import_key(name, sp)) == 1
                                 for name, sp in entries)


def errors(crate):
    return [m for m in splitlib.cargo_messages(crate) if m["level"] == "error"]


def fix(crate, modfile, prefix, parent):
    for _ in range(30):
        edits, want = 0, set()
        names = defined(modfile)
        for m in splitlib.cargo_messages(crate):
            if m["level"] == "warning" and splitlib.code(m) == "private_interfaces":
                # `pub(crate) fn f() -> T` with T private to MODFILE, or to
                # the PARENT (a moved fn whose signature names a type that
                # stayed behind): either way T needs `pub(crate)`, or
                # clippy's `-D warnings` fails where `cargo check` passes.
                # rustc names the type with generics and/or a path
                # (`FoldSite<'_>`, `outer::Entry`): match on the bare name,
                # and only against top-level TYPE-namespace items, so a
                # same-named fn, const or trait-impl assoc type is never hit.
                ns = splitlib.backticked(m["message"])
                t = re.sub(r"<.*", "", ns[0]).split("::")[-1] if ns else None
                if t and make_pub(modfile, t, TYPE_KINDS):
                    edits += 1
                elif t and make_pub(parent, t, TYPE_KINDS):
                    edits += 1
                continue
            if m["level"] != "error":
                continue
            sp = splitlib.primary_span(m)
            if not sp:
                continue
            f = os.path.abspath(os.path.join(splitlib.REPO, sp["file_name"]))
            c, ns = splitlib.code(m), splitlib.backticked(m["message"])
            if not ns:
                continue
            first = ns[0].split("::")[-1]
            if c in UNRESOLVED:
                n = ns[0].split("::")[0]
                if f == modfile and n not in names:
                    want.add(n)
                elif f != modfile and n in names:
                    edits += make_pub(modfile, n)
            elif c in ("E0603", "E0624") or (c is None and " is private" in m["message"]):
                edits += make_pub(modfile, first)
            elif c in ("E0616", "E0451") and len(ns) >= 2:
                # "field `f` of struct `S` is private", or grouped:
                # "fields `a`, `b` and `c` of struct `S` are private"
                struct = ns[-1].split("::")[-1].split("<")[0]
                for field in ns[:-1]:
                    edits += make_field_pub(modfile, struct, field)
            elif c == "E0432" and first in names:
                edits += make_pub(modfile, first)
        if want:
            add_imports(modfile, prefix, want)
            edits += 1
        if not edits:
            return


def prune(crate, modfile, parent, modname):
    for _ in range(10):
        warns = unused_import_counts(splitlib.cargo_messages(crate))
        changed = False
        candidates = []
        drop_glob = False
        for (f, n, line), times in sorted(warns.items()):
            if times < 2:
                continue
            if f == parent and n == f"{modname}::*":
                drop_glob = True
            elif f in (modfile, parent):
                candidates.append((f, n, line))

        # Every candidate's line was computed before this round's first edit.
        # Apply independent use items bottom-up, and all names in one item in a
        # single rewrite, so a removal cannot make a later line number stale.
        for (f, _span), entries in import_groups(candidates):
            for n in remove_imports(f, entries):
                if f == parent:
                    print(f"  prune {n} from {splitlib.rel(f)} (unused in every target)")
                else:
                    print(f"  prune {n}")
                changed = True

        # The glob is a pub(crate) use rather than one of the private use
        # items remove_imports edits. It is one exact line written by
        # split_mod, so removing it after the grouped imports is line-safe.
        if drop_glob:
            L = read_lines(parent)
            if f"pub(crate) use {modname}::*;" in L:
                L.remove(f"pub(crate) use {modname}::*;")
                write_lines(parent, L)
                print(f"  drop unused re-export {modname}::* from {splitlib.rel(parent)}")
                changed = True
        if not changed:
            return


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--crate", required=True)
    ap.add_argument("modfile")
    ap.add_argument("--prune", action="store_true")
    a = ap.parse_args()
    modfile = os.path.abspath(a.modfile)
    parent = parent_of(modfile)
    prefix = "crate" if os.path.basename(parent) in ("lib.rs", "main.rs") else "super"
    modname = os.path.basename(modfile)[:-3]

    fix(a.crate, modfile, prefix, parent)
    if a.prune and not errors(a.crate):
        prune(a.crate, modfile, parent, modname)
    msgs = splitlib.cargo_messages(a.crate)
    unused_counts = unused_import_counts(msgs)
    for m in msgs:
        if m["level"] not in ("error", "warning"):
            continue
        sp = splitlib.primary_span(m)
        hint = ""
        if (splitlib.code(m) == "unused_imports" and sp and one_build_only(m, unused_counts)
                and os.path.abspath(os.path.join(splitlib.REPO, sp["file_name"])) == parent):
            hint = "  <- unused in one build only: if the tests need it, move it with testimports.py"
        elif (splitlib.code(m) == "unused_imports" and sp and one_build_only(m, unused_counts)
                and os.path.abspath(os.path.join(splitlib.REPO, sp["file_name"])) == modfile):
            hint = "  <- unused in one build only (cfg-gated code?): gate the import or the module by hand"
        print(m["level"].upper(), splitlib.code(m), m["message"],
              sp and f"{sp['file_name']}:{sp['line_start']}", hint)
    if any(m["level"] == "error" for m in msgs):
        sys.exit(1)


if __name__ == "__main__":
    main()
