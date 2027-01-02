use super::*;

fn tree(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rigor_project_authored_interface_{tag}_{}",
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

const CLOSABLE: &str = "interface _Closable\n  def close: () -> void\nend\n";
const GEM_QUACKER: &str = "interface _GemQuacker\n  def quack: () -> String\nend\n";

/// Issue #1522 (upstream #3597): a project `signature_paths:` interface is
/// project-authored, with or without the leading `::`; bundled interfaces and
/// undeclared names are not.
#[test]
fn project_signature_interface_is_project_authored() {
    let root = tree("project", &[("sig/iface.rbs", CLOSABLE)]);
    let idx = CoreData::load_for_project(&[], &[root.join("sig")]);
    assert!(idx.project_authored_interface("_Closable"));
    assert!(idx.project_authored_interface("::_Closable"));
    assert!(idx.interface_methods("_Closable").is_some_and(|m| m == ["close"]));
    // Bundled interfaces and names no file declares are not the project's.
    assert!(!idx.project_authored_interface("_ToStr"));
    assert!(!idx.project_authored_interface("_Nope"));
    // Inline RBS is declined by the port, so an inline-only interface never
    // enters the index as project-authored (safe coverage loss).
    assert!(!idx.project_authored_interface("_Honker"));
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #1522 (upstream #3597): an interface a collection gem directory
/// declares is NOT project-authored, even beside a project interface in the
/// same run; the project's own interface stays authored.
#[test]
fn collection_interface_is_not_project_authored() {
    let root = tree(
        "collection",
        &[
            ("gem/1.0/quack.rbs", GEM_QUACKER),
            ("sig/mine.rbs", CLOSABLE),
        ],
    );
    let idx = CoreData::load_for_project_parts(
        &[],
        &[root.join("sig")],
        &[root.join("gem/1.0")],
    );
    assert!(idx.project_authored_interface("_Closable"));
    assert!(!idx.project_authored_interface("_GemQuacker"));
    assert!(idx.interface_methods("_GemQuacker").is_some_and(|m| m == ["quack"]));
    let _ = std::fs::remove_dir_all(&root);
}

/// A nested interface is tracked under its qualified name; a leaf-only lookup
/// is not the declaration the reference's `interface_definition` would find.
#[test]
fn nested_project_interface_is_keyed_qualified() {
    let root = tree(
        "nested",
        &[(
            "sig/nested.rbs",
            "module Outer\n  interface _Nested\n    def go: () -> void\n  end\nend\n",
        )],
    );
    let idx = CoreData::load_for_project(&[], &[root.join("sig")]);
    assert!(idx.project_authored_interface("Outer::_Nested"));
    assert!(!idx.project_authored_interface("_Nested"));
    let _ = std::fs::remove_dir_all(&root);
}
