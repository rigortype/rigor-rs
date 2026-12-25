//! Issue #1265 — a singleton-only definition-build failure (unresolved
//! `extend`, duplicate `def self.x`) on a linked class/module must not leak
//! through self-type / `include` links: no false run-level
//! `rbs.coverage.definition-build-failed` row and no lost singleton witness.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rigor-singleton-build-{tag}-{}-{}-{n}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_json(dir: &Path, home: &Path) -> (Vec<serde_json::Value>, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(dir)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env("HOME", home)
        .env_remove("RIGOR_RUBY")
        .env_remove("POSIXLY_CORRECT")
        .args(["check", "--format", "json", "--no-stats", "a.rb"])
        .output()
        .expect("failed to spawn rigor binary");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("parse {stdout:?}: {e}"));
    (rows, stderr, out.status.code().unwrap_or(-1))
}

fn assert_rows(rows: &[serde_json::Value], expected_lines: &[u64]) {
    let mut lines: Vec<u64> = rows
        .iter()
        .filter(|r| r["rule"] == "call.undefined-method")
        .map(|r| r["line"].as_u64().unwrap())
        .collect();
    lines.sort_unstable();
    assert_eq!(lines, expected_lines, "{rows:?}");
    assert!(
        !rows
            .iter()
            .any(|r| r["rule"] == "rbs.coverage.definition-build-failed"),
        "no false definition-build row: {rows:?}"
    );
}

#[test]
fn singleton_only_failure_does_not_leak_through_self_type_link() {
    let dir = TempDir::new("selftype");
    let home = TempDir::new("selftype-home");
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join("sig/a.rbs"),
        "class Record\n  extend Gem::Naming\n  def save: () -> bool\nend\nmodule Audited : Record\n  def audit: () -> String\nend\nclass Log\n  include Audited\nend\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.rb"), "Log.new.zork\nLog.new.audit.zork\nLog.zork\n").unwrap();
    let (rows, stderr, _) = check_json(dir.path(), home.path());
    assert_rows(&rows, &[1, 2, 3]);
    assert!(stderr.is_empty(), "stderr: {stderr}");
}

#[test]
fn singleton_only_failure_does_not_leak_through_include_link() {
    let dir = TempDir::new("include");
    let home = TempDir::new("include-home");
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join("sig/a.rbs"),
        "module BM\n  extend Missing\nend\nclass C\n  include BM\nend\nclass D\n  extend BM\nend\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("a.rb"),
        "C.new.zork\nC.zork\nD.zork\nD.new.zork\n",
    )
    .unwrap();
    let (rows, stderr, _) = check_json(dir.path(), home.path());
    assert_rows(&rows, &[1, 2, 3, 4]);
    assert!(stderr.is_empty(), "stderr: {stderr}");
}

#[test]
fn superclass_link_still_carries_singleton_failure() {
    let dir = TempDir::new("superclass");
    let home = TempDir::new("superclass-home");
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join("sig/a.rbs"),
        "class BM\n  extend Missing\nend\nclass C < BM\nend\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.rb"), "C.new.zork\nC.zork\n").unwrap();
    let (rows, stderr, _) = check_json(dir.path(), home.path());
    assert!(
        !rows
            .iter()
            .any(|r| r["rule"] == "call.undefined-method" && r["line"] == 2),
        "the superclass link must still carry the singleton failure: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r["rule"] == "rbs.coverage.definition-build-failed"),
        "the reference lists C: {rows:?}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
}
