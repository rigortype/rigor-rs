//! An argument that is not valid UTF-8 never panics the CLI and is echoed as
//! its raw bytes (ADR-0016; upstream #3483). The expected outputs below are
//! the v0.4.9 reference's, measured in a fresh cwd with three runs each:
//! a missing file is exit 1 and echoes the raw byte, a bad option value is 64
//! with the raw token, a missing `--config` is 64 with the raw value. The
//! reference's JSON writer raises `JSON::GeneratorError` on a non-UTF-8 path;
//! rigor-rs adjudicates that safely (valid JSON, U+FFFD in the path field, no
//! crash — ADR-0011).
#![cfg(unix)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rigor-argv-{}-{}-{n}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Run {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run(dir: &Path, args: &[&OsStr], envs: &[(&str, &str)]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rigor"));
    // Keep the run independent of the runner environment: on GitHub Actions
    // `GITHUB_ACTIONS=true` makes `check` append a workflow-annotation line to
    // stderr (ADR-51 WD7). `RIGOR_CI_DETECT=0` is the same seam the other CLI
    // integration tests use.
    cmd.env("RIGOR_CI_DETECT", "0");
    cmd.args(args).current_dir(dir);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run rigor");
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: out.stderr,
    }
}

fn rigor(args: &[&OsStr]) -> Run {
    let dir = TempDir::new();
    run(dir.path(), args, &[])
}

fn no_panic(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    assert!(!text.contains("panicked"), "stderr: {text}");
    text.into_owned()
}

fn raw_name(bytes: &[u8]) -> &OsStr {
    OsStr::from_bytes(bytes)
}

/// Create a file whose name is not UTF-8. macOS's filesystem rejects such a
/// name (EILSEQ), so the existing-file rows can only run where the kernel
/// accepts it (Linux CI); the missing-file rows run everywhere.
fn try_write_raw(dir: &Path, name: &[u8], content: &[u8]) -> bool {
    std::fs::write(dir.join(raw_name(name)), content).is_ok()
}

#[test]
fn a_non_utf8_missing_file_is_echoed_as_raw_bytes() {
    // Measured reference stdout (v0.4.9):
    //   \xff.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n
    let run = rigor(&[OsStr::new("check"), raw_name(b"\xff.rb")]);
    assert_eq!(run.code, 1, "stderr: {}", no_panic(&run.stderr));
    assert_eq!(
        run.stdout,
        b"\xff.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n"
    );
}

#[test]
fn a_non_utf8_option_value_echoes_the_raw_token() {
    // Reference: `invalid argument: --format=\xff\n`, exit 64.
    let run = rigor(&[OsStr::new("check"), raw_name(b"--format=\xff")]);
    assert_eq!(run.code, 64);
    assert_eq!(run.stdout, b"");
    assert_eq!(run.stderr, b"invalid argument: --format=\xff\n");
}

#[test]
fn a_non_utf8_config_path_echoes_the_raw_value() {
    // Reference: `rigor: config file not found: \xffx\n`, exit 64.
    let dir = TempDir::new();
    std::fs::write(dir.path().join("a.rb"), b"x = 1\n").unwrap();
    let run = run(
        dir.path(),
        &[
            OsStr::new("check"),
            raw_name(b"--config=\xffx"),
            OsStr::new("a.rb"),
        ],
        &[],
    );
    assert_eq!(run.code, 64);
    assert_eq!(run.stdout, b"");
    assert_eq!(run.stderr, b"rigor: config file not found: \xffx\n");
}

#[test]
fn a_non_utf8_path_in_ci_formats_is_echoed_as_raw_bytes() {
    // Reference stdout for `check --no-stats --format=F \xff.rb`, measured.
    let cases: &[(&str, &[u8])] = &[
        (
            "github",
            b"::error file=\xff.rb,line=1,col=1::no such file or directory\n",
        ),
        (
            "checkstyle",
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<checkstyle>\n  <file name=\"\xff.rb\">\n    <error line=\"1\" column=\"1\" severity=\"error\" message=\"no such file or directory\" />\n  </file>\n</checkstyle>\n",
        ),
        (
            "junit",
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"rigor\" tests=\"1\" failures=\"1\">\n  <testcase name=\"\xff.rb:1:1\" classname=\"rigor\">\n    <failure type=\"error\" message=\"no such file or directory\" />\n  </testcase>\n</testsuite>\n",
        ),
        (
            "teamcity",
            b"##teamcity[inspectionType id='rigor' name='rigor' category='rigor' description='Rigor inspection']\n##teamcity[inspection typeId='rigor' message='no such file or directory' file='\xff.rb' line='1' SEVERITY='ERROR']\n",
        ),
    ];
    for (format, expected) in cases {
        let fmt = format!("--format={format}");
        let run = rigor(&[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new(&fmt),
            raw_name(b"\xff.rb"),
        ]);
        assert_eq!(run.code, 1, "{format}: stderr {}", no_panic(&run.stderr));
        assert_eq!(run.stdout, *expected, "{format}");
        assert_eq!(run.stderr, b"", "{format}");
    }
}

#[test]
fn a_non_utf8_json_path_is_safe_json_not_a_crash() {
    // The reference's `JSON.pretty_generate` raises `JSON::GeneratorError`
    // (exit 1, stderr backtrace, no stdout) for this path. rigor-rs
    // adjudicates safely (ADR-0011): valid JSON, U+FFFD in the path field.
    let run = rigor(&[
        OsStr::new("check"),
        OsStr::new("--no-stats"),
        OsStr::new("--format=json"),
        raw_name(b"\xff.rb"),
    ]);
    assert_eq!(run.code, 1, "stderr: {}", no_panic(&run.stderr));
    assert_eq!(run.stderr, b"");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&run.stdout)
        .unwrap_or_else(|e| panic!("valid JSON: {e}; stdout={:?}", run.stdout));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "\u{FFFD}.rb");
    assert_eq!(rows[0]["message"], "no such file or directory");
}

#[test]
fn a_non_utf8_existing_file_is_read_and_echoed_raw() {
    let dir = TempDir::new();
    if !try_write_raw(dir.path(), b"\xff.rb", b"1.upcase\n") {
        // macOS's filesystem rejects non-UTF-8 file names; Linux CI runs this.
        return;
    }
    let text = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            raw_name(b"\xff.rb"),
        ],
        &[],
    );
    assert_eq!(text.code, 1, "stderr: {}", no_panic(&text.stderr));
    assert_eq!(
        text.stdout,
        b"\xff.rb:1:3: error: undefined method `upcase' for 1 [call.undefined-method]\n\n1 error(s) in 1 file(s)\n"
    );
    assert_eq!(text.stderr, b"");

    // The reference crashes in its JSON writer once it has read the file
    // (JSON::GeneratorError); the port returns valid JSON with the path
    // decoded lossily and the real diagnostic row.
    let json = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new("--format=json"),
            raw_name(b"\xff.rb"),
        ],
        &[],
    );
    assert_eq!(json.code, 1, "stderr: {}", no_panic(&json.stderr));
    assert_eq!(json.stderr, b"");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&json.stdout)
        .unwrap_or_else(|e| panic!("valid JSON: {e}; stdout={:?}", json.stdout));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "\u{FFFD}.rb");
    assert_eq!(rows[0]["line"], 1);
    assert_eq!(rows[0]["column"], 3);
    assert_eq!(rows[0]["rule"], "call.undefined-method");
    assert!(rows[0]["message"].as_str().unwrap().contains("upcase"));
}

#[test]
fn lc_all_c_utf8_path_still_reads_the_file() {
    // Reference: `LC_ALL=C rigor check --no-stats 日本.rb` reads the file and
    // echoes its UTF-8 path bytes. (The reference's JSON envelope shape is a
    // separate, pre-existing ADR-0030 difference; the path bytes and row
    // tuple match.)
    let dir = TempDir::new();
    std::fs::write(dir.path().join("日本.rb"), b"1.upcase\n").unwrap();
    let env = [("LC_ALL", "C"), ("LANG", "C")];
    let text = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new("日本.rb"),
        ],
        &env,
    );
    assert_eq!(text.code, 1, "stderr: {}", no_panic(&text.stderr));
    assert_eq!(
        text.stdout,
        "日本.rb:1:3: error: undefined method `upcase' for 1 [call.undefined-method]\n\n1 error(s) in 1 file(s)\n"
            .as_bytes()
    );
    assert_eq!(text.stderr, b"");

    let json = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new("--format=json"),
            OsStr::new("日本.rb"),
        ],
        &env,
    );
    assert_eq!(json.code, 1, "stderr: {}", no_panic(&json.stderr));
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&json.stdout)
        .unwrap_or_else(|e| panic!("valid JSON: {e}; stdout={:?}", json.stdout));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "日本.rb");
    assert_eq!(rows[0]["rule"], "call.undefined-method");
}

#[test]
fn a_plain_missing_file_still_matches_the_reference_control() {
    // Must-still-match control for the path-error rendering: the reference
    // appends no rule bracket for a ruleless path error.
    let run = rigor(&[OsStr::new("check"), OsStr::new("--no-stats"), OsStr::new("gone.rb")]);
    assert_eq!(run.code, 1);
    assert_eq!(
        run.stdout,
        b"gone.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n"
    );
    assert_eq!(run.stderr, b"");
}
