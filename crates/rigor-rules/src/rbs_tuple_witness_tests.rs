use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

fn run(src: &[u8]) -> Vec<Diagnostic> {
    let ast = lower(&parse(src));
    let mut interner = Interner::new();
    let index = CoreIndex::new();
    analyze(&ast, &mut interner, &index)
}

/// MultiWrite substrate Slice 2 — the fixture-68 chain end to end:
/// `Process.wait2`'s RBS tuple return types per position, the Slice-1 binder
/// distributes it across the multi-write targets, and the ADR-0042 QUALIFIED
/// surface witnesses the typo on the RBS-only `Process::Status` class. Message
/// and position are byte-identical to the oracle
/// (`harness/snapshots/68_nested_stdlib_singleton.json`, 40:8).
#[test]
fn multi_write_tuple_slot_witnesses_on_a_nested_rbs_class() {
    let src = b"_pid, status = Process.wait2\nstatus.frobnicate\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d.message, "undefined method `frobnicate' for Process::Status");
    assert_eq!(d.receiver_type.as_deref(), Some("Process::Status"));
    assert_eq!(&src[d.start_offset..d.end_offset], b"frobnicate");
}

/// The other half of the witness: a REAL method on the same class is silent
/// (the qualified surface resolves `exited?`, and its ancestry is complete).
#[test]
fn a_real_method_on_the_tuple_slot_is_silent() {
    let diags = run(b"_pid, status = Process.wait2\nstatus.exited?\n");
    assert!(diags.is_empty(), "expected silence, got {diags:?}");
    // The FIRST slot is a plain core Integer and witnesses/stays silent the
    // usual way.
    assert!(run(b"pid, _s = Process.wait2\npid.succ\n").is_empty());
    assert_eq!(run(b"pid, _s = Process.wait2\npid.frobnicate\n").len(), 1);
}

/// FP REGRESSION (measured 2026-07-25, PROBE not corpus), re-read for
/// rigor-rs#288. `segments` is a real `Gem::Version` method declared only in
/// `rubygems_extras.rbs`, vendored since 2026-07-31, so the ORACLE IS SILENT
/// on it and the port must stay silent too. The declaration-only restriction
/// that once kept the whole arm off source-named nested classes is lifted
/// for `::` names (#123's holes closed in PR #126), so a typo on the same
/// class now witnesses as it does on the oracle (probed: `frobnicate' for
/// Gem::Version` on both engines).
#[test]
fn a_source_named_qualified_gem_class_witnesses_like_the_oracle() {
    assert!(
        run(b"g = Gem::Version.new(\"1.0\")\ng.segments\n").is_empty(),
        "an extras-only method on a source-named nested gem class must stay silent"
    );
    let typo = run(b"Gem::Version.new(\"1.0\").frobnicate\n");
    assert_eq!(typo.len(), 1, "a typo on it witnesses, as on the oracle: {typo:?}");
    assert!(typo[0].message.contains("for Gem::Version"), "{typo:?}");
    // The declaration-only twin still witnesses.
    assert_eq!(run(b"_pid, status = Process.wait2\nstatus.frobnicate\n").len(), 1);
}

/// An INSTANCE tuple return witnesses through the same mint
/// (`String#partition -> [String, String, String]`). Oracle-checked: the
/// reference fires at each of these positions too (it renders the pinned
/// values, rigor-rs the class — same rule/line/column).
#[test]
fn instance_tuple_return_slots_witness() {
    let diags = run(b"a, b, c = \"x-y\".partition(\"-\")\na.frobnicate\nb.upcase\nc.frobnicate\n");
    assert_eq!(diags.len(), 2, "expected two typo diagnostics, got {diags:?}");
    assert!(diags.iter().all(|d| d.message.contains("for String")));
}

/// rigor-rs#288: a source-read namespaced bundled class witnesses a typo,
/// as on the oracle (`for Digest::SHA256` / `for JSON::ParserError`), while
/// a real method (an inherited `Digest::Instance#hexdigest`) stays silent.
#[test]
fn a_source_read_namespaced_bundled_class_witnesses() {
    let d = run(b"require \"digest\"\nDigest::SHA256.new.spni\n");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "undefined method `spni' for Digest::SHA256");
    assert!(run(b"require \"digest\"\nDigest::SHA256.new.hexdigest(\"x\")\n").is_empty());
    let d = run(b"require \"json\"\nJSON::ParserError.new.spni\n");
    assert_eq!(d.len(), 1, "{d:?}");
}

/// rigor-rs#288: Ruby resolves only a qualified path's HEAD lexically, so a
/// nested project `Digest` makes `Digest::SHA256` inside `Foo` the project's
/// class — the oracle is silent. A `::`-rooted read names the root and
/// still witnesses.
#[test]
fn a_lexically_shadowed_head_does_not_mint_the_bundled_class() {
    let shadowed = b"require \"digest\"\nmodule Foo\n  module Digest\n    class SHA256\n    end\n  end\n  def self.m = Digest::SHA256.new.spni\nend\n";
    assert!(run(shadowed).is_empty(), "{:?}", run(shadowed));
    let rooted = b"require \"digest\"\nmodule Foo\n  module Digest\n    class SHA256\n    end\n  end\n  def self.m = ::Digest::SHA256.new.spni\nend\n";
    assert_eq!(run(rooted).len(), 1);
}

/// rigor-rs#288: the may-answer silencers walk a namespaced class's
/// QUALIFIED ancestors (`Object` included) and a same-file project `def` on
/// any RBS ancestor answers — `String` included, a master FP before.
#[test]
fn project_answers_on_rbs_ancestors_silence_the_witness() {
    for src in [
        &b"require \"digest\"\nmodule M\n  def spni = 1\nend\nObject.include(M)\nDigest::SHA256.new.spni\n"[..],
        b"require \"digest\"\nmodule Kernel\n  def spni = 1\nend\nDigest::SHA256.new.spni\n",
        b"require \"digest\"\nmodule Digest\n  class Base\n    def spni = 1\n  end\nend\nDigest::SHA256.new.spni\n",
        b"module Comparable\n  def spni = 1\nend\nString.new.spni\n",
    ] {
        let d = run(src);
        assert!(d.is_empty(), "{}: {d:?}", String::from_utf8_lossy(src));
    }
    // Control: the def answers only its own name.
    assert_eq!(run(b"module Kernel\n  def spni = 1\nend\nString.new.zzz\n").len(), 1);
}

/// rigor-rs#288 / upstream #2975 `record_constant_define_method`:
/// `Other.define_method(:x)` defines `Other#x` wherever it is written. An
/// unrelated class's definer answers nothing.
#[test]
fn a_constant_receiver_define_method_files_the_name_on_the_receiver() {
    assert!(run(b"String.define_method(:spni) { 1 }\nString.new.spni\n").is_empty());
    assert!(run(b"require \"digest\"\nDigest::Base.define_method(:spni) { 1 }\nDigest::SHA256.new.spni\n").is_empty());
    assert_eq!(run(b"String.define_method(:spni) { 1 }\nString.new.zzz\n").len(), 1);
    assert_eq!(
        run(b"require \"digest\"\nDigest::MD5.define_method(:spni) { 1 }\nDigest::SHA256.new.spni\n").len(),
        1
    );
}

/// rigor-rs#288 review round 1: a qualified name project `sig/` only
/// REFERENCES (never declares) is a synthesized stub, `Dynamic[top]` on the
/// reference (`synthesized_stub_receiver?`), so the qualified arm must not
/// witness against its empty entry — `Arel::Table.new(:x)[:y]` fired on
/// gitlab-foss. A real bundled class beside it still witnesses.
#[test]
fn a_synthesized_stub_receiver_is_not_witnessed() {
    let dir = std::env::temp_dir().join(format!("rigor_i288_stub_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("foo.rbs"),
        "class Foo\n  def t: () -> Zzz::Qqq\n  def v: () -> Arel::Table\n  def w: (Ppp::Rrr) -> void\nend\n",
    )
    .unwrap();
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let run_p = |src: &[u8]| analyze(&lower(&parse(src)), &mut Interner::new(), &index);
    for src in [
        &b"Zzz::Qqq.new.spni\n"[..],
        b"Foo.new.t.spni\n",
        b"Ppp::Rrr.new.spni\n",
        b"Arel::Table.new(:x)[:y]\n",
        b"x = rand > 0.5 ? Foo.new.t : 1\nx.spni\n",
    ] {
        let d = run_p(src);
        assert!(d.is_empty(), "{}: {d:?}", String::from_utf8_lossy(src));
    }
    assert_eq!(run_p(b"require \"digest\"\nDigest::SHA256.new.spni\n").len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1280: a namespaced type project `sig/` only REFERENCES is a
/// synthesized stub, and the reference declines it on the SINGLETON side too
/// (`synthesized_stub_receiver?` via `unbounded_receiver_surface?` /
/// `try_synthesized_stub_type`). `Google::Protobuf::Any.pack` fired
/// `for singleton(Google::Protobuf::Any)` on the port where the oracle is
/// silent. A DECLARED namespaced class beside the stub still witnesses on both
/// sides, so the gate is the stub set, not the `::` spelling.
#[test]
fn a_synthesized_stub_singleton_receiver_is_not_witnessed() {
    let dir = std::env::temp_dir().join(format!("rigor_i1280_stub_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("foo.rbs"),
        "class X\n  def a: () -> Ns::Missing\n  def b: () -> Missing\nend\n\
         module Ns\n  class Declared\n    def self.k: () -> Integer\n  end\nend\n",
    )
    .unwrap();
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let run_p = |src: &[u8]| analyze(&lower(&parse(src)), &mut Interner::new(), &index);
    for src in [
        &b"Ns::Missing.pack\n"[..],
        b"X.new.a.pack\n",
        b"Missing.pack\n",
        b"Ns::Missing.new.zork\n",
        b"X.new.a.zork\n",
    ] {
        let d = run_p(src);
        assert!(d.is_empty(), "{}: {d:?}", String::from_utf8_lossy(src));
    }
    // The must-still-fire controls: a DECLARED namespaced class keeps its
    // singleton witness (and its own declared method stays silent).
    assert!(run_p(b"Ns::Declared.k\n").is_empty());
    let d = run_p(b"Ns::Declared.zork\n");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d[0].message, "undefined method `zork' for singleton(Ns::Declared)");
    let d = run_p(b"Ns::Declared.new.zork\n");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "undefined method `zork' for Ns::Declared");
    let _ = std::fs::remove_dir_all(&dir);

    // The generic-wrapped reference (`Array[Ns::Missing]`) synthesizes the same
    // stub and must stay silent on the singleton read too.
    let dir = std::env::temp_dir().join(format!("rigor_i1280_stub_arr_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("foo.rbs"),
        "class X\n  def arr: () -> Array[Ns::Missing]\nend\n",
    )
    .unwrap();
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let run_p = |src: &[u8]| analyze(&lower(&parse(src)), &mut Interner::new(), &index);
    assert!(run_p(b"Ns::Missing.pack\n").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#288 review round 1 — upstream #2792 `rbs_missing_hook?`: a
/// `method_missing` the RBS declares on the class or an ancestor (other than
/// the universal `BasicObject` one) opens the surface. `Delegator` was a
/// master FP; `Nokogiri::XML::Builder` became reachable with the qualified
/// arm. A class with no such hook still witnesses.
#[test]
fn an_rbs_declared_method_missing_silences_the_witness() {
    for src in [
        &b"require \"nokogiri\"\nb = Nokogiri::XML::Builder.new(encoding: \"UTF-8\")\nb.root do\n  b.name \"x\"\nend\n"[..],
        b"require \"nokogiri\"\nNokogiri::HTML::Builder.new.foo\n",
        b"require \"delegate\"\nSimpleDelegator.new(1).spni\n",
    ] {
        let d = run(src);
        assert!(d.is_empty(), "{}: {d:?}", String::from_utf8_lossy(src));
    }
    assert_eq!(run(b"require \"nokogiri\"\nNokogiri::XML::Document.new.spni\n").len(), 1);
    assert_eq!(run(b"Object.new.spni\n").len(), 1, "the universal BasicObject hook opens nothing");
}

/// rigor-rs#817: the reference reaches the top-level spelling only after
/// `Module.nesting`, the enclosing class's ancestors and (for a path) the
/// segment walk all miss. A project class any of those rungs reaches is a
/// different class, so the oracle stays silent on every row below.
#[test]
fn a_preempted_toplevel_spelling_does_not_mint_the_bundled_class() {
    for src in [
        // Head shadowed through an included module.
        &b"require \"digest\"\nmodule Lib\n  module Digest\n    class SHA256\n    end\n  end\nend\nclass Foo\n  include Lib\n  def m = Digest::SHA256.new.spni\nend\n"[..],
        // ... and through a superclass, singleton read included.
        b"require \"digest\"\nclass Base\n  module Digest\n    class SHA256\n    end\n  end\nend\nclass Foo < Base\n  def m = Digest::SHA256.new.spni\n  def n = Digest::SHA256.spni\nend\n",
        // A compact header synthesizes `Foo::Digest`.
        b"require \"digest\"\nclass Foo::Digest::SHA256\nend\nmodule Foo\n  def self.m = Digest::SHA256.new.spni\nend\n",
        // The bare-name twins: an ancestor's `Logger`.
        b"module Lib\n  class Logger\n  end\nend\nclass Foo\n  include Lib\n  def m = Logger.new.spni\n  def n = Logger.spni\nend\n",
        b"class Base\n  class Logger\n  end\nend\nclass Bar < Base\n  def m = Logger.new.spni\n  def n = Logger.spni\nend\n",
        // A foreign head owner whose ancestor holds the tail.
        b"require \"digest\"\nclass Base\n  class SHA256\n  end\nend\nmodule Foo\n  class Digest < Base\n  end\n  def self.m = Digest::SHA256.new.spni\nend\n",
    ] {
        let d = run(src);
        assert!(d.is_empty(), "{}: {d:?}", String::from_utf8_lossy(src));
    }
}

/// rigor-rs#817: a class guard narrows through the same ladder, minus the
/// whole-name ancestor rung (`resolve_class_name_lexically`). A path whose
/// head an ancestor owns narrows to that other class (silent), while a bare
/// `when Logger` under `include Lib` still narrows to the bundled `Logger`
/// on both engines.
#[test]
fn a_preempted_guard_operand_does_not_narrow_to_the_bundled_class() {
    for src in [
        &b"require \"digest\"\nmodule Foo\n  module Digest\n    class SHA256\n    end\n  end\n  def self.m(x)\n    case x\n    when Digest::SHA256 then x.spni\n    end\n    x.spni if x.is_a?(Digest::SHA256)\n  end\nend\n"[..],
        b"require \"digest\"\nmodule Lib\n  module Digest\n    class SHA256\n    end\n  end\nend\nclass Foo\n  include Lib\n  def m(x)\n    case x\n    when Digest::SHA256 then x.spni\n    end\n    x.spni if x.is_a?(Digest::SHA256)\n  end\nend\n",
    ] {
        let d = run(src);
        assert!(d.is_empty(), "{}: {d:?}", String::from_utf8_lossy(src));
    }
    let bare = run(b"module Lib\n  class Logger\n  end\nend\nclass Foo\n  include Lib\n  def m(x)\n    case x\n    when Logger then x.spni\n    end\n  end\nend\n");
    assert_eq!(bare.len(), 1, "{bare:?}");
    assert_eq!(bare[0].message, "undefined method `spni' for Logger");
    // The guard walk's last segment accepts a class only: a value tail
    // under the ancestor head does not stop it (review finding, #1135).
    let value_tail = run(b"require \"digest\"\nmodule Lib\n  module Digest\n    SHA256 = 1\n  end\nend\nclass Foo\n  include Lib\n  def m(x)\n    x.spni if x.is_a?(Digest::SHA256)\n  end\nend\n");
    assert_eq!(value_tail.len(), 1, "{value_tail:?}");
    assert_eq!(value_tail[0].message, "undefined method `spni' for Digest::SHA256");
}

/// rigor-rs#817: a head that names a project namespace, or only a value,
/// does not stop the read when the tail is missing there. The walk misses
/// and the top level answers, so the oracle fires `for Digest::SHA256`.
#[test]
fn a_head_owner_without_the_tail_falls_to_the_toplevel_class() {
    for src in [
        &b"require \"digest\"\nmodule Foo\n  module Digest\n  end\n  def self.m = Digest::SHA256.new.spni\nend\n"[..],
        b"require \"digest\"\nmodule Foo\n  class Digest\n  end\n  def self.m = Digest::SHA256.new.spni\nend\n",
        b"require \"digest\"\nmodule Foo\n  Digest = Object\n  def self.m = Digest::SHA256.new.spni\nend\n",
        b"require \"digest\"\nmodule Lib\n  module Digest\n  end\nend\nclass Foo\n  include Lib\n  def m = Digest::SHA256.new.spni\nend\n",
    ] {
        let d = run(src);
        assert_eq!(d.len(), 1, "{}: {d:?}", String::from_utf8_lossy(src));
        assert_eq!(d[0].message, "undefined method `spni' for Digest::SHA256");
    }
}
