use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

fn run_with_project_sig(label: &str, rbs: &str, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-explicit-self-1394-{}-{label}",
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

const SIG: &str = "\
class W
  def self.one: () -> Integer
  def one: () -> Integer
  def self.opt: () -> Integer?
  def opt: () -> Integer?
end
";

/// rigor-rs#1394: an explicit `self.one` call in a condition resolves the
/// declared RBS return exactly like the implicit-self spelling, so the
/// `Integer` return proves the condition truthy and the assignment runs.
#[test]
fn explicit_self_rbs_return_in_condition_1394() {
    let src = b"class W
  def go
    c = nil
    c = 1 if self.one
    c.succ
  end

  def self.go
    c = nil
    c = 1 if self.one
    c.succ
  end
end
";
    let diags = run_with_project_sig("silent", SIG, src);
    assert!(diags.is_empty(), "expected silent, got {diags:?}");

    // The receiverless spelling stays silent too.
    let implicit = b"class W
  def go
    c = nil
    c = 1 if one
    c.succ
  end
end
";
    let diags = run_with_project_sig("implicit", SIG, implicit);
    assert!(diags.is_empty(), "expected silent, got {diags:?}");
}

/// Must-still-fire controls: a declared optional return keeps its
/// `possible-nil-receiver`, a chained typo on the returned class witnesses,
/// and core `Module#name`'s `%a{implicitly-returns-nil}` optimism stays a
/// possible-nil predicate rather than folding truthy.
#[test]
fn explicit_self_controls_1394() {
    let opt = b"class W
  def go
    c = nil
    c = 1 if self.opt
    c.succ
  end
end
";
    let diags = run_with_project_sig("opt", SIG, opt);
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, vec![CALL_POSSIBLE_NIL_RECEIVER], "got {diags:?}");

    let chain = b"class W
  def go
    self.one.zork
  end
end
";
    let diags = run_with_project_sig("chain", SIG, chain);
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, vec![CALL_UNDEFINED_METHOD], "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for Integer");

    let name = b"class W
  def self.go
    c = nil
    c = 1 if self.name
    c.succ
  end
end
";
    let diags = run_with_project_sig("name", SIG, name);
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, vec![CALL_POSSIBLE_NIL_RECEIVER], "got {diags:?}");

    // Top-level explicit `self` is unmodelled (Dynamic), unlike the implicit
    // top-level spelling: the condition stays unknown and the local can be nil.
    let toplevel = b"def one = 1
c = nil
c = 1 if self.one
c.succ
";
    let diags = run_with_project_sig("toplevel", SIG, toplevel);
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, vec![CALL_POSSIBLE_NIL_RECEIVER], "got {diags:?}");
}

/// A block whose call rebinds `self` (`define_method`) keeps the port's
/// pre-existing decline: the syntax-only `call_self` cannot model its
/// instance-side self, so explicit `self.one` must not borrow the class body's
/// singleton self and invent a diagnostic the reference never emits.
#[test]
fn explicit_self_declines_inside_self_rebinding_blocks_1394() {
    let rbs = "\
class W
  def self.one: () -> nil
  def one: () -> Integer
end
";
    let src = b"class W
  define_method(:go) { c = nil; c = 1 if self.one; c.succ }
end
";
    let diags = run_with_project_sig("define-method", rbs, src);
    assert!(diags.is_empty(), "expected silent, got {diags:?}");

    // An ordinary block preserves the enclosing method's self, so the
    // instance answer still applies.
    let ordinary = b"class W
  def go
    [1].each { self.one.zork }
  end
end
";
    let diags = run_with_project_sig("ordinary-block", rbs, ordinary);
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, vec![CALL_UNDEFINED_METHOD], "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for Integer");
}
