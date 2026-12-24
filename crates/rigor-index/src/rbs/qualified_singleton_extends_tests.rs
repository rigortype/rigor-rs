use super::*;

/// rigor-rs#1360: `qualified_singleton_*` lookups follow the reference's
/// `build_singleton0` / `define_instance` order — own singleton members, then
/// extended modules (last `extend` wins; each module's prepends, own members,
/// interfaces and includes), then the superclass chain — with aliases bound in
/// their declaring definition's context and generic `extend M[Integer]` type
/// arguments substituted.
#[test]
fn qualified_singleton_extend_shapes() {
    let dir = std::env::temp_dir().join("rigor_qualified_singleton_extends_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        r#"
module M
  def sya: (String) -> String
end
class Base
  def self.sy: (String) -> Integer
             | (String) { (String) -> void } -> nil
  alias self.sya self.sy
end
class Foo < Base
  extend M
end
class Ctl < Base
end

module M2
  def sya: (String) -> String
end
class Base2
  def self.sy: (String) -> Integer
  alias self.sya self.sy
end
class Mid2 < Base2
  extend M2
end
class Foo2 < Mid2
end
class Ctl2 < Base2
end

module MA
  def sy: (String) -> String
end
class BaseA
  def self.sy: (String) -> Integer
  alias self.sya self.sy
end
class FooA < BaseA
  extend MA
end

module MB
  def sy: (String) -> String
end
class FooB
  extend MB
  alias self.sya self.sy
end

module MC
  def sy: (String) -> String
  alias sya sy
end
class FooC
  extend MC
end

module MD1
  def sy: (String) -> Integer
  alias sya sy
end
module MD2
  def sy: (String) -> String
end
class FooD
  extend MD1
  extend MD2
end
class FooDr
  extend MD2
  extend MD1
end

module NE
  def foo: (String) -> String
end
module ME
  include NE
  def foo: (String) -> Integer
end
class FooE
  extend ME
end

module NF
  def foo: (String) -> String
  alias bar foo
end
module MF
  include NF
end
class FooF
  extend MF
end

module NG1
  def foo: (String) -> Integer
end
module NG2
  def foo: (String) -> String
end
module MG
  include NG1
  include NG2
end
class FooG
  extend MG
end

module Ns6
  module M6
    def sya: (String) -> String
  end
end
module M6
  def sya: (String) -> Integer
end
class Base6
  def self.sya: (String) -> Integer
end
class Foo6 < Base6
  extend Ns6::M6
end

module GMT[T]
  def gv: (T) -> T
  def gs: (T) -> String
end
class GFoo
  extend GMT[Integer]
end

module MBF
  def bf: (String) -> String
        | (String) { (String) -> void } -> nil
  def plain: () -> String
end
class FooBF
  extend MBF
end

module MV
  def v: () -> void
end
class FooV
  extend MV
end

module MT
  def pair: () -> [String, Integer]
end
class FooT
  extend MT
end

module MExt
  def ext: (String) -> Integer
  def exa: (String) -> String
  alias exb exa
end
class FooExt
  extend MExt
end

class FooMissing
  extend MissingMod
end
class SomeClass
end
class FooClassExtend
  extend SomeClass
end

class KBase
  def kk: (String) -> String
end
module MK : KBase
  alias kka kk
end
class FooK
  extend MK
end
"#,
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));

    // Issue rows: extend on the class, on an intermediate class, and the
    // no-extend control.
    assert_eq!(idx.singleton_method_return("Foo", "sya"), Some("String"));
    assert_eq!(idx.singleton_method_return("Foo2", "sya"), Some("String"));
    assert_eq!(idx.singleton_method_return("Ctl2", "sya"), Some("Integer"));
    // `Base.sy` has divergent block / block-free overloads, so its flat slot
    // stays None; the block-free slot answers the block-free call on both the
    // control and the extender.
    assert_eq!(idx.singleton_method_return("Ctl", "sya"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("Ctl", "sya"),
        Some("Integer")
    );
    assert_eq!(idx.singleton_method_return("Foo", "sy"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("Foo", "sy"),
        Some("Integer")
    );

    // An alias binds its original in the declaring definition's context: the
    // superclass alias still targets the superclass's `sy`, not the child's
    // extended override.
    assert_eq!(idx.singleton_method_return("FooA", "sy"), Some("String"));
    assert_eq!(idx.singleton_method_return("FooA", "sya"), Some("Integer"));
    // A child's own alias sees the extended module's method; the direct call
    // resolves the same extended method.
    assert_eq!(idx.singleton_method_return("FooB", "sy"), Some("String"));
    assert_eq!(idx.singleton_method_return("FooB", "sya"), Some("String"));
    // An extended module's own instance alias lands on the extender.
    assert_eq!(idx.singleton_method_return("FooC", "sya"), Some("String"));
    // Two extends defining the same name: last extend wins; the first
    // module's alias still binds its own original.
    assert_eq!(idx.singleton_method_return("FooD", "sy"), Some("String"));
    assert_eq!(idx.singleton_method_return("FooD", "sya"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("FooDr", "sy"), Some("Integer"));
    // Modules included by an extended module: own member overrides, alias
    // flows through, later include wins.
    assert_eq!(idx.singleton_method_return("FooE", "foo"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("FooF", "bar"), Some("String"));
    assert_eq!(idx.singleton_method_return("FooG", "foo"), Some("String"));
    // Namespaced module resolves by its qualified name, not its leaf.
    assert_eq!(idx.singleton_method_return("Foo6", "sya"), Some("String"));
    // Generic `extend M[Integer]` substitutes T in returns and overloads.
    assert_eq!(idx.singleton_method_return("GFoo", "gv"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("GFoo", "gs"), Some("String"));
    let gv = idx
        .qualified_singleton_method_overloads("GFoo", "gv")
        .expect("GFoo.gv overloads");
    assert!(matches!(
        &gv[0].required_positionals[0],
        RetainedParamType::ClassInstance("Integer", args) if args.is_empty()
    ));
    assert!(matches!(
        &gv[0].return_type,
        RetainedParamType::ClassInstance("Integer", args) if args.is_empty()
    ));
    let gs = idx
        .qualified_singleton_method_overloads("GFoo", "gs")
        .expect("GFoo.gs overloads");
    assert!(matches!(
        &gs[0].required_positionals[0],
        RetainedParamType::ClassInstance("Integer", args) if args.is_empty()
    ));

    // Block-free return and void mark follow the extended method.
    assert_eq!(idx.singleton_method_return("FooBF", "bf"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("FooBF", "bf"),
        Some("String")
    );
    assert_eq!(
        idx.singleton_method_return_block_free("FooBF", "plain"),
        None
    );
    assert!(idx.singleton_method_is_void("FooV", "v"));
    assert!(!idx.singleton_method_is_void("FooBF", "plain"));

    // Tuple return follows the extended method.
    let shapes = idx
        .receiver_singleton_tuple_return("FooT", "pair")
        .expect("FooT.pair tuple");
    assert!(matches!(shapes[0], RbsReturnShape::Class("String")));
    assert!(matches!(shapes[1], RbsReturnShape::Class("Integer")));

    // Overloads (arity / argument types) follow aliases and extends.
    assert!(
        idx.qualified_singleton_method_overloads("FooExt", "ext")
            .is_some()
    );
    assert!(
        idx.qualified_singleton_method_overloads("FooExt", "exa")
            .is_some()
    );
    assert!(
        idx.qualified_singleton_method_overloads("FooExt", "exb")
            .is_some()
    );
    assert!(
        idx.qualified_singleton_method_overloads("Foo", "sya")
            .is_some()
    );

    // Unresolved / non-module extends and the self-type-only method decline.
    assert_eq!(idx.singleton_method_return("FooMissing", "sya"), None);
    assert_eq!(idx.singleton_method_return("FooClassExtend", "sya"), None);
    assert_eq!(idx.singleton_method_return("FooK", "kka"), Some("String"));
    assert_eq!(idx.singleton_method_return("FooK", "kk"), None);

    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1360: `qualified_singleton_method_overloads` substitutes the
/// extended module's type arguments and resolves aliases in their declaring
/// context; the short top-level entry point routes through the qualified
/// surface.
#[test]
fn qualified_singleton_overloads_alias_and_extends_controls() {
    let dir = std::env::temp_dir().join("rigor_qualified_singleton_extends_overloads_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n.rbs"),
        r#"
module M
  def m: (String) -> String
  alias ma m
end
class Foo
  extend M
end
class Plain
  def self.sy: (Integer) -> String
  alias self.sya self.sy
end
"#,
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));

    let ov = idx
        .qualified_singleton_method_overloads("Foo", "ma")
        .expect("extended alias overloads");
    assert!(matches!(
        &ov[0].required_positionals[0],
        RetainedParamType::ClassInstance("String", args) if args.is_empty()
    ));
    let ov = idx
        .singleton_method_overloads("Foo", "m")
        .expect("top-level short entry routes qualified");
    assert!(matches!(
        &ov[0].required_positionals[0],
        RetainedParamType::ClassInstance("String", args) if args.is_empty()
    ));
    assert!(
        idx.singleton_method_overloads("Plain", "sya")
            .is_some()
    );
    assert!(
        idx.singleton_method_overloads("Plain", "nope")
            .is_none()
    );
    assert!(
        idx.qualified_singleton_method_overloads("Foo", "nope")
            .is_none()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1367: a method-level type parameter shadows the module's type
/// parameter (RBS's `MethodType#sub` drops the method's own parameter names
/// from the substitution map), so `extend A1M[Integer]` must NOT substitute
/// `Integer` into `def m: [T] (T) -> T`. Repeated `extend`s are not
/// deduplicated: the LAST written extend wins, including different type
/// arguments, across two signature files, through nested/absolute names, and
/// still resolves in a subclass.
#[test]
fn qualified_singleton_shadowed_method_type_params_and_repeated_extends() {
    let dir = std::env::temp_dir().join("rigor_qualified_singleton_issue1367_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("a.rbs"),
        r#"
module A1M[T]
  def m: [T] (T) -> T
end
class A1
  extend A1M[Integer]
end

module A1N[T]
  def n: [T] (Array[T]) -> (Array[T] | nil)
end
class A1NClass
  extend A1N[Integer]
end

module A1B[T]
  def b: [U < _ToInt] (U) -> U
end
class A1BClass
  extend A1B[Integer]
end

module GMT[T]
  def gv: (T) -> T
end
class GFoo
  extend GMT[Integer]
end

module MX
  def m: () -> Integer
end
module MY
  def m: () -> String
end
class C1
  extend MX
  extend MY
  extend MX
end
module G[T]
  def gm: () -> T
end
class C2
  extend G[Integer]
end
class C3
  extend G[String]
end
module Ns
  module NX
    def nx: () -> Integer
  end
  module NY
    def nx: () -> String
  end
  class C4
    extend NX
    extend NY
    extend NX
  end
end
module NXA
  def ax: () -> Integer
end
module NYA
  def ax: () -> String
end
class C5
  extend ::NXA
  extend NYA
  extend ::NXA
end
module SB
  def sm: () -> Integer
end
class SBase
  extend SB
end
class SSub < SBase
  extend SB
end
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("b.rbs"),
        r#"
class C2
  extend G[String]
end
class C3
  extend G[Integer]
end
"#,
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));

    // N1: the method's own `[T]` shadows the module's `T` in params and return.
    assert_eq!(idx.singleton_method_return("A1", "m"), None);
    let a1 = idx
        .qualified_singleton_method_overloads("A1", "m")
        .expect("A1.m overloads");
    assert_eq!(a1[0].type_param_names, vec!["T"]);
    assert_eq!(a1[0].required_positionals[0], RetainedParamType::Variable("T"));
    assert_eq!(a1[0].return_type, RetainedParamType::Variable("T"));
    // Nested types keep the shadowed variable too (`Array[T]`, `T | nil`).
    assert_eq!(idx.singleton_method_return("A1NClass", "n"), None);
    let a1n = idx
        .qualified_singleton_method_overloads("A1NClass", "n")
        .expect("A1NClass.n overloads");
    assert!(matches!(
        &a1n[0].required_positionals[0],
        RetainedParamType::ClassInstance(name, args)
            if name == &"Array" && args == &[RetainedParamType::Variable("T")]
    ));
    assert!(matches!(
        &a1n[0].return_type,
        RetainedParamType::Union(members)
            if members.contains(&RetainedParamType::ClassInstance(
                "Array",
                vec![RetainedParamType::Variable("T")]
            ))
    ));
    // A bounded method type parameter is excluded the same way.
    assert_eq!(idx.singleton_method_return("A1BClass", "b"), None);
    let a1b = idx
        .qualified_singleton_method_overloads("A1BClass", "b")
        .expect("A1BClass.b overloads");
    assert_eq!(a1b[0].required_positionals[0], RetainedParamType::Variable("U"));
    assert_eq!(a1b[0].return_type, RetainedParamType::Variable("U"));
    // Control: a MODULE-level type parameter still substitutes.
    assert_eq!(idx.singleton_method_return("GFoo", "gv"), Some("Integer"));
    let gf = idx
        .qualified_singleton_method_overloads("GFoo", "gv")
        .expect("GFoo.gv overloads");
    assert!(matches!(
        &gf[0].required_positionals[0],
        RetainedParamType::ClassInstance("Integer", args) if args.is_empty()
    ));
    assert!(matches!(
        &gf[0].return_type,
        RetainedParamType::ClassInstance("Integer", args) if args.is_empty()
    ));

    // N2: repeated extends keep the later position (same args, different args,
    // across two files, nested name, absolute name, and a subclass control).
    assert_eq!(idx.singleton_method_return("C1", "m"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("C2", "gm"), Some("String"));
    assert_eq!(idx.singleton_method_return("C3", "gm"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("Ns::C4", "nx"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("C5", "ax"), Some("Integer"));
    assert_eq!(idx.singleton_method_return("SSub", "sm"), Some("Integer"));
    let c2 = idx
        .qualified_singleton_method_overloads("C2", "gm")
        .expect("C2.gm overloads");
    assert_eq!(
        c2[0].return_type,
        RetainedParamType::ClassInstance("String", vec![])
    );

    let _ = std::fs::remove_dir_all(&dir);
}
