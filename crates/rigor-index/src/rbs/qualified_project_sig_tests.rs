use super::*;

/// ADR-0042 Slice 4: a NESTED project-sig class is tracked by its QUALIFIED
/// name, so `Outer::Inner.new.spni` witnesses through the qualified path.
#[test]
fn qualified_nested_project_sig_provenance_and_witness() {
    let dir = std::env::temp_dir().join("rigor_qual_projsig_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        "module Outer\n  class Inner\n    def spin: () -> Integer\n  end\nend\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // Introduced-by-sig, tracked qualified.
    assert!(idx.is_qualified_project_sig_class("Outer::Inner"));
    assert!(idx.knows_qualified_class("Outer::Inner"));
    // Instance witness over the isolated qualified surface: valid present,
    // typo absent.
    assert!(idx.qualified_class_has_method("Outer::Inner", "spin"));
    assert!(!idx.qualified_class_has_method("Outer::Inner", "spni"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// upstream #2438 — `memberless_project_class?`: a project-sig decl with no
/// surface member (method, attribute, alias or mixin) is member-less; one
/// with a member is not; and a bundled name reopened member-less in `sig/`
/// is NOT project-authored, so it is not member-less either.
#[test]
fn memberless_project_class_tracks_surface_and_authorship() {
    let dir = std::env::temp_dir().join("rigor_memberless_sig_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("m.rbs"),
        "class Empty::Deep\nend\n\
         class My::Sub < Resolv::DNS::Resource::IN::A\nend\n\
         module Mixin::Thing\nend\n\
         class Full::Klass\n  def inst: () -> Integer\nend\n\
         class SelfMeth::Klass\n  def self.q: () -> Integer\nend\n\
         class String\nend\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // Member-less project decls: classes AND modules, nested and nested
    // with a written superclass.
    assert!(idx.memberless_project_class("Empty::Deep"));
    assert!(idx.memberless_project_class("My::Sub"));
    assert!(idx.memberless_project_class("Mixin::Thing"));
    // Membered decls are never member-less.
    assert!(!idx.memberless_project_class("Full::Klass"));
    assert!(!idx.memberless_project_class("SelfMeth::Klass"));
    // A bundled class reopened member-less in sig/ is not project-authored.
    assert!(!idx.memberless_project_class("String"));
    // Unknown / bundled-only names are not member-less either.
    assert!(!idx.memberless_project_class("No::Such"));
    assert!(!idx.memberless_project_class("Resolv::DNS"));
    // `memberless_project_superclass`: the member-less decl's own written
    // superclass resolved to its qualified key; nil when the decl wrote
    // none or isn't member-less.
    if idx.knows_qualified_class("Resolv::DNS::Resource::IN::A") {
        assert_eq!(
            idx.memberless_project_superclass("My::Sub"),
            Some("Resolv::DNS::Resource::IN::A")
        );
    }
    assert_eq!(idx.memberless_project_superclass("Empty::Deep"), None);
    assert_eq!(idx.memberless_project_superclass("Full::Klass"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1312: an RBS intersection reads its first member carrying static
/// evidence — `bool` is evidence with unknown truthiness, not an untyped
/// member to skip for a later truthy class.
#[test]
fn bool_intersection_return_truthiness_1312() {
    let dir = std::env::temp_dir().join("rigor_bool_intersection_1312_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        "class Foo\n  def m: () -> (bool & Integer)\n  def m_rev: () -> (Integer & bool)\n  def tim: () -> Time\nend\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    if !idx.knows_class("Foo") {
        let _ = std::fs::remove_dir_all(&dir);
        return; // stub fallback.
    }
    assert_eq!(
        idx.concrete_instance_return_for_call("Foo", "m", Some(0), false, None),
        None,
        "bool & Integer keeps unknown truthiness"
    );
    assert_eq!(
        idx.concrete_instance_return_for_call("Foo", "m_rev", Some(0), false, None),
        Some(RbsConcreteReturn::Truthy),
        "Integer & bool reads truthy from Integer"
    );
    assert_eq!(
        idx.concrete_instance_return_for_call("Foo", "tim", Some(0), false, None),
        Some(RbsConcreteReturn::Class("Time")),
        "plain class return stays a class"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1343: the evidence and truthiness walks are one translator-shaped
/// walk. `top` absorbs a union (unlike `untyped`), an intersection picks its
/// first member that is neither `Top` nor `Dynamic`, and an alias RHS keeps
/// its intersection members instead of collapsing to verbatim `Other` text.
#[test]
fn intersection_evidence_walk_1343() {
    let dir = std::env::temp_dir().join("rigor_intersection_evidence_1343_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        "class Nd\nend\n\
         interface _N\nend\n\
         interface _Foo\nend\n\
         type b = top | Integer\n\
         type nd = Nd & _N\n\
         type zz = Integer & bool\n\
         type zz2 = (Integer & _Foo) | String\n\
         class Foo\n\
           def m_top_int: () -> ((top | Integer) & String)\n\
           def m_top_bool: () -> ((top | bool) & Integer)\n\
           def m_top_nil: () -> ((top | nil) & Integer)\n\
           def m_alias_b: () -> (b & Integer)\n\
           def m_alias_nd: () -> (nd & Comparable)\n\
           def m_alias_zz: () -> (zz & String)\n\
           def m_top: () -> (top & Integer)\n\
           def m_untyped: () -> (untyped & Integer)\n\
           def m_alias_zz2: () -> (zz2 & String)\n\
           def m_untyped_q: () -> (untyped? & String)\n\
           def m_iface_q: () -> (_Foo? & String)\n\
           def m_bot: () -> (bot & Integer)\n\
           def m_bool_int: () -> (bool & Integer)\n\
           def m_plain_union_top: () -> (top | Integer)\n\
           def m_plain_bool: () -> bool\n\
           def m_plain_opt: () -> Integer?\n\
         end\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    if !idx.knows_class("Foo") {
        let _ = std::fs::remove_dir_all(&dir);
        return; // stub fallback.
    }
    for method in [
        "m_top_int",
        "m_top_bool",
        "m_top_nil",
        "m_alias_b",
        "m_alias_nd",
        "m_alias_zz",
        "m_top",
        "m_untyped",
        "m_alias_zz2",
    ] {
        assert_eq!(
            idx.concrete_instance_return_for_call("Foo", method, Some(0), false, None),
            Some(RbsConcreteReturn::Truthy),
            "{method} must read truthy"
        );
    }
    for method in [
        "m_untyped_q",
        "m_iface_q",
        "m_bot",
        "m_bool_int",
        "m_plain_union_top",
        "m_plain_opt",
    ] {
        assert_eq!(
            idx.concrete_instance_return_for_call("Foo", method, Some(0), false, None),
            None,
            "{method} must keep unknown truthiness"
        );
    }
    assert_eq!(
        idx.concrete_instance_return_for_call("Foo", "m_plain_bool", Some(0), false, None),
        Some(RbsConcreteReturn::Bool),
        "a plain bool return keeps its exact Bool carrier"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1273 — the qualified overload lookup walks the ancestor chain in
/// Ruby MRO order, so `Enumerable`'s `alias select find_all` (earlier in the
/// chain) wins over `Kernel#select` (later, with a required positional).
#[test]
fn qualified_overload_lookup_walks_mro_order() {
    let dir = std::env::temp_dir().join("rigor_qual_overload_mro_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        "module N\n  class R\n    include Enumerable[Integer]\n    def each: () { (Integer) -> void } -> void\n  end\nend\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    if !idx.knows_qualified_class("N::R") {
        let _ = std::fs::remove_dir_all(&dir);
        return; // stub fallback.
    }
    let ov = idx
        .qualified_method_overloads("N::R", "select")
        .expect("N::R#select resolves through Enumerable");
    assert!(
        ov.iter().all(|o| o.required_positionals.is_empty()),
        "MRO must reach Enumerable's alias find_all, not Kernel#select: {ov:?}"
    );
    assert!(ov.iter().any(|o| o.block_required));
    let _ = std::fs::remove_dir_all(&dir);
}
