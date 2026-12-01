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
