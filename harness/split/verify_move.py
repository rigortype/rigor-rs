#!/usr/bin/env python3
"""Line-multiset proof that a split only moved code.

Usage: harness/split/verify_move.py BASE_REV DIR [DIR ...]

Every line of every `*.rs` under each DIR (recursively) is tagged by its
syntactic place, using the syn lister, at BASE_REV and in the working tree:

  use         a line of a top-level `use` item
  mod         a line of a top-level body-less `mod NAME;` item (attributes
              such as `#[cfg(test)]` included)
  impl-frame  a top-level `impl` block's header (from the `impl` keyword to
              the body's `{`, located by syn) or its closing `}`
  impl-attr   a top-level `impl` block's outer attribute line
  inner-doc   a `//!` line of the file header
  blank       an empty line outside any literal
  literal     a line inside a multi-line literal
  code        anything else

`pub(crate) ` is normalised away (the visibility a split adds), and the
multisets of (line, tag) are compared. A moved line cancels out wherever it
lands; what is left is what the split added or removed:

  scaffold    use / mod / impl-frame / inner-doc / blank rows, and an ADDED
              impl-attr row whose exact attribute is still paired with its
              impl header somewhere in both trees (a copy onto a method
              wrapper)
  doclink     a `code` row that is a `///` or a reference-style intra-doc
              target (`/// [`X`]: path`)
  UNEXPECTED  every other row: code, prose, or a literal's interior

Impl outer attributes are ALSO compared as (impl header, attribute block)
pairs. A duplicated pair the base already had is wrapper scaffolding; an added
pair the base never had, or a net loss of a base pair, is UNEXPECTED. That is
what keeps deleting `#[cfg(test)]` from the source impl from cancelling against
the wrapper's copy — the two lines used to cancel across the whole tree.

Exit 0 when nothing is UNEXPECTED. The limits:

  * A scaffold row is accepted by its PLACE, not its meaning. A changed
    `use` line can point a name at a different item, so read every printed
    row; do not just trust the exit code.
  * Order is not compared: two moved lines swapping places leave no row.
    `git diff --color-moved` and the compiler (plus an identical
    `cargo test -- --list` and rustdoc warning set) cover what this cannot.
"""
import collections
import os
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import splitlib  # noqa: E402

SCAFFOLD_TAGS = {"use", "mod", "impl-frame", "inner-doc", "blank"}
DOCLINK = re.compile(r"^\s*///( \[`[^`]+`\]: [\w:]+)?$")


def tag_lines_and_impl_pairs(path):
    """((normalised line, tag) rows, impl (header, attrs) pairs) for `path`."""
    with open(path) as f:
        L = f.read().split("\n")
    impl_pairs = collections.Counter()
    tags = ["code"] * len(L)
    for i, line in enumerate(L):
        if line == "":
            tags[i] = "blank"
    for i, line in enumerate(L):
        if not line.startswith("//!"):
            break
        tags[i] = "inner-doc"
    for r in splitlib.items(path):
        if r.depth != 0:
            continue
        span = range(r.start - 1, r.end)
        if r.kind == "use":
            for i in span:
                tags[i] = "use"
        elif r.kind == "mod" and L[r.end - 1].rstrip().endswith(";"):
            for i in span:
                tags[i] = "mod"
        elif r.kind == "impl":
            # the header from the `impl` keyword to the body's `{` (from syn),
            # its closing `}`, and its outer attributes (tagged apart: a split
            # may COPY them onto a method wrapper, never change or drop them)
            for i in range(r.kw - 1, r.brace):
                tags[i] = "impl-frame"
            if L[r.end - 1].strip() == "}" or r.end == r.brace:
                tags[r.end - 1] = "impl-frame"
            attr_lines = splitlib.impl_attr_lines(L, r)
            for n in attr_lines:
                tags[n - 1] = "impl-attr"
            header = "\n".join(L[r.kw - 1:r.brace])
            attrs = "\n".join(L[n - 1] for n in attr_lines)
            impl_pairs[(header, attrs)] += 1
    for n in splitlib.literal_interior(path):
        tags[n - 1] = "literal"
    rows = [(l.replace("pub(crate) ", ""), t) for l, t in zip(L, tags)]
    return rows, impl_pairs


def tag_lines(path):
    """(normalised line, tag) for every line of the file at `path`."""
    return tag_lines_and_impl_pairs(path)[0]


def impl_attr_pair_diff(old, new):
    """Impl attr-pair additions/losses a move-only split may not explain.

    A pair's count may GROW when the pair already exists at base: moving methods
    out of an impl copies that impl's header and attributes onto each wrapper.
    It may not introduce a pair the base never had, and no base pair may lose a
    copy — the first is an attribute added to another impl, the second an
    attribute removed from one.
    """
    bad_added = collections.Counter()
    for pair, count in (new - old).items():
        if old[pair] == 0:
            bad_added[pair] = count
    return bad_added, old - new


def impl_attr_scaffold_lines(old, new, bad_added):
    """Attribute lines acceptable as wrapper copies in the line-multiset diff.

    A line from a pair introduced only in the working tree is never scaffold,
    even when the same attribute text also appears on a legitimate pair.
    """
    bad_lines = set()
    for (_header, attrs) in bad_added:
        bad_lines.update(attrs.splitlines())
    good_lines = set()
    for pair in new:
        if old[pair] > 0:
            good_lines.update(pair[1].splitlines())
    return good_lines - bad_lines


def main():
    if len(sys.argv) < 3:
        splitlib.die(__doc__)
    base, dirs = sys.argv[1], sys.argv[2:]
    old, new = collections.Counter(), collections.Counter()
    old_pairs, new_pairs = collections.Counter(), collections.Counter()
    vis = 0
    with tempfile.TemporaryDirectory() as tmp:
        for d in dirs:
            files = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", base, d + "/"],
                                            text=True, cwd=splitlib.REPO).split()
            for k, f in enumerate(f for f in files if f.endswith(".rs")):
                text = subprocess.check_output(["git", "show", f"{base}:{f}"], text=True, cwd=splitlib.REPO)
                p = os.path.join(tmp, f"{k}.rs")
                open(p, "w").write(text)
                vis -= text.count("pub(crate) ")
                rows, pairs = tag_lines_and_impl_pairs(p)
                old.update(rows)
                old_pairs.update(pairs)
            for root, _, names in os.walk(os.path.join(splitlib.REPO, d)):
                for n in (n for n in names if n.endswith(".rs")):
                    p = os.path.join(root, n)
                    vis += open(p).read().count("pub(crate) ")
                    rows, pairs = tag_lines_and_impl_pairs(p)
                    new.update(rows)
                    new_pairs.update(pairs)
    bad_pair_adds, bad_pair_drops = impl_attr_pair_diff(old_pairs, new_pairs)
    attr_scaffold = impl_attr_scaffold_lines(old_pairs, new_pairs, bad_pair_adds)
    bad = 0
    for sign, diff in (("+", new - old), ("-", old - new)):
        for (line, tag), count in sorted(diff.items()):
            kind = ("scaffold" if tag in SCAFFOLD_TAGS
                    # an added impl attribute is scaffold only when its exact
                    # line belongs to an attr pair both trees still have
                    else "scaffold" if tag == "impl-attr" and sign == "+" and line in attr_scaffold
                    else "doclink" if tag == "code" and DOCLINK.match(line) else "UNEXPECTED")
            bad += kind == "UNEXPECTED"
            print(f"{sign}{count:4d} [{kind}:{tag}] {line!r}")
    for sign, diff in (("+", bad_pair_adds), ("-", bad_pair_drops)):
        for (header, attrs), count in sorted(diff.items()):
            bad += 1
            print(f"{sign}{count:4d} [UNEXPECTED:impl-attr-pair] attrs={attrs!r} header={header!r}")
    print(f"pub(crate) added: {vis}")
    print("RESULT:", "move-only (scaffolding, visibility, doc-link targets) — read the scaffold rows"
          if not bad else f"{bad} UNEXPECTED line kinds")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
