use super::*;

/// rigor-rs#1105: load a project `sig/` holding one file.
fn load(tag: &str, src: &str) -> (CoreData, std::path::PathBuf) {
    load_files(tag, &[("s.rbs", src)])
}

/// Load a project `sig/` holding several named files.
fn load_files(tag: &str, files: &[(&str, &str)]) -> (CoreData, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rigor_structural_failure_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, src) in files {
        std::fs::write(dir.join(name), src).unwrap();
    }
    (CoreData::load_for_project(&[], std::slice::from_ref(&dir)), dir)
}

/// Each shape fails `A`'s instance build on the reference, which reads
/// `Dynamic[top]` for `A.new.foo` and `A.zzz` alike. The witnesses decline,
/// and the run-level row declines too (the shape is unclassified) unless it
/// is the superclass mismatch the row already prints exactly.
#[test]
fn instance_side_failures_decline_both_sides() {
    let cases = [
        ("supermis", "class A < Integer\nend\nclass A < String\nend\n", false),
        ("argsmis", "class A < Array[Integer]\nend\nclass A < Array[String]\nend\n", true),
        ("ivar", "class A\n  @a: Integer\n  @a: String\nend\n", true),
        ("ivreopen", "class A\n  @a: Integer\nend\nclass A\n  @a: Integer\nend\n", true),
        ("superarity", "class A < Hash\nend\n", true),
        ("mixinarity", "class A\n  include Enumerable\nend\n", true),
        ("alias", "class A\n  alias y x\nend\n", true),
        ("modalias", "module M\n  alias y nope\nend\nclass A\n  include M\nend\n", true),
    ];
    for (tag, src, unclassified) in cases {
        let (idx, dir) = load(tag, src);
        assert!(idx.class_has_method("A", "foo"), "{tag}: instance side must decline");
        assert!(idx.class_has_singleton_method("A", "zzz"), "{tag}: singleton side must decline");
        assert_eq!(
            idx.definition_build_facts().unclassified.contains("A"),
            unclassified,
            "{tag}: row classification"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A descendant of a class whose build fails fails with it.
#[test]
fn descendant_of_failing_class_declines() {
    let (idx, dir) = load("descend", "class A < Hash\nend\nclass B < A\nend\n");
    assert!(idx.class_has_method("B", "foo"));
    assert!(idx.class_has_singleton_method("B", "zzz"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Singleton-side shapes (an `extend` with the wrong argument count, an
/// unknown singleton alias original, a duplicated `self.@a`) leave the
/// instance side buildable: `A.new.foo` still fires on the reference.
#[test]
fn singleton_side_failures_keep_instance_witness() {
    let cases = [
        ("ext", "module M[T]\nend\nclass A\n  extend M\nend\n"),
        ("salias", "class A\n  alias self.y self.x\nend\n"),
        ("civar", "class A\n  self.@a: Integer\n  self.@a: String\nend\n"),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(tag, src);
        assert!(!idx.class_has_method("A", "foo"), "{tag}: instance side still witnesses");
        assert!(idx.class_has_singleton_method("A", "zzz"), "{tag}: singleton side must decline");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Valid shapes keep both witnesses (each fires on the reference).
#[test]
fn valid_shapes_stay_buildable() {
    let cases = [
        // An ancestor already declares `@a`: RBS sees a three-link chain.
        ("ivsuper", "class B\n  @a: Integer\nend\nclass A < B\n  @a: Integer\n  @a: String\nend\n"),
        ("ivmod", "module M\n  @a: Integer\nend\nclass A\n  include M\n  @a: Integer\n  @a: String\nend\n"),
        ("civsuper", "class B\n  self.@a: Integer\nend\nclass A < B\n  self.@a: Integer\n  self.@a: String\nend\n"),
        // An attribute's ivar is not a duplicate.
        ("attr", "class A\n  attr_reader a: Integer\n  @a: Integer\nend\n"),
        // Aliases of own, forward-declared, inherited, attribute and
        // Kernel-through-Object originals.
        ("aliasfwd", "class A\n  alias y x\n  def x: () -> Integer\nend\n"),
        ("aliasinh", "class A\n  alias y to_s\n  alias self.z self.name\nend\n"),
        ("aliasattr", "class B\n  attr_accessor x: Integer\n  def self.s: () -> Integer\nend\nclass A < B\n  alias y= x=\n  alias self.t self.s\nend\n"),
        ("modputs", "module M\n  alias p2 puts\nend\nclass A\n  include M\nend\n"),
        // Arity within bounds, defaults included; identical reopened clauses.
        ("arity", "class A < Struct[Integer]\n  include Enumerable[Integer]\n  include Comparable\nend\nclass B < Enumerator[Integer]\nend\n"),
        ("generic", "class A[T] < Array[T]\nend\nclass A[T] < Array[ T ]\nend\n"),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(tag, src);
        assert!(!idx.class_has_method("A", "foo"), "{tag}: instance side still witnesses");
        assert!(
            idx.definition_build_facts().unclassified.is_empty(),
            "{tag}: nothing unclassified"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Review round 1: a blanked override must not fall through to the
/// superclass's signature (`call.argument-type-mismatch` / arity on the
/// superclass's `w`); the reference reads `Dynamic[top]` for the failing
/// class and every descendant.
#[test]
fn unbuildable_override_does_not_fall_through() {
    let cases = [
        ("ovalias", "class B\n  def w: (Integer) -> void\nend\nclass A < B\n  def w: (String) -> void\n  alias y nope\nend\n", "A"),
        ("ovdesc", "class C\n  def w: (Integer) -> void\nend\nclass A < C\n  def w: (String) -> void\n  @a: Integer\n  @a: String\nend\nclass B < A\nend\n", "B"),
        ("ovcore", "class Integer\n  alias zz nope\nend\n", "Integer"),
    ];
    for (tag, src, recv) in cases {
        let (idx, dir) = load(tag, src);
        let method = if recv == "Integer" { "+" } else { "w" };
        assert!(idx.method_overloads(recv, method).is_none(), "{tag}: overloads must decline");
        assert!(idx.method_arity(recv, method).is_none(), "{tag}: arity must decline");
        let _ = std::fs::remove_dir_all(&dir);
    }
    let (idx, dir) = load(
        "ovsingle",
        "class C\n  def self.k: (Integer) -> void\nend\nclass A < C\n  def self.k: (String) -> void\n  alias self.y self.nope\nend\n",
    );
    assert!(idx.singleton_method_overloads("A", "k").is_none());
    let _ = std::fs::remove_dir_all(&dir);

    // Control: the buildable shape still answers with its own signature.
    let (idx, dir) = load(
        "ovok",
        "class B\n  def w: (Integer) -> void\n  def self.k: (Integer) -> void\nend\nclass A < B\n  def w: (String) -> void\n  def self.k: (String) -> void\nend\n",
    );
    assert!(idx.method_overloads("A", "w").is_some());
    assert!(idx.singleton_method_overloads("A", "k").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review round 1: the class's own prepended methods are defined after its
/// members, so an alias of one fails (`UnknownMethodAliasError`).
#[test]
fn alias_of_own_prepend_fails() {
    let (idx, dir) = load(
        "prepalias",
        "module P\n  def x: () -> void\nend\nclass A\n  prepend P\n  alias y x\nend\n",
    );
    assert!(idx.class_has_method("A", "foo"));
    assert!(idx.class_has_singleton_method("A", "zzz"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#290: a module object has no `Class#new`, so `alias self.make
/// self.new` on a module fails its singleton build (`UnknownMethodAliasError`)
/// and its singleton calls decline; the same alias on a class is buildable.
#[test]
fn module_alias_of_self_new_fails_singleton_side() {
    let (idx, dir) = load("modnewalias", "module A\n  alias self.make self.new\nend\n");
    assert!(idx.class_has_singleton_method("A", "zzz"), "module singleton side must decline");
    assert!(idx.class_has_singleton_method("A", "new"), "module singleton side must decline");
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load("clsnewalias", "class A\n  alias self.make self.new\nend\n");
    assert!(!idx.class_has_singleton_method("A", "zzz"), "class singleton side still witnesses");
    let _ = std::fs::remove_dir_all(&dir);

    // Control: a module whose own singleton declares `new` aliases it fine.
    let (idx, dir) = load("modownnew", "module A\n  def self.new: () -> Integer\n  alias self.make self.new\nend\n");
    assert!(!idx.class_has_singleton_method("A", "zzz"), "buildable module still witnesses");
    assert!(idx.class_has_singleton_method("A", "make"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1139: `extend` folds a module's `define_instance` contribution —
/// its own members and included/prepended modules — but NOT its self-types.
/// An alias original only the extended module's self-type declares therefore
/// fails the extender's singleton build (`UnknownMethodAliasError`), and the
/// singleton witness must decline.
#[test]
fn extended_module_self_type_does_not_supply_singleton_alias_original() {
    let cases = [
        (
            "extend_cls_selftype",
            "class FooN\n  def new: () -> Integer\n  def foo: () -> Integer\nend\nmodule F4 : FooN\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\nmodule E7\n  extend F4\n  alias self.mk self.foo\nend\n",
            &["E4", "E7"][..],
        ),
        (
            "extend_iface_selftype",
            "interface _HasNew\n  def new: () -> Integer\nend\nmodule F5 : _HasNew\nend\nmodule E5\n  extend F5\n  alias self.make self.new\nend\n",
            &["E5"][..],
        ),
        (
            "extend_included_selftype",
            "class FooN\n  def new: () -> Integer\nend\nmodule G : FooN\nend\nmodule F4\n  include G\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
            &["E4"][..],
        ),
        (
            "extend_class_extender",
            "class FooN\n  def foo: () -> Integer\nend\nmodule F4 : FooN\nend\nclass E4\n  extend F4\n  alias self.mk self.foo\nend\n",
            &["E4"][..],
        ),
        (
            "extend_singleton_attr",
            "module F4\n  attr_reader self.new: Integer\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
            &["E4"][..],
        ),
    ];
    for (tag, src, declined) in cases {
        let (idx, dir) = load(tag, src);
        for &q in declined {
            assert!(
                idx.class_has_singleton_method(q, "zork"),
                "{tag}: {q} singleton side must decline"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1139 controls: when the original is genuinely on the extended
/// module's instance surface (or the extender's own singleton surface), the
/// singleton build stays alive and `zork` is still witnessed absent.
#[test]
fn extended_module_instance_original_controls_stay_buildable() {
    let cases = [
        (
            "extend_def_new",
            "module F4\n  def new: () -> Integer\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_self_optional_new",
            "module F4\n  def self?.new: () -> Integer\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_attr_new",
            "module F4\n  attr_reader new: Integer\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_prepend_new",
            "module P\n  def new: () -> Integer\nend\nmodule F4\n  prepend P\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_instance_alias_new",
            "class FooN\n  def foo: () -> Integer\nend\nmodule F4 : FooN\n  alias new foo\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_instance_alias_selftype_original",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\n  alias y new\nend\nmodule E4\n  extend F4\n  alias self.make self.y\nend\n",
        ),
        (
            "extend_own_singleton_new",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\nend\nmodule E4\n  extend F4\n  def self.new: () -> Integer\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_own_self_optional_new",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\nend\nmodule E4\n  extend F4\n  def self?.new: () -> Integer\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_own_attr_new",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\nend\nmodule E4\n  extend F4\n  attr_reader self.new: Integer\n  alias self.make self.new\nend\n",
        ),
        (
            "extend_class_extender_new",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\nend\nclass E4\n  extend F4\n  alias self.make self.new\nend\n",
        ),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(tag, src);
        assert!(
            !idx.class_has_singleton_method("E4", "zork"),
            "{tag}: singleton side still witnesses"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A `def self.new` in a later file also keeps the extender buildable.
    let (idx, dir) = load_files(
        "extend_own_new_reopen",
        &[
            (
                "a.rbs",
                "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
            ),
            ("b.rbs", "module E4\n  def self.new: () -> Integer\nend\n"),
        ],
    );
    assert!(
        !idx.class_has_singleton_method("E4", "zork"),
        "reopened own singleton new keeps the build alive"
    );
    assert!(idx.class_has_singleton_method("E4", "make"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1223: an alias declared INSIDE an extended module resolves its
/// original through that module's self-types (RBS `define_instance` computes
/// `self_type_methods` for the extended module), so the alias lands on the
/// extender's singleton surface. The self-type methods themselves are NOT
/// imported, and a typo on the extender still witnesses absence.
#[test]
fn extended_module_self_type_alias_reaches_singleton_surface() {
    let src = "class FooN\n  def new: () -> Integer\n  def foo: () -> Integer\nend\nmodule F4 : FooN\n  alias y new\nend\nmodule E4\n  extend F4\n  alias self.make self.y\nend\nclass C\n  extend F4\nend\n";
    let (idx, dir) = load("extend_selftype_alias_issue", src);
    for (q, m) in [("E4", "y"), ("E4", "make"), ("C", "y")] {
        assert!(idx.class_has_singleton_method(q, m), "{q}.{m} must be present");
    }
    for (q, m) in [("E4", "zork"), ("C", "zork"), ("E4", "foo")] {
        assert!(!idx.class_has_singleton_method(q, m), "{q}.{m} must witness absence");
    }
    let _ = std::fs::remove_dir_all(&dir);

    let qualified = "module Outer\n  class FooN\n    def new: () -> Integer\n    def foo: () -> Integer\n  end\n  module F4 : FooN\n    alias y new\n  end\n  module E4\n    extend F4\n    alias self.make self.y\n  end\n  class C\n    extend F4\n  end\nend\n";
    let (idx, dir) = load("extend_selftype_alias_issue_q", qualified);
    for (q, m) in [("Outer::E4", "y"), ("Outer::E4", "make"), ("Outer::C", "y")] {
        assert!(idx.class_has_singleton_method(q, m), "{q}.{m} must be present");
    }
    for (q, m) in [("Outer::E4", "zork"), ("Outer::C", "zork"), ("Outer::C", "foo")] {
        assert!(!idx.class_has_singleton_method(q, m), "{q}.{m} must witness absence");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1223 edge shapes: chained aliases, self-type inheritance /
/// interfaces / aliases, included and prepended self-typed modules, implicit
/// `Object` self-types, multi-module extends, and the #1139 negative control
/// (an extender alias original is still NOT supplied by an extended module's
/// self-types).
#[test]
fn extended_module_self_type_alias_edge_shapes() {
    let cases = [
        (
            "chain",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\n  alias z y\n  alias y new\nend\nclass C\n  extend F4\nend\n",
            &["y", "z"][..],
        ),
        (
            "inherit",
            "class Base\n  def new: () -> Integer\nend\nclass FooN < Base\nend\nmodule F4 : FooN\n  alias y new\nend\nclass C\n  extend F4\nend\n",
            &["y"][..],
        ),
        (
            "interface",
            "interface _HasNew\n  def new: () -> Integer\nend\nmodule F4 : _HasNew\n  alias y new\nend\nclass C\n  extend F4\nend\n",
            &["y"][..],
        ),
        (
            "class_alias",
            "class FooN\n  def foo: () -> Integer\n  alias new foo\nend\nmodule F4 : FooN\n  alias y new\nend\nclass C\n  extend F4\nend\n",
            &["y"][..],
        ),
        (
            "include",
            "class FooN\n  def new: () -> Integer\nend\nmodule G : FooN\n  alias y new\nend\nmodule F4\n  include G\nend\nclass C\n  extend F4\nend\n",
            &["y"][..],
        ),
        (
            "prepend",
            "class FooN\n  def new: () -> Integer\nend\nmodule P : FooN\n  alias y new\nend\nmodule F4\n  prepend P\nend\nclass C\n  extend F4\nend\n",
            &["y"][..],
        ),
        (
            "implicit_object",
            "module F4\n  alias y to_s\nend\nclass C\n  extend F4\nend\n",
            &["y"][..],
        ),
        (
            "selftype_module_alias",
            "class FooN\n  def foo: () -> Integer\nend\nmodule G : FooN\n  alias y foo\nend\nmodule F4 : G\n  alias z y\nend\nclass C\n  extend F4\nend\n",
            &["z"][..],
        ),
        (
            "multi_module",
            "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\n  alias y new\nend\nmodule F5 : FooN\n  alias w new\nend\nclass C\n  extend F4\n  extend F5\nend\n",
            &["y", "w"][..],
        ),
    ];
    for (tag, src, present) in cases {
        let (idx, dir) = load(&format!("extend_selftype_alias_{tag}"), src);
        for &m in present {
            assert!(
                idx.class_has_singleton_method("C", m),
                "{tag}: C.{m} must be present"
            );
        }
        assert!(
            !idx.class_has_singleton_method("C", "zork"),
            "{tag}: C.zork must witness absence"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // #1139 negative control: `alias self.make self.new` on the extender must
    // NOT see the extended module's self-type `new`; the singleton build
    // fails and the witness declines.
    let (idx, dir) = load(
        "extend_selftype_alias_1139_negative",
        "class FooN\n  def new: () -> Integer\nend\nmodule F4 : FooN\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
    );
    assert!(idx.class_has_singleton_method("E4", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1223: a deep chain of self-typed modules that alias through their
/// self-types must be walked once per query (memoised), not re-walked per
/// (alias, method) pair — K^D blew up to >120s at K=20, D=8 before the memo.
#[test]
fn extended_module_self_type_alias_deep_chain_is_prompt() {
    const K: usize = 20;
    const D: usize = 8;
    let mut src = String::from("class Base\n");
    for i in 0..K {
        src.push_str(&format!("  def m0_{i}: () -> Integer\n"));
    }
    src.push_str("end\n");
    for d in 1..=D {
        let self_type = if d == 1 { "Base".to_string() } else { format!("M{}", d - 1) };
        src.push_str(&format!("module M{d} : {self_type}\n"));
        for i in 0..K {
            src.push_str(&format!("  alias m{d}_{i} m{}_{i}\n", d - 1));
        }
        src.push_str("end\n");
    }
    src.push_str(&format!("class C\n  extend M{D}\nend\n"));
    let (idx, dir) = load("extend_selftype_alias_deep", &src);
    let present = format!("m{D}_1");
    let start = std::time::Instant::now();
    assert!(idx.class_has_singleton_method("C", &present));
    assert!(!idx.class_has_singleton_method("C", "zork"));
    assert!(idx.class_has_singleton_method("C", "new"));
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "deep self-type alias walk took {elapsed:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1232: the surface memo must outlive one query, or every call on an
/// extender rebuilds every extended module's surface.
#[test]
fn extended_module_surface_is_shared_across_queries() {
    const K: usize = 50;
    const D: usize = 15;
    let mut src = String::from("class Base\n");
    for i in 0..K {
        src.push_str(&format!("  def m0_{i}: () -> Integer\n"));
    }
    src.push_str("end\n");
    for d in 1..=D {
        let self_type = if d == 1 { "Base".to_string() } else { format!("M{}", d - 1) };
        src.push_str(&format!("module M{d} : {self_type}\n"));
        for i in 0..K {
            src.push_str(&format!("  alias m{d}_{i} m{}_{i}\n", d - 1));
        }
        src.push_str("end\n");
    }
    src.push_str("class C\n");
    for d in 1..=D {
        src.push_str(&format!("  extend M{d}\n"));
    }
    src.push_str("end\n");
    let (idx, dir) = load("extend_selftype_alias_wide", &src);
    let start = std::time::Instant::now();
    for n in 0..200 {
        assert!(idx.class_has_singleton_method("C", &format!("m{D}_{}", n % K)));
        assert!(!idx.class_has_singleton_method("C", &format!("nope{n}")));
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "wide self-type alias queries took {elapsed:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1232: a self-type cycle declines whichever extender is asked first,
/// so the shared memo cannot make the answer depend on query order.
#[test]
fn extended_module_self_type_cycle_is_order_independent() {
    let src = "module A : B\nend\nmodule B : A\nend\n\
               class CA\n  extend A\nend\nclass CB\n  extend B\nend\n";
    for (tag, order) in [("ab", ["CA", "CB"]), ("ba", ["CB", "CA"])] {
        let (idx, dir) = load(&format!("extend_selftype_cycle_{tag}"), src);
        for class in order {
            assert!(idx.class_has_singleton_method(class, "zork"), "{tag} {class}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1239: an alias original that no module of a self-type cycle
/// declares must terminate the lookup, not overflow the stack.
#[test]
fn self_type_cycle_with_unknown_alias_original_terminates() {
    let cases = [
        ("two", "module A : B\n  alias ya y\nend\nmodule B : A\n  alias yb y\nend\n"),
        ("three", "module A : B\n  alias ya y\nend\nmodule B : C\nend\nmodule C : A\nend\n"),
        ("lead", "module A : B\n  alias ya y\nend\nmodule B : C\nend\nmodule C : B\nend\n"),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(
            &format!("selftype_cycle_alias_{tag}"),
            &format!("{src}class CA\n  extend A\nend\nclass CK\nend\n"),
        );
        assert!(idx.class_has_singleton_method("CA", "zork"), "{tag}: cycle must decline");
        assert!(!idx.class_has_singleton_method("CK", "zork"), "{tag}: control still fires");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1231: an interface's surface folds its included interfaces, so a
/// self-typed module's alias resolves through an inherited interface method
/// (`C.y`/`C.z` present) while a typo still witnesses absence (`C.zork`).
#[test]
fn interface_includes_flatten_into_surface() {
    let src = "interface _A\n  def a: () -> Integer\nend\n\
               interface _B\n  include _A\n  def b: () -> Integer\nend\n\
               module F : _B\n  alias y a\n  alias z b\nend\n\
               class C\n  extend F\nend\n";
    let (idx, dir) = load("iface_flatten_repro", src);
    let b = idx.interface_methods("_B").expect("_B flattened");
    assert!(b.contains(&"a") && b.contains(&"b"), "{b:?}");
    assert!(idx.qualified_self_type_provides("F", "a"));
    assert!(idx.qualified_self_type_provides("F", "b"));
    assert!(idx.class_has_singleton_method("C", "y"));
    assert!(idx.class_has_singleton_method("C", "z"));
    assert!(!idx.class_has_singleton_method("C", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // Qualified nested declarations resolve their includes in the enclosing
    // namespace.
    let nested = "module Ns\n  interface _A\n    def a: () -> Integer\n  end\n\
                  interface _B\n    include _A\n    def b: () -> Integer\n  end\n\
                  module F : _B\n    alias y a\n    alias z b\n  end\n\
                  class C\n    extend F\n  end\nend\n";
    let (idx, dir) = load("iface_flatten_nested", nested);
    assert!(idx.class_has_singleton_method("Ns::C", "y"));
    assert!(idx.class_has_singleton_method("Ns::C", "z"));
    assert!(!idx.class_has_singleton_method("Ns::C", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1231: the `include _Iface` / `prepend _Iface` imports in a
/// module's define-instance surface see the flattened interface too.
#[test]
fn interface_include_imports_are_flattened() {
    let src = "interface _A\n  def a: () -> Integer\nend\n\
               interface _B\n  include _A\n  def b: () -> Integer\nend\n\
               module F\n  include _B\nend\n\
               module P\n  prepend _B\nend\n";
    let (idx, dir) = load("iface_include_imports", src);
    for module in ["F", "P"] {
        assert!(idx.qualified_extended_module_surface_has(module, "a"), "{module}.a");
        assert!(idx.qualified_extended_module_surface_has(module, "b"), "{module}.b");
        assert!(!idx.qualified_extended_module_surface_has(module, "zork"), "{module}.zork");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1231: an interface include graph that cannot build (a cycle or a
/// missing include) declines instead of reading as an empty surface.
#[test]
fn interface_include_cycles_and_missing_decline() {
    let cases = [
        (
            "selfcycle",
            "interface _A\n  include _A\n  def a: () -> Integer\nend\n\
             module F : _A\n  alias y a\nend\nclass C\n  extend F\nend\n",
            "_A",
        ),
        (
            "mutual",
            "interface _A\n  include _B\n  def a: () -> Integer\nend\n\
             interface _B\n  include _A\n  def b: () -> Integer\nend\n\
             module F : _A\n  alias y a\nend\nclass C\n  extend F\nend\n",
            "_A",
        ),
        (
            "included_cycle",
            "interface _A\n  include _A\n  def a: () -> Integer\nend\n\
             interface _B\n  include _A\n  def b: () -> Integer\nend\n\
             module F : _B\n  alias y b\nend\nclass C\n  extend F\nend\n",
            "_B",
        ),
        (
            "missing",
            "interface _B\n  include _Missing\n  def b: () -> Integer\nend\n\
             module F : _B\n  alias y b\nend\nclass C\n  extend F\nend\n",
            "_B",
        ),
    ];
    for (tag, src, iface) in cases {
        let (idx, dir) = load(&format!("iface_cycle_{tag}"), src);
        assert!(idx.interface_methods(iface).is_none(), "{tag}: {iface} must decline");
        assert!(idx.class_has_singleton_method("C", "y"), "{tag}: C.y declines");
        assert!(idx.class_has_singleton_method("C", "zork"), "{tag}: C.zork declines");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1251: a class including a module whose self-type cannot build
/// (cycle / missing target) is unbuildable on the reference (`Dynamic[top]`
/// for instance and singleton calls alike), so both absence witnesses must
/// decline.
#[test]
fn included_module_unbuildable_self_type_declines_both_sides() {
    let (idx, dir) = load(
        "selftype_cycle_include",
        "module Naming : Widget\n  def label: () -> String\nend\nclass Widget\n  include Naming\n  def name: () -> String\nend\nclass Sub < Widget\nend\n",
    );
    for q in ["Widget", "Naming", "Sub"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance side must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton side must decline"
        );
    }
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let widget = facts.failures.get("Widget").expect("Widget failure");
    assert_eq!(widget.error_class, "RBS::RecursiveAncestorError");
    assert_eq!(widget.member, None);
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "selftype_cycle_two_modules",
        "module A : B\nend\nmodule B : A\nend\nclass IA\n  include A\nend\nmodule SelfCyc : SelfCyc\nend\nclass IC\n  include SelfCyc\nend\n",
    );
    for q in ["IA", "IC"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance side must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton side must decline"
        );
    }
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["A", "B", "IA", "IC"] {
        assert_eq!(
            facts.failures.get(q).map(|f| f.error_class),
            Some("RBS::RecursiveAncestorError"),
            "{q}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);

    // `extend` fails the extender's singleton build through the extended
    // module's instance ancestors; its instance side still builds.
    let (idx, dir) = load(
        "selftype_cycle_extend",
        "module Naming : Widget\nend\nclass Widget\n  include Naming\nend\nclass X\n  extend Naming\nend\n",
    );
    assert!(
        idx.class_has_singleton_method("X", "zork"),
        "extend X singleton side must decline"
    );
    assert!(
        !idx.class_has_method("X", "zork"),
        "extend leaves the instance side buildable"
    );
    assert_eq!(
        idx.definition_build_facts()
            .failures
            .get("X")
            .map(|f| f.error_class),
        Some("RBS::RecursiveAncestorError")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1251: an unresolvable self-type one hop away fails the module and
/// every includer, and the run-level failure tuple names the missing self type
/// for all demanded classes (not only the direct includer).
#[test]
fn included_module_missing_self_type_propagates_to_includers() {
    let (idx, dir) = load(
        "selftype_missing_hop",
        "module A : B\nend\nmodule B : Nope\nend\nclass CA\n  include A\nend\nclass CB\n  include B\nend\nclass CE\n  extend A\nend\n",
    );
    for q in ["CA", "CB"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance side must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton side must decline"
        );
    }
    assert!(
        idx.class_has_singleton_method("CE", "zork"),
        "extend of the failing module must decline"
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["CA", "CB", "CE"] {
        let failure = facts.failures.get(q).unwrap_or_else(|| panic!("{q} failure"));
        assert_eq!(failure.error_class, "RBS::NoSelfTypeFoundError", "{q}");
        assert_eq!(failure.member, Some("Nope"), "{q}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // A self-type target whose own definition fails is also unbuildable.
    let (idx, dir) = load(
        "selftype_target_fails",
        "class Bad\n  alias y nope\nend\nmodule M : Bad\nend\nclass C\n  include M\nend\nclass D\n  extend M\nend\n",
    );
    assert!(idx.class_has_method("C", "zork"));
    assert!(idx.class_has_singleton_method("C", "zork"));
    assert!(idx.class_has_singleton_method("D", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1251 controls: valid self-types and the issue's "must still fire"
/// shapes stay buildable and still witness absence.
#[test]
fn self_type_controls_stay_buildable() {
    let (idx, dir) = load(
        "selftype_ctrl_fire",
        "module Naming : Widget\n  def label: () -> String\nend\nclass Widget\n  def name: () -> String\nend\nclass Sub < Widget\n  include Naming\nend\n",
    );
    for q in ["Widget", "Sub"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance witness must fire");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton witness must fire"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "selftype_ctrl_valid_chain",
        "module C1\nend\nmodule B1 : C1\nend\nmodule A1 : B1\nend\nclass K1\n  include A1\nend\ninterface _Has\nend\nmodule IM : _Has\nend\nclass CI\n  include IM\nend\n",
    );
    for q in ["K1", "CI"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance witness must fire");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton witness must fire"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1251: the `RecursiveAncestorError` tuple's file is the repeated
/// class's primary declaration file (first declaration with a superclass, else
/// the first declaration), matching the reference on multi-file cycles.
#[test]
fn self_type_cycle_primary_decl_file_matches_reference() {
    let (idx, dir) = load_files(
        "selftype_cycle_multifile",
        &[
            ("a.rbs", "module Naming : Widget\nend\n"),
            ("b.rbs", "class Widget\n  include Naming\nend\n"),
        ],
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let widget = facts.failures.get("Widget").expect("Widget failure");
    assert_eq!(widget.error_class, "RBS::RecursiveAncestorError");
    assert_eq!(widget.member, None);
    assert_eq!(widget.files.len(), 1);
    assert!(widget.files[0].ends_with("/b.rbs"), "{:?}", widget.files);
    let naming = facts.failures.get("Naming").expect("Naming failure");
    assert_eq!(naming.files.len(), 1);
    assert!(naming.files[0].ends_with("/a.rbs"), "{:?}", naming.files);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1252: an interface self-type's method surface decides whether a
/// module's alias original is known. An original absent from `Comparable` /
/// `Enumerable` / a project interface fails the build (`UnknownMethodAliasError`),
/// so the extender/includer witnesses decline; a valid self-type keeps the
/// control firing.
#[test]
fn interface_self_type_unknown_alias_original_fails() {
    let cases = [
        (
            "comparable_extend",
            "module A : Comparable\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "comparable_include",
            "module A : Comparable\n  alias ya y\nend\nclass CA\n  include A\nend\n",
            "CA",
            true,
        ),
        (
            "enumerable",
            "module A : Enumerable[Integer]\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "project_iface",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "project_iface_include",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  include A\nend\n",
            "CA",
            true,
        ),
        (
            "nested_iface",
            "module Ns\n  interface _I\n    def q: () -> Integer\n  end\n  module A : _I\n    alias ya y\n  end\n  class CA\n    extend A\n  end\nend\n",
            "Ns::CA",
            false,
        ),
        (
            "included_iface",
            "interface _J\n  def q: () -> Integer\nend\ninterface _I\n  include _J\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "interface_bad_alias",
            "interface _I\n  def y: () -> Integer\n  alias z q\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "interface_cycle",
            "interface _I\n  include _I\n  def y: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "interface_missing_include",
            "interface _I\n  include _Missing\n  def y: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
    ];
    for (tag, src, class, instance_declines) in cases {
        let (idx, dir) = load(&format!("iface_selftype_unknown_{tag}"), src);
        assert!(
            idx.class_has_singleton_method(class, "zork"),
            "{tag}: singleton side must decline"
        );
        assert_eq!(
            idx.class_has_method(class, "zork"),
            instance_declines,
            "{tag}: instance side"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1252 controls: a known original on the interface surface (own,
/// included, alias, core interface, own module member, or a later self-type)
/// keeps the extender buildable and the singleton witness firing.
#[test]
fn interface_self_type_alias_original_controls_stay_buildable() {
    let cases = [
        (
            "project_def",
            "interface _I\n  def y: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "included_def",
            "interface _J\n  def y: () -> Integer\nend\ninterface _I\n  include _J\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "included_alias",
            "interface _J\n  def y: () -> Integer\nend\ninterface _I\n  include _J\n  alias z y\nend\nmodule A : _I\n  alias ya z\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "alias_chain",
            "interface _I\n  def y: () -> Integer\n  alias z y\n  alias w z\nend\nmodule A : _I\n  alias ya w\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "comparable_spaceship",
            "module A : Comparable\n  alias ya <=>\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "enumerable_each",
            "module A : Enumerable[Integer]\n  alias ya each\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "own_member_over_missing_iface",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  def y: () -> Integer\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "multi_selftype",
            "interface _I\n  def q: () -> Integer\nend\nclass K\n  def y: () -> Integer\nend\nmodule A : _I, K\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
        ),
        (
            "nested_include",
            "module Ns\n  interface _J\n    def y: () -> Integer\n  end\n  interface _I\n    include _J\n  end\n  module A : _I\n    alias ya y\n  end\n  class CA\n    extend A\n  end\nend\n",
            "Ns::CA",
        ),
    ];
    for (tag, src, class) in cases {
        let (idx, dir) = load(&format!("iface_selftype_control_{tag}"), src);
        assert!(
            idx.class_has_singleton_method(class, "ya"),
            "{tag}: aliased method must be present"
        );
        assert!(
            !idx.class_has_singleton_method(class, "zork"),
            "{tag}: singleton side must still witness absence"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1279: an alias cycle over a class/module declaration's OWN alias
/// edges fails its definition build on the reference
/// (`RBS::RecursiveAliasDefinitionError`), even though every name in the cycle
/// is itself a known alias key. Both witnesses decline for the class; an
/// extended module's cycle fails only the extender's singleton side, while an
/// included module's fails both. A buildable control still fires.
#[test]
fn alias_cycles_fail_definition_build() {
    let (idx, dir) = load(
        "alias_cycle_class",
        "class CA\n  alias p q\n  alias q p\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"), "instance side must decline");
    assert!(idx.class_has_singleton_method("CA", "zork"), "singleton side must decline");
    assert!(idx.definition_build_facts().unclassified.contains("CA"));
    assert!(!idx.class_has_method("CK", "zork"), "control still fires");
    assert!(!idx.class_has_singleton_method("CK", "zork"), "control still fires");
    let _ = std::fs::remove_dir_all(&dir);

    // The cycle may span reopened declarations: RBS merges the class's own
    // members before sorting them.
    let (idx, dir) = load_files(
        "alias_cycle_reopen",
        &[
            ("a.rbs", "class CA\n  alias p q\nend\nclass CK\nend\n"),
            ("b.rbs", "class CA\n  alias q p\nend\n"),
        ],
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // An inherited original does not break the cycle: the sorter follows only
    // the declaration's own alias edges.
    let (idx, dir) = load(
        "alias_cycle_inherited_orig",
        "module M\n  def p: () -> String\nend\nclass CA\n  include M\n  alias p q\n  alias q p\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // `extend A` folds A's instance definition into the extender's singleton
    // build only; the extender's instance witness still fires.
    let (idx, dir) = load(
        "alias_cycle_extend",
        "module A\n  alias p q\n  alias q p\nend\nclass CA\n  extend A\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_singleton_method("CA", "zork"), "extended cycle must decline singleton");
    assert!(!idx.class_has_method("CA", "zork"), "instance side still builds");
    assert!(idx.class_has_singleton_method("A", "zork"));
    assert!(!idx.class_has_singleton_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // `include A` fails the includer's instance build too.
    let (idx, dir) = load(
        "alias_cycle_include",
        "module A\n  alias p q\n  alias q p\nend\nclass CA\n  include A\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1265 + #1292: a module's singleton-only alias cycle
/// (`alias self.yy self.zz` / `alias self.zz self.yy`) fails only the
/// module's singleton build; `include`, `prepend`, `extend` and a nested
/// `include` link all keep the linking class buildable, so `C.zork` fires.
#[test]
fn singleton_alias_cycle_in_module_does_not_leak_through_links() {
    let cases = [
        (
            "include",
            "module M\n  alias self.yy self.zz\n  alias self.zz self.yy\nend\nclass C\n  include M\nend\n",
        ),
        (
            "prepend",
            "module M\n  alias self.yy self.zz\n  alias self.zz self.yy\nend\nclass C\n  prepend M\nend\n",
        ),
        (
            "extend",
            "module M\n  alias self.yy self.zz\n  alias self.zz self.yy\nend\nclass C\n  extend M\nend\n",
        ),
        (
            "nested_include",
            "module M\n  alias self.yy self.zz\n  alias self.zz self.yy\nend\nmodule N\n  include M\nend\nclass C\n  include N\nend\n",
        ),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(&format!("singleton_alias_cycle_module_{tag}"), src);
        assert!(
            !idx.class_has_singleton_method("C", "zork"),
            "{tag}: C singleton witness must fire"
        );
        assert!(
            !idx.class_has_method("C", "zork"),
            "{tag}: C instance witness must fire"
        );
        assert!(
            idx.class_has_singleton_method("M", "zork"),
            "{tag}: M singleton cycle must decline"
        );
        let facts = idx.definition_build_facts();
        assert!(facts.unclassified.contains("M"), "{tag}: {facts:?}");
        assert!(!facts.unclassified.contains("C"), "{tag}: {facts:?}");
        assert!(!facts.failures.contains_key("C"), "{tag}: {facts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1279: an interface alias cycle is detected over the interface's
/// own alias edges before resolving originals, so a name supplied by an
/// included interface does not break it (`RecursiveAliasDefinitionError`).
/// The surface declines and interface argument acceptance stays conservative.
#[test]
fn interface_alias_cycle_with_inherited_name_declines() {
    let (idx, dir) = load(
        "iface_alias_cycle_inherited",
        "interface _A\n  def p: () -> String\nend\ninterface _B\n  include _A\n  alias p q\n  alias q p\nend\nclass T\n  def i: (_B) -> Integer\nend\nclass CK\nend\n",
    );
    assert!(idx.interface_methods("_A").is_some(), "included interface builds");
    assert!(idx.interface_methods("_B").is_none(), "_B alias cycle must decline");
    assert!(idx.interface_accepts_arg("_B", "NilClass"), "declined interface admits");
    assert!(!idx.class_has_method("CK", "zork"), "control still fires");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1279 controls: acyclic alias chains still build and witness
/// absence (the issue's must-still-fire row); a self-alias over an inherited
/// original is a one-node SCC and builds on the reference; a singleton alias
/// cycle fails only the singleton side.
#[test]
fn alias_cycle_controls_stay_buildable() {
    let (idx, dir) = load(
        "alias_chain_control",
        "class CA\n  def y: () -> Integer\n  alias p y\n  alias q p\nend\n",
    );
    assert!(!idx.class_has_method("CA", "zork"), "alias chain must still fire");
    assert!(!idx.class_has_singleton_method("CA", "zork"));
    assert!(idx.definition_build_facts().failures.is_empty());
    assert!(idx.definition_build_facts().unclassified.is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "self_alias_inherited_control",
        "module M\n  def p: () -> String\nend\nmodule A\n  include M\n  alias p p\nend\nclass CA\n  include A\nend\nclass B\n  def p: () -> String\nend\nclass CB < B\n  alias p p\nend\n",
    );
    for q in ["CA", "CB"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance side must fire");
        assert!(!idx.class_has_singleton_method(q, "zork"), "{q}: singleton side must fire");
    }
    assert!(idx.definition_build_facts().failures.is_empty());
    assert!(idx.definition_build_facts().unclassified.is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "iface_self_alias_inherited_control",
        "interface _A\n  def p: () -> String\nend\ninterface _B\n  include _A\n  alias p p\nend\nmodule A : _B\n  alias y p\nend\nclass CA\n  extend A\nend\n",
    );
    assert!(idx.interface_methods("_B").is_some_and(|m| m.contains(&"p")));
    assert!(idx.class_has_singleton_method("CA", "y"));
    assert!(!idx.class_has_singleton_method("CA", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "singleton_alias_cycle_control",
        "class CA\n  alias self.p self.q\n  alias self.q self.p\nend\nclass CK\nend\n",
    );
    assert!(!idx.class_has_method("CA", "zork"), "instance side still builds");
    assert!(idx.class_has_singleton_method("CA", "zork"), "singleton side must decline");
    assert!(!idx.class_has_singleton_method("CK", "zork"), "control still fires");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1297: RBS resolves a self-alias (`alias p p`) against the
/// inherited/self-type surface, never against its own alias key. With no
/// original anywhere the definition build fails (`UnknownMethodAliasError`),
/// so both witnesses decline; a self-alias over an inherited original stays
/// buildable (the controls in `alias_cycle_controls_stay_buildable`).
#[test]
fn self_alias_without_original_fails_definition_build() {
    // Instance-side self-alias: the instance failure blanks both sides.
    let (idx, dir) = load(
        "self_alias_no_orig_instance",
        "class CA\n  alias zz zz\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"), "instance side must decline");
    assert!(idx.class_has_singleton_method("CA", "zork"), "singleton side must decline");
    assert!(idx.definition_build_facts().unclassified.contains("CA"));
    assert!(!idx.class_has_method("CK", "zork"), "control still fires");
    assert!(!idx.class_has_singleton_method("CK", "zork"), "control still fires");
    let _ = std::fs::remove_dir_all(&dir);

    // Singleton-side self-alias leaves the instance build alive.
    let (idx, dir) = load(
        "self_alias_no_orig_singleton",
        "class CA\n  alias self.zz self.zz\nend\nclass CK\nend\n",
    );
    assert!(!idx.class_has_method("CA", "zork"), "instance side still witnesses");
    assert!(idx.class_has_singleton_method("CA", "zork"), "singleton side must decline");
    assert!(!idx.class_has_singleton_method("CK", "zork"), "control still fires");
    let _ = std::fs::remove_dir_all(&dir);

    // An alias chain whose terminal alias is a self-alias with no original
    // fails the same way.
    let (idx, dir) = load(
        "self_alias_no_orig_chain",
        "class CA\n  alias a b\n  alias b b\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // Module self-alias: standalone blanks both sides, `include` fails both,
    // `extend` fails only the singleton side.
    let (idx, dir) = load(
        "self_alias_no_orig_module",
        "module M\n  alias zz zz\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("M", "zork"));
    assert!(idx.class_has_singleton_method("M", "zork"));
    assert!(!idx.class_has_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "self_alias_no_orig_module_include",
        "module M\n  alias zz zz\nend\nclass CA\n  include M\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "self_alias_no_orig_module_extend",
        "module M\n  alias zz zz\nend\nclass CA\n  extend M\nend\nclass CK\nend\n",
    );
    assert!(!idx.class_has_method("CA", "zork"), "extend leaves instance buildable");
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_singleton_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1297: an interface self-alias with no original fails the
/// interface's own build, which fails any module naming it as a self-type and
/// every includer/extender of that module.
#[test]
fn interface_self_alias_without_original_fails_self_typed_module() {
    let (idx, dir) = load(
        "self_alias_no_orig_iface_selftype",
        "interface _I\n  alias zz zz\nend\nmodule A : _I\nend\nclass CA\n  include A\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_method("CK", "zork"), "control still fires");
    assert!(!idx.class_has_singleton_method("CK", "zork"), "control still fires");
    let _ = std::fs::remove_dir_all(&dir);

    // The same propagation for any interface build failure, not only a
    // self-alias: an unknown alias original inside the self-type interface.
    let (idx, dir) = load(
        "bad_alias_iface_selftype",
        "interface _I\n  alias z q\nend\nmodule A : _I\nend\nclass CA\n  include A\nend\nclass CK\nend\n",
    );
    assert!(idx.class_has_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(!idx.class_has_method("CK", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1297 controls: a self-alias whose original comes from an
/// inherited singleton method, a module self-type, or an extended module's
/// self-type still builds and witnesses absence.
#[test]
fn self_alias_with_visible_original_controls_stay_buildable() {
    let (idx, dir) = load(
        "self_alias_singleton_inherited_control",
        "class B\n  def self.zz: () -> Integer\nend\nclass CA < B\n  alias self.zz self.zz\nend\n",
    );
    assert!(!idx.class_has_method("CA", "zork"));
    assert!(!idx.class_has_singleton_method("CA", "zork"));
    assert!(idx.definition_build_facts().failures.is_empty());
    assert!(idx.definition_build_facts().unclassified.is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "self_alias_module_selftype_control",
        "class Foo\n  def p: () -> Integer\nend\nmodule M : Foo\n  alias p p\nend\nclass CA\n  include M\n  alias q p\nend\n",
    );
    assert!(idx.class_has_method("CA", "q"));
    assert!(!idx.class_has_method("CA", "zork"));
    assert!(!idx.class_has_singleton_method("CA", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "self_alias_extend_module_selftype_control",
        "class Foo\n  def new: () -> Integer\nend\nmodule F4 : Foo\n  alias new new\nend\nmodule E4\n  extend F4\n  alias self.make self.new\nend\n",
    );
    assert!(idx.class_has_singleton_method("E4", "make"));
    assert!(!idx.class_has_singleton_method("E4", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1267: a class with two independent failing ancestor links reports
/// the first failing link, not the lexicographically smaller later one. The
/// reference raises while walking `X`'s includes in declaration order.
#[test]
fn first_failure_stops_at_first_failing_instance_link() {
    let (idx, dir) = load_files(
        "first_failure_include_cycle",
        &[
            (
                "a.rbs",
                "module Naming : Widget\nend\nclass Widget\n  include Naming\nend\n",
            ),
            (
                "b.rbs",
                "module Mm\n  include Missing\nend\nclass X\n  include Naming\n  include Mm\nend\n",
            ),
        ],
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let x = facts.failures.get("X").expect("X failure");
    assert_eq!(x.error_class, "RBS::RecursiveAncestorError");
    assert_eq!(x.member, None);
    assert_eq!(x.files.len(), 1);
    assert!(x.files[0].ends_with("/a.rbs"), "{:?}", x.files);
    // The later link is still independently classified when it is demanded.
    let mm = facts.failures.get("Mm").expect("Mm failure");
    assert_eq!(mm.error_class, "RBS::NoMixinFoundError");
    assert_eq!(mm.member, Some("Missing"));
    assert!(mm.files[0].ends_with("/b.rbs"), "{:?}", mm.files);
    let _ = std::fs::remove_dir_all(&dir);

    // Declaration order, not failure class, chooses the winner.
    let (idx, dir) = load_files(
        "first_failure_include_missing_first",
        &[
            (
                "a.rbs",
                "module Naming : Widget\nend\nclass Widget\n  include Naming\nend\n",
            ),
            (
                "b.rbs",
                "module Mm\n  include Missing\nend\nclass X\n  include Mm\n  include Naming\nend\n",
            ),
        ],
    );
    let facts = idx.definition_build_facts();
    let x = facts.failures.get("X").expect("X failure");
    assert_eq!(x.error_class, "RBS::NoMixinFoundError");
    assert_eq!(x.member, Some("Missing"));
    assert!(x.files[0].ends_with("/b.rbs"), "{:?}", x.files);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1277: a module's self-type clause resolves in the module's INNER
/// lexical context (`Environment#resolve_declaration` passes `inner_context`
/// for `self_types`), so every reader agrees with the alias check: a nested
/// name builds without a false `definition-build-failed` row, a nested name
/// shadows an outer one, and the buildable controls still witness `zork`.
#[test]
fn module_self_type_resolves_in_inner_lexical_context() {
    // Buildable shapes: all must build and witness `zork`.
    let src = "\
module A1 : K1\n  class K1\n    def y1: () -> Integer\n  end\nend\n\
class CA1\n  extend A1\nend\n\
class K2\n  def q2: () -> Integer\nend\n\
module A2 : K2\n  class K2\n    def y2: () -> Integer\n  end\n  alias ya2 y2\nend\n\
class CA2\n  extend A2\nend\n\
module A3 : _I3\n  interface _I3\n    def y3: () -> Integer\n  end\nend\n\
class CA3\n  extend A3\nend\n\
module Ns6\n  class K6\n    def q6: () -> Integer\n  end\n  module A6 : K6\n    alias ya6 q6\n  end\nend\n\
class CA6\n  extend Ns6::A6\nend\n\
module Ns7\n  class K7\n    def q7: () -> Integer\n  end\nend\n\
module Ns7::A7 : K7\n  class K7\n    def y7: () -> Integer\n  end\n  alias ya7 y7\nend\n\
class CA7\n  extend Ns7::A7\nend\n\
class K8\n  def rootq8: () -> Integer\nend\n\
module Ns8\n  class K8\n    def nestedq8: () -> Integer\n  end\n  module A8 : ::K8\n    alias ya8 rootq8\n  end\nend\n\
class CA8\n  extend Ns8::A8\nend\n\
class K9\n  def q9: () -> Integer\nend\n\
module A9 : K9\n  alias ya9 q9\nend\n\
class CA9\n  extend A9\nend\n\
module A10 : K10\n  class K10\n    def y10: () -> Integer\n  end\nend\n\
class CA10\n  include A10\nend\n";
    let (idx, dir) = load("selftype_inner_buildable", src);
    for class in ["CA1", "CA2", "CA3", "CA6", "CA7", "CA8", "CA9"] {
        assert!(
            !idx.class_has_singleton_method(class, "zork"),
            "{class}: must build and witness absence"
        );
    }
    for (class, method) in [
        ("CA2", "ya2"),
        ("CA6", "ya6"),
        ("CA7", "ya7"),
        ("CA8", "ya8"),
        ("CA9", "ya9"),
    ] {
        assert!(idx.class_has_singleton_method(class, method), "{class}.{method}");
    }
    assert!(!idx.class_has_method("CA10", "zork"));
    let facts = idx.definition_build_facts();
    assert!(facts.failures.is_empty(), "{facts:?}");
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let _ = std::fs::remove_dir_all(&dir);

    // Must still fire: `module Ns::A : K` does not see `Ns::K`; its context is
    // `::Ns::A`, then root, so the self-type fails to build and the witness
    // declines.
    let (idx, dir) = load(
        "selftype_inner_no_outer_control",
        "module Ns\n  class K\n    def q: () -> Integer\n  end\nend\nmodule Ns::A : K\n  alias ya q\nend\nclass CA\n  extend Ns::A\nend\n",
    );
    assert!(idx.class_has_singleton_method("CA", "zork"));
    let facts = idx.definition_build_facts();
    let failure = facts.failures.get("CA").expect("CA failure");
    assert_eq!(failure.error_class, "RBS::NoSelfTypeFoundError");
    assert_eq!(failure.member, Some("K"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1267: the singleton `extend` walk reports the first failing
/// `extend` in the reference's order (superclass chain first, then each
/// class's declaration order), not the lexicographically smallest tuple.
#[test]
fn first_failure_stops_at_first_failing_extend() {
    let (idx, dir) = load_files(
        "first_failure_extend_same_class",
        &[
            ("a.rbs", "module M1\n  include Missing1\nend\n"),
            ("b.rbs", "module M2\n  include Missing2\nend\n"),
            ("c.rbs", "class X\n  extend M2\n  extend M1\nend\n"),
        ],
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let x = facts.failures.get("X").expect("X failure");
    assert_eq!(x.error_class, "RBS::NoMixinFoundError");
    assert_eq!(x.member, Some("Missing2"));
    assert_eq!(x.files.len(), 1);
    assert!(x.files[0].ends_with("/b.rbs"), "{:?}", x.files);
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load_files(
        "first_failure_extend_superclass",
        &[
            ("a.rbs", "module M1\n  include Missing1\nend\n"),
            ("b.rbs", "module M2\n  include Missing2\nend\n"),
            (
                "c.rbs",
                "class Y\n  extend M2\nend\nclass X < Y\n  extend M1\nend\n",
            ),
        ],
    );
    let facts = idx.definition_build_facts();
    let x = facts.failures.get("X").expect("X failure");
    assert_eq!(x.error_class, "RBS::NoMixinFoundError");
    assert_eq!(x.member, Some("Missing2"));
    assert!(x.files[0].ends_with("/b.rbs"), "{:?}", x.files);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1267: the early exit keeps a cycle under stacked diamonds linear.
/// Before the fix each diamond branch re-walked the root-dependent
/// `RecursiveAncestorError` (2^N paths).
#[test]
fn self_type_cycle_under_stacked_diamonds_is_prompt() {
    const N: usize = 16;
    let mut src = String::from("module L0 : L0\nend\nmodule R0 : L0\nend\n");
    for i in 1..=N {
        for x in ["L", "R"] {
            src.push_str(&format!(
                "module {x}{i}\n  include L{}\n  include R{}\nend\n",
                i - 1,
                i - 1
            ));
        }
    }
    src.push_str(&format!("class C\n  include L{N}\nend\n"));

    let dir = std::env::temp_dir().join("rigor_structural_failure_diamond_cycle");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sig")).unwrap();
    std::fs::write(dir.join("sig/a.rbs"), src).unwrap();
    let start = std::time::Instant::now();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    let elapsed = start.elapsed();
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let c = facts.failures.get("C").expect("C failure");
    assert_eq!(c.error_class, "RBS::RecursiveAncestorError");
    assert!(elapsed < std::time::Duration::from_secs(2), "diamond cycle took {elapsed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1281: the interface surface is flattened once per run, not once
/// per module alias, and membership is a set lookup. A wide interface
/// self-type with N aliases must not scale cubically.
#[test]
fn interface_self_type_surface_is_shared_across_aliases() {
    const N: usize = 600;
    let mut src = String::from("interface _I\n");
    for i in 0..N {
        src.push_str(&format!("  def m{i}: () -> Integer\n"));
    }
    for i in 0..N {
        src.push_str(&format!("  alias a{i} m{i}\n"));
    }
    src.push_str("end\nmodule A : _I\n");
    for i in 0..N {
        src.push_str(&format!("  alias b{i} a{i}\n"));
    }
    src.push_str("end\nclass C\n  extend A\nend\n");
    let start = std::time::Instant::now();
    let (idx, dir) = load("iface_self_type_surface_shared", &src);
    let surface = idx.interface_methods("_I").expect("_I flattened");
    assert_eq!(surface.len(), 2 * N);
    assert!(surface.contains(&"m0") && surface.contains(&"a0"));
    assert!(surface.contains(&format!("a{}", N - 1).as_str()));
    assert!(idx.class_has_singleton_method("C", "b0"));
    assert!(idx.class_has_singleton_method("C", &format!("b{}", N - 1)));
    assert!(!idx.class_has_singleton_method("C", "zork"));
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "wide interface self-type aliases took {elapsed:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1281: an interface alias chain declared in reverse order resolves
/// through a worklist instead of one fixpoint pass per link, preserving the
/// declaration-order closure and leaving unknown originals / cycles failing.
#[test]
fn interface_reversed_alias_chain_resolves_in_one_pass() {
    const N: usize = 200;
    let mut src = String::from("interface _I\n  def y: () -> Integer\n");
    for i in (1..=N).rev() {
        let old = if i == 1 {
            "y".to_string()
        } else {
            format!("w{}", i - 1)
        };
        src.push_str(&format!("  alias w{i} {old}\n"));
    }
    src.push_str("end\nmodule A : _I\n  alias ya w200\nend\nclass CA\n  extend A\nend\n");
    let (idx, dir) = load("iface_reversed_alias_chain", &src);
    let surface = idx.interface_methods("_I").expect("_I flattened");
    assert_eq!(surface.len(), N + 1);
    assert_eq!(surface[0], "y");
    assert_eq!(surface[1], "w1");
    assert_eq!(surface[N], format!("w{N}").as_str());
    assert!(idx.class_has_singleton_method("CA", "ya"));
    assert!(!idx.class_has_singleton_method("CA", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // A declaration-order wave with two initial names and aliases written in
    // the opposite name order keeps the old fixpoint's emission order.
    let (idx, dir) = load(
        "iface_alias_wave_order",
        "interface _I\n  def a: () -> Integer\n  def b: () -> Integer\n  alias x b\n  alias y a\nend\nmodule A : _I\n  alias zx x\n  alias zy y\nend\nclass CA\n  extend A\nend\n",
    );
    assert_eq!(
        idx.interface_methods("_I").unwrap(),
        &["a", "b", "x", "y"][..]
    );
    assert!(idx.class_has_singleton_method("CA", "zx"));
    assert!(idx.class_has_singleton_method("CA", "zy"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1281: the shared memo cannot make one alias's answer depend on
/// another's, and a failing interface surface still declines every alias that
/// reaches it while a sibling buildable interface keeps firing.
#[test]
fn interface_self_type_shared_memo_is_order_independent() {
    let interfaces = "interface _Good\n  def y: () -> Integer\n  alias w z\n  alias z y\nend\n\
                      interface _Cycle\n  include _Cycle\n  def q: () -> Integer\nend\n\
                      interface _BadAlias\n  def q: () -> Integer\n  alias z missing\nend\n";
    let modules = [
        "module AGood : _Good\n  alias ya w\n  alias yb z\nend\n\
         module ACycle : _Cycle\n  alias ya q\nend\n\
         module ABadAlias : _BadAlias\n  alias ya q\nend\n",
        "module ABadAlias : _BadAlias\n  alias ya q\nend\n\
         module ACycle : _Cycle\n  alias ya q\nend\n\
         module AGood : _Good\n  alias ya w\n  alias yb z\nend\n",
    ];
    let classes = "class CGood\n  extend AGood\nend\n\
                   class CCycle\n  extend ACycle\nend\n\
                   class CBadAlias\n  extend ABadAlias\nend\n";
    for (tag, module_src) in [("good_first", modules[0]), ("bad_first", modules[1])] {
        let src = format!("{interfaces}{module_src}{classes}");
        let (idx, dir) = load(&format!("iface_shared_memo_{tag}"), &src);
        assert!(
            idx.class_has_singleton_method("CGood", "ya"),
            "{tag}: CGood.ya"
        );
        assert!(
            idx.class_has_singleton_method("CGood", "yb"),
            "{tag}: CGood.yb"
        );
        assert!(
            !idx.class_has_singleton_method("CGood", "zork"),
            "{tag}: CGood.zork"
        );
        for class in ["CCycle", "CBadAlias"] {
            assert!(
                idx.class_has_singleton_method(class, "zork"),
                "{tag}: {class} must decline"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Multiple aliases on one module: an unknown original still fails the
    // build even when a known alias precedes it in the same interface surface.
    let (idx, dir) = load(
        "iface_shared_memo_mixed_aliases",
        "interface _I\n  def m0: () -> Integer\n  def m1: () -> Integer\n  alias a0 m0\n  alias a1 m1\nend\n\
         module A : _I\n  alias b0 a0\n  alias bad missing\n  alias b1 a1\nend\n\
         class CA\n  extend A\nend\n",
    );
    assert!(idx.class_has_singleton_method("CA", "zork"));
    assert!(idx.class_has_singleton_method("CA", "b0"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1265: a singleton-only build failure (an unresolved `extend`, a
/// duplicated `def self.x`) on a linked class/module must not leak through an
/// `include` or module self-type link. The reference recurses only
/// `instance_ancestors` / `build_instance` across those links, so the linking
/// class still builds both sides and its absence witness fires.
#[test]
fn singleton_only_failure_does_not_leak_through_include_or_self_type_links() {
    // Row 1: self-type link (`Audited : Record`, `Log include Audited`).
    let (idx, dir) = load(
        "singleton_extend_selftype",
        "class Record\n  extend Gem::Naming\n  def save: () -> bool\nend\nmodule Audited : Record\n  def audit: () -> String\nend\nclass Log\n  include Audited\nend\n",
    );
    for q in ["Audited", "Log"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance witness must fire");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton witness must fire"
        );
    }
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    assert!(!facts.failures.contains_key("Audited"), "{facts:?}");
    assert!(!facts.failures.contains_key("Log"), "{facts:?}");
    let record = facts.failures.get("Record").expect("Record singleton failure");
    assert_eq!(record.error_class, "RBS::NoMixinFoundError");
    assert_eq!(record.member, Some("Gem::Naming"));
    let _ = std::fs::remove_dir_all(&dir);

    // Row 2: `include` link (`BM extend Missing`, `C include BM`,
    // `D extend BM`). Neither C nor D demands BM's singleton build.
    let (idx, dir) = load(
        "singleton_extend_include",
        "module BM\n  extend Missing\nend\nclass C\n  include BM\nend\nclass D\n  extend BM\nend\n",
    );
    for q in ["C", "D"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance witness must fire");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton witness must fire"
        );
    }
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    assert!(!facts.failures.contains_key("C"), "{facts:?}");
    assert!(!facts.failures.contains_key("D"), "{facts:?}");
    let bm = facts.failures.get("BM").expect("BM singleton failure");
    assert_eq!(bm.error_class, "RBS::NoMixinFoundError");
    assert_eq!(bm.member, Some("Missing"));
    let _ = std::fs::remove_dir_all(&dir);

    // A duplicated `def self.a` is singleton-only too: the self-type target's
    // includer and its subclass stay buildable.
    let (idx, dir) = load(
        "singleton_duplicate_selftype",
        "class Bad\n  def self.a: () -> Integer\n  def self.a: () -> String\nend\nmodule Audited : Bad\n  def audit: () -> String\nend\nclass Log\n  include Audited\nend\nclass Sub < Log\n  def sub: () -> void\nend\n",
    );
    for q in ["Audited", "Log", "Sub"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance witness must fire");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton witness must fire"
        );
    }
    // The target itself keeps its instance side; only its singleton declines.
    assert!(!idx.class_has_method("Bad", "zork"), "Bad instance witness must fire");
    assert!(
        idx.class_has_singleton_method("Bad", "zork"),
        "Bad singleton build must decline"
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["Audited", "Log", "Sub"] {
        assert!(!facts.failures.contains_key(q), "{q}: {facts:?}");
    }
    let bad = facts.failures.get("Bad").expect("Bad singleton failure");
    assert_eq!(bad.error_class, "RBS::DuplicatedMethodDefinitionError");
    assert_eq!(bad.member, Some("::Bad.a"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1265 controls: the singleton-only failure still carries along the
/// singleton superclass chain, fails the direct extender's singleton side,
/// and an instance-side mixin failure still reaches includers and extenders.
#[test]
fn singleton_failure_controls_still_carry() {
    // Must not change: a superclass link carries the singleton failure.
    let (idx, dir) = load(
        "singleton_extend_superclass_control",
        "class BM\n  extend Missing\nend\nclass C < BM\nend\n",
    );
    assert!(!idx.class_has_method("C", "zork"), "C instance side still fires");
    assert!(
        idx.class_has_singleton_method("C", "zork"),
        "C singleton side must decline through the superclass link"
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["BM", "C"] {
        let f = facts.failures.get(q).unwrap_or_else(|| panic!("{q} failure"));
        assert_eq!(f.error_class, "RBS::NoMixinFoundError", "{q}");
        assert_eq!(f.member, Some("Missing"), "{q}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // Control: the direct extender's own singleton side still declines while
    // its instance side fires.
    let (idx, dir) = load(
        "singleton_extend_direct_control",
        "class D\n  extend Missing\nend\n",
    );
    assert!(!idx.class_has_method("D", "zork"), "D instance side still fires");
    assert!(
        idx.class_has_singleton_method("D", "zork"),
        "D singleton side must decline"
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    assert_eq!(
        facts.failures.get("D").map(|f| (f.error_class, f.member)),
        Some(("RBS::NoMixinFoundError", Some("Missing")))
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Control: an instance-side mixin failure still propagates through the
    // include link to C (both sides) and through the extend link to D's
    // singleton side only.
    let (idx, dir) = load(
        "instance_include_failure_control",
        "module BM\n  include Missing\nend\nclass C\n  include BM\nend\nclass D\n  extend BM\nend\n",
    );
    for q in ["BM", "C"] {
        assert!(idx.class_has_method(q, "zork"), "{q}: instance side must decline");
        assert!(
            idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton side must decline"
        );
    }
    assert!(!idx.class_has_method("D", "zork"), "D instance side still fires");
    assert!(
        idx.class_has_singleton_method("D", "zork"),
        "D singleton side must decline through the extended module's instance failure"
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["BM", "C", "D"] {
        assert_eq!(
            facts.failures.get(q).map(|f| f.error_class),
            Some("RBS::NoMixinFoundError"),
            "{q}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1265 x rigor-rs#1320: a reopened core class whose instance build
/// fails on an unresolved member type (`NoTypeFoundError`, raised while the
/// definition is built) and whose singleton build fails on an unresolved
/// `extend` reports the smaller of the two sides' tuples — the reference names
/// `NoMixinFoundError on Aa`, for the class and for a subclass.
#[test]
fn unresolved_member_type_does_not_preempt_singleton_failure() {
    let (idx, dir) = load(
        "notype_instance_extend_singleton",
        "class String\n  def shout: () -> Missing\n  extend Aa\nend\nclass Sub < String\nend\n",
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["String", "Sub"] {
        assert_eq!(
            facts.failures.get(q).map(|f| (f.error_class, f.member)),
            Some(("RBS::NoMixinFoundError", Some("Aa"))),
            "{q}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);

    // Control: with no singleton-side failure the instance tuple is reported.
    let (idx, dir) = load(
        "notype_instance_only",
        "class String\n  def shout: () -> Missing\nend\nclass Sub < String\nend\n",
    );
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    for q in ["String", "Sub"] {
        assert_eq!(
            facts.failures.get(q).map(|f| (f.error_class, f.member)),
            Some(("RBS::NoTypeFoundError", Some("Missing"))),
            "{q}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1301: a namespaced `Object` / `Kernel` / `Comparable` declared as a
/// module merges into the short-key leaf entry, where it can form a
/// self-type/self-include cycle that exists in neither real definition. The
/// short surface must not read that `None` as present: core receivers still
/// witness absence (so `call.undefined-method` fires), and `String` still
/// witnesses absence (so `call.possible-nil-receiver` stays silent on a
/// nilable `String`). A genuine top-level cycle still declines conservatively.
///
/// rigor-rs#1308: the same leaf merge with an UNLOADED mixin or superclass
/// must not truncate the core chain either, and a namespaced `Integer` method
/// must not hide the core absence. A class whose own superclass is not loaded
/// still declines conservatively.
#[test]
fn namespaced_core_module_merge_keeps_core_witnesses() {
    let (idx, dir) = load(
        "namespaced_core_merge_cycle",
        "module App1\n  module Helpers\n  end\n  class Object\n    include Helpers\n  end\nend\n\
         module App2\n  module Helpers\n  end\n  module Kernel\n    include Helpers\n  end\nend\n\
         module App3\n  module Comparable\n    include ::Comparable\n  end\nend\n\
         module App4\n  module String\n    include Nope\n  end\nend\n\
         module App5\n  module Comparable\n    include Nope\n  end\nend\n\
         module App6\n  module Object\n    include Nope\n  end\nend\n\
         module App7\n  module Kernel\n    include Nope\n  end\nend\n\
         module App8\n  class Range\n    include Nope\n  end\nend\n\
         module App9\n  class Range < Nope\n  end\nend\n\
         module App10\n  class Array\n    include Nope\n  end\nend\n\
         module App11\n  class Array < Nope\n  end\nend\n\
         module App12\n  class Integer\n    def zork: () -> Integer\n  end\nend\n\
         class OwnSuper < Nope\nend\n\
         class PlainControl\nend\n",
    );
    for class in [
        "Integer",
        "String",
        "Array",
        "Hash",
        "Symbol",
        "Float",
        "Range",
        "NilClass",
        "StandardError",
        "Comparable",
        "Object",
        "Kernel",
    ] {
        assert!(
            !idx.class_has_method(class, "zork"),
            "{class}: short-key witness must fire"
        );
        assert!(
            !idx.qualified_class_has_method(class, "zork"),
            "{class}: qualified witness must fire"
        );
    }
    assert!(idx.class_has_method("String", "upcase"));
    assert!(idx.qualified_class_has_method("String", "upcase"));
    // rigor-rs#1308: the namespaced `App12::Integer` method stays on that
    // isolated entry and must not leak onto core `Integer`.
    assert!(idx.class_has_method("Integer", "to_s"));
    assert!(idx.qualified_class_has_method("App12::Integer", "zork"));
    assert!(!idx.qualified_class_has_method("App12::Integer", "nope_zzz"));
    // rigor-rs#1308 controls: a class whose own superclass is not loaded still
    // declines, and a buildable project class still witnesses absence.
    assert!(idx.class_has_method("OwnSuper", "zork"));
    assert!(idx.qualified_class_has_method("OwnSuper", "zork"));
    assert!(!idx.class_has_method("PlainControl", "zork"));
    assert!(!idx.qualified_class_has_method("PlainControl", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // Control: a GENUINE top-level cycle (`module Comparable; include
    // ::Comparable`) fails the reference's build for String/Integer, so those
    // witnesses decline while a class outside that chain still fires.
    let (idx, dir) = load(
        "reopened_comparable_cycle",
        "module Comparable\n  include ::Comparable\nend\n",
    );
    assert!(idx.class_has_method("String", "zork"), "String build fails on the reference");
    assert!(idx.class_has_method("Integer", "zork"), "Integer build fails on the reference");
    assert!(!idx.class_has_method("Array", "zork"), "Array still witnesses absence");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1319: a namespaced same-leaf `Comparable` / `Object` / `Kernel` /
/// `BasicObject` / `Enumerable` that DEFINES a method (or includes a loaded
/// module defining one) must not leak that method into core receivers through
/// the merged short-key chain. The qualified walk resolves the core class's
/// own written ancestors, so both the short and qualified witnesses fire while
/// the namespaced entries keep their own method.
#[test]
fn namespaced_core_module_method_definition_does_not_leak() {
    let (idx, dir) = load(
        "namespaced_core_method_leak",
        "module AppA\n  module Comparable\n    def zork: () -> Integer\n  end\nend\n\
         module AppB\n  module Object\n    def zork: () -> Integer\n  end\nend\n\
         module AppC\n  module Kernel\n    def zork: () -> Integer\n  end\nend\n\
         module AppD\n  module BasicObject\n    def zork: () -> Integer\n  end\nend\n\
         module AppE\n  module Enumerable\n    def zork: () -> Integer\n  end\nend\n\
         module AppF\n  module Helper\n    def zork: () -> Integer\n  end\n  module Comparable\n    include Helper\n  end\nend\n\
         module AppG\n  class String\n    def zork: () -> Integer\n  end\nend\n\
         class PlainControl\nend\n",
    );
    for class in [
        "Integer",
        "String",
        "Array",
        "NilClass",
        "Comparable",
        "Object",
        "Kernel",
        "BasicObject",
        "Enumerable",
    ] {
        assert!(
            !idx.class_has_method(class, "zork"),
            "{class}: short-key witness must fire"
        );
        assert!(
            !idx.qualified_class_has_method(class, "zork"),
            "{class}: qualified witness must fire"
        );
    }
    // The namespaced entries keep their own method (own def or loaded include).
    for q in [
        "AppA::Comparable",
        "AppB::Object",
        "AppC::Kernel",
        "AppD::BasicObject",
        "AppE::Enumerable",
        "AppF::Comparable",
        "AppG::String",
    ] {
        assert!(
            idx.qualified_class_has_method(q, "zork"),
            "{q}.zork must stay present"
        );
    }
    // Must-still-fire controls: real core methods stay present and a buildable
    // project class still witnesses absence.
    for (class, method) in [
        ("String", "upcase"),
        ("Integer", "to_s"),
        ("Array", "each"),
        ("Comparable", "<"),
        ("Object", "frozen?"),
        ("Kernel", "tap"),
    ] {
        assert!(
            idx.class_has_method(class, method),
            "{class}#{method} must stay present"
        );
        assert!(
            idx.qualified_class_has_method(class, method),
            "qualified {class}#{method} must stay present"
        );
    }
    assert!(!idx.class_has_method("PlainControl", "zork"));
    assert!(!idx.qualified_class_has_method("PlainControl", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1333: the return-lookup family routes a core receiver through the
/// qualified registry whenever one exists (as `class_has_method` does since
/// #1308/#1319), so a namespaced same-leaf twin (`AppK::Kernel#zork`,
/// `AppS::String#zork_str`, `AppO::Object#zork_obj`,
/// `AppC::Comparable#zork_cmp`) must not leak its return, nil bit, tuple
/// shape, block return, block-free return, void mark, arity or singleton
/// return into core receivers through the merged short-key chain.
#[test]
fn namespaced_core_twin_return_lookups_do_not_leak() {
    let (idx, dir) = load(
        "namespaced_core_return_leak",
        "module AppK\n  module Kernel\n    def zork: () -> Integer\n    def zork_nil: () -> String?\n    def zork_tuple: () -> [Integer, String]\n    def zork_block: () { () -> Integer } -> String\n    def zork_void: () -> void\n    def zork_arity: (Integer, String) -> Integer\n    def zork_bf: (String) -> Integer\n               | (String) { (String) -> void } -> nil\n  end\nend\n\
         module AppS\n  class String\n    def zork_str: () -> Integer\n    def self.zork_s: () -> Integer\n    def self.zork_snil: () -> String?\n    def self.zork_stuple: () -> [Integer, Integer]\n    def self.zork_svoid: () -> void\n  end\nend\n\
         module AppO\n  class Object\n    def zork_obj: () -> Integer\n    def self.zork_os: () -> Integer\n  end\nend\n\
         module AppC\n  module Comparable\n    def zork_cmp: () -> Integer\n  end\nend\n\
         class ZzVoidControl\n  def v: () -> void\n  def self.sv: () -> void\nend\n",
    );
    for class in [
        "Integer",
        "String",
        "Array",
        "NilClass",
        "Comparable",
        "Object",
        "Kernel",
        "BasicObject",
    ] {
        assert_eq!(idx.method_return(class, "zork"), None, "{class}: zork return leaked");
        assert_eq!(
            idx.method_return(class, "zork_obj"),
            None,
            "{class}: AppO::Object return leaked"
        );
        assert_eq!(
            idx.method_return_nilable(class, "zork_nil"),
            None,
            "{class}: nilable return leaked"
        );
        assert_eq!(
            idx.method_tuple_return(class, "zork_tuple"),
            None,
            "{class}: tuple return leaked"
        );
        assert_eq!(
            idx.method_return_with_block(class, "zork_block"),
            None,
            "{class}: block return leaked"
        );
        assert_eq!(
            idx.method_return_block_free(class, "zork_bf"),
            None,
            "{class}: block-free return leaked"
        );
        assert!(
            !idx.method_return_is_void(class, "zork_void"),
            "{class}: void mark leaked"
        );
        assert_eq!(
            idx.method_arity(class, "zork_arity"),
            None,
            "{class}: arity leaked"
        );
    }
    for class in ["Integer", "String", "Array", "NilClass", "Comparable", "Kernel"] {
        assert_eq!(
            idx.method_return(class, "zork_cmp"),
            None,
            "{class}: AppC::Comparable return leaked"
        );
    }
    // The namespaced `AppS::String` twin leaks only into the short `String`
    // leaf, so check that core receiver directly.
    assert_eq!(idx.method_return("String", "zork_str"), None);
    assert_eq!(idx.singleton_method_return("String", "zork_s"), None);
    assert_eq!(
        idx.receiver_singleton_method_return_nilable("String", "zork_snil"),
        None
    );
    assert_eq!(idx.singleton_method_tuple_return("String", "zork_stuple"), None);
    assert!(!idx.singleton_method_is_void("String", "zork_svoid"));
    assert_eq!(idx.singleton_method_return("Object", "zork_os"), None);
    // Receiver-aware routes prefer the qualified entry for core names too.
    assert_eq!(idx.receiver_method_return("String", "zork"), None);
    assert_eq!(idx.receiver_method_tuple_return("String", "zork_tuple"), None);

    // The namespaced entries keep their own returns, shapes and marks.
    assert_eq!(idx.method_return("AppK::Kernel", "zork"), Some("Integer"));
    assert_eq!(
        idx.method_return_nilable("AppK::Kernel", "zork_nil"),
        Some(("String", true))
    );
    assert!(idx.method_tuple_return("AppK::Kernel", "zork_tuple").is_some());
    assert_eq!(
        idx.method_return_with_block("AppK::Kernel", "zork_block"),
        Some("String")
    );
    assert_eq!(
        idx.method_return_block_free("AppK::Kernel", "zork_bf"),
        Some("Integer")
    );
    assert!(idx.method_return_is_void("AppK::Kernel", "zork_void"));
    assert_eq!(idx.method_arity("AppK::Kernel", "zork_arity"), Some((2, Some(2))));
    assert_eq!(idx.method_return("AppS::String", "zork_str"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("AppS::String", "zork_s"), Some("Integer"));
    assert_eq!(
        idx.receiver_singleton_method_return_nilable("AppS::String", "zork_snil"),
        Some(("AppS::String", true))
    );
    assert!(idx.singleton_method_tuple_return("AppS::String", "zork_stuple").is_some());
    assert!(idx.singleton_method_is_void("AppS::String", "zork_svoid"));
    assert_eq!(idx.method_return("AppO::Object", "zork_obj"), Some("Integer"));
    assert_eq!(idx.method_return("AppC::Comparable", "zork_cmp"), Some("Integer"));

    // Must-still-fire controls: real core returns and the project void control
    // resolve through the same qualified routing.
    assert_eq!(idx.method_return("String", "upcase"), Some("String"));
    assert_eq!(idx.method_return("Hash", "compact"), Some("Hash"));
    assert_eq!(
        idx.method_return_nilable("String", "byteslice"),
        Some(("String", true))
    );
    assert!(idx.method_tuple_return("String", "partition").is_some());
    assert_eq!(idx.method_return_with_block("Array", "map"), Some("Array"));
    assert_eq!(idx.method_return_block_free("String", "split"), Some("Array"));
    assert_eq!(idx.singleton_method_return("Time", "now"), Some("Time"));
    assert_eq!(
        idx.singleton_method_return_block_free("Dir", "glob"),
        Some("Array")
    );
    assert_eq!(idx.method_arity("Integer", "+"), Some((1, Some(1))));
    assert!(idx.method_return_is_void("ZzVoidControl", "v"));
    assert!(idx.singleton_method_is_void("ZzVoidControl", "sv"));
    assert!(!idx.method_return_is_void("String", "upcase"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1293: an instance `alias` declared in a module whose original
/// comes from the module's self-type (`module A : K; alias ya y; end`) is
/// imported into an includer/prepender by RBS's `define_instance`, so
/// `CA.new.ya` resolves while the self-type's `y` itself does NOT leak to CA.
/// Covers top-level, lexical and nested self-types, interfaces, alias chains,
/// prepend and the must-still-fire controls.
#[test]
fn module_self_type_alias_reaches_instance_surface() {
    // One load for every shape: each case has its own numeric suffix so the
    // combined fixture stays cheap (the suite has timing-sensitive self-type
    // tests).
    let cases: Vec<(&str, &str, Vec<&str>)> = vec![
        (
            "CA1",
            "module A1 : K1\n  class K1\n    def y: () -> Integer\n  end\n  alias ya y\nend\nclass CA1\n  include A1\nend\n",
            vec!["ya"],
        ),
        (
            "CA2",
            "module A2 : K2\n  class K2\n    def y: () -> Integer\n  end\n  alias ya y\nend\nclass CA2\n  prepend A2\nend\n",
            vec!["ya"],
        ),
        (
            "CA3",
            "interface _I3\n  def y: () -> Integer\nend\nmodule A3 : _I3\n  alias ya y\nend\nclass CA3\n  include A3\nend\n",
            vec!["ya"],
        ),
        (
            "CA4",
            "interface _J4\n  def y: () -> Integer\nend\ninterface _I4\n  include _J4\nend\nmodule A4 : _I4\n  alias ya y\nend\nclass CA4\n  include A4\nend\n",
            vec!["ya"],
        ),
        (
            "CA5",
            "class K5\n  def y: () -> Integer\nend\nmodule A5 : K5\n  alias z5 y\n  alias ya z5\nend\nclass CA5\n  include A5\nend\n",
            vec!["z5", "ya"],
        ),
        (
            "CA6",
            "class Base6\n  def y: () -> Integer\nend\nclass K6 < Base6\nend\nmodule A6 : K6\n  alias ya y\nend\nclass CA6\n  include A6\nend\n",
            vec!["ya"],
        ),
        (
            "CA7",
            "class K7\n  def foo: () -> Integer\n  alias y foo\nend\nmodule A7 : K7\n  alias ya y\nend\nclass CA7\n  include A7\nend\n",
            vec!["ya"],
        ),
        (
            "CA8",
            "class K8\n  def y: () -> Integer\nend\nmodule A8 : K8\n  alias ya y\nend\nclass CA8\n  include A8\n  alias z8 ya\nend\n",
            vec!["ya", "z8"],
        ),
        (
            "CA9",
            "class K9\n  def y: () -> Integer\nend\nmodule A9 : K9\n  alias ya y\nend\nmodule B9\n  include A9\nend\nclass CA9\n  include B9\nend\n",
            vec!["ya"],
        ),
        (
            "CA10",
            "class K10\n  def y: () -> Integer\nend\nmodule A10 : K10\n  alias ya y\nend\nclass B10\n  include A10\nend\nclass CA10 < B10\nend\n",
            vec!["ya"],
        ),
        (
            "CA11",
            "module A11\n  class K11\n    def y: () -> Integer\n  end\nend\nmodule A11 : K11\n  alias ya y\nend\nclass CA11\n  include A11\nend\n",
            vec!["ya"],
        ),
        (
            "A12",
            "module A12 : K12\n  class K12\n    def y: () -> Integer\n  end\n  alias ya y\nend\n",
            vec!["ya", "y"],
        ),
    ];
    let mut src = String::new();
    for (_, case_src, _) in &cases {
        src.push_str(case_src);
    }
    src.push_str("\
module Ns1\n  class K\n    def y: () -> Integer\n  end\n  module A : K\n    alias ya y\n  end\n  class CA\n    include A\n  end\nend\n\
module Ns2\n  class K\n    def y: () -> Integer\n  end\n  module A : K\n    alias ya y\n  end\n  class CA\n    prepend A\n  end\nend\n");
    let (idx, dir) = load("instance_selftype_alias", &src);
    for (class, _, present) in &cases {
        let module_own = *class == "A12";
        for m in present {
            assert!(idx.class_has_method(class, m), "{class}.{m} must be present");
            assert!(
                idx.qualified_class_has_method(class, m),
                "qualified {class}.{m} must be present"
            );
        }
        // Must-still-fire controls: the self-type's own methods do NOT leak to
        // an includer/prepender, and a typo still witnesses absence. (A
        // module's own definition folds its self-type methods, so `y` is
        // present on A12 itself.)
        let absent: &[&str] = if module_own { &["zork"] } else { &["y", "zork"] };
        for m in absent {
            assert!(
                !idx.class_has_method(class, m),
                "{class}.{m} must witness absence"
            );
            assert!(
                !idx.qualified_class_has_method(class, m),
                "qualified {class}.{m} must witness absence"
            );
        }
    }
    // Lexical and prepend variants inside namespaces (qualified names).
    for class in ["Ns1::CA", "Ns2::CA"] {
        assert!(
            idx.qualified_class_has_method(class, "ya"),
            "{class}.ya must be present"
        );
        for m in ["y", "zork"] {
            assert!(
                !idx.qualified_class_has_method(class, m),
                "{class}.{m} must witness absence"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1302: an instance alias imported through a module's self-type must
/// carry the original's return type, arity and overloads into the includer /
/// prepender. Covers the issue's class self-type table, alias chains, inherited
/// self-types, interface self-types, attributes, qualified nested declarations,
/// own/included-module/included-interface shadowing, implicit-Object self-types
/// and the must-still-fire controls.
#[test]
fn module_self_type_alias_signature_resolves() {
    type SigCase = (
        &'static str,
        &'static str,
        &'static str,
        Option<(&'static str, bool)>,
        Option<(usize, Option<usize>)>,
    );
    let cases: Vec<SigCase> = vec![
        (
            "sig_basic",
            "class K1\n  def y: () -> Integer\nend\nmodule A1 : K1\n  alias ya y\nend\nclass CA1\n  include A1\nend\n",
            "CA1",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_prepend",
            "class K2\n  def y: () -> Integer\nend\nmodule A2 : K2\n  alias ya y\nend\nclass CA2\n  prepend A2\nend\n",
            "CA2",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_chain",
            "class K3\n  def y: () -> Integer\nend\nmodule A3 : K3\n  alias z y\n  alias ya z\nend\nclass CA3\n  include A3\nend\n",
            "CA3",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_inherit",
            "class Base4\n  def y: () -> Integer\nend\nclass K4 < Base4\nend\nmodule A4 : K4\n  alias ya y\nend\nclass CA4\n  include A4\nend\n",
            "CA4",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_interface",
            "interface _I5\n  def y: () -> Integer\nend\nmodule A5 : _I5\n  alias ya y\nend\nclass CA5\n  include A5\nend\n",
            "CA5",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_interface_include",
            "interface _J6\n  def y: () -> Integer\nend\ninterface _I6\n  include _J6\nend\nmodule A6 : _I6\n  alias ya y\nend\nclass CA6\n  include A6\nend\n",
            "CA6",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_original_alias",
            "class K7\n  def foo: () -> Integer\n  alias y foo\nend\nmodule A7 : K7\n  alias ya y\nend\nclass CA7\n  include A7\nend\n",
            "CA7",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_own_def_wins",
            "class K8\n  def y: () -> Integer\nend\nmodule A8 : K8\n  def y: () -> String\n  alias ya y\nend\nclass CA8\n  include A8\nend\n",
            "CA8",
            Some(("String", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_included_module_wins",
            "class K9\n  def y: () -> Integer\nend\nmodule M9\n  def y: () -> String\nend\nmodule A9 : K9\n  include M9\n  alias ya y\nend\nclass CA9\n  include A9\nend\n",
            "CA9",
            Some(("String", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_included_interface_wins",
            "class K10\n  def y: () -> Integer\nend\ninterface _J10\n  def y: () -> String\nend\nmodule A10 : K10\n  include _J10\n  alias ya y\nend\nclass CA10\n  include A10\nend\n",
            "CA10",
            Some(("String", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_attr_selftype",
            "class K11\n  attr_reader y: Integer\nend\nmodule A11 : K11\n  alias ya y\nend\nclass CA11\n  include A11\nend\n",
            "CA11",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_module_selftype",
            "module K12\n  def y: () -> Integer\nend\nmodule A12 : K12\n  alias ya y\nend\nclass CA12\n  include A12\nend\n",
            "CA12",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_include_chain",
            "class K13\n  def y: () -> Integer\nend\nmodule A13 : K13\n  alias ya y\nend\nmodule B13\n  include A13\nend\nclass CA13\n  include B13\nend\n",
            "CA13",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_implicit_object",
            "module A14\n  alias ya to_s\nend\nclass CA14\n  include A14\nend\n",
            "CA14",
            Some(("String", false)),
            Some((0, Some(0))),
        ),
        (
            "sig_nilable",
            "class K15\n  def y: () -> String?\nend\nmodule A15 : K15\n  alias ya y\nend\nclass CA15\n  include A15\nend\n",
            "CA15",
            Some(("String", true)),
            Some((0, Some(0))),
        ),
        (
            "sig_required_arg",
            "class K16\n  def y: (String) -> Integer\nend\nmodule A16 : K16\n  alias ya y\nend\nclass CA16\n  include A16\nend\n",
            "CA16",
            Some(("Integer", false)),
            Some((1, Some(1))),
        ),
        (
            "sig_interface_alias",
            "interface _I21\n  def y: () -> Integer\n  alias z y\nend\nmodule A21 : _I21\n  alias ya z\nend\nclass CA21\n  include A21\nend\n",
            "CA21",
            Some(("Integer", false)),
            Some((0, Some(0))),
        ),
    ];
    let mut src = String::new();
    for (_, case_src, _, _, _) in &cases {
        src.push_str(case_src);
    }
    // Shadowing controls: an includer's `y` must not retarget the alias, while
    // a nearer own `ya` overrides it.
    src.push_str("\
class K17\n  def y: () -> Integer\nend\nmodule A17 : K17\n  alias ya y\nend\nclass CA17\n  include A17\n  def y: () -> String\nend\n\
class K18\n  def y: () -> Integer\nend\nmodule A18 : K18\n  alias ya y\nend\nmodule B18\n  include A18\n  def ya: () -> String\nend\nclass CA18\n  include B18\nend\n\
class K19\n  def y: () -> Integer\nend\nmodule A19 : K19\n  alias ya y\nend\nclass CA19\n  include A19\n  def ya: () -> String\nend\n\
module Ns20\n  class K20\n    def y: () -> Integer\n  end\n  module A20 : K20\n    alias ya y\n  end\n  class CA20\n    include A20\n  end\nend\n\
class NegK\n  def y: () -> Integer\nend\nmodule NegA : NegK\n  alias ya nope\nend\nclass NegCA\n  include NegA\nend\n\
module CycA : CycB\n  alias ya y\nend\nmodule CycB : CycA\n  def y: () -> Integer\nend\nclass CycCA\n  include CycA\nend\n");
    let (idx, dir) = load("instance_selftype_alias_signature", &src);
    for (tag, _, class, ret, arity) in &cases {
        assert_eq!(
            idx.receiver_method_return(class, "ya"),
            *ret,
            "{tag}: qualified receiver return for {class}#ya"
        );
        assert_eq!(
            idx.method_return(class, "ya"),
            ret.map(|(c, _)| c),
            "{tag}: short method_return for {class}#ya"
        );
        assert_eq!(
            idx.method_arity(class, "ya"),
            *arity,
            "{tag}: arity for {class}#ya"
        );
        assert!(
            idx.method_overloads(class, "ya").is_some(),
            "{tag}: overloads for {class}#ya"
        );
        assert!(
            idx.qualified_method_overloads(class, "ya").is_some(),
            "{tag}: qualified overloads for {class}#ya"
        );
        // Must-still-fire controls: the self-type's own method does not leak to
        // an includer/prepender (unless the module itself defines `y`), and a
        // typo still witnesses absence.
        if !matches!(
            *tag,
            "sig_own_def_wins" | "sig_included_module_wins" | "sig_included_interface_wins"
        ) {
            assert!(
                !idx.class_has_method(class, "y"),
                "{tag}: {class}.y must not leak from the self-type"
            );
        }
        if *tag != "sig_included_interface_wins" {
            assert!(
                !idx.class_has_method(class, "zork"),
                "{tag}: {class}.zork must witness absence"
            );
        }
        assert_eq!(idx.method_return(class, "zork"), None, "{tag}: typo return");
        assert_eq!(idx.method_arity(class, "zork"), None, "{tag}: typo arity");
    }
    // Shadowing: includer's y does not change the imported alias signature.
    assert_eq!(idx.receiver_method_return("CA17", "ya"), Some(("Integer", false)));
    assert_eq!(idx.method_arity("CA17", "ya"), Some((0, Some(0))));
    // Nearer own `ya` overrides the imported alias.
    for class in ["CA18", "CA19"] {
        assert_eq!(
            idx.receiver_method_return(class, "ya"),
            Some(("String", false)),
            "{class}.ya override"
        );
        assert_eq!(idx.method_arity(class, "ya"), Some((0, Some(0))));
    }
    // Nested namespace: qualified resolver path.
    assert_eq!(
        idx.receiver_method_return("Ns20::CA20", "ya"),
        Some(("Integer", false))
    );
    assert_eq!(
        idx.method_return("Ns20::CA20", "ya"),
        Some("Integer")
    );
    assert_eq!(
        idx.qualified_method_overloads("Ns20::CA20", "ya").map(|ov| ov.len()),
        Some(1)
    );
    assert_eq!(idx.method_arity("Ns20::CA20", "ya"), Some((0, Some(0))));
    assert!(idx.method_overloads("Ns20::CA20", "ya").is_some());
    // Negative controls: a missing alias original and a self-type cycle both
    // fail the reference's definition build, so the port must decline the
    // signature lookups (never invent a return type or arity).
    for class in ["NegCA", "CycCA"] {
        assert_eq!(
            idx.method_return(class, "ya"),
            None,
            "{class}: return must decline"
        );
        assert_eq!(
            idx.receiver_method_return(class, "ya"),
            None,
            "{class}: qualified return must decline"
        );
        assert_eq!(
            idx.method_arity(class, "ya"),
            None,
            "{class}: arity must decline"
        );
        assert!(
            idx.method_overloads(class, "ya").is_none(),
            "{class}: overloads must decline"
        );
        assert!(
            idx.qualified_method_overloads(class, "ya").is_none(),
            "{class}: qualified overloads must decline"
        );
        assert_eq!(
            idx.method_return(class, "zork"),
            None,
            "{class}: typo must decline"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1302 Round 1 review, blocking 2: RBS resolves an alias original
/// against the receiver's definition built so far (superclass, earlier
/// includes, a prepend's owner), and only then against the declaring module's
/// self-types. Every provider here differs in arity or return from the
/// self-type, so the receiver-chain answer is observable.
#[test]
fn alias_original_prefers_receiver_definition_over_self_type() {
    let src = "\
class K
  def y: () -> Integer
end
module A : K
  alias ya y
end
class Base
  def y: (Integer) -> String
end
class CS < Base
  include A
end
module M
  def y: (Integer) -> String
end
class CM
  include M
  include A
end
class CPP
  prepend A
  def y: (Integer) -> String
end
interface _Y
  def y: () -> Integer
end
module AI : _Y
  alias yi y
end
class CAI < Base
  include AI
end
class BaseObj
  def to_s: () -> Integer
end
module Obj
  alias s to_s
end
class CObj2 < BaseObj
  include Obj
end
class CM2
  include A
  include M
end
class COwn
  include A
  def y: () -> String
end
";
    let (idx, dir) = load("alias_receiver_definition_order", src);
    for (class, method) in [
        ("CS", "ya"),
        ("CM", "ya"),
        ("CPP", "ya"),
        ("CAI", "yi"),
    ] {
        assert_eq!(
            idx.method_return(class, method),
            Some("String"),
            "{class}#{method}: receiver-chain return"
        );
        assert_eq!(
            idx.receiver_method_return(class, method),
            Some(("String", false)),
            "{class}#{method}: qualified receiver-chain return"
        );
        assert_eq!(
            idx.method_arity(class, method),
            Some((1, Some(1))),
            "{class}#{method}: receiver-chain arity"
        );
    }
    assert_eq!(idx.method_return("CObj2", "s"), Some("Integer"));
    assert_eq!(idx.method_arity("CObj2", "s"), Some((0, Some(0))));
    // Must-still-fire control: M included AFTER A is not in the receiver
    // definition yet when A's alias is resolved, so the self-type K wins.
    assert_eq!(idx.method_return("CM2", "ya"), Some("Integer"));
    assert_eq!(idx.method_arity("CM2", "ya"), Some((0, Some(0))));
    // The receiver's own method before an include is not after the declaring
    // entry in MRO, so the self-type still wins.
    assert_eq!(idx.method_return("COwn", "ya"), Some("Integer"));
    assert_eq!(idx.method_arity("COwn", "ya"), Some((0, Some(0))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1302 Round 1 review, blocking 1: arity/overloads read the isolated
/// qualified registry, so a top-level class sharing a leaf with a nested RBS
/// declaration uses its own signature, and an `inferred-signature` member is
/// detectable.
#[test]
fn qualified_registry_disambiguates_leaf_collisions_and_inferred_signature() {
    let src = "\
module Admin
  class Widget
    def run: (Integer) -> String
  end
end
class Widget
  def run: () -> Integer
end
class InferredFoo
  %a{rigor:v1:inferred-signature}
  def run: (Integer) -> String
end
";
    let (idx, dir) = load("leaf_collision_arity", src);
    assert_eq!(idx.method_arity("Widget", "run"), Some((0, Some(0))));
    assert_eq!(
        idx.method_arity("Admin::Widget", "run"),
        Some((1, Some(1)))
    );
    assert!(idx.method_overloads("Widget", "run").is_some());
    assert!(idx.method_overloads("Admin::Widget", "run").is_some());
    assert!(idx.method_has_inferred_signature("InferredFoo", "run"));
    assert!(!idx.method_has_inferred_signature("Widget", "run"));
    let _ = std::fs::remove_dir_all(&dir);
}
/// rigor-rs#1320: a project reopen of a pre-existing class that names a type
/// nothing provides fails its definition build (`RBS::NoTypeFoundError`) on
/// the reference — the missing-type stub pass only covers classes whose
/// primary declaration is a project file. The class reads `Dynamic[top]` on
/// both sides and the run-level row carries the exact unresolved detail.
#[test]
fn core_class_reopen_with_unresolved_type_fails_build() {
    let (idx, dir) = load(
        "core_reopen_missing",
        "class Integer\n  def zed: (Missing) -> Missing\nend\n",
    );
    assert!(idx.class_has_method("Integer", "zork"), "instance side must decline");
    assert!(idx.class_has_singleton_method("Integer", "zork"), "singleton side must decline");
    assert!(idx.method_arity("Integer", "+").is_none(), "arity must decline");
    assert!(idx.method_return("Integer", "to_s").is_none(), "return must decline");
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let f = facts.failures.get("Integer").expect("Integer failure");
    assert_eq!(f.error_class, "RBS::NoTypeFoundError");
    assert_eq!(f.member, Some("Missing"));
    assert_eq!(f.files.len(), 1);
    assert!(f.files[0].ends_with("/s.rbs"), "{:?}", f.files);
    let detail = f.unresolved.as_ref().expect("unresolved detail");
    assert_eq!(detail.token, "Missing");
    assert!(
        detail.location.as_deref().is_some_and(|l| l.ends_with(":2:12...2:19")),
        "{:?}",
        detail.location
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Controls: a declared type, and one a project class's stub pass
    // supplies, resolve, so the reopened classes still witness `zork`.
    let (idx, dir) = load(
        "core_reopen_stubbed",
        "class Foo\n  def x: (Missing) -> Integer\nend\nclass Integer\n  def zed: (Missing) -> Missing\nend\nclass Float\n  def zed: () -> Integer\nend\n",
    );
    assert!(
        !idx.class_has_method("Integer", "zork"),
        "stubbed type must build: {:?}",
        idx.definition_build_facts()
    );
    assert!(!idx.class_has_method("Float", "zork"), "buildable reopen must build");
    let facts = idx.definition_build_facts();
    assert!(!facts.failures.contains_key("Integer"), "{facts:?}");
    assert!(!facts.failures.contains_key("Float"), "{facts:?}");
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "core_reopen_declared",
        "class Missing\nend\nclass Integer\n  def zed: (Missing) -> Missing\nend\n",
    );
    assert!(!idx.class_has_method("Integer", "zork"), "declared type must build");
    assert!(!idx.definition_build_facts().failures.contains_key("Integer"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1320: the failure reaches descendants and self-typed modules, but
/// `def self.x` / `initialize` signatures (never variance-validated) and an
/// unresolved `extend` argument (singleton-only) stay out of the instance
/// build.
#[test]
fn unresolved_core_reopen_propagation_and_controls() {
    let (idx, dir) = load(
        "core_reopen_sub",
        "class Sub < Integer\nend\nclass Integer\n  def zed: (Missing) -> Missing\nend\n",
    );
    assert!(idx.class_has_method("Sub", "zork"), "descendant instance must decline");
    assert!(idx.class_has_singleton_method("Sub", "zork"), "descendant singleton must decline");
    let f = idx.definition_build_facts().failures.get("Sub").expect("Sub failure");
    assert_eq!(f.error_class, "RBS::NoTypeFoundError");
    assert_eq!(f.member, Some("Missing"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "core_reopen_selfonly_init",
        "class Integer\n  def self.zed: (Missing) -> Missing\n  def initialize: (Missing) -> void\nend\n",
    );
    assert!(!idx.class_has_method("Integer", "zork"), "self-only missing type builds");
    assert!(!idx.class_has_singleton_method("Integer", "zork"));
    assert!(
        !idx.definition_build_facts().failures.contains_key("Integer"),
        "initialize is not variance-validated: {:?}",
        idx.definition_build_facts()
    );
    let _ = std::fs::remove_dir_all(&dir);

    // An unresolved `include` argument fails both sides; the member keeps the
    // written spelling. An unresolved `extend` argument fails only the
    // singleton side.
    let (idx, dir) = load(
        "core_reopen_mixin_args",
        "module M[T]\nend\nclass Integer\n  include M[Missing]\nend\nclass String\n  extend M[Missing]\nend\n",
    );
    assert!(idx.class_has_method("Integer", "zork"));
    assert!(idx.class_has_singleton_method("Integer", "zork"));
    let f = idx.definition_build_facts().failures.get("Integer").expect("Integer failure");
    assert_eq!(f.error_class, "RBS::NoTypeFoundError");
    assert_eq!(f.member, Some("Missing"));
    assert!(!idx.class_has_method("String", "zork"), "extend arg leaves instance side");
    assert!(idx.class_has_singleton_method("String", "zork"), "extend arg singleton declines");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1320 review B2: a `| ...`-overloading member's own types are never
/// variance-validated, so an unresolved type in its signature must not fail
/// the class build (the usual way to extend a core operator).
#[test]
fn overloading_reopen_with_unresolved_type_still_builds() {
    let (idx, dir) = load(
        "core_reopen_overloading_missing",
        "class Integer\n  def +: (Money) -> Money | ...\nend\n",
    );
    assert!(!idx.class_has_method("Integer", "zork"), "overloading member must build");
    assert!(!idx.class_has_singleton_method("Integer", "zork"));
    assert!(idx.method_arity("Integer", "+").is_some());
    let facts = idx.definition_build_facts();
    assert!(facts.failures.is_empty(), "{facts:?}");
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let _ = std::fs::remove_dir_all(&dir);

    // A plain member beside the `| ...` overload still fails the build, and
    // the first failure names its own unresolved type.
    let (idx, dir) = load(
        "core_reopen_overloading_plus_plain",
        "class Integer\n  def +: (Money) -> Money | ...\n  def zed: (Missing) -> Missing\nend\n",
    );
    assert!(idx.class_has_method("Integer", "zork"));
    let f = idx.definition_build_facts().failures.get("Integer").expect("Integer failure");
    assert_eq!(f.error_class, "RBS::NoTypeFoundError");
    assert_eq!(f.member, Some("Missing"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1320: a reopened MODULE's own instance definition fails on the
/// reference, but its `define_instance` contribution to includers/extenders
/// still builds; only its own receiver (and singleton) reads `Dynamic[top]`.
#[test]
fn unresolved_core_module_reopen_stays_soft_for_includers() {
    let (idx, dir) = load(
        "core_module_reopen_missing",
        "module Kernel\n  def zed: (Missing) -> Missing\nend\nclass C\n  extend Kernel\nend\n",
    );
    assert!(idx.class_has_method("Kernel", "zork"), "Kernel instance must decline");
    assert!(idx.class_has_singleton_method("Kernel", "zork"), "Kernel singleton must decline");
    assert!(!idx.class_has_method("Integer", "zork"), "Integer still witnesses zork");
    assert_eq!(idx.method_arity("Integer", "zed"), Some((1, Some(1))));
    // An extended module keeps its instance methods on the extender's
    // singleton surface, and the extender does not inherit the module's
    // failure.
    assert!(!idx.class_has_method("C", "zork"));
    assert!(!idx.class_has_singleton_method("C", "zork"));
    let facts = idx.definition_build_facts();
    assert!(facts.failures.contains_key("Kernel"), "{facts:?}");
    assert!(!facts.failures.contains_key("C"), "{facts:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1336: a project reopen of a core class with an unresolvable mixin
/// fails `String`'s definition build on the reference (`NoMixinFoundError`), so
/// every signature lookup on the class reads `Dynamic[top]` — returns, arity,
/// tuple/block shapes and void marks included — and the existence witness
/// declines. The `definition_build_facts` row still classifies the failure
/// exactly; a buildable control keeps answering.
#[test]
fn reopened_core_missing_mixin_marks_definition_unbuildable() {
    let (idx, dir) = load(
        "core_reopen_missing_mixin",
        "class String\n  include NoSuchMod\n  def shout: (Integer) -> Integer\n  def pair: () -> [Integer, String]\n  def blk: () { () -> Integer } -> String\n  def voidy: () -> void\nend\n\
         class Plain\n  def shout: () -> Integer\nend\n",
    );
    let facts = idx.definition_build_facts();
    let failure = facts.failures.get("String").expect("String failure");
    assert_eq!(failure.error_class, "RBS::NoMixinFoundError");
    assert_eq!(failure.member, Some("NoSuchMod"));
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    assert_eq!(idx.method_return("String", "shout"), None);
    assert_eq!(idx.method_arity("String", "shout"), None);
    assert_eq!(idx.method_tuple_return("String", "pair"), None);
    assert_eq!(idx.method_return_with_block("String", "blk"), None);
    assert!(!idx.method_return_is_void("String", "voidy"));
    assert!(idx.qualified_class_has_method("String", "zork"));
    assert!(idx.class_has_method("String", "zork"));
    // Control: a buildable class still answers its own signature and witnesses
    // absence.
    assert_eq!(idx.method_return("Plain", "shout"), Some("Integer"));
    assert!(!idx.class_has_method("Plain", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1336: `prepend` and a non-module mixin (`include Integer`) fail the
/// instance build the same way; a valid interface include keeps the class
/// buildable.
#[test]
fn reopened_core_missing_prepend_and_nonmodule_mixin_fail() {
    let (idx, dir) = load(
        "core_reopen_prepend_mixin_class",
        "class String\n  prepend NoSuchMod\n  def shout: () -> Integer\nend\n\
         class Integer\n  include String\n  def shout: () -> Integer\nend\n\
         interface _I\n  def hi: () -> Integer\nend\n\
         class Symbol\n  include _I\n  def shout: () -> Integer\nend\n",
    );
    let facts = idx.definition_build_facts();
    assert_eq!(
        facts.failures.get("String").map(|f| f.error_class),
        Some("RBS::NoMixinFoundError")
    );
    assert_eq!(idx.method_return("String", "shout"), None);
    assert!(idx.class_has_method("String", "zork"));
    assert_eq!(
        facts.failures.get("Integer").map(|f| f.error_class),
        Some("RBS::MixinClassError")
    );
    assert_eq!(idx.method_return("Integer", "shout"), None);
    assert!(idx.class_has_method("Integer", "zork"));
    // Control: an interface include builds normally.
    assert_eq!(idx.method_return("Symbol", "shout"), Some("Integer"));
    assert!(!idx.class_has_method("Symbol", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1336: an unresolved `extend` fails only the SINGLETON build — the
/// instance surface keeps answering and witnessing — while the class-method
/// lookup declines. A valid `extend` control still resolves.
#[test]
fn reopened_core_missing_extend_is_singleton_only() {
    let (idx, dir) = load(
        "core_reopen_extend",
        "class String\n  extend NoSuchMod\n  def shout: () -> Integer\n  def self.sing: () -> Integer\nend\n\
         module M\n  def sm: () -> Integer\nend\n\
         class Integer\n  extend M\n  def self.ok: () -> Integer\nend\n",
    );
    let facts = idx.definition_build_facts();
    let failure = facts.failures.get("String").expect("String failure");
    assert_eq!(failure.error_class, "RBS::NoMixinFoundError");
    assert_eq!(failure.member, Some("NoSuchMod"));
    assert_eq!(idx.method_return("String", "shout"), Some("Integer"));
    assert_eq!(idx.method_arity("String", "shout"), Some((0, Some(0))));
    assert!(!idx.class_has_method("String", "zork"));
    assert_eq!(idx.singleton_method_return("String", "sing"), None);
    assert!(idx.class_has_singleton_method("String", "zork"));
    // Control: a valid `extend` builds both sides.
    assert!(idx.class_has_singleton_method("Integer", "sm"));
    assert_eq!(idx.singleton_method_return("Integer", "ok"), Some("Integer"));
    assert!(!idx.class_has_singleton_method("Integer", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1336: an instance-failed module takes its includers and `extend`ers
/// (and their superclasses) with it on the build — extenders fail only their
/// singleton build; a direct singleton failure is inherited down the
/// superclass chain.
#[test]
fn mixin_failure_propagates_to_includers_extenders_and_subclasses() {
    let (idx, dir) = load(
        "mixin_failure_propagation",
        "module M\n  include NoSuchMod\n  def shout: () -> Integer\nend\n\
         class C\n  extend M\n  def self.mine: () -> Integer\nend\n\
         class D < C\n  def self.dm: () -> Integer\nend\n\
         class Inc\n  include M\n  def own: () -> Integer\nend\n\
         class Sub < Inc\n  def sub: () -> Integer\nend\n\
         class A\n  alias self.y self.x\n  def self.ok: () -> Integer\nend\n\
         class B < A\n  def self.bm: () -> Integer\nend\n",
    );
    assert_eq!(idx.method_return("M", "shout"), None);
    assert_eq!(idx.singleton_method_return("C", "mine"), None);
    assert_eq!(idx.singleton_method_return("D", "dm"), None);
    assert!(!idx.class_has_method("C", "zork"));
    assert!(!idx.class_has_method("D", "zork"));
    assert_eq!(idx.method_return("Inc", "own"), None);
    assert_eq!(idx.method_return("Sub", "sub"), None);
    assert!(idx.class_has_method("Inc", "zork"));
    assert!(idx.class_has_method("Sub", "zork"));
    assert_eq!(idx.singleton_method_return("A", "ok"), None);
    assert_eq!(idx.singleton_method_return("B", "bm"), None);
    assert!(!idx.class_has_method("B", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}




/// rigor-rs#1278: an unknown alias original in a module fails the module's
/// own build, but an includer or extender retries it against the receiver
/// definition it has accumulated (superclass surface, earlier mixins, and
/// `Class`/`Module` for `extend`). The rescued includer builds and witnesses
/// absence; the module itself still declines.
#[test]
fn unknown_alias_original_supplied_by_receiver_builds_includer() {
    let cases = [
        (
            "enumerable_reopen",
            "module Enumerable[unchecked out Elem]\n  alias ya inspect\nend\n",
            "Enumerable",
            &["Array", "Hash"][..],
        ),
        (
            "comparable_reopen",
            "module Comparable\n  alias ya to_s\nend\n",
            "Comparable",
            &["Integer", "String"][..],
        ),
        (
            "module_include_object_to_s",
            "module A : Comparable\n  alias ya to_s\nend\nclass CA\n  include A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "interface_extend_class_to_s",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya to_s\nend\nclass CA\n  extend A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "interface_include_super",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass P\n  def y: () -> Integer\nend\nclass CA < P\n  include A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "plain_module_include_super",
            "module A\n  alias ya y\nend\nclass P\n  def y: () -> Integer\nend\nclass CA < P\n  include A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "earlier_include",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nmodule M\n  def y: () -> Integer\nend\nclass CA\n  include M\n  include A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "earlier_extend",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nmodule M\n  def y: () -> Integer\nend\nclass CA\n  extend M\n  extend A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "extend_super_singleton",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass P\n  def self.y: () -> Integer\nend\nclass CA < P\n  extend A\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "prepend_own_method",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass CA\n  prepend A\n  def y: () -> Integer\nend\n",
            "A",
            &["CA"][..],
        ),
        (
            "nested_include_super",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nmodule B\n  include A\nend\nclass P\n  def y: () -> Integer\nend\nclass CA < P\n  include B\nend\n",
            "A",
            &["CA"][..],
        ),
    ];
    for (tag, src, module, witnesses) in cases {
        let (idx, dir) = load(&format!("alias_supplied_{tag}"), src);
        assert!(
            idx.class_has_method(module, "zork"),
            "{tag}: declaring module must still decline"
        );
        for &class in witnesses {
            assert!(
                !idx.class_has_method(class, "zork"),
                "{tag}: {class} instance side must witness absence"
            );
            assert!(
                !idx.class_has_singleton_method(class, "zork"),
                "{tag}: {class} singleton side must witness absence"
            );
        }
        let facts = idx.definition_build_facts();
        assert!(
            facts.unclassified.contains(module),
            "{tag}: declaring module stays a known failure"
        );
        for &class in witnesses {
            assert!(
                !facts.unclassified.contains(class) && !facts.failures.contains_key(class),
                "{tag}: rescued {class} is not a build failure: {facts:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1278 must-still-silent controls: the #1252 rows where no
/// ancestor supplies the original still fail the includer/extender; an
/// ordering that puts the supplying mixin AFTER the alias module does not
/// rescue; a subclass cannot supply its failed superclass's original; and a
/// module self-type that rescues its own include does not carry into a
/// further includer.
#[test]
fn unknown_alias_original_unsupplied_controls_stay_silent() {
    let cases = [
        (
            "comparable_extend_no_y",
            "module A : Comparable\n  alias ya y\nend\nclass CA\n  extend A\nend\n",
            "CA",
            false,
        ),
        (
            "comparable_include_no_y",
            "module A : Comparable\n  alias ya y\nend\nclass CA\n  include A\nend\n",
            "CA",
            true,
        ),
        (
            "later_include",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nmodule M\n  def y: () -> Integer\nend\nclass CA\n  include A\n  include M\nend\n",
            "CA",
            true,
        ),
        (
            "later_extend",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nmodule M\n  def y: () -> Integer\nend\nclass CA\n  extend A\n  extend M\nend\n",
            "CA",
            false,
        ),
        (
            "subclass_cannot_rescue",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass P\n  include A\nend\nclass CA < P\n  def y: () -> Integer\nend\n",
            "CA",
            true,
        ),
        (
            "self_type_rescue_not_inherited",
            "interface _I\n  def q: () -> Integer\nend\nclass K\n  def y: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nmodule CA : K\n  include A\nend\nclass C\n  include CA\nend\n",
            "C",
            true,
        ),
    ];
    for (tag, src, class, instance_declines) in cases {
        let (idx, dir) = load(&format!("alias_unsupplied_{tag}"), src);
        assert_eq!(
            idx.class_has_method(class, "zork"),
            instance_declines,
            "{tag}: {class} instance side"
        );
        assert!(
            idx.class_has_singleton_method(class, "zork"),
            "{tag}: {class} singleton side must decline"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}


/// rigor-rs#1278 review round 1, blocking 1: a self-type cycle through the
/// includer must terminate (no stack overflow), counting the revisit as a
/// failed build. The unrelated control still witnesses absence.
#[test]
fn self_type_cycle_through_includer_terminates() {
    let cases = [
        (
            "include",
            "class User\n  include Taggable\n  def name: () -> String\nend\nmodule Taggable : User\n  alias label name\nend\n",
        ),
        (
            "prepend",
            "class User\n  prepend Taggable\n  def name: () -> String\nend\nmodule Taggable : User\n  alias label name\nend\n",
        ),
        (
            "subclass_selftype",
            "class User\n  include Taggable\n  def name: () -> String\nend\nclass Sub < User\nend\nmodule Taggable : Sub\n  alias label name\nend\n",
        ),
        (
            "nested_include",
            "class User\n  include M\n  def name: () -> String\nend\nmodule M\n  include Taggable\nend\nmodule Taggable : User\n  alias label name\nend\n",
        ),
        (
            "module_include_self_typed",
            "module A\n  include B\n  alias label name\n  def name: () -> String\nend\nmodule B : A\nend\n",
        ),
        (
            "extend_selftype",
            "class User\n  extend Taggable\n  def self.name: () -> String\nend\nmodule Taggable : User\n  alias label name\nend\n",
        ),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(&format!("selftype_cycle_{tag}"), &format!("{src}class CK\nend\n"));
        assert!(
            !idx.class_has_method("CK", "zork"),
            "{tag}: control must still witness absence"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1278 review round 1, blocking 2: once an extender is known to
/// build, every alias declared in its extended modules (and what they
/// include) is present on the extender, even when the module alone could not
/// resolve the original.
#[test]
fn rescued_extender_alias_names_stay_present() {
    let cases = [
        (
            "build_new",
            "module ClassMethods\n  alias build new\nend\nclass CA\n  extend ClassMethods\nend\n",
            "CA",
            "build",
        ),
        (
            "alloc_allocate",
            "module ClassMethods\n  alias alloc allocate\nend\nclass CA\n  extend ClassMethods\nend\n",
            "CA",
            "alloc",
        ),
        (
            "instance_method",
            "module G\n  alias im instance_method\nend\nmodule CA\n  extend G\nend\n",
            "CA",
            "im",
        ),
        (
            "superclass_singleton",
            "module G\n  alias lookup find\nend\nclass Base\n  def self.find: (Integer) -> Integer\nend\nclass CA < Base\n  extend G\nend\n",
            "CA",
            "lookup",
        ),
        (
            "earlier_extend",
            "module F\n  def find: (Integer) -> Integer\nend\nmodule G\n  alias lookup find\nend\nclass CA\n  extend F\n  extend G\nend\n",
            "CA",
            "lookup",
        ),
        (
            "nested_include",
            "module F\n  def find: (Integer) -> Integer\nend\nmodule G\n  alias lookup find\nend\nmodule H\n  include F\n  include G\nend\nclass CA\n  extend H\nend\n",
            "CA",
            "lookup",
        ),
        (
            "extend_super_singleton",
            "interface _I\n  def q: () -> Integer\nend\nmodule A : _I\n  alias ya y\nend\nclass P\n  def self.y: () -> Integer\nend\nclass CA < P\n  extend A\nend\n",
            "CA",
            "ya",
        ),
        (
            "namespaced",
            "module N\n  module ClassMethods\n    alias build new\n  end\n  class CA\n    extend ClassMethods\n  end\nend\n",
            "N::CA",
            "build",
        ),
    ];
    for (tag, src, class, method) in cases {
        let (idx, dir) = load(&format!("rescued_extender_present_{tag}"), src);
        assert!(
            idx.class_has_singleton_method(class, method),
            "{tag}: {class}.{method} must be present"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// rigor-rs#1278 review round 1, blocking 3: a class or module whose own
/// singleton definition failed on an alias must not type its singleton
/// returns (the retained tables stay available only for rescued receivers).
#[test]
fn failed_singleton_returns_stay_declined() {
    let (idx, dir) = load(
        "failed_singleton_returns",
        "class CA\n  alias ya nope\n  def self.sfoo: () -> String\n  def self.tup: () -> [String, Integer]\nend\nmodule A\n  alias label title\n  def self.setup: () -> String\nend\nclass CK\n  def self.sfoo: () -> String\nend\n",
    );
    assert_eq!(idx.singleton_method_return("CA", "sfoo"), None);
    assert_eq!(idx.receiver_singleton_method_return("CA", "sfoo"), None);
    assert_eq!(idx.singleton_method_tuple_return("CA", "tup"), None);
    assert_eq!(idx.singleton_method_return("A", "setup"), None);
    assert_eq!(
        idx.singleton_method_return("CK", "sfoo"),
        Some("String"),
        "control still resolves"
    );
    let _ = std::fs::remove_dir_all(&dir);
}


/// rigor-rs#1278 + #1320 merge: a reopened core module can fail on BOTH an
/// unknown alias original and an unresolved member type. Its own facts stay
/// the exact `NoTypeFoundError` (not unclassified), and an includer that
/// supplies the alias original still builds through the soft module.
#[test]
fn alias_failure_and_unresolved_type_module_serves_includer() {
    let (idx, dir) = load(
        "alias_and_unresolved_module",
        "module Enumerable[unchecked out Elem]\n  alias ya inspect\n  def zed: (Missing) -> Missing\nend\n",
    );
    assert!(idx.class_has_method("Enumerable", "zork"), "module instance must decline");
    assert!(idx.class_has_singleton_method("Enumerable", "zork"), "module singleton must decline");
    assert!(
        !idx.class_has_method("Array", "zork"),
        "Array must witness absence through the soft module"
    );
    assert!(idx.class_has_method("Array", "ya"), "Array keeps the rescued alias name");
    let facts = idx.definition_build_facts();
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let f = facts.failures.get("Enumerable").expect("Enumerable failure");
    assert_eq!(f.error_class, "RBS::NoTypeFoundError");
    assert_eq!(f.member, Some("Missing"));
    assert!(!facts.failures.contains_key("Array"), "{facts:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1278 round 2: a singleton alias whose original is an
/// `Object` / `Kernel` instance method (`alias self.say self.puts`) still
/// builds; the singleton surface walk must not stop at the already-visited
/// `Object` in the singleton superclass chain.
#[test]
fn singleton_alias_to_object_kernel_method_still_builds() {
    let (idx, dir) = load(
        "singleton_alias_puts",
        "class CA\n  alias self.say self.puts\n  def self.sfoo: () -> String\nend\n",
    );
    assert!(
        !idx.class_has_singleton_method("CA", "zork"),
        "CA singleton must build and witness absence"
    );
    assert!(idx.class_has_singleton_method("CA", "say"), "alias name present");
    assert_eq!(idx.singleton_method_return("CA", "sfoo"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "singleton_alias_file_dup",
        "class File\n  alias self.copy self.dup\nend\n",
    );
    assert!(!idx.class_has_singleton_method("File", "zork"));
    assert_eq!(idx.singleton_method_return("File", "basename"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "singleton_alias_time_method",
        "class Time\n  alias self.x self.method\nend\n",
    );
    assert!(!idx.class_has_singleton_method("Time", "zork"));
    assert_eq!(idx.singleton_method_return("Time", "now"), Some("Time"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1355: a module whose self-type fails on an alias original fails
/// its own build AND every class that mixes it in, including through prepend,
/// a subclass, a two-step include, and an `extend` (singleton side only). The
/// reviewer's early-return guard missed the includer when the failing module
/// itself declared no alias in its include closure.
#[test]
fn self_type_alias_failure_propagates_to_mixins_and_subclasses() {
    let src = "\
class Uu
  alias a nope
end
module Au : Uu
  def self.y: () -> String
end
class CAu
  include Au
  def self.y: () -> String
  def i: () -> String
end
class CPu
  prepend Au
  def self.y: () -> String
  def i: () -> String
end
class CSu < CAu
  def self.y: () -> String
  def i: () -> String
end
class CEu
  extend Au
  def self.y: () -> String
  def i: () -> String
end
module B2u
  include Au
end
class CB2u
  include B2u
  def self.y: () -> String
  def i: () -> String
end

class Ur
  def real_method: () -> String
  alias a real_method
end
module Ar : Ur
  def self.y: () -> String
end
class CAr
  include Ar
  def self.y: () -> String
  def i: () -> String
end
class Ctl
  def self.y: () -> String
  def i: () -> String
end
";
    let (idx, dir) = load("selftype_alias_propagation", src);
    // The module's own build fails: both sides decline.
    assert!(idx.class_has_method("Au", "zork"));
    assert!(idx.class_has_singleton_method("Au", "zork"));
    // Include / prepend / subclass / two-step include take both sides down.
    for class in ["CAu", "CPu", "CSu", "CB2u"] {
        assert!(
            idx.class_has_method(class, "zork"),
            "{class}: instance side must decline"
        );
        assert!(
            idx.class_has_singleton_method(class, "zork"),
            "{class}: singleton side must decline"
        );
        assert_eq!(idx.method_return(class, "i"), None, "{class}: instance return must decline");
        assert_eq!(
            idx.singleton_method_return(class, "y"),
            None,
            "{class}: singleton return must decline"
        );
    }
    // `extend` folds the failed module into the singleton build only.
    assert!(idx.class_has_singleton_method("CEu", "zork"));
    assert_eq!(idx.singleton_method_return("CEu", "y"), None);
    assert!(!idx.class_has_method("CEu", "zork"));
    assert_eq!(idx.method_return("CEu", "i"), Some("String"));
    // Controls: a resolvable alias keeps the module and includer buildable,
    // and an unrelated class still witnesses absence.
    assert!(!idx.class_has_singleton_method("Ar", "zork"));
    assert_eq!(idx.singleton_method_return("Ar", "y"), Some("String"));
    assert!(!idx.class_has_method("CAr", "zork"));
    assert!(!idx.class_has_singleton_method("CAr", "zork"));
    assert_eq!(idx.method_return("CAr", "i"), Some("String"));
    assert_eq!(idx.singleton_method_return("CAr", "y"), Some("String"));
    assert!(!idx.class_has_method("Ctl", "zork"));
    assert!(!idx.class_has_singleton_method("Ctl", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1355: `module A : U` where `U` declares (or includes a module
/// declaring) an alias of an `Object` method fails A's build, because RBS's
/// `build_instance` pre-imports `U` through `define_instance` without `U`'s
/// superclass surface. A class that includes `A` still builds through `A`'s
/// self-type method table, and a self-type that really provides the original
/// (`Comparable#<`) keeps both buildable.
#[test]
fn self_type_object_method_alias_fails_only_self_typed_module() {
    let src = "\
class U1
  alias a puts
end
module A1 : U1
  def self.y: () -> String
end
class C1
  include A1
  def self.y: () -> String
  def i: () -> String
end

module M2 : Comparable
  alias a puts
end
class U2
  include M2
end
module A2 : U2
  def self.y: () -> String
end
class C2
  include A2
  def self.y: () -> String
  def i: () -> String
end

class U3
  def real_method: () -> String
  alias a real_method
end
module A3 : U3
  def self.y: () -> String
end

module M4 : Comparable
  alias a <
end
class U4
  include M4
end
module A4 : U4
  def self.y: () -> String
end
";
    let (idx, dir) = load("selftype_object_alias", src);
    for module in ["A1", "A2"] {
        assert!(
            idx.class_has_method(module, "zork"),
            "{module}: instance side must decline"
        );
        assert!(
            idx.class_has_singleton_method(module, "zork"),
            "{module}: singleton side must decline"
        );
        assert_eq!(idx.singleton_method_return(module, "y"), None, "{module}");
    }
    // Includers build: `A`'s self-type method table supplies the alias name.
    for class in ["C1", "C2"] {
        assert!(!idx.class_has_method(class, "zork"), "{class}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(class, "zork"),
            "{class}: singleton witnesses"
        );
        assert_eq!(idx.method_return(class, "i"), Some("String"), "{class}");
        assert_eq!(
            idx.singleton_method_return(class, "y"),
            Some("String"),
            "{class}"
        );
    }
    // Controls: resolvable originals (own method and Comparable#<) build.
    for module in ["A3", "A4"] {
        assert!(
            !idx.class_has_singleton_method(module, "zork"),
            "{module}: singleton must witness absence"
        );
        assert_eq!(idx.singleton_method_return(module, "y"), Some("String"), "{module}");
    }
    assert!(!idx.class_has_method("A3", "zork"));
    assert!(!idx.class_has_method("A4", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1347: a singleton-only unresolved `extend` type argument on a
/// reopened core class fails the singleton build of its subclasses too — the
/// superclass singleton link reaches the failed definition — while the
/// instance side keeps answering and witnessing. Control: an unrelated class
/// keeps its singleton surface.
#[test]
fn unresolved_extend_singleton_failure_reaches_subclasses() {
    let (idx, dir) = load(
        "core_reopen_extend_unresolved_sub",
        "module GG[T]\nend\n\
         class String\n  extend GG[Unkn]\nend\n\
         class Sub < String\n  def self.u: () -> Integer\nend\n\
         class Control\n  def self.u: () -> Integer\nend\n",
    );
    assert_eq!(idx.method_return("String", "upcase"), Some("String"));
    assert!(!idx.class_has_method("String", "zork"));
    assert_eq!(idx.singleton_method_return("String", "u"), None);
    assert_eq!(idx.singleton_method_return("Sub", "u"), None);
    assert!(idx.class_has_singleton_method("Sub", "zork"));
    assert!(!idx.class_has_method("Sub", "zork"));
    // Control: a class outside the failed superclass chain keeps its own
    // singleton return and witnesses absence.
    assert_eq!(idx.singleton_method_return("Control", "u"), Some("Integer"));
    assert!(!idx.class_has_singleton_method("Control", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1347: reopening `Class` or `Module` with a missing mixin fails
/// every class object's singleton build (a class object is an instance of
/// `Class`, a module object of `Module`). Class-level returns and absence
/// witnesses decline; a `Class` failure leaves module objects untouched, while
/// a `Module` failure reaches both. Controls keep answering.
#[test]
fn reopened_class_or_module_missing_mixin_fails_class_object_singletons() {
    let (idx, dir) = load(
        "reopen_class_missing_mixin",
        "class Class\n  include NoSuchMod\nend\n\
         class Integer\n  def self.foo: () -> Integer\nend\n",
    );
    assert_eq!(idx.singleton_method_return("Integer", "foo"), None);
    assert_eq!(idx.receiver_singleton_method_return("Integer", "foo"), None);
    assert!(idx.class_has_singleton_method("Integer", "zork"));
    assert!(!idx.class_has_singleton_method("Enumerable", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "reopen_module_missing_mixin",
        "class Module\n  include NoSuchMod\nend\n\
         class Integer\n  def self.foo: () -> Integer\nend\n",
    );
    assert_eq!(idx.singleton_method_return("Integer", "foo"), None);
    assert!(idx.class_has_singleton_method("Integer", "zork"));
    assert!(idx.class_has_singleton_method("Enumerable", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // Control: an intact reopen builds the singleton surface normally.
    let (idx, dir) = load(
        "reopen_class_control",
        "class Class\nend\n\
         class Integer\n  def self.foo: () -> Integer\nend\n",
    );
    assert_eq!(idx.singleton_method_return("Integer", "foo"), Some("Integer"));
    assert!(!idx.class_has_singleton_method("Integer", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1347: the missing-referenced-type stub pass runs before the mixin
/// check, so `include` / `extend` of a namespace prefix that only appears as
/// `Ns::Foo` builds on both engines. A genuinely missing mixin still fails,
/// and a valid include control keeps its rows.
#[test]
fn mixin_namespace_stub_restores_build_coverage() {
    let (idx, dir) = load(
        "mixin_namespace_stub",
        "class Symbol\n  include CoreExt\n  def shout: () -> Integer\nend\n\
         module CoreExt::Sym\nend\n\
         class C\n  include Ns\n  def own: () -> Integer\nend\n\
         class Ns::Foo\nend\n\
         class E\n  extend Ns\n  def self.own: () -> Integer\nend\n\
         class MissingHost\n  include Missing\n  def own: () -> Integer\nend\n",
    );
    assert_eq!(idx.method_return("Symbol", "shout"), Some("Integer"));
    assert!(!idx.class_has_method("Symbol", "zork"));
    assert_eq!(idx.method_return("C", "own"), Some("Integer"));
    assert!(!idx.class_has_method("C", "zork"));
    assert_eq!(idx.singleton_method_return("E", "own"), Some("Integer"));
    assert!(!idx.class_has_singleton_method("E", "zork"));
    // Control: an undeclared mixin still fails the class's build.
    assert_eq!(idx.method_return("MissingHost", "own"), None);
    assert!(idx.class_has_method("MissingHost", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1363: a failed NESTED same-leaf twin (`Foo::Class`,
/// `Foo::Module`, `Foo::Object`, `Foo::Kernel`) merges into the short-name
/// map, but must not fail the TOP-LEVEL `Class`/`Module` singleton base.
/// The real top-level failure still declines.
#[test]
fn failed_nested_twins_do_not_fail_top_level_singleton_base() {
    let cases = [
        (
            "nested_class",
            "module Foo\n  class Class\n    include Missing\n  end\nend\n",
        ),
        (
            "nested_module",
            "module Foo\n  module Module\n    include Missing\n  end\nend\n",
        ),
        (
            "nested_object_kernel",
            "module Foo\n  class Object\n    include Missing\n  end\n  module Kernel\n    include Missing\n  end\nend\n",
        ),
    ];
    for (tag, src) in cases {
        let (idx, dir) = load(tag, src);
        assert!(!idx.singleton_receiver_failed("Integer"), "{tag}: class object");
        assert!(!idx.singleton_receiver_failed("Enumerable"), "{tag}: module object");
        assert!(
            !idx.class_has_singleton_method("Integer", "zork"),
            "{tag}: Integer must still witness absence"
        );
        assert!(
            !idx.class_has_singleton_method("Enumerable", "zork"),
            "{tag}: Enumerable must still witness absence"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Control: a real top-level Class failure fails class objects but leaves
    // module objects on Module's own base.
    let (idx, dir) = load("top_class_failed", "class Class\n  include Missing\nend\n");
    assert!(idx.singleton_receiver_failed("Integer"));
    assert!(!idx.singleton_receiver_failed("Enumerable"));
    assert!(idx.class_has_singleton_method("Integer", "zork"));
    assert!(!idx.class_has_singleton_method("Enumerable", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // Control: a real top-level Module failure reaches both.
    let (idx, dir) = load("top_module_failed", "class Module\n  include Missing\nend\n");
    assert!(idx.singleton_receiver_failed("Integer"));
    assert!(idx.singleton_receiver_failed("Enumerable"));
    assert!(idx.class_has_singleton_method("Integer", "zork"));
    assert!(idx.class_has_singleton_method("Enumerable", "zork"));
    let _ = std::fs::remove_dir_all(&dir);

    // Control: an intact environment still witnesses absence.
    let (idx, dir) = load("top_singleton_control", "module Foo\nend\n");
    assert!(!idx.singleton_receiver_failed("Integer"));
    assert!(!idx.class_has_singleton_method("Integer", "zork"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1375 N3: the implicit `Object` self-type is pre-imported through
/// RBS's `define_instance` (Object's own members and includes, without
/// `BasicObject`). A module with no written self-type still builds its own
/// aliases against `build_instance(Object)`, so `alias a __id__` on the module
/// itself builds; only a self-type chain whose `build_instance` surface lacks
/// `BasicObject` fails (`module A : M; alias a instance_exec`), as does
/// reopening `Object` with an alias that needs `BasicObject` (every implicit
/// `Object` module fails its own build, while classes including it build).
#[test]
fn implicit_object_self_type_alias_failure_follows_define_instance() {
    let src = "\
module M
end
module AExec : M
  alias a instance_exec
  def self.y: () -> String
end
module APuts : M
  alias a puts
  def self.y: () -> String
end
module AToS : M
  alias a to_s
  def self.y: () -> String
end
module AId : M
  alias a __id__
  def self.y: () -> String
end
module ImplicitId
  alias a __id__
  def self.y: () -> String
end
module ImplicitPuts
  alias a puts
  def self.y: () -> String
end
module ExplicitObject : Object
  alias a __id__
  def self.y: () -> String
end
";
    let (idx, dir) = load("implicit_object_self_type", src);
    for failed in ["AExec", "AId"] {
        assert!(idx.class_has_method(failed, "zork"), "{failed}: instance must decline");
        assert!(
            idx.class_has_singleton_method(failed, "zork"),
            "{failed}: singleton must decline"
        );
        assert_eq!(idx.singleton_method_return(failed, "y"), None, "{failed}");
    }
    // Controls: `puts` (Kernel) and `to_s` (Object) are on Object's
    // define_instance surface; a module's OWN alias resolves through the full
    // `build_instance(Object)` self-type methods, BasicObject included.
    for built in ["APuts", "AToS", "ImplicitId", "ImplicitPuts", "ExplicitObject"] {
        assert!(!idx.class_has_method(built, "zork"), "{built}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(built, "zork"),
            "{built}: singleton witnesses"
        );
        assert_eq!(
            idx.singleton_method_return(built, "y"),
            Some("String"),
            "{built}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);

    // N3 form 2: reopening Object with a BasicObject alias fails the implicit
    // Object self-type pre-import of every module, but classes that include
    // or extend such a module keep building.
    let (idx, dir) = load(
        "implicit_object_reopened_alias",
        "class Object\n  alias my_id __id__\nend\n\
         module A\n  def self.y: () -> String\nend\n\
         class C\n  include A\n  def self.y: () -> String\n  def i: () -> String\nend\n\
         class CE\n  extend A\n  def self.y: () -> String\n  def i: () -> String\nend\n\
         class Plain\n  def self.y: () -> String\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("A", "zork"));
    assert!(idx.class_has_singleton_method("A", "zork"));
    for built in ["C", "CE", "Plain"] {
        assert!(!idx.class_has_method(built, "zork"), "{built}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(built, "zork"),
            "{built}: singleton witnesses"
        );
        assert_eq!(idx.method_return(built, "i"), Some("String"), "{built}");
        assert_eq!(idx.singleton_method_return(built, "y"), Some("String"), "{built}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1375 N4/N5: a self-type class is pre-imported through
/// `define_instance` without its superclass. Its own aliases and
/// overloading-only instance methods therefore must resolve inside its
/// `define_instance` surface; `Integer`, `Float` and `Enumerator::Lazy` fail
/// that way (derived from their bundled RBS), while `String`, `Array`,
/// `Comparable` and `Hash` build. An overload-only method in the self-type
/// class (`U < BB`) builds `U` and fails only modules self-typed on it.
#[test]
fn core_self_type_aliases_and_overloads_fail_only_self_typed_module() {
    let src = "\
module AInt : Integer
  def self.y: () -> String
end
module AFloat : Float
  def self.y: () -> String
end
module ALazy : Enumerator::Lazy[Integer, void]
  def self.y: () -> String
end
module AString : String
  def self.y: () -> String
end
module AArray : Array[Integer]
  def self.y: () -> String
end
module AComparable : Comparable
  def self.y: () -> String
end
module AHash : Hash[Symbol, Integer]
  def self.y: () -> String
end
class BB
  def foo: () -> String
end
class U < BB
  def foo: (Integer) -> String | ...
end
module AOver : U
  def self.y: () -> String
end
module BOver : U
  def self.y: () -> String
end
class C
  include AOver
  def self.y: () -> String
  def i: () -> String
end
class CE
  extend AOver
  def self.y: () -> String
  def i: () -> String
end
";
    let (idx, dir) = load("core_self_type_preimport", src);
    for failed in ["AInt", "AFloat", "ALazy", "AOver", "BOver"] {
        assert!(idx.class_has_method(failed, "zork"), "{failed}: instance must decline");
        assert!(
            idx.class_has_singleton_method(failed, "zork"),
            "{failed}: singleton must decline"
        );
        assert_eq!(idx.singleton_method_return(failed, "y"), None, "{failed}");
    }
    for built in ["AString", "AArray", "AComparable", "AHash"] {
        assert!(!idx.class_has_method(built, "zork"), "{built}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(built, "zork"),
            "{built}: singleton witnesses"
        );
        assert_eq!(
            idx.singleton_method_return(built, "y"),
            Some("String"),
            "{built}"
        );
    }
    // U itself builds through its BB superclass; the includer / extender of
    // the failing self-typed module build too.
    for built in ["U", "BB", "C", "CE"] {
        assert!(!idx.class_has_method(built, "zork"), "{built}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(built, "zork"),
            "{built}: singleton witnesses"
        );
    }
    assert_eq!(idx.method_return("C", "i"), Some("String"));
    assert_eq!(idx.singleton_method_return("CE", "y"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1375 N6: a self-type or include written through a class/module
/// alias resolves to the alias TARGET (not its leaf), so failures propagate to
/// the module, its include/prepend/subclass/two-step-includer and the
/// `extend`er's singleton side. Two aliases sharing the leaf `U2` resolve by
/// their own namespaces. Valid aliases keep building.
#[test]
fn self_type_alias_names_propagate_through_class_and_module_aliases() {
    let src = "\
class U
  alias a nope
end
class U2 = U
module A : U2
  def self.y: () -> String
end
class C
  include A
  def self.y: () -> String
  def i: () -> String
end
class CP
  prepend A
  def self.y: () -> String
  def i: () -> String
end
class CS < C
  def self.y: () -> String
  def i: () -> String
end
class CE
  extend A
  def self.y: () -> String
  def i: () -> String
end
module B0 : U
end
module B = B0
class D
  include B
  def self.y: () -> String
  def i: () -> String
end
class DP
  prepend B
  def self.y: () -> String
  def i: () -> String
end
class DS < D
  def self.y: () -> String
  def i: () -> String
end
class DE
  extend B
  def self.y: () -> String
  def i: () -> String
end
module B2
  include B
end
class DB2
  include B2
  def self.y: () -> String
  def i: () -> String
end
class Good
  def m: () -> String
end
class GoodAlias = Good
module AGood : GoodAlias
  def self.y: () -> String
end
module BGood
  def m: () -> String
end
module BGoodAlias = BGood
class CGood
  include BGoodAlias
  def self.y: () -> String
  def i: () -> String
end
module N1
  class Good2
    def m: () -> String
  end
  class U2 = Good2
end
module N2
  class U3
    alias a nope
  end
  class U2 = U3
end
module AN1 : N1::U2
  def self.y: () -> String
end
module AN2 : N2::U2
  def self.y: () -> String
end
";
    let (idx, dir) = load("self_type_alias_names", src);
    for failed in ["A", "B0", "B2", "C", "CP", "CS", "D", "DP", "DS", "DB2", "AN2"] {
        assert!(idx.class_has_method(failed, "zork"), "{failed}: instance must decline");
        assert!(
            idx.class_has_singleton_method(failed, "zork"),
            "{failed}: singleton must decline"
        );
    }
    // `extend` takes only the singleton side down; the class instance builds.
    for (class, extendee) in [("CE", "A"), ("DE", "B")] {
        assert!(!idx.class_has_method(class, "zork"), "{class} (extends {extendee}) instance witnesses");
        assert!(idx.class_has_singleton_method(class, "zork"), "{class}: singleton must decline");
        assert_eq!(idx.method_return(class, "i"), Some("String"), "{class}");
        assert_eq!(idx.singleton_method_return(class, "y"), None, "{class}");
    }
    // Valid class/module aliases keep their returns (their absence witness on
    // the alias receiver is the pre-existing #1374 N8 coverage gap).
    assert_eq!(idx.method_return("CGood", "i"), Some("String"));
    assert_eq!(idx.singleton_method_return("CGood", "y"), Some("String"));
    assert_eq!(idx.singleton_method_return("AGood", "y"), Some("String"));
    assert_eq!(idx.singleton_method_return("AN1", "y"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1375 N7: an unknown interface among a module's self-types fails
/// the module (`NoSelfTypeFoundError`), its includers/prependers/subclasses
/// and the `extend`er's singleton side. A known interface control and an
/// unrelated class still build; a module whose other self-type's alias fails
/// in the pre-import also fails, while its includer builds.
#[test]
fn unknown_interface_among_self_types_fails_module_and_includers() {
    let src = "\
class U
  alias a puts
end
module A : U, _Nope
  def self.y: () -> String
end
class C
  include A
  def self.y: () -> String
  def i: () -> String
end
class CE
  extend A
  def self.y: () -> String
  def i: () -> String
end
interface _Known
  def q: () -> String
end
module A2 : U, _Known
  def self.y: () -> String
end
class C2
  include A2
  def self.y: () -> String
  def i: () -> String
end
module A3 : _Known
  def self.y: () -> String
end
class Ctl
  def self.y: () -> String
  def i: () -> String
end
";
    let (idx, dir) = load("unknown_self_type_interface", src);
    for failed in ["A", "C", "A2"] {
        assert!(idx.class_has_method(failed, "zork"), "{failed}: instance must decline");
        assert!(
            idx.class_has_singleton_method(failed, "zork"),
            "{failed}: singleton must decline"
        );
        assert_eq!(idx.singleton_method_return(failed, "y"), None, "{failed}");
    }
    // CE extends A: only the singleton side fails.
    assert!(!idx.class_has_method("CE", "zork"));
    assert!(idx.class_has_singleton_method("CE", "zork"));
    assert_eq!(idx.method_return("CE", "i"), Some("String"));
    assert_eq!(idx.singleton_method_return("CE", "y"), None);
    // C2 includes A2: A2's pre-import failure is not inherited by an includer.
    for built in ["C2", "A3", "Ctl"] {
        assert!(!idx.class_has_method(built, "zork"), "{built}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(built, "zork"),
            "{built}: singleton witnesses"
        );
        assert_eq!(idx.singleton_method_return(built, "y"), Some("String"), "{built}");
    }
    assert_eq!(idx.method_return("C2", "i"), Some("String"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1375 must-still-fire controls from the #1370 body: a resolvable
/// alias on the self-type class, a self-type-provided original (`Comparable#<`)
/// and an unrelated class all keep witnessing absence on both sides.
#[test]
fn self_type_preimport_controls_still_fire() {
    let src = "\
class U
  def real_method: () -> String
  alias a real_method
end
module A : U
  def self.y: () -> String
end
class CA
  include A
  def self.y: () -> String
  def i: () -> String
end
module M5 : Comparable
  alias a <
end
class U5
  include M5
end
module A5 : U5
  def self.y: () -> String
end
class CA5
  include A5
  def self.y: () -> String
  def i: () -> String
end
class Ctl
  def self.y: () -> String
  def i: () -> String
end
";
    let (idx, dir) = load("self_type_preimport_controls", src);
    for (q, m) in [
        ("A", "y"),
        ("A5", "y"),
        ("CA", "y"),
        ("CA", "i"),
        ("CA5", "y"),
        ("CA5", "i"),
        ("Ctl", "y"),
        ("Ctl", "i"),
    ] {
        let present = if m == "y" {
            idx.singleton_method_return(q, m) == Some("String")
        } else {
            idx.method_return(q, m) == Some("String")
        };
        assert!(present, "{q}.{m} must resolve");
    }
    for q in ["A", "A5", "CA", "CA5", "Ctl"] {
        assert!(!idx.class_has_method(q, "zork"), "{q}: instance witnesses");
        assert!(
            !idx.class_has_singleton_method(q, "zork"),
            "{q}: singleton witnesses"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1402: RBS resolves an interface alias against the class/module
/// being built, so a class including `_Named` (`alias describe inspect`) builds
/// when the original is inherited (superclass or an earlier included module),
/// and its own methods keep answering. Subclasses inherit the build. The
/// reverse direction — an interface whose alias original lives in an included
/// interface — fails the including class/module in `all_interfaces` order
/// (`UnknownMethodAliasError` on the class), while a module self-type
/// (`module MS : _I`, `define_interface`) still builds. Broken aliases still
/// stand down the mixin as before, with the exact warning tuple.
#[test]
fn interface_alias_in_class_build_resolves_against_receiver() {
    let named = "interface _Named\n  def label: () -> String\n  alias describe inspect\nend\n\
                 class User\n  include _Named\n  def i: () -> String\nend\n\
                 class Admin < User\nend\n";
    let (idx, dir) = load("iface_alias_named", named);
    for q in ["User", "Admin"] {
        assert_eq!(idx.method_return(q, "i"), Some("String"), "{q}");
        assert_eq!(idx.method_arity(q, "i"), Some((0, Some(0))), "{q}");
    }
    assert!(
        idx.definition_build_facts().failures.is_empty(),
        "{:?}",
        idx.definition_build_facts()
    );
    let _ = std::fs::remove_dir_all(&dir);

    let cases = [
        (
            "superclass",
            "interface _Named\n  alias describe label\nend\n\
             class Base\n  def label: () -> String\nend\n\
             class User < Base\n  include _Named\n  def i: () -> String\nend\n",
            "User",
        ),
        (
            "earlier_module",
            "module M\n  def label: () -> String\nend\n\
             interface _Named\n  alias describe label\nend\n\
             class User\n  include M\n  include _Named\n  def i: () -> String\nend\n",
            "User",
        ),
        (
            "two_interfaces",
            "interface _A\n  def m0: () -> String\nend\n\
             interface _B\n  alias m3 m0\nend\n\
             class C\n  include _A\n  include _B\n  def i: () -> String\nend\n",
            "C",
        ),
    ];
    for (tag, src, q) in cases {
        let (idx, dir) = load(&format!("iface_alias_buildable_{tag}"), src);
        assert_eq!(idx.method_return(q, "i"), Some("String"), "{tag}: {q} builds");
        assert_eq!(idx.method_arity(q, "i"), Some((0, Some(0))), "{tag}: {q}");
        assert!(
            idx.definition_build_facts().failures.is_empty(),
            "{tag}: {:?}",
            idx.definition_build_facts()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    let included = "interface _J\n  def m0: () -> String\nend\n\
                    interface _I\n  include _J\n  alias m3 m0\nend\n\
                    class C\n  include _I\n  def i: () -> String\nend\n";
    let (idx, dir) = load("iface_alias_included_class", included);
    assert!(idx.class_has_method("C", "zork"), "C instance must decline");
    assert!(idx.class_has_singleton_method("C", "zork"), "C singleton must decline");
    let facts = idx.definition_build_facts();
    let c = facts.failures.get("C").expect("C exact failure");
    assert_eq!(c.error_class, "RBS::UnknownMethodAliasError");
    assert_eq!(c.member, Some("::C"));
    assert_eq!(c.files.len(), 1);
    assert!(c.files[0].ends_with("/s.rbs"), "{:?}", c.files);
    assert!(facts.unclassified.is_empty(), "{facts:?}");
    let _ = std::fs::remove_dir_all(&dir);

    // Control: a module self-type (`define_interface`) imports `_J` before
    // `_I`'s own methods, so it builds on the reference.
    let (idx, dir) = load(
        "iface_alias_included_selftype",
        "interface _J\n  def m0: () -> String\nend\n\
         interface _I\n  include _J\n  alias m3 m0\nend\n\
         module MS : _I\n  def i: () -> String\nend\n",
    );
    assert_eq!(idx.method_return("MS", "i"), Some("String"));
    assert!(
        idx.definition_build_facts().failures.is_empty(),
        "{:?}",
        idx.definition_build_facts()
    );
    let _ = std::fs::remove_dir_all(&dir);

    // A module `include` follows the class path (`all_interfaces` order), so
    // it fails like `class C include _I`.
    let (idx, dir) = load(
        "iface_alias_included_module",
        "interface _J\n  def m0: () -> String\nend\n\
         interface _I\n  include _J\n  alias m3 m0\nend\n\
         module MI\n  include _I\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("MI", "zork"), "MI must decline");
    let mi = idx.definition_build_facts().failures.get("MI").expect("MI failure");
    assert_eq!(mi.error_class, "RBS::UnknownMethodAliasError");
    assert_eq!(mi.member, Some("::MI"));
    let _ = std::fs::remove_dir_all(&dir);

    // Nested include: `_J`'s own alias runs before `_K`'s own methods on a
    // class/mixin, and also inside `module MS : _I`'s `define_interface`.
    for (tag, src, q, member) in [
        (
            "nested_class",
            "interface _K\n  def m0: () -> String\nend\n\
             interface _J\n  include _K\n  alias m3 m0\nend\n\
             interface _I\n  include _J\nend\n\
             class C\n  include _I\n  def i: () -> String\nend\n",
            "C",
            "::C",
        ),
        (
            "nested_selftype",
            "interface _K\n  def m0: () -> String\nend\n\
             interface _J\n  include _K\n  alias m3 m0\nend\n\
             interface _I\n  include _J\nend\n\
             module MS : _I\n  def i: () -> String\nend\n",
            "MS",
            "::MS",
        ),
    ] {
        let (idx, dir) = load(&format!("iface_alias_{tag}"), src);
        assert!(idx.class_has_method(q, "zork"), "{tag}: {q} must decline");
        let f = idx
            .definition_build_facts()
            .failures
            .get(q)
            .unwrap_or_else(|| panic!("{tag}: {q} exact failure"));
        assert_eq!(f.error_class, "RBS::UnknownMethodAliasError", "{tag}");
        assert_eq!(f.member, Some(member), "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // `define_instance` also builds the module's `self_type_methods` via
    // standalone `build_interface`, so an alias supplied only by an earlier
    // self-type still fails the module — on the interface's own definition.
    let (idx, dir) = load(
        "iface_alias_selftype_earlier_base",
        "interface _I\n  alias m3 m0\nend\n\
         class K\n  def m0: () -> String\nend\n\
         module MS : K, _I\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("MS", "zork"), "MS must decline");
    let ms = idx
        .definition_build_facts()
        .failures
        .get("MS")
        .expect("MS exact failure");
    assert_eq!(ms.error_class, "RBS::UnknownMethodAliasError");
    assert_eq!(ms.member, Some("::_I"));
    assert_eq!(ms.files.len(), 1);
    assert!(ms.files[0].ends_with("/s.rbs"));
    let _ = std::fs::remove_dir_all(&dir);

    // Must-still-fire controls: a genuinely broken alias still stands down
    // the including/extending class with the exact reference warning tuple.
    let (idx, dir) = load(
        "iface_alias_broken_include",
        "interface _Bad\n  def label: () -> String\n  alias describe nope\nend\n\
         class B\n  include _Bad\n  def i: () -> String\nend\n",
    );
    assert!(idx.class_has_method("B", "zork"));
    assert!(idx.class_has_singleton_method("B", "zork"));
    let b = idx.definition_build_facts().failures.get("B").expect("B failure");
    assert_eq!(b.error_class, "RBS::UnknownMethodAliasError");
    assert_eq!(b.member, Some("::B"));
    assert_eq!(b.files.len(), 1);
    assert!(b.files[0].ends_with("/s.rbs"));
    let _ = std::fs::remove_dir_all(&dir);

    let (idx, dir) = load(
        "iface_alias_broken_extend",
        "interface _Bad\n  def label: () -> String\n  alias describe nope\nend\n\
         class E\n  extend _Bad\n  def self.y: () -> String\n  def i: () -> String\nend\n",
    );
    assert_eq!(idx.method_return("E", "i"), Some("String"));
    assert!(idx.class_has_singleton_method("E", "zork"), "E singleton declines");
    let e = idx.definition_build_facts().failures.get("E").expect("E failure");
    assert_eq!(e.error_class, "RBS::UnknownMethodAliasError");
    assert_eq!(e.member, Some("::E"));
    assert_eq!(e.files.len(), 1);
    assert!(e.files[0].ends_with("/s.rbs"));
    let _ = std::fs::remove_dir_all(&dir);
}
