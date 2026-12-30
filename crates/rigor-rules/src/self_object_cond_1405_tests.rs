use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};

fn run(src: &[u8]) -> Vec<Diagnostic> {
    let ast = lower(&parse(src));
    let mut interner = rigor_types::Interner::new();
    let index = CoreIndex::new();
    analyze(&ast, &mut interner, &index)
}

fn run_with_sig(label: &str, rbs: &str, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-self-object-1405-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sig")).expect("temp sig dir");
    std::fs::write(dir.join("sig/t.rbs"), rbs).expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = rigor_types::Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

fn ids(diags: &[Diagnostic]) -> Vec<&str> {
    diags.iter().map(|d| d.rule_id).collect()
}

fn cond(expr: &str) -> String {
    format!("class Q\n  def go\n    c = nil\n    c = 1 if {expr}\n    c.succ\n  end\nend\n")
}

/// rigor-rs#1405: Object/Kernel methods on `self` in a class with no `sig/`
/// are truthy (or a concrete return), so the nil assignment is unconditional
/// and `c.succ` stays silent. Both spellings, a singleton method, and a module.
#[test]
fn undeclared_self_object_methods_silence_the_condition() {
    for expr in [
        "self.freeze",
        "self.dup",
        "self.itself",
        "self.hash",
        "self.object_id",
        "self.inspect",
        "self.tap { }",
        "self.methods",
        "self.singleton_class",
        "freeze",
        "inspect",
    ] {
        let diags = run(cond(expr).as_bytes());
        assert!(diags.is_empty(), "{expr}: expected silent, got {diags:?}");
    }

    let singleton = b"class Q
  def self.go
    c = nil
    c = 1 if self.freeze
    c.succ
  end
end
";
    assert!(run(singleton).is_empty(), "def self.go");

    let module = b"module M
  def go
    c = nil
    c = 1 if self.freeze
    c.succ
  end
end
";
    assert!(run(module).is_empty(), "module");
}

/// The self-returners stay silent on an unknown method. Concrete returns
/// witness the chained typo on the class the reference names.
#[test]
fn undeclared_self_object_method_chains() {
    for expr in [
        "self.freeze.zork",
        "self.dup.zork",
        "self.itself.zork",
        "self.tap { }.zork",
        "self.singleton_class.nope",
    ] {
        let src = format!("class Q\n  def go\n    {expr}\n  end\nend\n");
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "{expr}: expected silent, got {diags:?}");
    }

    let cases = [
        ("self.inspect.nope", "undefined method `nope' for String"),
        ("inspect.nope", "undefined method `nope' for String"),
        ("self.hash.nope", "undefined method `nope' for Integer"),
        ("self.object_id.nope", "undefined method `nope' for Integer"),
        (
            "self.methods.nope",
            "undefined method `nope' for Array[Symbol]",
        ),
        (
            "self.freeze.to_s.nope",
            "undefined method `nope' for String",
        ),
        ("self.dup.to_s.nope", "undefined method `nope' for String"),
        (
            "self.tap { }.to_s.nope",
            "undefined method `nope' for String",
        ),
        (
            "self.singleton_class.to_s.nope",
            "undefined method `nope' for String",
        ),
        ("self.itself.nil?.nope", "undefined method `nope' for false"),
        (
            "self.singleton_class.nil?.nope",
            "undefined method `nope' for false",
        ),
    ];
    for (expr, message) in cases {
        let src = format!("class Q\n  def go\n    {expr}\n  end\nend\n");
        let diags = run(src.as_bytes());
        assert_eq!(
            ids(&diags),
            vec![CALL_UNDEFINED_METHOD],
            "{expr}: {diags:?}"
        );
        assert_eq!(diags[0].message, message, "{expr}");
    }

    // `self.freeze.nil?` is false, so the assignment does not run and the
    // condition is not a possible-nil receiver. The reference then reports
    // UM `succ` for nil; a nil local's `succ` is silent on the port today
    // (`c = nil; c.succ` in this shape), which this slice does not move.
    let nil_q = run(cond("self.freeze.nil?").as_bytes());
    assert!(
        nil_q.iter().all(|d| d.rule_id != CALL_POSSIBLE_NIL_RECEIVER),
        "nil? must not stay a possible-nil condition, got {nil_q:?}"
    );

    // The reference's `singleton_class.name` hop is String. This slice leaves
    // it silent; it must not become `undefined-method` for `Class`.
    let name = run(b"class Q\n  def go\n    self.singleton_class.name.nope\n  end\nend\n");
    assert!(
        name.iter()
            .all(|d| d.message != "undefined method `nope' for Class"),
        "must not witness Class, got {name:?}"
    );
    assert!(name.is_empty(), "name hop stays silent, got {name:?}");
}

/// A source `def freeze = nil` does not veto Kernel. A project RBS
/// declaration does, and so does a macro definer (a Kernel `.to_s` there is
/// a false positive).
#[test]
fn source_def_does_not_veto_rbs_and_macros_do() {
    let source = b"class Q
  def freeze = nil
  def go
    c = nil
    c = 1 if self.freeze
    c.succ
    self.freeze.to_s.nope
  end
end
";
    let diags = run(source);
    assert_eq!(ids(&diags), vec![CALL_UNDEFINED_METHOD], "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for String");

    let sig = b"class S
  def go
    c = nil
    c = 1 if self.freeze
    c.succ
  end
end
";
    let diags = run_with_sig("freeze-nil", "class S\n  def freeze: () -> nil\nend\n", sig);
    let rules = ids(&diags);
    assert!(
        rules.contains(&FLOW_ALWAYS_TRUTHY_CONDITION),
        "sig must stay falsey, got {diags:?}"
    );
    assert!(
        diags
            .iter()
            .all(|d| d.rule_id != CALL_POSSIBLE_NIL_RECEIVER),
        "sig must not fall through to PNR, got {diags:?}"
    );

    let one = b"class W
  def go
    c = nil
    c = 1 if self.one
    c.succ
    self.one.zork
  end
end
";
    let diags = run_with_sig(
        "one",
        "class W\n  def one: () -> Integer\n  def self.one: () -> Integer\nend\n",
        one,
    );
    assert_eq!(ids(&diags), vec![CALL_UNDEFINED_METHOD], "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for Integer");

    for src in [
        &b"class Q\n  define_method(:freeze) { nil }\n  def go\n    self.freeze.to_s.nope\n  end\nend\n"[..],
        &b"class Q\n  attr_reader :freeze\n  def go\n    self.freeze.to_s.nope\n  end\nend\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "macro must stay silent, got {diags:?}");
    }
}

/// Rows this slice must not move: `self.name` stays a possible nil, a
/// non-empty arg list stays declined, a self-rebinding block stays declined,
/// and a toplevel `def freeze = nil` no longer answers explicit `self.freeze`
/// (#1403) while the receiverless spelling still binds it.
#[test]
fn object_method_fallback_does_not_move_controls() {
    let name = run(cond("self.name").as_bytes());
    assert_eq!(ids(&name), vec![CALL_POSSIBLE_NIL_RECEIVER], "{name:?}");

    let one = run(b"1.nope\n");
    assert_eq!(ids(&one), vec![CALL_UNDEFINED_METHOD], "{one:?}");
    assert_eq!(one[0].message, "undefined method `nope' for 1");

    let bare = run(b"class Q\n  def go\n    c = nil\n    c.succ\n  end\nend\n");
    assert!(
        bare.is_empty(),
        "bare nil succ stays today's silent, got {bare:?}"
    );

    let arity = run(cond("self.freeze(1)").as_bytes());
    assert_eq!(ids(&arity), vec![CALL_POSSIBLE_NIL_RECEIVER], "{arity:?}");

    let rebind = run(b"class Q\n  define_method(:go) { self.freeze.to_s.nope }\nend\n");
    assert!(
        rebind.is_empty(),
        "rebinding block stays declined, got {rebind:?}"
    );

    let explicit = b"def freeze = nil
class Q
  def go
    c = nil
    c = 1 if self.freeze
    c.succ
  end
end
";
    let diags = run(explicit);
    assert!(
        diags.is_empty(),
        "toplevel literal must not answer explicit self.freeze (#1403), got {diags:?}"
    );

    let receiverless = b"def freeze = nil
class Q
  def go
    c = nil
    c = 1 if freeze
    c.succ
  end
end
";
    let diags = run(receiverless);
    assert!(
        diags
            .iter()
            .any(|d| d.rule_id == FLOW_ALWAYS_TRUTHY_CONDITION),
        "toplevel literal must still answer receiverless freeze, got {diags:?}"
    );
}

fn in_class(header: &str, body: &str) -> Vec<Diagnostic> {
    let src = format!("{header}\n  def go\n    {body}\n  end\nend\n");
    run(src.as_bytes())
}

/// A core ancestor that declares the name with a return naming itself
/// (`String#inspect: () -> String`) declines. A self-return stays truthy
/// but must not answer `.to_s` as String. `Array` and `StandardError` do
/// not mention themselves in those returns, so the Kernel answer stands.
#[test]
fn core_ancestor_declines_a_return_that_names_itself() {
    for expr in ["self.inspect.nope", "inspect.nope"] {
        let diags = in_class("class Q < String", expr);
        assert!(diags.is_empty(), "{expr}: expected silent, got {diags:?}");
    }
    for expr in [
        "self.dup.to_s.nope",
        "dup.to_s.nope",
        "self.itself.to_s.nope",
        "itself.to_s.nope",
        "self.tap { }.to_s.nope",
        "tap { }.to_s.nope",
        "self.freeze.to_s.nope",
        "freeze.to_s.nope",
    ] {
        let diags = in_class("class Q < String", expr);
        assert!(diags.is_empty(), "{expr}: expected silent, got {diags:?}");
    }

    for expr in ["self.inspect", "inspect"] {
        let diags = in_class(
            "class Q < String",
            &format!("c = nil\n    c = 1 if {expr}\n    c.succ"),
        );
        assert_eq!(
            ids(&diags),
            vec![CALL_POSSIBLE_NIL_RECEIVER],
            "{expr}: {diags:?}"
        );
    }

    // Not a decline: the return does not name the ancestor.
    let hash = in_class("class Q < String", "self.hash.nope");
    assert_eq!(ids(&hash), vec![CALL_UNDEFINED_METHOD], "{hash:?}");
    assert_eq!(hash[0].message, "undefined method `nope' for Integer");

    let array_inspect = in_class("class Q < Array", "self.inspect.nope");
    assert_eq!(
        ids(&array_inspect),
        vec![CALL_UNDEFINED_METHOD],
        "{array_inspect:?}"
    );
    assert_eq!(
        array_inspect[0].message,
        "undefined method `nope' for String"
    );

    let error = in_class("class Q < StandardError", "self.dup.to_s.nope");
    assert_eq!(ids(&error), vec![CALL_UNDEFINED_METHOD], "{error:?}");
    assert_eq!(error[0].message, "undefined method `nope' for String");
}

/// A project superclass's own RBS declaration outranks the Kernel fallback.
#[test]
fn project_ancestor_rbs_outranks_object_fallback() {
    let src = b"class P
end
class Q < P
  def go
    self.freeze.to_s.nope
    c = nil
    c = 1 if self.freeze
    c.succ
  end
end
";
    let diags = run_with_sig("anc", "class P\n  def freeze: () -> Integer\nend\n", src);
    assert!(
        diags.iter().all(|d| d.message != "undefined method `nope' for String"),
        "ancestor sig must not become Kernel to_s, got {diags:?}"
    );
    assert!(
        diags.iter().any(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER),
        "ancestor sig condition must stay a possible nil, got {diags:?}"
    );

    let nil = b"class P
end
class Q < P
  def go
    self.freeze.to_s.nope
  end
end
";
    let diags = run_with_sig("anc-nil", "class P\n  def freeze: () -> nil\nend\n", nil);
    assert!(
        diags.is_empty() || diags.iter().all(|d| !d.message.contains("for String")),
        "nil ancestor must not answer Kernel to_s, got {diags:?}"
    );
}
