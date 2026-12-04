#!/usr/bin/env python3
"""Unit tests for verify_move.py's per-impl attribute-pair proof.

Run from the repo root: python3 -m unittest harness.split.verify_move_tests
(the directory is deliberately not a package; `python3 harness/split/
verify_move_tests.py` works too).
"""
import collections
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import verify_move  # noqa: E402

CFG_IMPL = """#[cfg(test)]
impl S {
    fn a() {}
    fn b() {}
}
"""

CFG_IMPL_B_ONLY = """#[cfg(test)]
impl S {
    fn b() {}
}
"""

CFG_IMPL_A_ONLY = """#[cfg(test)]
impl S {
    fn a() {}
}
"""

UNATTRIBUTED_IMPL_B_ONLY = """impl S {
    fn b() {}
}
"""


def pair_counter(*sources):
    """The aggregate impl attr-pair counter for a tree made of `sources`."""
    out = collections.Counter()
    with tempfile.TemporaryDirectory() as d:
        for i, src in enumerate(sources):
            path = os.path.join(d, f"{i}.rs")
            with open(path, "w") as f:
                f.write(src)
            _rows, pairs = verify_move.tag_lines_and_impl_pairs(path)
            out.update(pairs)
    return out


def bad_pairs(base_sources, head_sources):
    return verify_move.impl_attr_pair_diff(
        pair_counter(*base_sources), pair_counter(*head_sources)
    )


class ImplAttrPairTests(unittest.TestCase):
    def test_legitimate_method_wrapper_duplicate_is_scaffold(self):
        bad_added, bad_dropped = bad_pairs(
            [CFG_IMPL],
            [CFG_IMPL_B_ONLY, CFG_IMPL_A_ONLY],
        )
        self.assertEqual(bad_added, collections.Counter())
        self.assertEqual(bad_dropped, collections.Counter())

        old = pair_counter(CFG_IMPL)
        new = pair_counter(CFG_IMPL_B_ONLY, CFG_IMPL_A_ONLY)
        scaffold = verify_move.impl_attr_scaffold_lines(old, new, bad_added)
        self.assertIn("#[cfg(test)]", scaffold)

    def test_attack_a_deleting_the_source_impl_attr_is_not_move_only(self):
        # The wrapper's copy used to cancel the deletion in the whole-tree
        # line count, so the proof read move-only while `S::b` escaped cfg(test).
        bad_added, bad_dropped = bad_pairs(
            [CFG_IMPL],
            [UNATTRIBUTED_IMPL_B_ONLY, CFG_IMPL_A_ONLY],
        )
        self.assertEqual(bad_dropped, collections.Counter())
        self.assertTrue(
            any(attrs == "" and "impl S" in header for (header, attrs) in bad_added),
            f"expected the new unattributed impl pair, got {bad_added}",
        )

    def test_attack_b_an_unrelated_impl_attr_is_not_wrapper_scaffold(self):
        base = CFG_IMPL + "\nimpl T {\n    fn x() {}\n}\n"
        head = CFG_IMPL + "\n#[cfg(test)]\nimpl T {\n    fn x() {}\n}\n"
        bad_added, bad_dropped = bad_pairs([base], [head])
        self.assertTrue(
            any(attrs == "" and "impl T" in header for (header, attrs) in bad_dropped),
            f"expected the replaced unattributed impl T pair, got {bad_dropped}",
        )
        self.assertTrue(
            any("#[cfg(test)]" in attrs and "impl T" in header for (header, attrs) in bad_added),
            f"expected the added impl T attr pair, got {bad_added}",
        )

        # Even though the same attribute text legitimately exists on impl S,
        # its use on the newly-attributed impl T is not a wrapper copy.
        scaffold = verify_move.impl_attr_scaffold_lines(
            pair_counter(base), pair_counter(head), bad_added
        )
        self.assertNotIn("#[cfg(test)]", scaffold)

    def test_losing_a_base_pair_is_unexpected_even_without_a_wrapper(self):
        bad_added, bad_dropped = bad_pairs(
            [CFG_IMPL],
            [UNATTRIBUTED_IMPL_B_ONLY],
        )
        self.assertTrue(
            any(attrs == "" and "impl S" in header for (header, attrs) in bad_added),
            f"expected the replacement unattributed impl S pair, got {bad_added}",
        )
        self.assertTrue(
            any("#[cfg(test)]" in attrs and "impl S" in header for (header, attrs) in bad_dropped),
            f"expected the lost impl S attr pair, got {bad_dropped}",
        )


if __name__ == "__main__":
    unittest.main()
