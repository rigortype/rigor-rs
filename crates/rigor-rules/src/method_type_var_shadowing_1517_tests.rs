use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

/// The upstream #4077 fixture's `sig/shadow.rbs` (v0.5.1 oracle).
const SHADOW_RBS: &str = r#"# Issue #4027 — each method below declares a type variable named like one of its class's.
class ShadowBox[T]
  def plain: [T] (T) { (T) -> void } -> T
  def unbound: [T] () -> T
  def get: () -> T
end

class ShadowPair[T, U]
  def mix: [T] (T) -> [T, U]
  def both: [T, U] (T, U) -> [T, U]
end

# An included module's parameter instantiated with a class parameter spelled like the method's own: RBS builds
# `only_class` on `ShadowCx` as `[T] (T) -> T`, where the return was the module's `X`.
module ShadowMx[X]
  def only_class: [T] (T) -> X
  # Each arm is classified against its own declared arm: the first was captured, the second is its own `T`, and
  # the third declares no variable and reads the class's binding.
  def ov: [T] (String, T) -> X
        | [T] (Symbol, T, T) -> T
        | (Float) -> X
end

class ShadowCx[T]
  include ShadowMx[T]
end

# `Enumerable[U]` on a class whose own parameter is `U`: `each_with_object` is built as
# `[U] (U) -> Enumerator[[U, U], U]`.
class ShadowUColl[U]
  include Enumerable[U]
  def each: () { (U) -> void } -> self
end

# Shaped like gem_rbs_collection's `ActiveSupport::HashWithIndifferentAccess[T, U] < Hash[T, U]`
# against `Enumerable#each_with_object: [U] (U) { (Elem, U) -> untyped } -> U`.
class ShadowHash[T, U] < Hash[T, U]
end

# The same method reached through an `include Enumerable` of a class's own.
class ShadowPairs[T, U]
  include Enumerable[[T, U]]
  def each: () { ([T, U]) -> void } -> self
end

class ShadowIntBox < ShadowBox[Integer]
end

class ShadowFactory
  def self.box: () -> ShadowBox[Integer]
  def self.pair: () -> ShadowPair[Integer, Symbol]
  def self.hash: () -> ShadowHash[Symbol, Integer]
  def self.pairs: () -> ShadowPairs[Symbol, Integer]
  def self.int_box: () -> ShadowIntBox
  def self.cx: () -> ShadowCx[Integer]
  def self.ucoll: () -> ShadowUColl[Integer]
end
"#;

fn run_with_project_sig(label: &str, rbs: &str, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-tvar-shadow-1517-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("shadow.rbs"), rbs).expect("write sig");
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

/// rigor-rs#1517 (upstream #4077) — the snapshot-invisible directions:
/// method type variables shadowing receiver class parameters must bind from
/// the call's arguments and translate the selected overload's tuple/union/
/// `Enumerator` return, while captured names stay `Dynamic[top]`. Expected
/// rows are the exact v0.5.1 oracle diagnostics.
#[test]
fn method_type_var_shadowing_message_and_control_rows_1517() {
    let src = b"ShadowFactory.box.plain(\"s\") { |v| nil }.nope
ShadowFactory.pair.both(\"s\", 1.5).first.nope
ShadowFactory.cx.ov(:k, 5, 6).nope
ShadowFactory.pair.mix(\"s\").nope
ShadowFactory.ucoll.each_with_object(String.new).nope
ShadowFactory.int_box.plain(\"s\") { }.nope
ShadowFactory.box.get.nope
ShadowFactory.int_box.get.nope
ShadowFactory.cx.ov(1.5).nope
";
    let diags = run_with_project_sig("message-controls", SHADOW_RBS, src);
    assert_eq!(
        rows(&diags, src),
        vec![
            (
                CALL_UNDEFINED_METHOD,
                1,
                "undefined method `nope' for \"s\"".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                2,
                "undefined method `nope' for \"s\"".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                3,
                "undefined method `nope' for 5 | 6".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                4,
                "undefined method `nope' for [\"s\", Symbol]".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `nope' for Enumerator[[Dynamic[top], Dynamic[top]], Dynamic[top]]"
                    .to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                6,
                "undefined method `nope' for \"s\"".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                7,
                "undefined method `nope' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                8,
                "undefined method `nope' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                9,
                "undefined method `nope' for Integer".to_string()
            ),
        ],
        "oracle rows must match: {diags:?}"
    );
}

/// rigor-rs#1517 — the silent direction: an unbound shadowed method variable
/// and a captured name read `Dynamic[top]`; the reference overload selector
/// reads a colliding method variable through the receiver's class type-vars
/// before #4077 shadowing, so non-Integer arguments stay silent instead of
/// firing a union FP.
#[test]
fn method_type_var_shadowing_silent_rows_1517() {
    let src = b"ShadowFactory.box.unbound.nope
ShadowFactory.cx.only_class(\"s\").nope
ShadowFactory.cx.ov(\"k\", 5).nope
ShadowFactory.cx.ov(\"k\", 5, 6).nope
ShadowFactory.cx.ov(:k, \"a\", \"b\").nope
ShadowFactory.cx.ov(:k, 5, \"b\").nope
ShadowFactory.int_box.unbound.nope
";
    let diags = run_with_project_sig("silent", SHADOW_RBS, src);
    assert!(
        diags.is_empty(),
        "shadowed/captured silent rows must stay silent: {diags:?}"
    );
}
