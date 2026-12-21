//! Issue #1122 — end-to-end checks for the signature-path glob spelling
//! follow-ups: non-ASCII duplicate paths load once (no port-only
//! `rbs.coverage.definition-build-failed`) and a case-variant `BUNDLE_PATH`
//! reports the gem `sig/` classes under `project sig/` like the reference.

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
            "rigor-sigglob-{tag}-{}-{}-{n}",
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
fn non_ascii_duplicate_signature_paths_load_once() {
    let dir = TempDir::new("nfd-dup");
    let home = TempDir::new("nfd-home");
    let nfc = "\u{15b}g";
    let nfd = "s\u{301}g";
    fs::create_dir_all(dir.path().join(nfd)).unwrap();
    fs::write(
        dir.path().join(nfd).join("a.rbs"),
        "class GlobNonAsciiFoo\n  def bar: () -> Integer\nend\n",
    )
    .unwrap();
    fs::write(
        dir.path().join(".rigor.yml"),
        format!("signature_paths:\n  - \"{nfc}\"\n  - \"{nfd}\"\n"),
    )
    .unwrap();
    fs::write(dir.path().join("a.rb"), "GlobNonAsciiFoo.new.nope\n").unwrap();
    let (stdout, stderr, _) = check(dir.path(), home.path(), &["--format", "json", "a.rb"]);
    assert!(
        !stdout.contains("rbs.coverage.definition-build-failed"),
        "duplicate non-ASCII spellings must load once; stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("call.undefined-method"),
        "the class stays buildable and its typo fires; stdout: {stdout}\nstderr: {stderr}"
    );
}

#[test]
fn case_variant_bundle_path_counts_gem_sig_classes() {
    let dir = TempDir::new("bundle-case");
    let home = TempDir::new("bundle-home");
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join("sig/a.rbs"),
        "class ProjGlobA\n  def a: () -> Integer\nend\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("vendor/bundle/ruby/4.0.0/gems/foo-1.0/sig")).unwrap();
    fs::write(
        dir.path().join("vendor/bundle/ruby/4.0.0/gems/foo-1.0/sig/a.rbs"),
        "class FooGlobGem\n  def foo: () -> Integer\nend\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join(".bundle")).unwrap();
    fs::write(
        dir.path().join(".bundle/config"),
        "---\nBUNDLE_PATH: \"VENDOR/BUNDLE\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("Gemfile.lock"),
        "GEM\n  remote: https://rubygems.org/\n  specs:\n    foo (1.0)\n",
    )
    .unwrap();
    let folds = cfg!(target_os = "macos") && dir.path().join("VENDOR/BUNDLE").is_dir();
    let src = if folds { "ProjGlobA.new.a\nFooGlobGem.new.foo\n" } else { "ProjGlobA.new.a\n" };
    fs::write(dir.path().join("a.rb"), src).unwrap();
    let (_stdout, stderr, code) = check(dir.path(), home.path(), &["--stats", "a.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    let want = if folds { 2 } else { 1 };
    assert!(
        stderr.contains(&format!("project sig/:        {want}")),
        "expected project sig/: {want} on this host; stderr:\n{stderr}"
    );
}
