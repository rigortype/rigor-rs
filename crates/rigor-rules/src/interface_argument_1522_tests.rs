//! Issue #1522 (upstream #3597) — project-authored interface parameters and
//! the `UndefinedMethod.reports_call?` gate.

use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

const RBS: &str = "\
interface _Closable
  def close: () -> void
end

interface _Sized
  def size: () -> Integer
end

type closable = _Closable

class Window
  def shut: (_Closable x) -> void
  def shut_opt: (_Closable? x) -> void
  def shut_union: (_Closable | String x) -> void
  def shut_union_class_first: (String | _Closable x) -> void
  def shut_union_project: (_Closable | _Sized x) -> void
  def shut_opt_union: ((_Closable | _Sized)? x) -> void
  def shut_multi: (_Closable x) -> void
                | (_Closable x, Integer n) -> void
  def shut_alias: (closable x) -> void
  def shut_core: (_ToStr x) -> void
  def take_str: (String x) -> void
end

class Door
  def close: () -> void
end

class Dog
  def bark: () -> String
end
";

fn run(label: &str, rbs: &str, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-interface-1522-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("iface.rbs"), rbs).expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

fn argument_mismatches(label: &str, src: &[u8]) -> Vec<String> {
    run(label, RBS, src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .map(|d| d.message)
        .collect()
}

#[test]
fn project_interface_parameter_fires_for_alone_optional_and_union() {
    assert_eq!(
        argument_mismatches("alone", b"Window.new.shut(1)\n"),
        ["argument type mismatch at parameter `x' of `shut' on Window: expected _Closable, got 1"]
    );
    assert_eq!(
        argument_mismatches("optional", b"Window.new.shut_opt(1)\n"),
        ["argument type mismatch at parameter `x' of `shut_opt' on Window: expected _Closable?, got 1"]
    );
    assert_eq!(
        argument_mismatches("union", b"Window.new.shut_union(1)\n"),
        ["argument type mismatch at parameter `x' of `shut_union' on Window: expected _Closable | ::String, got 1"]
    );
}

#[test]
fn interface_labels_keep_the_leading_colons_after_the_first_union_member() {
    assert_eq!(
        argument_mismatches("union-class-first", b"Window.new.shut_union_class_first(1)\n"),
        ["argument type mismatch at parameter `x' of `shut_union_class_first' on Window: expected String | ::_Closable, got 1"]
    );
    assert_eq!(
        argument_mismatches("union-project", b"Window.new.shut_union_project(Object.new)\n"),
        ["argument type mismatch at parameter `x' of `shut_union_project' on Window: expected _Closable | ::_Sized, got Object"]
    );
    assert_eq!(
        argument_mismatches("opt-union", b"Window.new.shut_opt_union(Object.new)\n"),
        ["argument type mismatch at parameter `x' of `shut_opt_union' on Window: expected (::_Closable | ::_Sized)?, got Object"]
    );
}

#[test]
fn controls_stay_silent_for_project_class_alias_core_interface_and_respond_to_missing() {
    assert!(argument_mismatches("door", b"Window.new.shut(Door.new)\n").is_empty());
    assert!(argument_mismatches("alias", b"Window.new.shut_alias(1)\n").is_empty());
    assert!(argument_mismatches("core", b"Window.new.shut_core(1)\n").is_empty());
    assert!(
        argument_mismatches(
            "method-missing",
            b"class Integer\n  def method_missing(name, *args); end\nend\nWindow.new.shut(1)\n"
        )
        .is_empty()
    );
    assert!(argument_mismatches("project-def", b"class Integer\n  def close; end\nend\nWindow.new.shut(1)\n").is_empty());
}

#[test]
fn nil_stays_on_the_nil_channel() {
    assert_eq!(
        argument_mismatches("nil", b"Window.new.shut(nil)\n"),
        ["argument type mismatch at parameter `x' of `shut' on Window: expected _Closable, got nil"]
    );
    assert!(argument_mismatches("optional-nil", b"Window.new.shut_opt(nil)\n").is_empty());
}

#[test]
fn multi_overload_interface_arm_applies_the_reports_call_gate() {
    assert_eq!(
        argument_mismatches("control", b"Window.new.shut_multi(1)\n"),
        ["argument type mismatch at `shut_multi' on Window: expected _Closable, got 1"]
    );
    assert!(
        argument_mismatches(
            "def",
            b"class Integer\n  def close; end\nend\nWindow.new.shut_multi(1)\n"
        )
        .is_empty()
    );
    assert!(
        argument_mismatches(
            "method-missing",
            b"class Integer\n  def method_missing(name, *args); end\nend\nWindow.new.shut_multi(1)\n"
        )
        .is_empty()
    );
}

#[test]
fn singleton_local_def_exempts_the_argument() {
    assert!(
        argument_mismatches(
            "singleton-local",
            b"d = Dog.new\ndef d.close = 1\nWindow.new.shut(d)\n"
        )
        .is_empty()
    );
    // The nearby fresh instance still fires.
    assert_eq!(
        argument_mismatches("fresh", b"Window.new.shut(Dog.new)\n"),
        ["argument type mismatch at parameter `x' of `shut' on Window: expected _Closable, got Dog"]
    );
}

#[test]
fn non_interface_string_parameter_keeps_its_existing_faithful_channel() {
    assert_eq!(
        argument_mismatches("take-str", b"Window.new.take_str(1)\n"),
        ["argument type mismatch at parameter `x' of `take_str' on Window: expected String, got 1"]
    );
}
