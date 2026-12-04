#!/usr/bin/env python3
"""Unit tests for fixvis.py's unused-import accounting and prune edits.

Run from the repo root: python3 harness/split/fixvis_tests.py
"""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixvis  # noqa: E402


def unused_warning(file_name, line, name):
    return {
        "level": "warning",
        "code": {"code": "unused_imports"},
        "message": f"unused import: `{name}`",
        "spans": [{"file_name": file_name, "line_start": line, "is_primary": True}],
    }


class UnusedImportCountTests(unittest.TestCase):
    def test_one_build_only_requires_exactly_one_target(self):
        warning = unused_warning("crates/x/src/moved.rs", 1, "std::collections::HashMap")
        self.assertTrue(fixvis.one_build_only(warning, fixvis.unused_import_counts([warning])))
        self.assertFalse(fixvis.one_build_only(warning, fixvis.unused_import_counts([warning, warning])))

    def test_counts_each_name_in_a_grouped_warning(self):
        warning = unused_warning("crates/x/src/moved.rs", 2, "std::collections::HashMap")
        warning["message"] = "unused imports: `std::collections::HashMap`, `std::collections::HashSet`"
        warning["spans"] = [
            {"file_name": "crates/x/src/moved.rs", "line_start": 2, "is_primary": True},
            {"file_name": "crates/x/src/moved.rs", "line_start": 3, "is_primary": False},
        ]
        counts = fixvis.unused_import_counts([warning, warning])
        self.assertEqual(sum(counts.values()), 4)
        self.assertFalse(fixvis.one_build_only(warning, counts))


class PruneRemovalTests(unittest.TestCase):
    def write_file(self, directory, src):
        path = os.path.join(directory, "moved.rs")
        with open(path, "w") as f:
            f.write(src)
        return path

    def prune_once(self, path, candidates):
        removed = []
        for (f, _span), entries in fixvis.import_groups(candidates):
            self.assertEqual(f, path)
            removed.extend(fixvis.remove_imports(f, entries))
        return removed

    def test_several_single_line_imports_are_removed_in_one_round(self):
        src = """use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::BTreeMap;

pub fn x() {}
"""
        with tempfile.TemporaryDirectory() as d:
            path = self.write_file(d, src)
            candidates = [
                (path, "std::collections::HashMap", 1),
                (path, "std::collections::HashSet", 2),
                (path, "std::collections::BTreeMap", 3),
            ]
            removed = self.prune_once(path, candidates)
            self.assertEqual(len(removed), 3)
            with open(path) as f:
                self.assertNotIn("use ", f.read())

    def test_names_in_one_multiline_use_are_removed_in_one_rewrite(self):
        src = """use std::collections::{
    HashMap,
    HashSet,
};

pub fn x() {}
"""
        with tempfile.TemporaryDirectory() as d:
            path = self.write_file(d, src)
            candidates = [
                (path, "std::collections::HashMap", 2),
                (path, "std::collections::HashSet", 3),
            ]
            removed = self.prune_once(path, candidates)
            self.assertEqual(len(removed), 2)
            with open(path) as f:
                self.assertNotIn("use ", f.read())

    def test_an_ineligible_import_in_the_same_use_item_is_kept(self):
        src = """use std::collections::{
    HashMap,
    HashSet,
};

pub fn x() {}
"""
        with tempfile.TemporaryDirectory() as d:
            path = self.write_file(d, src)
            candidates = [(path, "std::collections::HashMap", 2)]
            removed = self.prune_once(path, candidates)
            self.assertEqual(removed, ["std::collections::HashMap"])
            with open(path) as f:
                self.assertIn("HashSet", f.read())


if __name__ == "__main__":
    unittest.main()
