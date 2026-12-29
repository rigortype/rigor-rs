use super::*;

/// A fresh scratch directory per test.
fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rigor_bundler_{label}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(&dir).unwrap()
}

fn env_at(cwd: &Path) -> BundlerEnv {
    BundlerEnv {
        cwd: cwd.to_path_buf(),
        bundle_gemfile: None,
        bundle_lockfile: None,
        spec_run: false,
        home: Some("/nonexistent-home".into()),
    }
}

/// One read gem: name, dir names, git-sourced, path source.
type Row = (String, Vec<String>, bool, Option<PathBuf>);

/// `name → (dir names, git, path)` for a parsed lockfile.
fn read(text: &str, cwd: &Path) -> Option<Vec<Row>> {
    match parse_lockfile(text, &cwd.join("Gemfile.lock"), &env_at(cwd)) {
        Lock::Unmodelled => None,
        Lock::Parsed(map) => Some(
            map.into_values()
                .map(|g| (g.name, g.dir_names.into_iter().collect(), g.git_source, g.path_source))
                .collect(),
        ),
    }
}

fn names(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|r| r.0.as_str()).collect()
}

/// `Gem::Platform.new(p).to_s`, recorded from Ruby 4.0.5's rubygems.
#[test]
fn gem_platform_matches_rubygems() {
    for (arch, want) in [
        ("x86_64-linux", "x86_64-linux"),
        ("aarch64-linux-gnu", "aarch64-linux-gnu"),
        ("arm64-darwin", "arm64-darwin"),
        ("x86_64-darwin-19", "x86_64-darwin-19"),
        ("java", "java"),
        ("jruby", "java"),
        ("x64-mingw-ucrt", "x64-mingw-ucrt"),
        ("x64-mingw32", "x64-mingw32"),
        ("universal-darwin-23", "universal-darwin-23"),
        ("x86_64-linux-musl", "x86_64-linux-musl"),
        ("arm-linux-gnueabihf", "arm-linux-gnueabihf"),
        ("mswin32", "x86-mswin32"),
        ("x86-mswin32-80", "x86-mswin32-80"),
        ("i386-mingw32", "x86-mingw32"),
        ("i686-linux", "x86-linux"),
        ("foo", "unknown"),
        ("bar-baz", "bar-unknown"),
        ("powerpc-darwin8", "powerpc-darwin-8"),
        ("x86_64-freebsd-14", "x86_64-freebsd-14"),
        ("wasm32-wasi", "wasm32-wasi"),
        ("java1.8", "java1.8"),
        ("x86-java-1.6", "x86-java-1.6"),
        ("dalvik", "dalvik"),
        ("dalvik-5", "dalvik-unknown"),
        ("dalvikx", "unknown"),
        ("x86-dalvik5", "x86-dalvik-5"),
        ("dotnet", "dotnet"),
        ("dotnet-4.0", "dotnet-unknown"),
        ("x86-cygwin", "x86-cygwin"),
        ("aix5", "aix5"),
        ("ppc-aix-7", "ppc-aix-7"),
        ("sparc-solaris-2.10", "sparc-solaris-2.10"),
        ("x86-openbsd-6.1", "x86-openbsd-6.1"),
        ("x86-openbsd", "x86-openbsd"),
        ("x86-netbsdelf", "x86-netbsdelf"),
        ("macruby", "macruby"),
        ("macruby-0.10", "macruby-unknown"),
        ("x86-macruby-1.2", "x86-macruby-1.2"),
        ("-a", "-unknown"),
        ("a-", "unknown"),
        ("my_platform", "my_platform"),
        ("x86-my_platform-3", "x86-my_platform-3"),
        ("x-foo_platform_platform-9", "x-foo_platform_platform-9"),
        ("x86-mingw-ucrt", "x86-mingw-ucrt"),
    ] {
        assert_eq!(gem_platform(arch), want, "{arch}");
    }
}

/// Bundler's `NAME_VERSION` captures (indent, name, version, platform,
/// checksum), recorded from Ruby 4.0.5's bundler.
#[test]
fn name_version_matches_bundler() {
    type Case = (&'static str, usize, &'static str, Option<&'static str>, Option<&'static str>, Option<&'static str>);
    let rows: &[Case] = &[
        ("    foo (1.0)", 4, "foo", Some("1.0"), None, None),
        ("  foo", 2, "foo", None, None, None),
        ("      dep (~> 1.0, >= 1.0.2)", 6, "dep", Some("~> 1.0, >= 1.0.2"), None, None),
        ("    foo bar (1.0)", 4, "foo bar", Some("1.0"), None, None),
        ("    baz (1.0-x86_64-linux)!", 4, "baz", Some("1.0"), Some("x86_64-linux"), None),
        ("    q (2.0) sha256=ab", 4, "q", Some("2.0"), None, Some("sha256=ab")),
        ("    nov", 4, "nov", None, None, None),
        ("    a (1.0-b-c)", 4, "a", Some("1.0"), Some("b-c"), None),
        ("    a (1.0) (2.0)", 4, "a", Some("1.0) (2.0"), None, None),
        ("    a (1-2) x", 4, "a", Some("1"), Some("2"), Some("x")),
        ("  b!", 2, "b", None, None, None),
        ("  c (1.0)! sha", 2, "c", Some("1.0"), None, Some("sha")),
        ("    x (1.0", 4, "x", None, None, Some("(1.0")),
        ("    w ()", 4, "w", Some(""), None, None),
        ("    u (1.0-)", 4, "u", Some("1.0"), Some(""), None),
        ("    t (1.0)!!", 4, "t", None, None, Some("(1.0)!!")),
        ("    s ( 1.0 )", 4, "s", Some(" 1.0 "), None, None),
    ];
    for &(line, spaces, name, version, platform, checksum) in rows {
        assert_eq!(
            name_version(line),
            Some(NameVersion { spaces, name, version, platform, checksum }),
            "{line:?}"
        );
    }
    assert_eq!(name_version("   three (1.0)"), None);
    assert_eq!(name_version("        eight (1.0)"), None);
}

#[test]
fn reads_gem_git_and_path_sources() {
    let dir = scratch("sources");
    std::fs::write(dir.join("Gemfile"), "").unwrap();
    let lock = "GIT\n  remote: https://github.com/rails/rails.git\n  revision: 0123\n  specs:\n    activesupport (8.0.1)\n      base64\n\n\
                PATH\n  remote: vendor/../gems/foo\n  specs:\n    foo (0.1.0)\n\n\
                GEM\n  remote: https://rubygems.org/\n  specs:\n    base64 (0.2.0)\n    ffi (1.17.4)\n    ffi (1.17.4-arm64-darwin)\n    ffi (1.17.4-i686-linux)\n\n\
                PLATFORMS\n  ruby\n\nDEPENDENCIES\n  activesupport!\n  foo!\n  ffi (~> 1.17)\n\nBUNDLED WITH\n   2.6.2\n";
    let rows = read(lock, &dir).unwrap();
    assert_eq!(names(&rows), ["activesupport", "base64", "ffi", "foo"]);
    assert!(rows[0].2, "GIT-sourced");
    assert_eq!(rows[0].3, None);
    assert_eq!(rows[2].1, ["ffi-1.17.4", "ffi-1.17.4-arm64-darwin", "ffi-1.17.4-x86-linux"]);
    assert!(!rows[2].2);
    assert_eq!(rows[3].3, Some(dir.join("gems/foo")));
    std::fs::remove_dir_all(&dir).ok();
}

/// Every shape here reads as the reference's empty set (Bundler raises).
#[test]
fn bundler_errors_read_as_empty() {
    let dir = scratch("errors");
    for lock in [
        "GEM\n  specs:\n      dep (1.0)\n    foo (1.0)\n",
        "GEM\n  specs:\n    foo (1.0)\n      dep (~> x)\n",
        "GEM\n  specs:\n    foo (1.0)\n\nDEPENDENCIES\n  foo (~> zz)\n",
        "GEM\n  specs:\n    foo (1..0)\n",
        "GEM\n\tspecs:\n    foo (1.0)\n",
        "GEM\n  specs:\n    foo (1.0)\n<<<<<<< HEAD\n",
        // A `PATH` stanza with no Gemfile / gems.rb / .bundle up the tree.
        "PATH\n  remote: .\n  specs:\n    a (1.0)\n",
    ] {
        assert_eq!(read(lock, &dir), Some(Vec::new()), "{lock:?}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundler_quirks_match_the_reference() {
    let dir = scratch("quirks");
    // An unknown section is skipped and `GEM` resumes; a duplicate spec
    // collapses; a 2-space line in `specs:` is inert.
    let rows = read("GEM\n  specs:\n    foo (1.0)\n    foo (1.0)\n  x\nFOO\n    bar (1.0)\nGEM\n  specs:\n    baz (1.0)\n", &dir).unwrap();
    assert_eq!(names(&rows), ["baz", "foo"]);
    // CRLF, a version-less spec (`0`), an empty / `ruby` platform.
    let rows = read("GEM\r\n  specs:\r\n    a\r\n    b (1.0-)\r\n    c (1.0-ruby)\r\n", &dir).unwrap();
    assert_eq!(rows.iter().map(|r| r.1[0].as_str()).collect::<Vec<_>>(), ["a-0", "b-1.0", "c-1.0"]);
    // Two `GEM` remotes are one source.
    assert!(read("GEM\n  remote: https://a.org/\n  remote: https://b.org/\n  specs:\n    a (1.0)\n", &dir).is_some_and(|r| r.len() == 1));
    // A well-formed checksum is accepted.
    let sum = "a".repeat(64);
    assert_eq!(read(&format!("GEM\n  specs:\n    a (1.0)\n\nCHECKSUMS\n  a (1.0) sha256={sum}\n"), &dir).unwrap().len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

/// Shapes whose Bundler reading depends on the host or is not modelled.
#[test]
fn unmodelled_shapes_decline() {
    let dir = scratch("unmodelled");
    std::fs::write(dir.join("Gemfile"), "").unwrap();
    for lock in [
        "PLUGIN SOURCE\n  remote: x\n  type: y\n  specs:\n    foo (1.0)\n",
        "GEM\n  specs:\n    a (1.0-current)\n",
        "PATH\n  remote: ~/x\n  specs:\n    a (1.0)\n",
        "PATH\n  specs:\n    a (1.0)\n",
        "GEM\n  specs:\n    a (1.0)\n\nCHECKSUMS\n  a (1.0) sha256=zz\n",
    ] {
        assert_eq!(read(lock, &dir), None, "{lock:?}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundler_root_rules() {
    let dir = scratch("root");
    let nested = dir.join("a/b");
    std::fs::create_dir_all(&nested).unwrap();
    let env = |cwd: &Path, home: &str| BundlerEnv {
        cwd: cwd.to_path_buf(),
        bundle_gemfile: None,
        bundle_lockfile: None,
        spec_run: false,
        home: Some(home.to_string()),
    };
    assert_eq!(env(&nested, "/nope").root_found(), Ok(false));
    // A `.bundle/` up the tree counts — unless it is the user-global one.
    std::fs::create_dir_all(dir.join("a/.bundle")).unwrap();
    assert_eq!(env(&nested, "/nope").root_found(), Ok(true));
    assert_eq!(env(&nested, dir.join("a").to_str().unwrap()).root_found(), Ok(false));
    // A `Gemfile` in an ancestor.
    std::fs::write(dir.join("Gemfile"), "").unwrap();
    assert_eq!(env(&nested, "/nope").root_found(), Ok(true));
    std::fs::remove_dir_all(&dir).ok();
}

fn touch_sig(bundle: &Path, rel: &str) -> PathBuf {
    let sig = bundle.join(rel).join("sig");
    std::fs::create_dir_all(&sig).unwrap();
    std::fs::write(sig.join("x.rbs"), "").unwrap();
    sig
}

fn cfg(bundle_path: BundlerValue, auto_detect: bool) -> BundlerConfig {
    BundlerConfig { auto_detect, bundle_path, lockfile: BundlerValue::Unset }
}

#[test]
fn discovery_without_a_lockfile_skips_covered_gems() {
    let root = scratch("disc_nolock");
    let vb = root.join("vendor/bundle");
    let foo = touch_sig(&vb, "ruby/4.0.0/gems/foo-1.0");
    touch_sig(&vb, "ruby/4.0.0/gems/prism-1.5.0");
    let git = touch_sig(&vb, "ruby/4.0.0/bundler/gems/bar-0123456789ab");
    touch_sig(&vb, "ruby/4.0.0/gems/.hidden-1.0");
    let lock = locked_gems(&cfg(BundlerValue::Unset, true), &root);
    assert_eq!(lock, Lock::Parsed(BTreeMap::new()));
    let found = discover(&cfg(BundlerValue::Unset, true), &root, &lock).unwrap();
    assert_eq!(found.dirs, [foo, git]);
    // auto_detect off and nothing configured: no walk.
    assert!(discover(&cfg(BundlerValue::Unset, false), &root, &lock).unwrap().dirs.is_empty());
    std::fs::remove_dir_all(&root).ok();
}

/// Issue #1122 item 2: the reference globs the bundle root through
/// `RootedGlob`, so a case-variant `BUNDLE_PATH` (`VENDOR/BUNDLE` over
/// `vendor/bundle`) reports every gem `sig/` in the on-disk spelling — the
/// same spelling `project_sig_files` keys files by and the run-stats prefix
/// test reads. Off Darwin `ruby_glob_root` is the identity.
#[test]
fn discovered_sig_dirs_use_the_glob_spelling_of_the_bundle_root() {
    let root = scratch("disc_case_root");
    let vb = root.join("vendor/bundle");
    let foo = touch_sig(&vb, "ruby/4.0.0/gems/foo-1.0");
    std::fs::create_dir_all(root.join(".bundle")).unwrap();
    std::fs::write(root.join(".bundle/config"), "---\nBUNDLE_PATH: \"VENDOR/BUNDLE\"\n").unwrap();
    std::fs::write(
        root.join("Gemfile.lock"),
        "GEM\n  remote: https://rubygems.org/\n  specs:\n    foo (1.0)\n",
    )
    .unwrap();
    let c = cfg(BundlerValue::Unset, true);
    let lock = locked_gems(&c, &root);
    let found = discover(&c, &root, &lock).unwrap();
    let folds = cfg!(target_os = "macos") && root.join("VENDOR/BUNDLE").is_dir();
    if folds {
        assert_eq!(found.dirs, [foo.clone()]);
        assert_eq!(found.names.iter().map(String::as_str).collect::<Vec<_>>(), ["foo"]);
    } else {
        // A case-sensitive volume has no `VENDOR/BUNDLE`; the reference's
        // glob finds nothing there either.
        assert!(found.dirs.is_empty(), "{:?}", found.dirs);
    }
    // An explicit `bundler.bundle_path:` is rendered the same way.
    let explicit = cfg(BundlerValue::Set("VENDOR/BUNDLE".into()), false);
    let lock = locked_gems(&explicit, &root);
    let found = discover(&explicit, &root, &lock).unwrap();
    if folds {
        assert_eq!(found.dirs, [foo.clone()]);
    } else {
        assert!(found.dirs.is_empty(), "{:?}", found.dirs);
    }
    // The on-disk spelling itself is unchanged on every host.
    std::fs::write(root.join(".bundle/config"), "---\nBUNDLE_PATH: \"vendor/bundle\"\n").unwrap();
    let lock = locked_gems(&c, &root);
    assert_eq!(discover(&c, &root, &lock).unwrap().dirs, [foo]);
    std::fs::remove_dir_all(&root).ok();
}

/// Issue #1218: a non-ASCII bundle root whose configured spelling differs
/// from the stored one (NFC configured over stored NFD on macOS) reports the
/// composed spelling, matching the one `project_sig_files` keys and
/// attributes under.
#[test]
fn discovered_sig_dirs_compose_non_ascii_bundle_roots() {
    let root = scratch("disc_nonascii");
    let nfc = "caf\u{e9}";
    let nfd = "cafe\u{301}";
    let stored = root.join(nfd).join("vendor/bundle");
    touch_sig(&stored, "ruby/4.0.0/gems/foo-1.0");
    let folds = cfg!(target_os = "macos") && root.join(nfc).is_dir();
    if !folds {
        let configured = root.join(nfc).join("vendor/bundle");
        touch_sig(&configured, "ruby/4.0.0/gems/foo-1.0");
    }
    std::fs::create_dir_all(root.join(".bundle")).unwrap();
    std::fs::write(
        root.join(".bundle/config"),
        format!("---\nBUNDLE_PATH: \"{nfc}/vendor/bundle\"\n"),
    )
    .unwrap();
    std::fs::write(
        root.join("Gemfile.lock"),
        "GEM\n  remote: https://rubygems.org/\n  specs:\n    foo (1.0)\n",
    )
    .unwrap();
    let c = cfg(BundlerValue::Unset, true);
    let lock = locked_gems(&c, &root);
    let found = discover(&c, &root, &lock).unwrap();
    if folds {
        let composed = root.join(nfc).join("vendor/bundle/ruby/4.0.0/gems/foo-1.0/sig");
        assert_eq!(found.dirs, [composed]);
        assert_eq!(found.names.iter().map(String::as_str).collect::<Vec<_>>(), ["foo"]);
    } else {
        assert_eq!(found.dirs.len(), 1);
        assert_eq!(found.names.iter().map(String::as_str).collect::<Vec<_>>(), ["foo"]);
    }
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn discovery_with_a_lockfile_filters_by_variant_and_git_source() {
    let root = scratch("disc_lock");
    let vb = root.join("vendor/bundle");
    let foo = touch_sig(&vb, "ruby/4.0.0/gems/foo-2fa-1.0");
    touch_sig(&vb, "ruby/4.0.0/gems/foo-2fa-0.9"); // drifted version
    let ffi = touch_sig(&vb, "ruby/4.0.0/gems/ffi-1.17.4-arm64-darwin");
    let git = touch_sig(&vb, "ruby/4.0.0/bundler/gems/bar-0123456789ab");
    touch_sig(&vb, "ruby/4.0.0/bundler/gems/old-0123456789ab"); // moved off git
    std::fs::write(
        root.join("Gemfile.lock"),
        "GIT\n  remote: https://x/bar.git\n  specs:\n    bar (1.0)\n\nGEM\n  remote: https://rubygems.org/\n  specs:\n    ffi (1.17.4)\n    ffi (1.17.4-arm64-darwin)\n    foo-2fa (1.0)\n    old (2.0)\n",
    )
    .unwrap();
    let c = cfg(BundlerValue::Unset, true);
    let lock = locked_gems(&c, &root);
    let found = discover(&c, &root, &lock).unwrap();
    assert_eq!(found.dirs, [ffi, foo, git]);
    assert_eq!(found.names.iter().map(String::as_str).collect::<Vec<_>>(), ["bar", "ffi", "foo-2fa"]);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn bundle_root_precedence() {
    let root = scratch("precedence");
    let home = scratch("precedence_home");
    let global = scratch("precedence_global");
    let h = home.to_str().unwrap();
    let c = cfg(BundlerValue::Unset, true);
    // Nothing anywhere.
    assert_eq!(resolve_bundle_path(&c, &root, Some(h)), Some(None));
    // 3. The global config, only for an existing directory.
    std::fs::create_dir_all(home.join(".bundle")).unwrap();
    std::fs::write(home.join(".bundle/config"), "---\nBUNDLE_PATH: \"/does/not/exist\"\n").unwrap();
    assert_eq!(resolve_bundle_path(&c, &root, Some(h)), Some(None));
    std::fs::write(home.join(".bundle/config"), format!("---\nBUNDLE_PATH: \"{}\"\n", global.display())).unwrap();
    assert_eq!(resolve_bundle_path(&c, &root, Some(h)), Some(Some(global.clone())));
    // 2. `vendor/bundle/` wins over it.
    std::fs::create_dir_all(root.join("vendor/bundle")).unwrap();
    assert_eq!(resolve_bundle_path(&c, &root, Some(h)), Some(Some(root.join("vendor/bundle"))));
    // 1. The project config wins, existing or not, relative to the root.
    std::fs::create_dir_all(root.join(".bundle")).unwrap();
    std::fs::write(root.join(".bundle/config"), "---\nBUNDLE_PATH: \"gone\"\n").unwrap();
    assert_eq!(resolve_bundle_path(&c, &root, Some(h)), Some(Some(root.join("gone"))));
    // A config that does not load (alias, syntax error) reads as none.
    std::fs::write(root.join(".bundle/config"), "a: &x 1\nBUNDLE_PATH: *x\n").unwrap();
    assert_eq!(resolve_bundle_path(&c, &root, Some(h)), Some(Some(root.join("vendor/bundle"))));
    // An explicit `bundle_path:` replaces detection.
    let explicit = cfg(BundlerValue::Set(global.to_string_lossy().into_owned()), false);
    assert_eq!(resolve_bundle_path(&explicit, &root, Some(h)), Some(Some(global.clone())));
    assert_eq!(resolve_bundle_path(&cfg(BundlerValue::Unmodelled, true), &root, Some(h)), None);
    for d in [&root, &home, &global] {
        std::fs::remove_dir_all(d).ok();
    }
}

#[test]
fn overlay_requires_missing_coverage() {
    let root = scratch("overlay");
    let c = cfg(BundlerValue::Unset, true);
    let mut locked = BTreeMap::new();
    locked.insert(
        "activesupport".to_string(),
        LockedGem { name: "activesupport".into(), dir_names: BTreeSet::new(), git_source: true, path_source: None },
    );
    let lock = Lock::Parsed(locked);
    let none = BundleSigs::default();
    let empty = BTreeSet::new();
    let want = vec!["activesupport-core-ext".to_string()];
    assert_eq!(auto_detected_overlays(&c, &root, &lock, Some(&none), &[], &empty), want);
    // Its own bundle `sig/`, a collection copy, or a project path gem.
    let own = BundleSigs { dirs: Vec::new(), names: BTreeSet::from(["activesupport".to_string()]) };
    assert!(auto_detected_overlays(&c, &root, &lock, Some(&own), &[], &empty).is_empty());
    let coll = [PathBuf::from("/c/activesupport/7.0")];
    assert!(auto_detected_overlays(&c, &root, &lock, Some(&none), &coll, &empty).is_empty());
    let project = BTreeSet::from(["activesupport".to_string()]);
    assert!(auto_detected_overlays(&c, &root, &lock, Some(&none), &[], &project).is_empty());
    // An unmodelled lockfile keeps the GEM-section gate.
    std::fs::write(root.join("Gemfile.lock"), "GEM\n  specs:\n    activesupport (7.1.3)\n").unwrap();
    assert_eq!(auto_detected_overlays(&c, &root, &Lock::Unmodelled, Some(&none), &[], &empty), want);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn gem_section_fallback_reads_specs_not_dependencies() {
    let gems = gem_section_names(
        "GEM\n  remote: https://rubygems.org/\n  specs:\n    activesupport (7.1.3)\n      base64\n    base64 (0.2.0)\n\nDEPENDENCIES\n  activesupport\n",
    );
    assert_eq!(gems.into_iter().collect::<Vec<_>>(), ["activesupport", "base64"]);
}

/// `SKIPPED_GEMS_BY_DEFAULT` is a pin surface: it must list exactly the
/// reference's set.
#[test]
fn skipped_gems_match_the_pin() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../reference/rigor/lib/rigor/environment/bundle_sig_discovery.rb");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return; // submodule not populated
    };
    let start = text.find("SKIPPED_GEMS_BY_DEFAULT = Set[").unwrap();
    let end = start + text[start..].find("].freeze").unwrap();
    let mut pinned: Vec<&str> = text[start..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(|l| l.split('"').skip(1).step_by(2))
        .collect();
    pinned.sort_unstable();
    let mut ours = SKIPPED_GEMS_BY_DEFAULT.to_vec();
    ours.sort_unstable();
    assert_eq!(ours, pinned);
}

/// `Bundler::LockfileParser.new` on a `GEM` stanza with each remote,
/// recorded from Ruby 4.0.5's Bundler (issue #1117): `true` parses,
/// `false` raises `Gem::URI::InvalidURIError`.
#[test]
fn gem_remotes_match_gem_uri() {
    for (remote, ok) in [
        ("https://a:/", true),
        ("https://a:80/", true),
        ("https://a:99999999999/", true),
        ("https://[::1]/", true),
        ("https://[::1]:8/", true),
        ("https://u@[::1]/", true),
        ("https://[v1.x]/", true),
        ("https://[v1.x]:80/", true),
        ("https://[::ffff:1.2.3.4]/", true),
        ("https://[::1:2:3:4:5:6:7]/", true),
        ("https://[1::2:3:4:5:6:7]/", true),
        ("https://[1:2:3:4:5:6:7:8]/", true),
        ("https://[1:2:3:4:5:6:7::]/", true),
        ("https://[1:2:3:4:5:6::8]/", true),
        ("https://[::1.2.3.4]/", true),
        ("https://[1:2:3:4:5:6:1.2.3.4]/", true),
        ("https://[::]/", true),
        ("https://a/?q=[1]", true),
        ("https://a/%41", true),
        ("https://u:p@a/", true),
        ("https://u@a:9/", true),
        ("https://@a/", true),
        ("https:///x", true),
        ("https://", true),
        ("file:///x", true),
        ("https://a/'x'", true),
        ("https://a?b", true),
        ("https://a#b", true),
        ("https://a/b?c#d", true),
        ("https://a/b#c?d", true),
        ("https://-a/", true),
        ("https://a..b/", true),
        ("https://a_b/", true),
        ("https://a~b/", true),
        ("https://a!$&()*+,;=/", true),
        ("https://u:p:q@a/", true),
        ("https://a/b:c", true),
        ("https://%41/", true),
        ("https://:80/", true),
        ("https://u:@a:/", true),
        ("https://1.2.3.4:5/", true),
        ("https://1.2.3.4x/", true),
        ("https://a/b//c", true),
        ("https://a[b]/", false),
        ("https://a:b/", false),
        ("https://[zz]/", false),
        ("https://a/[x]", false),
        ("https://a/#[x]", false),
        ("https://a/%zz", false),
        ("https://a@b@c/", false),
        ("http://a:8:9/", false),
        ("https://a b/", false),
        ("https://a/#x#y", false),
        ("https://a/[", false),
        ("https://[::1/", false),
        ("https://[::1]x/", false),
        ("https://[1.2.3.4]/", false),
        ("https://a%/", false),
        ("https://a/%", false),
        ("https://a/%41%", false),
        // `\h{1,4}?` is lazy, not optional: six units after a bare `::`.
        ("https://[::1:2:3:4:5:6]/", false),
        ("https://[1:2:3:4:5:6:7::8]/", false),
        ("https://[::01.2.3.4]/", false),
        ("https://[1.2.3.4::]/", false),
        ("https://[12345::]/", false),
        ("https://[V1.x]/", false),
        ("https://[v1.]/", false),
        ("https://[vg.x]/", false),
        ("https://a/\u{e9}", false),
        ("https://a/?\u{e9}", false),
        ("https://a/{x}", false),
        ("https://a|b/", false),
        ("https://a/b|c", false),
        ("file://a:9x/", false),
        ("https://[::1]]/", false),
        ("https://a\\b/", false),
        ("https://a/\"", false),
        ("https://a/^", false),
        ("https://a/`", false),
        ("https://a/<", false),
        // `Generic#query=`: `%\H\H` after dropping `\t\r\n`.
        ("https://rubygems.org/?%zz", false),
        ("https://rubygems.org?%zz", false),
        ("https://a/?x=%%", false),
        ("https://a/?%z", false),
        ("https://a/?%z1", true),
        ("https://a/?%1z", true),
        ("https://a/?%\tzz", false),
        ("https://a/#%zz", false),
    ] {
        let want = if ok { UriCheck::Valid } else { UriCheck::Invalid };
        assert_eq!(gem_uri_check(remote), want, "{remote:?}");
    }
    // Other spellings upstream accepts, which the walk may pass.
    for remote in ["HTTPS://a/", "FILE:///x", "s3://a/", "ftp://a/x;type=q"] {
        assert_eq!(gem_uri_check(remote), UriCheck::Accepted, "{remote:?}");
    }
    // These may raise something the port does not model.
    for remote in [
        "mailto:x", "mailto://a/", "ldap://a/#x", "ldap:x", "ftp:x", "s3:x", "//[::1]/",
        "?%zz", "http:/a?%zz",
    ] {
        assert_eq!(gem_uri_check(remote), UriCheck::Unmodelled, "{remote:?}");
    }
    // Relative references and HTTP(S) URIs without a host hit `normalize_uri`'s
    // `ArgumentError` (wrapped by the parser as an unreadable lockfile).
    for remote in [
        "foo", "foo/", "", "foo/bar", "./x", "/abs/path", "https:a", "http:foo", "a/b:c",
        "./a:b", "a?b:c", "?a", "#a", "//a/", "//a:b:c/", "//a@b@c/", "foo%20", "foo?a=b#c",
        "http:/foo", "http:", "HTTP:foo", "~/x", "http:foo:bar", "foo?a b", "http:a?b c",
        "http:a?%zz",
    ] {
        assert_eq!(gem_uri_check(remote), UriCheck::NotAbsolute, "{remote:?}");
    }
    // Neither `RFC3986_URI` nor `RFC3986_relative_ref` matches.
    for remote in [
        ":foo", "-:x", ".a:b", "%41:b", "1http:foo", "1http://a/", "foo#a#b", "http:foo#a#b",
        "foo[1]", "foo bar", "http:a b", "f\u{f3}o",
    ] {
        assert_eq!(gem_uri_check(remote), UriCheck::Invalid, "{remote:?}");
    }
    // A rejected remote makes the lockfile read as empty, even beside an
    // unmodelled one (upstream's `s3://x/` parses, then the next raises).
    let dir = scratch("gem_uri");
    for lock in [
        "GEM\n  remote: https://a[b]/\n  specs:\n    a (1.0)\n",
        "GEM\n  remote: s3://x/\n  remote: https://a:b/\n  specs:\n    a (1.0)\n",
    ] {
        assert_eq!(read(lock, &dir), Some(Vec::new()), "{lock:?}");
    }
    // Remotes are walked in file order: an earlier relative remote raises at
    // the `specs:` line before a later invalid URI is parsed.
    let rel_first = parse_error(
        "GEM\n  remote: foo\n  remote: https://a[b]/\n  specs:\n    a (1.0)\n",
        &dir,
    )
    .unwrap();
    assert_eq!(rel_first.class, "Bundler::LockfileError");
    assert_eq!(
        rel_first.message,
        "Your lockfile is unreadable. Run `rm Gemfile.lock` and then `bundle install` to \
         generate a new lockfile. The error occurred while evaluating Gemfile.lock:4:1"
    );
    let rel_alone = parse_error("GEM\n  remote: foo\n  specs:\n    a (1.0)\n", &dir).unwrap();
    assert_eq!(rel_alone.class, "Bundler::LockfileError");
    assert!(rel_alone.message.contains("Gemfile.lock:3:1"), "{}", rel_alone.message);
    let invalid_first = parse_error(
        "GEM\n  remote: https://a[b]/\n  remote: foo\n  specs:\n    a (1.0)\n",
        &dir,
    )
    .unwrap();
    assert_eq!(invalid_first.class, "Gem::URI::InvalidURIError");
    // An earlier remote that may raise hides every later one.
    for remote in ["mailto:x", "mailto://a/", "ldap:x", "//[::1]/"] {
        for later in ["foo", "https://a[b]/"] {
            let lock = format!("GEM\n  remote: {remote}\n  remote: {later}\n  specs:\n    a (1.0)\n");
            assert_eq!(read(&lock, &dir), None, "{lock:?}");
        }
    }
    // An accepted one does not.
    let after_s3 = parse_error("GEM\n  remote: s3://x/\n  remote: foo\n  specs:\n    a (1.0)\n", &dir);
    assert_eq!(after_s3.unwrap().class, "Bundler::LockfileError");
    for first in ["foo[1]", "foo bar", ":foo"] {
        let lock = format!("GEM\n  remote: {first}\n  remote: foo\n  specs:\n    a (1.0)\n");
        let error = parse_error(&lock, &dir).unwrap();
        assert_eq!(error.class, "Gem::URI::InvalidURIError", "{first:?}");
        assert!(error.message.ends_with(&format!("\"{first}/\"")), "{}", error.message);
    }
    std::fs::remove_dir_all(&dir).ok();
}

fn parse_error(text: &str, cwd: &Path) -> Option<LockError> {
    match parse_specs(text, &cwd.join("Gemfile.lock"), &env_at(cwd)) {
        Err(Stop::Raise(error)) => Some(error),
        Err(Stop::Unmodelled) => panic!("unexpected unmodelled lockfile: {text:?}"),
        Ok(_) => None,
    }
}

/// Issue #1126: the exact exception class and message Bundler raises for
/// every port `Stop::Raise` shape, recorded from Ruby 4.0.5's Bundler.
#[test]
fn malformed_lockfile_errors_match_bundler() {
    let dir = scratch("malformed_errors");
    let unreadable = |label: &str, line: usize| {
        format!(
            "Your lockfile is unreadable. Run `rm {label}` and then `bundle install` to \
             generate a new lockfile. The error occurred while evaluating {label}:{line}:1"
        )
    };
    let cases: &[(&str, &str, &str)] = &[
        (
            "GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n",
            "Gem::URI::InvalidURIError",
            r#"bad Gem::URI (is not Gem::URI?): "https://a[b]/""#,
        ),
        (
            "GEM\n  remote: https://a/\u{e9}\n  specs:\n    v (1.0)\n",
            "Gem::URI::InvalidURIError",
            r#"Gem::URI must be ascii only "https://a/\u00E9/""#,
        ),
        (
            "GEM\n  remote: https://a/\t\n  specs:\n    v (1.0)\n",
            "Gem::URI::InvalidURIError",
            r#"bad Gem::URI (is not Gem::URI?): "https://a/\t/""#,
        ),
        (
            "GEM\n  remote: https://a/#{x}\n  specs:\n    v (1.0)\n",
            "Gem::URI::InvalidURIError",
            r##"bad Gem::URI (is not Gem::URI?): "https://a/\#{x}/""##,
        ),
        (
            "GEM\n  specs:\n    foo (1.0)\n<<<<<<< HEAD\n",
            "Bundler::LockfileError",
            "Your Gemfile.lock contains merge conflicts.\nRun `git checkout HEAD -- Gemfile.lock` first to get a clean lock.",
        ),
        ("GEM\n  specs:\n    foo (1..0)\n", "Bundler::LockfileError", ""),
        (
            "GEM\n  specs:\n    foo (1.0)\n      dep (~> x)\n",
            "Bundler::LockfileError",
            "",
        ),
        (
            "GEM\n  specs:\n    foo (1.0)\n\nDEPENDENCIES\n  foo (~> zz)\n",
            "Bundler::LockfileError",
            "",
        ),
        (
            "GEM\n  specs:\n      dep (1.0)\n    foo (1.0)\n",
            "NoMethodError",
            "undefined method 'dependencies' for nil",
        ),
        (
            "GEM\n    foo (1.0)\n",
            "NoMethodError",
            "undefined method 'add_dependency_names' for nil",
        ),
        (
            "PATH\n  remote: .\n  specs:\n    a (1.0)\n",
            "Bundler::GemfileNotFound",
            "Could not locate Gemfile or .bundle/ directory",
        ),
        (
            "GEM\n  specs:\n    a (1.0)\n\nCHECKSUMS\n  a (1..0)\n",
            "Bundler::LockfileError",
            "",
        ),
    ];
    for &(text, class, message) in cases {
        let got = parse_error(text, &dir).unwrap_or_else(|| panic!("no error for {text:?}"));
        assert_eq!(got.class, class, "{text:?}");
        if message.is_empty() {
            let line = match text {
                t if t.contains("DEPENDENCIES") => 6,
                t if t.contains("CHECKSUMS") => 6,
                t if t.contains("      dep") => 4,
                _ => 3,
            };
            assert_eq!(got.message, unreadable("Gemfile.lock", line), "{text:?}");
        } else {
            assert_eq!(got.message, message, "{text:?}");
        }
    }
    // CRLF and blank-line counting feed Bundler's `Position`.
    let crlf = parse_error("GEM\r\n  specs:\r\n    a (1..0)\r\n", &dir).unwrap();
    assert_eq!(crlf.message, unreadable("Gemfile.lock", 3));
    let blanks = parse_error("GEM\n\n\n  specs:\n\n    a (1..0)\n", &dir).unwrap();
    assert_eq!(blanks.message, unreadable("Gemfile.lock", 6));
    // A valid lockfile produces no error.
    assert_eq!(parse_error("GEM\n  remote: https://rubygems.org/\n  specs:\n    a (1.0)\n", &dir), None);
    // The warning line is the reference's exact `warn` text.
    let path = dir.join("Gemfile.lock");
    let uri = parse_error("GEM\n  remote: https://a[b]/\n  specs:\n    v (1.0)\n", &dir).unwrap();
    assert_eq!(
        malformed_warning(&path, &uri),
        format!(
            "rigor: ignoring malformed {} (Gem::URI::InvalidURIError: bad Gem::URI (is not \
             Gem::URI?): \"https://a[b]/\")",
            path.display()
        )
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// `SharedHelpers.relative_lockfile_path` for the label inside
/// `Bundler::LockfileError`: the default lockfile relative to the cwd, or
/// `Gemfile.lock` when no gemfile is found.
#[test]
fn lockfile_label_matches_bundlers_relative_default_lockfile() {
    let root = scratch("lockfile_label");
    let nested = root.join("a/b");
    std::fs::create_dir_all(&nested).unwrap();
    let mut env = env_at(&nested);
    assert_eq!(lockfile_label(&env).as_deref(), Ok("Gemfile.lock"));
    std::fs::write(root.join("Gemfile"), "").unwrap();
    assert_eq!(lockfile_label(&env).as_deref(), Ok("../../Gemfile.lock"));
    std::fs::write(root.join("gems.rb"), "").unwrap();
    assert_eq!(lockfile_label(&env).as_deref(), Ok("../../gems.locked"));
    env.bundle_gemfile = Some(root.join("other/Gemfile").into_os_string());
    assert_eq!(lockfile_label(&env).as_deref(), Ok("../../other/Gemfile.lock"));
    // `Pathname#expand_path` expands a literal `~`/`~/` head with `Dir.home`.
    let mut tilde = env_at(Path::new("/work/proj/sub"));
    tilde.home = Some("/home/me".into());
    tilde.bundle_gemfile = Some("~/gems.rb".into());
    assert_eq!(lockfile_label(&tilde).as_deref(), Ok("../../../home/me/gems.locked"));
    tilde.bundle_gemfile = Some("~".into());
    assert_eq!(lockfile_label(&tilde).as_deref(), Ok("../../../home/me.lock"));
    // `~user` is `getpwnam`, not `Dir.home`. `root`'s home is `/var/root` on
    // macOS and `/root` on Linux (probed at the v0.4.8 pin, ruby 4.0.5).
    let root_home = crate::config::passwd_home_named("root").expect("root has a passwd home");
    let want_home = if cfg!(target_os = "macos") { "/var/root" } else { "/root" };
    assert_eq!(root_home, want_home);
    tilde.bundle_gemfile = Some("~root/gems.rb".into());
    let expanded = format!("{root_home}/gems.locked");
    assert_eq!(
        lockfile_label(&tilde).as_deref(),
        Ok(crate::relative_path(&expanded, Some(Path::new("/work/proj/sub"))).as_str())
    );
    // A missing user raises; `BUNDLE_LOCKFILE` is taken before that expansion.
    tilde.bundle_gemfile = Some("~nosuchuserx/Gemfile".into());
    assert_eq!(lockfile_label(&tilde), Err(()));
    tilde.bundle_lockfile = Some("Gemfile.lock".into());
    assert_eq!(lockfile_label(&tilde).as_deref(), Ok("Gemfile.lock"));
    env.bundle_lockfile = Some("Gemfile.lock".into());
    assert_eq!(lockfile_label(&env).as_deref(), Ok("Gemfile.lock"));
    std::fs::remove_dir_all(&root).ok();
}

/// A raising `~user` expansion is an empty-label `LockfileError` before the
/// body is read, including a lockfile Bundler would otherwise accept.
#[test]
fn tilde_user_expansion_failure_empties_the_lock_before_the_body() {
    let dir = scratch("tilde_user_fail");
    let mut env = env_at(&dir);
    env.bundle_gemfile = Some("~nosuchuserx/Gemfile".into());
    let text = "GEM\n  remote: https://rubygems.org/\n  specs:\n    a (1.0)\n";
    let lock = parse_lockfile(text, &dir.join("Gemfile.lock"), &env);
    assert!(matches!(lock, Lock::Parsed(ref map) if map.is_empty()));
    std::fs::remove_dir_all(&dir).ok();
}

/// `YAML.safe_load_file` on a `.bundle/config`, recorded from Ruby 4.0.5's
/// Psych (issue #1117).
#[test]
fn bundle_config_encoding_matches_psych() {
    let dir = scratch("config_encoding");
    let path = dir.join("config");
    let at = |bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        read_bundle_config_path(&path)
    };
    // `'r:bom|utf-8'` drops a leading UTF-8 BOM.
    assert_eq!(at(b"\xef\xbb\xbf---\nBUNDLE_PATH: deps\n"), Some(Some("deps".into())));
    // A UTF-16 BOM (`ArgumentError`) and invalid UTF-8 (libyaml) read as none.
    assert_eq!(at(b"\xff\xfeB\x00"), Some(None));
    assert_eq!(at(b"BUNDLE_PATH: d\xff\n"), Some(None));
    assert_eq!(at(b"# \xff\nBUNDLE_PATH: x\n"), Some(None));
    // Past libyaml's first raw chunk a bad byte may never be decoded.
    let mut big = b"BUNDLE_PATH: x\n---\n".to_vec();
    big.extend(std::iter::repeat_n(b'#', 20_000));
    big.extend(b"\n\xff\n");
    assert_eq!(at(&big), None);
    // libyaml skips a further BOM at column 0, and keeps one elsewhere.
    assert_eq!(at(b"\xef\xbb\xbf\xef\xbb\xbfBUNDLE_PATH: x\n"), Some(Some("x".into())));
    assert_eq!(at("---\nBUNDLE_PATH: deps\n# note \u{feff}\n".as_bytes()), Some(Some("deps".into())));
    assert_eq!(at("---\n\u{feff}BUNDLE_PATH: deps\n".as_bytes()), Some(Some("deps".into())));
    assert_eq!(at("---\nBUNDLE_PATH: deps\n\u{feff}OTHER: 1\n".as_bytes()), Some(None));
    // Scalars read through `to_s`.
    assert_eq!(at(b"BUNDLE_PATH: 1\n"), Some(Some("1".into())));
    assert_eq!(at(b"BUNDLE_PATH: 1.50\n"), Some(Some("1.5".into())));
    std::fs::remove_dir_all(&dir).ok();
}
