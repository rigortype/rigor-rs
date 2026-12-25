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

/// rigor-rs#1385 section 2(a): a recursive include through a module alias
/// raises `RecursiveAncestorError` on the reference, so the includer (with or
/// without an overload-only member) must not answer signatures.
#[test]
fn recursive_module_alias_include_declines() {
    for (tag, overload) in [
        (
            "s2a_with_overload",
            "  def m1: (Integer) -> String | ...\n",
        ),
        ("s2a_plain", ""),
    ] {
        let src = format!(
            "module M1\n  include L0\n  def m1: () -> String\nend\n\
             module L0 = M1\n\
             class K4\n  include L0\n{overload}  def i: () -> String\nend\n"
        );
        let (idx, dir) = load_one(tag, &src);
        assert!(idx.class_has_method("K4", "zork"), "{tag}: instance must decline");
        assert!(
            idx.class_has_singleton_method("K4", "zork"),
            "{tag}: singleton must decline"
        );
        assert_eq!(idx.method_return("K4", "i"), None, "{tag}");
        assert_eq!(idx.method_arity("K4", "i"), None, "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Mutual includes through aliases.
    let (idx, dir) = load_one(
        "s2a_mutual_alias",
        "module M1\n  include L2\n  def m1: () -> String\nend\n\
         module M2\n  include L1\n  def m2: () -> String\nend\n\
         module L1 = M1\n\
         module L2 = M2\n\
         class K4\n  include L1\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("K4", "zork"));
    assert!(idx.class_has_singleton_method("K4", "zork"));
    assert_eq!(idx.method_return("K4", "i"), None);
    let _ = std::fs::remove_dir_all(&dir);

    // Superclass cycle written through an alias.
    let (idx, dir) = load_one(
        "s2a_super_alias",
        "class A < BA\nend\nclass B < A\nend\nclass BA = B\n\
         class K < A\n  def i: () -> String\n  def self.y: () -> String\nend\n",
    );
    assert!(idx.class_has_method("K", "zork"));
    assert!(idx.class_has_singleton_method("K", "zork"));
    assert_eq!(idx.method_return("K", "i"), None);
    assert_eq!(idx.singleton_method_return("K", "y"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1385 section 3: a generic interface self-type with missing or
/// surplus arguments fails the module and its includer on the reference
/// (`InvalidTypeApplicationError`), including the singleton arity row.
#[test]
fn generic_interface_self_type_wrong_arity_declines() {
    let (idx, dir) = load_one(
        "s3_interface_self_type_arity",
        "interface _G[T]\n  def q: () -> T\nend\n\
         module A2 : _G\n  def self.y: () -> String\nend\n\
         class C2\n  include A2\n  def i: () -> String\nend\n",
    );
    for q in ["A2", "C2"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton must decline"
        );
    }
    assert_eq!(idx.singleton_method_return("A2", "y"), None);
    assert_eq!(idx.singleton_method_arity("A2", "y"), None);
    assert_eq!(idx.method_return("C2", "i"), None);
    assert_eq!(idx.method_arity("C2", "i"), None);
    let _ = std::fs::remove_dir_all(&dir);

    // Controls: the right argument count, and arguments filled in through
    // type-parameter defaults, stay buildable and witness absence.
    let (idx, dir) = load_one(
        "s3_interface_self_type_controls",
        "interface _G[T]\n  def q: () -> T\nend\n\
         interface _D[T, U = String]\n  def d: () -> U\nend\n\
         module A : _G[Integer]\n  def self.y: () -> String\nend\n\
         module D1 : _D[Integer]\n  def self.y: () -> String\nend\n\
         module D2 : _D[Integer, Symbol]\n  def self.y: () -> String\nend\n\
         module D0 : _D\n  def self.y: () -> String\nend\n\
         module D3 : _D[Integer, Symbol, String]\n  def self.y: () -> String\nend\n",
    );
    for q in ["A", "D1", "D2"] {
        assert!(!idx.class_has_singleton_method(q, "zork"), "{q}");
        assert_eq!(idx.singleton_method_return(q, "y"), Some("String"), "{q}");
        assert_eq!(idx.singleton_method_arity(q, "y"), Some((0, Some(0))), "{q}");
    }
    for q in ["D0", "D3"] {
        assert!(idx.class_has_singleton_method(q, "zork"), "{q}");
        assert_eq!(idx.singleton_method_return(q, "y"), None, "{q}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // Nested namespace, module-alias path, and declarations split across two
    // files in either order.
    let (idx, dir) = load_one(
        "s3_interface_self_type_nested",
        "module N\n  interface _G[T]\n    def q: () -> T\n  end\n\
         module A : _G\n    def self.y: () -> String\n  end\n\
         module B : _G[Integer]\n    def self.y: () -> String\n  end\n\
         module M = N\n\
         module C : M::_G\n    def self.y: () -> String\n  end\nend\n",
    );
    for q in ["N::A", "N::C"] {
        assert_eq!(idx.singleton_method_return(q, "y"), None, "{q}");
        assert_eq!(idx.singleton_method_arity(q, "y"), None, "{q}");
    }
    assert_eq!(idx.singleton_method_return("N::B", "y"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);

    for (tag, files) in [
        (
            "s3_split_interface_first",
            [
                ("a.rbs", "interface _G[T]\n  def q: () -> T\nend\n"),
                ("b.rbs", "module A : _G\n  def self.y: () -> String\nend\n"),
            ],
        ),
        (
            "s3_split_module_first",
            [
                ("a.rbs", "module A : _G\n  def self.y: () -> String\nend\n"),
                ("b.rbs", "interface _G[T]\n  def q: () -> T\nend\n"),
            ],
        ),
    ] {
        let (idx, dir) = load(tag, &files);
        assert_eq!(idx.singleton_method_return("A", "y"), None, "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1385 section 3 control: an interface `include` with the wrong
/// argument count is normalized by RBS without `InvalidTypeApplicationError`,
/// so the class still builds and fires.
#[test]
fn interface_mixin_arity_controls_stay_buildable() {
    let (idx, dir) = load_one(
        "s3_interface_mixin_arity",
        "interface _G[T]\n  def q: () -> T\nend\n\
         class C\n  include _G\n  def i: () -> String\nend\n",
    );
    assert_eq!(idx.method_return("C", "i"), Some("String"));
    assert!(!idx.class_has_method("C", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1385 section 4(a): a class whose superclass is a module fails with
/// `InheritModuleError`; a module self-typed on it (and its includers /
/// prependers / subclasses) must not build, while an `extend`er loses only
/// its singleton side. The existing exact warning row stays.
#[test]
fn module_superclass_self_type_declines() {
    let (idx, dir) = load_one(
        "s4a_module_superclass",
        "class U3 < Comparable\nend\n\
         module A3 : U3\n  def self.y: () -> String\nend\n\
         class C3\n  include A3\n  def i: () -> String\nend\n\
         class P3\n  prepend A3\n  def i: () -> String\nend\n\
         class E3\n  extend A3\n  def self.y: () -> String\n  def i: () -> String\nend\n\
         class S3 < C3\n  def i: () -> String\nend\n",
    );
    for q in ["U3", "A3", "C3", "P3", "S3"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton must decline"
        );
    }
    assert_eq!(idx.singleton_method_return("A3", "y"), None);
    assert_eq!(idx.singleton_method_arity("A3", "y"), None);
    assert_eq!(idx.method_return("C3", "i"), None);
    assert_eq!(idx.singleton_method_return("C3", "y"), None);
    // `extend` fails only the singleton side.
    assert!(!idx.class_has_method("E3", "zork"));
    assert!(idx.class_has_singleton_method("E3", "zork"));
    assert_eq!(idx.method_return("E3", "i"), Some("String"));
    assert_eq!(idx.singleton_method_return("E3", "y"), None);
    // The reconstructed InheritModuleError rows are unchanged.
    for q in ["U3", "A3", "C3"] {
        let f = idx
            .definition_build_facts()
            .failures
            .get(q)
            .unwrap_or_else(|| panic!("{q}: expected InheritModuleError row"));
        assert_eq!(f.error_class, "RBS::InheritModuleError", "{q}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1385 section 4(a) shapes: a module superclass through a class
/// alias, nested namespace, other declaration order, and split across files;
/// a class superclass (direct or aliased) stays buildable.
#[test]
fn module_superclass_self_type_alias_nested_and_split() {
    let (idx, dir) = load_one(
        "s4a_module_superclass_alias",
        "module M\nend\n\
         class M2 = M\n\
         class U < M2\nend\n\
         module A : U\n  def self.y: () -> String\nend\n\
         module N\n  module M3\n  end\n\
         class U4 < M3\n  end\n\
         module A4 : U4\n    def self.y: () -> String\n  end\nend\n",
    );
    assert_eq!(idx.singleton_method_return("A", "y"), None);
    assert_eq!(idx.singleton_method_arity("A", "y"), None);
    assert_eq!(idx.singleton_method_return("N::A4", "y"), None);
    assert_eq!(idx.singleton_method_arity("N::A4", "y"), None);
    let _ = std::fs::remove_dir_all(&dir);

    for (tag, files) in [
        (
            "s4a_split_module_first",
            [
                ("a.rbs", "module M\nend\n"),
                (
                    "b.rbs",
                    "class U < M\nend\nmodule A : U\n  def self.y: () -> String\nend\n",
                ),
            ],
        ),
        (
            "s4a_split_class_first",
            [
                (
                    "a.rbs",
                    "class U < M\nend\nmodule A : U\n  def self.y: () -> String\nend\n",
                ),
                ("b.rbs", "module M\nend\n"),
            ],
        ),
    ] {
        let (idx, dir) = load(tag, &files);
        assert_eq!(idx.singleton_method_return("A", "y"), None, "{tag}");
        assert_eq!(idx.singleton_method_arity("A", "y"), None, "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    let (idx, dir) = load_one(
        "s4a_module_superclass_controls",
        "class Good\n  def i: () -> String\nend\n\
         class UGood < Good\n  def self.y: () -> String\nend\n\
         module AGood : UGood\n  def self.y: () -> String\nend\n\
         class GoodAlias = Good\n\
         class UAlias < GoodAlias\n  def self.y: () -> String\nend\n\
         module AAlias : UAlias\n  def self.y: () -> String\nend\n",
    );
    assert!(!idx.class_has_singleton_method("AGood", "zork"));
    assert_eq!(idx.singleton_method_return("AGood", "y"), Some("String"));
    assert_eq!(idx.singleton_method_arity("AGood", "y"), Some((0, Some(0))));
    assert_eq!(idx.singleton_method_return("AAlias", "y"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1385 section 4(b): a same-leaf interface in another namespace
/// must not supply the alias original of the interface actually included;
/// declaration order does not change the answer. A failing interface's
/// include/prepend fails the instance side, extend the singleton side.
#[test]
fn same_leaf_interface_alias_original_fails_both_orders() {
    for (tag, n1_first) in [("s4b_n1_first", true), ("s4b_n2_first", false)] {
        let n1 = "module N1\n  interface _I\n    def m0: () -> String\n  end\nend\n";
        let n2 = "module N2\n  interface _I\n    def m1: () -> String\n    alias m3 m0\n  end\n\
                  module M1\n    include _I\n  end\n\
                  class K3\n    extend M1\n    def self.y: () -> String\n  end\nend\n";
        let src = if n1_first {
            format!("{n1}{n2}")
        } else {
            format!("{n2}{n1}")
        };
        let (idx, dir) = load_one(tag, &src);
        assert_eq!(idx.singleton_method_return("N2::K3", "y"), None, "{tag}");
        assert_eq!(idx.singleton_method_arity("N2::K3", "y"), None, "{tag}");
        assert!(
            idx.qualified_class_has_method("N2::M1", "zork"),
            "{tag}: M1 instance must decline"
        );
        assert!(
            idx.class_has_singleton_method("N2::M1", "zork"),
            "{tag}: M1 singleton must decline"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Controls: the same shape with the alias original declared on N2::_I
    // builds and resolves; a failing interface include/extend splits sides.
    let (idx, dir) = load_one(
        "s4b_valid_same_leaf_control",
        "module N1\n  interface _I\n    def m0: () -> String\n  end\nend\n\
         module N2\n  interface _I\n    def m1: () -> String\n    def m0: () -> String\n    alias m3 m0\n  end\n\
           module M1\n    include _I\n  end\n\
           class K3\n    extend M1\n    def self.y: () -> String\n  end\nend\n",
    );
    assert_eq!(idx.singleton_method_return("N2::K3", "y"), Some("String"));
    assert_eq!(idx.singleton_method_arity("N2::K3", "y"), Some((0, Some(0))));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load_one(
        "s4b_failing_interface_mixins",
        "interface _I\n  def m1: () -> String\n  alias m3 m0\nend\n\
         class C\n  include _I\n  def i: () -> String\nend\n\
         class E\n  extend _I\n  def self.y: () -> String\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("C", "zork"));
    assert!(idx.class_has_singleton_method("C", "zork"));
    assert_eq!(idx.method_return("C", "i"), None);
    assert!(!idx.class_has_method("E", "zork"));
    assert_eq!(idx.method_return("E", "i"), Some("String"));
    assert!(idx.class_has_singleton_method("E", "zork"));
    assert_eq!(idx.singleton_method_return("E", "y"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1385 section 2(a) controls: a direct self-include keeps its
/// reconstructed `RecursiveAncestorError` row; repeated and diamond includes
/// (including through an alias) are not cycles and stay buildable.
#[test]
fn recursive_alias_include_controls_stay_buildable() {
    let (idx, dir) = load_one(
        "s2a_direct_self_include",
        "module M1\n  include M1\n  def m1: () -> String\nend\n\
         class K4\n  include M1\n  def m1: (Integer) -> String | ...\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("K4", "zork"));
    assert!(idx.class_has_singleton_method("K4", "zork"));
    let f = idx
        .definition_build_facts()
        .failures
        .get("K4")
        .expect("direct cycle keeps its exact failure");
    assert_eq!(f.error_class, "RBS::RecursiveAncestorError");
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load_one(
        "s2a_repeated_diamond",
        "module M\n  def m: () -> String\nend\n\
         module P\n  include M\nend\n\
         module Q\n  include M\nend\n\
         class K\n  include M\n  include M\n  def i: () -> String\nend\n\
         class D\n  include P\n  include Q\n  def i: () -> String\nend\n",
    );
    for q in ["K", "D"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: must still witness absence");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton must still witness absence"
        );
        assert_eq!(idx.method_return(q, "i"), Some("String"), "{q}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // A valid module-alias include whose overload-only member continues a base
    // in the included module stays buildable and witnesses absence.
    let (idx, dir) = load_one(
        "s2a_valid_alias_overload",
        "module M\n  def m1: () -> String\nend\n\
         module L = M\n\
         class K\n  include L\n  def m1: (Integer) -> String | ...\nend\n",
    );
    assert_eq!(idx.method_return("K", "m1"), Some("String"));
    assert_eq!(idx.method_arity("K", "m1"), Some((0, Some(1))));
    let _ = std::fs::remove_dir_all(&dir);
}
