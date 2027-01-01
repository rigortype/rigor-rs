use super::*;

/// A fresh temp directory with the given relative files (`(path, contents)`).
fn tree(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rigor_hidden_collection_sig_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (rel, contents) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }
    std::fs::canonicalize(&dir).unwrap()
}

fn relative_keys(files: &std::collections::BTreeMap<String, conformance::Phase>, root: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = files
        .keys()
        .filter_map(|key| {
            std::path::Path::new(key)
                .strip_prefix(root)
                .ok()
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    out.sort();
    out
}

const NORMAL: &str = "class HiddenSigNormal\n  def value: () -> Integer\nend\n";
const HIDDEN: &str = "class HiddenSigHidden\n  def value: () -> String\nend\n";

/// Issue #1510 (upstream #3967 / #3030): a collection gem directory drops every
/// file below a `_`-prefixed directory at any depth, while a `_`-prefixed FILE
/// name and a non-`_` directory still load.
#[test]
fn collection_walk_drops_hidden_directories_at_any_depth() {
    let root = tree(
        "collection",
        &[
            ("sig/gem.rbs", NORMAL),
            ("sig/_private.rbs", HIDDEN),
            ("sig/_test/bad.rbs", HIDDEN),
            ("sig/_patches/inner/deep.rbs", HIDDEN),
            ("lib/_scripts/x.rbs", HIDDEN),
            ("lib/gem.rbs", NORMAL),
        ],
    );
    let (files, clean) = project_sig_files(&[], &[root.clone()]);
    assert!(clean);
    assert_eq!(
        relative_keys(&files, &root),
        vec![
            "lib/gem.rbs".to_string(),
            "sig/_private.rbs".to_string(),
            "sig/gem.rbs".to_string(),
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The root itself (and any `_`-prefixed component ABOVE it) is not part of
/// the relative path: a `_`-prefixed root still reads its own files, while a
/// `_`-prefixed directory below it is dropped. Matches
/// `RbsCollectionDiscovery.hidden_file?`'s `relative.ascend.drop(1)`.
#[test]
fn collection_root_itself_may_be_underscore_prefixed() {
    let root = tree(
        "root_underscore",
        &[
            ("_collection/mygem/_v1/gem.rbs", NORMAL),
            ("_collection/mygem/_v1/_test/bad.rbs", HIDDEN),
        ],
    );
    let gem_root = root.join("_collection/mygem/_v1");
    let (files, clean) = project_sig_files(&[], &[gem_root.clone()]);
    assert!(clean);
    assert_eq!(relative_keys(&files, &gem_root), vec!["gem.rbs".to_string()]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Project `signature_paths:` directories are read whole: the hidden-directory
/// filter applies only to the collection phase.
#[test]
fn project_signature_paths_are_not_filtered() {
    let root = tree(
        "project",
        &[
            ("sig/_test/bad.rbs", HIDDEN),
            ("sig/_private.rbs", HIDDEN),
            ("sig/gem.rbs", NORMAL),
        ],
    );
    let sig = root.join("sig");
    let (files, clean) = project_sig_files(&[sig.clone()], &[]);
    assert!(clean);
    assert_eq!(
        relative_keys(&files, &sig),
        vec![
            "_private.rbs".to_string(),
            "_test/bad.rbs".to_string(),
            "gem.rbs".to_string(),
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// End-to-end ingest: the hidden file's declarations never enter the index
/// through the collection walk, while a project `signature_paths:` copy does.
#[test]
fn hidden_collection_declarations_are_not_ingested() {
    let root = tree(
        "ingest",
        &[
            ("gem/sig/gem.rbs", NORMAL),
            ("gem/sig/_test/bad.rbs", HIDDEN),
            ("proj/sig/_test/bad.rbs", HIDDEN),
        ],
    );
    let collection = CoreData::load_for_project_parts(&[], &[], &[root.join("gem")]);
    assert!(collection.is_qualified_project_sig_class("HiddenSigNormal"));
    assert!(collection.qualified_class_has_method("HiddenSigNormal", "value"));
    assert!(!collection.is_qualified_project_sig_class("HiddenSigHidden"));

    let project = CoreData::load_for_project_parts(&[], &[root.join("proj/sig")], &[]);
    assert!(project.is_qualified_project_sig_class("HiddenSigHidden"));
    assert!(project.qualified_class_has_method("HiddenSigHidden", "value"));
    let _ = std::fs::remove_dir_all(&root);
}
