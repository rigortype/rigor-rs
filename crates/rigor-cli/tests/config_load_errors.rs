//! Issue #1407 (v0.4.9, upstream #3466/#3484): configuration load errors are
//! `rigor:` usage errors with exit 64 on the reference. Every row and control
//! below was probed on the pinned v0.4.9 oracle.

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
        let path = path.canonicalize().expect("canonicalize temp dir");
        let dir = TempDir(path);
        fs::write(dir.path().join("a.rb"), "x = 1\n").expect("write a.rb");
        dir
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

fn check(cwd: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(cwd)
        .env("RIGOR_NO_RUBY", "1")
        .env("RIGOR_CI_DETECT", "0")
        .env_remove("RIGOR_RUBY")
        .env_remove("POSIXLY_CORRECT")
        .arg("check")
        .args(args)
        .output()
        .expect("failed to spawn rigor binary");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
        out.status.code().unwrap_or(-1),
    )
}

fn assert_fatal(dir: &TempDir, args: &[&str], expected_stderr: &str) {
    let (stdout, stderr, code) = check(dir.path(), args);
    assert_eq!(code, 64, "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stderr, expected_stderr);
    assert_eq!(stdout, "");
}

#[test]
fn include_is_a_directory_is_a_usage_error() {
    let dir = TempDir::new("cfg-inc-dir");
    fs::create_dir(dir.path().join("inc")).unwrap();
    fs::write(dir.path().join(".rigor.yml"), "includes: [inc]\n").unwrap();
    let expected = format!(
        "rigor: include is a directory: \"inc\" (referenced from {})\n",
        dir.path().display()
    );
    assert_fatal(&dir, &["--no-stats", "a.rb"], &expected);
}

#[cfg(unix)]
#[test]
fn include_not_readable_is_a_usage_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("cfg-inc-unreadable");
    let inc = dir.path().join("inc.yml");
    fs::write(&inc, "paths: [lib]\n").unwrap();
    fs::set_permissions(&inc, fs::Permissions::from_mode(0o000)).unwrap();
    fs::write(dir.path().join(".rigor.yml"), "includes: [inc.yml]\n").unwrap();
    let expected = format!(
        "rigor: include not readable: \"inc.yml\" (referenced from {})\n",
        dir.path().display()
    );
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "a.rb"]);
    let _ = fs::set_permissions(&inc, fs::Permissions::from_mode(0o644));
    assert_eq!(code, 64, "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stderr, expected);
    assert_eq!(stdout, "");
}

#[test]
fn discovered_config_path_is_a_directory_is_a_usage_error() {
    let dir = TempDir::new("cfg-dir-discovered");
    fs::create_dir(dir.path().join(".rigor.yml")).unwrap();
    assert_fatal(
        &dir,
        &["--no-stats", "a.rb"],
        "rigor: config path is a directory: .rigor.yml\n",
    );
}

#[test]
fn doctor_discovered_config_path_dir_is_a_usage_error() {
    let dir = TempDir::new("cfg-dir-doctor");
    fs::create_dir(dir.path().join(".rigor.yml")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rigor"))
        .current_dir(dir.path())
        .env_remove("RIGOR_RUBY")
        .env_remove("POSIXLY_CORRECT")
        .arg("doctor")
        .output()
        .expect("failed to spawn rigor binary");
    assert_eq!(out.status.code(), Some(64));
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "rigor: config path is a directory: .rigor.yml\n"
    );
}

#[test]
fn yaml_aliases_are_a_usage_error() {
    let dir = TempDir::new("cfg-alias");
    let cfg = dir.path().join(".rigor.yml");
    let expected = format!(
        "rigor: {}: YAML aliases are not allowed in a Rigor configuration\n",
        cfg.display()
    );
    for yaml in [
        "a: &x [lib]\npaths: *x\n",
        "a: &x {paths: [lib]}\n<<: *x\n",
    ] {
        fs::write(&cfg, yaml).unwrap();
        assert_fatal(&dir, &["--no-stats", "a.rb"], &expected);
    }
}

#[test]
fn disallowed_yaml_class_is_a_usage_error() {
    let dir = TempDir::new("cfg-disallowed");
    let cfg = dir.path().join(".rigor.yml");
    for (yaml, class) in [
        ("paths: !ruby/object:Object {}\n", "Object"),
        ("paths: :sym\n", "Symbol"),
    ] {
        fs::write(&cfg, yaml).unwrap();
        let expected = format!(
            "rigor: {}: YAML value not allowed in a Rigor configuration: \
             Tried to load unspecified class: {class}\n",
            cfg.display()
        );
        assert_fatal(&dir, &["--no-stats", "a.rb"], &expected);
    }
}

#[test]
fn nul_bytes_in_values_and_keys_are_usage_errors() {
    let dir = TempDir::new("cfg-nul");
    let cfg = dir.path().join(".rigor.yml");
    for (yaml, key) in [
        ("paths: [\"a\\0b\"]\n", "paths[0]"),
        ("plugins: [\"a\\0b\"]\n", "plugins[0]"),
        ("\"pa\\0ths\": [.]\n", "pa\\0ths"),
    ] {
        fs::write(&cfg, yaml).unwrap();
        let expected = format!(
            "rigor: config key `{key}` contains a NUL byte: {}\n",
            cfg.display()
        );
        assert_fatal(&dir, &["--no-stats", "a.rb"], &expected);
    }
}

#[test]
fn nul_in_include_is_include_not_found() {
    let dir = TempDir::new("cfg-nul-inc");
    fs::write(dir.path().join(".rigor.yml"), "includes: [\"a\\0b.yml\"]\n").unwrap();
    let expected = format!(
        "rigor: include not found: \"a\\u0000b.yml\" (referenced from {})\n",
        dir.path().display()
    );
    assert_fatal(&dir, &["--no-stats", "a.rb"], &expected);
}

#[test]
fn utf16_bom_config_loads() {
    let dir = TempDir::new("cfg-utf16-bom");
    let cfg = dir.path().join(".rigor.yml");
    // LE with a diagnostic-producing file: the config loads and the check runs.
    let mut le = vec![0xFF, 0xFE];
    for unit in "paths: [lib]\n".encode_utf16() {
        le.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&cfg, le).unwrap();
    fs::write(dir.path().join("a.rb"), "\"a\".lenght\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "a.rb"]);
    assert_eq!(code, 1, "stdout={stdout:?} stderr={stderr:?}");
    assert!(stdout.contains("lenght"), "stdout={stdout:?}");
    assert_eq!(stderr, "");

    // BE with an unknown key: the parsed config still drives the warning.
    let mut be = vec![0xFE, 0xFF];
    for unit in "bogus: 1\n".encode_utf16() {
        be.extend_from_slice(&unit.to_be_bytes());
    }
    fs::write(&cfg, be).unwrap();
    fs::write(dir.path().join("a.rb"), "x = 1\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "a.rb"]);
    assert_eq!(code, 0, "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "No diagnostics\n");
    assert_eq!(
        stderr,
        "rigor: `bogus` is not a recognized configuration key; it has no effect.\n"
    );
}

#[test]
fn controls_match_the_reference() {
    let dir = TempDir::new("cfg-controls");
    let cfg = dir.path().join(".rigor.yml");

    // `--config=/dev/null` reads as an empty document.
    fs::remove_file(&cfg).ok();
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "--config=/dev/null", "a.rb"]);
    assert_eq!((stdout.as_str(), stderr.as_str(), code), ("No diagnostics\n", "", 0));

    // A raw NUL byte in the file is a libyaml syntax error.
    fs::write(&cfg, b"# hi\x00there\npaths: [lib]\n").unwrap();
    assert_fatal(
        &dir,
        &["--no-stats", "a.rb"],
        &format!(
            "rigor: {}:1:1: not valid YAML: control characters are not allowed\n",
            cfg.display()
        ),
    );

    // Explicit `--config` naming a directory.
    fs::remove_file(&cfg).ok();
    fs::create_dir(dir.path().join("conf")).unwrap();
    assert_fatal(
        &dir,
        &["--no-stats", "--config=conf", "a.rb"],
        "rigor: config path is a directory: conf\n",
    );

    // Non-string `includes:` entry: `5` is not found, named by `inspect`.
    fs::write(&cfg, "includes: [5]\n").unwrap();
    assert_fatal(
        &dir,
        &["--no-stats", "a.rb"],
        &format!(
            "rigor: include not found: 5 (referenced from {})\n",
            dir.path().display()
        ),
    );

    // Invalid UTF-8 in a value or comment is libyaml's reader error at 1:1.
    for bytes in [&b"paths: [a\xffb]\n"[..], &b"# \xff\npaths: [lib]\n"[..]] {
        fs::write(&cfg, bytes).unwrap();
        assert_fatal(
            &dir,
            &["--no-stats", "a.rb"],
            &format!(
                "rigor: {}:1:1: not valid YAML: invalid leading UTF-8 octet\n",
                cfg.display()
            ),
        );
    }

    // UTF-8 BOM loads.
    fs::write(&cfg, b"\xef\xbb\xbfpaths: [lib]\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "a.rb"]);
    assert_eq!((stdout.as_str(), stderr.as_str(), code), ("No diagnostics\n", "", 0));

    // UTF-16LE without a BOM is not detected; its NULs are a syntax error.
    let mut no_bom = Vec::new();
    for unit in "paths: [lib]\n".encode_utf16() {
        no_bom.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&cfg, no_bom).unwrap();
    assert_fatal(
        &dir,
        &["--no-stats", "a.rb"],
        &format!(
            "rigor: {}:1:1: not valid YAML: control characters are not allowed\n",
            cfg.display()
        ),
    );

    // A normal valid config still loads and runs check with exit 0.
    fs::write(&cfg, "paths: [lib]\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "a.rb"]);
    assert_eq!((stdout.as_str(), stderr.as_str(), code), ("No diagnostics\n", "", 0));

    // An unknown-key warning still prints as the reference does.
    fs::write(&cfg, "bogus: 1\n").unwrap();
    let (stdout, stderr, code) = check(dir.path(), &["--no-stats", "a.rb"]);
    assert_eq!(code, 0, "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "No diagnostics\n");
    assert_eq!(
        stderr,
        "rigor: `bogus` is not a recognized configuration key; it has no effect.\n"
    );
}
