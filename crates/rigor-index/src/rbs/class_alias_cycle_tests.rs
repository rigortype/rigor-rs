use super::*;

/// rigor-rs#854: load a project `sig/` holding several named files.
fn load(tag: &str, files: &[(&str, &str)]) -> (CoreData, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rigor_class_alias_cycle_{tag}"));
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

fn param_class(ov: &OverloadSignature, idx: usize) -> Option<&'static str> {
    match &ov.required_positionals[idx] {
        RetainedParamType::ClassInstance(name, _) => Some(name),
        _ => None,
    }
}

fn assert_class_down(idx: &CoreData, class: &str, methods: &[&str]) {
    assert!(
        idx.class_has_method(class, "zork"),
        "{class}: absence must stay unwitnessed"
    );
    for &method in methods {
        assert_eq!(idx.method_arity(class, method), None, "{class}#{method} arity");
        assert_eq!(
            idx.method_overloads(class, method),
            None,
            "{class}#{method} overloads"
        );
        assert_eq!(
            idx.method_return(class, method),
            None,
            "{class}#{method} return"
        );
    }
}

/// Issue #854: a top-level class-alias cycle named by one instance method
/// takes the whole class definition (both sides) down, while a same-file
/// sibling that does not mention the alias stays buildable. No
/// `definition-build-facts` row is inserted (the coverage warning is a
/// separate gap).
#[test]
fn alias_cycle_stands_down_class_both_sides_and_keeps_sibling() {
    let (idx, dir) = load_one(
        "issue",
        "class A1 = B1\nclass B1 = A1\n\
         class N\nend\nmodule N::M\nend\nclass N::M::X\nend\n\
         class Multi\n  def cy: (A1 x) -> void\n  def m: (N::M::X x) -> void\n\
           def self.s: (Integer i) -> String\nend\n\
         class Sibling\n  def m: (String s) -> void\nend\n",
    );
    assert_class_down(&idx, "Multi", &["cy", "m"]);
    assert_eq!(idx.singleton_method_arity("Multi", "s"), None);
    assert_eq!(idx.singleton_method_return("Multi", "s"), None);
    assert_eq!(
        idx.singleton_method_overloads("Multi", "s"),
        None
    );
    assert!(
        !idx.definition_build_facts().failures.contains_key("Multi"),
        "the coverage warning row stays out of this slice"
    );
    // Same-file sibling stays buildable and witnesses absence.
    assert!(!idx.class_has_method("Sibling", "zork"));
    assert_eq!(idx.method_arity("Sibling", "m"), Some((1, Some(1))));
    let sibling = idx
        .method_overloads("Sibling", "m")
        .expect("Sibling#m overloads must stay present");
    assert_eq!(param_class(&sibling[0], 0), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// P1-P4: every alias-normalisation failure shape — unresolvable target,
/// self-alias, 3-cycle, module alias to a missing module — stands the naming
/// class down, including its clean sibling method.
#[test]
fn all_alias_normalisation_failure_shapes_poison_the_class() {
    let (idx, dir) = load_one(
        "shapes",
        "class A1 = B1\nclass B1 = A1\n\
         class Broken = Nowhere::Thing\n\
         class SelfA = SelfA\n\
         class ChainA = ChainB\nclass ChainB = ChainC\nclass ChainC = ChainA\n\
         module MBad = MissingMod\n\
         class P1\n  def m: (String s) -> void\n  def p: (Broken x) -> void\nend\n\
         class P2\n  def m: (String s) -> void\n  def p: (SelfA x) -> void\nend\n\
         class P3\n  def m: (String s) -> void\n  def p: (ChainA x) -> void\nend\n\
         class P4\n  def m: (String s) -> void\n  def p: (MBad x) -> void\nend\n",
    );
    for class in ["P1", "P2", "P3", "P4"] {
        assert_class_down(&idx, class, &["m", "p"]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// P5/P6: instance attribute types and return-only references are in the
/// validated priority-0 set and poison the whole class.
#[test]
fn attr_and_return_only_alias_mentions_poison_the_class() {
    let (idx, dir) = load_one(
        "attr_return",
        "class A1 = B1\nclass B1 = A1\n\
         class Attr\n  attr_reader bad: A1\n  def m: (String s) -> void\nend\n\
         class RetOnly\n  def r: () -> A1\n  def m: (String s) -> void\nend\n",
    );
    assert_class_down(&idx, "Attr", &["bad", "m"]);
    assert_class_down(&idx, "RetOnly", &["r", "m"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// P7: the failure propagates transitively down the superclass chain, even
/// though the subclass declares no alias and has its own clean method.
#[test]
fn poisoned_class_reaches_subclasses_transitively() {
    let (idx, dir) = load_one(
        "subclass",
        "class A1 = B1\nclass B1 = A1\n\
         class Multi\n  def cy: (A1 x) -> void\n  def m: (String s) -> void\nend\n\
         class Sub < Multi\n  def extra: (String s) -> void\nend\n\
         class Sub2 < Sub\n  def extra: (String s) -> void\nend\n",
    );
    assert_class_down(&idx, "Multi", &["cy", "m"]);
    assert_class_down(&idx, "Sub", &["extra", "m"]);
    assert_class_down(&idx, "Sub2", &["extra", "m"]);
    assert_eq!(idx.singleton_method_arity("Sub", "extra"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// P8/P9: the failure does NOT propagate through `include` or `prepend`. A
/// poisoned module stands down itself, but its includer/prepender keeps its
/// own clean instance method.
#[test]
fn include_and_prepend_do_not_propagate_poisoning() {
    let (idx, dir) = load_one(
        "mixin",
        "class A1 = B1\nclass B1 = A1\n\
         module BadM\n  def bad: (A1 x) -> void\nend\n\
         class Includer\n  include BadM\n  def m: (String s) -> void\nend\n\
         class Pre\n  prepend BadM\n  def m: (String s) -> void\nend\n",
    );
    assert_class_down(&idx, "BadM", &["bad"]);
    for class in ["Includer", "Pre"] {
        assert_eq!(idx.method_arity(class, "m"), Some((1, Some(1))), "{class}");
        let ovs = idx
            .method_overloads(class, "m")
            .unwrap_or_else(|| panic!("{class}#m overloads must stay present"));
        assert_eq!(param_class(&ovs[0], 0), Some("String"), "{class}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Must-still-fire controls: resolvable aliases (`Ok` → `String`,
/// `A` → `B` → `String`), a plain class, and a singleton-only mention of a
/// missing alias all keep their overloads; the resolved parameter names stay
/// `String` / `MissingAlias` (the alias name, not its target).
#[test]
fn resolvable_aliases_and_singleton_only_mention_stay_buildable() {
    let (idx, dir) = load_one(
        "controls",
        "class Ok = String\n\
         class AliasOk\n  def m: (Ok x) -> void\nend\n\
         class Good\n  def m: (String s) -> void\nend\n\
         class A = B\nclass B = String\n\
         class ChainOk\n  def m: (A x) -> void\nend\n\
         class MissingAlias = Nowhere::Thing\n\
         class OnlySingleton\n  def self.bad: (MissingAlias x) -> void\n\
           def m: (String s) -> void\nend\n",
    );
    for class in ["Good", "AliasOk", "ChainOk", "OnlySingleton"] {
        assert!(!idx.class_has_method(class, "zork"), "{class}: witnesses absence");
        assert_eq!(idx.method_arity(class, "m"), Some((1, Some(1))), "{class}");
        let ovs = idx
            .method_overloads(class, "m")
            .unwrap_or_else(|| panic!("{class}#m overloads must stay present"));
        assert_eq!(ovs.len(), 1, "{class}");
        assert_eq!(param_class(&ovs[0], 0), Some("String"), "{class}");
    }
    let bad = idx
        .singleton_method_overloads("OnlySingleton", "bad")
        .expect("OnlySingleton.bad overloads must stay present");
    assert_eq!(bad.len(), 1);
    assert_eq!(param_class(&bad[0], 0), Some("MissingAlias"));
    assert_eq!(idx.singleton_method_arity("OnlySingleton", "bad"), Some((1, Some(1))));
    // The alias name counts as known (`env.class_decls ∪ class_alias_decls`),
    // so the parameter-side undefined-class gate does not decline it.
    assert!(idx.knows_class("MissingAlias"));
    assert!(idx.knows_qualified_class("MissingAlias"));
    assert!(!idx.knows_declared_class("MissingAlias"));
    assert!(!idx.knows_declared_qualified_class("MissingAlias"));
    assert!(idx.knows_declared_class("Good"));
    let _ = std::fs::remove_dir_all(&dir);
}
