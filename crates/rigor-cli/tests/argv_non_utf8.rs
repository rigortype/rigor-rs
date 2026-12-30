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
    // stdout (ADR-51 WD7). Clear every CI-detector variable and disable
    // auto-detection with the same seam the other CLI integration tests use;
    // the CI-detection tests opt back in through `envs`.
    for var in [
        "GITHUB_ACTIONS",
        "GITLAB_CI",
        "TEAMCITY_VERSION",
        "CIRCLECI",
        "JENKINS_URL",
        "TRAVIS",
        "APPVEYOR",
        "TF_BUILD",
        "BITBUCKET_BUILD_NUMBER",
        "BUILDKITE",
        "DRONE",
        "SEMAPHORE",
        "CI_NAME",
        "CI",
    ] {
        cmd.env_remove(var);
    }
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

fn rigor_with(args: &[&OsStr], envs: &[(&str, &str)]) -> Run {
    let dir = TempDir::new();
    run(dir.path(), args, envs)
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

#[test]
fn ci_auto_detected_annotations_echo_raw_path_bytes() {
    // Measured reference stdout (v0.4.9) for `GITHUB_ACTIONS=true check
    // --no-stats $'\xff.rb'`: the text result followed by the auto-emitted
    // GitHub annotation, raw `ff` in the path.
    let github = rigor_with(
        &[OsStr::new("check"), OsStr::new("--no-stats"), raw_name(b"\xff.rb")],
        &[("RIGOR_CI_DETECT", "1"), ("GITHUB_ACTIONS", "true")],
    );
    assert_eq!(github.code, 1, "stderr: {}", no_panic(&github.stderr));
    assert_eq!(
        github.stdout,
        b"\xff.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n::error file=\xff.rb,line=1,col=1::no such file or directory\n"
    );
    assert_eq!(github.stderr, b"");

    // Measured reference stdout for `TEAMCITY_VERSION=1 check --no-stats
    // $'\xff.rb'`: the TeamCity inspection carries raw `ff`.
    let teamcity = rigor_with(
        &[OsStr::new("check"), OsStr::new("--no-stats"), raw_name(b"\xff.rb")],
        &[("RIGOR_CI_DETECT", "1"), ("TEAMCITY_VERSION", "1")],
    );
    assert_eq!(teamcity.code, 1, "stderr: {}", no_panic(&teamcity.stderr));
    assert_eq!(
        teamcity.stdout,
        b"\xff.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n##teamcity[inspectionType id='rigor' name='rigor' category='rigor' description='Rigor inspection']\n##teamcity[inspection typeId='rigor' message='no such file or directory' file='\xff.rb' line='1' SEVERITY='ERROR']\n"
    );
    assert_eq!(teamcity.stderr, b"");

    // Must-still-match controls: --no-ci-detect suppresses the annotation;
    // an ordinary UTF-8 path still renders normally; a clean run emits no
    // annotation at all.
    let suppressed = rigor_with(
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new("--no-ci-detect"),
            raw_name(b"\xff.rb"),
        ],
        &[("RIGOR_CI_DETECT", "1"), ("GITHUB_ACTIONS", "true")],
    );
    assert_eq!(suppressed.code, 1);
    assert_eq!(
        suppressed.stdout,
        b"\xff.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n"
    );
    let utf8 = rigor_with(
        &[OsStr::new("check"), OsStr::new("--no-stats"), OsStr::new("gone.rb")],
        &[("RIGOR_CI_DETECT", "1"), ("GITHUB_ACTIONS", "true")],
    );
    assert_eq!(utf8.code, 1);
    assert_eq!(
        utf8.stdout,
        b"gone.rb:1:1: error: no such file or directory\n\n1 error(s) in 1 file(s)\n::error file=gone.rb,line=1,col=1::no such file or directory\n"
    );
    let dir = TempDir::new();
    std::fs::write(dir.path().join("a.rb"), b"x = 1\n").unwrap();
    let clean = run(
        dir.path(),
        &[OsStr::new("check"), OsStr::new("--no-stats"), OsStr::new("a.rb")],
        &[("RIGOR_CI_DETECT", "1"), ("GITHUB_ACTIONS", "true")],
    );
    assert_eq!(clean.code, 0);
    assert_eq!(clean.stdout, b"No diagnostics\n");
    assert_eq!(clean.stderr, b"");
}

#[test]
fn post_parse_fail_on_validation_echoes_raw_value_bytes() {
    let dir = TempDir::new();
    std::fs::write(dir.path().join("a.rb"), b"x = 1\n").unwrap();

    // Measured reference stderr (v0.4.9), exit 64, both inline and separate.
    for args in [
        vec![OsStr::new("check"), raw_name(b"--fail-on=\xff"), OsStr::new("a.rb")],
        vec![OsStr::new("check"), OsStr::new("--fail-on"), raw_name(b"\xff"), OsStr::new("a.rb")],
    ] {
        let run = run(dir.path(), &args, &[]);
        assert_eq!(run.code, 64);
        assert_eq!(run.stdout, b"");
        assert_eq!(
            run.stderr,
            b"rigor: invalid --fail-on value: \xff (expected error, warning, or info)\n"
        );
    }

    // The reference's `.downcase` folds ASCII on a binary string (preserving
    // the raw byte) and Unicode on a valid UTF-8 string.
    let mixed = run(
        dir.path(),
        &[OsStr::new("check"), raw_name(b"--fail-on=\xffERROR"), OsStr::new("a.rb")],
        &[],
    );
    assert_eq!(mixed.code, 64);
    assert_eq!(
        mixed.stderr,
        b"rigor: invalid --fail-on value: \xfferror (expected error, warning, or info)\n"
    );
    let utf8 = run(
        dir.path(),
        &[OsStr::new("check"), raw_name("--fail-on=É".as_bytes()), OsStr::new("a.rb")],
        &[],
    );
    assert_eq!(utf8.code, 64);
    assert_eq!(
        utf8.stderr,
        "rigor: invalid --fail-on value: é (expected error, warning, or info)\n".as_bytes()
    );

    // Must-still-match controls: an ordinary invalid value keeps its message;
    // a valid (case-folded) value is accepted.
    let bogus = run(
        dir.path(),
        &[OsStr::new("check"), OsStr::new("--fail-on=bogus"), OsStr::new("a.rb")],
        &[],
    );
    assert_eq!(bogus.code, 64);
    assert_eq!(
        bogus.stderr,
        b"rigor: invalid --fail-on value: bogus (expected error, warning, or info)\n"
    );
    let valid = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new("--fail-on=ERROR"),
            OsStr::new("a.rb"),
        ],
        &[],
    );
    assert_eq!(valid.code, 0);
    assert_eq!(valid.stdout, b"No diagnostics\n");
    assert_eq!(valid.stderr, b"");

    // The other post-parse argv echo in `cmd_check`: the reference's
    // `--tmp-file #{tmp.inspect}` uses Ruby's binary-string inspect (`\xFF`).
    let tmp = run(
        dir.path(),
        &[
            OsStr::new("check"),
            raw_name(b"--tmp-file=\xff"),
            OsStr::new("--instead-of=a.rb"),
        ],
        &[],
    );
    assert_eq!(tmp.code, 64);
    assert_eq!(tmp.stdout, b"");
    assert_eq!(
        tmp.stderr,
        b"--tmp-file \"\\xFF\": no such file or not readable\n"
    );
    let tmp_utf8 = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--tmp-file=missing.rb"),
            OsStr::new("--instead-of=a.rb"),
        ],
        &[],
    );
    assert_eq!(tmp_utf8.code, 64);
    assert_eq!(
        tmp_utf8.stderr,
        b"--tmp-file \"missing.rb\": no such file or not readable\n"
    );
}

#[test]
fn a_non_utf8_existing_config_file_is_loaded() {
    let dir = TempDir::new();
    // macOS's filesystem rejects non-UTF-8 file names; Linux CI runs this.
    let config = b"disable:\n  - call.undefined-method\n";
    if !try_write_raw(dir.path(), b"\xff.yml", config) {
        return;
    }
    std::fs::write(dir.path().join("a.rb"), b"1.upcase\n").unwrap();
    let raw = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            raw_name(b"--config=\xff.yml"),
            OsStr::new("a.rb"),
        ],
        &[],
    );
    assert_eq!(raw.code, 0, "stderr: {}", no_panic(&raw.stderr));
    assert_eq!(raw.stdout, b"No diagnostics\n");
    assert_eq!(raw.stderr, b"");

    // Must-still-match control: the same config under a UTF-8 name.
    std::fs::write(dir.path().join("c.yml"), config).unwrap();
    let utf8 = run(
        dir.path(),
        &[
            OsStr::new("check"),
            OsStr::new("--no-stats"),
            OsStr::new("--config=c.yml"),
            OsStr::new("a.rb"),
        ],
        &[],
    );
    assert_eq!(utf8.code, 0, "stderr: {}", no_panic(&utf8.stderr));
    assert_eq!(utf8.stdout, b"No diagnostics\n");
    assert_eq!(utf8.stderr, b"");
}

#[test]
fn a_non_utf8_unknown_command_is_echoed_as_raw_bytes() {
    // Reference: `Unknown command: \xff\n` followed by the top-level help,
    // exit 64. Compare the help tail byte-for-byte against the UTF-8 control.
    let raw = rigor(&[raw_name(b"\xff")]);
    assert_eq!(raw.code, 64);
    assert_eq!(raw.stdout, b"");
    let control = rigor(&[OsStr::new("bogus")]);
    assert_eq!(control.code, 64);
    let tail = control
        .stderr
        .strip_prefix(b"Unknown command: bogus\n")
        .expect("control prefix");
    let mut expected = b"Unknown command: \xff\n".to_vec();
    expected.extend_from_slice(tail);
    assert_eq!(raw.stderr, expected);

    // A near match keeps the DidYouMean suggestion (measured for `chec\xff`
    // and `\xffheck`: both suggest `check`).
    let near = rigor(&[raw_name(b"chec\xff")]);
    let near_control = rigor(&[OsStr::new("chec")]);
    let near_tail = near_control
        .stderr
        .strip_prefix(b"Unknown command: chec\n")
        .expect("control prefix");
    assert!(near_tail.starts_with(b"Did you mean `rigor check`?\n"));
    let mut expected_near = b"Unknown command: chec\xff\n".to_vec();
    expected_near.extend_from_slice(near_tail);
    assert_eq!(near.code, 64);
    assert_eq!(near.stderr, expected_near);
    let near2 = rigor(&[raw_name(b"\xffheck")]);
    let mut expected_near2 = b"Unknown command: \xffheck\n".to_vec();
    expected_near2.extend_from_slice(near_tail);
    assert_eq!(near2.code, 64);
    assert_eq!(near2.stderr, expected_near2);

    // The help command echoes a raw topic and raw extra words too.
    let help_topic = rigor(&[OsStr::new("help"), raw_name(b"\xff")]);
    assert_eq!(help_topic.code, 64);
    assert_eq!(help_topic.stderr, expected);
    let help_extra = rigor(&[OsStr::new("help"), OsStr::new("check"), raw_name(b"\xff")]);
    assert_eq!(help_extra.code, 64);
    assert_eq!(help_extra.stderr, b"rigor help takes one command, got: check \xff\n");
    let help_option = rigor(&[OsStr::new("help"), raw_name(b"--\xff")]);
    assert_eq!(help_option.code, 64);
    assert_eq!(help_option.stderr, b"invalid option: --\xff\n");
    let help_format = rigor(&[OsStr::new("help"), raw_name(b"--format=\xff")]);
    assert_eq!(help_format.code, 64);
    assert_eq!(help_format.stderr, b"invalid argument: --format=\xff\n");
}
