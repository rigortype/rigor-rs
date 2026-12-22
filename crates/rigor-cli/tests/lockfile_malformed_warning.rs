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

fn run(cwd: &Path, home: &Path, args: &[&str], envs: &[(&str, &str)]) -> (String, String, i32) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rigor"));
    cmd.current_dir(cwd)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env("HOME", home)
        .env_remove("RIGOR_RUBY")
        .env_remove("BUNDLE_GEMFILE")
        .env_remove("BUNDLE_LOCKFILE")
        .env_remove("POSIXLY_CORRECT")
        .args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("failed to spawn rigor binary");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn check(cwd: &Path, home: &Path, args: &[&str]) -> (String, String, i32) {
    let mut full = vec!["check"];
    full.extend_from_slice(args);
    run(cwd, home, &full, &[])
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
fn gem_remotes_are_walked_in_file_order() {
    let (dir, home) = project(
        "remote_order",
        Some(b"GEM\n  remote: foo\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n"),
    );
    let (_stdout, stderr, code) = check(dir.path(), home.path(), &["--no-stats", "x.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    let lock = dir.path().join("Gemfile.lock");
    let want = format!(
        "rigor: ignoring malformed {} (Bundler::LockfileError: Your lockfile is unreadable. \
         Run `rm Gemfile.lock` and then `bundle install` to generate a new lockfile. The error \
         occurred while evaluating Gemfile.lock:4:1)",
        lock.display()
    );
    assert_eq!(warning_lines(&stderr), [want.as_str(), want.as_str()], "stderr:\n{stderr}");
}

#[test]
fn no_analysable_files_warn_once_for_check_and_doctor() {
    let (dir, home) = project(
        "no_files",
        Some(b"GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n"),
    );
    // Only `x.rb` at the root: the default `lib` path yields no files.
    for args in [&["check", "--no-stats"][..], &["doctor"][..]] {
        let (_stdout, stderr, _code) = run(dir.path(), home.path(), args, &[]);
        assert_eq!(warning_lines(&stderr).len(), 1, "{args:?}: stderr:\n{stderr}");
    }
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(dir.path().join("lib/a.rb"), "x = 1\n").unwrap();
    for args in [&["check", "--no-stats"][..], &["doctor"][..]] {
        let (_stdout, stderr, _code) = run(dir.path(), home.path(), args, &[]);
        assert_eq!(warning_lines(&stderr).len(), 2, "{args:?}: stderr:\n{stderr}");
    }
}

#[test]
fn doctor_parses_the_root_lockfile_again_when_a_config_is_discovered() {
    let malformed = b"GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n";
    let doctor = |name: &str, config: &str, text: &str, lib: bool| {
        let (dir, home) = project(name, Some(malformed));
        std::fs::write(dir.path().join(config), text).unwrap();
        if lib {
            std::fs::create_dir_all(dir.path().join("lib")).unwrap();
            std::fs::write(dir.path().join("lib/a.rb"), "x = 1\n").unwrap();
        }
        let args: &[&str] = if config == "my.yml" {
            &["doctor", "--config", "my.yml"]
        } else {
            &["doctor"]
        };
        let (_stdout, stderr, _code) = run(dir.path(), home.path(), args, &[]);
        warning_lines(&stderr).len()
    };
    assert_eq!(doctor("gap_local", ".rigor.yml", "paths: [lib]\n", false), 2);
    assert_eq!(doctor("gap_dist", ".rigor.dist.yml", "paths: [lib]\n", false), 2);
    assert_eq!(doctor("gap_excluded", ".rigor.yml", "paths: [vendor]\nexclude: [vendor/**]\n", false), 2);
    assert_eq!(doctor("gap_nonexist", ".rigor.yml", "paths: [nonexist]\n", false), 2);
    assert_eq!(doctor("gap_files", ".rigor.yml", "paths: [lib]\n", true), 3);
    // Discovery is cwd-based: an explicit `--config` alone adds no parse.
    assert_eq!(doctor("gap_explicit", "my.yml", "paths: [lib]\n", false), 1);
}

#[test]
fn doctor_plugin_gap_parse_ignores_the_configured_lockfile() {
    let malformed = b"GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n";
    let (dir, home) = project("gap_configured", Some(malformed));
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/other.lock"), malformed).unwrap();
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(dir.path().join("lib/a.rb"), "x = 1\n").unwrap();
    for config in [
        "bundler:\n  lockfile: sub/other.lock\n",
        "bundler:\n  lockfile: sub/other.lock\n  auto_detect: false\n",
    ] {
        std::fs::write(dir.path().join(".rigor.yml"), config).unwrap();
        let (_stdout, stderr, _code) = run(dir.path(), home.path(), &["doctor"], &[]);
        let lines = warning_lines(&stderr);
        let other = lines.iter().filter(|l| l.contains("sub/other.lock (")).count();
        assert_eq!((lines.len(), other), (3, 2), "{config:?}: stderr:\n{stderr}");
    }
}

#[test]
fn subcommand_warning_counts_match_the_reference() {
    let (dir, home) = project(
        "subcommands",
        Some(b"GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n"),
    );
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(dir.path().join("lib/a.rb"), "x = 1\n").unwrap();
    std::fs::write(dir.path().join("base.json"), "{\"diagnostics\":[]}").unwrap();
    for (args, want) in [
        (&["annotate", "x.rb"][..], 1),
        (&["type-of", "x.rb:1:1"][..], 2),
        (&["effects"][..], 2),
        (&["diff", "base.json"][..], 2),
        (&["diff", "missing.json"][..], 2),
        (&["lens", "lib/a.rb"][..], 4),
    ] {
        let (_stdout, stderr, _code) = run(dir.path(), home.path(), args, &[]);
        assert_eq!(warning_lines(&stderr).len(), want, "{args:?}: stderr:\n{stderr}");
    }
    // `type-of` fingerprints the configured paths only when they yield a file.
    std::fs::write(dir.path().join(".rigor.yml"), "paths: []\n").unwrap();
    let (_stdout, stderr, _code) = run(dir.path(), home.path(), &["type-of", "x.rb:1:1"], &[]);
    assert_eq!(warning_lines(&stderr).len(), 1, "stderr:\n{stderr}");
}

#[test]
fn bundle_gemfile_tilde_expands_in_the_lockfile_label() {
    let (dir, home) = project(
        "tilde",
        Some(b"GEM\n  specs:\n    foo (1..0)\n"),
    );
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(dir.path().join("lib/a.rb"), "x = 1\n").unwrap();
    let (_stdout, stderr, code) = run(
        dir.path(),
        home.path(),
        &["check", "--no-stats", "x.rb"],
        &[("BUNDLE_GEMFILE", "~/gems.rb")],
    );
    assert_eq!(code, 0, "stderr:\n{stderr}");
    let target = home.path().join("gems.locked");
    let from: Vec<_> = dir.path().components().collect();
    let to: Vec<_> = target.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> =
        std::iter::repeat_n("..".to_string(), from.len() - common).collect();
    parts.extend(to[common..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    let label = parts.join("/");
    let want = format!(
        "rigor: ignoring malformed {} (Bundler::LockfileError: Your lockfile is unreadable. \
         Run `rm {label}` and then `bundle install` to generate a new lockfile. The error \
         occurred while evaluating {label}:3:1)",
        dir.path().join("Gemfile.lock").display()
    );
    assert_eq!(warning_lines(&stderr), [want.as_str(), want.as_str()], "stderr:\n{stderr}");
}
