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

/// rigor-rs#1352: the reference's `OverloadSelector` picks the FIRST overload
/// matching the call shape in its strict pass (receiver-affinity reordered),
/// not every same-arity overload. When overloads disagree on truthiness the
/// first selected overload's truthiness answers, matching the oracle.
#[test]
fn overload_truthiness_selection_1352() {
    let dir = std::env::temp_dir().join("rigor_overload_truthiness_1352_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        "type str = String\n\
         class Foo\n\
           def r_bool: () -> Integer | () -> bool\n\
           def r_opt: () -> Integer | () -> Integer?\n\
           def r_untyped: () -> Integer | () -> (untyped? & String)\n\
           def r_false: () -> Integer | () -> false\n\
           def r_nil: () -> Integer | () -> nil\n\
           def r_bool_rev: () -> bool | () -> Integer\n\
           def r_opt_rev: () -> Integer? | () -> Integer\n\
           def r_untyped_rev: () -> (untyped? & String) | () -> Integer\n\
           def m_int_bool: (Integer) -> Integer | (Integer) -> bool\n\
           def m_bool_int: (Integer) -> bool | (Integer) -> Integer\n\
           def m_alias_strict: (str) -> nil | (String) -> Integer\n\
           def m_untyped_strict: (untyped) -> nil | (String) -> Integer\n\
           def m_union_arg: (Integer | String) -> Integer | (String) -> nil\n\
           def m_nil: (nil) -> nil | (String) -> Integer\n\
           def m_opt: (Integer?) -> nil | (String) -> Integer\n\
           def m_sym: (:a) -> nil | (:b) -> Integer\n\
           def m_obj: (Integer) -> Integer | (Object) -> nil\n\
           def m_untyped: (untyped) -> nil | (int) -> Integer\n\
           def m_rest: (*String) -> nil | (*Integer) -> Integer\n\
           def m_one: (1) -> nil | (String) -> Integer\n\
           def m_bool: (bool) -> nil | (String) -> Integer\n\
           def m_tuple: ([Integer]) -> nil | (String) -> Integer\n\
           def m_self: (self) -> nil | (String) -> Integer\n\
           def m_optblk: () -> Integer | () ?{ () -> void } -> bool\n\
           def m_optblk_rev: () -> nil | () ?{ () -> void } -> Integer\n\
         end\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    if !idx.knows_class("Foo") {
        let _ = std::fs::remove_dir_all(&dir);
        return; // stub fallback.
    }
    let empty: [&str; 0] = [];
    for method in ["r_bool", "r_opt", "r_untyped", "r_false", "r_nil"] {
        assert_eq!(
            idx.concrete_instance_return_for_call("Foo", method, Some(0), false, Some(&empty)),
            Some(RbsConcreteReturn::Truthy),
            "{method} reads its first overload's truthiness"
        );
    }
    for method in ["r_bool_rev", "r_opt_rev", "r_untyped_rev"] {
        assert_eq!(
            idx.concrete_instance_return_for_call("Foo", method, Some(0), false, Some(&empty)),
            None,
            "{method} keeps the first overload's unknown truthiness"
        );
    }
    assert_eq!(
        idx.concrete_instance_return_for_call(
            "Foo", "m_int_bool", Some(1), false, Some(&["Integer"])
        ),
        Some(RbsConcreteReturn::Truthy),
        "first strict same-param overload wins"
    );
    assert_eq!(
        idx.concrete_instance_return_for_call(
            "Foo", "m_bool_int", Some(1), false, Some(&["Integer"])
        ),
        None,
        "reversed first bool stays unknown"
    );
    for (method, arg) in [
        ("m_alias_strict", "String"),
        ("m_untyped_strict", "String"),
        ("m_union_arg", "String"),
        ("m_nil", "String"),
        ("m_opt", "String"),
        ("m_bool", "String"),
        ("m_tuple", "String"),
    ] {
        assert_eq!(
            idx.concrete_instance_return_for_call(
                "Foo", method, Some(1), false, Some(&[arg])
            ),
            Some(RbsConcreteReturn::Truthy),
            "{method} picks the proven strict overload"
        );
    }
    // Undecidable param shapes, engaged rest params, and a declared-order vs
    // receiver-affinity disagreement must not pick a single overload (1352
    // review): all matches stay live and the caller requires agreement.
    for (method, arg) in [
        ("m_sym", "Symbol"),
        ("m_obj", "Integer"),
        ("m_untyped", "Integer"),
        ("m_rest", "Integer"),
        ("m_one", "String"),
        ("m_self", "String"),
    ] {
        assert_eq!(
            idx.concrete_instance_return_for_call(
                "Foo", method, Some(1), false, Some(&[arg])
            ),
            None,
            "{method} stays unproven and requires agreement"
        );
    }
    assert_eq!(
        idx.concrete_instance_return_for_call("Foo", "m_optblk", Some(0), true, Some(&empty)),
        None,
        "optional-block overload is selected and its bool stays unknown"
    );
    assert_eq!(
        idx.concrete_instance_return_for_call(
            "Foo", "m_optblk_rev", Some(0), true, Some(&empty)
        ),
        Some(RbsConcreteReturn::Truthy),
        "optional-block overload is selected and reads truthy"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1351: a generic intersection return substitutes the receiver's
/// type argument (`Box[top]` / `Box[nil]` / `Box[bot]` / `Box[Integer]`) and a
/// method type parameter from the argument class (`[X] (X)`), and a top-level
/// union reaching an alias resolves the alias's exact carrier.
#[test]
fn rbs_intersection_alias_and_generic_arg_1351() {
    let dir = std::env::temp_dir().join("rigor_intersection_generic_1351_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        "type ali = Integer\n\
         type alo = top | Integer\n\
         class Nd\nend\n\
         class Box[T]\n\
           def v1: () -> (T? & String)\n\
         end\n\
         class G\n\
           def m: [X] (X) -> (X? & String)\n\
         end\n\
         class Foo\n\
           def self.a1: () -> ((ali & String) | bot)\n\
           def self.a2: () -> ((ali & Nd) | bot)\n\
           def self.a3: () -> ((top & ali & String) | bot)\n\
           def self.a4: () -> ((ali & String) | (bot & Integer))\n\
           def self.a5: () -> ((alo & String) | bot)\n\
           def to_s: () -> ((ali & String) | bot)\n\
         end\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    if !idx.knows_class("Box") {
        let _ = std::fs::remove_dir_all(&dir);
        return; // stub fallback.
    }
    let top = RbsConstantShape::Top;
    let nil = RbsConstantShape::Nil;
    let bot = RbsConstantShape::Bot;
    let int = RbsConstantShape::ClassInstance("Integer", Vec::new());
    for (args, expected) in [
        (vec![top], Some(RbsConcreteReturn::Class("String"))),
        (vec![nil], Some(RbsConcreteReturn::Literal(rigor_types::Scalar::Nil))),
        (vec![bot], Some(RbsConcreteReturn::Literal(rigor_types::Scalar::Nil))),
        (vec![int], None),
        (vec![], None),
    ] {
        assert_eq!(
            idx.concrete_instance_return_for_call_with_receiver_args(
                "Box", "v1", Some(0), false, None, &args,
            ),
            expected,
            "Box[{args:?}]#v1"
        );
    }
    assert_eq!(
        idx.concrete_instance_return_for_call(
            "G", "m", Some(1), false, Some(&["NilClass"]),
        ),
        Some(RbsConcreteReturn::Literal(rigor_types::Scalar::Nil)),
        "G#m(nil) binds X to nil"
    );
    assert_eq!(
        idx.concrete_instance_return_for_call(
            "G", "m", Some(1), false, Some(&["Integer"]),
        ),
        None,
        "G#m(1) binds X to Integer, leaving unknown truthiness"
    );
    assert_eq!(
        idx.concrete_instance_return_for_call("Foo", "to_s", Some(0), false, None),
        Some(RbsConcreteReturn::Class("Integer")),
        "the instance union resolves the alias to Integer"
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

/// rigor-rs#1391: a rejected type argument does not reject the overload the
/// reference's bare-class pass still picks, and a precise overload still wins
/// when the type argument distinguishes.
#[test]
fn bare_class_overload_pass_1391() {
    let dir = std::env::temp_dir().join(format!(
        "rigor-index-bare-class-1391-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("f.rbs"),
        "class Box[T]\n  def initialize: (T) -> void\nend\n\
class Foo\n\
  def u: (Range[Integer]) -> nil | (untyped) -> Integer\n\
  def rb: (Range[Integer]) -> nil | (Range[Float]) { () -> void } -> Integer\n\
  def bx: (Box[Integer]) -> nil | (untyped) -> Integer\n\
  def b2: (Box[Integer]) -> nil | (Box[String]) -> Integer\n\
  def dist: (Range[Integer]) -> Integer | (Range[Float]) -> String\n\
  def self.dist: (Range[Integer]) -> Integer | (Range[Float]) -> String\n\
  def self.no: (String) -> nil | (Range[Integer]) -> Integer\n\
  def self.u: (Range[Integer]) -> nil | (untyped) -> Integer\n\
end\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    let float_range = RbsConstantShape::Literal(rigor_types::Scalar::Range(
        rigor_types::RangeScalar::new(
            Some(rigor_types::Scalar::Float(1.0)),
            Some(rigor_types::Scalar::Float(2.0)),
            false,
        )
        .expect("float range"),
    ));
    let int_range = RbsConstantShape::Literal(rigor_types::Scalar::Range(
        rigor_types::RangeScalar::new(
            Some(rigor_types::Scalar::Int(1)),
            Some(rigor_types::Scalar::Int(2)),
            false,
        )
        .expect("int range"),
    ));
    let raw_box = RbsConstantShape::ClassInstance("Box", Vec::new());
    let selected = |method: &str, has_block: bool, class: &str, shape: &RbsConstantShape| {
        idx.select_singleton_overloads_for_call(
            "Foo",
            method,
            Some(1),
            has_block,
            Some(std::slice::from_ref(&class)),
            Some(std::slice::from_ref(shape)),
        )
        .unwrap_or_default()
    };
    let returns_of = |ovs: &[OverloadSignature]| -> Vec<String> {
        ovs.iter()
            .map(|ov| format!("{:?}", ov.return_shape))
            .collect()
    };
    // Type arguments distinguish: the strict pass picks Range[Float], not the
    // bare-class first overload.
    let dist_float = selected("dist", false, "Range", &float_range);
    assert_eq!(
        dist_float.len(),
        1,
        "dist(1.0..2.0) must pick one overload, got {}",
        returns_of(&dist_float).join(" | ")
    );
    assert!(
        matches!(&dist_float[0].return_shape, RbsConstantShape::ClassInstance(name, _) if *name == "String"),
        "dist(1.0..2.0) must keep the precise overload, got {:?}",
        dist_float[0].return_shape
    );
    let dist_int = selected("dist", false, "Range", &int_range);
    assert_eq!(dist_int.len(), 1, "dist(1..2) must pick one overload");
    assert!(
        matches!(&dist_int[0].return_shape, RbsConstantShape::ClassInstance(name, _) if *name == "Integer"),
        "dist(1..2) must keep the precise overload, got {:?}",
        dist_int[0].return_shape
    );
    // No strict match: bare class still selects (Range[Integer]) -> nil.
    let u = idx.concrete_instance_return_for_call_with_receiver_args_and_binding(
        "Foo",
        "u",
        Some(1),
        false,
        Some(&["Range"]),
        Some(std::slice::from_ref(&float_range)),
        &[],
        true,
    );
    assert!(
        matches!(
            u,
            Some(RbsConcreteReturn::Falsey)
                | Some(RbsConcreteReturn::Literal(rigor_types::Scalar::Nil))
        ),
        "u(1.0..2.0) bare-class pick, got {u:?}"
    );
    // Block call: bare class selects the block overload, not the block-less fallback.
    let rb = idx.concrete_instance_return_for_call_with_receiver_args_and_binding(
        "Foo",
        "rb",
        Some(1),
        true,
        Some(&["Range"]),
        Some(std::slice::from_ref(&int_range)),
        &[],
        true,
    );
    assert!(
        matches!(rb, Some(RbsConcreteReturn::Class("Integer")) | Some(RbsConcreteReturn::Truthy)),
        "rb(1..2) {{ }} bare-class block pick, got {rb:?}"
    );
    // Raw Box is a strict maybe against (Box[Integer]), which beats untyped.
    let bx = idx.concrete_instance_return_for_call_with_receiver_args_and_binding(
        "Foo",
        "bx",
        Some(1),
        false,
        Some(&["Box"]),
        Some(std::slice::from_ref(&raw_box)),
        &[],
        true,
    );
    assert!(
        matches!(
            bx,
            Some(RbsConcreteReturn::Falsey)
                | Some(RbsConcreteReturn::Literal(rigor_types::Scalar::Nil))
        ),
        "bx(Box) strict-maybe pick, got {bx:?}"
    );
    // Two generics against a raw Box stay joined: not a single nil.
    let b2 = idx.concrete_instance_return_for_call_with_receiver_args_and_binding(
        "Foo",
        "b2",
        Some(1),
        false,
        Some(&["Box"]),
        Some(std::slice::from_ref(&raw_box)),
        &[],
        true,
    );
    assert!(
        !matches!(
            b2,
            Some(RbsConcreteReturn::Falsey)
                | Some(RbsConcreteReturn::Literal(rigor_types::Scalar::Nil))
                | Some(RbsConcreteReturn::Class("Integer"))
        ),
        "b2(Box) must not single-pick, got {b2:?}"
    );
    // No overload fits strictly; bare class still selects Range[Integer] -> Integer.
    let no = selected("no", false, "Range", &float_range);
    assert_eq!(
        no.len(),
        1,
        "no(1.0..2.0) must pick one overload, got {}",
        returns_of(&no).join(" | ")
    );
    assert!(
        matches!(&no[0].return_shape, RbsConstantShape::ClassInstance(name, _) if *name == "Integer"),
        "no(1.0..2.0) bare-class pick, got {:?}",
        no[0].return_shape
    );
    let u_self = selected("u", false, "Range", &float_range);
    assert_eq!(u_self.len(), 1, "self.u must pick one overload");
    assert!(
        matches!(&u_self[0].return_shape, RbsConstantShape::Nil | RbsConstantShape::Literal(rigor_types::Scalar::Nil)),
        "self.u(1.0..2.0) bare-class pick, got {:?}",
        u_self[0].return_shape
    );
    let _ = std::fs::remove_dir_all(&dir);
}
