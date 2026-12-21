use super::*;

/// A fresh, canonical temp dir holding `sig/a.rbs` (one class).
fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rigor_glob_spelling_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sig")).unwrap();
    std::fs::write(dir.join("sig/a.rbs"), "class GlobSpellingFoo\n  def bar: () -> Integer\nend\n").unwrap();
    std::fs::canonicalize(&dir).unwrap()
}

/// Whether Ruby rewrites a literal segment's case on this host: Darwin, on a
/// volume where `SIG` reaches `sig`.
fn folds(dir: &std::path::Path) -> bool {
    cfg!(target_os = "macos") && dir.join("SIG").exists()
}

/// Oracle (macOS APFS, Ruby 4.0.5): `Dir.glob("<D>/Sig/**/*.rbs")` yields
/// `<D>/sig/a.rbs` — a lettered literal segment takes the on-disk name; a
/// letterless one and `..` stay as spelled. Off Darwin the root is returned
/// unchanged.
#[test]
fn literal_segments_take_the_on_disk_spelling_on_darwin() {
    let dir = project("root");
    std::fs::create_dir_all(dir.join("123")).unwrap();
    let rendered = ruby_glob_root(&dir.join("SIG")).unwrap();
    if folds(&dir) {
        assert_eq!(rendered, dir.join("sig"));
    } else {
        assert_eq!(rendered, dir.join("SIG"));
    }
    // Spelled exactly: unchanged everywhere.
    assert_eq!(ruby_glob_root(&dir.join("sig")).unwrap(), dir.join("sig"));
    // `..` stays literal; the lettered segment after it is still rendered.
    let up = ruby_glob_root(&dir.join("123/../SIG")).unwrap();
    let want = if folds(&dir) { "123/../sig" } else { "123/../SIG" };
    assert_eq!(up, dir.join(want));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Oracle: `Dir.glob("<D>/lnk/*.rbs")` over a symlink stored as `Lnk` yields
/// `<D>/Lnk/a.rbs` — the link's own name (`FSOPT_NOFOLLOW`), not the
/// target's.
#[cfg(unix)]
#[test]
fn a_symlink_keeps_its_own_stored_name() {
    let dir = project("lnk");
    std::os::unix::fs::symlink("sig", dir.join("Lnk")).unwrap();
    let rendered = ruby_glob_root(&dir.join("lnk")).unwrap();
    if folds(&dir) {
        assert_eq!(rendered, dir.join("Lnk"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A lettered non-ASCII segment goes through Ruby's UTF8-MAC composition,
/// which the port does not model: `None` (the caller stands down). A
/// letterless one is kept as spelled.
#[test]
fn a_lettered_non_ascii_segment_is_not_rendered_on_darwin() {
    let dir = project("nfd");
    let lettered = "s\u{301}g";
    let letterless = "\u{1100}\u{1161}";
    std::fs::create_dir_all(dir.join(lettered)).unwrap();
    std::fs::create_dir_all(dir.join(letterless)).unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(ruby_glob_root(&dir.join(lettered)), None);
    } else {
        assert_eq!(ruby_glob_root(&dir.join(lettered)), Some(dir.join(lettered)));
    }
    assert_eq!(ruby_glob_root(&dir.join(letterless)), Some(dir.join(letterless)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Oracle: `signature_paths: [sig, Sig]` loads `sig/a.rbs` ONCE (both
/// spellings glob to `<D>/sig/a.rbs`, one `File.expand_path` set entry), so
/// no duplicate definition fails the class's build; and `[Sig]` alone
/// reports `project sig/: 0` (`RunStats.partition_classes` tests the glob
/// spelling against the configured one) while the class stays the
/// project's for every analysis predicate.
#[test]
fn case_variant_signature_paths_load_once_and_attribute_by_spelling() {
    let dir = project("dup");
    let (files, clean) = project_sig_files(&[dir.join("sig"), dir.join("SIG")], &[]);
    assert!(clean);
    if dir.join("SIG").exists() {
        let want = if folds(&dir) { 1 } else { 2 };
        assert_eq!(files.len(), want, "{files:?}");
    }
    let idx = CoreData::load_for_project(&[], &[dir.join("sig"), dir.join("SIG")]);
    assert!(idx.is_qualified_project_sig_class("GlobSpellingFoo"));
    assert!(idx.qualified_class_has_method("GlobSpellingFoo", "bar"));
    assert_eq!(idx.project_sig_class_decl_count(), 1);
    if folds(&dir) {
        let idx = CoreData::load_for_project(&[], &[dir.join("SIG")]);
        assert!(idx.is_qualified_project_sig_class("GlobSpellingFoo"));
        assert_eq!(idx.project_sig_class_decl_count(), 0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #1122 item 1: two spellings of a lettered non-ASCII directory (NFC
/// vs NFD `śg`) load the file ONCE — Ruby's glob composes the literal root
/// through UTF8-MAC to one path, so the reference loads it once and emits no
/// `rbs.coverage.definition-build-failed`. The port cannot model UTF8-MAC
/// (the `conforms-to` scan still stands down), but keys by the stored on-disk
/// name so the set deduplicates.
#[test]
fn non_ascii_lettered_spellings_dedup_by_stored_name() {
    let dir = std::env::temp_dir().join(format!("rigor_glob_spelling_nfddup_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let nfc = "\u{15b}g";
    let nfd = "s\u{301}g";
    std::fs::create_dir_all(dir.join(nfd)).unwrap();
    std::fs::write(
        dir.join(nfd).join("a.rbs"),
        "class GlobNonAsciiFoo\n  def bar: () -> Integer\nend\n",
    )
    .unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let folds_norm = cfg!(target_os = "macos") && dir.join(nfc).is_dir();
    if !folds_norm {
        // A normalization-sensitive volume stores two distinct directories;
        // the reference loads both files, so the port must too.
        std::fs::create_dir_all(dir.join(nfc)).unwrap();
        std::fs::write(
            dir.join(nfc).join("b.rbs"),
            "class GlobNonAsciiBar\n  def baz: () -> Integer\nend\n",
        )
        .unwrap();
    }
    let (files, clean) = project_sig_files(&[dir.join(nfc), dir.join(nfd)], &[]);
    assert_eq!(files.len(), if folds_norm { 1 } else { 2 }, "{files:?}");
    if folds_norm {
        assert!(!clean, "the unrenderable spelling stands the scan down");
        let idx = CoreData::load_for_project(&[], &[dir.join(nfc), dir.join(nfd)]);
        assert!(idx.class_has_method("GlobNonAsciiFoo", "bar"));
        assert!(idx.definition_build_facts().failures.is_empty(), "{:?}", idx.definition_build_facts());
        assert!(idx.definition_build_facts().unclassified.is_empty());
    } else {
        assert!(clean);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #1122 item 1: `[sig, Sig]` under a lettered non-ASCII ancestor
/// (`café/`) loads `sig/a.rbs` ONCE on a folding volume (the ancestor's
/// UTF8-MAC spelling is not rendered, so the scan stands down, but the stored
/// names still collapse both keys).
#[test]
fn case_variant_paths_under_non_ascii_lettered_ancestor_dedup() {
    let base = std::env::temp_dir().join(format!("rigor_glob_spelling_cafe_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let dir = base.join("caf\u{e9}");
    std::fs::create_dir_all(dir.join("sig")).unwrap();
    std::fs::write(
        dir.join("sig/a.rbs"),
        "class GlobCafeFoo\n  def bar: () -> Integer\nend\n",
    )
    .unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    let dir = base.join("caf\u{e9}");
    let folds_case = cfg!(target_os = "macos") && dir.join("Sig").is_dir();
    if !folds_case {
        // A case-sensitive volume has two distinct directories; the reference
        // loads both files, so the port must too.
        std::fs::create_dir_all(dir.join("Sig")).unwrap();
        std::fs::write(
            dir.join("Sig/b.rbs"),
            "class GlobCafeBar\n  def baz: () -> Integer\nend\n",
        )
        .unwrap();
    }
    let (files, clean) = project_sig_files(&[dir.join("sig"), dir.join("Sig")], &[]);
    assert_eq!(files.len(), if folds_case { 1 } else { 2 }, "{files:?}");
    if folds_case {
        assert!(!clean, "the unrenderable ancestor stands the scan down");
        let idx = CoreData::load_for_project(&[], &[dir.join("sig"), dir.join("Sig")]);
        assert!(idx.class_has_method("GlobCafeFoo", "bar"));
        assert!(idx.definition_build_facts().failures.is_empty(), "{:?}", idx.definition_build_facts());
        assert!(idx.definition_build_facts().unclassified.is_empty());
    } else {
        assert!(clean);
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #1122 item 3: one pass resolving many sibling gem `sig/` dirs lists
/// each shared parent (notably `gems/`, which holds every gem dir) once. A
/// fresh cache is charged each shared ancestor only once; adding a sibling
/// adds only its own gem-dir parent, not another walk of `gems/`.
#[test]
fn sibling_sig_dirs_share_the_per_parent_read_dir_memo() {
    let base = std::env::temp_dir().join(format!("rigor_glob_spelling_memo_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let gems = base.join("ruby/4.0.0/gems");
    let n = 24;
    for i in 0..n {
        std::fs::create_dir_all(gems.join(format!("gem-{i}-1.0/sig"))).unwrap();
    }
    let base = std::fs::canonicalize(&base).unwrap();
    let dirs: Vec<PathBuf> = (0..n)
        .map(|i| base.join(format!("ruby/4.0.0/gems/gem-{i}-1.0/sig")))
        .collect();
    let mut cache = GlobRootCache::new();
    let first = ruby_glob_root_parts(&dirs[0], &mut cache);
    assert_eq!(first.rendered, Some(dirs[0].clone()));
    let after_first = cache.read_dir_calls;
    for d in &dirs[1..] {
        let spelled = ruby_glob_root_parts(d, &mut cache);
        assert_eq!(spelled.rendered, Some(d.clone()));
        assert_eq!(spelled.stored, Some(d.clone()));
    }
    let added = cache.read_dir_calls - after_first;
    assert!(
        added < n,
        "each sibling sig dir lists only its own new parent, not shared ancestors (added {added})"
    );
    let _ = std::fs::remove_dir_all(&base);
}
