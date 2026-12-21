#!/usr/bin/env python3
"""Fix imports and visibility after split_mod.py, driven by rustc's errors.

Usage: harness/split/fixvis.py --crate CRATE MODFILE [--prune]

Loops `cargo check -p CRATE --all-targets` and, until nothing changes:

  * a name MODFILE cannot resolve       -> added to MODFILE's
                                           `use crate::{…};` (or `super::`
                                           when the parent is not a crate root)
  * an item, method, field or type of MODFILE that rustc calls private
    anywhere, or that another file can no longer resolve  -> `pub(crate)`
    on its definition in MODFILE. Qualified struct paths and definition
    spans are checked first, so an error about a same-named item in another
    module never edits MODFILE's copy. Raw-identifier fields match both
    `r#name` and `name`; named fields are parsed from the struct body's top
    level, so a named parameter of a multi-line `fn(` pointer type is not
    mistaken for a field.
  * a type a `private_interfaces` warning names (a moved signature that
    mentions it)  -> `pub(crate)` on it, in MODFILE or in the parent. A
    qualified path picks the module; a sibling-module type is skipped and
    stays printed. `private_bounds` (a trait used as a bound) is not handled
    and stays printed too.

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


def _strip_raw(name):
    return name[2:] if name.startswith("r#") else name


def _same_ident(a, b):
    return _strip_raw(a) == _strip_raw(b)


def _items_named(defs, name):
    return [r for key, rs in defs.items() if _same_ident(key, name) for r in rs]


def _has_named(defs, name):
    return any(_same_ident(key, name) for key in defs)


def module_path(path):
    """The Rust module path of `path` from its crate root (`""` for lib.rs or
    main.rs), e.g. `src/outer/m.rs` -> `outer::m`."""
    path = os.path.abspath(path)
    cur = os.path.dirname(path)
    root = None
    while True:
        if (os.path.exists(os.path.join(cur, "lib.rs"))
                or os.path.exists(os.path.join(cur, "main.rs"))):
            root = cur
            break
        parent = os.path.dirname(cur)
        if parent == cur:
            break
        cur = parent
    if root is None:
        return ""
    segs = os.path.relpath(path, root).split(os.sep)
    if segs[-1] in ("lib.rs", "main.rs", "mod.rs"):
        segs = segs[:-1]
    elif segs[-1].endswith(".rs"):
        segs[-1] = segs[-1][:-3]
    return "::".join(segs)


def parse_path(text):
    """rustc's `a::b::T<'_>` -> (`["a", "b"]`, `"T"`), stripping generics and
    a leading `crate::`."""
    text = re.sub(r"<.*", "", text).strip()
    segs = [s for s in text.split("::") if s]
    if segs and segs[0] == "crate":
        segs = segs[1:]
    if not segs:
        return [], ""
    return segs[:-1], segs[-1]


def path_in_module(module, mods):
    """True when rustc's module path `mods` names `module` or a suffix of it
    (rustc trims diagnostic paths to the shortest unambiguous suffix)."""
    if not mods:
        return True
    msegs = [s for s in (module or "").split("::") if s]
    if len(mods) > len(msegs):
        return False
    return all(_same_ident(a, b) for a, b in zip(mods, msegs[-len(mods):]))


def make_pub(modfile, name, top_level_kinds=None):
    """`pub(crate)` on the first private definition of `name` in `modfile`;
    with `top_level_kinds`, only a top-level item of one of those kinds."""
    L = read_lines(modfile)
    for r in _items_named(defined(modfile), name):
        if top_level_kinds and (r.depth != 0 or r.kind not in top_level_kinds):
            continue
        if r.vis != "-":
            continue
        kw = KEYWORD[r.kind]
        ident = r"(?:r#)?" + re.escape(_strip_raw(name)) + r"\b"
        for i in range(r.start - 1, r.end):
            m = re.match(r"^(\s*)(?:(?:const|async|unsafe|extern \"C\") )*" + kw + r" " + ident,
                         L[i])
            if m:
                L[i] = m.group(1) + "pub(crate) " + L[i][len(m.group(1)):]
                write_lines(modfile, L)
                print(f"  pub(crate) {r.kind} {name}  ({splitlib.rel(modfile)}:{i + 1})")
                return True
    return False


def _skip_trivia(text, i):
    n = len(text)
    while i < n:
        c = text[i]
        if c.isspace():
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j + 1
        elif text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
        else:
            break
    return i


def _literal_end(text, i):
    """If a string, char or lifetime token starts at i, return the index after
    it; otherwise None."""
    n = len(text)
    if i >= n:
        return None
    m = re.match(r'(?:b|c)?r(#*)"', text[i:])
    if m and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
        close = '"' + m.group(1)
        j = text.find(close, i + m.end())
        return n if j < 0 else j + len(close)
    m = re.match(r'(?:b|c)?"', text[i:])
    if m and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
        j = i + m.end()
        while j < n:
            if text[j] == "\\":
                j += 2
                continue
            if text[j] == '"':
                return j + 1
            j += 1
        return n
    c = text[i]
    if c == "'":
        if i + 1 < n and (text[i + 1].isalpha() or text[i + 1] == "_"):
            j = i + 2
            while j < n and (text[j].isalnum() or text[j] == "_"):
                j += 1
            if j < n and text[j] == "'":
                return j + 1
            return j
        if i + 1 < n and text[i + 1] == "\\":
            j = i + 3
            if i + 2 < n and text[i + 2] == "u" and j < n and text[j] == "{":
                k = text.find("}", j)
                j = n if k < 0 else k + 1
            while j < n and text[j] != "'" and text[j] != "\n":
                j += 1
            return min(j + 1, n)
        return min(i + 3, n)
    if c == "b" and i + 1 < n and text[i + 1] == "'":
        j = i + 2
        if j < n and text[j] == "\\":
            j += 2
        else:
            j += 1
        while j < n and text[j] != "'" and text[j] != "\n":
            j += 1
        return min(j + 1, n)
    return None


def _skip_group(text, i):
    """text[i] is one of `([{`; return the index after its matching closer."""
    pairs = {")": "(", "]": "[", "}": "{"}
    stack = []
    n = len(text)
    while i < n:
        if text.startswith("//", i) or text.startswith("/*", i):
            i = _skip_trivia(text, i)
            continue
        lit = _literal_end(text, i)
        if lit is not None:
            i = lit
            continue
        c = text[i]
        if c in "([{":
            stack.append(c)
            i += 1
        elif c in ")]}":
            if stack and stack[-1] == pairs[c]:
                stack.pop()
                i += 1
                if not stack:
                    return i
            else:
                i += 1
        else:
            i += 1
    return n


def _ident_end(text, i):
    n = len(text)
    if text.startswith("r#", i):
        j = i + 2
        if j < n and (text[j].isalpha() or text[j] == "_"):
            k = j + 1
            while k < n and (text[k].isalnum() or text[k] == "_"):
                k += 1
            return k
    if i < n and (text[i].isalpha() or text[i] == "_"):
        k = i + 1
        while k < n and (text[k].isalnum() or text[k] == "_"):
            k += 1
        return k
    return None


def _line_col(text, idx):
    line = text.count("\n", 0, idx)
    nl = text.rfind("\n", 0, idx)
    return line, idx if nl < 0 else idx - nl - 1


def _struct_body_start(text):
    n = len(text)
    i = 0
    while True:
        i = _skip_trivia(text, i)
        if i < n and text[i] == "#":
            j = i + 1
            if j < n and text[j] == "!":
                j += 1
            j = _skip_trivia(text, j)
            if j < n and text[j] == "[":
                i = _skip_group(text, j)
                continue
        break
    while i < n:
        i = _skip_trivia(text, i)
        j = _ident_end(text, i)
        if j is not None:
            tok = text[i:j]
            if tok == "pub":
                i = j
                i = _skip_trivia(text, i)
                if i < n and text[i] == "(":
                    i = _skip_group(text, i)
                continue
            if tok == "struct":
                i = j
                break
        lit = _literal_end(text, i)
        i = lit if lit is not None else i + 1
    i = _skip_trivia(text, i)
    j = _ident_end(text, i)
    if j is not None:
        i = j
    seen_where = False
    angle = 0
    while i < n:
        if text.startswith("//", i) or text.startswith("/*", i):
            i = _skip_trivia(text, i)
            continue
        lit = _literal_end(text, i)
        if lit is not None:
            i = lit
            continue
        c = text[i]
        if c == "<":
            angle += 1
            i += 1
        elif c == ">":
            if i > 0 and text[i - 1] in "-=":
                i += 1
            else:
                if angle > 0:
                    angle -= 1
                i += 1
        elif c in "([{":
            if angle == 0 and c == "{":
                return i
            if angle == 0 and c == "(" and not seen_where:
                return i
            i = _skip_group(text, i)
        elif c == ";" and angle == 0:
            return None
        else:
            j = _ident_end(text, i)
            if j is not None:
                if text[i:j] == "where":
                    seen_where = True
                i = j
            else:
                i += 1
    return None


def _skip_field_type(text, i):
    angle = 0
    n = len(text)
    while i < n:
        if text.startswith("//", i) or text.startswith("/*", i):
            i = _skip_trivia(text, i)
            continue
        lit = _literal_end(text, i)
        if lit is not None:
            i = lit
            continue
        c = text[i]
        if c in "([{":
            i = _skip_group(text, i)
        elif c in ")]}":
            return i
        elif c == "<":
            angle += 1
            i += 1
        elif c == ">":
            if i > 0 and text[i - 1] in "-=":
                i += 1
            else:
                if angle > 0:
                    angle -= 1
                i += 1
        elif c == "," and angle == 0:
            return i
        else:
            i += 1
    return i


def _named_fields(text, body_start):
    fields = []
    i = body_start + 1
    n = len(text)
    while i < n:
        i = _skip_trivia(text, i)
        if i >= n or text[i] == "}":
            break
        while i < n and text[i] == "#":
            j = i + 1
            if j < n and text[j] == "!":
                j += 1
            j = _skip_trivia(text, j)
            if j < n and text[j] == "[":
                i = _skip_group(text, j)
                i = _skip_trivia(text, i)
            else:
                break
        if i >= n or text[i] == "}":
            break
        has_vis = False
        j = _ident_end(text, i)
        if j is not None and text[i:j] == "pub":
            has_vis = True
            i = _skip_trivia(text, j)
            if i < n and text[i] == "(":
                i = _skip_group(text, i)
                i = _skip_trivia(text, i)
        j = _ident_end(text, i)
        if j is None:
            nxt = _skip_field_type(text, i)
            i = nxt if nxt > i else i + 1
            if i < n and text[i] == ",":
                i += 1
            continue
        tok = text[i:j]
        line, col = _line_col(text, i)
        k = _skip_trivia(text, j)
        if k < n and text[k] == ":" and not (k + 1 < n and text[k + 1] == ":"):
            if not has_vis:
                fields.append((tok, line, col))
            nxt = _skip_field_type(text, k + 1)
            i = nxt if nxt > k + 1 else k + 2
            if i < n and text[i] == ",":
                i += 1
            continue
        nxt = _skip_field_type(text, j)
        i = nxt if nxt > j else j + 1
        if i < n and text[i] == ",":
            i += 1
    return fields


def _tuple_fields(text, body_start):
    fields = []
    i = body_start + 1
    n = len(text)
    while i < n:
        i = _skip_trivia(text, i)
        if i >= n or text[i] == ")":
            break
        while i < n and text[i] == "#":
            j = i + 1
            if j < n and text[j] == "!":
                j += 1
            j = _skip_trivia(text, j)
            if j < n and text[j] == "[":
                i = _skip_group(text, j)
                i = _skip_trivia(text, i)
            else:
                break
        if i >= n or text[i] == ")":
            break
        start = i
        has_vis = False
        j = _ident_end(text, i)
        if j is not None and text[i:j] == "pub":
            has_vis = True
            i = _skip_trivia(text, j)
            if i < n and text[i] == "(":
                i = _skip_group(text, i)
                i = _skip_trivia(text, i)
        line, col = _line_col(text, start)
        fields.append((has_vis, line, col))
        nxt = _skip_field_type(text, i)
        i = nxt if nxt > i else i + 1
        if i < n and text[i] == ",":
            i += 1
    return fields


def make_field_pub(modfile, struct, field):
    """`pub(crate)` on a named field (`name: T`, raw or not) or, for a tuple
    struct, on the positional field `field` (`0`, `1`, …) of `struct S(A, B);`.

    Named fields are parsed from the struct body's top level, so a named
    parameter inside a multi-line `fn(` pointer type is never mistaken for a
    field."""
    L = read_lines(modfile)
    for r in _items_named(defined(modfile), struct):
        if r.kind != "struct":
            continue
        text = "\n".join(L[r.start - 1:r.end])
        body = _struct_body_start(text)
        if body is None:
            continue
        if field.isdigit():
            if text[body] != "(":
                continue
            fields = _tuple_fields(text, body)
            if int(field) >= len(fields):
                continue
            has_vis, line, col = fields[int(field)]
            if has_vis:
                return False
            abs_line = r.start - 1 + line
            L[abs_line] = L[abs_line][:col] + "pub(crate) " + L[abs_line][col:]
            write_lines(modfile, L)
            print(f"  pub(crate) field {struct}.{field}  ({splitlib.rel(modfile)}:{abs_line + 1})")
            return True
        if text[body] != "{":
            continue
        for tok, line, col in _named_fields(text, body):
            if not _same_ident(tok, field):
                continue
            abs_line = r.start - 1 + line
            L[abs_line] = L[abs_line][:col] + "pub(crate) " + L[abs_line][col:]
            write_lines(modfile, L)
            print(f"  pub(crate) field {struct}.{field}  ({splitlib.rel(modfile)}:{abs_line + 1})")
            return True
    return False


def make_field_from_path(modfile, struct_path, field):
    """Apply `make_field_pub` only when rustc's qualified struct path names a
    struct in MODFILE; a parent/sibling/other-module struct is left alone."""
    mods, struct = parse_path(struct_path)
    if mods and not path_in_module(module_path(modfile), mods):
        return False
    return make_field_pub(modfile, struct, field)


def make_type_pub_for_path(modfile, parent, type_path):
    """`pub(crate)` on the top-level type a `private_interfaces` warning
    names, picking MODFILE or PARENT by rustc's path and skipping sibling
    modules."""
    mods, name = parse_path(type_path)
    if not name:
        return False
    if mods:
        if path_in_module(module_path(modfile), mods):
            return make_pub(modfile, name, TYPE_KINDS)
        if path_in_module(module_path(parent), mods):
            return make_pub(parent, name, TYPE_KINDS)
        return False
    return make_pub(modfile, name, TYPE_KINDS) or make_pub(parent, name, TYPE_KINDS)


def _span_file(sp):
    return os.path.abspath(os.path.join(splitlib.REPO, sp["file_name"]))


def definition_file(m):
    """The file rustc names as the definition of a private item, or None."""
    for sp in m.get("spans", []):
        if not sp.get("is_primary") and "defined here" in (sp.get("label") or ""):
            return _span_file(sp)
    for ch in m.get("children", []):
        if "defined here" in (ch.get("message") or ""):
            for sp in ch.get("spans", []):
                if sp:
                    return _span_file(sp)
    return None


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
                # (`FoldSite<'_>`, `outer::Entry`): use the path to pick
                # MODFILE vs PARENT, and skip sibling-module types instead of
                # bumping a same-named type in the wrong file. Only top-level
                # TYPE-namespace items are candidates, so a same-named fn,
                # const or trait-impl assoc type is never hit.
                # `private_bounds` (a trait used as a bound) is not handled.
                ns = splitlib.backticked(m["message"])
                if ns and make_type_pub_for_path(modfile, parent, ns[0]):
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
            mods, first = parse_path(ns[0])
            if c in UNRESOLVED:
                n = ns[0].split("::")[0]
                if f == modfile and not _has_named(names, n):
                    want.add(n)
                elif f != modfile and _has_named(names, n):
                    edits += make_pub(modfile, n)
            elif c in ("E0603", "E0624") or (c is None and " is private" in m["message"]):
                if mods and not path_in_module(module_path(modfile), mods):
                    continue
                def_file = definition_file(m)
                if def_file is not None and def_file != modfile:
                    continue
                edits += make_pub(modfile, first)
            elif c in ("E0616", "E0451") and len(ns) >= 2:
                # "field `f` of struct `S` is private", or grouped:
                # "fields `a`, `b` and `c` of struct `S` are private"
                struct_path = ns[-1]
                for field in ns[:-1]:
                    edits += make_field_from_path(modfile, struct_path, field)
            elif c == "E0432" and _has_named(names, first):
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
