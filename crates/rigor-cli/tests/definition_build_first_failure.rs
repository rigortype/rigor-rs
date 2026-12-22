//! Issue #1267 — the run-level `rbs.coverage.definition-build-failed` row
//! reports the first failing ancestor link, not a lexicographically smaller
//! later failure.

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
            "rigor-defbuild-{tag}-{}-{}-{n}",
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

fn check(cwd: &Path, home: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(cwd)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env("HOME", home)
        .env_remove("RIGOR_RUBY")
        .env_remove("POSIXLY_CORRECT")
        .arg("check")
        .args(args)
        .output()
        .expect("failed to spawn rigor binary");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn include_cycle_wins_over_later_missing_mixin() {
    let dir = TempDir::new("include-cycle");
    let home = TempDir::new("include-cycle-home");
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join("sig/a.rbs"),
        "module Naming : Widget\nend\nclass Widget\n  include Naming\nend\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sig/b.rbs"),
        "module Mm\n  include Missing\nend\nclass X\n  include Naming\n  include Mm\nend\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.rb"), "X.new.zork\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "a.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert!(
        stdout.contains("First failure: RBS::RecursiveAncestorError"),
        "expected the include cycle first; stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Conflicting signature file(s): sig/a.rbs"),
        "expected the cycle's file; stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        !stdout.contains("RBS::NoMixinFoundError") && !stdout.contains("Missing"),
        "the later missing mixin must not win; stdout: {stdout}\nstderr: {stderr}"
    );
}

#[test]
fn first_failing_extend_wins() {
    let dir = TempDir::new("extend-order");
    let home = TempDir::new("extend-order-home");
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join("sig/a.rbs"),
        "module M1\n  include Missing1\nend\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sig/b.rbs"),
        "module M2\n  include Missing2\nend\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sig/c.rbs"),
        "class X\n  extend M2\n  extend M1\nend\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.rb"), "X.zork\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "a.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert!(
        stdout.contains("First failure: RBS::NoMixinFoundError on `Missing2`"),
        "expected the first extend's failure; stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Conflicting signature file(s): sig/b.rbs"),
        "expected the first extend's file; stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        !stdout.contains("Missing1") && !stdout.contains("sig/a.rbs"),
        "the later extend must not win; stdout: {stdout}\nstderr: {stderr}"
    );
}
