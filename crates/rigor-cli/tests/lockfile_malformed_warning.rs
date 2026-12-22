//! Issue #1126 — a `Gemfile.lock` Bundler refuses still reads as the empty
//! set, but the reference warns on stderr:
//! `rigor: ignoring malformed <path> (<ErrorClass>: <message>)`, once per
//! lockfile parse (twice for `check`).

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
            "rigor-lockwarn-{tag}-{}-{}-{n}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir(fs::canonicalize(&path).unwrap())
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
    run_rigor("check", cwd, home, args)
}

fn run_rigor(subcommand: &str, cwd: &Path, home: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(cwd)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env("HOME", home)
        .env_remove("RIGOR_RUBY")
        .env_remove("BUNDLE_GEMFILE")
        .env_remove("BUNDLE_LOCKFILE")
        .env_remove("POSIXLY_CORRECT")
        .arg(subcommand)
        .args(args)
        .output()
        .expect("failed to spawn rigor binary");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn project(tag: &str, lockfile: Option<&[u8]>) -> (TempDir, TempDir) {
    let dir = TempDir::new(tag);
    let home = TempDir::new("home");
    fs::write(dir.path().join("Gemfile"), "").unwrap();
    if let Some(body) = lockfile {
        fs::write(dir.path().join("Gemfile.lock"), body).unwrap();
    }
    fs::write(dir.path().join("x.rb"), "x = 1\n").unwrap();
    (dir, home)
}

fn warning_lines(stderr: &str) -> Vec<&str> {
    stderr.lines().filter(|l| l.starts_with("rigor: ignoring malformed ")).collect()
}

#[test]
fn malformed_lockfile_warns_twice_with_the_bundler_error() {
    let (dir, home) = project(
        "uri",
        Some(b"GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n"),
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--no-stats", "x.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(stdout, "No diagnostics\n");
    let lock = dir.path().join("Gemfile.lock");
    let want = format!(
        "rigor: ignoring malformed {} (Gem::URI::InvalidURIError: bad Gem::URI (is not \
         Gem::URI?): \"https://a[b]/\")",
        lock.display()
    );
    assert_eq!(warning_lines(&stderr), [want.as_str(), want.as_str()], "stderr:\n{stderr}");
}

#[test]
fn parser_lockfile_errors_carry_the_bundler_message_and_line() {
    let cases: &[(&str, &[u8], &str)] = &[
        (
            "conflict",
            b"GEM\n  specs:\n    foo (1.0)\n<<<<<<< HEAD\n",
            "Bundler::LockfileError: Your Gemfile.lock contains merge conflicts.\nRun `git \
             checkout HEAD -- Gemfile.lock` first to get a clean lock.",
        ),
        (
            "version",
            b"GEM\n  specs:\n    foo (1..0)\n",
            "Bundler::LockfileError: Your lockfile is unreadable. Run `rm Gemfile.lock` and then \
             `bundle install` to generate a new lockfile. The error occurred while evaluating \
             Gemfile.lock:3:1",
        ),
        (
            "no_method",
            b"GEM\n  specs:\n      dep (1.0)\n    foo (1.0)\n",
            "NoMethodError: undefined method 'dependencies' for nil",
        ),
        (
            "path_root",
            b"PATH\n  remote: .\n  specs:\n    a (1.0)\n",
            "Bundler::GemfileNotFound: Could not locate Gemfile or .bundle/ directory",
        ),
    ];
    for &(tag, body, detail) in cases {
        let (dir, home) = project(tag, Some(body));
        // `path_root` needs no Gemfile for Bundler.root to fail.
        if tag == "path_root" {
            fs::remove_file(dir.path().join("Gemfile")).unwrap();
        }
        let (_stdout, stderr, code) = check(dir.path(), home.path(), &["--no-stats", "x.rb"]);
        assert_eq!(code, 0, "{tag}: stderr:\n{stderr}");
        let want = format!(
            "rigor: ignoring malformed {} ({detail})",
            dir.path().join("Gemfile.lock").display()
        );
        assert_eq!(stderr, format!("{want}\n{want}\n"), "{tag}: stderr:\n{stderr}");
    }
}

#[test]
fn valid_and_missing_lockfiles_do_not_warn() {
    let (valid, home) = project(
        "valid",
        Some(b"GEM\n  remote: https://rubygems.org/\n  specs:\n    a (1.0)\n"),
    );
    let (_stdout, stderr, code) = check(valid.path(), home.path(), &["--no-stats", "x.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert!(warning_lines(&stderr).is_empty(), "stderr:\n{stderr}");

    let (missing, home) = project("missing", None);
    let (_stdout, stderr, code) = check(missing.path(), home.path(), &["--no-stats", "x.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert!(warning_lines(&stderr).is_empty(), "stderr:\n{stderr}");
}

#[test]
fn annotate_syntax_error_stops_before_lockfile_read() {
    // `annotate` on a file Prism cannot parse reports the parse errors and exits
    // 1 before the project environment is built, so the malformed lockfile is
    // never read and warns nothing.
    let (dir, home) = project(
        "annotate-syntax",
        Some(b"GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n"),
    );
    fs::write(dir.path().join("syn.rb"), "def (\n").unwrap();
    let (stdout, stderr, code) = run_rigor("annotate", dir.path(), home.path(), &["syn.rb"]);
    assert_eq!(code, 1, "stderr:\n{stderr}");
    assert_eq!(stdout, "", "stderr:\n{stderr}");
    assert!(
        stderr.lines().any(|l| l.starts_with("syn.rb:1: ")),
        "stderr:\n{stderr}"
    );
    assert!(warning_lines(&stderr).is_empty(), "stderr:\n{stderr}");
}
