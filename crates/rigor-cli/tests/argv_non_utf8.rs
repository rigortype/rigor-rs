//! An argument that is not valid UTF-8 never panics the CLI (ADR-0016;
//! upstream #3483). `std::env::args()` panicked on one, so
//! `rigor check $'\xff.rb'` exited 101. The exit codes below are the
//! v0.4.9 reference's: a missing file is 1, a bad option value 64.
#![cfg(unix)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

fn rigor(args: &[&OsStr]) -> (i32, String) {
    let dir = tempfile_dir();
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .args(args)
        .current_dir(&dir)
        .output()
        .expect("run rigor");
    let _ = std::fs::remove_dir_all(&dir);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rigor-argv-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn a_non_utf8_file_argument_is_a_missing_file_not_a_panic() {
    let (code, stderr) = rigor(&[OsStr::new("check"), OsStr::from_bytes(b"\xff.rb")]);
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[test]
fn a_non_utf8_option_value_is_a_usage_error_not_a_panic() {
    let (code, stderr) = rigor(&[OsStr::new("check"), OsStr::from_bytes(b"--format=\xff")]);
    assert_eq!(code, 64, "stderr: {stderr}");
    assert!(stderr.contains("invalid argument: --format="), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[test]
fn a_non_utf8_config_path_is_not_a_panic() {
    let (code, stderr) = rigor(&[OsStr::new("check"), OsStr::from_bytes(b"--config=\xffx")]);
    assert_ne!(code, 101, "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}
