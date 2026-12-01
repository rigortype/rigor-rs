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
