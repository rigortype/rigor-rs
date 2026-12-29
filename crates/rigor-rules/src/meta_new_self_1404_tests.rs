//! rigor-rs#1404 finding 2: `self` inside `Class.new` / `Struct.new` /
//! `Data.define` / `Module.new` dispatches on the new class, not the
//! enclosing one. Both spellings.

use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

fn run(src: &[u8]) -> Vec<Diagnostic> {
    run_with_sig("none", None, src)
}

fn run_with_sig(label: &str, rbs: Option<&str>, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-meta-new-1404-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let index = if let Some(rbs) = rbs {
        std::fs::create_dir_all(dir.join("sig")).expect("temp sig dir");
        std::fs::write(dir.join("sig/w.rbs"), rbs).expect("write sig");
        CoreIndex::for_project(&[], std::slice::from_ref(&dir))
    } else {
        CoreIndex::new()
    };
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

const SIG: &str = "\
class W
  def self.one: () -> Integer
  def one: () -> Integer
end
";

fn zork_for_integer(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| {
        d.rule_id == CALL_UNDEFINED_METHOD && d.message.contains("undefined method `zork' for Integer")
    })
}

fn silent_of(diags: &[Diagnostic]) {
    assert!(diags.is_empty(), "expected silent, got {diags:?}");
}

#[test]
fn meta_new_self_does_not_resolve_on_the_enclosing_class() {
    for src in [
        b"class W; K = Class.new do; def go; self.one.zork; end; end; end".as_slice(),
        b"class W; K = Struct.new(:one) do; def go; self.one.zork; end; end; end".as_slice(),
        b"class W; K = Class.new do; def go; one.zork; end; end; end".as_slice(),
        b"class W; K = Struct.new(:one) do; def go; one.zork; end; end; end".as_slice(),
        b"class W; K = Module.new do; def go; self.one.zork; end; end; end".as_slice(),
    ] {
        silent_of(&run_with_sig("enclosing", Some(SIG), src));
    }
    for src in [
        b"class Q; def name = 'x'; Row = Struct.new(:name) do; def go = self.name.titleize; end; end"
            .as_slice(),
        b"class Q; def name = 'x'; Row = Data.define(:name) do; def go = self.name.titleize; end; end"
            .as_slice(),
        b"class Q; def name = 'x'; Row = Struct.new(:name) do; def go = name.titleize; end; end"
            .as_slice(),
        b"class Q; def name = 'x'; Row = Data.define(:name) do; def go = name.titleize; end; end"
            .as_slice(),
    ] {
        silent_of(&run(src));
    }
}

#[test]
fn meta_new_must_still_fire_and_keep_rebinding_decline() {
    let ordinary = b"class W; def go; self.one.zork; end; end";
    let diags = run_with_sig("ordinary", Some(SIG), ordinary);
    assert!(zork_for_integer(&diags), "ordinary self.one.zork must fire, got {diags:?}");

    let block = b"class W; def go; [1].each { self.one.zork }; end; end";
    let diags = run_with_sig("each", Some(SIG), block);
    assert!(zork_for_integer(&diags), "ordinary block must fire, got {diags:?}");

    let implicit = b"class W; def go; one.zork; end; end";
    let diags = run_with_sig("implicit", Some(SIG), implicit);
    assert!(zork_for_integer(&diags), "implicit one.zork must fire, got {diags:?}");

    // #1394: explicit self inside define_method stays declined.
    let dm_sig = "\
class W
  def self.one: () -> nil
  def one: () -> Integer
end
";
    let dm = b"class W; define_method(:go) { self.one.zork }; end";
    silent_of(&run_with_sig("define-method", Some(dm_sig), dm));

    // Argument stays on the enclosing self.
    let arg = b"class W; K = Class.new(one.zork) { }; end";
    let diags = run_with_sig("arg", Some(SIG), arg);
    assert!(zork_for_integer(&diags), "factory argument must still fire, got {diags:?}");
}

#[test]
fn unnamed_struct_member_does_not_answer_as_object() {
    for src in [
        b"Struct.new(:to_s) do; def go; self.to_s.bit_length; end; end".as_slice(),
        b"Struct.new(:to_s) do; def go; to_s.bit_length; end; end".as_slice(),
        b"Data.define(:to_s) do; def go; self.to_s.bit_length; end; end".as_slice(),
        b"class W; Struct.new(:to_s) do; def go; self.to_s.bit_length; end; end; end".as_slice(),
        b"class W; Data.define(:to_s) do; def go; self.to_s.bit_length; end; end; end".as_slice(),
        b"Struct.new(:inspect) do; def go; self.inspect.bit_length; end; end".as_slice(),
        b"Data.define(:inspect) do; def go = inspect.bit_length; end".as_slice(),
        b"Struct.new(:to_s, keyword_init: true) do; def go; self.to_s.bit_length; end; end"
            .as_slice(),
        b"class W; K = Struct.new(:to_s) do; def go; self.to_s.bit_length; end; end; end"
            .as_slice(),
    ] {
        silent_of(&run(src));
    }
}

#[test]
fn non_member_object_method_still_answers_on_struct() {
    for src in [
        b"Struct.new(:name) do; def go; self.to_s.bit_length; end; end".as_slice(),
        b"class W; Struct.new(:name) do; def go; self.to_s.bit_length; end; end; end".as_slice(),
    ] {
        let diags = run(src);
        assert!(
            diags.iter().any(|d| {
                d.rule_id == CALL_UNDEFINED_METHOD
                    && d.message.contains("undefined method `bit_length' for String")
            }),
            "non-member to_s must still answer String, got {diags:?}"
        );
    }
}

#[test]
fn class_object_still_answers_a_member_name() {
    // The member shadows Object only on the instance. The class object
    // (block body and `def self.`) still answers Object#inspect.
    for src in [
        b"Struct.new(:inspect) do; self.inspect.bit_length; end".as_slice(),
        b"Struct.new(:inspect) do; inspect.bit_length; end".as_slice(),
        b"Struct.new(:inspect) do; def self.go; self.inspect.bit_length; end; end".as_slice(),
        b"Struct.new(:inspect) do; def self.go; inspect.bit_length; end; end".as_slice(),
        b"Data.define(:inspect) do; self.inspect.bit_length; end".as_slice(),
        b"Data.define(:inspect) do; def self.go; self.inspect.bit_length; end; end".as_slice(),
        b"class W; Struct.new(:inspect) do; self.inspect.bit_length; end; end".as_slice(),
        b"Struct.new(:inspect, keyword_init: true) do; self.inspect.bit_length; end".as_slice(),
    ] {
        let diags = run(src);
        assert!(
            diags.iter().any(|d| {
                d.rule_id == CALL_UNDEFINED_METHOD
                    && d.message.contains("undefined method `bit_length' for String")
            }),
            "class-object inspect must still answer String, got {diags:?} for {src:?}"
        );
    }
}

#[test]
fn anonymous_meta_new_to_s_still_fires() {
    let src = b"Class.new(StandardError) do; def go; self.to_s.zork; end; end";
    let diags = run(src);
    assert!(
        diags.iter().any(|d| {
            d.rule_id == CALL_UNDEFINED_METHOD
                && d.message.contains("undefined method `zork' for String")
        }),
        "Object#to_s must still answer inside Class.new, got {diags:?}"
    );
}
