//! Issue #1215 — end-to-end `check` over directory expansions whose
//! `Dir.glob("**/*.rb")` matches are not regular files (directory `d.rb`,
//! symlink to directory, dangling symlink, symlink loop) and over the
//! platform's case-folding of `*.rb` (`U.RB` / `V.Rb` on a case-insensitive
//! volume). The reference reports the unreadable entries as ruleless `error`
//! rows at 1:1 and exits 1; the port must match.

#![cfg(unix)]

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
            "rigor-{tag}-{}-{}-{n}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&path);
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

fn check_json(cwd: &Path, args: &[&str]) -> (Vec<serde_json::Value>, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(cwd)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env_remove("RIGOR_RUBY")
        .env_remove("POSIXLY_CORRECT")
        .arg("check")
        .arg("--format")
        .arg("json")
        .arg("--no-stats")
        .args(args)
        .output()
        .expect("failed to spawn rigor binary");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("parse {stdout:?}: {e}"));
    (rows, stderr, out.status.code().unwrap_or(-1))
}

fn path_of(row: &serde_json::Value) -> &str {
    row["path"].as_str().expect("path string")
}

#[test]
fn check_reports_non_regular_rb_entries_like_the_reference() {
    let dir = TempDir::new("collect-rb-nonregular");
    let lib = dir.path().join("lib");
    fs::create_dir_all(lib.join("foo")).unwrap();
    fs::create_dir_all(lib.join("d.rb")).unwrap();
    fs::write(lib.join("a.rb"), "\"x\".lenght\n").unwrap();
    fs::write(lib.join("foo/inner.rb"), "y = 2\n").unwrap();
    fs::write(lib.join("d.rb/inner.rb"), "z = 3\n").unwrap();
    std::os::unix::fs::symlink("foo", lib.join("linkdir.rb")).unwrap();
    std::os::unix::fs::symlink("nope.rb", lib.join("broken.rb")).unwrap();
    std::os::unix::fs::symlink("loop2.rb", lib.join("loop2.rb")).unwrap();

    let (rows, stderr, code) = check_json(dir.path(), &["lib"]);
    assert_eq!(code, 1, "error rows fail the run");
    assert_eq!(stderr, "", "read errors are diagnostics, not stderr lines: {stderr:?}");
    let paths: Vec<&str> = rows.iter().map(path_of).collect();
    assert_eq!(
        paths,
        vec![
            "lib/a.rb",
            "lib/broken.rb",
            "lib/d.rb",
            "lib/linkdir.rb",
            "lib/loop2.rb",
        ],
        "regular file finding must still fire; non-regular entries reported in glob order"
    );
    assert_eq!(rows[0]["rule"], "call.undefined-method", "must-still-fire control");

    let expected = [
        (
            "lib/broken.rb",
            "No such file or directory - lib/broken.rb",
        ),
        (
            "lib/d.rb",
            "internal analyzer error: Errno::EISDIR: Is a directory - lib/d.rb (lib/rigor/analysis/runner.rb:2561:in 'Prism.parse_file')",
        ),
        (
            "lib/linkdir.rb",
            "internal analyzer error: Errno::EISDIR: Is a directory - lib/linkdir.rb (lib/rigor/analysis/runner.rb:2561:in 'Prism.parse_file')",
        ),
        (
            "lib/loop2.rb",
            "internal analyzer error: Errno::ELOOP: Too many levels of symbolic links - lib/loop2.rb (lib/rigor/analysis/runner.rb:2561:in 'Prism.parse_file')",
        ),
    ];
    for (row, (path, message)) in rows[1..].iter().zip(expected) {
        assert_eq!(path_of(row), path);
        assert_eq!(row["line"], 1);
        assert_eq!(row["column"], 1);
        assert_eq!(row["severity"], "error");
        assert!(row["rule"].is_null(), "reference rule is null; got {}", row["rule"]);
        assert_eq!(row["message"], message);
    }
}

#[test]
fn check_matches_dir_glob_case_folding_for_uppercase_rb() {
    let dir = TempDir::new("collect-rb-case");
    fs::write(dir.path().join("U.RB"), "\"u\".lenght\n").unwrap();
    fs::write(dir.path().join("V.Rb"), "\"v\".lenght\n").unwrap();
    fs::write(dir.path().join("ok.rb"), "x = 1\n").unwrap();
    let case_insensitive = dir.path().join("U.rb").exists();

    let (rows, stderr, code) = check_json(dir.path(), &["."]);
    assert_eq!(stderr, "");
    if case_insensitive {
        assert_eq!(code, 1, "case-folded files are analyzed and their findings fail the run");
        let paths: Vec<&str> = rows.iter().map(path_of).collect();
        assert_eq!(paths, vec!["./U.RB", "./V.Rb"], "case-folded names match on this volume");
        assert!(rows.iter().all(|r| r["rule"] == "call.undefined-method"));
    } else {
        assert_eq!(code, 0, "case-sensitive volume ignores uppercase .RB");
        assert!(rows.is_empty(), "no rows from non-matching names: {rows:?}");
    }
}
