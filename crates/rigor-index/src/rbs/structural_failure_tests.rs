use super::*;

/// rigor-rs#1105: load a project `sig/` holding one file.
fn load(tag: &str, src: &str) -> (CoreData, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rigor_structural_failure_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("s.rbs"), src).unwrap();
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
