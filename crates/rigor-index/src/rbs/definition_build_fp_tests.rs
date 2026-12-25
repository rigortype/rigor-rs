use super::*;

/// rigor-rs#1385: load a project `sig/` holding several named files.
fn load(tag: &str, files: &[(&str, &str)]) -> (CoreData, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rigor_definition_build_fp_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, src) in files {
        std::fs::write(dir.join(name), src).unwrap();
    }
    (CoreData::load_for_project(&[], std::slice::from_ref(&dir)), dir)
}

fn load_one(tag: &str, src: &str) -> (CoreData, std::path::PathBuf) {
    load(tag, &[("a.rbs", src)])
}

/// rigor-rs#1385 section 1: an overloading-only method on a project `Object`
/// whose original is only in `BasicObject` fails every module's implicit
/// `Object` self-type pre-import (and explicit `: Object`); the module's
/// singleton build goes with it (`A.y.zork`, `A.y(1)`).
#[test]
fn implicit_object_overload_only_fails_implicit_object_modules() {
    let (idx, dir) = load_one(
        "s1_implicit_object_overload",
        "class Object\n  def __id__: (Integer) -> String | ...\nend\n\
         module A\n  def self.y: () -> String\nend\n\
         module B : Object\n  def self.y: () -> String\nend\n",
    );
    for q in ["A", "B"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton must decline"
        );
        assert_eq!(idx.singleton_method_return(q, "y"), None, "{q}");
        assert_eq!(idx.singleton_method_arity(q, "y"), None, "{q}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // Controls: overload-only methods whose originals are in Object's
    // `define_instance` surface (Kernel's `tap` / `to_s`) keep every module
    // buildable and witnessing absence.
    let (idx, dir) = load_one(
        "s1_implicit_object_overload_controls",
        "class Object\n  def tap: (Integer) -> String | ...\n  def to_s: (Integer) -> String | ...\nend\n\
         module A\n  def self.y: () -> String\nend\n",
    );
    assert!(!idx.class_has_method("A", "zork"));
    assert!(!idx.class_has_singleton_method("A", "zork"));
    assert_eq!(idx.singleton_method_return("A", "y"), Some("String"));
    assert_eq!(idx.singleton_method_arity("A", "y"), Some((0, Some(0))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1385 section 2(b): the same `Object` overload-only failure reached
/// through a module alias include (`include L0` where `module L0 = M3`), with
/// or without an overloading-only `m0` on the including module.
#[test]
fn implicit_object_overload_only_reaches_module_alias_includer() {
    for (tag, m0) in [
        ("s2b_with_m0", "  def m0: (Integer) -> String | ...\n"),
        ("s2b_without_m0", ""),
    ] {
        let src = format!(
            "class Object\n  def ==: (Integer) -> bool | ...\nend\n\
             module M3\n  def m0: () -> String\nend\n\
             module L0 = M3\n\
             module M1\n  include L0\n{m0}  def self.y: () -> String\nend\n"
        );
        let (idx, dir) = load_one(tag, &src);
        assert!(idx.class_has_method("M1", "zork"), "{tag}: instance must decline");
        assert!(
            idx.class_has_singleton_method("M1", "zork"),
            "{tag}: singleton must decline"
        );
        assert_eq!(idx.singleton_method_return("M1", "y"), None, "{tag}");
        assert_eq!(idx.singleton_method_arity("M1", "y"), None, "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
