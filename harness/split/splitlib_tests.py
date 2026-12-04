#!/usr/bin/env python3
"""Unit tests for splitlib.py's item attributes and git-ignore plumbing.

Run from the repo root: python3 harness/split/splitlib_tests.py
"""
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import splitlib  # noqa: E402


class ImplAttrLinesTests(unittest.TestCase):
    def test_block_docs_and_plain_comments_are_not_attribute_lines(self):
        src = """/**
 * Shared impl docs.
 */
/* a plain comment in the attribute area */
#[cfg_attr(
    test,
    allow(dead_code)
)]
impl S {
    fn a() {}
}
"""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "lib.rs")
            with open(path, "w") as f:
                f.write(src)
            imp = next(r for r in splitlib.items(path) if r.kind == "impl")
            self.assertEqual(splitlib.impl_attr_lines(src.split("\n"), imp), [5, 6, 7, 8])

    def test_explicit_doc_attributes_are_not_copied(self):
        src = """#[doc = "generated docs"]
#[cfg(test)]
impl S {
    fn a() {}
}
"""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "lib.rs")
            with open(path, "w") as f:
                f.write(src)
            imp = next(r for r in splitlib.items(path) if r.kind == "impl")
            self.assertEqual(splitlib.impl_attr_lines(src.split("\n"), imp), [2])


class IgnoredTests(unittest.TestCase):
    def test_caller_relative_paths_are_checked_repo_relative(self):
        with tempfile.TemporaryDirectory() as repo:
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            os.makedirs(os.path.join(repo, "crate", "src"))
            with open(os.path.join(repo, ".gitignore"), "w") as f:
                f.write("crate/src/moved.rs\n")
            with open(os.path.join(repo, "crate", "src", "moved.rs"), "w") as f:
                f.write("// ignored\n")

            old_cwd = os.getcwd()
            try:
                os.chdir(os.path.join(repo, "crate", "src"))
                with mock.patch.object(splitlib, "REPO", repo):
                    self.assertEqual(splitlib.ignored(["./moved.rs"]), ["./moved.rs"])
                    self.assertEqual(splitlib.ignored(["other.rs"]), [])
            finally:
                os.chdir(old_cwd)


if __name__ == "__main__":
    unittest.main()
