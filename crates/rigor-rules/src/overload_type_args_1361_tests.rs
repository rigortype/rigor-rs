use super::*;
use rigor_index::{CoreIndex, RbsConcreteReturn, RbsConstantShape};
use rigor_parse::{lower, parse};
use rigor_types::{Interner, RangeScalar, Scalar};

fn run_with_project_sig(label: &str, rbs: &str, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-overload1361-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("t.rbs"), rbs).expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

fn rows<'a>(diags: &'a [Diagnostic], src: &[u8]) -> Vec<(&'a str, usize, String)> {
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    diags
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message.clone()))
        .collect()
}

/// rigor-rs#1361 section 1: a generic parameter's type arguments are checked
/// against the argument shape the port knows (`Range[Integer]` vs a literal
/// range's endpoints, `Enumerable[T]`, project `Box[T]`), so overloads that
/// differ only by generic arguments no longer pick a wrong truthiness.
#[test]
fn overload_generic_type_args_1361() {
    let rbs = "\
class Box[T]
end
class Foo
  def m_range: (Range[Integer]) -> nil | (Range[Float]) -> Integer
  def m_range_opt: (Range[Integer]?) -> nil | (Range[Float]) -> Integer
  def m_enum: (Enumerable[Integer]) -> nil | (Enumerable[String]) -> Integer
  def m_box: (Box[Integer]) -> nil | (Box[String]) -> Integer
  def m_rev: (Range[Float]) -> nil | (Range[Integer]) -> Integer
  def m_three: (Range[String]) -> nil | (Range[Float]) -> Integer | (Range[Integer]) -> bool
  def m_union: (Range[Integer] | String) -> nil | (Range[Float]) -> Integer
  def go: () -> void
  def self.s_range: (Range[Integer]) -> nil | (Range[Float]) -> Integer
  def self.s_box: (Box[Integer]) -> nil | (Box[String]) -> Integer
end
";
    let silent_src = b"class Box; end
x0 = Foo.new.m_range(1.0..2.0) ? \"s\" : 1
x0.upcase
x1 = Foo.new.m_range_opt(1.0..2.0) ? \"s\" : 1
x1.upcase
x2 = Foo.new.m_enum(\"a\"..\"b\") ? \"s\" : 1
x2.upcase
x3 = Foo.new.m_box(Box.new(\"s\")) ? \"s\" : 1
x3.upcase
x4 = Foo.new.m_rev(1..2) ? \"s\" : 1
x4.upcase
x5 = Foo.new.m_three(1.0..2.0) ? \"s\" : 1
x5.upcase
x6 = Foo.new.m_union(1.0..2.0) ? \"s\" : 1
x6.upcase
y0 = Foo.s_range(1.0..2.0) ? \"s\" : 1
y0.upcase
y1 = Foo.s_box(Box.new(\"s\")) ? \"s\" : 1
y1.upcase
class Foo
  def go
    z = m_range(1.0..2.0) ? \"s\" : 1
    z.upcase
  end
end
";
    let diags = run_with_project_sig("1361-generic-silent", rbs, silent_src);
    assert!(
        diags.is_empty(),
        "generic type-argument rows must stay silent: {diags:?}"
    );

    // Controls: an overload that still fits keeps firing. A strict
    // `(Range[Integer]) -> nil` is the nil constant (the reference's
    // `translate_nil`), so `m_range(1..2)` folds and the oracle emits ATC on
    // that ternary as well as the undefined-method. Isolated, `m_union("s")`
    // does the same; in this combined file the port drops the second ATC
    // (a declined flow snapshot after the first fold). That warning is a
    // coverage loss, not asserted here.
    let ctrl_src = b"class Box; end
x0 = Foo.new.m_range(1..2) ? \"s\" : 1
x0.upcase
x1 = Foo.new.m_union(\"s\") ? \"s\" : 1
x1.upcase
c = nil
c = 1 if Foo.new.m_box(Box.new(\"s\"))
c.succ
";
    let diags = run_with_project_sig("1361-generic-controls", rbs, ctrl_src);
    assert_eq!(
        rows(&diags, ctrl_src),
        vec![
            (
                CALL_UNDEFINED_METHOD,
                3,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                8,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                FLOW_ALWAYS_TRUTHY_CONDITION,
                2,
                "condition is always falsey (the surrounding flow proves it folds to a constant)"
                    .to_string()
            ),
        ],
        "controls must still fire: {diags:?}"
    );
}

/// rigor-rs#1361 section 1 at the index boundary: nested generic type
/// arguments (`Array[Array[Integer]]`), raw type arguments (`Box` / inner
/// `Array` with no args) and literal Range endpoints are checked directly.
#[test]
fn overload_generic_nested_and_raw_type_args_1361() {
    let rbs = "\
class Box[T]
end
class Foo
  def m_range: (Range[Integer]) -> nil | (Range[Float]) -> Integer
  def m_enum: (Enumerable[Integer]) -> nil | (Enumerable[String]) -> Integer
  def m_nested: (Array[Array[Integer]]) -> nil | (Array[Array[String]]) -> Integer
  def m_box: (Box[Integer]) -> nil | (Box[String]) -> Integer
end
";
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-overload1361-{}-nested",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("t.rbs"), rbs).expect("write sig");
    let idx = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let range = |begin: Scalar, end: Scalar| {
        RbsConstantShape::Literal(Scalar::Range(
            RangeScalar::new(Some(begin), Some(end), false).unwrap(),
        ))
    };
    let call = |method: &str, class: &str, shape: RbsConstantShape| {
        idx.concrete_instance_return_for_call_with_receiver_args_and_binding(
            "Foo",
            method,
            Some(1),
            false,
            Some(&[class]),
            Some(&[shape]),
            &[],
            true,
        )
    };
    assert_eq!(
        call("m_range", "Range", range(Scalar::Float(1.0), Scalar::Float(2.0))),
        Some(RbsConcreteReturn::Truthy)
    );
    // A strict `-> nil` is the nil constant, not a falsey marker: the
    // oracle folds `m_range(1..2)` (`flow.always-truthy-condition`). The
    // marker would take the false branch without folding.
    assert_eq!(
        call("m_range", "Range", range(Scalar::Int(1), Scalar::Int(2))),
        Some(RbsConcreteReturn::Literal(Scalar::Nil))
    );
    assert_eq!(
        call("m_enum", "Range", range(Scalar::Str("a".into()), Scalar::Str("b".into()))),
        Some(RbsConcreteReturn::Truthy)
    );
    assert_eq!(
        call("m_enum", "Range", range(Scalar::Int(1), Scalar::Int(2))),
        Some(RbsConcreteReturn::Literal(Scalar::Nil))
    );
    let int = RbsConstantShape::ClassInstance("Integer", Vec::new());
    let string = RbsConstantShape::ClassInstance("String", Vec::new());
    let nested_int =
        RbsConstantShape::ClassInstance("Array", vec![RbsConstantShape::ClassInstance(
            "Array",
            vec![int.clone()],
        )]);
    let nested_string =
        RbsConstantShape::ClassInstance("Array", vec![RbsConstantShape::ClassInstance(
            "Array",
            vec![string.clone()],
        )]);
    let nested_raw = RbsConstantShape::ClassInstance(
        "Array",
        vec![RbsConstantShape::ClassInstance("Array", Vec::new())],
    );
    assert_eq!(
        call("m_nested", "Array", nested_int),
        Some(RbsConcreteReturn::Literal(Scalar::Nil))
    );
    assert_eq!(
        call("m_nested", "Array", nested_string),
        Some(RbsConcreteReturn::Truthy)
    );
    assert_eq!(call("m_nested", "Array", nested_raw), None);
    let box_raw = RbsConstantShape::ClassInstance("Box", Vec::new());
    let box_string = RbsConstantShape::ClassInstance("Box", vec![string]);
    let box_int = RbsConstantShape::ClassInstance("Box", vec![int]);
    // `string` / `int` are moved into the Box shapes above; the nested shapes
    // already cloned them.
    assert_eq!(call("m_box", "Box", box_raw), None);
    assert_eq!(call("m_box", "Box", box_string), Some(RbsConcreteReturn::Truthy));
    assert_eq!(
        call("m_box", "Box", box_int),
        Some(RbsConcreteReturn::Literal(Scalar::Nil))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1361 section 2: a block call with arguments passes the real
/// argument classes, so a block overload whose parameter rejects the argument
/// loses to the block-ignorable overload the reference retries with. Covers
/// only-block, only-non-block, both, none, reversed order, three overloads,
/// required/optional blocks, `do...end`, and `&:sym`.
#[test]
fn overload_block_call_args_1361() {
    let rbs = "\
class Foo
  def only_blk: (String) -> Integer | (Integer) ?{ () -> void } -> nil
  def only_nonblk: (Integer) -> Integer | (String) ?{ () -> void } -> nil
  def both: (Integer) -> Integer | (Integer) ?{ () -> void } -> nil
  def none: (Integer) -> Integer | (String) ?{ () -> void } -> nil
  def rev: (String) ?{ () -> void } -> nil | (Integer) -> Integer
  def three: (Integer) -> Integer | (String) ?{ () -> void } -> nil | (Symbol) ?{ () -> void } -> bool
  def req_blk: (Integer) -> Integer | (String) { () -> void } -> nil
  def opt_blk_only: (String) ?{ () -> void } -> nil | (Integer) -> Integer
  def m_blk1: (Integer) -> Integer | (String) ?{ () -> void } -> nil
  def m_blk2: (String) -> Integer | (Integer) ?{ () -> void } -> nil
  def m_blk3: (Integer) -> bool | (String) ?{ () -> void } -> Integer
end
";
    let silent_src = b"x0 = Foo.new.m_blk1(1) { } ? \"s\" : 1
x0.upcase
x1 = Foo.new.m_blk2(\"s\") { } ? \"s\" : 1
x1.upcase
x2 = Foo.new.m_blk3(1) { } ? 1 : \"s\"
x2.upcase
x3 = Foo.new.m_blk1(1) do end ? \"s\" : 1
x3.upcase
x4 = Foo.new.m_blk1(1, &:to_s) ? \"s\" : 1
x4.upcase
x5 = Foo.new.only_blk(1) { } ? 1 : \"s\"
x5.upcase
x6 = Foo.new.both(1) { } ? 1 : \"s\"
x6.upcase
x7 = Foo.new.req_blk(\"s\") { } ? 1 : \"s\"
x7.upcase
x8 = Foo.new.none(true) { } ? 1 : \"s\"
x8.upcase
";
    let diags = run_with_project_sig("1361-block-silent", rbs, silent_src);
    // `none(true) { }` still emits its argument-type-mismatch (both engines);
    // the condition itself is falsey on both, so no undefined-method follows.
    let non_mismatch: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id != CALL_ARGUMENT_TYPE_MISMATCH)
        .collect();
    assert!(
        non_mismatch.is_empty(),
        "block-call rows must not fire beyond the argument mismatch: {diags:?}"
    );

    let ctrl_src = b"x0 = Foo.new.only_blk(\"s\") { } ? 1 : \"s\"
x0.upcase
x1 = Foo.new.only_nonblk(1) { } ? 1 : \"s\"
x1.upcase
x2 = Foo.new.rev(1) { } ? 1 : \"s\"
x2.upcase
x3 = Foo.new.three(1) { } ? 1 : \"s\"
x3.upcase
x4 = Foo.new.req_blk(1) { } ? 1 : \"s\"
x4.upcase
x5 = Foo.new.opt_blk_only(1) { } ? 1 : \"s\"
x5.upcase
x6 = Foo.new.only_nonblk(1, &nil) ? 1 : \"s\"
x6.upcase
x7 = Foo.new.only_nonblk(1) { break \"z\" } ? 1 : \"s\"
x7.upcase
blk = proc { }
x8 = Foo.new.only_nonblk(1, &blk) ? 1 : \"s\"
x8.upcase
c = nil
c = 1 if Foo.new.m_blk3(1) { }
c.succ
";
    let diags = run_with_project_sig("1361-block-controls", rbs, ctrl_src);
    assert_eq!(
        rows(&diags, ctrl_src),
        vec![
            (
                CALL_UNDEFINED_METHOD,
                2,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                4,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                6,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                8,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                10,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                12,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                14,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                16,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                19,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                22,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
        ],
        "block-call controls must still fire: {diags:?}"
    );
}

/// rigor-rs#1361 Round 1 finding 1: singleton receivers carry argument classes
/// and shapes through `concrete_singleton_return_for_call_with_receiver_args_and_binding`
/// (both plain calls and block calls), matching the reference's singleton
/// overload selection.
#[test]
fn overload_singleton_type_args_and_block_args_1361() {
    let rbs = "\
class W
  def self.rng: (Range[Integer]) -> nil | (Range[Float]) -> Integer
  def self.b1: (Integer) -> bool | (String) ?{ () -> void } -> Integer
end
";
    let src = b"c0 = nil
c0 = 1 if W.rng(1..2)
c0.succ
c1 = nil
c1 = 1 if W.rng(1.0..2.0)
c1.succ
x0 = W.rng(1..2) ? \"s\" : 1
x0.upcase
x1 = W.rng(1.0..2.0) ? \"s\" : 1
x1.upcase
x2 = W.b1(1) { } ? 1 : \"s\"
x2.upcase
c2 = nil
c2 = 1 if W.b1(1) { }
c2.succ
";
    let diags = run_with_project_sig("1361-singleton", rbs, src);
    // Rows 2, 4, 5, 6 match the reference exactly. Row 1 (`W.rng(1..2)` in
    // the c.succ form) stays silent, as on master `ca0dbbe5`: the reference
    // emits `undefined method 'succ' for nil` + ATC, a pre-existing
    // falsey-condition narrowing gap. Row 3 matches the reference's
    // `call.undefined-method` (the port does not emit the reference's ATC
    // warning on that row, a pre-existing warning gap).
    assert_eq!(
        rows(&diags, src),
        vec![
            (
                CALL_UNDEFINED_METHOD,
                8,
                "undefined method `upcase' for 1".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                15,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                FLOW_ALWAYS_TRUTHY_CONDITION,
                2,
                "condition is always falsey (the surrounding flow proves it folds to a constant)"
                    .to_string()
            ),
        ],
        "singleton rows must match the reference: {diags:?}"
    );
}

/// rigor-rs#1361 Round 1 finding 2: a block call does not bind a method type
/// variable from its arguments (the reference binds from the block return
/// first); the six review rows stay silent or keep their possible-nil control.
#[test]
fn overload_block_call_no_arg_type_var_binding_1361() {
    let rbs = "\
class Foo
  def fold: [A] (A) { (A, Integer) -> A } -> A
  def fetch_or: [X] (Symbol, X) { () -> X } -> X
  def idb: [X] (X) { () -> void } -> X
end
";
    let silent_src = b"x0 = Foo.new.fold(nil) { |a, e| e }
x0.succ
x1 = Foo.new.fold(0) { |a, e| a + e }
x1.upcase
x2 = Foo.new.fetch_or(:k, nil) { 1 }
x2.succ
x3 = Foo.new.fetch_or(:k, false) { true }
puts 1 if x3
";
    let diags = run_with_project_sig("1361-block-typevar-silent", rbs, silent_src);
    assert!(
        diags.is_empty(),
        "block-call type-variable rows must stay silent: {diags:?}"
    );

    let ctrl_src = b"c0 = nil
c0 = 1 if Foo.new.fold(nil) { |a, e| e }
c0.succ
c1 = nil
c1 = 1 if Foo.new.fold(1) { |a, e| nil }
c1.succ
";
    let diags = run_with_project_sig("1361-block-typevar-controls", rbs, ctrl_src);
    assert_eq!(
        rows(&diags, ctrl_src),
        vec![
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                3,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                6,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
        ],
        "block-call type-variable controls must still fire: {diags:?}"
    );
}

/// rigor-rs#1361 + #1368 merge: the singleton `select_singleton_overloads_for_call`
/// path carries real argument classes and shapes for both section 1 and
/// section 2 rows (plain and block calls).
#[test]
fn overload_singleton_section_rows_1361() {
    let rbs = "\
class Box[T]
end
class Foo
  def self.m_range: (Range[Integer]) -> nil | (Range[Float]) -> Integer
  def self.m_range_opt: (Range[Integer]?) -> nil | (Range[Float]) -> Integer
  def self.m_enum: (Enumerable[Integer]) -> nil | (Enumerable[String]) -> Integer
  def self.m_box: (Box[Integer]) -> nil | (Box[String]) -> Integer
  def self.m_rev: (Range[Float]) -> nil | (Range[Integer]) -> Integer
  def self.m_three: (Range[String]) -> nil | (Range[Float]) -> Integer | (Range[Integer]) -> bool
  def self.m_union: (Range[Integer] | String) -> nil | (Range[Float]) -> Integer
  def self.m_blk1: (Integer) -> Integer | (String) ?{ () -> void } -> nil
  def self.m_blk2: (String) -> Integer | (Integer) ?{ () -> void } -> nil
  def self.m_blk3: (Integer) -> bool | (String) ?{ () -> void } -> Integer
end
";
    let silent_src = b"class Box; end
x0 = Foo.m_range(1.0..2.0) ? \"s\" : 1
x0.upcase
x1 = Foo.m_range_opt(1.0..2.0) ? \"s\" : 1
x1.upcase
x2 = Foo.m_enum(\"a\"..\"b\") ? \"s\" : 1
x2.upcase
x3 = Foo.m_box(Box.new(\"s\")) ? \"s\" : 1
x3.upcase
x4 = Foo.m_rev(1..2) ? \"s\" : 1
x4.upcase
x5 = Foo.m_three(1.0..2.0) ? \"s\" : 1
x5.upcase
x6 = Foo.m_union(1.0..2.0) ? \"s\" : 1
x6.upcase
y0 = Foo.m_blk1(1) { } ? \"s\" : 1
y0.upcase
y1 = Foo.m_blk2(\"s\") { } ? \"s\" : 1
y1.upcase
y2 = Foo.m_blk3(1) { } ? 1 : \"s\"
y2.upcase
y3 = Foo.m_blk1(1) do end ? \"s\" : 1
y3.upcase
y4 = Foo.m_blk1(1, &:to_s) ? \"s\" : 1
y4.upcase
";
    let diags = run_with_project_sig("1361-singleton-sections", rbs, silent_src);
    assert!(
        diags.is_empty(),
        "singleton section rows must stay silent: {diags:?}"
    );

    let ctrl_src = b"class Box; end
c0 = nil
c0 = 1 if Foo.m_box(Box.new(\"s\"))
c0.succ
c1 = nil
c1 = 1 if Foo.m_blk3(1) { }
c1.succ
";
    let diags = run_with_project_sig("1361-singleton-section-controls", rbs, ctrl_src);
    assert_eq!(
        rows(&diags, ctrl_src),
        vec![
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                4,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                7,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
        ],
        "singleton section controls must still fire: {diags:?}"
    );
}

/// rigor-rs#1361 + #1368 merge: singleton versions of the Round 1 finding 2
/// rows (including the exact-shape path) do not bind method type variables
/// from block-call arguments.
#[test]
fn overload_singleton_block_no_arg_type_var_binding_1361() {
    let rbs = "\
class Foo
  def self.fold: [A] (A) { (A, Integer) -> A } -> A
  def self.fetch_or: [X] (Symbol, X) { () -> X } -> X
end
";
    let silent_src = b"x0 = Foo.fold(nil) { |a, e| e }
x0.succ
x1 = Foo.fold(0) { |a, e| a + e }
x1.upcase
x2 = Foo.fetch_or(:k, nil) { 1 }
x2.succ
x3 = Foo.fetch_or(:k, false) { true }
puts 1 if x3
";
    let diags = run_with_project_sig("1361-singleton-block-typevar-silent", rbs, silent_src);
    assert!(
        diags.is_empty(),
        "singleton block-call type-variable rows must stay silent: {diags:?}"
    );

    let ctrl_src = b"c0 = nil
c0 = 1 if Foo.fold(nil) { |a, e| e }
c0.succ
c1 = nil
c1 = 1 if Foo.fold(1) { |a, e| nil }
c1.succ
";
    let diags = run_with_project_sig("1361-singleton-block-typevar-controls", rbs, ctrl_src);
    assert_eq!(
        rows(&diags, ctrl_src),
        vec![
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                3,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                6,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
        ],
        "singleton block-call type-variable controls must still fire: {diags:?}"
    );
}

/// Every must-still-fire row from the #1358 body plus the `c.succ` controls
/// next to the #1361 rows: overload agreement must not be loosened into a
/// definite truthiness that loses these diagnostics.
#[test]
fn overload_must_still_fire_1358_controls() {
    let rbs = "\
type str = String
class Foo
  def r_bool: () -> bool
  def r_opt: () -> Integer?
  def r_untyped: () -> (untyped? & String)
  def c_opt: (Integer?) -> Integer | (String) -> bool
  def c_nil: (nil) -> Integer | (String) -> bool
  def c_obj: (Integer) -> bool | (Object) -> Integer
  def c_untyped: (untyped) -> Integer | (int) -> bool
  def m_over: (Integer) -> Integer | (String) -> nil
  def b_opt: () -> Integer | () ?{ () -> void } -> bool
  def b_int: (Integer) -> bool | (String) ?{ () -> void } -> Integer
end
";
    let src = b"c0 = nil
c0 = 1 if Foo.new.r_bool
c0.succ
c1 = nil
c1 = 1 if Foo.new.r_opt
c1.succ
c2 = nil
c2 = 1 if Foo.new.r_untyped
c2.succ
c3 = nil
c3 = 1 if Foo.new.c_opt(\"s\")
c3.succ
c4 = nil
c4 = 1 if Foo.new.c_nil(\"s\")
c4.succ
c5 = nil
c5 = 1 if Foo.new.c_obj(1)
c5.succ
c6 = nil
c6 = 1 if Foo.new.c_untyped(1)
c6.succ
def dyn(x)
  c7 = nil
  c7 = 1 if Foo.new.m_over(x)
  c7.succ
end
c8 = nil
c8 = 1 if Foo.new.b_opt { }
c8.succ
c9 = nil
c9 = 1 if Foo.new.b_int(1) { }
c9.succ
";
    let diags = run_with_project_sig("1361-must-still-fire", rbs, src);
    let possible: Vec<(usize, String)> = rows(&diags, src)
        .into_iter()
        .filter(|(rule, _, _)| *rule == CALL_POSSIBLE_NIL_RECEIVER)
        .map(|(_, line, message)| (line, message))
        .collect();
    let expected_lines = [3, 6, 9, 12, 15, 18, 21, 25, 29, 32];
    assert_eq!(
        possible.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
        expected_lines,
        "all must-still-fire controls must fire: {diags:?}"
    );
    assert!(possible
        .iter()
        .all(|(_, message)| message == "possible nil receiver: `succ' is undefined on NilClass"));
}

/// rigor-rs#1391 finding 4: type arguments of a project-`sig/` instance
/// return survive into overload selection. `Mk#bs: () -> Box[String]` is not
/// a raw `Box`, so `Foo#b2` / `Foo.b2` pick one overload instead of joining
/// both. A raw `Box` (`Box.new`, `Mk#raw`) must still join.
#[test]
fn overload_return_type_args_1391_finding_4() {
    let rbs = "\
class Box[T]
  def initialize: (T) -> void
end
class Mk
  def bs: () -> Box[String]
  def bi: () -> Box[Integer]
  def raw: () -> Box
end
class Foo
  def b2: (Box[Integer]) -> nil | (Box[String]) -> Integer
  def self.b2: (Box[Integer]) -> nil | (Box[String]) -> Integer
  def u: (Range[Integer]) -> nil | (untyped) -> Integer
  def m_range: (Range[Integer]) -> nil | (Range[Float]) -> Integer
end
";
    let atc = "condition is always falsey (the surrounding flow proves it folds to a constant)";
    let pnr = "possible nil receiver: `succ' is undefined on NilClass";
    let um = "undefined method `upcase' for 1";

    let check = |label: &str, src: &[u8], expected: Vec<(&str, usize, String)>| {
        let diags = run_with_project_sig(label, rbs, src);
        assert_eq!(rows(&diags, src), expected, "{label}: {diags:?}");
    };

    check(
        "1391-f4-inst-bs-silent",
        b"c = nil; c = 1 if Foo.new.b2(Mk.new.bs); c.succ\n",
        vec![],
    );
    check(
        "1391-f4-inst-bi-atc",
        b"c = 1; c = nil if Foo.new.b2(Mk.new.bi); c.succ\n",
        vec![(FLOW_ALWAYS_TRUTHY_CONDITION, 1, atc.to_string())],
    );
    check(
        "1391-f4-inst-bi-um",
        b"x = Foo.new.b2(Mk.new.bi) ? \"s\" : 1; x.upcase\n",
        vec![
            (CALL_UNDEFINED_METHOD, 1, um.to_string()),
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1, atc.to_string()),
        ],
    );
    check(
        "1391-f4-inst-bs-um-silent",
        b"x = Foo.new.b2(Mk.new.bs) ? \"s\" : 1; x.upcase\n",
        vec![],
    );
    check(
        "1391-f4-cls-bs-silent",
        b"c = nil; c = 1 if Foo.b2(Mk.new.bs); c.succ\n",
        vec![],
    );
    check(
        "1391-f4-cls-bi-atc",
        b"c = 1; c = nil if Foo.b2(Mk.new.bi); c.succ\n",
        vec![(FLOW_ALWAYS_TRUTHY_CONDITION, 1, atc.to_string())],
    );
    check(
        "1391-f4-cls-bi-um",
        b"x = Foo.b2(Mk.new.bi) ? \"s\" : 1; x.upcase\n",
        vec![
            (CALL_UNDEFINED_METHOD, 1, um.to_string()),
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1, atc.to_string()),
        ],
    );
    check(
        "1391-f4-ctrl-box-new",
        b"c = nil; c = 1 if Foo.new.b2(Box.new(\"s\")); c.succ\n",
        vec![(CALL_POSSIBLE_NIL_RECEIVER, 1, pnr.to_string())],
    );
    check(
        "1391-f4-ctrl-raw",
        b"c = 1; c = nil if Foo.new.b2(Mk.new.raw); c.succ\n",
        vec![(CALL_POSSIBLE_NIL_RECEIVER, 1, pnr.to_string())],
    );
    check(
        "1391-f4-ctrl-u",
        b"x = Foo.new.u(1.0..2.0) ? \"s\" : 1; x.upcase\n",
        vec![
            (CALL_UNDEFINED_METHOD, 1, um.to_string()),
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1, atc.to_string()),
        ],
    );
    check(
        "1391-f4-ctrl-m-range",
        b"x = Foo.new.m_range(1..2) ? \"s\" : 1; x.upcase\n",
        vec![
            (CALL_UNDEFINED_METHOD, 1, um.to_string()),
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1, atc.to_string()),
        ],
    );

    // A nilable generic return must keep the flat slot's decline.
    let nilable = "\
class Box[T]
end
class Mk
  def opt: () -> Box[String]?
end
";
    let src = b"c = nil; c = 1 if Mk.new.opt; c.succ\n";
    let diags = run_with_project_sig("1391-f4-nilable", nilable, src);
    assert_eq!(
        rows(&diags, src),
        vec![(CALL_POSSIBLE_NIL_RECEIVER, 1, pnr.to_string())],
        "nilable generic return must not fold: {diags:?}"
    );
}
