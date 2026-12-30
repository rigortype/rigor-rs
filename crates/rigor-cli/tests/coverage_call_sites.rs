//! Issue #1408 (v0.4.9, upstream #3356): `rigor coverage` reports call-site
//! totals (`call_sites`, `dynamic_call_count`, `dynamic_call_ratio` in JSON;
//! two summary lines in text). Expected outputs below are the pinned v0.4.9
//! oracle's stdout, captured in a fresh cwd.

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

fn coverage(cwd: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(cwd)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env_remove("RIGOR_RUBY")
        .env_remove("POSIXLY_CORRECT")
        .arg("coverage")
        .args(args)
        .output()
        .expect("failed to spawn rigor binary");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
        out.status.code().unwrap_or(-1),
    )
}

const TEXT: &str = "\
Type coverage: 1 file
  - a.rb

Summary:
  files processed:      1
  parse errors:         0
  expressions typed:    10
  precise:              5 (50.0%)
  dynamic (opaque):     5 (50.0%)
  precision ratio:      50.0%
  call sites:           4
  dynamic call sites:   3 (75.0%)

Tier breakdown:
  constant                                   4 (40.0%)
  shaped (Tuple/Hash/Range/generic)          1 (10.0%)
  dynamic — opaque (untyped)                 5 (50.0%)

";

const JSON: &str = r#"{
  "schema_version": 1,
  "mode": "precision",
  "summary": {
    "files_processed": 1,
    "parse_errors": 0,
    "expressions_typed": 10,
    "precise_count": 5,
    "precise_ratio": 0.5,
    "dynamic_opaque_count": 5,
    "dynamic_opaque_ratio": 0.5,
    "dynamic_specific_count": 0,
    "dynamic_specific_ratio": 0.0,
    "call_sites": 4,
    "dynamic_call_count": 3,
    "dynamic_call_ratio": 0.75
  },
  "by_tier": {
    "constant": {
      "count": 4,
      "ratio": 0.4
    },
    "nominal": {
      "count": 0,
      "ratio": 0.0
    },
    "shaped": {
      "count": 1,
      "ratio": 0.1
    },
    "refined": {
      "count": 0,
      "ratio": 0.0
    },
    "bot": {
      "count": 0,
      "ratio": 0.0
    },
    "dynamic_specific": {
      "count": 0,
      "ratio": 0.0
    },
    "dynamic_top": {
      "count": 5,
      "ratio": 0.5
    },
    "top": {
      "count": 0,
      "ratio": 0.0
    }
  },
  "by_file": [
    {
      "file": "a.rb",
      "expressions_typed": 10,
      "precise_count": 5,
      "precise_ratio": 0.5,
      "dynamic_opaque_count": 5,
      "dynamic_opaque_ratio": 0.5,
      "call_sites": 4,
      "dynamic_call_count": 3,
      "by_tier": {
        "constant": {
          "count": 4,
          "ratio": 0.4
        },
        "nominal": {
          "count": 0,
          "ratio": 0.0
        },
        "shaped": {
          "count": 1,
          "ratio": 0.1
        },
        "refined": {
          "count": 0,
          "ratio": 0.0
        },
        "bot": {
          "count": 0,
          "ratio": 0.0
        },
        "dynamic_specific": {
          "count": 0,
          "ratio": 0.0
        },
        "dynamic_top": {
          "count": 5,
          "ratio": 0.5
        },
        "top": {
          "count": 0,
          "ratio": 0.0
        }
      }
    }
  ],
  "parse_errors": []
}
"#;

#[test]
fn call_sites_text_json_and_exit_codes_match_reference() {
    let dir = TempDir::new("cov-call-sites");
    fs::write(dir.path().join("a.rb"), "x = [1].first\ny = foo(x)\np y.to_s\n").unwrap();

    let (stdout, stderr, code) = coverage(dir.path(), &["a.rb"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stderr, "");
    assert_eq!(stdout, TEXT);

    let (stdout, stderr, code) = coverage(dir.path(), &["--format", "json", "a.rb"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stderr, "");
    assert_eq!(stdout, JSON);

    let (_, _, code) = coverage(dir.path(), &["--threshold", "0.7", "a.rb"]);
    assert_eq!(code, 1);
    let (_, _, code) = coverage(dir.path(), &["--threshold", "0.5", "a.rb"]);
    assert_eq!(code, 0);
}

#[test]
fn zero_call_sites_prints_no_percentage() {
    let dir = TempDir::new("cov-no-calls");
    fs::write(dir.path().join("a.rb"), "x = 1\n").unwrap();
    let (stdout, stderr, code) = coverage(dir.path(), &["a.rb"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stderr, "");
    assert!(stdout.contains("  call sites:           0\n"));
    assert!(stdout.contains("  dynamic call sites:   0\n"));

    let (stdout, _, _) = coverage(dir.path(), &["--format", "json", "a.rb"]);
    assert!(stdout.contains("    \"call_sites\": 0,\n"));
    assert!(stdout.contains("    \"dynamic_call_count\": 0,\n"));
    assert!(stdout.contains("    \"dynamic_call_ratio\": 0.0\n"));
    assert!(stdout.contains("      \"call_sites\": 0,\n"));
    assert!(stdout.contains("      \"dynamic_call_count\": 0,\n"));
}

#[test]
fn issue_sample_call_site_total_matches_reference() {
    // Issue #1408's sample: both engines count 4 call sites, and after issue
    // #1454 both type the implicit-self `puts` as `Constant[nil]` via the RBS
    // literal return, so the dynamic call count matches too.
    let dir = TempDir::new("cov-issue-sample");
    fs::write(
        dir.path().join("a.rb"),
        "x = [1].first\ny = foo(x)\nputs y.to_s\n",
    )
    .unwrap();
    let (stdout, stderr, code) = coverage(dir.path(), &["a.rb"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stderr, "");
    assert!(stdout.contains("  precise:              6 (60.0%)\n"));
    assert!(stdout.contains("  call sites:           4\n"));
    assert!(stdout.contains("  dynamic call sites:   2 (50.0%)\n"));
}

#[test]
fn rbs_literal_returns_and_string_new_match_reference() {
    // Issue #1454's rows (excluding the must-still-match controls): every
    // expression is precise on the pinned v0.4.9 oracle — 13 constant + 4
    // nominal, 8 call sites, 0 dynamic call sites.
    let dir = TempDir::new("cov-issue-1454");
    fs::write(
        dir.path().join("a.rb"),
        "puts 1\nputs\nprint 1\nwarn 1\nprintf \"%s\", 1\nKernel.puts 1\nsrand(1)\nString.new\n",
    )
    .unwrap();
    let (stdout, stderr, code) = coverage(dir.path(), &["a.rb"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stderr, "");
    assert!(stdout.contains("  expressions typed:    17\n"));
    assert!(stdout.contains("  precise:              17 (100.0%)\n"));
    assert!(stdout.contains("  call sites:           8\n"));
    assert!(stdout.contains("  dynamic call sites:   0 (0.0%)\n"));
    assert!(stdout.contains("  constant                                  13 (76.5%)\n"));
    assert!(stdout.contains("  nominal                                    4 (23.5%)\n"));
}
