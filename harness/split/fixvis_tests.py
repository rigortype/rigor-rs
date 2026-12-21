#!/usr/bin/env python3
"""Unit tests for fixvis.py's unused-import accounting and prune edits.

Run from the repo root: python3 harness/split/fixvis_tests.py
"""
import os
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixvis  # noqa: E402
import splitlib  # noqa: E402


def unused_warning(file_name, line, name):
    return {
        "level": "warning",
        "code": {"code": "unused_imports"},
        "message": f"unused import: `{name}`",
        "spans": [{"file_name": file_name, "line_start": line, "is_primary": True}],
    }


def read_file(path):
    with open(path) as f:
        return f.read()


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


class PathResolutionTests(unittest.TestCase):
    def write_crate(self, directory, files):
        for rel, text in files.items():
            path = os.path.join(directory, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as f:
                f.write(text)
        return directory

    def test_field_error_uses_struct_path_not_last_segment(self):
        files = {
            "src/lib.rs": "pub mod moved;\npub mod m;\npub mod other;\n",
            "src/m/mod.rs": "pub mod inner;\n",
            "src/m/inner.rs": "pub struct S { x: u32 }\n",
            "src/other.rs": "pub struct S { x: u32 }\n",
            "src/moved.rs": "pub struct S {\n    x: u32,\n}\n",
        }
        with tempfile.TemporaryDirectory() as d:
            self.write_crate(d, files)
            moved = os.path.join(d, "src", "moved.rs")
            original = read_file(moved)
            for path in ("inner::S", "m::inner::S", "other::S", "other::moved::S"):
                self.assertFalse(fixvis.make_field_from_path(moved, path, "x"), path)
                self.assertEqual(read_file(moved), original, path)
            self.assertTrue(fixvis.make_field_from_path(moved, "moved::S", "x"))
            self.assertIn("    pub(crate) x: u32,", read_file(moved))
            inner = os.path.join(d, "src", "m", "inner.rs")
            self.assertTrue(fixvis.make_field_from_path(inner, "inner::S", "x"))
            self.assertIn("pub(crate) x: u32", read_file(inner))

    def test_qualified_private_interfaces_picks_parent_and_skips_sibling(self):
        files = {
            "src/lib.rs": "pub mod outer;\n",
            "src/outer.rs": "mod m;\nmod sib;\n\nstruct P { x: u32 }\nstruct Q { x: u32 }\n",
            "src/outer/m.rs": "struct P { x: u32 }\nstruct Q { x: u32 }\nstruct R { x: u32 }\n",
            "src/outer/sib.rs": "struct Q { x: u32 }\n",
        }
        with tempfile.TemporaryDirectory() as d:
            self.write_crate(d, files)
            modfile = os.path.join(d, "src", "outer", "m.rs")
            parent = os.path.join(d, "src", "outer.rs")

            # `outer::P` names the parent's P, even though MODFILE has a
            # same-named private P.
            self.assertTrue(fixvis.make_type_pub_for_path(modfile, parent, "outer::P"))
            self.assertIn("pub(crate) struct P", read_file(parent))
            self.assertNotIn("pub(crate) struct P", read_file(modfile))

            # `sib::Q` is a sibling-module type: neither file's Q is touched.
            self.assertFalse(fixvis.make_type_pub_for_path(modfile, parent, "sib::Q"))
            self.assertNotIn("pub(crate) struct Q", read_file(modfile))
            self.assertNotIn("pub(crate) struct Q", read_file(parent))

            # A bare name still tries MODFILE first, then the parent.
            self.assertTrue(fixvis.make_type_pub_for_path(modfile, parent, "R"))
            self.assertIn("pub(crate) struct R", read_file(modfile))

    def test_definition_file_reads_child_note_and_secondary_span(self):
        root = "/tmp/probe-root"
        e0603 = {
            "spans": [{"file_name": "src/moved.rs", "is_primary": True}],
            "children": [{
                "message": "the struct `S` is defined here",
                "spans": [{"file_name": "src/other.rs", "is_primary": True}],
            }],
        }
        e0624 = {
            "spans": [
                {"file_name": "src/moved.rs", "is_primary": True},
                {"file_name": "src/parent.rs", "is_primary": False,
                 "label": "private method defined here"},
            ],
            "children": [],
        }
        with mock.patch.object(splitlib, "REPO", root):
            self.assertEqual(fixvis.definition_file(e0603), os.path.join(root, "src/other.rs"))
            self.assertEqual(fixvis.definition_file(e0624), os.path.join(root, "src/parent.rs"))
            self.assertIsNone(fixvis.definition_file({"spans": [], "children": []}))


class RawIdentifierFieldTests(unittest.TestCase):
    def test_raw_identifier_fields_match_with_or_without_r_hash(self):
        src = """pub struct S {
    r#type: u32,
    r#match: u32,
}
"""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "moved.rs")
            with open(path, "w") as f:
                f.write(src)
            # E0616 keeps `r#type`; grouped E0451 drops it to `type`/`match`.
            self.assertTrue(fixvis.make_field_pub(path, "S", "r#type"))
            self.assertTrue(fixvis.make_field_pub(path, "S", "match"))
            text = read_file(path)
            self.assertIn("    pub(crate) r#type: u32,", text)
            self.assertIn("    pub(crate) r#match: u32,", text)


class NamedFieldScanTests(unittest.TestCase):
    def test_fn_pointer_named_parameters_are_not_fields(self):
        src = """pub struct S {
    cb: fn(
        x: u32,
        y: u32,
    ) -> u32,
    x: u32,
    y: u32,
}
"""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "moved.rs")
            with open(path, "w") as f:
                f.write(src)
            self.assertTrue(fixvis.make_field_pub(path, "S", "x"))
            self.assertTrue(fixvis.make_field_pub(path, "S", "y"))
            lines = read_file(path).split("\n")
            self.assertEqual(lines[2], "        x: u32,")
            self.assertEqual(lines[3], "        y: u32,")
            self.assertEqual(lines[5], "    pub(crate) x: u32,")
            self.assertEqual(lines[6], "    pub(crate) y: u32,")

    def test_generic_bound_colons_and_where_clause_are_skipped(self):
        src = """pub struct S<T>
where
    T: Fn() -> u8,
{
    boxed: Box<dyn Iterator<Item: Send>>,
    Item: u32,
}
"""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "moved.rs")
            with open(path, "w") as f:
                f.write(src)
            self.assertTrue(fixvis.make_field_pub(path, "S", "Item"))
            text = read_file(path)
            self.assertIn("    pub(crate) Item: u32,", text)
            self.assertIn("Iterator<Item: Send>", text)
            self.assertNotIn("Iterator<pub(crate) Item: Send>", text)

    def test_tuple_struct_field_scan_still_works(self):
        src = """pub struct S(pub u32, fn(
    x: u32,
) -> u32, u32);
"""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "moved.rs")
            with open(path, "w") as f:
                f.write(src)
            self.assertTrue(fixvis.make_field_pub(path, "S", "2"))
            text = read_file(path)
            self.assertIn("    x: u32,", text)
            self.assertIn("-> u32, pub(crate) u32);", text)


if __name__ == "__main__":
    unittest.main()
