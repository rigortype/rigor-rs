//! Upstream #3837/#3860 — the run-level `rbs.coverage.quarantined-signature`
//! row at the v0.5.1 pin: parse / collision / unresolvable-`use` quarantine
//! files, #3860's text and `project_signature_roots` gate (explicit
//! `signature_paths:` or the auto-discovered `sig/`), severity overrides, the
//! first-5 sample, and the unreadable-file decline.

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
            "rigor-quarantine-{tag}-{}-{}-{n}",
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
        .arg("--no-stats")
        .args(args)
        .output()
        .expect("failed to spawn rigor binary");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn project(tag: &str, yml: Option<&str>, sig_files: &[(&str, &str)], ruby: &str) -> TempDir {
    let dir = TempDir::new(tag);
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    if let Some(yml) = yml {
        fs::write(dir.path().join(".rigor.yml"), yml).unwrap();
    }
    for (name, content) in sig_files {
        let path = dir.path().join("sig").join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    fs::write(dir.path().join("app.rb"), ruby).unwrap();
    dir
}

fn home() -> TempDir {
    TempDir::new("home")
}

#[test]
fn parse_quarantine_row_v049_text_and_sample() {
    let dir = TempDir::new("parse-sample");
    let home = home();
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join(".rigor.yml"),
        "paths: [lib]\nsignature_paths: [sig]\n",
    )
    .unwrap();
    for name in ["a", "b", "c", "d", "e", "f", "g"] {
        fs::write(
            dir.path().join("sig").join(format!("{name}.rbs")),
            "class Broken\n  def x: () ->\n",
        )
        .unwrap();
    }
    fs::write(dir.path().join("sig/fine.rbs"), "class Fine\n  def good: () -> String\nend\n")
        .unwrap();
    fs::write(dir.path().join("app.rb"), "Fine.new.good.upcase\n").unwrap();

    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "warning-only run exits 0; stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        stdout.contains("\"rule\":\"rbs.coverage.quarantined-signature\""),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("\"path\":\".rigor.yml\""),
        "the row lands at the config path; stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("\"severity\":\"warning\""),
        "authored warning; stdout:\n{stdout}"
    );
    let message = concat!(
        "7 project RBS file(s) (under `signature_paths:` or the auto-discovered `sig/`) were ",
        "SKIPPED (unparseable, or duplicated against bundled RBS): sig/a.rbs, sig/b.rbs, ",
        "sig/c.rbs, sig/d.rbs, sig/e.rbs, and 2 more. ",
        "The rest of your RBS environment still loaded, but the types those files declare are ",
        "absent — calls into them read `Dynamic[top]`, so this run is quieter than it should be, ",
        "not cleaner. Fix the parse error(s) or remove the conflicting declaration(s) ",
        "(`rbs validate`) to restore that coverage."
    );
    assert!(
        stdout.contains(message),
        "expected v0.5.1 text with the first-5 sample; stdout:\n{stdout}"
    );
}

#[test]
fn unresolvable_wildcard_use_row_and_no_call_rows() {
    let dir = project(
        "use-row",
        Some("paths: [lib]\nsignature_paths: [sig]\n"),
        &[(
            "nope.rbs",
            "use Nope::*\nclass Qd\n  def good: () -> Integer\nend\n",
        )],
        "Qd.new.good.succ\nQd.new.bad\n",
    );
    let home = home();
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        stdout.contains("\"rule\":\"rbs.coverage.quarantined-signature\""),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("sig/nope.rbs"), "stdout:\n{stdout}");
    assert!(
        !stdout.contains("call.undefined-method"),
        "the quarantined class reads Dynamic, no call rows; stdout:\n{stdout}"
    );
}

#[test]
fn severity_overrides_and_reject_unparseable_signatures() {
    let home = home();
    // `severity_overrides:` promotes the authored warning to an error.
    let dir = project(
        "severity-override",
        Some(
            "paths: [lib]\nsignature_paths: [sig]\nseverity_overrides:\n  \
             rbs.coverage.quarantined-signature: error\n",
        ),
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
        "x = 1\n",
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 1, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        stdout.contains("\"rule\":\"rbs.coverage.quarantined-signature\"")
            && stdout.contains("\"severity\":\"error\""),
        "stdout:\n{stdout}"
    );

    // `reject-unparseable-signatures` promotes the same row to an error.
    let dir = project(
        "bleeding-edge",
        Some(
            "paths: [lib]\nsignature_paths: [sig]\nbleeding_edge:\n  - reject-unparseable-signatures\n",
        ),
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
        "x = 1\n",
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 1, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        stdout.contains("\"rule\":\"rbs.coverage.quarantined-signature\"")
            && stdout.contains("\"severity\":\"error\""),
        "stdout:\n{stdout}"
    );

    // `disable:` does not reach a run-level row.
    let dir = project(
        "disable",
        Some(
            "paths: [lib]\nsignature_paths: [sig]\ndisable:\n  - rbs.coverage.quarantined-signature\n",
        ),
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
        "x = 1\n",
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        stdout.contains("\"rule\":\"rbs.coverage.quarantined-signature\""),
        "disable: must not filter the run-level row; stdout:\n{stdout}"
    );
}

#[test]
fn declines_when_signature_file_is_unreadable() {
    let dir = TempDir::new("unreadable");
    let home = home();
    fs::create_dir_all(dir.path().join("sig")).unwrap();
    fs::write(
        dir.path().join(".rigor.yml"),
        "paths: [lib]\nsignature_paths: [sig]\n",
    )
    .unwrap();
    fs::write(dir.path().join("sig/broken.rbs"), "class Broken\n  def x: () ->\n").unwrap();
    fs::write(dir.path().join("sig/bad_utf8.rbs"), [0xff, 0xfe, 0x00]).unwrap();
    fs::write(dir.path().join("app.rb"), "x = 1\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        !stdout.contains("rbs.coverage.quarantined-signature"),
        "an unreadable signature file declines the row; stdout:\n{stdout}"
    );
}

#[test]
fn fires_on_auto_discovered_sig_and_declines_on_non_exact_environment() {
    let home = home();
    // Auto-discovered `sig/` with no declared `signature_paths:`: the v0.5.1
    // gate is `project_signature_roots`, which includes the auto-discovered dir.
    let dir = project(
        "auto-sig",
        None,
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
        "x = 1\n",
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        stdout.contains("rbs.coverage.quarantined-signature"),
        "auto-discovered sig/ is a project signature root at v0.5.1; stdout:\n{stdout}"
    );

    // An explicit empty `signature_paths: []` has no project root: no row.
    let dir = project(
        "empty-sig",
        Some("paths: [lib]\nsignature_paths: []\n"),
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
        "x = 1\n",
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        !stdout.contains("rbs.coverage.quarantined-signature"),
        "an empty signature_paths: has no project signature root; stdout:\n{stdout}"
    );

    // A declared `libraries:` changes the reference's RBS environment; decline.
    let dir = project(
        "libraries",
        Some("paths: [lib]\nsignature_paths: [sig]\nlibraries:\n  - webrick\n"),
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
        "x = 1\n",
    );
    let (stdout, stderr, code) = check(dir.path(), home.path(), &["--format", "json", "app.rb"]);
    assert_eq!(code, 0, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(
        !stdout.contains("rbs.coverage.quarantined-signature"),
        "declared libraries: declines the row; stdout:\n{stdout}"
    );
}
