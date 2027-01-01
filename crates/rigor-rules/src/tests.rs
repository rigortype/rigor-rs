use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse, LoweredAst};
use rigor_types::{Interner, Scalar, Type};

fn run(src: &[u8]) -> Vec<Diagnostic> {
    let ast = lower(&parse(src));
    let mut interner = Interner::new();
    let index = CoreIndex::new();
    analyze(&ast, &mut interner, &index)
}

#[test]
fn flags_typo_method_on_string_literal() {
    let src = b"s = \"Hello\"\ns.lenght\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1);
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d.message, "undefined method `lenght' for \"Hello\"");
    // Severity must be Error for undefined-method.
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.source_family, "builtin");
    // receiver_type matches the reference's rendering: the literal value
    // `"Hello"` (with surrounding double quotes), not the bare class name.
    assert_eq!(d.receiver_type.as_deref(), Some("\"Hello\""));
    assert_eq!(d.method_name.as_deref(), Some("lenght"));
    // The span must cover exactly `lenght`.
    assert_eq!(&src[d.start_offset..d.end_offset], b"lenght");
}

/// rigor-rs#292: a quoted symbol with an escape pins Prism's raw `value`
/// (`symbol_type_for`), not `unescaped`, so the witness inspects the source
/// spelling. A nearby unescaped ident still fires.
#[test]
fn escaped_symbol_witness_pins_raw_source_bytes() {
    let src = b"[:\"a\\nb\"].frob\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `frob' for [:\"a\\\\nb\"]");

    let src = b":\"\\x41\".frob\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `frob' for :\"\\\\x41\"");

    let src = b"{:\"a\\nb\" => 1}.frob\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "undefined method `frob' for { :\"a\\\\nb\" => 1 }"
    );

    let src = b"[:foo].frob\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `frob' for [:foo]");
}

/// Census mechanism 1: an `is_a?`-narrowed Dynamic local witnesses
/// `call.undefined-method` against the narrowed class, rendered as the
/// plain class name (`for Hash`) — and ONLY undefined-method (a narrowed
/// receiver never feeds wrong-arity/ATM in this slice).
#[test]
fn narrowed_local_witnesses_undefined_method() {
    let src =
        b"def f(value)\n  if value.is_a?(Hash)\n    value.frobnicate_zzz\n  end\nend\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d.message, "undefined method `frobnicate_zzz' for Hash");
    assert_eq!(d.receiver_type.as_deref(), Some("Hash"));
    assert_eq!(&src[d.start_offset..d.end_offset], b"frobnicate_zzz");
}

/// rigor-rs#640: a top-level local whose only loop-body write sits in the
/// DEAD arm of an `if` pinned decided in the pass env (`s = (if d then 2
/// else w = "x"; 3 end)` on a pinned `d`) converges through the loop
/// fixpoint, and the cap pass — forced by `y = [y]`'s growth — lifts the
/// pin to the widened CLASS, exactly the reference's `BodyFixpoint` cap
/// answer (oracle-probed): `w.zz` fires `for Integer`, and the String-seeded
/// twin fires `for String`. Pre-fix, the dead-arm write spoiled the pass,
/// the fixpoint declined to the structural cap, and both rows were silent.
#[test]
fn loop_dead_if_arm_write_widens_to_class_at_cap() {
    let src = b"c = gets\nd = 1\nw = 1\ny = nil\nwhile c\n  s = (if d then 2 else w = \"x\"; 3 end)\n  y = [y]\nend\nw.zz\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d.message, "undefined method `zz' for Integer");
    assert_eq!(&src[d.start_offset..d.end_offset], b"zz");

    let src = b"c = gets\nd = 1\nw = \"abc\"\ny = nil\nwhile c\n  s = (if d then 2 else w = 1; 3 end)\n  y = [y]\nend\nw.zz\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zz' for String");
}

/// CARRIER FIDELITY (docs/notes/20260808-narrowing-carrier-fidelity-fp.md),
/// END TO END. `narrow_class_other` narrows a `Dynamic`/`Top` carrier only,
/// so "we narrow only Dynamic" is a subset rule exactly while `Dynamic`
/// means the same thing on both engines — and it does not. Every source
/// below is oracle-measured SILENT on the pinned reference (fresh cwd,
/// `--no-cache`) and emitted `undefined method 'frobnicate_zzz' for Hash`
/// on master: a live violation of the sound-subset contract (ADR-0002).
#[test]
fn coarse_carrier_narrowing_is_silent_end_to_end() {
    // fp1 — the note's archetype (gitlab-foss `spec_hash = spec || {}`),
    // in the bare-statement form and in the ivar-write form.
    assert!(run(b"def f(spec)\n  h = spec || {}\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n")
        .is_empty());
    assert!(run(
        b"def f(spec)\n  h = spec || {}\n  @spec = h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"
    )
    .is_empty());
    // fp1' — the `raise`-guard early-return form of the same carrier.
    assert!(run(
        b"def f(spec)\n  h = spec || {}\n  raise ArgumentError unless h.is_a?(Hash)\n\n  h.frobnicate_zzz\nend\n"
    )
    .is_empty());
    // fp2 — a project method whose return TAIL is a `Logical`.
    assert!(run(
        b"class C\n  def config\n    c = mk\n    raise ArgumentError unless c.is_a?(Hash)\n\n    @config = c.frobnicate_zzz\n  end\n\n  def mk\n    unknown_zzz || {}\n  end\nend\n"
    )
    .is_empty());
    // The rest of the audited carriers the reference types precisely.
    for src in [
        &b"def f(cond)\n  h = while cond\n    break({})\n  end\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  h = begin\n    spec\n  rescue StandardError\n    {}\n  end\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(cond, spec)\n  h = case cond\n  when 1 then spec\n  else {}\n  end\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(cond, spec)\n  h = cond ? spec : {}\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f\n  h = (1..2)\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"class C\n  def f\n    h = self\n    h.is_a?(Hash) ? h.frobnicate_zzz : h\n  end\nend\n"[..],
        &b"def f\n  h = proc { |x| x }\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f\n  h = __method__\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  h = defined?(spec)\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
    ] {
        assert!(run(src).is_empty(), "expected silence for {:?}", String::from_utf8_lossy(src));
    }
}

/// The carrier-fidelity decline is NOT a blanket silencing: the ordinary
/// Dynamic-parameter narrowing — and every allow-listed carrier — still
/// witnesses. A decline that silenced everything would pass an FP gate too,
/// so these positive controls are what makes the gate meaningful.
#[test]
fn narrowable_carriers_still_witness_end_to_end() {
    for src in [
        // a method parameter, and a block parameter
        &b"def f(h)\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(o)\n  o.each { |h| h.is_a?(Hash) ? h.frobnicate_zzz : h }\nend\n"[..],
        // keyword / optional / rest / block parameters
        &b"def f(k: nil)\n  h = k\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(o = nil)\n  h = o\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(*a)\n  h = a\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        // `@ivar` / `$gvar` reads
        &b"def f\n  h = @x\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f\n  h = $gx\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        // a call through a narrowable receiver (plain, chained, `[]`,
        // safe-nav, block-bearing, ivar receiver)
        &b"def f(spec)\n  h = spec.unknown_zzz\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  h = spec.foo_zzz.bar_zzz\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  h = spec[0]\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  h = spec&.dup\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  h = spec.map { |x| x }\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f\n  h = @obj.foo_zzz\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        // destructuring — even off a `Logical` RHS (measured: both fire)
        &b"def f(spec)\n  a, h = spec\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f(spec)\n  a, h = (spec || {})\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        // `case`/`when` and the `raise`-guard early-return form
        &b"def f(v)\n  case v\n  when Hash\n    v.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f(spec)\n  raise ArgumentError unless spec.is_a?(Hash)\n\n  spec.frobnicate_zzz\nend\n"[..],
    ] {
        let diags = run(src);
        assert_eq!(
            diags.len(),
            1,
            "expected one undefined-method for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, "undefined method `frobnicate_zzz' for Hash");
    }
}

// --- S2: qualified-name class-narrowing witnessing -----------------------
// docs/notes/20260808-qualified-witnessing-mini-spec.md. Every row was
// measured against the pinned reference (fresh cwd, `--no-cache`, plugin
// path pinned); the probe id in each comment is the row in
// 20260808-qualified-witnessing-probes.md.

/// The witness now fires for a guard class that is NAMESPACED, or top-level
/// but outside the nine-name `CORE_CLASSES` array — the two independent
/// blockers S2 removed. The message renders the FULL resolved path.
#[test]
fn qualified_guard_class_witnesses_absence() {
    for (src, method, expect) in [
        // p1a/p1c/p1d/p1f — vendored core+stdlib namespaced classes
        (&b"def f(v)\n  return unless v.is_a?(File::Stat)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "File::Stat"),
        (&b"def f(v)\n  return unless v.is_a?(URI::HTTP)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "URI::HTTP"),
        (&b"def f(v)\n  return unless v.is_a?(Encoding::Converter)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Encoding::Converter"),
        (&b"def f(v)\n  return unless v.is_a?(Enumerator::Lazy)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Enumerator::Lazy"),
        // r8/v4 — a DEPTH-3 decl, the S0 fix's payoff
        (&b"def f(v)\n  return unless v.is_a?(Bundler::Source::Git)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Bundler::Source::Git"),
        (&b"def f(v)\n  return unless v.is_a?(Bundler::Source::Rubygems)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Bundler::Source::Rubygems"),
        // q4c — an ambiguous LEAF. (q5, the qualified MODULE twin, moved to
        // the declines below: upstream #739 retracted it in `v0.3.8`.)
        (&b"def f(v)\n  return unless v.is_a?(Random::Base)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Random::Base"),
        // q4 — NO leaf fallback: `superclass` is a `::Class` method, and
        // `Digest::Class` must not inherit it
        (&b"def f(v)\n  return unless v.is_a?(Digest::Class)\n  v.superclass\nend\n"[..], "superclass", "Digest::Class"),
        // u1/u2/u4/u5 — top-level, outside CORE_CLASSES
        (&b"def f(v)\n  return unless v.is_a?(Time)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Time"),
        (&b"def f(v)\n  return unless v.is_a?(Range)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Range"),
        (&b"def f(v)\n  return unless v.is_a?(Struct)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Struct"),
        (&b"def f(v)\n  return unless v.is_a?(Pathname)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "Pathname"),
        // p3c — a leading `::` is stripped, rendering the bare path
        (&b"def f(v)\n  return unless v.is_a?(::File::Stat)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "File::Stat"),
        // p1g/p9a/r4/r5/r3 — every composition the top-level narrowing
        // already supported behaves identically with a qualified class
        (&b"def f(v)\n  if v.is_a?(File::Stat)\n    v.frobnicate_zzz\n  end\nend\n"[..], "frobnicate_zzz", "File::Stat"),
        (&b"def f(v)\n  return unless v.instance_of?(File::Stat)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "File::Stat"),
        (&b"def f(v, c)\n  return unless c && v.is_a?(File::Stat)\n  v.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "File::Stat"),
        (&b"def f(v)\n  case v\n  when File::Stat then v.frobnicate_zzz\n  end\nend\n"[..], "frobnicate_zzz", "File::Stat"),
        // p1e/p1f — a CHAIN address (stage 3a-3) takes the same routing
        (&b"def f(h)\n  return unless h.last.is_a?(File::Stat)\n  h.last.frobnicate_zzz\nend\n"[..], "frobnicate_zzz", "File::Stat"),
    ] {
        let diags = run(src);
        assert_eq!(
            diags.len(),
            1,
            "expected one undefined-method for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(
            diags[0].message,
            format!("undefined method `{method}' for {expect}")
        );
        assert_eq!(diags[0].receiver_type.as_deref(), Some(expect));
    }
}

/// The must-STAY-SILENT half. Every row is measured silent on BOTH engines;
/// each would be a false positive if the matching gate were dropped.
#[test]
fn qualified_guard_witness_declines() {
    for src in [
        // p7a — the class's OWN method
        &b"def f(v)\n  return unless v.is_a?(File::Stat)\n  v.directory?\nend\n"[..],
        // p7c — an Object method
        &b"def f(v)\n  return unless v.is_a?(File::Stat)\n  v.frozen?\nend\n"[..],
        // q5b — an Object method on a MODULE target (RBS's implicit
        // `::Object` self-type; S1)
        &b"def f(v)\n  return unless v.is_a?(Digest::Instance)\n  v.frozen?\nend\n"[..],
        // q5 — upstream #739 / PR #741 (`3636649f`, `v0.3.8`): an
        // instance-side MODULE receiver declines outright now. The value is
        // an instance of whatever class includes the module, and that class
        // contributes an arbitrary surface, so nothing can prove a method
        // absent. Qualified and top-level spellings, and the `Class`/`Module`
        // metaclass twins from #742 / PR #743 (`23341a87`). Fixture 101.
        &b"def f(v)\n  return unless v.is_a?(Digest::Instance)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Enumerable)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Comparable)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Kernel)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f(v)\n  case v\n  when Comparable then v.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Class)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Module)\n  v.frobnicate_zzz\nend\n"[..],
        // …and the SINGLETON reads of the two metaclass constants, which the
        // reference's `unenumerable_receiver?` declines above the
        // instance/singleton split.
        &b"Class.frobnicate_zzz\n"[..],
        &b"Module.frobnicate_zzz\n"[..],
        // p7b/v2 — inherited over the AS-WRITTEN chain, through two
        // ambiguous leaves (S1)
        &b"def f(v)\n  return unless v.is_a?(Digest::SHA256)\n  v.hexdigest\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Digest::SHA256)\n  v.digest\nend\n"[..],
        // v1/v3 — an `attr_reader` on `URI::Generic`, own and inherited (S1)
        &b"def f(v)\n  return unless v.is_a?(URI::Generic)\n  v.host\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(URI::HTTP)\n  v.host\nend\n"[..],
        // q4b/v5 — own methods on a declaring class and on a gem class
        &b"def f(v)\n  return unless v.is_a?(Digest::Class)\n  v.digest\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Gem::Version)\n  v.segments\nend\n"[..],
        // p2/p2b — a class that exists nowhere, qualified and bare
        &b"def f(v)\n  return unless v.is_a?(Foo::Bar::Baz)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f(v)\n  return unless v.is_a?(Zorkmid)\n  v.frobnicate_zzz\nend\n"[..],
        // p5/q1 — an IN-SOURCE-only project class (ADR-0033 provenance),
        // namespaced and top-level
        &b"module Proj\n  class Thing\n  end\nend\ndef f(v)\n  return unless v.is_a?(Proj::Thing)\n  v.frobnicate_zzz\nend\n"[..],
        &b"class Thing\nend\ndef f(v)\n  return unless v.is_a?(Thing)\n  v.frobnicate_zzz\nend\n"[..],
        // q6 — a project REOPEN merges: its own method silences
        &b"module URI\n  class HTTP\n    def mine_zzz\n      1\n    end\n  end\nend\ndef f(v)\n  return unless v.is_a?(URI::HTTP)\n  v.mine_zzz\nend\n"[..],
        // r2 — the ELSE edge of a positive guard
        &b"def f(v)\n  if v.is_a?(File::Stat)\n    0\n  else\n    v.frobnicate_zzz\n  end\nend\n"[..],
        // r7 — a sequential DISJOINT re-guard. The reference carries the
        // first guard's `Nominal[File::Stat]` into the second, which
        // collapses it to `Bot`. rigor-rs reproduces the silence through
        // R3: the early-return propagation now re-seeds the PRE-JOIN local
        // fact, so the conflicting re-guard drops it instead of minting
        // against a wiped env.
        &b"def f(v)\n  return unless v.is_a?(File::Stat)\n  return unless v.is_a?(URI::HTTP)\n  v.frobnicate_zzz\nend\n"[..],
        // The same shape on two CORE names — a PRE-EXISTING false positive
        // (`s1_two_returns_sequential` in the next/break build note) that
        // the same re-seed closes.
        &b"def f(v)\n  return unless v.is_a?(Hash)\n  return unless v.is_a?(String)\n  v.frobnicate_zzz\nend\n"[..],
        // r3 — a SUBCLASS re-guard. The reference narrows DOWN
        // (`narrow_nominal_to_class`'s `:superclass` arm) and FIRES
        // ``… for Digest::SHA256``; rigor-rs's R3 is coarser (any
        // class change drops the fact), so this is a DECLINE — a coverage
        // gap, not a divergence in the FP direction. Recovering it needs a
        // qualified-aware `class_ordering`, deliberately out of scope (see
        // the S3 section of the mini-spec note).
        &b"def f(v)\n  return unless v.is_a?(Digest::Base)\n  return unless v.is_a?(Digest::SHA256)\n  v.frobnicate_zzz\nend\n"[..],
        // safe-nav is outside the envelope
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// The anti-over-suppression half of upstream #739/#742. Declining every
/// `Singleton` receiver, or every receiver whose guard names a module, would
/// pass the declines above and silence all four of these — which is why the
/// port keys the module half on the INSTANCE side and reads the guard's
/// RESOLVED carrier, not the guard's written name. Every row measured firing
/// on the oracle at pin `ffb456b0` (rows c4/c5/c11/x11; fixture 101).
#[test]
fn module_receiver_decline_leaves_the_enumerable_surfaces_alone() {
    for (src, expect) in [
        // c4/c5 — a namespace module's OWN singleton surface is real.
        (&b"require \"digest\"\nDigest::Instance.frobnicate_zzz\n"[..], "singleton(Digest::Instance)"),
        (&b"Comparable.frobnicate_zzz\n"[..], "singleton(Comparable)"),
        // c11 — an ordinary class singleton, the row a `Singleton`-wide
        // decline would take with it.
        (&b"String.frobnicate_zzz\n"[..], "singleton(String)"),
        // x11 — a module guard the environment can ORDER against the carrier
        // keeps the carrier's bound (`Array < Enumerable`), so the receiver
        // is `Array` and the witness stands.
        (&b"def f\n  h = Array.new\n  h.frobnicate_zzz if h.is_a?(Enumerable)\nend\n"[..], "Array"),
    ] {
        let diags = run(src);
        assert_eq!(
            diags.len(),
            1,
            "expected one undefined-method for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(diags[0].receiver_type.as_deref(), Some(expect));
    }
}

/// p6 — the other half of q6: a project reopen ADDS to the RBS surface
/// instead of replacing it, so a still-absent method still fires and
/// `constant_shadowed` must NOT be widened to reopens.
#[test]
fn project_reopen_of_a_gem_namespace_still_witnesses() {
    let src = &b"module URI\n  class HTTP\n    def mine_zzz\n      1\n    end\n  end\nend\ndef f(v)\n  return unless v.is_a?(URI::HTTP)\n  v.frobnicate_zzz\nend\n"[..];
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "undefined method `frobnicate_zzz' for URI::HTTP"
    );
}

// --- disjoint-guard suppression -----------------------------------------
// docs/notes/20260808-disjoint-guard-suppression.md. Every row below was
// measured against the pinned reference (`--no-cache`, fresh cwd); the
// probe name in each comment is the row in that note's tables.

/// SILENCED: a call whose bare-local receiver a disjoint guard collapsed to
/// `Bot` in the reference. Guard predicates, statement forms, carriers and
/// the fact's lifetime — the whole measured family.
#[test]
fn disjoint_guard_suppresses_the_guarded_local() {
    for src in [
        // the reported archetype, in each statement form (probes
        // base_disj_undefmethod, s_if, s_if_modifier, toplevel, ternary_rhs,
        // ternary_arg, s_early_return, elsif_disj)
        &b"def f\n  h = [1, 2]\n  h.is_a?(Hash) ? h.frobnicate_zzz : h\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    h.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"h = [1, 2]\nh.frobnicate_zzz if h.is_a?(Hash)\n"[..],
        &b"def f\n  h = [1, 2]\n  y = h.is_a?(Hash) ? h.frobnicate_zzz : 0\n  y\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  puts(h.is_a?(Hash) ? h.frobnicate_zzz : 0)\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  return 0 unless h.is_a?(Hash)\n  h.frobnicate_zzz\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  raise \"x\" unless h.is_a?(Hash)\n  h.frobnicate_zzz\nend\n"[..],
        &b"def f(c)\n  h = [1, 2]\n  if c\n    0\n  elsif h.is_a?(Hash)\n    h.frobnicate_zzz\n  end\nend\n"[..],
        // guard predicates: kind_of?, instance_of? (any name mismatch,
        // including a SUPERCLASS — the reference's `exact:` path), `===`
        // (probes g_kind_of, g_instance_of_disjoint, g_instance_of_super,
        // iof_nominal_super, iof_nominal_unknown, g_triple_eq, tripleeq_if)
        &b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.kind_of?(Hash)\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.instance_of?(Hash)\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.instance_of?(Enumerable)\nend\n"[..],
        &b"def f\n  h = Array.new\n  h.frobnicate_zzz if h.instance_of?(Enumerable)\nend\n"[..],
        &b"def f\n  h = Array.new\n  h.frobnicate_zzz if h.instance_of?(UnknownZzz)\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if Hash === h\n    h.frobnicate_zzz\n  end\nend\n"[..],
        // `case`/`when`, single and multi-condition (probes s_case_when,
        // case_multi_disj)
        &b"def f\n  h = [1, 2]\n  case h\n  when Hash then h.frobnicate_zzz\n  else 0\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  case h\n  when Hash, Integer then h.frobnicate_zzz\n  else 0\n  end\nend\n"[..],
        // carriers: array/hash literal (empty and not), %w, splat, a
        // mutator-widened nominal, `Array.new`, a shape-preserving chain
        // (probes x_*_disj)
        &b"def f\n  h = []\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"def f\n  h = { a: 1 }\n  h.frobnicate_zzz if h.is_a?(Array)\nend\n"[..],
        &b"def f\n  h = {}\n  h.frobnicate_zzz if h.is_a?(Array)\nend\n"[..],
        &b"def f\n  h = %w[a b]\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"def f(spec)\n  h = *spec\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"def f\n  h = []\n  h << 1\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"def f\n  h = Array.new\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"def f\n  h = Hash.new\n  h.frobnicate_zzz if h.is_a?(Array)\nend\n"[..],
        &b"def f\n  h = [1, 2].compact\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        &b"def f\n  h = [1, 2].freeze\n  h.frobnicate_zzz if h.is_a?(Hash)\nend\n"[..],
        // the fact's REACH inside the branch: a nested conditional, a nested
        // block body, a second guard on the same local, a chain hop, a
        // mutator call in between (probes nest_deep, nest_block_recv,
        // bot_into_block, bot_into_block_doend, double_guard, bot_then_match,
        // bot_after_inner, bot_after_block_call, bot_after_while,
        // bot_after_begin, bot_mutator_use)
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    if true\n      h.frobnicate_zzz\n    end\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    [1].each { h.frobnicate_zzz }\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    [1].each do |x|\n      h.frobnicate_zzz\n    end\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Enumerable)\n    if h.is_a?(Hash)\n      h.frobnicate_zzz\n    end\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    if h.is_a?(Array)\n      h.frobnicate_zzz\n    end\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    if true\n      0\n    end\n    h.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    [1].each { |x| x }\n    h.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    while false\n      0\n    end\n    h.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    begin\n      0\n    rescue\n      0\n    end\n    h.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    h.push(3)\n    h.frobnicate_zzz\n  end\nend\n"[..],
        // v0.5.1 argument floor: `Enumerable === h` hands the local to the
        // `===` call, flooring it to `Dynamic[Array[...]]` so the later
        // `frobnicate_zzz` is silent at v0.5.1. Disclosed coverage loss at
        // the v0.4.9 pin, which still fires `call.undefined-method@4:7
        // [error] undefined method `frobnicate_zzz' for [1, 2]`.
        &b"def f\n  h = [1, 2]\n  if Enumerable === h\n    h.frobnicate_zzz\n  end\nend\n"[..],
        // S3 (2026-08-08): a SHAPED carrier collapses under any guard the
        // ordering does not make it a subclass of — `Unknown` included,
        // because `narrow_shape_to_class` asks `subclass_of?` rather than
        // `disjoint?`. These five were LIVE false positives before S3
        // (probes r1/r1b/r1f/r1d/r1e/r1g): a resolvable-disjoint qualified
        // guard, the Hash-shaped carrier, the `if` form, an unresolvable
        // top-level name, an unresolvable qualified name, and an in-source
        // project class (which the mint declines to NARROW to but must
        // still SEE — that is what `mintable: false` carries).
        &b"def f\n  v = [1, 2]\n  return unless v.is_a?(File::Stat)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f\n  v = { a: 1 }\n  return unless v.is_a?(URI::HTTP)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f\n  v = [1, 2]\n  if v.is_a?(File::Stat)\n    v.frobnicate_zzz\n  end\nend\n"[..],
        &b"def f\n  v = [1, 2]\n  return unless v.is_a?(Zorkmid)\n  v.frobnicate_zzz\nend\n"[..],
        &b"def f\n  v = [1, 2]\n  return unless v.is_a?(Foo::Bar::Baz)\n  v.frobnicate_zzz\nend\n"[..],
        &b"module Proj\n  class Thing\n  end\nend\ndef f\n  v = [1, 2]\n  return unless v.is_a?(Proj::Thing)\n  v.frobnicate_zzz\nend\n"[..],
        // A DECLINE S3 costs, measured and accepted: `h = []` then
        // `h << 1` under an unresolvable guard. The reference widens that
        // carrier to a NOMINAL `Array[Dynamic[top]]`, and since the
        // `v0.3.8` re-pin that nominal WIDENS under an unorderable guard
        // rather than staying conservative, so both engines are silent —
        // this row and the two NOMINAL rows below now agree for the same
        // reason, where before the re-pin they diverged.
        &b"def f\n  h = []\n  h << 1\n  h.frobnicate_zzz if h.is_a?(UnknownZzz)\nend\n"[..],
        // A NOMINAL carrier under a guard class the hierarchy cannot ORDER:
        // upstream #533 item 4 (`70ca7e74`) answers `untyped` there — "the
        // guard proved membership in a class the engine cannot name, which
        // destroys the old knowledge". Both rows asserted FIRING `for Array`
        // in the anti-over-suppression test until the `v0.3.4 → v0.3.8`
        // re-pin; re-measured at `ffb456b0` both are reference-SILENT, and
        // the first is fixture 86 row 134, one of the four re-pin false
        // positives. See `ClassFact::Widened`.
        &b"def f\n  h = Array.new\n  h.frobnicate_zzz if h.is_a?(UnknownZzz)\nend\n"[..],
        &b"def f(spec)\n  h = *spec\n  h.frobnicate_zzz if h.is_a?(UnknownZzz)\nend\n"[..],
        // `v0.3.9`'s `6cde8381` (#657 item 2) gave the same `declines_bot?`
        // to the SHAPED carriers: a `Tuple` projects through `Array` and a
        // `HashShape` through `Hash`, so an unorderable guard class leaves
        // the ordering `Unknown` there too. Both rows fired `for Array` /
        // `for Hash` on the call AFTER the `if` until the re-pin — `Bot` is
        // the join identity and `Widened` absorbs — and both are the fixture
        // 100 rows b15b/b30b that retracted.
        &b"def f\n  h = [1, 2]\n  h.frobnicate_yyy if h.is_a?(UnknownZzz)\n  h.frobnicate_zzz\nend\n"[..],
        &b"def f\n  h = { a: 1 }\n  h.frobnicate_yyy if h.is_a?(UnknownZzz)\n  h.frobnicate_zzz\nend\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// ANTI-OVER-SUPPRESSION. Silence is the fix here, so a rule that silenced
/// too much would sail through the FP gate while destroying coverage. Every
/// row is measured FIRING on the reference and must keep firing here: a
/// NON-disjoint guard, the unguarded and pre-guard uses, the falsey edge, a
/// DIFFERENT local inside the branch, a call nested in the suppressed call's
/// arguments, a rebind, and a guard class our hierarchy cannot decide.
#[test]
fn disjoint_guard_suppression_does_not_over_reach() {
    for (src, expect) in [
        // NON-disjoint guards: a superclass/module the carrier includes, the
        // same class, Object (probes n_super_enumerable, n_same_class,
        // n_object, x_*_ok, tripleeq_nondisj, elsif_nondisj)
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.is_a?(Enumerable)\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.is_a?(Array)\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.is_a?(Object)\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.kind_of?(Enumerable)\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_zzz if h.instance_of?(Array)\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = { a: 1 }\n  h.frobnicate_zzz if h.is_a?(Enumerable)\nend\n"[..], "{ a: 1 }"),
        // (The two `ClassOrdering::Unknown`-on-a-NOMINAL rows that used to
        // sit here moved to the silence test at the `v0.3.8` re-pin —
        // upstream #533 item 4 widens that arm to `untyped`. The rows below
        // are the controls that the widening must NOT swallow.)
        //
        // A SHAPED carrier collapses to `Bot` on a PROVEN-DISJOINT guard,
        // and `Bot` is the JOIN IDENTITY — so the call AFTER the conditional
        // still fires where a widened one would be silent. (The `Unknown`
        // twin of this row moved to the silence test at the `v0.3.9` re-pin:
        // `6cde8381` gave `narrow_shape_to_class` the same `declines_bot?`
        // the nominal arm had.)
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_yyy if h.is_a?(Comparable)\n  h.frobnicate_zzz\nend\n"[..], "[1, 2]"),
        // A TERMINATING truthy edge widens only the path that returns; the
        // code after runs on the untouched falsey edge.
        (&b"def f\n  h = Array.new\n  return if h.is_a?(UnknownZzz)\n  h.frobnicate_zzz\nend\n"[..], "Array"),
        // A REBIND after the widening clears it.
        (&b"def f\n  h = Array.new\n  h.frobnicate_yyy if h.is_a?(UnknownZzz)\n  h = Array.new\n  h.frobnicate_zzz\nend\n"[..], "Array"),
        // A widening established INSIDE a block does not escape it.
        (&b"def f\n  h = Array.new\n  [1].each do |_i|\n    h.frobnicate_yyy if h.is_a?(UnknownZzz)\n  end\n  h.frobnicate_zzz\nend\n"[..], "Array"),
        // S3 anti-over-suppression: a SHAPED carrier under a guard it IS a
        // subclass of survives and still witnesses. All three measured
        // firing on the reference (`… for [1, 2]` / `… for { a: 1 }`).
        (&b"def f\n  v = [1, 2]\n  return unless v.is_a?(Enumerable)\n  v.frobnicate_zzz\nend\n"[..], "[1, 2]"),
        (&b"def f\n  v = [1, 2]\n  return unless v.is_a?(Object)\n  v.frobnicate_zzz\nend\n"[..], "[1, 2]"),
        (&b"def f\n  v = { a: 1 }\n  return unless v.is_a?(Enumerable)\n  v.frobnicate_zzz\nend\n"[..], "{ a: 1 }"),
        // the FALSEY edge of a disjoint guard is NOT narrowed
        // (`narrow_nominal_not_class` preserves it) — probes s_unless_body,
        // s_negated_if, s_case_when_else_branch
        (&b"def f\n  h = [1, 2]\n  unless h.is_a?(Hash)\n    h.frobnicate_zzz\n  end\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  if !h.is_a?(Hash)\n    h.frobnicate_zzz\n  end\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  case h\n  when Hash then 0\n  else h.frobnicate_zzz\n  end\nend\n"[..], "[1, 2]"),
        // a `when` clause whose conditions do NOT all collapse — the
        // reference unions them (probe case_multi_mixed)
        (&b"def f\n  h = [1, 2]\n  case h\n  when Hash, Array then h.frobnicate_zzz\n  else 0\n  end\nend\n"[..], "[1, 2]"),
        // a use BEFORE the guard, and AFTER the conditional (probes
        // before_guard_fires, after_branch)
        (&b"def f\n  h = [1, 2]\n  h.frobnicate_zzz\n  0 if h.is_a?(Hash)\nend\n"[..], "[1, 2]"),
        (&b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    0\n  end\n  h.frobnicate_zzz\nend\n"[..], "[1, 2]"),
        // a REBIND kills the fact — in the branch and inside a block
        // (probes bot_rebind_use, rebind_in_branch, bot_block_rebind)
        (&b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    h = [3, 4]\n    h.frobnicate_zzz\n  end\nend\n"[..], "[3, 4]"),
        (&b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    [1].each do\n      h = [3, 4]\n      h.frobnicate_zzz\n    end\n  end\nend\n"[..], "[3, 4]"),
        // a non-disjoint guard's early-return propagation still witnesses
        (&b"def f\n  h = [1, 2]\n  return 0 unless h.is_a?(Enumerable)\n  h.frobnicate_zzz\nend\n"[..], "[1, 2]"),
        // a nested `def` is an independent scope (probe bot_nested_def)
        (&b"def f\n  h = [1, 2]\n  if h.is_a?(Hash)\n    def g\n      h = [5, 6]\n      h.frobnicate_zzz\n    end\n  end\nend\n"[..], "[5, 6]"),
    ] {
        let diags = run(src);
        assert_eq!(
            diags.len(),
            1,
            "expected one undefined-method for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(
            diags[0].message,
            format!("undefined method `frobnicate_zzz' for {expect}")
        );
    }
}

/// `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` — a compound index write stores
/// through `[]=` on its receiver, so the reference's `IndexWriteWidening`
/// (`index_write_widening.rb`, upstream #560) widens the binding exactly as
/// `h[k] = v` does: the literal shape is gone and a later ELEMENT read is
/// silent. These rows fired `call.undefined-method` for the STALE element
/// type (`for 1`) before `Node::IndexWrite` existed (rigor-rs#135). All
/// measured silent on the reference at `e59b7b89`.
#[test]
fn index_compound_writes_widen_the_receiver_binding() {
    for src in [
        // Straight-line, all three compound forms, Array and Hash seeds.
        &b"h = {a: 1}\nh[:a] += 1\nh[:a].upcase\n"[..],
        &b"h = {a: 1}\nh[:a] &&= 2\nh[:a].upcase\n"[..],
        &b"a = [1]\na[0] += 1\na.first.upcase\n"[..],
        &b"a = [1]\na[0] ||= 2\na.first.upcase\n"[..],
        // Conditional / loop-contained writes widen to Dynamic — the read is
        // still silent (the reference's `Scope#join` equivalent declines).
        &b"h = {a: 1}\nif rand > 0\n  h[:a] += 1\nend\nh[:a].upcase\n"[..],
        &b"h = {a: 1}\nh[:a] += 1 if rand > 0\nh[:a].upcase\n"[..],
        // A second compound store on the already-widened carrier stays silent.
        &b"h = {a: 1}\nh[:a] += 1\nh[:a] += 2\nh[:a].upcase\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }

    // `h[k] ||= v` in an operand-transparent position ALSO records the
    // stored slot's type (`eval_index_or_write` →
    // `Scope#with_indexed_narrowing`, rigor-rs#325): `h[:a] ||= 1` stores
    // `narrow_truthy(1) | 1` = `1`, and the narrowing intercepts the later
    // `h[:a]` read ahead of the widened carrier — so the reference FIRES
    // `for 1` here (probed at `e59b7b89`). The `||= 2` row stores `1 | 2`,
    // and the same-class scalar-constant union collapses to `Integer` for
    // the scalar verdict (rigor-rs#681, upstream #1699) — the reference
    // fires `for 1 | 2`.
    let diags = run(b"h = {a: 1}\nx = (h[:a] ||= 1)\nh[:a].upcase\n");
    assert_eq!(
        diags.len(),
        1,
        "expected one undefined-method (`for 1`), got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for 1");
    let diags = run(b"h = {a: 1}\nh[:a] ||= 2\nh[:a].upcase\n");
    assert_eq!(
        diags.len(),
        1,
        "expected one undefined-method (`for 1 | 2`), got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for 1 | 2");
}

/// rigor-rs#325: `h[k] ||= v` in an operand-transparent recovery position —
/// a splat argument, a container element, anywhere the write evaluates
/// inline without its scope reaching a join — still records the stored
/// slot: `eval_index_or_write` runs `Scope#with_indexed_narrowing` keyed on
/// `(h, k)`, so a later `h[k]` read sees `narrow_truthy(h[k]) | v` instead
/// of the receiver's literal element type. `&&=` / `op=` never record (the
/// reference's `eval_index_write` widens only), and a multi-index `||=`
/// splices a region, not a slot. Every row probed at `e59b7b89`.
#[test]
fn index_or_write_records_the_stored_slot_through_transparent_positions() {
    for src in [
        // The primary reproducer: the stored `"s"` answers `h[:a]`, not the
        // literal's `1` — silent both engines.
        &b"h = {a: 1}\nputs(*[h[:a] ||= \"s\"])\nh[:a].upcase\n"[..],
        &b"h = {a: 1}\nputs(*[h[:a] ||= nil])\nh[:a].upcase\n"[..],
        // `&&=` records no narrowing — the `[]=` widening alone silences.
        &b"h = {a: 1}\nputs(*[h[:a] &&= \"s\"])\nh[:a].upcase\n"[..],
        &b"h = {a: 1}\nputs(*[h[:a] &&= 2])\nh[:a].upcase\n"[..],
        // Array slot through a splat; a container-element position.
        &b"a = [1]\nputs(*[a[0] ||= \"s\"])\na[0].upcase\n"[..],
        &b"h = {a: 1}\nputs({k: h[:a] ||= \"s\"})\nh[:a].upcase\n"[..],
        // A later direct `h[k] = v` invalidates the recorded slot — the
        // read falls back to the widened carrier, still silent.
        &b"h = {a: 1}\nputs(*[h[:a] ||= \"s\"])\nh[:a] = 2\nh[:a].upcase\n"[..],
        // A multi-index `||=` splices a region (`single_index_argument`
        // declines the record); a joined-position `||=` keeps the `[]=`
        // widening only — both silent.
        &b"h = {a: 1}\nputs(*[h[0, 1] ||= \"s\"])\nh[:a].upcase\n"[..],
        &b"h = {a: 1}\nx = 1 rescue (h[:a] ||= \"s\")\nh[:a].upcase\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }

    // `narrow_truthy(1) | 2` = `1 | 2` — the same-class scalar-constant
    // union collapses to `Integer` for the scalar verdict (rigor-rs#681),
    // and the reference fires `for 1 | 2`.
    let diags = run(b"h = {a: 1}\nputs(*[h[:a] ||= 2])\nh[:a].upcase\n");
    assert_eq!(
        diags.len(),
        1,
        "expected one undefined-method (`for 1 | 2`), got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for 1 | 2");
}

/// The narrowing's controls (rigor-rs#325): a `||=` storing a truthy
/// constant keeps firing on the STORED type (`narrow_truthy(1) | 1` = `1`),
/// and rebinding the receiver drops every slot fact rooted at it — `h[:a]`
/// on the fresh `{b: 3}` reads `nil`.
#[test]
fn index_or_write_narrowing_keeps_its_controls() {
    let diags = run(b"h = {a: 1}\nputs(*[h[:a] ||= 1])\nh[:a].upcase\n");
    assert_eq!(
        diags.len(),
        1,
        "expected one undefined-method (`for 1`), got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for 1");

    let diags =
        run(b"h = {a: 1}\nputs(*[h[:a] ||= \"s\"])\nh = {b: 3}\nh[:a].upcase\n");
    assert_eq!(
        diags.len(),
        1,
        "expected one undefined-method (`for nil`), got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for nil");
}

/// rigor-rs#405: a class guard on the receiver local rebinds it
/// (`Scope#with_local` → `drop_indexed_narrowings_for`) on both edges and
/// whatever the narrowed type, and the join keeps only shared records — so
/// the `h[:a] ||= "s"` record no longer answers `h[:a]` inside the guard's
/// arms, its `&&` right operand, or after the construct. Every row is
/// reference-silent at the pin (the port fired `for "s" | 1`).
#[test]
fn class_guard_drops_the_indexed_records_rooted_at_its_local() {
    const PRE: &str = "h = {a: 1}\nh[:a] ||= \"s\"\n";
    for body in [
        "if h.is_a?(Hash)\n  h[:a].frobnicate\nend\n",
        "if h.kind_of?(Hash)\n  h[:a].frobnicate\nend\n",
        "if h.instance_of?(Hash)\n  h[:a].frobnicate\nend\n",
        "if Hash === h\n  h[:a].frobnicate\nend\n",
        "if h.is_a?(::Hash)\n  h[:a].frobnicate\nend\n",
        // A relative name nothing declares still rebinds
        // (`resolve_class_name_lexically` falls back to the bare name).
        "if h.is_a?(Foo)\n  1\nelse\n  h[:a].frobnicate\nend\n",
        // The falsey edge drops too.
        "if h.is_a?(String)\n  1\nelse\n  h[:a].frobnicate\nend\n",
        "unless h.is_a?(Hash)\n  1\nelse\n  h[:a].frobnicate\nend\n",
        "if h.is_a?(String) || h.is_a?(Hash)\n  h[:a].frobnicate\nend\n",
        "if rand > 0.5 || h.is_a?(Hash)\n  h[:a].frobnicate\nend\n",
        "if rand > 0.5\n  1\nelsif h.is_a?(Hash)\n  h[:a].frobnicate\nend\n",
        // A modifier's arm sits BEFORE its predicate.
        "h[:a].frobnicate if h.is_a?(Hash)\n",
        "h.is_a?(Hash) ? h[:a].frobnicate : 1\n",
        "x = h.is_a?(Hash) && h[:a].frobnicate\n",
        "while h.is_a?(Hash)\n  h[:a].frobnicate\n  break\nend\n",
        "until h.is_a?(String)\n  h[:a].frobnicate\n  break\nend\n",
        // After the join, and a later `||=` computing from the dropped slot.
        "if h.is_a?(Hash)\n  1\nend\nh[:a] ||= \"t\"\nh[:a].frobnicate\n",
        "if h.is_a?(Hash)\n  h[:a] ||= \"t\"\n  h[:a].frobnicate\nend\n",
        // `case_when_scopes` rebinds the subject for every `when`, even a
        // non-class test.
        "case h\nwhen Hash\n  h[:a].frobnicate\nend\n",
        "case h\nwhen 1\n  h[:a].frobnicate\nend\n",
        "case h\nwhen String\n  1\nelse\n  h[:a].frobnicate\nend\n",
        "case h\nwhen String\n  1\nend\nh[:a].frobnicate\n",
        "case h\nin Hash\n  h[:a].frobnicate\nend\n",
        "case\nwhen h.is_a?(Hash)\n  h[:a].frobnicate\nend\n",
    ] {
        let src = format!("{PRE}{body}");
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "expected silence for {src:?}, got {diags:?}");
    }
}

/// rigor-rs#405's controls: what the guard does NOT rebind keeps its record
/// and keeps firing `for "s" | 1` — a truthiness or `nil?` test the type
/// decides, a predicate that is no class guard, a guard in value or
/// argument position, a rooted unknown class (`rooted_class_predicate_name`
/// declines), a pattern that is no bare class (`in {a: Integer}`), a site
/// before the guard, a guard inside a block the site is not in, and a
/// record on another local. A record only a post-guard write produces (`for
/// "t"`) and one written after a rebind (`for "u"`) survive too.
#[test]
fn class_guard_record_drop_keeps_its_controls() {
    const PRE: &str = "h = {a: 1}\nh[:a] ||= \"s\"\n";
    let stale = "undefined method `frobnicate' for \"s\" | 1";
    for body in [
        "if h\n  h[:a].frobnicate\nend\n",
        "unless h.nil?\n  h[:a].frobnicate\nend\n",
        "if h.empty?\n  h[:a].frobnicate\nend\n",
        "if h.key?(:a)\n  h[:a].frobnicate\nend\n",
        "x = h.is_a?(Hash)\nh[:a].frobnicate\n",
        "p(h.is_a?(Hash))\nh[:a].frobnicate\n",
        "if h.is_a?(::NoSuchZz)\n  1\nelse\n  h[:a].frobnicate\nend\n",
        "case h\nin {a: Integer}\n  h[:a].frobnicate\nend\n",
        "h[:a].frobnicate\nif h.is_a?(Hash)\n  1\nend\n",
        "[1].each do\n  if h.is_a?(Hash)\n    1\n  end\nend\nh[:a].frobnicate\n",
    ] {
        let src = format!("{PRE}{body}");
        let diags = run(src.as_bytes());
        assert_eq!(diags.len(), 1, "expected one diagnostic for {src:?}, got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, stale, "for {src:?}");
    }

    let src = "g = {a: 1}\ng[:a] ||= \"s\"\nh = {b: 2}\nif h.is_a?(Hash)\n  g[:a].frobnicate\nend\n";
    let diags = run(src.as_bytes());
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].message, stale);

    for (src, msg) in [
        (
            "h = {}\nif h.is_a?(Hash)\n  h[:a] ||= \"t\"\n  h[:a].frobnicate\nend\n",
            "undefined method `frobnicate' for \"t\"",
        ),
        (
            "h = {a: 1}\nh[:a] ||= \"s\"\nif h.is_a?(Hash)\n  1\nend\nh = {}\nh[:a] ||= \"u\"\nh[:a].frobnicate\n",
            "undefined method `frobnicate' for \"u\"",
        ),
    ] {
        let diags = run(src.as_bytes());
        assert_eq!(diags.len(), 1, "expected one diagnostic for {src:?}, got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, msg);
    }
}

/// The widening's controls: the read WITHOUT the write keeps firing on the
/// pinned literal (the stale shape is real there), and the carrier itself
/// still witnesses a method Hash lacks — `for Hash[Dynamic[top] | Symbol,
/// Dynamic[top] | Integer]`, the widened nominal with the seed's and the
/// store's content joined (rigor-rs#771; the reference's own text).
#[test]
fn index_compound_write_widening_keeps_its_controls() {
    let diags = run(b"h = {a: 1}\nh[:a].upcase\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);

    let diags = run(b"h = {a: 1}\nh[:a] += 1\nh.frobnicate_zzz\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(
        diags[0].message,
        "undefined method `frobnicate_zzz' for Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]"
    );
}

/// The suppression is per-CALL-NODE, keyed on the guarded local being the
/// receiver — not a span blanket over the branch. A call on a DIFFERENT
/// local, and a call nested in the suppressed call's own arguments, both
/// keep firing (the reference does exactly this: only the local's own
/// carrier is `Bot`, the branch is NOT dead).
#[test]
fn disjoint_guard_suppression_is_per_call_not_per_branch() {
    // The message-span offset of the method token in `<recv>.frobnicate_zzz`.
    fn at(src: &[u8], recv_call: &[u8]) -> usize {
        src.windows(recv_call.len()).position(|w| w == recv_call).unwrap() + 2
    }
    // probe scope_if_two_stmts — only the `g` statement survives
    let src = &b"def f\n  h = [1, 2]\n  g = [3, 4]\n  if h.is_a?(Hash)\n    h.frobnicate_zzz\n    g.frobnicate_zzz\n  end\nend\n"[..];
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].start_offset, at(src, b"g.frobnicate_zzz"));
    // probe nest_arg_other — the ARGUMENT's own call fires, the receiver's
    // does not
    let src = &b"def f\n  h = [1, 2]\n  g = [3, 4]\n  h.frobnicate_zzz(g.frobnicate_zzz) if h.is_a?(Hash)\nend\n"[..];
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].start_offset, at(src, b"g.frobnicate_zzz"));
    // probe nest_h_as_arg — the guarded local in ARGUMENT position does not
    // suppress the enclosing call
    let src = &b"def f\n  h = [1, 2]\n  g = [3, 4]\n  g.frobnicate_zzz(h) if h.is_a?(Hash)\nend\n"[..];
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].start_offset, at(src, b"g.frobnicate_zzz"));
}

/// The narrowed witness stays SILENT when the method exists on the
/// narrowed class, and for the use-after-`if` decline. The `&&` predicate
/// that used to sit here now WITNESSES (stage 3a-1, probe c1a — the
/// reference fires); its falsey-edge control lives in the infer matrix.
#[test]
fn narrowed_local_silent_on_existing_method_and_declines() {
    assert!(run(b"def f(value)\n  if value.is_a?(Hash)\n    value.merge!(a: 1)\n  end\nend\n")
        .is_empty());
    assert_eq!(
        run(b"def f(value)\n  if value.is_a?(Hash) && value.foo\n    value.frobnicate_zzz\n  end\nend\n")
            .len(),
        1
    );
    assert!(run(
        b"def f(value)\n  if value.is_a?(Hash)\n  end\n  value.frobnicate_zzz\nend\n"
    )
    .is_empty());
}

#[test]
fn parenthesized_receiver_types_through_the_parens() {
    // `(15).frobnicate` — a parenthesized literal receiver types as its inner
    // Constant (parens are pure grouping), so undefined-method witnesses.
    // Real-corpus coverage-gap audit: closed ~13 undefined-method gaps.
    let diags = run(b"(15).frobnicate\n");
    assert_eq!(diags.len(), 1, "expected undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].receiver_type.as_deref(), Some("15"));
    // A valid method through the parens stays silent.
    assert!(run(b"(15).succ\n").is_empty(), "valid method must be silent");
}

#[test]
fn known_method_is_silent() {
    let diags = run(b"s = \"Hello\"\ns.length\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

#[test]
fn dynamic_receiver_is_silent() {
    // `@x` is an untyped ivar => Dynamic[top] => never guess. (An ivar, not a
    // bare `x`, so `call.unresolved-toplevel` — a separate rule — stays out.)
    let diags = run(b"@x.foo\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

// --- call.possible-nil-receiver (the nilable-RBS-return slice) -----------

/// Diagnostics filtered to just the nil-receiver rule.
fn nil_diags(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .collect()
}

#[test]
fn nil_receiver_fires_on_nilable_core_return_no_guard() {
    // `s : String` (via String.new), `s.byteslice -> String?` mints
    // `String | nil`; `upcase` is on String, absent on NilClass; no guard
    // ⇒ fire. Byte-exact with the oracle (verified against the reference:
    // line 4, col 5, error). The nil-source RHS receiver `s` is a
    // NON-constant Nominal (the unfoldable case the oracle also fires on).
    let src = b"def f\n  s = String.new\n  x = s.byteslice(0, 2)\n  x.upcase\nend\n";
    let diags = nil_diags(src);
    assert_eq!(diags.len(), 1, "expected one nil-receiver diag, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(d.severity, Severity::Error, "balanced profile ⇒ error");
    assert_eq!(d.source_family, "builtin");
    assert_eq!(d.method_name.as_deref(), Some("upcase"));
    assert_eq!(
        d.message,
        "possible nil receiver: `upcase' is undefined on NilClass"
    );
    // Anchored on the method-name token `upcase`.
    assert_eq!(&src[d.start_offset..d.end_offset], b"upcase");
}

#[test]
fn nil_receiver_silent_on_constant_receiver_oracle_folds() {
    // A LITERAL receiver (`"hello".byteslice`) is constant-folded by the
    // reference to a concrete non-nil value ⇒ it never sees `C | nil` and
    // stays silent. rigor-rs must NOT mint nil from a Constant RHS receiver
    // (the zero-FP keystone vs. the oracle's folding).
    let src = b"def f\n  x = \"hello\".byteslice(0, 2)\n  x.upcase\nend\n";
    assert!(
        nil_diags(src).is_empty(),
        "constant receiver must not mint nil (oracle folds it)"
    );
}

/// rigor-rs#1207: a `nil?` test on a never-nil carrier (Range, tuple,
/// `Array[T]`, HashShape) folds false, so the dead arm does not join `nil`
/// and the subsequent use stays silent. Must-still-fire: a genuine nilable
/// receiver still reports `possible-nil-receiver`.
#[test]
fn nil_question_on_never_nil_carriers_does_not_join_nil() {
    for src in [
        &b"r = (1..2)\nr = nil if r.nil?\nr.first\n"[..],
        &b"r = 1..2\nif r.nil?\n  x = nil\nelse\n  x = r\nend\nx.first\n"[..],
        &b"def m(a, b)\n  r = a..b\n  x = r unless r.nil?\n  x.first\nend\n"[..],
        &b"a = ARGV\nx = a unless a.nil?\nx.first\n"[..],
        &b"y = [1, 2]\ny = nil if y.nil?\ny.first\n"[..],
        &b"x = 1\ny = [x, (x = 2)]\nz = y unless y.nil?\nz.first\n"[..],
        &b"h = {}\nh = nil if h.nil?\nh.keys\n"[..],
        &b"r = 1.0..2.0\nr = nil if r.nil?\nr.begin\n"[..],
        &b"r = 1..2\nx = r.nil? ? nil : r\nx.first\n"[..],
        &b"r = ..2\nr = nil if r.nil?\nr.end\n"[..],
        &b"r = \"a\"..\"z\"\nr = nil if r.nil?\nr.begin\n"[..],
    ] {
        assert!(
            nil_diags(src).is_empty(),
            "never-nil `nil?` must stay silent for {}, got {:?}",
            String::from_utf8_lossy(src),
            nil_diags(src)
        );
    }

    let fire = nil_diags(b"x = cond ? (1..2) : nil\nx.first\n");
    assert_eq!(fire.len(), 1, "nilable Range must still fire, got {fire:?}");
    assert_eq!(
        fire[0].message,
        "possible nil receiver: `first' is undefined on NilClass"
    );

    // `%a{implicitly-returns-nil}` (ARGV.first) must not fold `nil?` false:
    // the reference widens the optimistic constant back to bool, both arms
    // stay live, and the join still fires.
    let optimistic = nil_diags(b"x = ARGV.first\nx = nil if x.nil?\nx.upcase\n");
    assert_eq!(
        optimistic.len(),
        1,
        "optimistic ARGV.first `nil?` must still fire, got {optimistic:?}"
    );
}

/// rigor-rs#1212: implicit-self and explicit-`self` `nil?` fold from the
/// enclosing `self` class — Kernel#nil? is `false` (NilClass#nil? `true`) — so
/// the dead arm never joins `nil` into a local. The reference folds past a
/// plain instance `def nil?` without reading its body; every other redefinition
/// is covered by `redefined_nil_question_does_not_fold`. Must-still-fire: an
/// unmodelled explicit `self` at top level and a core `BasicObject` instance
/// keep the predicate unknown and the subsequent use reports possible-nil.
#[test]
fn self_nil_question_does_not_join_nil() {
    for src in [
        &b"class Foo\n  def m\n    y = 1 unless nil?\n    y.succ\n  end\nend\n"[..],
        &b"class Foo\n  def m\n    y = 1 unless self.nil?\n    y.succ\n  end\nend\n"[..],
        &b"class Foo\n  def m\n    y = 1 if self.nil?\n    y.succ\n  end\nend\n"[..],
        &b"y = 1 unless nil?\ny.succ\n"[..],
        &b"def m\n  y = 1 unless nil?\n  y.succ\nend\n"[..],
        &b"class Foo\n  y = 1 unless nil?\n  y.succ\nend\n"[..],
        &b"module M\n  def m\n    y = 1 unless nil?\n    y.succ\n  end\nend\n"[..],
        &b"class Foo\n  def self.bar\n    y = 1 unless self.nil?\n    y.succ\n  end\nend\n"[..],
        &b"class Foo\n  def m\n    [1].each do\n      y = 1 unless nil?\n      y.succ\n    end\n  end\nend\n"[..],
        &b"class Foo\n  def nil? = true\n  def m\n    y = 1 unless nil?\n    y.succ\n  end\nend\n"[..],
        &b"def nil? = true\ny = if nil? then 1 else nil end\ny.succ\n"[..],
        &b"class NilClass\n  def m\n    y = 1 unless nil?\n    y.succ\n  end\nend\n"[..],
        &b"class NilClass\n  def m\n    y = 1 unless self.nil?\n    y.succ\n  end\nend\n"[..],
        &b"class Foo < BasicObject\n  def m\n    y = 1 unless nil?\n    y.succ\n  end\nend\n"[..],
    ] {
        assert!(
            run(src).is_empty(),
            "self `nil?` must not join nil for {}, got {:?}",
            String::from_utf8_lossy(src),
            run(src)
        );
    }

    for src in [
        &b"y = 1 unless self.nil?\ny.succ\n"[..],
        &b"class BasicObject\n  def m\n    y = 1 unless nil?\n    y.succ\n  end\nend\n"[..],
    ] {
        let diags = nil_diags(src);
        assert_eq!(
            diags.len(),
            1,
            "unknown self nil? must still fire possible-nil for {}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// `class Foo` (plus `pre` before it and `body` inside it) with a method `m`
/// that guards a local behind `!nil?` and then uses it.
fn nil_guard_in(pre: &str, header: &str, body: &str, method: &str) -> String {
    format!(
        "{pre}{header}\n{body}  def {method}\n    y = 1 if !nil?\n    y.succ\n  end\nend\n"
    )
}

/// rigor-rs#1237: a `nil?` that is not core `Kernel#nil?` / `NilClass#nil?`
/// must not fold, so the use stays possible-nil with no always-truthy.
#[test]
fn redefined_nil_question_does_not_fold() {
    let foo = "class Foo";
    let cases = [
        // instance side, redefined without a plain `def`
        nil_guard_in("", foo, "  attr_reader :nil?\n", "m"),
        nil_guard_in("", foo, "  define_method(:nil?) { @a }\n", "m"),
        nil_guard_in("", foo, "  send(:define_method, :nil?) { @a }\n", "m"),
        nil_guard_in("", foo, "  alias_method :nil?, :frozen?\n", "m"),
        nil_guard_in("", foo, "  extend Forwardable\n  def_delegators :@a, :nil?\n", "m"),
        nil_guard_in("", foo, "  extend Forwardable\n  def_delegator :@a, :x, :nil?\n", "m"),
        nil_guard_in("", foo, "  delegate nil?: :@a\n", "m"),
        nil_guard_in("", "class Foo < Struct.new(:nil?)", "", "m"),
        nil_guard_in("", "class Foo < Class.new(Struct.new(:nil?))", "", "m"),
        nil_guard_in("Foo = Data.define(:nil?)\n", foo, "", "m"),
        // singleton side
        nil_guard_in("", foo, "  def self.nil? = @a\n", "self.m"),
        nil_guard_in("", foo, "  def Foo.nil? = @a\n", "self.m"),
        nil_guard_in("", foo, "  class << self\n    def nil? = @a\n  end\n", "self.m"),
        nil_guard_in("", foo, "  class << self\n    attr_reader :nil?\n  end\n", "self.m"),
        nil_guard_in("", foo, "  class << self\n    alias nil? frozen?\n  end\n", "self.m"),
        nil_guard_in("", foo, "  define_singleton_method(:nil?) { @a }\n", "self.m"),
        nil_guard_in("", foo, "  cattr_reader :nil?\n", "self.m"),
        nil_guard_in("", foo, "  extend SingleForwardable\n  def_delegators :@a, :nil?\n", "self.m"),
        nil_guard_in("class << Foo\n  def nil? = @a\nend\n", foo, "", "self.m"),
        nil_guard_in("class Base\n  def self.nil? = @a\nend\n", "class Foo < Base", "", "self.m"),
        nil_guard_in("module Mm\n  def nil? = @a\nend\n", foo, "  extend Mm\n", "self.m"),
        nil_guard_in("", "module Foo", "  extend self\n  def nil? = @a\n", "self.m"),
        nil_guard_in("", "module Foo", "  module_function\n  def nil? = @a\n", "self.m"),
        nil_guard_in("", "module Foo", "  def nil? = @a\n  module_function :nil?\n", "self.m"),
        // a toplevel `def nil?` binds inside a class that does not answer it
        nil_guard_in("def nil? = @a\n", foo, "", "m"),
    ];
    for src in &cases {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
}

/// Must-still-fold controls for rigor-rs#1237: definitions that do not answer
/// this `self`'s `nil?`.
#[test]
fn unrelated_nil_question_definitions_still_fold() {
    let foo = "class Foo";
    let cases = [
        // foreign or wrong-side definitions
        nil_guard_in("class Foo\nend\ndef Foo.nil? = true\n", foo, "", "self.m"),
        nil_guard_in("", foo, "  Foo.define_singleton_method(:nil?) { @a }\n", "self.m"),
        nil_guard_in("", foo, "  attr_reader :nil?\n", "self.m"),
        nil_guard_in("", foo, "  extend Forwardable\n  def_delegator :@a, :nil?, :other\n", "m"),
        // only a `def` is inherited; other definers belong to their owner
        nil_guard_in("class Base\n  attr_reader :nil?\nend\n", "class Foo < Base", "", "m"),
        nil_guard_in("module Mm\n  attr_reader :nil?\nend\n", foo, "  include Mm\n", "m"),
        nil_guard_in(
            "class Base\n  define_singleton_method(:nil?) { @a }\nend\n",
            "class Foo < Base",
            "",
            "self.m",
        ),
        // `class ::NilClass` inside a namespace is still `NilClass`
        nil_guard_in("", "module Foo", "  module_function\n  def nil? = true\n", "self.m"),
        "module Z\n  class ::NilClass\n    def m\n      y = 1 if nil?\n      y.succ\n    end\n  end\nend\n"
            .to_string(),
    ];
    for src in &cases {
        assert!(nil_diags(src.as_bytes()).is_empty(), "for {src}: {:?}", run(src.as_bytes()));
    }
}

/// rigor-rs#1249: a toplevel `def` must not bind inside a class whose methods
/// or mixins no table names — the reference's `self_type_answers?` vetoes via
/// `open_names_on_chain?`, `unnamed_mixin_on_chain?`, and the singleton chain's
/// `unnamed_mixin?`. The body is `y = 1 if helper; y.succ`, so the veto leaves
/// `possible-nil-receiver` and a must-still-fire control folds always-truthy.
#[test]
fn toplevel_def_vetoed_by_open_names_and_unnamed_mixins() {
    let instance = |pre: &str, body: &str| {
        format!("def helper = true\n{pre}class Foo\n{body}  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n")
    };
    let singleton = |pre: &str, body: &str| {
        format!(
            "def helper = true\n{pre}class Foo\n{body}  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    for src in [
        // The brief's rows.
        instance("", "  include(*MODS)\n"),
        instance("", "  attr_accessor(*MODS)\n"),
        "def helper = true\nclass Foo < Struct.new(*F)\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        singleton("", "  extend(*MODS)\n"),
        // Adjacent open-name / unnamed-mixin shapes on both sides.
        instance("", "  include helper\n"),
        singleton("", "  include(*MODS)\n"),
        singleton("", "  class << self\n    prepend(*MODS)\n  end\n"),
        singleton("", "  class << self\n    include(*MODS)\n  end\n"),
        "def helper = true\nFoo = Struct.new(*F)\nclass Foo\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        "def helper = true\nclass Foo < Data.define(*F)\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        "def helper = true\nclass Base\n  include(*MODS)\nend\nclass Foo < Base\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        "def helper = true\nclass Base\n  attr_accessor(*MODS)\nend\nclass Foo < Base\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        instance("module M\n  include(*MODS)\nend\n", "  include M\n"),
        instance("module M\n  attr_accessor(*MODS)\nend\n", "  include M\n"),
        singleton(
            "module M\n  include(*MODS)\n  def x; end\nend\n",
            "  extend M\n",
        ),
    ] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
    // Must-still-fire controls: a class with no open name / unnamed mixin on
    // the queried side, and a strict module whose own unnamed mark is not
    // reached through `extend`.
    for src in [
        instance("", ""),
        singleton("", "  attr_accessor(*MODS)\n"),
        instance("", "  extend(*MODS)\n"),
        singleton("", "  class << self\n    attr_accessor(*MODS)\n  end\n"),
        "def helper = true\nclass Base\n  include(*MODS)\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        "def helper = true\nclass Base\n  extend(*MODS)\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
            .to_string(),
        singleton("module M\n  include(*MODS)\nend\n", "  extend M\n"),
        singleton("", "  define_singleton_method(:q) { 1 }\n"),
    ] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "for {src}");
    }
}

/// rigor-rs#1264: `extend self` (and its spellings) records `self` as the
/// owner in `record_extend_targets`, so it never taints the extend side
/// UNNAMED. A toplevel `def` still binds inside the singleton methods of an
/// `extend self` class/module; `extend(*MODS)`, `extend self, h` and a
/// constant receiver `Foo.extend(self)` keep the veto.
#[test]
fn extend_self_does_not_taint_the_singleton_chain() {
    let wrapped = |decl: &str, body: &str| {
        format!(
            "def helper = true\n{decl}\n{body}  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    let binds = vec![
        wrapped("module Util", "  extend self\n"),
        wrapped("class Util", "  extend self\n"),
        wrapped("module Util", "  extend(self)\n"),
        wrapped("module Util", "  self.extend self\n"),
        wrapped("module Util", "  send(:extend, self)\n"),
        "def helper = true\nmodule N; end\nmodule Util\n  extend self, N\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule N; end\nmodule Util\n  extend N, self\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        wrapped("module Util", "  class << self\n    include self\n  end\n"),
        "def helper = true\nmodule Util\n  extend self\n  class << self\n    def m\n      y = 1 if helper\n      y.succ\n    end\n  end\nend\n".to_string(),
        "def helper = true\nclass Base\n  extend self\n  def x; end\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        // Must-keep controls: named self-extend and module_function bind.
        wrapped("module Foo", "  extend Foo\n"),
        wrapped("module Foo", "  module_function\n"),
    ];
    // The exact main row from the issue: silent on both engines.
    assert!(
        run(b"def die(msg)\n  raise msg\nend\nmodule Util\n  extend self\n  def self.m(a)\n    if a\n      x = 1\n    else\n      die('x')\n    end\n    x.succ\n  end\nend\n")
            .is_empty()
    );
    for src in binds {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "for {src}");
    }
    // Must-keep vetoes: an unnamed extend, an incomplete `extend self, h`,
    // and a constant-receiver `Foo.extend(self)`.
    for src in [
        wrapped("module Foo", "  extend(*MODS)\n"),
        wrapped("class Foo", "  Foo.extend(self)\n"),
        wrapped("class Other", "  Other.extend(self)\n"),
        "def helper = true\nmodule Util\n  extend self, h\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
    ] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
}

/// rigor-rs#1264: a module's `included` / `prepended` hook extends only the
/// includer reached through the matching edge; a wrong-kind hook must not
/// open the singleton chain and veto the toplevel `def`.
#[test]
fn singleton_hook_targets_only_match_the_edge_hook_kind() {
    let hook = |hook: &str, edge: &str| {
        format!(
            "def helper = true\nmodule M\n  def self.{hook}(base)\n    base.extend(*X)\n  end\nend\nclass Foo\n  {edge} M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    for src in [hook("prepended", "include"), hook("included", "prepend")] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "for {src}");
    }
    // Must-keep controls: the matching hook still opens the singleton chain.
    for src in [hook("included", "include"), hook("prepended", "prepend")] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
}

/// rigor-rs#1282: a toplevel `def helper = true` must not bind inside a
/// singleton method when the class object answers `helper` through the whole
/// singleton chain — `extend self`, `class << self; include self`, an extended
/// module's macros / include closure, `module_function`, or a mixin hook.
/// The body is `y = 1 if helper; y.succ`, so the veto leaves
/// `possible-nil-receiver`; must-still-fire controls fold always-truthy.
#[test]
fn toplevel_def_vetoed_by_singleton_chain_answers() {
    let module_body = |body: &str| {
        format!(
            "def helper = true\nmodule Util\n{body}  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    let wrapped = |decl: &str, body: &str| {
        format!(
            "def helper = true\n{decl}\n{body}  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    let mut vetoes: Vec<String> = Vec::new();
    for decl in [
        "  extend self",
        "  extend N, self",
        "  class << self\n    include self\n  end",
    ] {
        for body in [
            "  def helper; @x; end\n",
            "  attr_reader :helper\n",
            "  alias helper z\n",
            "  define_method(:helper) { @x }\n",
        ] {
            vetoes.push(wrapped(&format!("module Util\n{decl}\n"), body));
        }
    }
    vetoes.extend([
        "def helper = true\nmodule Q; def helper; @x; end; end\nmodule Util\n  extend self\n  include Q\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nclass Base\n  extend self\n  def helper; @x; end\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        module_body("  extend Util\n  attr_reader :helper\n"),
        module_body("  extend Util\n  define_method(:helper) { @x }\n"),
        "def helper = true\nmodule Q; def helper; @x; end; end\nmodule Util\n  extend Util\n  include Q\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule N; attr_reader :helper; end\nmodule Util\n  extend N\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule Util\n  def helper; @x; end\nend\nclass Foo\n  class << self\n    include Util\n  end\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        module_body("  module_function\n  def helper; @x; end\n"),
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def helper; @x; end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper; @x; end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    def self.helper; @x; end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule CM; def helper; @x; end; end\nmodule M\n  def self.included(b); b.extend CM; end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  def self.included(b); b.extend CM; end\n  module CM; def helper; @x; end; end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule X; def helper; @x; end; end\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    extend(*X)\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule X; def helper; @x; end; end\nmodule M\n  define_singleton_method(:included) { |b| b.extend(*X) }\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        // The falsey toplevel def keeps the same veto (no message drift).
        "def helper = nil\nmodule Util\n  extend self\n  def helper; @x; end\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        // Coverage: a module `die` under `extend self` keeps the call open.
        "def die(m); raise m; end\nmodule Util\n  extend self\n  def die(m); puts m; end\n  def self.m(a)\n    if a\n      x = 1\n    else\n      die('x')\n    end\n    x.succ\n  end\nend\n".to_string(),
    ]);
    for src in vetoes {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
    // Must-still-fire controls: an extend that does not define the name, an
    // `extend self` with no matching method, and a non-concern `included do`
    // block whose extend never runs.
    for src in [
        "def helper = true\nmodule N; end\nmodule Util\n  extend N\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        module_body("  extend self\n"),
        "def helper = true\nmodule M\n  included do\n    extend(*X)\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        // Non-concern `included do; def self.x` never runs as a hook.
        "def helper = true\nmodule M\n  included do\n    def self.helper; @x; end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        // A concern block only opens on `send_extend?`, not eval-family /
        // singleton_class reshape calls.
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    class_eval { foo }\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    self.class_eval { foo }\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    instance_eval { foo }\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    singleton_class.include X\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
    ] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "for {src}");
    }
}

/// rigor-rs#1282 review round 1: a literal-bodied method in the module that
/// answers the singleton-chain call must fold to that module body — `nil` /
/// `false` give `condition is always falsey`, `true` / `1` give always
/// truthy — across every singleton-chain shape the veto now recognises.
#[test]
fn singleton_chain_literal_body_folds_across_shapes() {
    let util_body = |body: &str| {
        format!(
            "def helper = true\nmodule Util\n{body}  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    type ShapeBuilder = Box<dyn Fn(&str) -> String>;
    let shapes: Vec<(&str, ShapeBuilder)> = vec![
        (
            "extend self",
            Box::new(move |lit| {
                util_body(&format!(
                    "  extend self\n  def helper = {lit}\n"
                ))
            }),
        ),
        (
            "class << self; include self",
            Box::new(move |lit| {
                util_body(&format!(
                    "  class << self\n    include self\n  end\n  def helper = {lit}\n"
                ))
            }),
        ),
        (
            "extend self + include Q",
            Box::new(|lit| {
                format!(
                    "def helper = true\nmodule Q\n  def helper = {lit}\nend\nmodule Util\n  extend self\n  include Q\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
        (
            "module_function",
            Box::new(move |lit| {
                util_body(&format!(
                    "  module_function\n  def helper = {lit}\n"
                ))
            }),
        ),
        (
            "Base extend self",
            Box::new(|lit| {
                format!(
                    "def helper = true\nclass Base\n  extend self\n  def helper = {lit}\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
        (
            "concern ClassMethods module",
            Box::new(|lit| {
                format!(
                    "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def helper = {lit}\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
        (
            "concern class_methods block",
            Box::new(|lit| {
                format!(
                    "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = {lit}\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
        (
            "concern included do def self",
            Box::new(|lit| {
                format!(
                    "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  included do\n    def self.helper = {lit}\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
        (
            "included def extend CM",
            Box::new(|lit| {
                format!(
                    "def helper = true\nmodule CM\n  def helper = {lit}\nend\nmodule M\n  def self.included(b); b.extend CM; end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
        (
            "class << self; include Util",
            Box::new(|lit| {
                format!(
                    "def helper = true\nmodule Util\n  def helper = {lit}\nend\nclass Foo\n  class << self\n    include Util\n  end\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
                )
            }),
        ),
    ];
    for (label, build) in &shapes {
        for lit in ["nil", "false", "true", "1"] {
            let src = build(lit);
            let diags = run(src.as_bytes());
            let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
            assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "{label} / {lit}: {src}");
            let word = if matches!(lit, "nil" | "false") {
                "always falsey"
            } else {
                "always truthy"
            };
            assert!(
                diags[0].message.contains(word),
                "{label} / {lit}: expected {word}, got {:?}",
                diags[0].message
            );
        }
    }
    // Without a toplevel def the module body still folds on its own.
    for lit in ["nil", "true"] {
        let src = format!(
            "module Util\n  extend self\n  def helper = {lit}\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        );
        let diags = run(src.as_bytes());
        let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "{src}");
    }
}

/// rigor-rs#1304: the singleton-chain literal fold withholds wherever the
/// reference's `compute_singleton_def_with_owner` withholds, instead of
/// folding a literal body and emitting a port-only diagnostic.
#[test]
fn singleton_literal_fold_withholds_like_compute_singleton_def_with_owner() {
    let cases: Vec<(&str, String, &[&str])> = vec![
        (
            "flags class_eval hook (issue repro)",
            "module Flags
  def self.included(base)
    base.extend ClassMethods
    base.class_eval do
      scope :a, -> { 1 }
    end
  end
  module ClassMethods
    def logger = nil
  end
end
class Post
  include Flags
  def self.sync
    logger.info(\"x\")
  end
end
".to_string(),
            &[],
        ),
        (
            "flags class_eval hook predicate",
            "module Flags
  def self.included(base)
    base.extend ClassMethods
    base.class_eval do
      scope :a, -> { 1 }
    end
  end
  module ClassMethods
    def audited? = false
  end
end
class Post
  include Flags
  def self.sync
    y = 1 if audited?
    y.succ
  end
end
".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "private class_methods block",
            "module Flags
  def self.included(base)
    base.extend ClassMethods
    base.class_eval do
      scope :a, -> { 1 }
    end
  end
  class_methods do
    private
    def width = 0
  end
end
class Post
  include Flags
  def self.sync
    1 / width
  end
end
".to_string(),
            &[],
        ),
        (
            "private module ClassMethods",
            "module Flags
  extend ActiveSupport::Concern
  module ClassMethods
    private
    def width = 0
  end
end
class Post
  include Flags
  def self.sync
    1 / width
  end
end
".to_string(),
            &[],
        ),
        (
            "unnamed extend",
            "def helper = true\nmodule N; end\nmodule Util\n  extend self\n  extend(*X)\n  def helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "include unknown ahead of included definer",
            "module Q\n  def helper = true\nend\nmodule Util\n  extend self\n  include Q\n  include Unknown\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "alias ahead of literal definer",
            "module N\n  def z; end\n  alias helper z\nend\nmodule Q\n  def helper = true\nend\nmodule Util\n  extend Q\n  extend N\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "attr_reader ahead of literal definer",
            "module N\n  attr_reader :helper\nend\nmodule Q\n  def helper = true\nend\nmodule Util\n  extend self\n  include Q\n  include N\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "define_method ahead of literal definer",
            "module N\n  define_method(:helper) { 1 }\nend\nmodule Q\n  def helper = true\nend\nmodule Util\n  extend self\n  include Q\n  include N\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "inherited hook on the chain",
            "class Base\n  extend self\n  def helper = true\n  def self.inherited(sub); end\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "subclass singleton override",
            "class Base\n  extend self\n  def helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass Foo < Base\n  def self.helper = false\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "later empty redefinition",
            "module Util\n  extend self\n  def helper = true\n  def helper; end\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "later conditional redefinition",
            "module Util\n  extend self\n  def helper = true\n  def helper = false if $x\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "required argument missing",
            "module Util\n  extend self\n  def helper(x) = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "def in a nested block of class_methods",
            "module M\n  extend ActiveSupport::Concern\n  class_methods do\n    [1].each do\n      def helper = true\n    end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "def in a nested block of included",
            "module M\n  extend ActiveSupport::Concern\n  included do\n    [1].each do\n      def self.helper = true\n    end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "early return in hook",
            "module M\n  def self.included(base)\n    return\n    base.extend CM\n  end\n  module CM\n    def helper = true\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[CALL_POSSIBLE_NIL_RECEIVER],
        ),
        (
            "extend A, B uses A",
            "module A\n  def helper = true\nend\nmodule B\n  def helper = false\nend\nmodule Util\n  extend A, B\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[FLOW_ALWAYS_TRUTHY_CONDITION],
        ),
        (
            "two concerns use the later one",
            "module A\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def helper = true\n  end\nend\nmodule B\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def helper = false\n  end\nend\nclass Foo\n  include A\n  include B\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[FLOW_ALWAYS_TRUTHY_CONDITION],
        ),
        (
            "class_methods nested in a condition is not read",
            "def helper = true\nmodule M\n  extend ActiveSupport::Concern\n  if $x\n    class_methods do\n      def helper = false\n    end\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[FLOW_ALWAYS_TRUTHY_CONDITION],
        ),
        (
            "concern ClassMethods beside class_methods block",
            "module M\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def helper = true\n  end\n  class_methods do\n    def helper = false\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[FLOW_ALWAYS_TRUTHY_CONDITION],
        ),
        (
            "concern dependency ClassMethods",
            "module Dep\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def helper = true\n  end\nend\nmodule Foo\n  extend ActiveSupport::Concern\n  include Dep\nend\nclass Bar\n  include Foo\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[FLOW_ALWAYS_TRUTHY_CONDITION],
        ),
        (
            "concern nested namespace does not reach outer ClassMethods",
            "def helper = true\nmodule A\n  module ClassMethods\n    def helper = false\n  end\n  module M\n    extend ActiveSupport::Concern\n  end\nend\nclass Foo\n  include A::M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            &[FLOW_ALWAYS_TRUTHY_CONDITION],
        ),
    ];
    for (label, src, expected) in cases {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, expected, "{label}: {src}");
    }
}

/// rigor-rs#1304: a project `sig/` singleton return answers ahead of an
/// `extend self` literal fold, as the reference's RbsDispatch does.
#[test]
fn project_sig_singleton_return_outranks_extend_self_literal_fold() {
    let diags = run_with_project_sig(
        "1304-extend-self-sig",
        "module Util\n  def self.helper: () -> bool\nend\n",
        b"module Util\n  extend self\n  def helper = nil\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n",
    );
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "{diags:?}");
}

/// rigor-rs#1304 review round 1: the hook-order split compares the whole
/// chain in both orders, so an unrelated `extend` never withholds when both
/// orders answer alike, and only a genuine competing definer does.
#[test]
fn singleton_hook_order_split_compares_whole_chain_in_both_orders() {
    let cases: Vec<(&str, String, &str, Option<&str>)> = vec![
        (
            "concern + unrelated extend folds",
            "module Searchable\n  extend ActiveSupport::Concern\n  class_methods do\n    def searchable? = true\n  end\nend\nclass Post\n  extend Forwardable\n  include Searchable\n  def self.lookup(q)\n    index = \"posts\" if searchable?\n    index.upcase\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "own def + both folds own",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule Z\n  def helper = false\nend\nclass Foo\n  include A\n  extend Z\n  def self.helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "child override folds own",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule Z\n  def helper = false\nend\nclass Base\n  include A\n  extend Z\nend\nclass Foo < Base\n  def self.helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "both really compete withholds",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule Z\n  def helper = false\nend\nclass Foo\n  include A\n  extend Z\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "true positive flow.always-raises survives unrelated extend",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def width = 0\n  end\nend\nclass Foo\n  extend Forwardable\n  include A\n  def self.m\n    1 / width\n  end\nend\n".to_string(),
            FLOW_ALWAYS_RAISES,
            None,
        ),
    ];
    for (label, src, rule, msg) in cases {
        let diags = run(src.as_bytes());
        let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [rule], "{label}: {src}");
        if let Some(msg) = msg {
            assert!(diags[0].message.contains(msg), "{label}: {:?}", diags[0].message);
        }
    }
}

/// rigor-rs#1304 review round 1: arity is checked against the site that
/// supplied the folded value; hook target ordering is nearest-first and puts
/// hook-block/extension targets ahead of ClassMethods; a foreign `def C.x`
/// behind an extends-fold copy withholds.
#[test]
fn singleton_review_round1_regressions() {
    let cases: Vec<(&str, String, &str, Option<&str>)> = vec![
        (
            "arity follows the supplying last site",
            "class Foo\n  def helper = true\n  def helper(x) = false\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "singleton arity follows the supplying last site",
            "class Foo\n  def self.helper = true\n  def self.helper(x) = false\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "concern dependencies include D then E -> E nearer",
            "module D\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule E\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = false\n  end\nend\nmodule Foo\n  extend ActiveSupport::Concern\n  include D\n  include E\nend\nclass Bar\n  include Foo\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always falsey"),
        ),
        (
            "concern dependencies include E then D -> D nearer",
            "module D\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule E\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = false\n  end\nend\nmodule Foo\n  extend ActiveSupport::Concern\n  include E\n  include D\nend\nclass Bar\n  include Foo\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "concern dependencies include D, E -> D first",
            "module D\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule E\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = false\n  end\nend\nmodule Foo\n  extend ActiveSupport::Concern\n  include D, E\nend\nclass Bar\n  include Foo\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "included block def ahead of class_methods",
            "module M\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\n  included do\n    def self.helper = false\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always falsey"),
        ),
        (
            "included extend Q ahead of class_methods",
            "module Q\n  def helper = false\nend\nmodule M\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\n  included do\n    extend Q\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always falsey"),
        ),
        (
            "two extends from one hook withhold",
            "module P\n  def helper = true\nend\nmodule Q\n  def helper = false\nend\nmodule M\n  def self.included(base)\n    base.extend P\n    base.extend Q\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "two extends in one hook call withhold",
            "module P\n  def helper = true\nend\nmodule Q\n  def helper = false\nend\nmodule M\n  def self.included(base)\n    base.extend P, Q\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "foreign def Foo.helper behind extends copy",
            "module A\n  def helper = true\nend\nclass Foo\n  extend A\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\ndef Foo.helper = false\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "foreign def inside another class behind copy",
            "module A\n  def helper = true\nend\nclass Foo\n  extend A\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass Other\n  def Foo.helper = false\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "define_singleton_method behind extends copy",
            "module A\n  def helper = true\nend\nclass Foo\n  extend A\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\nFoo.define_singleton_method(:helper) { false }\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "next inside block does not open hook",
            "module M\n  def self.included(base)\n    [1].each { |x| next if x }\n    base.extend CM\n  end\n  module CM\n    def helper = true\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "return inside lambda does not open hook",
            "module M\n  def self.included(base)\n    -> { return }.call\n    base.extend CM\n  end\n  module CM\n    def helper = true\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "explicit splat call binds",
            "module Foo\n  def self.helper(x) = true\n  def self.m(xs)\n    y = 1 if Foo.helper(*xs)\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "explicit double-splat call binds",
            "module Foo\n  def self.helper(x) = true\n  def self.m(**kw)\n    y = 1 if Foo.helper(**kw)\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "explicit literal empty double-splat binds zero args",
            "module Foo\n  def self.helper = true\n  def self.m\n    y = 1 if Foo.helper(**{})\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "class_methods private then public",
            "module M\n  extend ActiveSupport::Concern\n  class_methods do\n    private\n    def helper = true\n    public :helper\n  end\nend\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "class << self empty then literal folds literal",
            "module V\n  class << self\n    def x; end\n    def x = 1\n  end\n  def self.m\n    y = 1 if x\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
        (
            "class << self literal then empty declines",
            "module V\n  class << self\n    def x = 1\n    def x; end\n  end\n  def self.m\n    y = 1 if x\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
            None,
        ),
        (
            "define_singleton_method inherited is not an inherited def",
            "class Base\n  extend self\n  def helper = true\n  define_singleton_method(:inherited) { |sub| }\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
            Some("always truthy"),
        ),
    ];
    for (label, src, rule, msg) in cases {
        let diags = run(src.as_bytes());
        let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [rule], "{label}: {src}");
        if let Some(msg) = msg {
            assert!(diags[0].message.contains(msg), "{label}: {:?}", diags[0].message);
        }
    }
}

/// rigor-rs#1304 review round 1: across files a later empty or conditional
/// singleton `def` does not replace the first file's literal.
#[test]
fn singleton_cross_file_empty_or_conditional_second_def_keeps_fold() {
    let a = lower(&parse(
        b"module V\n  def self.helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n",
    ));
    let b_empty = lower(&parse(b"module V\n  def self.helper; end\nend\n"));
    let b_cond = lower(&parse(b"module V\n  def self.helper = false if $x\nend\n"));
    let index = CoreIndex::new();
    for (label, second) in [("empty", &b_empty), ("conditional", &b_cond)] {
        let source = rigor_infer::SourceIndex::build_project(&[&a, second], &index);
        let ids: Vec<_> = analyze_with_source(&a, &mut Interner::new(), &index, &source)
            .iter()
            .map(|d| d.rule_id)
            .collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "{label}");
    }
}

/// rigor-rs#1318 (PR #1309 review): a same-last-name-segment class's
/// superseded def-node slot must not cancel another namespace's fold, and an
/// extend-only base class extending a module with an instance `def` is a
/// known project class (reference `fold_extends_into_singleton_tables` +
/// `known_user_class?`).
#[test]
fn singleton_fold_withhold_regressions_issue_1318() {
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "unrelated Bar::Foo class_methods def does not cancel Foo",
            "class Foo\n  def self.helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\nmodule Bar\n  module Foo\n    extend ActiveSupport::Concern\n    class_methods do\n      def helper = compute\n    end\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
        (
            "unrelated Bar::Foo instance def+attr_reader does not cancel Foo",
            "class Foo\n  def self.helper = true\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\nmodule Bar\n  module Foo\n    def helper; end\n    attr_reader :helper\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
        (
            "concern B ClassMethods attr_reader does not cancel concern A",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule B\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n    attr_reader :helper\n  end\nend\nclass Foo\n  include A\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
        (
            "concern B conditional ClassMethods def does not cancel A",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule B\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = compute if $x\n  end\nend\nclass Foo\n  include A\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
        (
            "extend-only base class is a known project class",
            "module P\n  def helper = true\nend\nclass Base\n  extend P\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
        (
            "extend-only base class true positive nil method",
            "module P\n  def logger = nil\nend\nclass Base\n  extend P\nend\nclass Foo < Base\n  def self.m\n    logger.info(\"x\")\n  end\nend\n".to_string(),
            CALL_UNDEFINED_METHOD,
        ),
        (
            "extend-only base class true positive division by zero",
            "module P\n  def width = 0\nend\nclass Base\n  extend P\nend\nclass Foo < Base\n  def self.m\n    1 / width\n  end\nend\n".to_string(),
            FLOW_ALWAYS_RAISES,
        ),
        // Must-still-fire controls: an empty module extend stays unknown, and
        // a module with only a singleton def does not make the extender known.
        (
            "extend of an empty module stays unknown",
            "module P\nend\nclass Base\n  extend P\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "extend of a singleton-def-only module stays unknown",
            "module P\n  def self.helper = true\nend\nclass Base\n  extend P\nend\nclass Foo < Base\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        // A conditional def in the concern actually included still withholds.
        (
            "conditional def in the included concern still withholds",
            "module A\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = true\n  end\nend\nmodule B\n  extend ActiveSupport::Concern\n  class_methods do\n    def helper = compute if $x\n  end\nend\nclass Foo\n  include B\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        // PR #1327 round 1: nested eval receivers must qualify via
        // `eval_constant_receiver_prefix` (declared-name walk), not the
        // last segment / self-reopen shortcut alone.
        (
            "nested eval class_eval define_method",
            "module M\n  module P\n    def helper = true\n  end\n  P.class_eval do\n    define_method(:helper) { false }\n  end\n  class Foo\n    extend P\n    def self.m\n      y = 1 if helper\n      y.succ\n    end\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "nested eval class_eval alias_method",
            "module M\n  module P\n    def helper = true\n    def other = false\n  end\n  P.class_eval do\n    alias_method :helper, :other\n  end\n  class Foo\n    extend P\n    def self.m\n      y = 1 if helper\n      y.succ\n    end\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "nested eval class_eval alias",
            "module M\n  module P\n    def helper = true\n    def other = false\n  end\n  P.class_eval do\n    alias helper other\n  end\n  class Foo\n    extend P\n    def self.m\n      y = 1 if helper\n      y.succ\n    end\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "nested eval class_eval def_delegator",
            "module M\n  module P\n    def helper = true\n  end\n  P.class_eval do\n    extend Forwardable\n    def_delegator :@x, :helper\n  end\n  class Foo\n    extend P\n    def self.m\n      y = 1 if helper\n      y.succ\n    end\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "compact N::P.module_eval inside M",
            "module M\n  module N\n    module P\n      def helper = true\n    end\n  end\n  N::P.module_eval do\n    define_method(:helper) { false }\n  end\n  class Foo\n    extend N::P\n    def self.m\n      y = 1 if helper\n      y.succ\n    end\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "nested class Foo.class_eval define_method",
            "module M\n  class Foo\n    def helper = true\n    def m\n      y = 1 if helper\n      y.succ\n    end\n  end\n  Foo.class_eval do\n    define_method(:helper) { nil }\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "nested class Foo.class_eval alias_method",
            "module M\n  class Foo\n    def helper = true\n    def other = false\n    def m\n      y = 1 if helper\n      y.succ\n    end\n  end\n  Foo.class_eval do\n    alias_method :helper, :other\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "inherited Base.class_eval define_method",
            "module M\n  class Base\n    def helper = true\n  end\n  class Foo < Base\n    def m\n      y = 1 if helper\n      y.succ\n    end\n  end\n  Base.class_eval do\n    define_method(:helper) { nil }\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "ClassMethods.module_eval after module ClassMethods via extend",
            "module M\n  module ClassMethods\n    def helper = true\n  end\n  ClassMethods.module_eval do\n    define_method(:helper) { false }\n  end\nend\nclass Foo\n  extend M::ClassMethods\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "included P.class_eval define_method",
            "module M\n  module P\n    def helper = true\n  end\n  class Foo\n    include P\n    def m\n      y = 1 if helper\n      y.succ\n    end\n  end\n  P.class_eval do\n    define_method(:helper) { nil }\n  end\nend\n".to_string(),
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
    ];
    for (label, src, rule) in cases {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [rule], "{label}: {src}");
    }
    // Inverse: a later define_method that replaces a nil def must not
    // emit a port-only undefined-method (the original def is superseded).
    let silent = [
        (
            "nested class Foo.class_eval inverse",
            "module M\n  class Foo\n    def helper = nil\n    def m\n      helper.foo\n    end\n  end\n  Foo.class_eval do\n    define_method(:helper) { 1 }\n  end\nend\n",
        ),
        (
            "nested eval class_eval inverse",
            "module M\n  module P\n    def helper = nil\n  end\n  P.class_eval do\n    define_method(:helper) { 1 }\n  end\n  class Foo\n    extend P\n    def self.m\n      helper.foo\n    end\n  end\nend\n",
        ),
    ];
    for (label, src) in silent {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert!(ids.is_empty(), "{label}: {src} -> {ids:?}");
    }
}

/// rigor-rs#1330 (PR #1327 review): a `self::` eval receiver anchors on the
/// enclosing self (`eval_receiver_prefix`'s `self_anchored_tail` arm) so its
/// superseded def-node mark reaches the nested class, and a rooted or compact
/// ancestor resolves through the recorded declaration-site header nesting
/// instead of the subclass's own peeled name; a conditional override def is a
/// discovered definer that still degrades the base fold.
#[test]
fn self_eval_receiver_and_rooted_ancestor_issue_1330() {
    let silent = [
        (
            "self::T.class_eval define_method",
            "class Foo\n  class T\n    def helper = nil\n    def m\n      helper.foo\n    end\n  end\n  self::T.class_eval do\n    define_method(:helper) { 1 }\n  end\nend\n",
        ),
        (
            "self::T.class_eval alias_method",
            "class Foo\n  class T\n    def helper = nil\n    def other = 1\n    def m\n      helper.foo\n    end\n  end\n  self::T.class_eval do\n    alias_method :helper, :other\n  end\nend\n",
        ),
        (
            "self::T.class_eval alias",
            "class Foo\n  class T\n    def helper = nil\n    def other = 1\n    def m\n      helper.foo\n    end\n  end\n  self::T.class_eval do\n    alias helper other\n  end\nend\n",
        ),
        (
            "self::N::P.module_exec define_method",
            "class Foo\n  class N\n    class P\n      def helper = nil\n      def m\n        helper.foo\n      end\n    end\n  end\n  self::N::P.module_exec do\n    define_method(:helper) { 1 }\n  end\nend\n",
        ),
        (
            "nested eval self::T",
            "class Foo\n  class T\n    def helper = nil\n    def m\n      helper.foo\n    end\n  end\n  Foo.class_eval do\n    self::T.class_eval do\n      define_method(:helper) { 1 }\n    end\n  end\nend\n",
        ),
    ];
    for (label, src) in silent {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert!(ids.is_empty(), "{label}: {src} -> {ids:?}");
    }
    let cases: Vec<(&str, &str, &str)> = vec![
        // Must-still-fire controls: another receiver / namespace does not
        // supersede the original class's def.
        (
            "self::Other.class_eval control",
            "class Foo\n  class T\n    def helper = nil\n    def m\n      helper.foo\n    end\n  end\n  class Other; end\n  self::Other.class_eval do\n    define_method(:helper) { 1 }\n  end\nend\n",
            CALL_UNDEFINED_METHOD,
        ),
        (
            "T.class_eval in another namespace control",
            "class Foo\n  class T\n    def helper = nil\n    def m\n      helper.foo\n    end\n  end\nend\nclass Other\n  class T\n  end\n  T.class_eval do\n    define_method(:helper) { 1 }\n  end\nend\n",
            CALL_UNDEFINED_METHOD,
        ),
        // Rooted / compact ancestor resolution and conditional overrides.
        (
            "rooted ancestor conditional override",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass P::Foo < ::Foo\n  def helper = 1 if $x\nend\n",
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "rooted ancestor plain override",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass P::Foo < ::Foo\n  def helper = 1\nend\n",
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "rooted include",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass P::Foo\n  include ::Foo\n  def helper = 1\nend\n",
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "nested rooted ancestor",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nmodule P\n  class Foo < ::Foo\n    def helper = 1 if $x\n  end\nend\n",
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        (
            "compact unrooted ancestor",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass P::Foo < Foo\n  def helper = 1 if $x\nend\n",
            CALL_POSSIBLE_NIL_RECEIVER,
        ),
        // Must-still-fire controls: no override, and an unrelated override,
        // both keep folding the base's nil condition.
        (
            "rooted subclass without override control",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass P::Foo < ::Foo\nend\n",
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
        (
            "unrelated conditional override control",
            "module P; end\nclass Foo\n  def helper = nil\n  def m\n    y = 1 if helper\n    y.succ\n  end\nend\nclass Unrelated\n  def helper = 1 if $x\nend\n",
            FLOW_ALWAYS_TRUTHY_CONDITION,
        ),
    ];
    for (label, src, rule) in cases {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [rule], "{label}: {src}");
    }
}

/// rigor-rs#1283: the reference's `each_hooked_mixin` runs `:included` only
/// when `includes.count(raw) > prepends.count(raw)`, and a prepended name is
/// also listed in the (set-shaped) `includes` table, so a module both included
/// and prepended runs only its `prepended` hook. Its `included` hook must not
/// open the singleton chain and veto the toplevel `def`.
#[test]
fn module_included_and_prepended_runs_only_the_prepended_hook() {
    let both = |hook: &str, order: &str| {
        format!(
            "def helper = true\nmodule M\n  def self.{hook}(base)\n    base.extend(*X)\n  end\nend\nclass Foo\n{order}  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    let binds = vec![
        both("included", "  include M\n  prepend M\n"),
        both("included", "  prepend M\n  include M\n"),
        "def helper = true\nmodule M\n  class << self\n    def included(base)\n      base.extend(*X)\n    end\n  end\nend\nclass Foo\n  include M\n  prepend M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
        "def helper = true\nmodule M\n  def self.included(base)\n    base.extend(*X)\n  end\nend\nclass Foo\n  def self.a\n    include M\n  end\n  def self.b\n    prepend M\n  end\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n".to_string(),
    ];
    for src in binds {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "for {src}");
    }
    // Cross-file: the include and the prepend may live in different files;
    // the folded tables still run only the prepended hook.
    for (hook, expected) in [
        ("included", FLOW_ALWAYS_TRUTHY_CONDITION),
        ("prepended", CALL_POSSIBLE_NIL_RECEIVER),
    ] {
        let module =
            format!("module M\n  def self.{hook}(base)\n    base.extend(*X)\n  end\nend\n");
        let include_file = "def helper = true\nclass Foo\n  include M\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n";
        let srcs = [
            module,
            include_file.to_string(),
            include_file.replace("include M", "prepend M"),
        ];
        let asts: Vec<_> = srcs.iter().map(|s| lower(&parse(s.as_bytes()))).collect();
        let refs: Vec<&LoweredAst> = asts.iter().collect();
        let index = CoreIndex::new();
        let source = rigor_infer::SourceIndex::build_project(&refs, &index);
        let ids: Vec<_> = analyze_with_source(&asts[1], &mut Interner::new(), &index, &source)
            .iter()
            .map(|d| d.rule_id)
            .collect();
        assert_eq!(ids, [expected], "cross-file {hook} hook");
    }
    // Must-keep controls: the matching hook on the sole edge, and the
    // prepended hook on a module written both ways, still veto the def.
    for src in [
        both("included", "  include M\n"),
        both("prepended", "  prepend M\n"),
        both("prepended", "  include M\n  prepend M\n"),
    ] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
}

/// rigor-rs#1283: `singleton_class.send(:include, self)` taints the owner's
/// singleton order only — the reference's `unnamed_singleton_include?` reads
/// the outer call name, which is `send`, not `include`, so no UNNAMED mark is
/// listed and the toplevel `def` stays visible. The direct
/// `singleton_class.include(self)` keeps the UNNAMED veto.
#[test]
fn singleton_class_send_include_self_does_not_taint_unnamed() {
    let util = |body: &str| {
        format!(
            "def helper = true\nmodule Util\n  {body}\n  def self.m\n    y = 1 if helper\n    y.succ\n  end\nend\n"
        )
    };
    for body in [
        "singleton_class.send(:include, self)",
        "singleton_class.public_send(:include, self)",
        "singleton_class.__send__(:include, self)",
        "singleton_class.send(:prepend, self)",
    ] {
        let src = util(body);
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "for {src}");
    }
    for body in [
        "singleton_class.include(self)",
        "singleton_class.prepend(self)",
    ] {
        let src = util(body);
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "for {src}");
    }
}

/// rigor-rs#1237: a project `sig/` answers `nil?` ahead of the core fold.
#[test]
fn project_sig_nil_question_does_not_fold() {
    let check = |label: &str, rbs: &str, src: &str| {
        let dir = std::env::temp_dir()
            .join(format!("rigor-rules-sig1237-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp sig dir");
        std::fs::write(dir.join("t.rbs"), rbs).expect("write sig");
        let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
        let ast = lower(&parse(src.as_bytes()));
        let source = rigor_infer::SourceIndex::build_project(&[&ast], &index);
        let ids: Vec<_> = analyze_with_source(&ast, &mut Interner::new(), &index, &source)
            .iter()
            .map(|d| d.rule_id)
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        ids
    };
    let plain = nil_guard_in("", "class Foo", "", "m");
    let sub = nil_guard_in("", "class Foo < Base", "", "m");
    for (label, rbs, src) in [
        ("bool", "class Foo\n  def nil?: () -> bool\nend\n", &plain),
        ("basic", "class Foo < BasicObject\nend\n", &plain),
        ("super", "class Base\n  def nil?: () -> bool\nend\n", &sub),
    ] {
        assert_eq!(check(label, rbs, src), [CALL_POSSIBLE_NIL_RECEIVER], "sig {label}");
    }
    assert!(
        !check("plain", "class Foo\nend\n", &plain).contains(&CALL_POSSIBLE_NIL_RECEIVER),
        "a sig without `nil?` still folds"
    );
}

/// rigor-rs#1241: a project `sig/` `nil?` literal return folds, for implicit
/// and explicit `self` alike.
#[test]
fn project_sig_nil_literal_return_folds() {
    for (decl, polarity) in [("false", "truthy"), ("true", "falsey")] {
        for (suffix, expr) in [("implicit", "!nil?"), ("explicit", "!self.nil?")] {
            let rbs = format!("class Foo\n  def nil?: () -> {decl}\nend\n");
            let src = format!(
                "class Foo\n  def m\n    y = 1 if {expr}\n    y.succ\n  end\nend\n"
            );
            let diags = run_with_project_sig(
                &format!("nil-literal-{decl}-{suffix}"),
                &rbs,
                src.as_bytes(),
            );
            let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
            assert_eq!(
                ids,
                [FLOW_ALWAYS_TRUTHY_CONDITION],
                "sig -> {decl}, {expr}: {diags:?}"
            );
            assert!(
                diags[0].message.contains(&format!("always {polarity}")),
                "sig -> {decl}, {expr}: {diags:?}"
            );
        }
    }
}

/// rigor-rs#1269: a project-sig class whose RBS definition does not build
/// (missing include / superclass) has no signature surface on the reference,
/// so its declared return must not answer ahead of the project body.
#[test]
fn unbuildable_project_sig_declines_concrete_return() {
    let without_coverage = |mut diags: Vec<Diagnostic>| {
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };

    let label_sig = "class Foo\n  include Missing\n  def label: () -> String\nend\n";
    let label_src = b"class Foo\n  def label = compute\n  def go = label.squish\nend\n";
    assert!(
        without_coverage(run_with_project_sig(
            "unbuildable-label",
            label_sig,
            label_src
        ))
        .is_empty(),
        "an unbuildable signature must not type label as String"
    );
    // Falling through to the body keeps the reference's literal typing.
    let literal_src = b"class Foo\n  def label = \"x\"\n  def go = label.squish\nend\n";
    let literal = without_coverage(run_with_project_sig(
        "unbuildable-label-literal",
        label_sig,
        literal_src,
    ));
    assert_eq!(
        literal.len(),
        1,
        "literal body must still fire, got {literal:?}"
    );
    assert_eq!(literal[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(literal[0].message, "undefined method `squish' for \"x\"");

    let pred_sig = "class Foo < Missing::Base\n  def ready?: () -> true\nend\n";
    let pred_src =
        b"class Foo\n  def ready? = compute\n  def go\n    return 1 unless ready?\n  end\nend\n";
    assert!(
        without_coverage(run_with_project_sig("unbuildable-pred", pred_sig, pred_src)).is_empty(),
        "an unbuildable predicate signature must not fold the condition"
    );

    let nil_sig = "class Foo\n  include Missing\n  def nil?: () -> true\nend\n";
    let nil_src =
        b"class Foo\n  def nil? = compute\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let nil_diags = without_coverage(run_with_project_sig("unbuildable-nil", nil_sig, nil_src));
    assert_eq!(
        nil_diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [CALL_POSSIBLE_NIL_RECEIVER],
        "unbuildable nil? sig must not fold, got {nil_diags:?}"
    );
}

/// rigor-rs#1269 review: an incomplete port ancestor walk (interfaces, class
/// aliases, module aliases) is not an RBS build failure; the signature still
/// answers ahead of the project body.
#[test]
fn project_sig_interface_and_alias_links_keep_the_signature() {
    let cases = [
        (
            "interface",
            "interface _Interface\nend\nclass Foo\n  include _Interface\n  def enabled?: () -> bool\n  def label: () -> String\nend\n",
        ),
        (
            "to-s",
            "class Foo\n  include _ToS\n  def enabled?: () -> bool\n  def label: () -> String\nend\n",
        ),
        (
            "class-alias",
            "class Base\nend\nclass Base2 = Base\nclass Foo < Base2\n  def enabled?: () -> bool\n  def label: () -> String\nend\n",
        ),
        (
            "module-alias",
            "module M\nend\nmodule M2 = M\nclass Foo\n  include M2\n  def enabled?: () -> bool\n  def label: () -> String\nend\n",
        ),
    ];
    for (label, rbs) in cases {
        let bool_src =
            b"class Foo\n  def enabled? = false\n  def go\n    return 1 if enabled?\n    2\n  end\nend\n";
        let diags = run_with_project_sig(&format!("{label}-bool"), rbs, bool_src);
        assert!(
            !diags.iter().any(|d| d.rule_id == FLOW_ALWAYS_TRUTHY_CONDITION),
            "{label}: bool signature must stay silent over a literal body, got {diags:?}"
        );

        let string_src = b"class Foo\n  def label = compute\n  def go = label.squish\nend\n";
        let diags: Vec<_> = run_with_project_sig(&format!("{label}-string"), rbs, string_src)
            .into_iter()
            .filter(|d| d.rule_id != "rbs.coverage.definition-build-failed")
            .collect();
        assert_eq!(
            diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
            [CALL_UNDEFINED_METHOD],
            "{label}: String signature must still fire, got {diags:?}"
        );
        assert!(diags[0].message.contains("for String"), "got {diags:?}");
    }
}

/// rigor-rs#1269 review: an unbuildable module still reaches the reference's
/// `Nominal[Object]` fallback for Object/Kernel names.
#[test]
fn unbuildable_module_keeps_object_fallback() {
    let rbs = "module Foo\n  include Missing\nend\n";
    let src = b"module Foo\n  def hash = \"x\"\n  def to_s = 1\n  def go\n    hash.abs\n    to_s.squeeze\n  end\nend\n";
    let diags: Vec<_> = run_with_project_sig("unbuildable-module-object", rbs, src)
        .into_iter()
        .filter(|d| d.rule_id != "rbs.coverage.definition-build-failed")
        .collect();
    assert!(
        diags.is_empty(),
        "unbuildable module must keep the Object fallback, got {diags:?}"
    );
}

/// rigor-rs#1269: a nearer `alias` in the RBS wins over an inherited `def`
/// of the same name; an inherited def must not shadow the class's own alias.
#[test]
fn nearer_rbs_alias_shadows_inherited_def() {
    let alias_sig = "class Base\n  def title: () -> String\nend\nclass Foo < Base\n  def heading: () -> Symbol\n  alias title heading\nend\n";
    let alias_src =
        b"class Foo < Base\n  def title = heading\n  def heading = compute\n  def go = title.to_proc\nend\n";
    assert!(
        run_with_project_sig("alias-title", alias_sig, alias_src).is_empty(),
        "a nearer alias must answer Symbol, not the inherited String"
    );

    let to_s_sig = "class Base\n  def to_s: () -> String\nend\nclass Foo < Base\n  def label: () -> Symbol\n  alias to_s label\nend\n";
    let to_s_src =
        b"class Foo < Base\n  def to_s = label\n  def label = compute\n  def go = to_s.to_proc\nend\n";
    assert!(
        run_with_project_sig("alias-to-s", to_s_sig, to_s_src).is_empty(),
        "a nearer alias must answer Symbol, not the inherited String"
    );

    let nil_sig = "class Base\n  def nil?: () -> false\nend\nclass Foo < Base\n  def yes: () -> true\n  alias nil? yes\nend\n";
    let nil_src = b"class Foo < Base\n  def nil? = yes\n  def yes = compute\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("alias-nil", nil_sig, nil_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [FLOW_ALWAYS_TRUTHY_CONDITION],
        "alias nil? -> true must fold falsey, got {diags:?}"
    );
    assert!(diags[0].message.contains("always falsey"), "got {diags:?}");
}

/// rigor-rs#1269: an inherited project-sig `nil?` yields to the class's own
/// `def nil?` (body-typed), while an absent own def still inherits the sig.
#[test]
fn inherited_project_sig_nil_question_yields_to_own_def() {
    let rbs = "class Base\n  def nil?: () -> false\nend\nclass Foo < Base\nend\n";
    let compute_src = b"class Foo < Base\n  def nil? = compute\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("inherited-nil-compute", rbs, compute_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [CALL_POSSIBLE_NIL_RECEIVER],
        "own def nil? must win over inherited sig, got {diags:?}"
    );

    let literal_src = b"class Foo < Base\n  def nil? = true\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("inherited-nil-literal", rbs, literal_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [FLOW_ALWAYS_TRUTHY_CONDITION],
        "literal body true must fold falsey, got {diags:?}"
    );
    assert!(diags[0].message.contains("always falsey"), "got {diags:?}");

    let inherited_src = b"class Foo < Base\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("inherited-nil-sig", rbs, inherited_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [FLOW_ALWAYS_TRUTHY_CONDITION],
        "inherited sig without an own def still folds, got {diags:?}"
    );
    assert!(diags[0].message.contains("always truthy"), "got {diags:?}");
}

/// rigor-rs#1269: a member-level `%a{rigor:v1:return: …}` override replaces
/// the declared return; the port declines rather than folding the declared
/// literal (`nil? -> true` under a `return: String` override must not fire
/// always-truthy).
#[test]
fn return_override_annotation_declines_concrete_nil_return() {
    let rbs = "class Foo\n  %a{rigor:v1:return: String}\n  def nil?: () -> true\nend\n";
    let src =
        b"class Foo\n  def nil? = compute\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("return-override-nil", rbs, src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [CALL_POSSIBLE_NIL_RECEIVER],
        "return override must decline the declared true, got {diags:?}"
    );
}

/// rigor-rs#1269 review: the directive requires whitespace after the colon
/// and is not carried through an `alias` member.
#[test]
fn return_override_annotation_requires_space_and_skips_alias() {
    let no_space = "class Foo\n  %a{rigor:v1:return:Symbol}\n  def label: () -> String\nend\n";
    let src = b"class Foo\n  def label = compute\n  def go = label.squish\nend\n";
    let diags = run_with_project_sig("return-override-no-space", no_space, src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [CALL_UNDEFINED_METHOD],
        "a no-space directive must keep the declared String, got {diags:?}"
    );
    assert!(diags[0].message.contains("for String"), "got {diags:?}");

    let alias = "class Foo\n  %a{rigor:v1:return: String}\n  def q: () -> true\n  alias nil? q\nend\n";
    let alias_src =
        b"class Foo\n  def nil? = compute\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("return-override-alias", alias, alias_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [FLOW_ALWAYS_TRUTHY_CONDITION],
        "an alias must keep the declared true, got {diags:?}"
    );
    assert!(diags[0].message.contains("always falsey"), "got {diags:?}");
}

/// rigor-rs#1269 must-still-fire controls: a buildable signature still answers
/// ahead of the body.
#[test]
fn concrete_rbs_return_must_still_fire() {
    let label_sig = "class Foo\n  def label: () -> String\nend\n";
    let label_src = b"class Foo\n  def label = compute\n  def go = label.squish\nend\n";
    let diags = run_with_project_sig("control-label", label_sig, label_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [CALL_UNDEFINED_METHOD],
        "buildable String return must still fire, got {diags:?}"
    );
    assert!(diags[0].message.contains("for String"), "got {diags:?}");

    let nil_sig = "class Foo\n  def nil?: () -> false\nend\n";
    let nil_src =
        b"class Foo\n  def nil? = compute\n  def go\n    y = 1 if !nil?\n    y.succ\n  end\nend\n";
    let diags = run_with_project_sig("control-nil", nil_sig, nil_src);
    assert_eq!(
        diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [FLOW_ALWAYS_TRUTHY_CONDITION],
        "buildable false nil? must still fold truthy, got {diags:?}"
    );
    assert!(diags[0].message.contains("always truthy"), "got {diags:?}");
}

/// rigor-rs#1253: an absolute `::Name` return keeps its root spelling, while
/// a relative name still resolves through the enclosing namespace.
#[test]
fn project_sig_absolute_return_stays_rooted() {
    let abs_rbs = "class Config\n  def path: () -> String\nend\nmodule App\n  class String\n    def odd: () -> Integer\n  end\n  class Config\n    def env: () -> Symbol\n  end\n  class Server\n    def label: () -> ::String\n    def config: () -> ::Config\n  end\nend\n";
    let abs_src = b"module App\n  class Server\n    def label = \"server\"\n    def config = 1\n    def go = label.upcase\n    def go2 = config.path\n    def go3 = label.upcase.zzz\n    def go4 = config.env\n  end\nend\n";
    let diags = run_with_project_sig("abs-return-rooted", abs_rbs, abs_src);
    assert_eq!(
        diags.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
        [
            "undefined method `zzz' for String",
            "undefined method `env' for Config",
        ],
        "absolute returns resolve at root, got {diags:?}"
    );

    let rel_rbs = "module App\n  class String\n    def odd: () -> Integer\n  end\n  class Config\n    def env: () -> Symbol\n  end\n  class Server\n    def label: () -> String\n    def config: () -> Config\n  end\nend\n";
    let rel_src = b"module App\n  class Server\n    def label = \"server\"\n    def config = 1\n    def go = label.odd\n    def go2 = config.env\n    def go3 = label.upcase\n    def go4 = config.path\n  end\nend\n";
    let diags = run_with_project_sig("rel-return-ns", rel_rbs, rel_src);
    assert_eq!(
        diags.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
        [
            "undefined method `upcase' for App::String",
            "undefined method `path' for App::Config",
        ],
        "relative returns resolve through App, got {diags:?}"
    );
}

#[test]
fn nil_receiver_silent_on_method_present_on_nilclass() {
    // `to_s` lives on NilClass ⇒ the call is sound on the nil arm ⇒ silent
    // (matches NilClass's tiny method set: to_s/to_a/inspect/nil?/…).
    let src = b"def f\n  s = String.new\n  x = s.byteslice(0, 2)\n  x.to_s\nend\n";
    assert!(nil_diags(src).is_empty(), "to_s is on NilClass ⇒ silent");
}

#[test]
fn nil_receiver_silent_on_guards() {
    // Every guard form the decline scan recognizes ⇒ ZERO diagnostics
    // (each verified against the oracle, which narrows and stays silent).
    let prelude = "def f\n  s = String.new\n  x = s.byteslice(0, 2)\n";
    let cases: &[&str] = &[
        // `.nil?` guard then use.
        "  return if x.nil?\n  x.upcase\nend\n",
        // truthy guard via `unless`.
        "  raise unless x\n  x.upcase\nend\n",
        // x in an `if` predicate.
        "  if x then x.upcase end\nend\n",
        // x as a `&&` operand.
        "  x && x.upcase\nend\n",
        // safe-nav on x.
        "  x&.upcase\nend\n",
        // reassignment guarded by nil?.
        "  x = \"d\" if x.nil?\n  x.upcase\nend\n",
        // `||=` reassignment (op-write).
        "  x ||= \"d\"\n  x.upcase\nend\n",
    ];
    for tail in cases {
        let src = format!("{prelude}{tail}");
        let diags = nil_diags(src.as_bytes());
        assert!(
            diags.is_empty(),
            "guarded case must be silent:\n{src}\ngot {diags:?}"
        );
    }
}

#[test]
fn nil_receiver_silent_on_dynamic_and_chained_receiver() {
    // RHS receiver is a method param (Dynamic) ⇒ no known core class ⇒ no
    // mint. And a chained `n.to_s.byteslice` (n.to_s is Dynamic) ⇒ silent.
    let param = b"def f(s)\n  x = s.byteslice(0, 2)\n  x.upcase\nend\n";
    assert!(nil_diags(param).is_empty(), "Dynamic RHS receiver ⇒ silent");
    let chained = b"def f(n)\n  x = n.to_s.byteslice(0, 2)\n  x.upcase\nend\n";
    assert!(nil_diags(chained).is_empty(), "chained Dynamic ⇒ silent");
}

#[test]
fn nil_receiver_silent_on_non_nilable_return() {
    // `s.upcase -> String` (NOT nilable) ⇒ no nil minted ⇒ silent even
    // though `lenght` is absent (that path is undefined-method's job, and
    // here `length` is present so nothing fires at all).
    let src = b"def f\n  s = String.new\n  x = s.upcase\n  x.length\nend\n";
    assert!(
        nil_diags(src).is_empty(),
        "non-nilable return must not mint nil"
    );
}

// --- rigor-rs#352: String `[]=`/`||=`/index-target widening + nilable reads ---
//
// The reference's `StringMutation.widen_constant` (string_mutation.rb) drops a
// literal String's value pin to `Nominal[String]` under an in-place mutator —
// `[]=` included — and `String#[]` is RBS `String?`, so a post-mutation
// `s[k]` reads `String | nil`: a DIRECT chained call dispatches on the
// non-nil fragment (`try_non_nil_receiver_retry`), and a local assigned from
// the read is a `call.possible-nil-receiver` source. Every row below was
// probed byte-exact against the pinned reference (`e59b7b89`).

/// Post-`[]=` chained reads must not report `undefined-method` — the FP the
/// issue reports. The read is `String | nil`; `frobnicate_zzz` is absent on
/// BOTH arms, so nothing fires (the reference stays silent).
#[test]
fn string_index_write_then_chained_read_is_silent() {
    for src in [
        b"s = \"abc\"; s[0] = 5; s[0].frobnicate_zzz\n".as_slice(),
        b"s = \"abc\"; s[0] ||= \"x\"; s[0].frobnicate_zzz\n".as_slice(),
        b"s = \"abc\"; s[0], z = 5, 6; s[0].frobnicate_zzz\n".as_slice(),
        b"s = \"abc\"; s << \"x\"; s[0].frobnicate_zzz\n".as_slice(),
        b"s = \"abc\"; s.upcase!; s[0].frobnicate_zzz\n".as_slice(),
    ] {
        assert!(
            run(src).is_empty(),
            "post-mutation chained read must be silent: {:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
}

/// The non-nil retry still types a DEFINED String method through the
/// `String | nil` receiver: `s[0].strip` answers `String`, so a bad method on
/// the RESULT witnesses `for String` exactly like the reference.
#[test]
fn string_index_write_strip_chain_witnesses_on_string() {
    let diags = run(b"s = \"abc\"; s[0] = 5; s[0].strip.frobnicate_zzz\n");
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d.message, "undefined method `frobnicate_zzz' for String");
}

/// A local assigned from the post-mutation read is `String | nil`: `upcase`
/// is absent on NilClass and present on String ⇒ `possible-nil-receiver`
/// fires, for every store form that widens `s` (`[]=`, compound `+=`/`&&=`,
/// masgn / `for` / `rescue` index targets, and other String mutators).
#[test]
fn string_index_write_assigned_read_fires_possible_nil() {
    for src in [
        b"s = \"abc\"; s[0] = 5; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s[0] += \"x\"; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s[0] &&= \"x\"; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s[0], z = 5, 6; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; for s[0] in [5]; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; begin; raise; rescue => s[0]; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s << \"x\"; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s.upcase!; x = s[0]; x.upcase\n".as_slice(),
    ] {
        let diags = nil_diags(src);
        assert_eq!(
            diags.len(),
            1,
            "expected one possible-nil diag for {:?}, got {diags:?}",
            std::str::from_utf8(src).unwrap()
        );
        assert_eq!(
            diags[0].message,
            "possible nil receiver: `upcase' is undefined on NilClass"
        );
    }
}

/// rigor-rs#352 review: a REBIND of the index-target local inside the `for` /
/// `begin-rescue` construct wins over the `[]=` widening — the post-construct
/// join types `s` from the pre-construct binding and the rebound value, so
/// `x = s[0]` is not a nilable `String | nil` source and `x.upcase` stays
/// silent. Every row probed silent on the reference; the port previously
/// reinserted the PRE-construct `[]=` widening over the rebind's Dynamic and
/// fired `call.possible-nil-receiver`.
#[test]
fn string_index_target_rebind_inside_construct_wins() {
    for src in [
        b"s = \"abc\"; for s[0] in [5]; s = \"q\"; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; for s[0] in [5]; z, s = 1, \"q\"; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; for s[0] in [5]; s = \"q\"; s = \"r\"; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; for s[0] in [5]; if true; s = \"q\"; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"s = \"abc\"; for s, s[0] in [[1,2]]; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; begin; raise; rescue => s[0]; s = \"q\"; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"s = \"abc\"; begin; raise; rescue => s[0]; ensure; s = \"q\"; end; x = s[0]; x.upcase\n"
            .as_slice(),
        // A chained call on the indexed read after a body rebind is silent on
        // both engines (the receiver is not a known-nilable source).
        b"s = \"abc\"; for s[0] in [5]; s = \"q\"; end; s[0].frobnicate\n".as_slice(),
        b"s = \"abc\"; begin; raise; rescue => s[0]; s = \"q\"; end; s[0].frobnicate\n"
            .as_slice(),
    ] {
        assert!(
            nil_diags(src).is_empty(),
            "body rebind must win over the []= widening: {:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
}

/// rigor-rs#352 review round 2: a PATTERN binding inside the `for`/`rescue`
/// span rebinds the index-target local too — `in [s]`, `in Integer => s`,
/// `v => s`, `v in [s]` all bind `s` on the oracle. `Node::UnmodeledWrite`
/// now carries those names so the rebind/widen censuses grade them like a
/// plain write. All probed silent on the reference; the port previously kept
/// the pre-construct `[]=` widening and fired `possible-nil-receiver`.
#[test]
fn string_index_target_pattern_rebind_inside_construct_wins() {
    for src in [
        b"v = 1; s = \"abc\"; for s[0] in [5]; case v; in [s]; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"v = 1; s = \"abc\"; for s[0] in [5]; case v; in Integer => s; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"v = 1; s = \"abc\"; for s[0] in [5]; case v; in s; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"v = 1; s = \"abc\"; for s[0] in [5]; case v; in {a: s}; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"v = 1; s = \"abc\"; for s[0] in [5]; v => s; end; x = s[0]; x.upcase\n".as_slice(),
        b"v = 1; s = \"abc\"; for s[0] in [5]; v in [s]; end; x = s[0]; x.upcase\n".as_slice(),
        b"v = 1; s = \"abc\"; for s[0] in [5]; if v in [s]; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"s = \"abc\"; begin; raise; rescue => s[0]; case 1; in [s]; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        // No construct at all: a straight-line `case`/`in` rebinds `s` after
        // the `[]=` mutation — the widen census needs the names too.
        b"s = \"abc\"; s[0] = 5; case 1; in [s]; end; x = s[0]; x.upcase\n".as_slice(),
        b"v = 1; s = \"abc\"; if v in [s]; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = String.new; for s[0] in [5]; case 1; in [s]; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
    ] {
        assert!(
            nil_diags(src).is_empty(),
            "pattern rebind must count like a plain rebind: {:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
    // Controls: a pattern binding a DIFFERENT local does not touch `s`; a
    // compound index write inside the body still mutates `s` — both fire.
    for src in [
        b"v = 1; s = \"abc\"; for s[0] in [5]; case v; in [w]; end; end; x = s[0]; x.upcase\n"
            .as_slice(),
        b"s = \"abc\"; for s[0] in [5]; s[0] += \"x\"; end; x = s[0]; x.upcase\n".as_slice(),
    ] {
        assert_eq!(
            nil_diags(src).len(),
            1,
            "unrelated binding / mutation must keep firing: {:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
}

/// Measured declines against the reference (the zero-FP-safe side): a
/// `s = nil` body arm joins `s` to `String | nil`, which the reference reads
/// as a nilable `[]` RECEIVER on `s[0]`; `s += "z"` is an op-write rebind the
/// reference still reads String-ish. The port keeps the conservatively
/// `Dynamic` binding and declines. Pinned silent so a future join-model fix
/// updates the pin deliberately.
#[test]
fn string_index_target_rebind_declined_gaps() {
    for src in [
        b"s = \"abc\"; for s[0] in [5]; s = nil; end; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; for s[0] in [5]; s = nil; end; s[0].frobnicate\n".as_slice(),
        b"s = \"abc\"; for s[0] in [5]; s += \"z\"; end; x = s[0]; x.upcase\n".as_slice(),
    ] {
        assert!(
            nil_diags(src).is_empty(),
            "documented decline vs the reference: {:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
}

/// `s[k] ||= v` on a `String` carrier records NOTHING — the reference's
/// `verbatim_slot?` admits only `Hash`/`Array` (a String's `[]=` splices;
/// rigor-rs#694) — so `x = s[0]` binds the nilable `String | nil` element
/// read and `x.upcase` fires `possible-nil`. A later `[]=`/masgn store or a
/// rebind of `s` reads the same nilable element (each probed against the
/// reference).
#[test]
fn string_index_or_write_slot_narrowing() {
    // No record: the nilable element read fires `possible-nil`.
    let diags = nil_diags(b"s = \"abc\"; s[0] ||= \"x\"; x = s[0]; x.upcase\n");
    assert_eq!(
        diags.len(),
        1,
        "nilable element read must fire possible-nil, got {diags:?}"
    );
    // Rebind of `s` drops the slot record ⇒ still silent: the fresh literal
    // folds `s[0]` to a concrete char (keystone declines a Constant receiver).
    assert!(
        nil_diags(b"s = \"abc\"; s[0] ||= \"x\"; s = \"abc\"; x = s[0]; x.upcase\n")
            .is_empty(),
        "rebind must drop the slot record"
    );
    // Nilable record / invalidated record ⇒ fires.
    for src in [
        b"s = \"abc\"; s[0] ||= nil; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s[0] ||= \"x\"; s[0] = 5; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s[0] ||= \"x\"; s[0], z = 5, 6; x = s[0]; x.upcase\n".as_slice(),
        b"s = \"abc\"; s[0] ||= \"x\"; s << \"y\"; x = s[0]; x.upcase\n".as_slice(),
    ] {
        let diags = nil_diags(src);
        assert_eq!(
            diags.len(),
            1,
            "expected one possible-nil diag for {:?}, got {diags:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
}

/// rigor-rs#499 — a String compound write's `current` read types like the
/// oracle's. rigor-rs#694 re-probed the rows: a `String` carrier fails the
/// reference's `verbatim_slot?` (`[]=` splices), so `s[k] op= v` records
/// NO slot and a later `x = s[k]` binds the unmodeled nilable element read
/// — `String | nil` on the oracle — which `x.upcase` reports as
/// `possible-nil`, not `for nil` and not the flat `for String`.
/// `s.index &&= 1` keeps `Integer | nil`, silent downstream; the in-range
/// lookup control still fires on its pinned char.
#[test]
fn string_compound_write_current_read_edges() {
    // Item 1: no slot record — the read is the nilable `String | nil`.
    let src = b"s = \"abc\"; s[9] ||= nil; x = s[9]; x.upcase\n";
    let diags = run(src);
    assert_eq!(
        diags.len(),
        1,
        "expected one `possible-nil` diag, got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(
        diags[0].message,
        "possible nil receiver: `upcase' is undefined on NilClass"
    );
    assert_eq!(diags[0].start_offset, 37, "reference @4:3");

    // A chained read through the same nilable element: `strip` answers on
    // both arms, `frobnicate` on the resulting `String`.
    let diags = run(b"s = \"abc\"; s[9] ||= nil; s[9].strip.frobnicate\n");
    assert_eq!(
        diags.len(),
        1,
        "expected one `frobnicate for String` diag, got {diags:?}"
    );
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `frobnicate' for String");

    // Item 2: `&&=` on a nilable zero-arg lookup types `Integer | nil`, so the
    // result (`nil | 1`) is silent downstream.
    assert!(
        run(b"s = \"abc\"; (s.index &&= 1).to_a\n").is_empty(),
        "`s.index &&= 1` must not collapse to `1`"
    );
    assert!(run(b"s = \"abc\"; (s.slice &&= 1).zz\n").is_empty());

    // Must-still-fire control: the plain in-range read keeps its pinned char.
    let diags = run(b"s = \"abc\"; s[0].frobnicate\n");
    assert_eq!(diags.len(), 1, "control must still fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `frobnicate' for \"a\"");
}

/// Methods defined on NilClass (`to_s`, `inspect`, `nil?`) never mint a
/// possible-nil diagnostic — the call is sound on the nil arm.
#[test]
fn string_index_read_nilclass_methods_stay_silent() {
    for src in [
        b"s = \"abc\"; s[0] = 5; x = s[0]; x.to_s.frobnicate_zzz\n".as_slice(),
        b"s = \"abc\"; s[0] = 5; x = s[0]; x.inspect.frobnicate_zzz\n".as_slice(),
        b"s = \"abc\"; s[0] = 5; x = s[0]; x.nil?.frobnicate_zzz\n".as_slice(),
    ] {
        assert!(
            nil_diags(src).is_empty(),
            "NilClass-defined method must not fire possible-nil: {:?}",
            std::str::from_utf8(src).unwrap()
        );
    }
}

#[test]
fn flags_wrong_arity_on_string_include() {
    // `String#include?` is arity (1, 1); two args is wrong-arity.
    let src = b"s = \"x\"\ns.include?(\"a\", \"b\")\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_WRONG_ARITY);
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.source_family, "builtin");
    assert_eq!(d.receiver_type.as_deref(), Some("String"));
    assert_eq!(d.method_name.as_deref(), Some("include?"));
    assert_eq!(
        d.message,
        "wrong number of arguments to `include?' on String (given 2, expected 1)"
    );
    // Anchored on the method-name token `include?`.
    assert_eq!(&src[d.start_offset..d.end_offset], b"include?");
}

#[test]
fn wrong_arity_renders_range_for_gsub() {
    // `String#gsub` is arity (1, 2); three args -> `expected 1..2`.
    let src = b"s = \"x\"\ns.gsub(\"a\", \"b\", \"c\")\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_WRONG_ARITY);
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.receiver_type.as_deref(), Some("String"));
    assert_eq!(d.method_name.as_deref(), Some("gsub"));
    assert_eq!(
        d.message,
        "wrong number of arguments to `gsub' on String (given 3, expected 1..2)"
    );
}

#[test]
fn correct_arity_is_silent() {
    // 1-arg include?, 1-arg and 2-arg gsub are all within envelope.
    assert!(run(b"s = \"x\"\ns.include?(\"a\")\n").is_empty());
    assert!(run(b"s = \"x\"\ns.gsub(\"a\")\n").is_empty());
    assert!(run(b"s = \"x\"\ns.gsub(\"a\", \"b\")\n").is_empty());
}

/// rigor-rs#1321 — a method added to a reopened core class must not fire on
/// the literal/shape results the reference keeps out of the user-method tier
/// (`split`/`sort`/`merge`/`to_sym`/`join`). Plain Nominal receivers keep
/// firing (must-still-fire controls).
#[test]
fn reopened_core_methods_stay_silent_on_literal_shapes_1321() {
    for src in [
        &b"class Array; def foo = 1; end; 'a b'.split.foo.upcase\n"[..],
        b"class Array; def foo = 1; end; [3, 1].sort.foo.upcase\n",
        b"class Hash; def foo = 1; end; {a: 1}.merge(b: 2).foo.upcase\n",
        b"class Symbol; def foo = 1; end; 'a'.to_sym.foo.upcase\n",
        b"class String; def foo = 1; end; [1, 2].join(',').foo.upcase\n",
        b"class String; def blank? = false; end; puts 1 if 'a b'.split.join.blank?\n",
        b"class Array; def blank? = false; end; puts 1 if 'a b'.split.blank?\n",
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "{:?}: {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
    let diags = run(b"class String; def foo = 1; end; String.new.foo.upcase\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for 1");
    let diags = run(b"class String; def foo = 1; end; \"a#{rand}\".foo.upcase\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `upcase' for 1");
    let diags = run(b"class Array; def blank? = false; end; puts 1 if Array(nil).blank?\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, FLOW_ALWAYS_TRUTHY_CONDITION);
}

#[test]
fn nil_literal_receiver_is_undefined_method() {
    // `x = nil; x.upcase` — receiver types to Constant[Nil]; the reference
    // routes a definitely-nil receiver to `call.undefined-method`, not
    // `possible-nil-receiver`. We match that.
    let src = b"x = nil\nx.upcase\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.message, "undefined method `upcase' for nil");
    assert_eq!(&src[d.start_offset..d.end_offset], b"upcase");
}

#[test]
fn no_false_positives_on_valid_code() {
    // A spread of valid calls across modeled classes must stay silent —
    // no arity, undefined-method, or nil diagnostics.
    assert!(run(b"s = \"x\"\ns.upcase\n").is_empty());
    assert!(run(b"n = 1\nn.abs\n").is_empty());
    assert!(run(b"s = \"hi\"\ns.gsub(\"a\", \"b\")\n").is_empty());
    // Dynamic (ivar) receiver with any arity stays silent (never guess).
    assert!(run(b"@x.foo(1, 2, 3)\n").is_empty());
    // A nullary call in its valid form stays silent.
    assert!(run(b"s = \"x\"\ns.chars\n").is_empty());
}

#[test]
fn variadic_arity_method_does_not_fire() {
    // `String#concat` is variadic (`(*string | Integer) -> self`), so its
    // arity envelope has no upper bound => wrong-arity must NOT fire no
    // matter how many positional args are passed. (Real RBS now models a
    // concrete envelope for nearly every method; a variadic one is the case
    // where many args are still legal.)
    let diags = run(b"s = \"x\"\ns.concat(\"a\", \"b\")\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

#[test]
fn wrong_arity_declines_splat_args() {
    // Issue #165 — the reference's `plain_positional_call?` declines ANY
    // call with a splat argument; the port must not count each `*a` as one
    // positional. Every shape below is silent on the oracle at `e59b7b89`.
    for src in [
        &b"[1, 2].first(*[5], *[5])\n"[..],
        b"w = [5]\n[1, 2].first(*w, *w)\n",
        b"def m(w) = [1, 2].first(*w, *w)\n",
        b"[1, 2].first(*[5], 1)\n",
        b"[1, 2].first(1, *[5])\n",
        b"[1, 2].first(*[], *[])\n",
        b"\"abc\".center(*[5], *[5], *[5])\n",
        b"[1, 2]&.first(1, *[5])\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_WRONG_ARITY),
            "splat call must not fire wrong-arity: {diags:?} for {src:?}"
        );
    }
}

#[test]
fn wrong_arity_declines_keyword_hash_and_forwarding() {
    // The same `simple_positional?` gate declines a bare keyword-hash and a
    // `...` forwarding argument — both silent on the oracle.
    for src in [
        &b"[1, 2].first(1, a: 2)\n"[..],
        b"[1, 2].first(1, 2, a: 3)\n",
        b"def m(...) = [1, 2].first(1, ...)\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_WRONG_ARITY),
            "non-plain-positional call must not fire wrong-arity: {diags:?} for {src:?}"
        );
    }
}

#[test]
fn wrong_arity_still_fires_with_anonymous_block_pass() {
    // The `&` anonymous block-pass rides Prism's `block()`, not
    // `arguments()`, so `plain_positional_call?` does not see it: the
    // oracle fires `first(1, 2, &)` (given 2, expected 0..1) and the port
    // must keep firing the same tuple.
    let src = b"def m(&) = [1, 2].first(1, 2, &)\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, CALL_WRONG_ARITY);
    assert_eq!(
        d.message,
        "wrong number of arguments to `first' on Array (given 2, expected 0..1)"
    );
    assert_eq!(&src[d.start_offset..d.end_offset], b"first");
}

#[test]
fn block_bearing_call_is_not_witnessed() {
    // `{...}.select { block }.keys` — `select` with a block returns a Hash
    // (`.keys` is valid), and `select` with a block takes 0 positional args
    // (no wrong-arity). Block-form RETURN typing is now modeled, but a VALID
    // chained call on the (correct) block result must still stay silent.
    let diags = run(b"h = {a: 1}\nx = h.select { |k, v| v > 0 }.keys\n");
    assert!(diags.is_empty(), "block-call chain must be silent, got {diags:?}");
    // The same chain without the witnessing chain still silent on the block call.
    let diags2 = run(b"[1, 2].each_with_index { |e, i| e }\n");
    assert!(diags2.is_empty(), "expected no diagnostics, got {diags2:?}");
    // The exact reported FP shape (gitlab-foss authorize_granular_scopes_service.rb:102):
    // a hash-literal-shorthand receiver chained DIRECTLY into `.select { }.keys`.
    // Two FPs must NOT fire: (a) wrong-arity on `select` (block ⇒ 0 positional
    // args, but the no-block envelope is 1..N — arity stays silent on block
    // calls), and (b) undefined-method `keys` on the block result (the block
    // form returns Hash, on which `keys` is valid). The reference is silent on
    // this whole line; rigor-rs must be too.
    let diags3 = run(
        b"def f(token, boundaries, permissions)\n{ token:, boundaries:, permissions: }.select { |_, value| value.nil? }.keys\nend\n",
    );
    assert!(diags3.is_empty(), "literal-receiver block chain must be silent, got {diags3:?}");
}

#[test]
fn block_call_result_typo_is_witnessed() {
    // RECOVERED coverage (CURRENT_WORK §4): the block-form RETURN is now
    // RBS-modeled, so a typo on the CHAINED result is witnessed again,
    // matching the reference. Guarded on the real RBS tree (under the stub
    // fallback block returns are unmodeled ⇒ silent ⇒ no diagnostic to find).
    let idx = CoreIndex::new();
    if !idx.knows_class("Enumerable") || !idx.class_has_method("Array", "map") {
        return;
    }
    // `arr.map { }.frist` -> map block form returns Array; `.frist` undefined.
    let diags = run(b"arr = [1, 2, 3]\narr.map { |n| n + 1 }.frist\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, "call.undefined-method");
    assert_eq!(diags[0].method_name.as_deref(), Some("frist"));

    // `arr.select { }.frist` -> Array; `.frist` undefined.
    let diags = run(b"arr = [1, 2, 3]\narr.select { |n| n > 1 }.frist\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].method_name.as_deref(), Some("frist"));

    // `arr.each { }.frist` -> `each` returns self (Array); `.frist` undefined.
    let diags = run(b"arr = [1, 2, 3]\narr.each { |n| n }.frist\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].method_name.as_deref(), Some("frist"));

    // `s.tap { }.lenght` -> `tap` returns self (String); `.lenght` undefined.
    let diags = run(b"s = \"hello\"\ns.tap { |x| x }.lenght\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].method_name.as_deref(), Some("lenght"));
}

#[test]
fn in_source_return_chain_typo_is_witnessed() {
    // ADR-0023 tier-4b: `user.full_name.lenght` where `def full_name;
    // "#{a} #{b}"; end` infers full_name : String, so `.lenght` on the
    // String result is witnessed against the real String RBS.
    let src = b"class User\n  def full_name\n    \"#{first} #{last}\"\n  end\nend\nuser = User.new\nuser.full_name.lenght\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].method_name.as_deref(), Some("lenght"));
    assert_eq!(diags[0].receiver_type.as_deref(), Some("String"));
}

#[test]
fn in_source_return_chain_valid_call_stays_silent() {
    // The other side: a VALID method on the inferred core return must NOT
    // fire — `full_name : String`, and `.length` is valid on String.
    let src = b"class User\n  def full_name\n    \"#{first} #{last}\"\n  end\nend\nuser = User.new\nuser.full_name.length\n";
    let diags = run(src);
    assert!(diags.is_empty(), "valid String#length on the inferred return must be silent, got {diags:?}");
}

#[test]
fn in_source_passthrough_param_return_is_witnessed() {
    // ADR-0023 tier-4b call-site PARAMETER BINDING: `def echo(x); x; end`
    // returns its arg's type, so `c.echo("a")` binds String and `.lenght`
    // witnesses against String — the reference witnesses the same call
    // (`undefined method 'lenght' for "a"`, same class, value-render aside).
    let src = b"class C\n  def echo(x)\n    x\n  end\nend\nc = C.new\nc.echo(\"a\").lenght\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].method_name.as_deref(), Some("lenght"));
    assert_eq!(diags[0].receiver_type.as_deref(), Some("String"));
}

#[test]
fn in_source_core_transform_param_return_is_witnessed() {
    // Core-transform via the param: `def up(x); x.upcase; end` returns the
    // core return of `String#upcase` (String) when the arg is a String, so
    // `.frob` on the result witnesses against String.
    let src = b"class C\n  def up(x)\n    x.upcase\n  end\nend\nc = C.new\nc.up(\"a\").frob\n";
    let diags = run(src);
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].method_name.as_deref(), Some("frob"));
    assert_eq!(diags[0].receiver_type.as_deref(), Some("String"));
}

#[test]
fn in_source_param_bound_unknown_arg_is_silent() {
    // The decline side: a param-bound method whose ARG types Dynamic (an
    // unknown receiver's result) ⇒ no core class to bind ⇒ silent.
    let src = b"class C\n  def echo(x)\n    x\n  end\nend\nc = C.new\nc.echo(@whatever).lenght\n";
    let diags = run(src);
    assert!(diags.is_empty(), "param bound to an unknown-typed arg must stay silent, got {diags:?}");
}

#[test]
fn in_source_splat_param_method_is_silent() {
    // A splat signature declines param binding entirely (no 1:1 index map),
    // so even a String arg does not witness — a missed witness, never an FP.
    let src = b"class C\n  def echo(*xs)\n    xs\n  end\nend\nc = C.new\nc.echo(\"a\").lenght\n";
    let diags = run(src);
    assert!(diags.is_empty(), "splat-param method must decline param binding, got {diags:?}");
}

#[test]
fn block_call_result_valid_call_stays_silent() {
    // The other side of the recovery: a VALID method on the (correctly
    // modeled) block result must NOT fire — `Hash#select { }` returns Hash,
    // so `.keys` is valid (the FP class the placeholder originally guarded).
    let idx = CoreIndex::new();
    if !idx.knows_class("Enumerable") || !idx.class_has_method("Array", "map") {
        return;
    }
    // `h.select { }.keys` -> Hash#keys valid -> silent.
    let diags = run(b"h = { a: 1 }\nh.select { |k, v| v > 0 }.keys\n");
    assert!(diags.is_empty(), "Hash#select block result is Hash; .keys valid, got {diags:?}");
    // `h.reject { }.keys` -> Hash#reject block form returns Hash -> .keys valid.
    let diags = run(b"h = { a: 1 }\nh.reject { |k, v| v > 0 }.keys\n");
    assert!(diags.is_empty(), "Hash#reject block result is Hash; .keys valid, got {diags:?}");
    // `arr.map { }.first` -> Array#first valid -> silent.
    let diags = run(b"arr = [1, 2, 3]\narr.map { |n| n }.first\n");
    assert!(diags.is_empty(), "Array#map block result is Array; .first valid, got {diags:?}");
}

// --- in-source / non-core `.new` instances: reference leniency -----------
//
// The reference does NOT witness `undefined-method` on a project-defined
// class instance, nor on a non-core `X.new` instance (Pathname/Set/Struct):
// it gates on `rbs_class_known?` (check_rules.rb:556) and treats a miss there
// leniently (ADR-0023 tier-4). rigor-rs mirrors that — these receivers are
// typed (for chaining) but never witnessed. Every case below MUST be silent.

#[test]
fn in_source_instance_typo_is_silent_lenient() {
    // `class Point; def x; end; end; p = Point.new; p.y` — `y` is undefined on
    // Point, but Point is a project class (not RBS-known) ⇒ the reference stays
    // silent (leniency: Ruby defines methods dynamically). So must rigor-rs.
    let diags = run(b"class Point\n  def x\n  end\nend\np = Point.new\np.y\n");
    assert!(diags.is_empty(), "project-class miss must be silent, got {diags:?}");
}

#[test]
fn defined_in_source_method_is_silent() {
    // `p.x` where Point defines `x` ⇒ no diagnostic (and silent regardless).
    let diags = run(b"class Point\n  def x\n  end\nend\np = Point.new\np.x\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

#[test]
fn inherited_object_method_on_source_instance_is_silent() {
    // `p.frozen?` — inherited from Object via the source class's implicit
    // super; must not be a false positive.
    let diags = run(b"class Point\n  def x\n  end\nend\np = Point.new\np.frozen?\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

#[test]
fn unknown_superclass_keeps_source_instance_silent() {
    // `class User < ApplicationRecord; end; u = User.new; u.anything` — silent
    // both because the super is unknown AND because a project class is never
    // witnessed. The zero-FP keystone for Rails models.
    let diags = run(
        b"class User < ApplicationRecord\nend\nu = User.new\nu.totally_made_up_xyz\n",
    );
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

#[test]
fn source_subclass_typo_is_silent_lenient() {
    // `class Animal; def speak; end; end; class Dog < Animal; end` — neither
    // an inherited method nor a typo is witnessed on the project class `Dog`
    // (reference leniency), even though the chain Dog->Animal->Object is known.
    let ok = run(b"class Animal\n  def speak\n  end\nend\nclass Dog < Animal\nend\nd = Dog.new\nd.speak\n");
    assert!(ok.is_empty(), "inherited method must be silent, got {ok:?}");
    let bad = run(b"class Animal\n  def speak\n  end\nend\nclass Dog < Animal\nend\nd = Dog.new\nd.fly\n");
    assert!(bad.is_empty(), "project-class typo must be silent (leniency), got {bad:?}");
}

#[test]
fn reopened_source_class_is_silent_lenient() {
    // A project class is never witnessed, reopened or not — including a typo.
    assert!(run(b"class C\n  def a\n  end\nend\nclass C\n  def b\n  end\nend\nc = C.new\nc.a\n").is_empty());
    let typo = run(b"class C\n  def a\n  end\nend\nclass C\n  def b\n  end\nend\nc = C.new\nc.zzz\n");
    assert!(typo.is_empty(), "project-class typo must be silent (leniency), got {typo:?}");
}

#[test]
fn non_core_rbs_new_instance_typo_is_silent_lenient() {
    // `Pathname.new("a").nonexist` — Pathname is RBS-known but NOT a core
    // class round-tripped by id, so it resolves only through the registry
    // surface. The reference is silent on `Pathname.new.typo` (leniency on a
    // non-core `.new` instance); rigor-rs mirrors that — always silent.
    let diags = run(b"p = Pathname.new(\"a\")\np.nonexist\n");
    assert!(diags.is_empty(), "non-core .new instance miss must be silent, got {diags:?}");
}

#[test]
fn metaclass_constructor_chained_new_is_silent() {
    // `Struct.new(:a, :b).new(1, 2)` — `Struct.new` returns a CLASS, not a
    // Struct instance; the chained `.new` must not be witnessed absent.
    let diags = run(b"Struct.new(:a, :b).new(1, 2)\n");
    assert!(diags.is_empty(), "Struct.new(...).new must be silent, got {diags:?}");
}

#[test]
fn core_new_instance_typo_still_flags() {
    // The core `.new` path is still witnessed (matches the reference, which
    // flags `Array.new.bogus`): `Array` IS a core class round-tripped by id.
    let idx = CoreIndex::new();
    let diags = run(b"Array.new.bogus_xyz\n");
    if idx.knows_class("Array") {
        assert_eq!(diags.len(), 1, "expected core .new typo flagged, got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].method_name.as_deref(), Some("bogus_xyz"));
    }
}

#[test]
fn real_rbs_method_on_rbs_instance_is_silent() {
    // `Pathname.new("a").basename` — a real method, never a false positive.
    let diags = run(b"p = Pathname.new(\"a\")\np.basename\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

#[test]
fn dynamic_unknown_constant_new_is_silent() {
    // `Widget.new.foo` where Widget is unknown ⇒ Dynamic ⇒ silent.
    let diags = run(b"w = Widget.new\nw.foo\n");
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

// --- singleton (class-method) witnessing on bare constants ---------------
//
// A bare top-level RBS constant (`Time`, `Array`) types to `Singleton(C)`;
// a class-method typo on it is witnessed (`Time.current`), while real class
// methods, instance-only names, `.new`, and project-class collisions stay
// silent. All guarded on real RBS being loaded (stub ⇒ assert silent).

#[test]
fn time_current_flags_singleton() {
    let idx = CoreIndex::new();
    let diags = run(b"Time.current\n");
    if idx.knows_class("Time") {
        assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
        let d = &diags[0];
        assert_eq!(d.rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(d.severity, Severity::Error);
        assert_eq!(d.message, "undefined method `current' for singleton(Time)");
        assert_eq!(d.receiver_type.as_deref(), Some("singleton(Time)"));
        assert_eq!(d.method_name.as_deref(), Some("current"));
    } else {
        assert!(diags.is_empty(), "stub fallback must be silent, got {diags:?}");
    }
}

#[test]
fn time_real_class_methods_and_new_are_silent() {
    // `Time.now` / `Time.name` are real class methods; `Time.new` constructs
    // an instance (intercepted before singleton typing). All silent.
    assert!(run(b"Time.now\n").is_empty(), "Time.now must be silent");
    assert!(run(b"Time.name\n").is_empty(), "Time.name must be silent");
    assert!(run(b"Time.new\n").is_empty(), "Time.new must be silent");
}

#[test]
fn array_wrap_flags_singleton_but_new_is_silent() {
    let idx = CoreIndex::new();
    // `Array.wrap` is an ActiveSupport extension, not core ⇒ flagged absent.
    // (`@x` ivar arg, not a bare `x`, so unresolved-toplevel stays out.)
    let diags = run(b"Array.wrap(@x)\n");
    if idx.knows_class("Array") {
        assert_eq!(diags.len(), 1, "expected Array.wrap flagged, got {diags:?}");
        assert_eq!(diags[0].message, "undefined method `wrap' for singleton(Array)");
        assert_eq!(diags[0].receiver_type.as_deref(), Some("singleton(Array)"));
    } else {
        assert!(diags.is_empty(), "stub fallback must be silent, got {diags:?}");
    }
    // `Array.new` constructs an instance ⇒ silent (not singleton-typed).
    assert!(run(b"Array.new\n").is_empty(), "Array.new must be silent");
}

#[test]
fn project_class_collision_is_silent() {
    // A file that DEFINES `class Group` and also calls `Group.where(1)`: even
    // though `Group` may be a top-level RBS class, the project defines it, so
    // the gate refuses to singleton-type it ⇒ silent (cross-file zero-FP).
    let diags = run(b"class Group\nend\nGroup.where(1)\n");
    assert!(diags.is_empty(), "project-class collision must be silent, got {diags:?}");
}

/// rigor-rs#655: a dynamic-base constant path (`self::X`, `k::X`,
/// `self.class::X`) has no static name (`qualified_name_or_nil` is nil), so
/// the reference types it Dynamic. The port used to run C5 / C1 / `.new` /
/// singleton-literal / object-constant dispatch against the trailing name.
#[test]
fn dynamic_base_constant_read_does_not_fold() {
    assert!(
        run(b"class C; X = 1; self::X.bogus; end\n").is_empty(),
        "self::X must not fold the lexical C5 value"
    );
    assert!(
        run(b"class C; X = 1; def self.m; self::X.bogus; end; end\n").is_empty(),
        "self::X inside def self.m must not fold"
    );
    assert!(
        run(b"class C; X = 1; def m; self.class::X.bogus; end; end\n").is_empty(),
        "self.class::X must not fold"
    );
    assert!(
        run(b"class C; X = 1; def f(k); k::X.bogus; end; end\n").is_empty(),
        "k::X must not fold"
    );
    assert!(
        run(b"class C; self::Integer.bogus; end\n").is_empty(),
        "self::Integer must not singleton-type"
    );
    assert!(
        run(b"self::Array.new.bogus\n").is_empty(),
        "self::Array.new must not mint an instance"
    );
    assert!(
        run(b"class C; def self.one; 1; end; end; self::C.one.bogus\n").is_empty(),
        "self::C.one must not take the singleton-literal fold"
    );
    assert!(
        run(b"self::ENV.keys.bogus\n").is_empty(),
        "self::ENV.keys must not take the object-constant arm"
    );
    // Must-still-fire: a static name still folds / singleton-types / mints.
    let d = run(b"class C; X = 1; X.bogus; end\n");
    assert_eq!(d.len(), 1, "bare X.bogus must still fire, got {d:?}");
    assert_eq!(d[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(d[0].message, "undefined method `bogus' for 1");
    let d = run(b"class C; X = 1; C::X.bogus; end\n");
    assert_eq!(d.len(), 1, "C::X.bogus must still fire, got {d:?}");
    assert_eq!(d[0].rule_id, CALL_UNDEFINED_METHOD);
    let d = run(b"Integer.bogus\n");
    assert_eq!(d.len(), 1, "bare Integer.bogus must still fire, got {d:?}");
    assert_eq!(d[0].message, "undefined method `bogus' for singleton(Integer)");
    let d = run(b"class C; def self.one; 1; end; end; C.one.bogus\n");
    assert_eq!(d.len(), 1, "C.one.bogus must still fire, got {d:?}");
    assert_eq!(d[0].rule_id, CALL_UNDEFINED_METHOD);
}

#[test]
fn secure_random_hex_is_silent_extend_surface() {
    // `SecureRandom.hex` — its class methods come via an `extend`ed module, so
    // the class-method surface is incomplete ⇒ conservative ⇒ silent.
    let diags = run(b"SecureRandom.hex\n");
    assert!(diags.is_empty(), "SecureRandom.hex must be silent, got {diags:?}");
}

// -- flow.dead-assignment --------------------------------------------
//
// Pure AST/structural; faithful port of `DeadAssignmentCollector`. Each test
// mirrors a skip/fire case verified against the oracle.

/// The single dead-assignment diagnostic in `src`, or panic if not exactly 1.
fn dead(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == FLOW_DEAD_ASSIGNMENT)
        .collect()
}

#[test]
fn dead_assignment_fires_on_genuine_dead_write() {
    // `def foo; result = 1; 77; end` — `result` is written, never read, and
    // not the trailing statement ⇒ fires. Byte-exact against the oracle.
    let src = b"def foo\n  result = 1\n  77\nend\n";
    let diags = dead(src);
    assert_eq!(diags.len(), 1, "expected one dead-assignment, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, FLOW_DEAD_ASSIGNMENT);
    assert_eq!(d.severity, Severity::Warning);
    assert_eq!(d.source_family, "builtin");
    assert_eq!(d.receiver_type, None);
    assert_eq!(d.method_name, None);
    assert_eq!(d.message, "local `result' assigned in `foo' but never read");
    // Anchored on the NAME token `result` (col 3 in the oracle).
    assert_eq!(&src[d.start_offset..d.end_offset], b"result");
}

#[test]
fn dead_assignment_trailing_write_is_silent() {
    // `def foo; result = 1; end` — the write IS the trailing statement
    // (implicit return) ⇒ silent.
    assert!(dead(b"def foo\n  result = 1\nend\n").is_empty());
}

#[test]
fn dead_assignment_underscore_prefix_is_silent() {
    // `_unused` is intentionally-unused by convention ⇒ silent.
    assert!(dead(b"def foo\n  _unused = 1\n  77\nend\n").is_empty());
}

#[test]
fn dead_assignment_op_write_read_is_silent() {
    // THE FP-GATE CASE: `total = 0; total += 1; other` — the op-write reads
    // `total`, so `total` is read ⇒ the plain write must NOT flag.
    let diags = dead(b"def f\n  total = 0\n  total += 1\n  other\nend\n");
    assert!(diags.is_empty(), "op-write read must suppress dead-assignment, got {diags:?}");
    // and the same for ||= / &&=.
    assert!(dead(b"def f\n  x = 0\n  x ||= 5\n  y\nend\n").is_empty());
    assert!(dead(b"def f\n  x = 0\n  x &&= 5\n  y\nend\n").is_empty());
}

#[test]
fn dead_assignment_read_in_block_is_silent() {
    // A read inside a block body counts as a read ⇒ silent.
    let diags = dead(b"def f\n  x = 1\n  [1].each { |n| x }\n  77\nend\n");
    assert!(diags.is_empty(), "block read must suppress, got {diags:?}");
}

#[test]
fn dead_assignment_read_in_interpolation_is_silent() {
    // A read inside string interpolation counts as a read ⇒ silent.
    let diags = dead(b"def f\n  x = 1\n  \"v=#{x}\"\n  77\nend\n");
    assert!(diags.is_empty(), "interpolation read must suppress, got {diags:?}");
}

#[test]
fn dead_assignment_def_receiver_read_is_silent() {
    // A local used as a singleton-def RECEIVER (`def x.m`) IS read — the
    // receiver is evaluated in the enclosing scope. Real-corpus FP audit
    // (textbringer): before lowering the receiver, `x` looked assigned-but-
    // never-read here.
    let diags = dead(b"def f\n  x = Object.new\n  def x.m\n    1\n  end\n  77\nend\n");
    assert!(diags.is_empty(), "def-receiver read must suppress, got {diags:?}");
}

#[test]
fn dead_assignment_block_pass_read_is_silent() {
    // A read inside a `&expr` block-pass argument counts as a read ⇒ silent.
    // Regression: a `&action` block-pass previously lowered to nothing, so the
    // `action` read never surfaced in the arena and the loop-condition write
    // was falsely flagged (gitlab-foss after_commit_queue.rb, matched vs the
    // v0.2.6 oracle which stays silent).
    let src = b"def f\n  while x = q.pop\n    g(&x)\n  end\nend\n";
    assert!(dead(src).is_empty(), "block-pass `&x` read must suppress, got {:?}", dead(src));
    // The direct form too: `foo(&blk)` after `blk = ...`.
    assert!(
        dead(b"def f\n  blk = make\n  run(&blk)\nend\n").is_empty(),
        "a `&blk` read must count"
    );
}

/// rigor-rs#137 (upstream rigor#1245): a block/lambda in VALUE position is a
/// lexical boundary — a name the closure BINDS reads `Dynamic[top]` inside,
/// never the outer local it shadows; captured names still read the outer
/// binding; and the shadowed write inside never leaks out.
#[test]
fn block_param_shadows_outer_local_in_value_position() {
    // The issue row: `o` inside `map { |o| … }` is the parameter, not the
    // outer `{ x: 1 }` — reference-silent, and so are we.
    assert!(
        run(b"def show(x) = x\no = { x: 1 }\nshow([1, 2].map { |o| o + 1 })\n").is_empty(),
        "bound `o` must not read the outer hash shape"
    );
    // The same-name write inside the block is the closure's own — the outer
    // `o` keeps its binding and still fires afterwards.
    let diags =
        run(b"def show(x) = x\no = { x: 1 }\nshow([1].each { |o| o = 2 })\no.frobnicate\n");
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    // A CAPTURED name is not shadowed: `o` inside reads the outer binding and
    // still fires.
    let diags =
        run(b"def show(x) = x\no = { x: 1 }\nshow([1, 2].map { |x| o + 1 })\n");
    assert_eq!(diags.len(), 1, "captured `o` must still witness, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    // Lambdas, `;` block-locals, `do…end` and implicit `it` are the same
    // boundary.
    assert!(run(b"def show(x) = x\no = { x: 1 }\nshow(->(o) { o + 1 })\n").is_empty());
    assert!(run(b"def show(x) = x\no = { x: 1 }\nshow([1].map { |y; o| o + 1 })\n").is_empty());
    assert!(run(b"def show(x) = x\no = { x: 1 }\nshow([1].map do |o| o + 1 end)\n").is_empty());
    // A bound name under a CROSSED closure (no `Node::Call` carries its
    // `locals`) is shadowed too — `super { |o| … }`.
    assert!(
        run(b"def m\n  o = nil\n  super { |o| o.frobnicate }\nend\n").is_empty(),
        "crossed-block `o` is the parameter, not the outer nil"
    );
}

/// rigor-rs#493: at file scope, a captured local written anywhere inside an
/// unentered `super` closure reads `Dynamic[top]` throughout that closure on
/// the reference (`closure_scope`). The widening is structural: a use after
/// the closure still reads the outer binding, and a captured use in a closure
/// that does not write the local must still fire.
#[test]
fn unentered_super_closure_widened_written_capture_at_top_level() {
    assert!(run(b"c = [1]; super { c.nope; c = [2] }\n").is_empty());
    assert!(run(b"x = true; c = [1]; super { if x; c.nope; c = [2]; end }\n").is_empty());
    assert!(run(b"c = [1]; super { c.nope; [1].each { c = [2] } }\n").is_empty());
    assert!(run(b"c = [1]; super(-> { c.nope; c = [2] })\n").is_empty());
    assert!(run(b"c = [1]; super() { c.nope; c = [2] }\n").is_empty());

    let diags = run(b"c = [1]; super { c.nope }\n");
    assert_eq!(diags.len(), 1, "a closure that writes `c` nowhere must still fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);

    // v0.5.1 Phase 2.4: the in-closure `c.nope` floors `c`, so the use after
    // the closure is silent (v0.4.9 reported it). With an answered core call
    // in the closure, the use after the closure still fires.
    assert!(run(b"c = [1]; super { c.nope; c = [2] }; c.nope\n").is_empty());
    let diags = run(b"c = [1]; super { c.size; c = [2] }; c.first.nope\n");
    assert_eq!(diags.len(), 1, "only the use after the closure may fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `nope' for 1");
}

#[test]
fn dead_assignment_nested_def_isolation() {
    // An OUTER write read only by an INNER def is a closure capture? No — a
    // nested `def` is a fresh scope, but the reference gathers READS with no
    // def barrier, so an inner read of `x` DOES count. Conversely the inner
    // def's OWN write `y` is scanned as its own unit and fires there. Here we
    // assert: outer `x` written+read-in-inner is silent; inner `y` dead fires
    // (one diagnostic, anchored in the inner def).
    let src = b"def outer\n  x = 1\n  def inner\n    y = 2\n    3\n  end\n  x\nend\n";
    let diags = dead(src);
    assert_eq!(diags.len(), 1, "expected one (inner y), got {diags:?}");
    assert_eq!(diags[0].message, "local `y' assigned in `inner' but never read");
    // And the outer write is NOT a candidate inside `inner` (def barrier on
    // writes): `def inner` body doesn't see outer `x`.
    assert!(!diags.iter().any(|d| d.message.contains("`x'")));
}

#[test]
fn dead_assignment_multi_write_is_silent() {
    // `a, b = foo` lowers to `Node::MultiWrite`, NOT `LocalVariableWrite`, so
    // its targets are never dead-assignment candidates ⇒ silent, matching the
    // reference (`DeadAssignmentCollector` skips `MultiWriteNode` — its write
    // semantics are intertwined with a wider tuple binding). This is a PARITY
    // GUARD: the multi-write arena lowering must not make destructured
    // targets fireable.
    let diags = dead(b"def f\n  a, b = bar\n  77\nend\n");
    assert!(diags.is_empty(), "multi-write must be silent, got {diags:?}");
    // Also silent for the splat / nested / ignorable target forms.
    let diags = dead(b"def f\n  a, (b, c), *r = bar\n  77\nend\n");
    assert!(diags.is_empty(), "multi-write forms must be silent, got {diags:?}");
}

#[test]
fn dead_assignment_reads_inside_multi_write_targets_count() {
    // FP REGRESSION (netrc 0.11.0 `Netrc#[]=`, caught by the corpus sweep):
    // a NON-LOCAL multi-write target embeds a local READ (`item` in
    // `item[3], item[5] = info`). The reference gathers reads from the whole
    // Prism subtree, so `item` is read and `item = …` is NOT dead. The arena
    // must therefore carry those embedded expressions (`MultiWrite::
    // target_exprs`) — dropping them made `item = …` fire.
    let src = b"def setter(k, info)\n  if item = @data.detect { |d| d[1] == k }\n    item[3], item[5] = info\n  end\nend\n";
    let diags = dead(src);
    assert!(diags.is_empty(), "a read inside a multi-write target counts, got {diags:?}");
}

#[test]
fn dead_assignment_top_level_and_class_body_writes_are_silent() {
    // Top-level and class/module BODY assignments are never scanned (only
    // named def bodies are) ⇒ silent.
    assert!(dead(b"result = 1\n77\n").is_empty());
    assert!(dead(b"class C\n  CONST_LOCAL = 1\n  77\nend\n").is_empty());
}

#[test]
fn dead_assignment_fires_inside_class_method_body() {
    // A genuine dead write inside a class instance method fires, named by the
    // method (`bar`), exactly once (no double-emit from the method_bodies
    // harvest).
    let src = b"class C\n  def bar\n    tmp = 1\n    99\n  end\nend\n";
    let diags = dead(src);
    assert_eq!(diags.len(), 1, "expected one, got {diags:?}");
    assert_eq!(diags[0].message, "local `tmp' assigned in `bar' but never read");
}

#[test]
fn dead_assignment_read_after_write_is_silent() {
    // The basic positive-control: a write that IS later read stays silent.
    assert!(dead(b"def f\n  x = 1\n  x\n  77\nend\n").is_empty());
}

#[test]
fn dead_assignment_begin_rescue_trailing_unwrapped() {
    // A method whose body is a `begin ... end` — the trailing statement is the
    // begin block's last statement. `result = 1` as that tail is an implicit
    // return ⇒ silent.
    let src = b"def f\n  begin\n    result = 1\n  end\nend\n";
    assert!(dead(src).is_empty(), "begin-wrapped trailing write must be silent");
}

// -- flow.unreachable-branch ------------------------------------------
//
// Pure SYNTACTIC/AST; faithful port of `unreachable_branch_diagnostic`. Each
// case was verified byte-exact against the Ruby oracle. The keyword-inversion
// (`if` vs `unless`) cases are the parity keystone: anchoring on the wrong
// branch would land the diagnostic on LIVE code.

/// The `flow.unreachable-branch` diagnostics in `src`, in source order.
fn unreach(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == FLOW_UNREACHABLE_BRANCH)
        .collect()
}

/// 1-based (line, column) of a byte offset in `src` — the same coordinates the
/// CLI/JSON reporter prints, so anchors can be asserted against the oracle.
fn line_col(src: &[u8], offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for &b in &src[..offset] {
        if b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

#[test]
fn unreachable_branch_if_false_anchors_dead_then() {
    // `if false…else…` — falsey predicate, THEN branch dead. Oracle: 2:3
    // (the dead then-branch's first statement), "always falsey".
    let src = b"if false\n  dead_then\nelse\n  live_else\nend\n";
    let d = unreach(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(d[0].message, "unreachable branch: literal predicate is always falsey");
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(line_col(src, d[0].start_offset), (2, 3));
}

#[test]
fn unreachable_branch_unless_false_anchors_dead_else() {
    // `unless false…else…` — the KEYWORD INVERTS: falsey predicate kills the
    // ELSE branch. Oracle: 3:1 (the `else` keyword), "always falsey".
    let src = b"unless false\n  live_then\nelse\n  dead_else\nend\n";
    let d = unreach(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(d[0].message, "unreachable branch: literal predicate is always falsey");
    assert_eq!(line_col(src, d[0].start_offset), (3, 1));
}

#[test]
fn unreachable_branch_if_true_anchors_dead_else() {
    // `if true…else…` — truthy predicate kills the ELSE branch. Oracle: 3:1
    // (the `else` keyword), "always truthy".
    let src = b"if true\n  live\nelse\n  dead\nend\n";
    let d = unreach(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(d[0].message, "unreachable branch: literal predicate is always truthy");
    assert_eq!(line_col(src, d[0].start_offset), (3, 1));
}

#[test]
fn unreachable_branch_if_nil_kills_then() {
    // `nil` is falsey ⇒ THEN dead, "always falsey".
    let src = b"if nil\n  dead_n\nelse\n  live_n\nend\n";
    let d = unreach(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(d[0].message, "unreachable branch: literal predicate is always falsey");
    assert_eq!(line_col(src, d[0].start_offset), (2, 3));
}

#[test]
fn unreachable_branch_truthy_literals_kill_else() {
    // Integer / String / Symbol literals are all truthy in Ruby (incl. `0`,
    // `""`) ⇒ ELSE dead, "always truthy". Verified against the oracle.
    for src in [
        b"if 5\n  a\nelse\n  b\nend\n".as_slice(),
        b"if \"x\"\n  a\nelse\n  b\nend\n".as_slice(),
        b"if :sym\n  a\nelse\n  b\nend\n".as_slice(),
    ] {
        let d = unreach(src);
        assert_eq!(d.len(), 1, "expected one diagnostic for {src:?}, got {d:?}");
        assert_eq!(
            d[0].message,
            "unreachable branch: literal predicate is always truthy"
        );
    }
}

#[test]
fn unreachable_branch_if_false_no_else_anchors_then() {
    // `if false; dead; end` (no else) — THEN dead, still fires (no else node
    // is needed; the dead branch is the present, non-empty then). Oracle: 2:3.
    let src = b"if false\n  dead_only\nend\n";
    let d = unreach(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(line_col(src, d[0].start_offset), (2, 3));
}

#[test]
fn unreachable_branch_empty_dead_then_is_silent() {
    // `if false` with an EMPTY then but a live else — the dead (then) branch
    // is absent ⇒ DECLINE (verified silent in the oracle).
    let src = b"if false\nelse\n  live2\nend\n";
    assert!(unreach(src).is_empty(), "empty dead then must be silent");
    // `if false; end` — both branches empty ⇒ DECLINE.
    assert!(unreach(b"if false\nend\n").is_empty(), "no branches must be silent");
}

#[test]
fn unreachable_branch_empty_else_node_still_fires() {
    // `if true…else[empty]` — truthy kills the ELSE branch; the `else` clause
    // NODE exists even though its body is empty, so the oracle FIRES at 3:1.
    let src = b"if true\n  live\nelse\nend\n";
    let d = unreach(src);
    assert_eq!(d.len(), 1, "empty-but-present else node must fire, got {d:?}");
    assert_eq!(line_col(src, d[0].start_offset), (3, 1));
}

#[test]
fn unreachable_branch_non_literal_is_silent() {
    // Non-literal predicate (`if x`) ⇒ DECLINE.
    assert!(unreach(b"if x\n  a\nelse\n  b\nend\n").is_empty(), "variable predicate silent");
    // Constant predicate (`if DEBUG`) ⇒ DECLINE: the reference uses SYNTACTIC
    // literal detection, NOT the folder, so a constant never flags.
    assert!(
        unreach(b"if DEBUG\n  a\nelse\n  b\nend\n").is_empty(),
        "constant predicate must not fold ⇒ silent"
    );
    // Interpolated string (`"a#{x}"`) is NOT a plain literal ⇒ DECLINE.
    assert!(
        unreach(b"if \"a#{x}b\"\n  a\nelse\n  b\nend\n").is_empty(),
        "interpolated string predicate silent"
    );
}

#[test]
fn unreachable_branch_while_true_is_silent() {
    // `while true` is a LOOP (a different rule's territory), not an If ⇒ this
    // rule is silent here.
    assert!(
        unreach(b"while true\n  loopy\nend\n").is_empty(),
        "while-true is not unreachable-branch"
    );
}

#[test]
fn unreachable_branch_ternary_fires() {
    // Prism parses a ternary as an IfNode, so a literal-predicate ternary is
    // flagged too (verified against the oracle: `false ? a : b` fires falsey).
    let d = unreach(b"x = false ? aa : bb\n");
    assert_eq!(d.len(), 1, "literal-predicate ternary must fire, got {d:?}");
    assert_eq!(d[0].message, "unreachable branch: literal predicate is always falsey");
}

// -- flow.always-truthy-condition -------------------------------------
//
// The inferred-constant counterpart to unreachable-branch (ADR-0022 first
// flow slice). Fires only when the dominating flow scope folds the predicate
// to a `Type::Constant`; the branch-join is the zero-FP keystone. Each
// positive was verified byte-exact (rule, line, column) against the oracle.

/// The `flow.always-truthy-condition` diagnostics in `src`, in source order.
fn always_truthy(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == FLOW_ALWAYS_TRUTHY_CONDITION)
        .collect()
}

#[test]
fn always_truthy_literal_assigned_constant_fires() {
    // `ca = 5; if ca` — `ca` folds to `5` (dominating straight-line write) ⇒
    // always truthy. Oracle: 2:4 (the predicate node), "always truthy".
    let src = b"ca = 5\nif ca\n  puts ca\nend\n";
    let d = always_truthy(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(
        d[0].message,
        "condition is always truthy (the surrounding flow proves it folds to a constant)"
    );
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(line_col(src, d[0].start_offset), (2, 4));
}

#[test]
fn always_truthy_nil_constant_is_falsey() {
    // `cb = nil; if cb` — only nil/false are falsey ⇒ "always falsey".
    let src = b"cb = nil\nif cb\n  noop\nend\n";
    let d = always_truthy(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(
        d[0].message,
        "condition is always falsey (the surrounding flow proves it folds to a constant)"
    );
    assert_eq!(line_col(src, d[0].start_offset), (2, 4));
}

#[test]
fn always_truthy_inferred_fold_fires() {
    // `cc = 1 + 1; if cc` — an INFERRED constant (folded arithmetic, not a
    // syntactic literal). This is the case unreachable-branch cannot reach.
    let d = always_truthy(b"cc = 1 + 1\nif cc\n  noop\nend\n");
    assert_eq!(d.len(), 1, "inferred-constant predicate must fire, got {d:?}");
    assert!(d[0].message.contains("always truthy"));
}

#[test]
fn always_truthy_unless_false_is_falsey() {
    // The `unless` keyword: predicate `cd` folds to `false` ⇒ "always falsey"
    // (polarity is the predicate VALUE, independent of which branch runs).
    let d = always_truthy(b"cd = false\nunless cd\n  noop\nend\n");
    assert_eq!(d.len(), 1, "unless-false predicate must fire, got {d:?}");
    assert!(d[0].message.contains("always falsey"));
}

#[test]
fn always_truthy_bare_write_plus_path_write_stays_silent() {
    // #904 review: the reference unions the bare write and the path write.
    // The port cannot yet represent that union across the two write tables,
    // but the bare co-write must poison the typed path slot — typing only
    // `Config::DEBUG = true` made this ordinary feature-flag idiom a new
    // always-truthy false positive.
    let src = b"module Config\n  DEBUG = false\nend\nConfig::DEBUG = true if ENV['X']\nputs 'dbg' if Config::DEBUG\n";
    assert!(
        always_truthy(src).is_empty(),
        "a bare/path constant-write union must not fold to the path literal"
    );
}

#[test]
fn always_truthy_branch_reassignment_widens_silent() {
    // THE KEYSTONE. `na = 5`, then a CONDITIONAL reassignment ⇒ `na` is
    // `5 | <recompute>` at the second `if` — the flow join widens it, so NO
    // fire. The flat (non-flow) env would keep `na = 5` and falsely fire.
    let src = b"na = 5\nif guard\n  na = recompute\nend\nif na\n  noop\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "a conditionally-reassigned local must NOT fold to a constant"
    );
}

#[test]
fn always_truthy_multi_write_rebind_widens_silent() {
    // FP REGRESSION (2026-07-25). `x = 5` then a MULTI-WRITE rebind
    // `x, _y = other, 2` ⇒ `x` is the destructured `Dynamic[top]` slot, not
    // `5`, so `if x` must be SILENT. Measured against the oracle before the
    // `Node::MultiWrite` lowering: rigor-rs fired at 4:6, the reference was
    // silent — the multi-write's target names never reached
    // `collect_flow_writes`, so the earlier binding survived the rebind.
    let src = b"def probe(other)\n  x = 5\n  x, _y = other, 2\n  if x\n    puts \"truthy\"\n  end\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "a multi-write rebind must widen the earlier binding"
    );
    // Same at top level, and through a nested / splat target.
    assert!(
        always_truthy(b"x = 5\na, (x, c) = other\nif x\n  noop\nend\n").is_empty(),
        "a NESTED multi-write target must widen the earlier binding"
    );
    assert!(
        always_truthy(b"x = 5\na, *x = other\nif x\n  noop\nend\n").is_empty(),
        "a SPLAT multi-write target must widen the earlier binding"
    );
}

#[test]
fn always_truthy_defensive_predicate_silent() {
    // A defensive predicate call (`nil?`/`empty?`/…) reads as an explicit
    // runtime check; the reference skips it ⇒ silent.
    assert!(
        always_truthy(b"nb = 5\nif nb.nil?\n  noop\nend\n").is_empty(),
        "defensive `.nil?` predicate must be silent"
    );
}

#[test]
fn always_truthy_loop_nested_silent() {
    // A predicate inside a loop/block body is suppressed (loop-mutation
    // modelling is incomplete) ⇒ silent, matching the reference envelope.
    let src = b"nc = 7\nwhile guard\n  if nc\n    noop\n  end\nend\n";
    assert!(always_truthy(src).is_empty(), "loop-nested predicate must be silent");
}

#[test]
fn always_truthy_param_never_folds_silent() {
    // A method parameter is `Dynamic[top]`, never a constant ⇒ silent.
    let src = b"def m(flag)\n  if flag\n    noop\n  end\nend\n";
    assert!(always_truthy(src).is_empty(), "a param predicate must never fold");
}

#[test]
fn always_truthy_skips_syntactic_literal() {
    // A SYNTACTIC literal predicate is owned by unreachable-branch; always-
    // truthy must NOT double-fire on it (the reference skips literals here).
    assert!(
        always_truthy(b"if true\n  live\nend\n").is_empty(),
        "literal predicate is unreachable-branch's domain, not always-truthy's"
    );
}

// -- ADR-0038 interprocedural literal-tail fold (end-to-end) -----------

#[test]
fn always_falsey_const_singleton_fold() {
    // `M.ro? -> false` ⇒ `if M.ro?` is always falsey. Byte-parity with the
    // oracle: message + the predicate-node anchor.
    let src = b"module M\n  def self.ro?\n    false\n  end\nend\nif M.ro?\n  noop\nend\n";
    let d = always_truthy(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(
        d[0].message,
        "condition is always falsey (the surrounding flow proves it folds to a constant)"
    );
    // Anchor: the predicate `M.ro?` on line 6, column 4 (1-based, after `if `).
    assert_eq!(line_col(src, d[0].start_offset), (6, 4));
}

#[test]
fn always_truthy_const_singleton_depth_two_bang_fold() {
    // `read_write? = !read_only?` ⇒ `if Gitlab::Database.read_write?` is
    // always TRUTHY (the depth-2 interprocedural fold).
    let src = b"module Gitlab\n  module Database\n    def self.read_only?\n      false\n    end\n    def self.read_write?\n      !read_only?\n    end\n  end\nend\nif Gitlab::Database.read_write?\n  noop\nend\n";
    let d = always_truthy(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert!(d[0].message.contains("always truthy"), "got {}", d[0].message);
}

#[test]
fn always_falsey_implicit_self_instance_fold() {
    // An implicit-self `flag` in the SAME class folds to false.
    let src = b"class Widget\n  def flag\n    false\n  end\n  def check\n    if flag\n      noop\n    end\n  end\nend\n";
    let d = always_truthy(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert!(d[0].message.contains("always falsey"), "got {}", d[0].message);
}

#[test]
fn always_truthy_assignment_rhs_if_fold() {
    // An `if`-expression assigned to a local still fires on a folded predicate.
    let src = b"module M\n  def self.on?\n    true\n  end\nend\nx = if M.on?\n  1\nelse\n  2\nend\n";
    let d = always_truthy(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert!(d[0].message.contains("always truthy"), "got {}", d[0].message);
}

#[test]
fn always_truthy_defensive_predicate_name_silent() {
    // A project method literally named `empty?` is in the defensive skip
    // envelope — even though it folds, always-truthy must not fire.
    let src = b"class C\n  def empty?\n    false\n  end\n  def check\n    if empty?\n      noop\n    end\n  end\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "defensive-named predicate must stay silent"
    );
}

#[test]
fn always_truthy_cross_owner_const_call_silent() {
    // `Foo.read_only?` where `Bar` (not `Foo`) owns `read_only?` — own-class
    // resolution declines ⇒ no diagnostic (zero-FP keystone).
    let src = b"class Foo\nend\nmodule Bar\n  def self.read_only?\n    false\n  end\nend\nif Foo.read_only?\n  noop\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "cross-owner const call must not fold"
    );
}

#[test]
fn always_truthy_loop_nested_fold_silent() {
    // A folded implicit-self predicate INSIDE a block/loop is suppressed
    // (the reference's loop/block skip envelope).
    let src = b"class C\n  def flag\n    false\n  end\n  def check\n    [1].each do |i|\n      if flag\n        noop\n      end\n    end\n  end\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "loop-nested folded predicate must be silent"
    );
}

#[test]
fn always_truthy_captured_closure_write_silent() {
    // S12 enters `[1].each`; `x` is `1`, `x > 1` is false, `found` stays
    // `nil`. Both engines fold `if found` always-falsey (oracle-probed).
    let src = b"found = nil\n[1].each { |x| found = x if x > 1 }\nif found\n  noop\nend\n";
    let diags = always_truthy(src);
    assert_eq!(diags.len(), 1, "expected the falsey fold, got {diags:?}");
    assert!(diags[0].message.contains("always falsey"), "{diags:?}");
}

#[test]
fn always_truthy_retry_only_rescue_write_silent() {
    // net-ssh's key loader: every path through this retrying rescue jumps,
    // so the arm has no live exit edge, but `prompter ||= …` still runs
    // before `retry` re-enters the protected body. Retry widening must not
    // let the entry nil survive as exact evidence.
    let src = b"prompter = nil\nbegin\n  load_key\nrescue\n  if encrypted\n    prompter ||= start_prompt\n    retry\n  else\n    raise\n  end\nend\nif prompter\n  noop\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "a dead retrying arm's rescue-only write must poison the entry constant"
    );
}

#[test]
fn always_truthy_dynamic_retry_reentry_silent() {
    // `conn` is written in the protected body too, so retry widening
    // deliberately does not bind the arm's Dynamic re-entry onto the edge:
    // the body can raise before assigning it. The reference's
    // `carries_dynamic?` gate is what keeps the `if conn` predicate from
    // folding to the entry nil.
    let src = b"conn = nil\nbegin\n  conn ||= open_conn\n  conn.work\nrescue\n  conn.close if conn\n  retry\nend\n";
    assert!(
        always_truthy(src).is_empty(),
        "a Dynamic retry re-entry must widen rather than keep the entry constant"
    );
}

#[test]
fn exception_closure_mutation_does_not_leave_stale_literal() {
    // The evaluator does not enter the `File.foreach` block, but the block
    // can mutate the captured accumulator. The empty tuple must not survive
    // the exception splice as exact evidence.
    let src = b"lines = []\nbegin\n  File.foreach(\"x\") { |l| lines << l }\nrescue Errno::ENOENT\nend\nlines.first.upcase\n";
    assert!(
        run(src).iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "a captured mutation receiver must not keep its pre-block literal"
    );
}

#[test]
fn exception_def_written_global_keeps_legacy_answer() {
    // `foo` may write `$g`; until GlobalWriterReach is ported, neither the
    // exception splice nor the loop splice may present the pre-call joined
    // union as exact.
    let src = b"$g = 1\ndef foo\n  $g = \"s\"\nend\nbegin\n  $g = 2\nrescue\nend\nfoo\n$g.nope\n";
    assert!(
        run(src).iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "a def-written global must not keep the pre-call exception union"
    );
    let looped = b"$g = 1\ndef foo\n  $g = \"s\"\nend\nwhile x\n  $g = 2\nend\nfoo\n$g.nope\n";
    assert!(
        run(looped).iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "a def-written global must not keep the pre-call loop union"
    );
}

// -- call.unresolved-toplevel -----------------------------------------
//
// An implicit-self call at TOPLEVEL (outside any class/module) whose name
// resolves against neither the Object/Kernel surface nor a same-file toplevel
// def. Each case verified byte-exact (rule, line, column) against the oracle.

/// The `call.unresolved-toplevel` diagnostics in `src`, in source order.
fn unresolved(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNRESOLVED_TOPLEVEL)
        .collect()
}

#[test]
fn unresolved_toplevel_fires_on_undefined_call() {
    // A bare implicit-self call to an undefined method at toplevel. Oracle:
    // 1:1, method `undefined_xyz`.
    let src = b"undefined_xyz\n";
    let d = unresolved(src);
    assert_eq!(d.len(), 1, "expected one diagnostic, got {d:?}");
    assert_eq!(d[0].severity, Severity::Warning);
    assert!(d[0].message.starts_with("unresolved toplevel call to `undefined_xyz`"));
    assert_eq!(line_col(src, d[0].start_offset), (1, 1));
}

#[test]
fn unresolved_toplevel_kernel_method_resolves_silent() {
    // Kernel methods (`def self?.x` in core RBS ⇒ instance methods on Kernel,
    // included by Object) resolve ⇒ silent.
    for src in [
        b"puts \"x\"\n".as_slice(),
        b"require \"set\"\n".as_slice(),
        b"loop { break }\n".as_slice(),
        b"raise \"e\"\n".as_slice(),
    ] {
        assert!(
            unresolved(src).is_empty(),
            "Kernel call must resolve silently: {src:?}"
        );
    }
}

#[test]
fn unresolved_toplevel_same_file_def_silent() {
    // A same-file toplevel `def` resolves a later toplevel call to it.
    assert!(
        unresolved(b"def helper\n  42\nend\nhelper\n").is_empty(),
        "a same-file toplevel def must resolve the call"
    );
}

#[test]
fn unresolved_toplevel_inside_class_body_silent() {
    // An implicit-self call inside a class/module body is NOT toplevel
    // (ADR-24 leniency) ⇒ silent even when unresolved.
    assert!(
        unresolved(b"class Widget\n  some_macro\n  def run\n    also_missing\n  end\nend\n")
            .is_empty(),
        "in-class implicit-self calls are not toplevel"
    );
}

#[test]
fn unresolved_toplevel_fires_inside_toplevel_def_body() {
    // A toplevel `def`'s BODY is still toplevel (scope.toplevel? = outside any
    // class/module) ⇒ an unresolved implicit-self call there FIRES. Oracle: 2:3.
    let src = b"def m\n  still_missing\nend\n";
    let d = unresolved(src);
    assert_eq!(d.len(), 1, "toplevel def body is toplevel, got {d:?}");
    assert_eq!(line_col(src, d[0].start_offset), (2, 3));
}

#[test]
fn unresolved_toplevel_inside_anonymous_meta_class_body_silent() {
    // Upstream #319 (pin v0.3.4): `Class.new do … end` evaluates its block as
    // the new class's own body, so `self` there is that class and the rule
    // cannot fire. Away from constant-write position the reference is silent
    // on all four meta forms. Oracle (v0.3.4): no diagnostics on any of these.
    for src in [
        b"k = Class.new do\n  attr_reader :a\nend\n".as_slice(),
        b"m = Module.new do\n  some_macro\nend\n".as_slice(),
        b"s = Struct.new(:a) do\n  some_macro\nend\n".as_slice(),
        b"d = Data.define(:a) do\n  some_macro\nend\n".as_slice(),
        b"Class.new do\n  attr_reader :a\nend\n".as_slice(),
        b"@k = Class.new do\n  attr_reader :a\nend\n".as_slice(),
        b"k = Class.new(StandardError) do\n  attr_reader :a\nend\n".as_slice(),
    ] {
        assert!(
            unresolved(src).is_empty(),
            "an anonymous meta-class body is a class body: {src:?}"
        );
    }
}

#[test]
fn unresolved_toplevel_silent_in_constant_assigned_meta_class_body() {
    // Upstream #590 / `b3d688f7` (pin `v0.3.8`) closed the reference's own
    // asymmetry: `StatementEvaluator` gained a `ConstantWriteNode` handler
    // that enters the rvalue block through the same `enter_meta_class_body`
    // the #319 arm uses, so `self` there is the created class and
    // `Scope#toplevel?` no longer holds. Oracle at `ffb456b0`: silent on each.
    for src in [
        b"A = Class.new do\n  attr_reader :a\nend\n".as_slice(),
        b"A = Class.new(StandardError) do\n  attr_reader :a\nend\n".as_slice(),
        b"A = Module.new do\n  attr_reader :a\nend\n".as_slice(),
        b"A = Struct.new(:a) do\n  attr_reader :b\nend\n".as_slice(),
        b"A = Data.define(:a) do\n  attr_reader :b\nend\n".as_slice(),
    ] {
        let d = unresolved(src);
        assert!(d.is_empty(), "constant-assigned body is a class body: {src:?} {d:?}");
    }
}

#[test]
fn unresolved_toplevel_fires_outside_a_constant_assigned_meta_class_body() {
    // The control an over-broad #590 port WOULD silence: widening the
    // suppression from "the block body" to "the whole constant write", or to
    // "any block body", takes these two with it. Only the BLOCK BODY is a
    // class scope — the ARGUMENTS keep the enclosing (toplevel) scope, and a
    // block on a call that is NOT a meta-new selector (#316's DSL block) is
    // not a class body at all. Oracle at `ffb456b0`: 1:15, and 4:1 + 5:3.
    let src = b"A = Class.new(parent_of_x) do\n  attr_reader :a\nend\n";
    let d = unresolved(src);
    assert_eq!(d.len(), 1, "constant-write args stay toplevel, got {d:?}");
    assert_eq!(line_col(src, d[0].start_offset), (1, 15));

    let src = b"A = Class.new do\n  attr_reader :a\nend\nsome_dsl_call do\n  attr_reader :d\nend\n";
    let d = unresolved(src);
    assert_eq!(d.len(), 2, "#316 DSL block is not a class body, got {d:?}");
    let mut at: Vec<(usize, usize)> = d.iter().map(|x| line_col(src, x.start_offset)).collect();
    at.sort_unstable();
    assert_eq!(at, vec![(4, 1), (5, 3)]);
}

#[test]
fn unresolved_toplevel_fires_outside_an_anonymous_meta_class_body() {
    // Only the BLOCK BODY is a class scope. A call in the ARGUMENTS, and a
    // call after the block, keep the enclosing (toplevel) scope. Oracle
    // (v0.3.4): 1:15 and 4:1.
    let src = b"k = Class.new(parent_of_x) do\n  attr_reader :a\nend\nstill_missing\n";
    let d = unresolved(src);
    assert_eq!(d.len(), 2, "args and trailing call stay toplevel, got {d:?}");
    assert_eq!(line_col(src, d[0].start_offset), (1, 15));
    assert_eq!(line_col(src, d[1].start_offset), (4, 1));
}

#[test]
fn unresolved_toplevel_silent_inside_receiver_eval_blocks() {
    // Upstream #1135 (`ee33407e`, pin `e59b7b89`): the reference declines any
    // receiverless call inside the literal block of a call NAMED
    // `class_eval` / `module_eval` / `class_exec` / `module_exec` /
    // `instance_eval` / `instance_exec`, whatever the receiver — constant,
    // local, or none. Oracle at `e59b7b89`: silent on each.
    for sel in [
        "class_eval",
        "module_eval",
        "class_exec",
        "module_exec",
        "instance_eval",
        "instance_exec",
    ] {
        for src in [
            format!("class Foo; end\nFoo.{sel} do\n  zzz_missing\nend\n"),
            format!("class Foo; end\nx = Foo\nx.{sel} do\n  zzz_missing\nend\n"),
            format!("class Foo; end\nFoo.{sel} {{ zzz_missing }}\n"),
            format!(
                "Minitest::Test.{sel} do\n  include ::RSpec::Matchers\n  def m\n    zzz_nested\n  end\nend\n"
            ),
        ] {
            let d = unresolved(src.as_bytes());
            assert!(d.is_empty(), "eval block body is a class body: {src:?} {d:?}");
        }
    }
}

#[test]
fn unresolved_toplevel_fires_around_receiver_eval_blocks() {
    // The must-still-fire controls: only the LITERAL block counts. The eval
    // call's arguments, a block-pass operand, a receiverless `class_eval`
    // itself, and a call after the block keep the toplevel scope. Oracle at
    // `e59b7b89`: 2:16, 4:17, 5:1, 8:1.
    let src = b"class Foo; end\nFoo.class_eval(zzz_arg) do\nend\nFoo.class_eval(&zzz_pass)\nclass_eval do\n  zzz_body\nend\nzzz_after\n";
    let d = unresolved(src);
    let mut at: Vec<(usize, usize)> = d.iter().map(|x| line_col(src, x.start_offset)).collect();
    at.sort_unstable();
    assert_eq!(at, vec![(2, 16), (4, 17), (5, 1), (8, 1)], "got {d:?}");
}

#[test]
fn catalog_entries_are_correct() {
    let entry = catalog(CALL_UNDEFINED_METHOD).expect("catalog entry must exist");
    assert_eq!(entry.default_severity, Severity::Error);
    assert_eq!(entry.evidence_tier, "high");
    assert!(entry.documentation_url.contains("call-undefined-method"));

    let entry = catalog(CALL_WRONG_ARITY).expect("catalog entry must exist");
    assert_eq!(entry.default_severity, Severity::Error);
    assert_eq!(entry.evidence_tier, "high");

    let entry = catalog(CALL_POSSIBLE_NIL_RECEIVER).expect("catalog entry must exist");
    // `error` under the default balanced profile (matches the oracle).
    assert_eq!(entry.default_severity, Severity::Error);
    assert_eq!(entry.evidence_tier, "medium");

    let entry = catalog(FLOW_DEAD_ASSIGNMENT).expect("catalog entry must exist");
    assert_eq!(entry.default_severity, Severity::Warning);
    assert_eq!(entry.evidence_tier, "medium");
    assert!(entry.documentation_url.contains("flow-dead-assignment"));

    let entry = catalog(FLOW_UNREACHABLE_BRANCH).expect("catalog entry must exist");
    assert_eq!(entry.default_severity, Severity::Warning);
    assert_eq!(entry.evidence_tier, "high");
    assert!(entry.documentation_url.contains("flow-unreachable-branch"));

    let entry = catalog(FLOW_ALWAYS_TRUTHY_CONDITION).expect("catalog entry must exist");
    assert_eq!(entry.default_severity, Severity::Warning);
    assert_eq!(entry.evidence_tier, "medium");
    assert!(entry.documentation_url.contains("flow-always-truthy-condition"));

    let entry = catalog(CALL_UNRESOLVED_TOPLEVEL).expect("catalog entry must exist");
    assert_eq!(entry.default_severity, Severity::Warning);
    assert_eq!(entry.evidence_tier, "low");
    assert!(entry.documentation_url.contains("call-unresolved-toplevel"));

    assert!(catalog("unknown.rule").is_none());
}

// -- in-source suppression --------------------------------------------

fn diag(rule: &'static str) -> Diagnostic {
    Diagnostic {
        rule_id: rule,
        start_offset: 0,
        end_offset: 0,
        message: String::new(),
        severity: Severity::Error,
        source_family: "builtin",
        receiver_type: None,
        receiver_classes: None,

        method_name: None,
        project_definition_site: None,
    }
}

fn surviving_rules(
    diags: Vec<(usize, Diagnostic)>,
    comments: &[(usize, usize, String)],
) -> Vec<(usize, &'static str)> {
    filter_suppressed(diags, comments)
        .into_iter()
        .map(|(line, d)| (line, d.rule_id))
        .collect()
}

#[test]
fn line_disable_drops_only_that_lines_rule() {
    let diags = vec![
        (2, diag(CALL_UNDEFINED_METHOD)),
        (4, diag(CALL_UNDEFINED_METHOD)),
    ];
    let comments = vec![(4, 0, "# rigor:disable call.undefined-method".to_string())];
    // Only the L4 diagnostic is suppressed; L2 survives.
    assert_eq!(surviving_rules(diags, &comments), vec![(2, CALL_UNDEFINED_METHOD)]);
}

#[test]
fn line_disable_all_drops_every_rule_on_that_line() {
    let diags = vec![
        (3, diag(CALL_UNDEFINED_METHOD)),
        (3, diag(CALL_WRONG_ARITY)),
        (5, diag(CALL_WRONG_ARITY)),
    ];
    let comments = vec![(3, 0, "# rigor:disable all".to_string())];
    assert_eq!(surviving_rules(diags, &comments), vec![(5, CALL_WRONG_ARITY)]);
}

#[test]
fn disable_file_drops_rule_on_every_line() {
    let diags = vec![
        (2, diag(CALL_UNDEFINED_METHOD)),
        (9, diag(CALL_UNDEFINED_METHOD)),
        (9, diag(CALL_WRONG_ARITY)),
    ];
    // The directive sits on line 1 but scopes the whole file.
    let comments = vec![(1, 0, "# rigor:disable-file undefined-method".to_string())];
    assert_eq!(surviving_rules(diags, &comments), vec![(9, CALL_WRONG_ARITY)]);
}

#[test]
fn disable_file_all_drops_everything() {
    let diags = vec![
        (2, diag(CALL_UNDEFINED_METHOD)),
        (4, diag(CALL_WRONG_ARITY)),
        (6, diag(CALL_POSSIBLE_NIL_RECEIVER)),
    ];
    let comments = vec![(1, 0, "# rigor:disable-file all".to_string())];
    assert!(filter_suppressed(diags, &comments).is_empty());
}

#[test]
fn family_token_call_expands_to_all_call_rules() {
    let diags = vec![
        (2, diag(CALL_UNDEFINED_METHOD)),
        (2, diag(CALL_WRONG_ARITY)),
        (2, diag(CALL_POSSIBLE_NIL_RECEIVER)),
        (2, diag(CALL_UNRESOLVED_TOPLEVEL)),
    ];
    let comments = vec![(2, 0, "# rigor:disable call".to_string())];
    assert!(filter_suppressed(diags, &comments).is_empty());
}

#[test]
fn legacy_alias_resolves_to_canonical_id() {
    let diags = vec![(4, diag(CALL_UNDEFINED_METHOD))];
    let comments = vec![(4, 0, "# rigor:disable undefined-method".to_string())];
    assert!(filter_suppressed(diags, &comments).is_empty());
}

#[test]
fn comma_and_whitespace_separated_tokens() {
    let diags = vec![
        (2, diag(CALL_UNDEFINED_METHOD)),
        (2, diag(CALL_WRONG_ARITY)),
    ];
    let comments = vec![(2, 0, "# rigor:disable undefined-method, wrong-arity".to_string())];
    assert!(filter_suppressed(diags, &comments).is_empty());
}

#[test]
fn unrelated_rule_or_line_is_not_suppressed() {
    // A disable for a DIFFERENT rule on the same line must not drop it.
    let same_line = filter_suppressed(
        vec![(4, diag(CALL_UNDEFINED_METHOD))],
        &[(4, 0, "# rigor:disable wrong-arity".to_string())],
    );
    assert_eq!(same_line.len(), 1);

    // A disable on a DIFFERENT line must not drop it.
    let other_line = filter_suppressed(
        vec![(4, diag(CALL_UNDEFINED_METHOD))],
        &[(7, 0, "# rigor:disable undefined-method".to_string())],
    );
    assert_eq!(other_line.len(), 1);
}

#[test]
fn disable_file_negative_lookahead_not_read_as_line_disable() {
    // `disable-file` must NOT also register as a line-level `disable` for the
    // comment's own line (reference `(?!-file)`).
    let line_set =
        parse_suppression_comments(&[(3, 0, "# rigor:disable-file undefined-method".to_string())]);
    assert!(!line_set.0.contains_key(&3));
    assert!(line_set.1.suppresses(CALL_UNDEFINED_METHOD));
}

/// Issue #253 — the FILTER side consumes the same class-bounded capture as
/// the surveillance, so a `call.undefined-method*` marker still suppresses
/// `call.undefined-method` (the reference absorbs `call.undefined-method`
/// and drops the `*`), while a non-class tail absorbs nothing at all.
#[test]
fn bounded_capture_still_absorbs_the_known_token() {
    let (lines, files) =
        parse_suppression_comments(&[(2, 0, "# rigor:disable call.undefined-method*".to_string())]);
    assert!(lines[&2].suppresses(CALL_UNDEFINED_METHOD));
    assert!(!files.suppresses(CALL_UNDEFINED_METHOD));

    // Prose past the class boundary never reaches the token list either.
    let (lines, _) = parse_suppression_comments(&[(
        2,
        0,
        "# rigor:disable call.undefined-method (note)".to_string(),
    )]);
    assert!(lines[&2].suppresses(CALL_UNDEFINED_METHOD));

    // A backtracking capture (one whitespace char) holds no tokens.
    let (lines, files) =
        parse_suppression_comments(&[(2, 0, "# rigor:disable  *foo".to_string())]);
    assert!(!lines[&2].suppresses(CALL_UNDEFINED_METHOD));
    assert!(!files.suppresses(CALL_UNDEFINED_METHOD));

    // Control: the unbounded-reading shape is gone — `*foo` alone is not a
    // token the filter ever absorbs.
    let (lines, _) = parse_suppression_comments(&[(2, 0, "# rigor:disable *foo".to_string())]);
    assert!(!lines.get(&2).is_some_and(|s| s.suppresses(CALL_UNDEFINED_METHOD)));
}

#[test]
fn internal_error_is_never_suppressed() {
    let diags = vec![(2, diag(INTERNAL_ERROR_RULE))];
    let comments = vec![(2, 0, "# rigor:disable all".to_string())];
    // Even `disable all` cannot silence an internal-error diagnostic.
    assert_eq!(filter_suppressed(diags, &comments).len(), 1);
}

#[test]
fn suppress_set_from_tokens_legacy_alias() {
    // The public config helper expands the legacy alias to its canonical id.
    let set = SuppressSet::from_tokens(&["undefined-method"]);
    assert!(set.suppresses(CALL_UNDEFINED_METHOD));
    assert!(!set.suppresses(CALL_WRONG_ARITY));
}

#[test]
fn suppress_set_from_tokens_call_family_and_canonical() {
    // `call` family wildcard expands to every implemented call.* id.
    let set = SuppressSet::from_tokens(&["call"]);
    assert!(set.suppresses(CALL_UNDEFINED_METHOD));
    assert!(set.suppresses(CALL_WRONG_ARITY));
    assert!(set.suppresses(CALL_POSSIBLE_NIL_RECEIVER));
    assert!(set.suppresses(CALL_UNRESOLVED_TOPLEVEL)); // #250
    // A canonical id passes through to itself.
    let set = SuppressSet::from_tokens(&[CALL_WRONG_ARITY]);
    assert!(set.suppresses(CALL_WRONG_ARITY));
    assert!(!set.suppresses(CALL_UNDEFINED_METHOD));
}

#[test]
fn suppress_set_from_tokens_never_matches_internal_error() {
    // Neither `all` nor an explicit `internal-error` token may match the
    // internal-error sentinel — it stays reportable through config too.
    assert!(!SuppressSet::from_tokens(&["all"]).suppresses(INTERNAL_ERROR_RULE));
    assert!(!SuppressSet::from_tokens(&["internal-error"]).suppresses(INTERNAL_ERROR_RULE));
}

#[test]
fn suppress_set_from_tokens_empty_and_unknown_are_inert() {
    let empty: [&str; 0] = [];
    assert!(!SuppressSet::from_tokens(&empty).suppresses(CALL_UNDEFINED_METHOD));
    // An unknown token matches no real diagnostic.
    let set = SuppressSet::from_tokens(&["not-a-real-rule"]);
    assert!(!set.suppresses(CALL_UNDEFINED_METHOD));
    assert!(!set.suppresses(CALL_WRONG_ARITY));
}

#[test]
fn inert_builtin_token_flags_only_typos_under_a_builtin_family() {
    // A built-in-family id that names no real rule → inert (a likely typo).
    assert!(is_inert_builtin_token("call.undefiend-method"));
    assert!(is_inert_builtin_token("flow.dead-assingment"));
    assert!(is_inert_builtin_token("def.override-visibility"));
    // A known canonical id → NOT flagged (recognized).
    assert!(!is_inert_builtin_token("call.undefined-method"));
    assert!(!is_inert_builtin_token("flow.always-truthy-condition"));
    // Even a canonical id rigor-rs doesn't yet emit → NOT flagged (the audit
    // uses the reference's FULL catalogue, not IMPLEMENTED_RULES).
    assert!(!is_inert_builtin_token("def.return-type-mismatch"));
    assert!(!is_inert_builtin_token("call.argument-type-mismatch"));
    // A bare family wildcard → NOT flagged (a valid `disable: [call]`).
    assert!(!is_inert_builtin_token("call"));
    assert!(!is_inert_builtin_token("flow"));
    // A non-built-in family (plugin / legacy alias / arbitrary) → NOT flagged
    // (may resolve at run time; under-warning is FP-safe).
    assert!(!is_inert_builtin_token("undefined-method")); // legacy alias
    assert!(!is_inert_builtin_token("rails.something")); // plugin family
    assert!(!is_inert_builtin_token("all"));
    assert!(!is_inert_builtin_token("not-a-real-rule"));
}

// --- ADR-35 slice 1: def.override-visibility-reduced ----------------------

/// The override-visibility diagnostics in one source string (single-file).
fn override_vis(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == DEF_OVERRIDE_VISIBILITY_REDUCED)
        .collect()
}

/// Cross-file: analyze `files[focus]` against a PROJECT source built over all
/// `files`, returning only the override-visibility diagnostics.
fn override_vis_project(files: &[&[u8]], focus: usize) -> Vec<Diagnostic> {
    let asts: Vec<_> = files.iter().map(|s| lower(&parse(s))).collect();
    let refs: Vec<&LoweredAst> = asts.iter().collect();
    let index = CoreIndex::new();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    analyze_with_source(&asts[focus], &mut interner, &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == DEF_OVERRIDE_VISIBILITY_REDUCED)
        .collect()
}

#[test]
fn override_vis_fires_public_to_private_across_superclass() {
    // The oracle fixture: B < A, A#foo public, B#foo private ⇒ fires.
    let src = b"class A\n  def foo; end\nend\nclass B < A\n  private\n  def foo; end\nend\n";
    let diags = override_vis(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, DEF_OVERRIDE_VISIBILITY_REDUCED);
    assert_eq!(d.severity, Severity::Warning);
    assert_eq!(d.source_family, "builtin");
    assert_eq!(d.method_name.as_deref(), Some("foo"));
    assert_eq!(
        d.message,
        "visibility of `foo' reduced from public to private (overrides A#foo); breaks substitutability"
    );
    // Anchored on the overriding def's name token.
    assert_eq!(&src[d.start_offset..d.end_offset], b"foo");
}

#[test]
fn override_vis_alias_adopted_method_is_the_parent() {
    // rigor-rs#458: `def z; alias_method :m, :z` makes `M` the override
    // parent of `m` — the `private :m` mark applies to `M#m`, not `B#m`, so
    // no reduction is provable (the oracle is silent).
    let src = b"module M
  def z; end
  alias_method :m, :z
  private :m
end
class B; def m; end; end
class C < B
  include M
  private
  def m; end
end
";
    assert!(override_vis(src).is_empty());
    // A dangling alias (target never defined) leaves `M` a non-definer —
    // the parent walk continues to `B` (the oracle fires `overrides B#m`;
    // the port still declines through the discharge marks).
    let dangling = b"module M
  def z; end
  alias m q
end
class B; def m; end; end
class C < B
  include M
  private
  def m; end
end
";
    let _ = override_vis(dangling);
}

#[test]
fn override_vis_fires_public_to_protected() {
    let src = b"class A\n  def foo; end\nend\nclass B < A\n  protected\n  def foo; end\nend\n";
    let diags = override_vis(src);
    assert_eq!(diags.len(), 1);
    assert_eq!(
        diags[0].message,
        "visibility of `foo' reduced from public to protected (overrides A#foo); breaks substitutability"
    );
}

#[test]
fn override_vis_silent_on_widening() {
    // private parent ⇒ public override is a WIDENING (not a reduction) ⇒ silent.
    let src = b"class A\n  private\n  def foo; end\nend\nclass B < A\n  def foo; end\nend\n";
    assert!(override_vis(src).is_empty());
    // protected ⇒ public widening too.
    let src2 = b"class A\n  protected\n  def foo; end\nend\nclass B < A\n  def foo; end\nend\n";
    assert!(override_vis(src2).is_empty());
}

#[test]
fn override_vis_silent_when_ancestor_is_rbs_or_unknown() {
    // `class B < ApplicationRecord` — the super is not a project source class
    // ⇒ no project ancestor defines the method ⇒ silent (RBS carve-out).
    let src = b"class B < ApplicationRecord\n  private\n  def foo; end\nend\n";
    assert!(override_vis(src).is_empty());
}

#[test]
fn override_vis_silent_when_no_ancestor_defines() {
    // B < A but A does not define `foo` ⇒ silent.
    let src = b"class A\n  def other; end\nend\nclass B < A\n  private\n  def foo; end\nend\n";
    assert!(override_vis(src).is_empty());
}

#[test]
fn override_vis_silent_on_singleton_def() {
    // `def self.foo` is a singleton method — never in the visibility table ⇒
    // silent even under a bare `private`.
    let src = b"class A\n  def foo; end\nend\nclass B < A\n  private\n  def self.foo; end\nend\n";
    assert!(override_vis(src).is_empty());
}

#[test]
fn override_vis_fires_on_private_def_form() {
    // v0.4.4 (#1819): `private def foo` records `foo` at the call's visibility,
    // so it reduces a public parent's `foo` (oracle-probed, anchored on the
    // wrapped def's name).
    let src = b"class A\n  def foo; end\nend\nclass B < A\n  private def foo; end\nend\n";
    let diags = override_vis(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "visibility of `foo' reduced from public to private (overrides A#foo); breaks substitutability"
    );
}

#[test]
fn override_vis_fires_across_included_module() {
    // M#foo public (included into B); B#foo private ⇒ fires, overrides M#foo.
    let src = b"module M\n  def foo; end\nend\nclass B\n  include M\n  private\n  def foo; end\nend\n";
    let diags = override_vis(src);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "visibility of `foo' reduced from public to private (overrides M#foo); breaks substitutability"
    );
}

#[test]
fn override_vis_fires_cross_file() {
    // Parent A in file 0, subclass B (private override) in file 1 — built via
    // `build_project`, the walk resolves A across files and fires.
    let a = b"class A\n  def foo; end\nend\n" as &[u8];
    let b = b"class B < A\n  private\n  def foo; end\nend\n" as &[u8];
    let diags = override_vis_project(&[a, b], 1);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "visibility of `foo' reduced from public to private (overrides A#foo); breaks substitutability"
    );
}

/// Issue #92 invariant 1, example 1 — two FILES that give `Base#m`
/// different visibilities. The project index used to record
/// `method_visibilities` first-write-wins, so `a,b` warned "public to
/// private" where the reference is silent. The reference's answer there rests
/// on load order and on the file being checked, so since issue #473 the port
/// reads the slot as unknown and declines in BOTH orders (oracle-probed at the
/// v0.4.7 pin: silent either way for these two files).
#[test]
fn override_vis_project_order_is_normative() {
    let a = b"class Base\n  def m\n    1\n  end\nend\n" as &[u8];
    let b = b"class Base\n  private\n  def m\n    2\n  end\nend\n\nclass Sub < Base\n  private\n  def m\n    3\n  end\nend\n" as &[u8];
    let forward = override_vis_project(&[a, b], 1);
    assert!(forward.is_empty(), "a,b must stay silent, got {forward:?}");
    let reversed = override_vis_project(&[b, a], 0);
    assert!(reversed.is_empty(), "b,a must stay silent, got {reversed:?}");
}

/// Issue #473 — within ONE file a later reopening's visibility wins, as the
/// reference's per-file table does: a public `B#foo` reopened as `private`
/// is private (silent), and the reverse order is public (fires). A reopening
/// that only re-marks the name (`private :foo`) re-marks the earlier slot.
#[test]
fn override_vis_same_file_reopening_is_last_write_wins() {
    let child = "class S < B\n  protected\n  def foo = 3\nend\n";
    let run = |parent: &str| override_vis_project(&[format!("{parent}{child}").as_bytes()], 0);
    assert!(run("class B; def foo = 1; end\nclass B; private def foo = 2; end\n").is_empty());
    assert!(run("class B; def foo = 1; end\nclass B; private; def foo = 2; end\n").is_empty());
    assert!(run("class B; def foo = 1; end\nclass B; private :foo; end\n").is_empty());
    assert!(run("class B; def foo = 1; end\nclass B; private attr_reader :foo; end\n").is_empty());
    assert!(run("class B; def foo = 1; end\nclass B; module_function :foo; end\n").is_empty());
    let fires = run("class B; private def foo = 1; end\nclass B; def foo = 2; end\n");
    assert_eq!(fires.len(), 1, "a later public reopening must fire, got {fires:?}");
    assert_eq!(
        fires[0].message,
        "visibility of `foo' reduced from public to protected (overrides B#foo); breaks substitutability"
    );
    let remarked = run("class B; private; def foo = 1; end\nclass B; public :foo; end\n");
    assert_eq!(remarked.len(), 1, "`public :foo` in a reopening must fire, got {remarked:?}");
}

/// Issue #92 invariant 1, example 2 — the same for `include` ACCUMULATION
/// order, on a fully idiomatic shape (one class reopened in two files, each
/// adding an include). Before v0.4.1 the MRO's nearest defining ancestor
/// flipped with the file order. Since upstream v0.4.1 (ADR-119 WD2, the
/// multi-file mark) a class declared in two or more files with two or more
/// mixin edges has no known edge order — their order across files is load
/// order — so the override lint declines in BOTH orders (oracle-probed at the
/// v0.4.1 pin: silent either way).
#[test]
fn override_vis_project_include_order_is_normative() {
    let mods =
        b"module M1\n  def m; 1; end\nend\nmodule M2\n  private\n  def m; 2; end\nend\n"
            as &[u8];
    let a = b"class Foo\n  include M1\nend\n" as &[u8];
    let b = b"class Foo\n  include M2\n  private\n  def m; 3; end\nend\n" as &[u8];
    let forward = override_vis_project(&[mods, a, b], 2);
    assert!(forward.is_empty(), "mods,a,b must stay silent, got {forward:?}");
    let reversed = override_vis_project(&[mods, b, a], 1);
    assert!(reversed.is_empty(), "mods,b,a must stay silent, got {reversed:?}");
}

/// MUST STILL FIRE beside the multi-file decline above: a class declared in
/// two files with only ONE mixin edge has no cross-file order to doubt
/// (oracle-probed at the v0.4.1 pin: fires).
#[test]
fn override_vis_multi_file_single_edge_still_fires() {
    let mods = b"module M1\n  def m; 1; end\nend\n" as &[u8];
    let a = b"class Foo\n  include M1\nend\n" as &[u8];
    let b = b"class Foo\n  private\n  def m; 3; end\nend\n" as &[u8];
    let diags = override_vis_project(&[mods, a, b], 2);
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "visibility of `m' reduced from public to private (overrides M1#m); breaks substitutability"
    );
}

#[test]
fn override_vis_catalog_entry_matches_oracle() {
    let e = catalog(DEF_OVERRIDE_VISIBILITY_REDUCED).expect("catalog entry must exist");
    assert_eq!(e.default_severity, Severity::Warning);
    assert_eq!(e.evidence_tier, "high");
    assert_eq!(
        e.documentation_url,
        "https://rigor.typedduck.fail/manual/04-diagnostics/#rule-def-override-visibility-reduced"
    );
}

// --- flow.always-raises (Integer ÷/% by constant-zero divisor) -----------

/// Diagnostics filtered to just the always-raises rule.
fn always_raises_diags(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == FLOW_ALWAYS_RAISES)
        .collect()
}

#[test]
fn always_raises_fires_on_literal_int_div_zero() {
    // Byte-exact with the oracle: `5 / 0` ⇒ error, message anchored on `/`.
    let src = b"5 / 0\n";
    let diags = always_raises_diags(src);
    assert_eq!(diags.len(), 1, "expected one diag, got {diags:?}");
    let d = &diags[0];
    assert_eq!(d.rule_id, FLOW_ALWAYS_RAISES);
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.source_family, "builtin");
    assert_eq!(
        d.message,
        "always raises ZeroDivisionError: `/' by zero on Integer receiver"
    );
    // Span anchors on the operator token (the message loc), matching the
    // oracle's column.
    assert_eq!(&src[d.start_offset..d.end_offset], b"/");
}

#[test]
fn always_raises_fires_on_modulo_zero() {
    let src = b"10 % 0\n";
    let diags = always_raises_diags(src);
    assert_eq!(diags.len(), 1, "expected one diag, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "always raises ZeroDivisionError: `%' by zero on Integer receiver"
    );
}

#[test]
fn always_raises_fires_through_local_binding() {
    // `x = 5; x / 0` — the receiver folds to `Constant[Int(5)]` (Integer-
    // rooted), the divisor is constant zero ⇒ fire (oracle parity).
    let src = b"x = 5\nx / 0\n";
    let diags = always_raises_diags(src);
    assert_eq!(diags.len(), 1, "expected one diag, got {diags:?}");
    assert_eq!(
        diags[0].message,
        "always raises ZeroDivisionError: `/' by zero on Integer receiver"
    );
}

#[test]
fn always_raises_fires_on_named_ops() {
    // `div`, `modulo`, `divmod` are in the reference's op set.
    for (src, op) in [
        (b"7.div(0)\n" as &[u8], "div"),
        (b"8.modulo(0)\n", "modulo"),
        (b"9.divmod(0)\n", "divmod"),
    ] {
        let diags = always_raises_diags(src);
        assert_eq!(diags.len(), 1, "expected one diag for {op}, got {diags:?}");
        assert_eq!(
            diags[0].message,
            format!("always raises ZeroDivisionError: `{op}' by zero on Integer receiver")
        );
    }
}

#[test]
fn always_raises_fires_on_bignum_receiver_div_zero() {
    // `99999999999999999999 / 0` — a `Constant[BigInt]` receiver is
    // Integer-rooted on the oracle (`value.is_a?(Integer)` covers Bignum),
    // so the literal-zero divisor still fires (rigor-rs#877).
    for (src, op) in [
        (b"99999999999999999999 / 0\n" as &[u8], "/"),
        (b"99999999999999999999 % 0\n", "%"),
        (b"99999999999999999999.div(0)\n", "div"),
        (b"99999999999999999999.modulo(0)\n", "modulo"),
        (b"99999999999999999999.divmod(0)\n", "divmod"),
    ] {
        let diags = always_raises_diags(src);
        assert_eq!(diags.len(), 1, "expected one diag for {op}, got {diags:?}");
        assert_eq!(
            diags[0].message,
            format!("always raises ZeroDivisionError: `{op}' by zero on Integer receiver")
        );
    }
    // A Bignum DIVISOR is not the constant `0` — still silent.
    assert!(always_raises_diags(b"5 / 99999999999999999999\n").is_empty());
}

#[test]
fn always_raises_silent_on_nonzero_divisor() {
    // `5 / 2` — a valid division, never raises ⇒ silent.
    assert!(always_raises_diags(b"5 / 2\n").is_empty());
}

#[test]
fn always_raises_silent_on_float_divisor() {
    // `5 / 0.0` — Float division by zero is `Infinity`, NOT an error. The
    // oracle is silent; rigor-rs must be too (the divisor is not a constant
    // Integer zero).
    assert!(always_raises_diags(b"5 / 0.0\n").is_empty());
}

#[test]
fn always_raises_silent_on_float_receiver() {
    // `5.0 / 0` — Float receiver ⇒ Float division ⇒ `Infinity`, not an error.
    // The oracle declines (receiver not Integer-rooted); rigor-rs must too.
    assert!(always_raises_diags(b"5.0 / 0\n").is_empty());
}

#[test]
fn always_raises_silent_on_nonconstant_divisor() {
    // `x / y` with `y` non-constant ⇒ the divisor is not a constant zero ⇒
    // decline (never guess on a dynamic divisor).
    assert!(always_raises_diags(b"x = 5\nx / y\n").is_empty());
}

#[test]
fn always_raises_silent_on_dynamic_receiver() {
    // `x / 0` where `x` is never bound ⇒ Dynamic receiver, not Integer-rooted
    // ⇒ decline (zero-FP keystone).
    assert!(always_raises_diags(b"x / 0\n").is_empty());
}

#[test]
fn always_raises_silent_on_block_call() {
    // A block changes dispatch ⇒ decline. `5.div(0) { }` is contrived but
    // exercises the block gate.
    assert!(always_raises_diags(b"5.div(0) { 1 }\n").is_empty());
}

#[test]
fn always_raises_catalog_entry_matches_oracle() {
    let e = catalog(FLOW_ALWAYS_RAISES).expect("catalog entry must exist");
    assert_eq!(e.default_severity, Severity::Error);
    assert_eq!(e.evidence_tier, "high");
    assert_eq!(
        e.documentation_url,
        "https://rigor.typedduck.fail/manual/04-diagnostics/#rule-flow-always-raises"
    );
}

// --- ADR-0033: project `sig/`-declared class instance witnessing ----------

/// Analyze `src` against a CoreIndex built WITH a project `sig/` dir holding
/// `class Widget; def spin: () -> Integer; end`. Uses a real temp dir (sig
/// ingestion is filesystem-driven). Returns undefined-method diagnostics.
fn run_with_widget_sig(label: &str, src: &[u8]) -> Vec<Diagnostic> {
    // `label` makes the dir unique per test — tests run in parallel threads
    // sharing one process id, so a shared path would let one test's cleanup
    // wipe another's sig file mid-run.
    let dir = std::env::temp_dir()
        .join(format!("rigor-rules-sig-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("widget.rbs"), "class Widget\n  def spin: () -> Integer\nend\n")
        .expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

#[test]
fn project_sig_new_instance_typo_is_witnessed() {
    // `Widget.new.spni` — Widget is declared in project sig/, so the reference
    // (and now rigor-rs) witnesses the typo on the `.new` instance.
    let diags = run_with_widget_sig("typo", b"Widget.new.spni\n");
    assert_eq!(diags.len(), 1, "expected witness, got {diags:?}");
    assert_eq!(diags[0].receiver_type.as_deref(), Some("Widget"));
    assert_eq!(diags[0].method_name.as_deref(), Some("spni"));
    assert_eq!(diags[0].severity, Severity::Error);
}

#[test]
fn project_sig_new_instance_valid_method_is_silent() {
    // `spin` IS declared ⇒ no diagnostic (the sig is authoritative both ways).
    assert!(run_with_widget_sig("valid", b"Widget.new.spin\n").is_empty());
}

#[test]
fn project_sig_new_instance_through_variable_is_witnessed() {
    // The instance type survives the local binding (`w = Widget.new; w.spni`).
    let diags = run_with_widget_sig("var", b"w = Widget.new\nw.spin\nw.spni\n");
    assert_eq!(diags.len(), 1, "expected one witness, got {diags:?}");
    assert_eq!(diags[0].receiver_type.as_deref(), Some("Widget"));
}

#[test]
fn bundled_stdlib_new_instance_stays_lenient_with_sig_loaded() {
    // Provenance gate: even with a project sig/ present, a bundled stdlib
    // class (`Pathname`, NOT project-sig) keeps the reference's `.new`
    // leniency — its typo must NOT be witnessed.
    assert!(run_with_widget_sig("pathname", b"Pathname.new(\"a\").spni\n").is_empty());
}

/// Analyze `src` against a caller-supplied project `sig/t.rbs`, returning
/// every diagnostic (the project-sig helpers above filter to one rule).
fn run_with_project_sig(label: &str, rbs: &str, src: &[u8]) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir()
        .join(format!("rigor-rules-projsig-{}-{label}", std::process::id()));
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

/// rigor-rs#1302: an alias imported through a module self-type carries its
/// return type and arity through project-sig dispatch: the chained typo, the
/// local-binding typo, and the wrong-arity call all fire as on the reference.
#[test]
fn project_sig_self_type_alias_import_signatures() {
    let rbs = "\
class K
  def y: () -> Integer
end
module A : K
  alias ya y
end
class CA
  include A
end
module Ns
  class K
    def y: () -> Integer
  end
  module A : K
    alias ya y
  end
  class CA
    include A
  end
end
";
    let src = b"CA.new.ya.zork\nx = CA.new.ya\nx.upcase\nCA.new.ya(1, 2)\nNs::CA.new.ya.zork\nNs::CA.new.ya(1)\n";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let diags = run_with_project_sig("issue1302", rbs, src);
    let rows: Vec<(&str, usize, String)> = diags
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                1,
                "undefined method `zork' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                3,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_WRONG_ARITY,
                4,
                "wrong number of arguments to `ya' on CA (given 2, expected 0)".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `zork' for Integer".to_string()
            ),
            (
                CALL_WRONG_ARITY,
                6,
                "wrong number of arguments to `ya' on Ns::CA (given 1, expected 0)".to_string()
            ),
        ]
    );
    // Shadowing control: the includer's own `y` does not retarget the alias.
    let shadow_src = b"CA.new.ya.abs\nCA.new.ya.upcase\n";
    let shadow = run_with_project_sig(
        "issue1302-shadow",
        "class K\n  def y: () -> Integer\nend\nmodule A : K\n  alias ya y\nend\nclass CA\n  include A\n  def y: () -> String\nend\n",
        shadow_src,
    );
    assert_eq!(
        shadow
            .iter()
            .map(|d| {
                (
                    d.rule_id,
                    shadow_src[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1,
                    d.message.as_str(),
                )
            })
            .collect::<Vec<_>>(),
        vec![(
            CALL_UNDEFINED_METHOD,
            2,
            "undefined method `upcase' for Integer"
        )]
    );
}

/// rigor-rs#1302 Round 1 review, blocking 1: `call.wrong-arity` must keep the
/// reference's receiver/signature declines while still admitting project-sig
/// classes. Covers leaf-name collisions, module/Class metaclass receivers,
/// OpenStruct's open receiver, and `inferred-signature` members.
#[test]
fn review_1322_wrong_arity_receiver_gates() {
    // Source-only classes sharing a leaf with a namespaced stdlib RBS class
    // (`Process::Status`, `PrettyPrint::Text`, `RubyVM::AbstractSyntaxTree::Node`)
    // must not borrow that signature from the leaf-merged short table.
    for (label, src) in [
        (
            "status",
            &b"class Status\n  def to_i(a) = a\nend\nStatus.new.to_i(1)\n"[..],
        ),
        (
            "text",
            &b"class Text\n  def value(a, b) = a\nend\nText.new.value(1, 2)\n"[..],
        ),
        (
            "node",
            &b"Node = Struct.new(:next_sibling)\nNode.new(1).parent(1)\n"[..],
        ),
        (
            "names",
            &b"class Node; def parent(a) = a; end\nNode.new.parent(1)\n\
               class Document; def parent(a) = a; end\nDocument.new.parent(1)\n\
               class Element; def parent(a) = a; end\nElement.new.parent(1)\n\
               class Parser; def parse(a) = a; end\nParser.new.parse(1)\n\
               class Version; def release(a) = a; end\nVersion.new.release(1)\n\
               class Location; def path(a) = a; end\nLocation.new.path(1)\n\
               class Tms; def utime(a) = a; end\nTms.new.utime(1)\n\
               class Stat; def size(a) = a; end\nStat.new.size(1)\n"[..],
        ),
        (
            "openstruct",
            &b"require \"ostruct\"\nOpenStruct.new.then(1)\nOpenStruct.new.freeze(1)\n"[..],
        ),
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "{label}: expected silent, got {diags:?}");
    }

    // A top-level project-sig class sharing a leaf with a nested project-sig
    // class uses its own isolated signature; the nested class still fires.
    let widget_src = b"Widget.new.run\nAdmin::Widget.new.run\n";
    let widget = run_with_project_sig(
        "review1322-widget",
        "module Admin\n  class Widget\n    def run: (Integer) -> String\n  end\nend\n\
         class Widget\n  def run: () -> Integer\nend\n",
        widget_src,
    );
    assert_eq!(
        widget
            .iter()
            .map(|d| {
                (
                    d.rule_id,
                    widget_src[..d.start_offset]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count()
                        + 1,
                    d.message.as_str(),
                )
            })
            .collect::<Vec<_>>(),
        vec![(
            CALL_WRONG_ARITY,
            2,
            "wrong number of arguments to `run' on Admin::Widget (given 0, expected 1)"
        )]
    );

    // Instance-side module receiver and generic metaclass receiver decline.
    let meta = run_with_project_sig(
        "review1322-meta",
        "module A\n  def ya: () -> Integer\n  def y: () -> Integer\nend\n\
         class H\n  def a: () -> A\n  def c: () -> Class\nend\n",
        b"H.new.a.ya(1)\nH.new.a.y(1)\nH.new.c.name(1)\n",
    );
    assert!(meta.is_empty(), "metaclass/module receivers: {meta:?}");

    // A member carrying `%a{rigor:v1:inferred-signature}` is a defaulted
    // rbs-inline skeleton, not an authored parameter contract.
    let inferred = run_with_project_sig(
        "review1322-inferred",
        "class InferredFoo\n  %a{rigor:v1:inferred-signature}\n  def run: (Integer) -> String\nend\n",
        b"InferredFoo.new.run(1, 2)\nInferredFoo.new.run\n",
    );
    assert!(inferred.is_empty(), "inferred-signature: {inferred:?}");
}

/// rigor-rs#1302 Round 1 review, blocking 2: RBS resolves an alias original
/// against the receiver definition built so far (superclass, earlier includes,
/// prepend's owner) before falling back to the declaring module's self-type.
#[test]
fn review_1322_alias_resolution_order_matches_reference() {
    let rbs = "\
class K
  def y: () -> Integer
end
module A : K
  alias ya y
end
class Base
  def y: (Integer) -> String
end
class CS < Base
  include A
end
module M
  def y: (Integer) -> String
end
class CM
  include M
  include A
end
class CPP
  prepend A
  def y: (Integer) -> String
end
interface _Y
  def y: () -> Integer
end
module AI : _Y
  alias yi y
end
class CAI < Base
  include AI
end
class BaseObj
  def to_s: () -> Integer
end
module Obj
  alias s to_s
end
class CObj2 < BaseObj
  include Obj
end
class CM2
  include A
  include M
end
";
    let src = b"CS.new.ya(1)\nCS.new.ya(1).upcase\nCM.new.ya(1)\nCPP.new.ya(1)\nCAI.new.yi(1)\nCObj2.new.s.upcase\nCM2.new.ya(1)\n";
    let diags = run_with_project_sig("review1322-order", rbs, src);
    let rows: Vec<(&str, usize, String)> = diags
        .iter()
        .map(|d| {
            (
                d.rule_id,
                src[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1,
                d.message.clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                6,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_WRONG_ARITY,
                7,
                "wrong number of arguments to `ya' on CM2 (given 1, expected 0)".to_string()
            ),
        ]
    );
}

/// rigor-rs#286: an RBS attr reader types the receiver of the next call.
#[test]
fn project_sig_attr_reader_types_chained_receiver() {
    let diags = run_with_project_sig(
        "attr-reader-chain",
        "class Plain\n  attr_reader s: String\nend\n",
        b"Plain.new.s.spni\n",
    );
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `spni' for String");
}

/// rigor-rs#286: an accessor's writer carries the declared parameter type.
#[test]
fn project_sig_attr_writer_checks_argument_type() {
    let diags = run_with_project_sig(
        "attr-writer-atm",
        "class Plain\n  attr_accessor s: String\nend\n",
        b"p = Plain.new; p.s = 1\n",
    );
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_ARGUMENT_TYPE_MISMATCH);
    assert_eq!(
        diags[0].message,
        "argument type mismatch at parameter `s' of `s=' on Plain: expected String, got 1"
    );
}

/// rigor-rs#1128: an attribute write to an RBS-declared setter types the
/// expression as the RHS value, not the setter's declared return. The
/// safe-navigation spelling follows the reference's
/// `safe_navigation_call_type`: the RHS override applies to the nil-stripped
/// dispatch and a skipped-call nil is unioned back in (or returned alone for
/// a literal `nil` receiver).
#[test]
fn project_sig_attr_write_types_as_rhs() {
    for (label, sig, src, want) in [
        (
            "attr-write-rhs",
            "class Plain\n  def x=: (String) -> String\nend\n",
            &b"p = Plain.new\n(p.x = \"a\").n5\n"[..],
            "undefined method `n5' for \"a\"",
        ),
        (
            "attr-write-return-other-class",
            "class Plain\n  def x=: (String) -> Integer\nend\n",
            &b"p = Plain.new\n(p.x = \"a\").n5\n"[..],
            "undefined method `n5' for \"a\"",
        ),
        (
            "attr-write-explicit-setter",
            "class Plain\n  def x=: (String) -> Integer\nend\n",
            &b"p = Plain.new\n(p.x=(\"a\")).n5\n"[..],
            "undefined method `n5' for \"a\"",
        ),
        (
            "attr-write-safe-nav-non-nil",
            "class Plain\n  def x=: (String) -> Integer\nend\n",
            &b"p = Plain.new\n(p&.x = \"a\").n5\n"[..],
            "undefined method `n5' for \"a\"",
        ),
        (
            "attr-write-safe-nav-literal-nil",
            "class Plain\n  def x=: (String) -> Integer\nend\n",
            &b"(nil&.x = \"a\").n5\n"[..],
            "undefined method `n5' for nil",
        ),
    ] {
        let diags = run_with_project_sig(label, sig, src);
        assert!(
            diags.iter().any(|d| d.rule_id == CALL_UNDEFINED_METHOD && d.message == want),
            "expected `{want}` for {label}, got {diags:?}"
        );
    }
}

/// rigor-rs#286: a nilable attr return seeds `call.possible-nil-receiver`,
/// while a method absent on both union arms stays silent.
#[test]
fn project_sig_nilable_attr_receiver_fires_possible_nil() {
    let sig = "class Plain\n  attr_reader n: String?\nend\n";
    let diags = run_with_project_sig(
        "attr-nilable",
        sig,
        b"x = Plain.new.n; x.upcase\n",
    );
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(
        diags[0].message,
        "possible nil receiver: `upcase' is undefined on NilClass"
    );

    assert!(
        run_with_project_sig("attr-nilable-typo", sig, b"x = Plain.new.n; x.spni\n").is_empty(),
        "a typo absent on both union arms must stay silent"
    );
}

/// rigor-rs#286: bundled-RBS attributes use the same typing path. The
/// nilable accessor return seeds `call.possible-nil-receiver` through a local,
/// while a typo absent on both union arms stays silent.
#[test]
fn bundled_nilable_attr_receiver_fires_possible_nil() {
    let diags = run(b"x = Logger::Formatter.new.datetime_format; x.upcase\n");
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(
        diags[0].message,
        "possible nil receiver: `upcase' is undefined on NilClass"
    );

    assert!(
        run(b"x = Logger::Formatter.new.datetime_format; x.spni\n").is_empty(),
        "a typo absent on both union arms must stay silent"
    );
}

/// rigor-rs#286: `attr_reader self.x` types the singleton reader.
#[test]
fn project_sig_singleton_attr_reader_types_chained_receiver() {
    let diags = run_with_project_sig(
        "attr-singleton",
        "class Plain\n  attr_reader self.k: Integer\nend\n",
        b"Plain.k.spni\n",
    );
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `spni' for Integer");
}

/// rigor-rs#450: `run_with_widget_sig` with a caller-supplied `sig/t.rbs`.
/// Returns `(1-based line, receiver_type)` of each undefined-method diagnostic.
fn run_with_sig(label: &str, rbs: &str, src: &[u8]) -> Vec<(u32, Option<String>)> {
    let dir = std::env::temp_dir()
        .join(format!("rigor-rules-sig450-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("t.rbs"), rbs).expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| {
            let line = src[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1;
            (line as u32, d.receiver_type)
        })
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

const SIG_450_CLASS: &str = "class T\n  def self.one: (Integer) -> String\nend\n";

#[test]
fn project_sig_singleton_return_wins_over_body_fold() {
    // The sig's `String` answers ahead of the body's folded `nil`, as an
    // instance call's sig already does: `.upcase` is silent, `.zork`
    // witnesses on `String`. An undeclared `def self.two = nil` keeps its
    // body fold (`for nil`).
    let src = b"class T\n  def self.one(_x) = nil\n  def self.two = nil\nend\n\
T.one(1).upcase\nT.one(1).zork\nT.two.upcase\n";
    assert_eq!(
        run_with_sig("class", SIG_450_CLASS, src),
        vec![(6, Some("String".into())), (7, Some("nil".into()))]
    );
}

#[test]
fn project_sig_singleton_return_singleton_class_and_module_twins() {
    let cos = b"class T\n  class << self\n    def one(_x) = nil\n  end\nend\n\
T.one(1).upcase\nT.one(1).zork\n";
    assert_eq!(run_with_sig("cos", SIG_450_CLASS, cos), vec![(7, Some("String".into()))]);
    let module_sig = "module T\n  def self.one: (Integer) -> String\nend\n";
    let module_src = b"module T\n  def self.one(_x) = nil\nend\nT.one(1).upcase\nT.one(1).zork\n";
    assert_eq!(
        run_with_sig("module", module_sig, module_src),
        vec![(5, Some("String".into()))]
    );
}

#[test]
fn project_sig_singleton_unbuildable_chain_keeps_the_body_fold() {
    // A signature the reference cannot build (missing superclass) answers
    // nothing there, so the body's `nil` still types the call (oracle:
    // `for nil`) — the instance arm's `project_sig_chain_ok` fall-through.
    let rbs = "class U < Missing\n  def self.u: () -> String\nend\n";
    let src = b"class U\n  def self.u = nil\nend\nU.u.upcase\n";
    assert_eq!(run_with_sig("unbuildable", rbs, src), vec![(4, Some("nil".into()))]);
}

#[test]
fn project_sig_singleton_return_resolves_the_receiver_lexically() {
    // Inside `module A`, `T` is `A::T` (sig: String), not the toplevel `T`
    // whose unsigned body folds `nil`.
    let rbs = "module A\n  class T\n    def self.one: (Integer) -> String\n  end\nend\n";
    let src = b"class T\n  def self.one(_x) = nil\nend\n\
module A\n  class T\n    def self.one(_x) = nil\n  end\n  T.one(1).zork\nend\nT.one(1).zork\n";
    assert_eq!(
        run_with_sig("lexical", rbs, src),
        vec![(8, Some("String".into())), (10, Some("nil".into()))]
    );
}

#[test]
fn project_sig_singleton_nilable_return_declines() {
    // `-> String?` is not `String`: the reference (and master) stay silent
    // on `T.nn("a").zork` and on a local holding it — the instance arm's
    // `method_return_nilable` decline. Same for `instance?`, an alias, an
    // inherited nilable, and the qualified `A::T` spelling (the `Singleton`
    // arm). The bare `String` / `instance` twins still witness.
    let rbs = "class T\n  def self.nn: (String) -> String?\n  def self.bare: (String) -> String\n\
  def self.find: () -> instance?\n  alias self.nn2 self.nn\nend\nclass S < T\nend\n\
module A\n  class T\n    def self.an: () -> String?\n  end\nend\n";
    let src = b"class T\n  def self.nn(k) = ENV[k]\n  def self.bare(k) = nil\n  def self.find = nil\nend\n\
class S < T\nend\nmodule A\n  class T\n    def self.an = nil\n  end\nend\n\
T.nn(\"a\").zork\nv = T.nn(\"a\")\nv.present?\nT.find.zork\nT.nn2(\"a\").zork\nS.nn(\"a\").zork\n\
A::T.an.zork\nT.bare(\"a\").zork\n";
    assert_eq!(run_with_sig("nilable", rbs, src), vec![(20, Some("String".into()))]);
}

#[test]
fn project_sig_singleton_receiver_anchoring() {
    // `::T` re-anchors at the top level (Integer, not `A::T`'s String);
    // `self::T` and `k::T` have no lexical answer ⇒ decline.
    let rbs = "class T\n  def self.one: (Integer) -> Integer\nend\n\
module A\n  class T\n    def self.one: (Integer) -> String\n  end\nend\n";
    let src = b"class T\n  def self.one(x) = nil\nend\nmodule A\n  class T\n    def self.one(x) = nil\n  end\n\
  ::T.one(1).abs\n  ::T.one(1).zork\n  self::T.one(1).zork\nend\ndef f(k) = k::T.one(1).zork\n";
    assert_eq!(run_with_sig("anchoring", rbs, src), vec![(9, Some("Integer".into()))]);
}

// -----------------------------------------------------------------------
// flow.duplicate-hash-key (v0.3.0)
// -----------------------------------------------------------------------

/// The diagnostics of one rule, in emit order.
fn of_rule(src: &[u8], rule: &str) -> Vec<Diagnostic> {
    run(src).into_iter().filter(|d| d.rule_id == rule).collect()
}

#[test]
fn dup_hash_key_symbol_shorthand_fires_once() {
    let d = of_rule(b"h = { a: 1, a: 2 }\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(d[0].source_family, "builtin");
    assert_eq!(
        d[0].message,
        "duplicate hash key `:a' in the same literal; this entry overwrites the value first set at line 1"
    );
    // Anchored at the REPEAT key (`a` on the second entry, col 13 in the oracle).
    assert_eq!(d[0].start_offset, 12);
}

#[test]
fn dup_hash_key_string_uses_ruby_inspect_label() {
    let d = of_rule(b"h = { \"a\" => 1, \"a\" => 2 }\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 1);
    assert!(d[0].message.starts_with("duplicate hash key `\"a\"' "), "{}", d[0].message);
}

#[test]
fn dup_hash_key_integer_and_float_are_distinct_kinds() {
    // `1` and `1.0` are different keys (`1.eql?(1.0)` is false) ⇒ SILENT.
    assert!(of_rule(b"h = { 1 => 'x', 1.0 => 'y' }\n", FLOW_DUPLICATE_HASH_KEY).is_empty());
    // Same integer fires.
    assert_eq!(of_rule(b"h = { 1 => 'x', 1 => 'y' }\n", FLOW_DUPLICATE_HASH_KEY).len(), 1);
    // Same float fires.
    assert_eq!(of_rule(b"h = { 1.0 => 'x', 1.0 => 'y' }\n", FLOW_DUPLICATE_HASH_KEY).len(), 1);
}

#[test]
fn dup_hash_key_float_label_is_verbatim_slice() {
    // `1.0` and `1.00` are the same f64 ⇒ collide; the label is the VERBATIM
    // slice of the repeat (`1.00`), not a re-rendered value.
    let d = of_rule(b"h = { 1.0 => 'x', 1.00 => 'y' }\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 1);
    assert!(d[0].message.starts_with("duplicate hash key `1.00' "), "{}", d[0].message);
}

#[test]
fn dup_hash_key_string_vs_symbol_never_collide() {
    assert!(of_rule(b"h = { \"a\" => 1, a: 2 }\n", FLOW_DUPLICATE_HASH_KEY).is_empty());
}

#[test]
fn dup_hash_key_computed_and_interpolated_keys_silent() {
    assert!(of_rule(b"h = { foo => 1, foo => 2 }\n", FLOW_DUPLICATE_HASH_KEY).is_empty());
    assert!(of_rule(b"h = { \"#{x}\" => 1, \"#{x}\" => 2 }\n", FLOW_DUPLICATE_HASH_KEY).is_empty());
}

#[test]
fn dup_hash_key_splat_is_inert_pair_still_fires() {
    let d = of_rule(b"h = { **other, a: 1, a: 2 }\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 1, "{d:?}");
}

#[test]
fn dup_hash_key_true_false_nil() {
    assert_eq!(of_rule(b"h = { nil => 1, nil => 2 }\n", FLOW_DUPLICATE_HASH_KEY).len(), 1);
    assert_eq!(of_rule(b"h = { true => 1, true => 2 }\n", FLOW_DUPLICATE_HASH_KEY).len(), 1);
}

#[test]
fn dup_hash_key_bare_keyword_args_fire() {
    let d = of_rule(b"def m(**o); end\nm(a: 1, a: 2)\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 1, "{d:?}");
}

#[test]
fn dup_hash_key_nested_literal_is_own_scope() {
    // Only the NESTED `a:` pair fires; the outer `a:`/`b:` never cross-compare.
    let d = of_rule(b"h = { a: 1, b: { a: 2, a: 3 } }\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].message.contains("first set at line 1"), "{}", d[0].message);
}

#[test]
fn dup_hash_key_triple_all_reference_original() {
    // `{ a: 1, a: 2, a: 3 }` fires TWICE, both naming the ORIGINAL first line.
    let d = of_rule(b"h = { a: 1, a: 2, a: 3 }\n", FLOW_DUPLICATE_HASH_KEY);
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(d.iter().all(|x| x.message.contains("first set at line 1")));
}

// -----------------------------------------------------------------------
// flow.return-in-ensure (v0.3.0)
// -----------------------------------------------------------------------

fn ret(src: &[u8]) -> Vec<Diagnostic> {
    of_rule(src, FLOW_RETURN_IN_ENSURE)
}

#[test]
fn return_in_ensure_fires_with_static_message() {
    let d = ret(b"def m\n  work\nensure\n  return 1\nend\n");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(
        d[0].message,
        "`return' inside `ensure' discards the method's in-flight return value and swallows any in-flight exception"
    );
}

#[test]
fn return_in_ensure_plain_block_fires_lambda_and_define_method_are_barriers() {
    assert_eq!(ret(b"def m\n  work\nensure\n  [1].each { return }\nend\n").len(), 1);
    assert!(ret(b"def m\n  work\nensure\n  lambda { return 1 }\nend\n").is_empty());
    assert!(ret(b"def m\n  work\nensure\n  -> { return 1 }\nend\n").is_empty());
    assert!(ret(b"def m\n  work\nensure\n  define_method(:f) { return 1 }\nend\n").is_empty());
    assert!(ret(b"def m\n  work\nensure\n  def nested; return 1; end\nend\n").is_empty());
}

#[test]
fn return_in_ensure_proc_block_is_not_a_barrier() {
    assert_eq!(ret(b"def m\n  work\nensure\n  proc { return 1 }\nend\n").len(), 1);
}

#[test]
fn return_in_ensure_two_returns_fire_twice() {
    assert_eq!(ret(b"def m\n  work\nensure\n  return 1\n  return 2\nend\n").len(), 2);
}

#[test]
fn return_in_ensure_toplevel_begin() {
    assert_eq!(ret(b"begin\n  work\nensure\n  return\nend\n").len(), 1);
}

#[test]
fn return_in_ensure_nested_begin_fires_once() {
    // The inner `return 3` is collected exactly once (when the inner
    // BeginRescue is dispatched), NOT double-counted by the outer walk.
    let d = ret(b"def outer\n  work\nensure\n  begin\n    inner\n  ensure\n    return 3\n  end\nend\n");
    assert_eq!(d.len(), 1, "{d:?}");
}

#[test]
fn return_in_ensure_no_return_is_silent() {
    assert!(ret(b"def m\n  work\nensure\n  cleanup\nend\n").is_empty());
}

const RETURN_IN_ENSURE_MESSAGE: &str =
    "`return' inside `ensure' discards the method's in-flight return value and swallows any in-flight exception";

/// The rule's measured reference tuple: CLI exit code (1 only when a row is an
/// error; warning-only rows exit 0) plus `(line, column, severity, message)`
/// per row, in emit order.
fn ret_tuple(src: &str) -> (i32, Vec<(usize, usize, Severity, String)>) {
    let bytes = src.as_bytes();
    let diags = ret(bytes);
    let exit = if diags.iter().any(|d| d.severity == Severity::Error) { 1 } else { 0 };
    let rows = diags
        .into_iter()
        .map(|d| {
            let (line, col) = line_col(bytes, d.start_offset);
            (line, col, d.severity, d.message)
        })
        .collect();
    (exit, rows)
}

fn assert_ret(src: &str, expected: &[(usize, usize)]) {
    let want: Vec<_> = expected
        .iter()
        .map(|&(line, col)| {
            (line, col, Severity::Warning, RETURN_IN_ENSURE_MESSAGE.to_string())
        })
        .collect();
    let (exit, rows) = ret_tuple(src);
    assert_eq!((exit, rows), (0, want), "source:\n{src}");
}

/// v0.5.1 `ReturnInEnsureCollector` frame barriers (upstream #3950, #3972;
/// reference `method_defining_call?` / `lambda_call?` / `kernel_receiver?`).
/// At the v0.4.9 pin the oracle still fires on most of these rows — the port
/// declining them is a disclosed coverage loss (strict zero-FP subset).
#[test]
fn return_in_ensure_v051_method_defining_and_lambda_barriers_are_silent() {
    for stmt in [
        "self.class.define_method(:x) { return 1 }",
        "define_method(:x) { return 1 }",
        "define_singleton_method(:y) { return 2 }",
        "self.define_singleton_method(:y) { return 2 }",
        "send(:define_singleton_method, :w) { return 1 }",
        "__send__(:define_singleton_method, :w) { return 1 }",
        "public_send(:define_singleton_method, :w) { return 1 }",
        "self.public_send(:define_singleton_method, :w) { return 1 }",
        "send(\"define_singleton_method\", :w) { return 1 }",
        "self.lambda { return 1 }",
        "self.send(:lambda) { return 1 }",
        "self.__send__(:lambda) { return 1 }",
        "self.send(\"lambda\") { return 1 }",
        "send(:lambda) { return 1 }",
        "__send__(:lambda) { return 1 }",
        "send(\"lambda\") { return 1 }",
        "Kernel.lambda { return 1 }",
        "::Kernel.lambda { return 1 }",
        "Kernel::lambda { return 1 }",
        "Object::Kernel.lambda { return 1 }",
        // Existing v0.4.9 barrier (stays silent at both pins).
        "send(:define_method, :w) { return 1 }",
    ] {
        let src = format!("def t\n  1\nensure\n  {stmt}\nend\n");
        assert_ret(&src, &[]);
    }
    for stmt in [
        "other.send(:lambda) { return 1 }",
        "other.__send__(\"lambda\") { return 1 }",
    ] {
        let src = format!("def t(other)\n  1\nensure\n  {stmt}\nend\n");
        assert_ret(&src, &[]);
    }
}

/// Must-still-fire controls for the v0.5.1 barriers: same line/column,
/// severity, message and exit code as the reference on both pins.
#[test]
fn return_in_ensure_v051_barrier_controls_still_fire() {
    for (stmt, col) in [
        ("return 1", 3),
        ("[1].each { return }", 14),
        ("proc { return 1 }", 10),
        ("instance_exec { return 1 }", 19),
        ("tap { return 1 }", 9),
        ("self.public_send(:lambda) { return 1 }", 31),
        ("other.lambda { return 1 }", 18),
        ("self.send(meth) { return 1 }", 21),
        ("other.public_send(:lambda) { return 1 }", 32),
    ] {
        let src = format!("def t(other, meth)\n  1\nensure\n  {stmt}\nend\n");
        assert_ret(&src, &[(4, col)]);
    }
    // Only the bare `return 2` fires; the lambda block's `return 1` is walled.
    assert_ret(
        "def t\n  1\nensure\n  self.lambda { return 1 }; return 2\nend\n",
        &[(4, 29)],
    );
}

/// Computed / splat / interpolated `send` names are not read as literals and
/// keep firing, mirroring `Source::Literals.symbol_or_string`.
#[test]
fn return_in_ensure_v051_computed_reflective_names_still_fire() {
    for (stmt, col) in [
        ("send(name) { return 1 }", 16),
        ("send(*[:define_method], :w) { return 1 }", 33),
        ("send(*[:define_singleton_method], :w) { return 1 }", 43),
        ("send(*[:lambda]) { return 1 }", 22),
        ("send(:\"define_#{1}\", :w) { return 1 }", 30),
        ("send(\"define_singleton_method#{1}\", :w) { return 1 }", 45),
        ("send(\"lambda#{1}\") { return 1 }", 24),
        ("send(:\"#{:lambda}\") { return 1 }", 25),
        ("public_send(name) { return 1 }", 23),
        ("self.send(name) { return 1 }", 21),
    ] {
        let src = format!("def t(name)\n  1\nensure\n  {stmt}\nend\n");
        assert_ret(&src, &[(4, col)]);
    }
}

/// Only the block of a barrier call is walled off: a `return` in its receiver
/// or arguments still belongs to the enclosing method and fires.
#[test]
fn return_in_ensure_v051_barrier_receiver_and_args_still_descend() {
    for (src, col) in [
        ("def t\n  1\nensure\n  self.tap { return 1 }.send(:lambda) { return 2 }\nend\n", 14),
        ("def t\n  1\nensure\n  send(:lambda, proc { return 1 }) { return 2 }\nend\n", 24),
        (
            "def t\n  1\nensure\n  self.class.define_method(:x, proc { return 1 }) { return 2 }\nend\n",
            39,
        ),
        ("def t\n  1\nensure\n  self.tap { return 1 }.define_method(:x) { return 2 }\nend\n", 14),
    ] {
        assert_ret(src, &[(4, col)]);
    }
}

#[test]
fn return_in_ensure_descends_through_a_multi_write() {
    // PR #46 review nit: `node_children` needs a `MultiWrite` arm, or the
    // descent stops one hop short of the `Node::Return` the multi-write
    // lowering now puts in the arena. Oracle-verified: the reference fires
    // at 4:19 on this exact source (rigor-rs was silent before the arm —
    // not a regression, since master could not lower the return at all).
    let d = ret(b"def m(flag)\n  do_work\nensure\n  a, b = (flag ? (return 1) : 2), 3\n  [a, b]\nend\n");
    assert_eq!(d.len(), 1, "{d:?}");
    // The `target_exprs` half of the arm is correct descent but currently
    // unreachable for THIS rule: a `return` embedded in a non-local target
    // (`obj[flag ? (return 1) : 2], b = 3, 4`) never enters the arena,
    // because `collect_recoverable_children` recovers reads / writes /
    // calls and NOT `ReturnNode`. That gap is orthogonal to multi-writes
    // and pre-existing (silent on old AND new; the oracle fires at 4:15).
    // Pinned here so a later `ReturnNode` recovery flips it visibly.
    let d = ret(b"def m(flag)\n  do_work\nensure\n  obj[flag ? (return 1) : 2], b = 3, 4\nend\n");
    assert!(d.is_empty(), "known gap: ReturnNode is not a recoverable child; got {d:?}");
}

// -----------------------------------------------------------------------
// suppression.unknown-rule / suppression.empty (v0.3.0)
// -----------------------------------------------------------------------

/// Run the suppression surveillance over a single comment.
fn sup(comment: &str) -> Vec<Diagnostic> {
    suppression_marker_diagnostics(&[(1, 0, comment.to_string())])
}

#[test]
fn suppression_unknown_rule_fires_with_exact_message() {
    let d = sup("# rigor:disable call.no-such-rule");
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].rule_id, SUPPRESSION_UNKNOWN_RULE);
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(
        d[0].message,
        "unknown rule `call.no-such-rule` in `# rigor:disable` — the token matches no known rule, alias, or family, so this suppression has no effect. Likely a typo; `rigor explain <rule>` lists the canonical ids."
    );
}

#[test]
fn suppression_empty_bare_marker_fires() {
    let line = sup("# rigor:disable");
    assert_eq!(line.len(), 1);
    assert_eq!(line[0].rule_id, SUPPRESSION_EMPTY);
    assert_eq!(
        line[0].message,
        "`# rigor:disable` lists no rules, so this suppression has no effect. Name the rules to suppress (`# rigor:disable call.undefined-method`) or use `# rigor:disable all`."
    );
    let file = sup("# rigor:disable-file");
    assert_eq!(file.len(), 1);
    assert_eq!(file[0].rule_id, SUPPRESSION_EMPTY);
    assert!(file[0].message.contains("`# rigor:disable-file`"));
}

#[test]
fn suppression_multiple_unknown_tokens_share_anchor() {
    let d = sup("# rigor:disable call.undefined-method,call.bogus-one, call.bogus-two");
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(d.iter().all(|x| x.rule_id == SUPPRESSION_UNKNOWN_RULE));
    assert!(d.iter().all(|x| x.start_offset == d[0].start_offset));
}

#[test]
fn suppression_known_tokens_stay_silent() {
    assert!(sup("# rigor:disable call").is_empty()); // family
    assert!(sup("# rigor:disable all").is_empty()); // wildcard
    assert!(sup("# rigor:disable undefined-method").is_empty()); // legacy alias
    assert!(sup("# rigor:disable rbs_extended.something").is_empty()); // non-check family
    assert!(sup("# rigor:disable flow.duplicate-hash-key").is_empty()); // new canonical id
    assert!(sup("# rigor:disable flow.shadowed-rescue-clause").is_empty()); // known-but-unimplemented
    assert!(sup("# rigor:disable suppression.unknown-rule").is_empty()); // self
    // #252: the reference's `effect` family and ids, `plugin_trust`, and the
    // sixth bare runtime id are known vocabulary too.
    assert!(sup("# rigor:disable effect").is_empty());
    assert!(sup("# rigor:disable effect.envelope-exceeded").is_empty());
    assert!(sup("# rigor:disable effect.annotations-unchecked").is_empty());
    assert!(sup("# rigor:disable plugin_trust.foo").is_empty());
    assert!(sup("# rigor:disable source-rbs-annotation-not-honoured").is_empty());
}

/// Issue #253 — the reference's `(?<rules>[\w.,\s-]+)` capture STOPS at the
/// first character outside the class, and the greedy `\s+` backtracks into
/// its own run (`\s` is in the class) when the tail starts outside it. Every
/// row was oracle-verified against `LINE`/`FILE_SUPPRESSION_PATTERN` before
/// the porting.
#[test]
fn suppression_capture_stops_at_the_class_boundary() {
    // `call.*` captures `call.` — the token the reference names in its
    // unknown-rule message (not the verbatim `call.*`).
    let d = sup("# rigor:disable call.*");
    assert_eq!(d.len(), 1);
    assert!(d[0].message.contains("unknown rule `call.` in `# rigor:disable`"), "{}", d[0].message);

    // A KNOWN rule before a non-class char: the capture is the known token,
    // so the marker suppresses and no surveillance row fires.
    assert!(sup("# rigor:disable call.undefined-method*").is_empty());
    // Same through trailing prose — the capture ends at `(`.
    assert!(sup("# rigor:disable call.undefined-method (note)").is_empty());

    // One whitespace then a non-class tail: `\s+` cannot shrink, the pattern
    // fails, and the bare/unknown pass diagnoses nothing (the rest is not
    // `[\s,]*` nor rule-list-shaped).
    assert!(sup("# rigor:disable *foo").is_empty());
    // Two whitespace: the capture backtracks onto ONE whitespace character —
    // no tokens, so the marker is EMPTY, not unknown-rule `*foo`.
    let d = sup("# rigor:disable  *foo");
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].rule_id, SUPPRESSION_EMPTY);

    // The `-file` pattern shares the bound; `flow` is a family, so only the
    // `call.` token of `call.,flow` is unknown.
    let d = sup("# rigor:disable-file call.*");
    assert_eq!(d.len(), 1);
    assert!(
        d[0].message.contains("unknown rule `call.` in `# rigor:disable-file`"),
        "{}",
        d[0].message
    );
    let d = sup("# rigor:disable call.,flow");
    assert_eq!(d.len(), 1);
    assert!(d[0].message.contains("unknown rule `call.`"), "{}", d[0].message);
}


#[test]
fn suppression_prose_is_ignored() {
    // A recognised marker word inside documentation prose (non-token text
    // follows) stays an ordinary comment — neither pattern fires.
    assert!(sup("# this documents `# rigor:disable <rule>` usage").is_empty());
    assert!(sup("# see `rigor:disable-next-line` for the RuboCop reflex").is_empty());
    assert!(sup("# the `rigor:enable` spelling is not supported").is_empty());
}

#[test]
fn suppression_unknown_marker_fires_with_exact_message() {
    // The RuboCop reflex: hyphenated `disable-next-line` is invisible to the
    // real suppression grammar, so surveillance flags it (upstream 4e0ca475).
    let d = sup("# rigor:disable-next-line call.undefined-method");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].rule_id, SUPPRESSION_UNKNOWN_MARKER);
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(
        d[0].message,
        "unrecognised suppression marker `rigor:disable-next-line` — Rigor's markers are `# rigor:disable <rules>` (suppresses on its own line) and `# rigor:disable-file <rules>`, so this comment suppresses nothing."
    );
}

#[test]
fn suppression_unknown_marker_covers_enable_and_bare_forms() {
    // `enable` with or without a suffix, and a bare next-line marker.
    assert_eq!(sup("# rigor:enable")[0].rule_id, SUPPRESSION_UNKNOWN_MARKER);
    assert_eq!(sup("# rigor:enable call.undefined-method")[0].rule_id, SUPPRESSION_UNKNOWN_MARKER);
    assert_eq!(sup("# rigor:enable-all")[0].rule_id, SUPPRESSION_UNKNOWN_MARKER);
    assert_eq!(sup("# rigor:disable-next-line")[0].rule_id, SUPPRESSION_UNKNOWN_MARKER);
    // `disable-file` with a further suffix is out-of-grammar too.
    assert_eq!(sup("# rigor:disable-files")[0].rule_id, SUPPRESSION_UNKNOWN_MARKER);
}

#[test]
fn suppression_unknown_marker_declines_real_and_nonmarker_forms() {
    // The two recognised bare markers are handled by empty/unknown-rule, never
    // the unknown-MARKER pass.
    assert!(sup("# rigor:disable-file").iter().all(|d| d.rule_id != SUPPRESSION_UNKNOWN_MARKER));
    assert!(sup("# rigor:disable").iter().all(|d| d.rule_id != SUPPRESSION_UNKNOWN_MARKER));
    // Not a marker word at all — no diagnostic.
    assert!(sup("# rigor:disablexyz").is_empty());
    assert!(sup("# rigor:enablexyz").is_empty());
    // `enable-` with nothing after the hyphen is not a marker.
    assert!(sup("# rigor:enable-").is_empty());
}

#[test]
fn suppression_self_suppression_via_filter() {
    // The surveillance diagnostic flows through filter_suppressed and is
    // suppressed by its own line when acknowledged alongside the bogus token.
    let comment = "# rigor:disable call.bogus suppression.unknown-rule";
    let diags = suppression_marker_diagnostics(&[(1, 0, comment.to_string())]);
    let with_lines: Vec<(usize, Diagnostic)> = diags.into_iter().map(|d| (1, d)).collect();
    let kept = filter_suppressed(with_lines, &[(1, 0, comment.to_string())]);
    assert!(kept.is_empty(), "self-suppression must silence the complaint: {kept:?}");
}

// -----------------------------------------------------------------------
// call.raise-non-exception (v0.3.0)
// -----------------------------------------------------------------------

/// The `call.raise-non-exception` diagnostics for `src`, in source order.
fn raise_diags(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_RAISE_NON_EXCEPTION)
        .collect()
}

/// The single rendered operand of a lone firing (`<type>` in the message).
fn one_raise_operand(src: &[u8]) -> String {
    let diags = raise_diags(src);
    assert_eq!(diags.len(), 1, "expected exactly one firing, got {diags:?}");
    let m = &diags[0].message;
    let start = m.find("operand types as ").unwrap() + "operand types as ".len();
    let end = m.find(", which is not").unwrap();
    m[start..end].to_string()
}

#[test]
fn raise_fires_on_scalar_operands() {
    // Skip when the real Exception/String RBS is unavailable (stub fallback).
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    assert_eq!(one_raise_operand(b"raise 42\n"), "42");
    assert_eq!(one_raise_operand(b"raise :sym\n"), ":sym");
    assert_eq!(one_raise_operand(b"raise nil\n"), "nil");
    assert_eq!(one_raise_operand(b"fail 3.14\n"), "3.14");
    // The message names the method verbatim.
    assert_eq!(raise_diags(b"fail 3.14\n")[0].method_name.as_deref(), Some("fail"));
    assert_eq!(raise_diags(b"raise 42\n")[0].method_name.as_deref(), Some("raise"));
    assert_eq!(raise_diags(b"raise 42\n")[0].severity, Severity::Error);
}

#[test]
fn raise_full_message_is_byte_exact() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    let d = &raise_diags(b"raise 42\n")[0];
    assert_eq!(
        d.message,
        "`raise' operand types as 42, which is not an Exception class, \
         an Exception instance, a String, or an object defining `#exception' \u{2014} \
         this raises TypeError at runtime"
    );
    // Anchor is the `raise` keyword token.
    assert_eq!(&b"raise 42\n"[d.start_offset..d.end_offset], b"raise");
    // No receiver_type for this rule.
    assert!(d.receiver_type.is_none());
}

#[test]
fn raise_singleton_class_operands_fire_including_module_and_generic_carriers() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // A bare class object disjoint from Exception fires with `singleton(X)`.
    assert_eq!(one_raise_operand(b"raise Array\n"), "singleton(Array)");
    assert_eq!(one_raise_operand(b"raise Struct\n"), "singleton(Struct)");
    // The singleton path applies NO module / generic-carrier exclusion —
    // `raise Comparable` / `Class` / `Object` / `Module` / `BasicObject` fire.
    assert_eq!(one_raise_operand(b"raise Comparable\n"), "singleton(Comparable)");
    assert_eq!(one_raise_operand(b"raise Class\n"), "singleton(Class)");
    assert_eq!(one_raise_operand(b"raise Object\n"), "singleton(Object)");
    assert_eq!(one_raise_operand(b"raise Module\n"), "singleton(Module)");
    assert_eq!(one_raise_operand(b"raise BasicObject\n"), "singleton(BasicObject)");
    assert_eq!(one_raise_operand(b"raise Integer\n"), "singleton(Integer)");
}

#[test]
fn raise_instance_and_hash_operands_fire() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // A `Time.new` instance → `Time`.
    assert_eq!(one_raise_operand(b"raise Time.new\n"), "Time");
    // A positional (braced) hash literal → value-pinned `{ a: 1 }`.
    assert_eq!(one_raise_operand(b"raise({a: 1})\n"), "{ a: 1 }");
}

#[test]
fn raise_fires_inside_method_and_class_bodies() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // NOT toplevel-restricted.
    assert_eq!(raise_diags(b"def foo\n  raise 42\nend\n").len(), 1);
    assert_eq!(
        raise_diags(b"class W\n  def go\n    raise 7\n  end\nend\n").len(),
        1
    );
}

#[test]
fn raise_fires_on_third_positional_arg_form() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // Only the first positional argument is checked.
    assert_eq!(one_raise_operand(b"raise 42, \"msg\", caller\n"), "42");
}

#[test]
fn raise_stays_silent_on_legal_operands() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // Exception classes / instances / String are legal.
    assert!(raise_diags(b"raise StandardError\n").is_empty());
    assert!(raise_diags(b"raise RuntimeError\n").is_empty());
    assert!(raise_diags(b"raise KeyError\n").is_empty());
    assert!(raise_diags(b"raise StandardError, \"m\"\n").is_empty());
    assert!(raise_diags(b"raise ArgumentError.new\n").is_empty());
    assert!(raise_diags(b"raise \"plain message\"\n").is_empty());
    assert!(raise_diags(b"raise \"interp #{1}\"\n").is_empty());
}

#[test]
fn raise_stays_silent_on_envelope_bail_cases() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // Bare raise, explicit receiver, splat / bare-kwargs first arg.
    assert!(raise_diags(b"raise\n").is_empty());
    assert!(raise_diags(b"obj.raise(42)\n").is_empty());
    assert!(raise_diags(b"raise *some_ary\n").is_empty());
    assert!(raise_diags(b"raise(a: 1)\n").is_empty(), "bare keyword-hash bails");
    // Unresolved constant / dynamic operand.
    assert!(raise_diags(b"raise NotAThing\n").is_empty());
    assert!(raise_diags(b"raise err\n").is_empty());
    assert!(raise_diags(b"raise self.class\n").is_empty());
    // Qualified constant (unresolved in the source subset).
    assert!(raise_diags(b"raise Foo::Bar\n").is_empty());
}

#[test]
fn raise_stays_silent_on_project_classes_both_paths() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // A project class — even one whose written superclass is StandardError —
    // bails on BOTH the singleton and the instance path (the project gate).
    let src = b"class CustomError < StandardError; end\nraise CustomError\nraise CustomError.new\n";
    assert!(raise_diags(src).is_empty(), "{:?}", raise_diags(src));
}

#[test]
fn raise_stays_silent_when_redefined() {
    if !CoreIndex::new().knows_class("Exception") {
        return;
    }
    // Toplevel def.
    assert!(raise_diags(b"def raise(x); end\nraise 42\n").is_empty());
    // Object reopen.
    assert!(raise_diags(b"class Object\n  def raise(x); end\nend\nraise 42\n").is_empty());
    // Enclosing-class instance def.
    assert!(
        raise_diags(b"class Foo\n  def raise(x); end\n  def go\n    raise 99\n  end\nend\n")
            .is_empty()
    );
    // Enclosing-class singleton def (`def self.raise`).
    assert!(
        raise_diags(b"class Bar\n  def self.raise(x); end\n  def go\n    raise 99\n  end\nend\n")
            .is_empty()
    );
}

#[test]
fn raise_union_fires_only_when_every_arm_illegal() {
    // Constructed directly on the verdict function (rigor-rs types ternaries
    // Dynamic, so a source-level union operand does not arise through
    // inference — the verdict logic is what must be exact).
    let index = CoreIndex::new();
    if !index.knows_class("Exception") {
        return;
    }
    let source = rigor_infer::SourceIndex::build(&lower(&parse(b"\n")), &index);
    let mut i = Interner::new();
    let int = i.int(42);
    let sym = i.intern(Type::Constant(Scalar::Sym("s".into())));
    let string = i.intern(Type::Constant(Scalar::Str("x".into())));
    let all_illegal = rigor_types::Algebra::join(&mut i, int, sym);
    assert_eq!(
        raise_operand_verdict(&i, &index, &source, all_illegal),
        RaiseVerdict::Illegal
    );
    let mixed = rigor_types::Algebra::join(&mut i, int, string);
    assert_eq!(
        raise_operand_verdict(&i, &index, &source, mixed),
        RaiseVerdict::Unknown
    );
}

// -- def.ivar-write-mismatch ------------------------------------------

fn ivar_diags(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == DEF_IVAR_WRITE_MISMATCH)
        .collect()
}

#[test]
fn ivar_mismatch_string_then_integer_fires() {
    let src = b"class Foo\n  def m\n    @x = \"s\"\n    @x = 42\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].rule_id, DEF_IVAR_WRITE_MISMATCH);
    assert_eq!(d[0].severity, Severity::Warning);
    assert_eq!(
        d[0].message,
        "instance variable `@x' on Foo was previously assigned String; this write assigns Integer"
    );
    // Anchored on the `@x` name token of the OFFENDING (second) write.
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"@x");
    assert_eq!(d[0].start_offset, src.windows(2).enumerate().filter(|(_, w)| *w == b"@x").nth(1).unwrap().0);
}

#[test]
fn ivar_bool_flag_idiom_silent() {
    // false then true — both fold to "bool", so no mismatch.
    let src = b"class Foo\n  def m\n    @on = false\n    @on = true\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_bool_then_string_fires() {
    let src = b"class Foo\n  def m\n    @x = true\n    @x = \"s\"\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].message,
        "instance variable `@x' on Foo was previously assigned bool; this write assigns String"
    );
}

#[test]
fn ivar_op_writes_not_collected() {
    // `@x ||=` / `@x +=` are InstanceVariable{Or,Operator}WriteNodes, never
    // plain InstanceVariableWriteNode ⇒ never collected (probed silent).
    let src = b"class Foo\n  def m\n    @x = \"s\"\n    @x ||= 5\n    @x += 1\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_self_setter_not_collected() {
    // `self.x =` is a `x=` method call, not an ivar write.
    let src = b"class Foo\n  def m\n    self.x = \"s\"\n    self.x = 5\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_write_inside_block_with_literal_fires() {
    // A block is not a barrier; a literal write inside it is collected.
    let src = b"class Foo\n  def m\n    @x = \"s\"\n    [1].each do |i|\n      @x = 5\n    end\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].message,
        "instance variable `@x' on Foo was previously assigned String; this write assigns Integer"
    );
}

#[test]
fn ivar_module_instance_method_fires() {
    let src = b"module Foo\n  def m\n    @x = \"s\"\n    @x = 5\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@x' on Foo was previously assigned String; this write assigns Integer");
}

#[test]
fn ivar_same_file_reopen_merges_group() {
    let src = b"class Foo\n  def a\n    @x = \"s\"\n  end\nend\nclass Foo\n  def b\n    @x = 5\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@x' on Foo was previously assigned String; this write assigns Integer");
}

#[test]
fn ivar_nested_class_qualified_name() {
    let src = b"module A\n  class B\n    def m\n      @x = \"s\"\n      @x = 5\n    end\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@x' on A::B was previously assigned String; this write assigns Integer");
}

#[test]
fn ivar_nested_def_is_barrier() {
    let src = b"class Foo\n  def m\n    @x = \"s\"\n    def inner\n      @x = 5\n    end\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_singleton_def_skipped() {
    let src = b"class Foo\n  def self.m\n    @x = \"s\"\n    @x = 5\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_top_level_def_skipped() {
    // A def outside any class ⇒ qualified prefix empty ⇒ never collected.
    let src = b"def m\n  @x = \"s\"\n  @x = 5\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_leading_nil_then_single_typed_silent() {
    let src = b"class Foo\n  def m\n    @x = nil\n    @x = \"s\"\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_leading_nil_fires_on_third_conflicting() {
    let src = b"class Foo\n  def m\n    @x = nil\n    @x = \"s\"\n    @x = 5\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@x' on Foo was previously assigned String; this write assigns Integer");
}

#[test]
fn ivar_clear_to_nil_silent() {
    let src = b"class Foo\n  def m\n    @x = \"s\"\n    @x = nil\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_none_canonical_kills_whole_group() {
    // First non-nil write reads an untyped param ⇒ canonical unresolvable ⇒
    // the WHOLE group is silent even though a later String vs Integer differs.
    let src = b"class Foo\n  def m(arg)\n    @x = arg\n    @x = \"s\"\n    @x = 5\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_same_name_different_classes_no_fire() {
    let src = b"class A\n  def m\n    @x = \"s\"\n  end\nend\nclass B\n  def m\n    @x = 5\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_rescue_single_class_bound_var_fires() {
    // Increment (a): `rescue StandardError => e` binds e to StandardError.
    let src = b"class Foo\n  def m\n    @e = \"s\"\n  rescue StandardError => error\n    @e = error\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@e' on Foo was previously assigned String; this write assigns StandardError");
}

#[test]
fn ivar_rescue_bare_binds_standard_error() {
    let src = b"class Foo\n  def m\n    @e = \"s\"\n  rescue => error\n    @e = error\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@e' on Foo was previously assigned String; this write assigns StandardError");
}

#[test]
fn ivar_rescue_multi_class_silent() {
    // Multi-class ⇒ union ⇒ not bound ⇒ the bound-var write is unresolvable.
    let src = b"class Foo\n  def m\n    @e = \"s\"\n  rescue TypeError, ArgumentError => error\n    @e = error\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

#[test]
fn ivar_rescue_project_exception_fires() {
    // Increment (a) resolves a discovered project exception class.
    let src = b"class MyError < StandardError\nend\nclass Foo\n  def m\n    @e = \"s\"\n  rescue MyError => error\n    @e = error\n  end\nend\n";
    let d = ivar_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@e' on Foo was previously assigned String; this write assigns MyError");
}

#[test]
fn ivar_rescue_unknown_exception_silent() {
    let src = b"class Foo\n  def m\n    @e = \"s\"\n  rescue Nonexistent::Whatever => error\n    @e = error\n  end\nend\n";
    assert!(ivar_diags(src).is_empty());
}

/// Increment (b): a Kernel conversion types the first ivar write, so the
/// second write's class mismatch is witnessed — but ONLY when the argument
/// discriminates. Upstream #521 (`3d5dddbb`, ported at the
/// `v0.3.4 → v0.3.8` re-pin) stops pinning one overload for an UNTYPED
/// argument, and both engines then answer `Dynamic[union]`, on which no
/// negative rule fires. Fixture 60 line 59 (`Float(kwargs[:upload_duration])`
/// with the `rescue`-arm `= 0`) was one of the four re-pin false positives.
#[test]
fn ivar_kernel_conversion_of_untyped_argument_is_silent() {
    // A bare parameter: reference-SILENT at `ffb456b0` (both rows measured).
    let float_src = b"class Foo\n  def m(k)\n    @d = Float(k)\n  rescue ArgumentError, TypeError\n    @d = 0\n  end\nend\n";
    assert!(ivar_diags(float_src).is_empty(), "{:?}", ivar_diags(float_src));
    let int_src = b"class Foo\n  def m(a)\n    @n = Integer(a)\n    @n = \"x\"\n  end\nend\n";
    assert!(ivar_diags(int_src).is_empty(), "{:?}", ivar_diags(int_src));
}

/// …and the must-still-fire half of the same pair: a conversion whose
/// argument the reference can discriminate keeps its pinned return, so the
/// mismatch still fires. Both rows measured FIRING at `ffb456b0`.
#[test]
fn ivar_kernel_conversion_of_typed_argument_still_fires() {
    // A literal argument …
    let lit = b"class Foo\n  def m\n    @n = Integer(\"12\")\n    @n = \"x\"\n  end\nend\n";
    let d = ivar_diags(lit);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@n' on Foo was previously assigned Integer; this write assigns String");
    // … and a parameter REBOUND to one, which the reference types and this
    // port's allow-list therefore refuses to declare untyped.
    let rebound = b"class Foo\n  def m(a)\n    a = \"12\"\n    @n = Integer(a)\n    @n = \"x\"\n  end\nend\n";
    let d = ivar_diags(rebound);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "instance variable `@n' on Foo was previously assigned Integer; this write assigns String");
}

// --- call.argument-type-mismatch (ADR-64) --------------------------------
//
// The probe matrix, run against the LIVE reference oracle and pinned here.
// Every FIRE row asserts the (rule, anchor-span) parity the harness keys on;
// every SILENT row is a zero-FP guard the reference also stays silent on.

fn atm_diags(src: &[u8]) -> Vec<Diagnostic> {
    run(src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .collect()
}

#[test]
fn atm_nil_channel_single_overload_fires() {
    // `"a" + nil` — String#+ param `string` rejects nil (alias-aware nil
    // channel). Anchors on the `nil` argument node.
    let src = b"\"a\" + nil\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Severity::Error);
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"nil");
    assert_eq!(d[0].receiver_type.as_deref(), Some("String"));
    assert_eq!(d[0].method_name.as_deref(), Some("+"));
    // Byte-parity with the oracle: single-overload names the parameter.
    assert_eq!(
        d[0].message,
        "argument type mismatch at parameter `other_string' of `+' on String: expected string, got nil"
    );
}

#[test]
fn atm_nil_channel_multi_overload_fires() {
    // `5 + nil` — Integer#+ has several numeric overloads, none admits nil.
    let src = b"5 + nil\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"nil");
    assert_eq!(d[0].receiver_type.as_deref(), Some("Integer"));
    // Byte-parity with the oracle: multi-overload, NO parameter prefix; the
    // label joins per-overload written types first-seen (the bigdecimal
    // overloading reopen prepends BigDecimal onto core's four).
    assert_eq!(
        d[0].message,
        "argument type mismatch at `+' on Integer: expected BigDecimal | Integer | Float | Rational | Complex, got nil"
    );
}

#[test]
fn atm_nonnil_channel_multi_overload_fires_on_wrong_class() {
    // `[1, 2, 3].fetch("x")` — Array#fetch index params reject a concrete
    // String on every overload (non-coerce method). Since rbs 4.1 the block
    // overload spells its index as a BOUNDED type parameter (`[I < _ToInt,
    // T] (I index)`), so the label carries the bound alongside the plain
    // `int` of the other two — byte-parity with the oracle.
    let src = b"[1, 2, 3].fetch(\"x\")\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"\"x\"");
    assert_eq!(d[0].receiver_type.as_deref(), Some("Array"));
    assert_eq!(
        d[0].message,
        "argument type mismatch at `fetch' on Array: expected int | _ToInt, got \"x\""
    );
}

#[test]
fn atm_nil_channel_int_alias_param_fires() {
    // `"abc".center(nil)` — the width param is the `int` alias; the nil
    // channel sees through the alias (NilClass has no `to_int`).
    let src = b"\"abc\".center(nil)\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"nil");
    assert_eq!(
        d[0].message,
        "argument type mismatch at parameter `width' of `center' on String: expected int, got nil"
    );
}

/// Issue #304 headline row, pinned byte-for-byte against the oracle: a generic
/// class-instance param renders its type ARGUMENTS (`Range[::int]`), not the
/// collapsed head. `Integer#[]` is multi-overload (`(int)`, `(int, int)`,
/// `(Range[int])`), so the written-form label joins `int | Range[::int]`.
#[test]
fn atm_generic_range_param_renders_type_args() {
    let src = b"5[\"x\"]\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"\"x\"");
    assert_eq!(d[0].receiver_type.as_deref(), Some("Integer"));
    assert_eq!(
        d[0].message,
        "argument type mismatch at `[]' on Integer: expected int | Range[::int], got \"x\""
    );
}

/// The nil channel renders the same written-form label — `Range[::int]`, the
/// resolved `to_s` minus the outer `::` (`overload_param_expected_label`).
#[test]
fn atm_nil_channel_generic_range_param_renders_type_args() {
    let src = b"5[nil]\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].message,
        "argument type mismatch at `[]' on Integer: expected int | Range[::int], got nil"
    );
}

/// The `range[int]` ALIAS param (`Array#[]`'s slicing overload) renders as
/// written — `range[::int]`, lowercase — while a CLASS param would print
/// `Range[::int]`. Same issue-#304 machinery, different leaf kind.
#[test]
fn atm_generic_alias_param_renders_type_args() {
    let src = b"a = [1, 2, 3]\na[\"x\"]\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].message,
        "argument type mismatch at `[]' on Array: expected int | range[::int], got \"x\""
    );
}

/// A bounded method type parameter (`[I < _ToInt]`) substitutes ONLY in the
/// multi-overload channel (reference `resolve_param_bounds`); in a
/// single-overload signature the raw variable stays gradual and declines —
/// oracle-silent on `Dir#pos=` (`(I pos)` under `[I < _ToInt]`).
#[test]
fn atm_bounded_var_single_overload_stays_silent() {
    assert!(atm_diags(b"d = Dir.new(\".\")\nd.pos = nil\n").is_empty());
}

#[test]
fn atm_fires_alongside_wrong_arity_at_one_site() {
    // `"abc".center(nil, "x", "y")` — the reference emits BOTH wrong-arity
    // (too many args) AND argument-type-mismatch (first arg nil vs `int`).
    let src = b"\"abc\".center(nil, \"x\", \"y\")\n";
    let all = run(src);
    assert!(
        all.iter().any(|d| d.rule_id == CALL_WRONG_ARITY),
        "expected wrong-arity: {all:?}"
    );
    let atm: Vec<_> = all
        .iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .collect();
    assert_eq!(atm.len(), 1, "expected one ATM: {all:?}");
    assert_eq!(&src[atm[0].start_offset..atm[0].end_offset], b"nil");
}

#[test]
fn atm_hash_literal_miss_folds_to_nil_and_fires() {
    // `h["z"]` on a Hash literal folds to `nil`, so it takes the nil channel.
    let src = b"h = { \"a\" => 1 }\n\"p\".center(h[\"z\"])\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].receiver_type.as_deref(), Some("String"));
}

// --- SILENT rows (zero-FP guards) ----------------------------------------

#[test]
fn atm_silent_universal_equality() {
    // `== != eql? equal? <=>` accept any argument by contract.
    assert!(atm_diags(b"x = \"a\"\nx == nil\n").is_empty());
    assert!(atm_diags(b"x = \"a\"\nx.eql?(nil)\n").is_empty());
    assert!(atm_diags(b"x = \"a\"\nx <=> nil\n").is_empty());
}

#[test]
fn atm_silent_coerce_dispatch_operator() {
    // `5 + "s"` — a coerce-dispatch operator on a multi-overload method;
    // any user type may define `coerce`, so the non-nil channel excludes it.
    assert!(atm_diags(b"5 + \"s\"\n").is_empty());
}

#[test]
fn atm_silent_faithful_gate_on_interface_alias_param() {
    // `"abc".center("s")` — the `int` alias param degrades to gradual, so a
    // concrete non-nil argument the alias would reject stays silent (the
    // single-overload non-nil channel requires a FAITHFUL param).
    assert!(atm_diags(b"\"abc\".center(\"s\")\n").is_empty());
    // `"a" + 5` — String#+ param `string` (interface-alias) ⇒ silent.
    assert!(atm_diags(b"\"a\" + 5\n").is_empty());
}

/// rigor-rs#812: a single-overload `type` alias is no longer gradual when its
/// expansion carries static evidence. The reference's translator expands the
/// alias before acceptance, so `type mystring = String` rejects an Integer;
/// the core `string` alias stays silent because its `_ToStr` interface arm is
/// gradual in the SINGLE-overload channel.
#[test]
fn atm_single_overload_static_type_alias_fires() {
    let sig = "type mystring = String\n\nclass Plain\n  def take: (mystring x) -> void\nend\n";
    let diags = run_with_project_sig("atm-static-alias", sig, b"Plain.new.take(1)\n");
    let atm: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .collect();
    assert_eq!(atm.len(), 1, "expected one ATM, got {diags:?}");
    assert_eq!(
        atm[0].message,
        "argument type mismatch at parameter `x' of `take' on Plain: expected String, got 1"
    );
    assert!(run_with_project_sig("atm-static-alias-ok", sig, b"Plain.new.take(\"x\")\n")
        .iter()
        .all(|d| d.rule_id != CALL_ARGUMENT_TYPE_MISMATCH));
}

/// rigor-rs#812: the class object is itself an instance of `Class` (a module
/// object of `Module`), so the singleton ATM surface includes the base
/// instance methods. `Module#method_defined?` is multi-overload at the pin,
/// and its `interned` / `Symbol | string` params reject an Integer.
#[test]
fn atm_singleton_base_surface_method_defined_fires() {
    let src = b"String.method_defined?(1)\n";
    let d = atm_diags(src);
    assert_eq!(d.len(), 1, "expected one ATM, got {d:?}");
    assert_eq!(&src[d[0].start_offset..d[0].end_offset], b"1");
    assert_eq!(d[0].receiver_type.as_deref(), Some("String"));
    assert_eq!(
        d[0].message,
        "argument type mismatch at `method_defined?' on String: expected Symbol | ::string | interned, got 1"
    );
    assert!(atm_diags(b"String.method_defined?(:x)\n").is_empty());
}

/// The same base-surface row through the QUALIFIED singleton-overload lookup:
/// a namespaced project-sig class object is still a `Class` instance.
#[test]
fn atm_project_sig_qualified_singleton_base_surface_method_defined_fires() {
    let sig = "module App\n  class Svc\n  end\nend\n";
    let diags = run_with_project_sig(
        "atm-qualified-method-defined",
        sig,
        b"App::Svc.method_defined?(1)\n",
    );
    let atm: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .collect();
    assert_eq!(atm.len(), 1, "expected one ATM, got {diags:?}");
    assert_eq!(atm[0].receiver_type.as_deref(), Some("App::Svc"));
    assert_eq!(
        atm[0].message,
        "argument type mismatch at `method_defined?' on App::Svc: expected Symbol | ::string | interned, got 1"
    );
}

/// A module object is an instance of `Module`, not `Class`; the fallback must
/// read the module object's own base chain rather than blindly using `Class`.
#[test]
fn atm_module_object_base_surface_method_defined_fires() {
    let d = atm_diags(b"Math.method_defined?(1)\n");
    assert_eq!(d.len(), 1, "expected one ATM, got {d:?}");
    assert_eq!(d[0].receiver_type.as_deref(), Some("Math"));
    assert!(atm_diags(b"Math.method_defined?(:x)\n").is_empty());
}

/// rigor-rs#812: Range endpoint covariance and generic container element
/// covariance in the single-overload channel. A `Range[Integer]` parameter
/// (directly or through a generic alias) refutes a `Constant<Range>` whose
/// endpoints are Float; an `Array[Integer]` parameter refutes an array literal
/// carrying a String element. Correct endpoints/elements stay silent.
#[test]
fn atm_range_endpoint_and_generic_element_covariance() {
    let sig = "\
type myrange[T] = Range[T]
type myarr[T] = Array[T]
type pair_arr[T] = Array[T]
class Rng
  def take_alias_generic: (myrange[Integer] x) -> void
  def take_range_integer: (Range[Integer] x) -> void
  def take_range_numeric: (Range[Numeric] x) -> void
  def take_myarr: (myarr[Integer] x) -> void
  def take_pair_arr: (pair_arr[Integer] x) -> void
  def take_opt_in_array: (Array[String?] x) -> void
end
module Ret
  def self.range_int: () -> Range[Integer]
end
";
    let fire = atm_messages_with_sig(
        "812-range-elements",
        sig,
        b"Rng.new.take_alias_generic(1.0..2.0)\nRng.new.take_range_integer(1.0..2.0)\nRng.new.take_myarr([\"x\"])\nRng.new.take_pair_arr([\"x\"])\nRng.new.take_opt_in_array([1])\n",
    );
    assert_eq!(
        fire,
        vec![
            "argument type mismatch at parameter `x' of `take_alias_generic' on Rng: expected Range[Integer], got 1.0..2.0".to_string(),
            "argument type mismatch at parameter `x' of `take_range_integer' on Rng: expected Range[Integer], got 1.0..2.0".to_string(),
            "argument type mismatch at parameter `x' of `take_myarr' on Rng: expected Array[Integer], got [\"x\"]".to_string(),
            "argument type mismatch at parameter `x' of `take_pair_arr' on Rng: expected Array[Integer], got [\"x\"]".to_string(),
            "argument type mismatch at parameter `x' of `take_opt_in_array' on Rng: expected Array[String?], got [1]".to_string(),
        ]
    );
    assert!(atm_messages_with_sig(
        "812-range-elements-ok",
        sig,
        b"Rng.new.take_range_numeric(1.0..2.0)\nRng.new.take_range_integer(1..2)\nRng.new.take_range_numeric(Ret.range_int)\nRng.new.take_range_integer(Ret.range_int)\nRng.new.take_myarr([1])\n",
    )
    .is_empty());
}

/// rigor-rs#812: the structural parameter heads — `tuple`, `record`, `proc`,
/// `singleton(C)` and `bool`, directly and through a `type` alias — now decide
/// in the single-overload non-nil channel. Each wrong scalar/structural
/// argument fires with the reference's translated `describe(:short)` label;
/// correct arguments stay silent.
#[test]
fn atm_structural_heads_fire_directly_and_through_aliases() {
    let sig = "\
type s = singleton(String)
type pair_t = [String, Integer]
type rec = { a: Integer }
type proc_t = ^(Integer) -> void
type bool_alias = bool
class S
  def take_singleton_alias: (s x) -> void
  def take_singleton: (singleton(String) x) -> void
  def take_tuple_alias: (pair_t x) -> void
  def take_tuple: ([String, Integer] x) -> void
  def take_record_alias: (rec x) -> void
  def take_record: ({ a: Integer } x) -> void
  def take_proc_alias: (proc_t x) -> void
  def take_proc: (^(Integer) -> void x) -> void
  def take_bool_alias: (bool_alias x) -> void
  def take_bool: (bool x) -> void
end
";
    let fire = atm_messages_with_sig(
        "812-structural",
        sig,
        b"S.new.take_singleton_alias(1)\nS.new.take_singleton(1)\nS.new.take_tuple_alias(1)\nS.new.take_tuple([1, \"x\"])\nS.new.take_record_alias(1)\nS.new.take_record({ a: \"x\" })\nS.new.take_proc_alias(1)\nS.new.take_proc(1)\nS.new.take_bool_alias(1)\nS.new.take_bool(1)\n",
    );
    assert_eq!(
        fire,
        vec![
            "argument type mismatch at parameter `x' of `take_singleton_alias' on S: expected singleton(String), got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_singleton' on S: expected singleton(String), got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_tuple_alias' on S: expected [String, Integer], got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_tuple' on S: expected [String, Integer], got [1, \"x\"]".to_string(),
            "argument type mismatch at parameter `x' of `take_record_alias' on S: expected { a: Integer }, got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_record' on S: expected { a: Integer }, got { a: \"x\" }".to_string(),
            "argument type mismatch at parameter `x' of `take_proc_alias' on S: expected Proc, got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_proc' on S: expected Proc, got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_bool_alias' on S: expected bool, got 1".to_string(),
            "argument type mismatch at parameter `x' of `take_bool' on S: expected bool, got 1".to_string(),
        ]
    );
    assert!(atm_messages_with_sig(
        "812-structural-ok",
        sig,
        b"S.new.take_singleton(String)\nS.new.take_tuple([\"x\", 1])\nS.new.take_record({ a: 1 })\nS.new.take_proc(->(x) { x })\nS.new.take_bool(true)\n",
    )
    .is_empty());
}

/// rigor-rs#812 round-1 review: an RBS `-> Module` / `-> ::Module` return now
/// materializes as `Nominal[Module]` (`Module` registered in `CORE_CLASSES`),
/// so the `rejects_beyond_class_objects?` guard withholds it against a
/// `singleton(X)` param just as the reference does. `-> Class` / `-> ::Class`
/// are silent too, while a literal `Class`/`Module` class object still fires
/// `got singleton(Class/Module)`. The same registration fixes the `got Module`
/// label and closes the `take_alias`/`take_proc`/`take_myarr`/
/// `take_range_integer` coverage rows on `T3.mod`.
#[test]
fn atm_rbs_returned_module_singleton_guard_and_got_label() {
    let sig = "\
type mystring = String
type myarr[T] = Array[T]
type myrange[T] = Range[T]
module T3
  def self.mod: () -> Module
  def self.mod_root: () -> ::Module
  def self.klass: () -> Class
  def self.klass_root: () -> ::Class
end
class S
  def take_singleton: (singleton(String) x) -> void
  def take_bool: (bool x) -> void
  def take_tuple: ([String, Integer] x) -> void
  def take_alias: (mystring x) -> void
  def take_proc: (^(Integer) -> void x) -> void
  def take_myarr: (myarr[Integer] x) -> void
  def take_range_integer: (myrange[Integer] x) -> void
end
";
    assert!(atm_messages_with_sig(
        "812-module-singleton-silent",
        sig,
        b"S.new.take_singleton(T3.mod)\nS.new.take_singleton(T3.mod_root)\nS.new.take_singleton(T3.klass)\nS.new.take_singleton(T3.klass_root)\n",
    )
    .is_empty());
    let fire = atm_messages_with_sig(
        "812-module-got-label",
        sig,
        b"S.new.take_bool(T3.mod)\nS.new.take_tuple(T3.mod)\nS.new.take_alias(T3.mod)\nS.new.take_proc(T3.mod)\nS.new.take_myarr(T3.mod)\nS.new.take_range_integer(T3.mod)\n",
    );
    assert_eq!(
        fire,
        vec![
            "argument type mismatch at parameter `x' of `take_bool' on S: expected bool, got Module".to_string(),
            "argument type mismatch at parameter `x' of `take_tuple' on S: expected [String, Integer], got Module".to_string(),
            "argument type mismatch at parameter `x' of `take_alias' on S: expected String, got Module".to_string(),
            "argument type mismatch at parameter `x' of `take_proc' on S: expected Proc, got Module".to_string(),
            "argument type mismatch at parameter `x' of `take_myarr' on S: expected Array[Integer], got Module".to_string(),
            "argument type mismatch at parameter `x' of `take_range_integer' on S: expected Range[Integer], got Module".to_string(),
        ]
    );
    let class_objects = atm_messages_with_sig(
        "812-class-object-literals",
        sig,
        b"S.new.take_singleton(Class)\nS.new.take_singleton(Module)\n",
    );
    assert_eq!(
        class_objects,
        vec![
            "argument type mismatch at parameter `x' of `take_singleton' on S: expected singleton(String), got singleton(Class)".to_string(),
            "argument type mismatch at parameter `x' of `take_singleton' on S: expected singleton(String), got singleton(Module)".to_string(),
        ]
    );
}

#[test]
fn atm_silent_non_plain_positional_args() {
    // A splat / bare-keyword argument makes the call non-plain-positional;
    // the whole call is skipped (any non-plain arg, not just the first).
    assert!(atm_diags(b"def f(a)\n  \"abc\".center(*a)\nend\n").is_empty());
    assert!(atm_diags(b"def f(a)\n  \"abc\".center(nil, *a)\nend\n").is_empty());
}

#[test]
fn atm_silent_dynamic_argument() {
    // A method-parameter argument types Dynamic; the multi-overload non-nil
    // channel requires a single concrete RBS-known class ⇒ silent.
    assert!(atm_diags(b"def f(x)\n  [1, 2, 3].fetch(x)\nend\n").is_empty());
}

#[test]
fn atm_silent_project_class_argument() {
    // A non-RBS project-class argument: its duck-typed conversion protocol is
    // invisible, so the non-nil channel cannot refute acceptance ⇒ silent.
    assert!(atm_diags(b"class Foo\nend\n[1, 2, 3].fetch(Foo.new)\n").is_empty());
}

#[test]
fn atm_silent_correct_arguments() {
    // Well-typed arguments never fire.
    assert!(atm_diags(b"[1, 2, 3].fetch(0)\n").is_empty());
    assert!(atm_diags(b"\"abc\".center(5)\n").is_empty());
}

// ---------------------------------------------------------------------------
// rigor-rs#136 — later call arguments type from the call's ENTRY scope (the
// port of the reference's `OperandWalk` per-node scope index, upstream
// rigor#1310). Every row below is oracle-measured on the pinned reference
// (fresh cwd, `--no-cache`).
// ---------------------------------------------------------------------------

/// Headline row: the second argument is typed from the scope it was entered
/// from — which already holds the first argument's `unshift` mutation — so
/// `b` is the widened carrier there and `b.first.upcase` declines. Silent
/// on both engines at the e59b7b89 pin.
#[test]
fn arg_entry_scope_headline_row_is_silent() {
    let src = b"b = [1, 2, 3]\nputs(b.unshift(\"s\"), b.first.upcase)\n";
    let diags = run(src);
    assert!(
        diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "expected silent (reference is silent at e59b7b89), got {diags:?}"
    );
}

/// Swapped control: `b.first` evaluates BEFORE the `unshift` mutation, so it
/// types from the pre-mutation binding and `upcase` on `1` fires — on both
/// engines, at `2:14`.
#[test]
fn arg_entry_scope_swapped_control_fires() {
    let src = b"b = [1, 2, 3]\nputs(b.first.upcase, b.unshift(\"s\"))\n";
    let diags = run(src);
    let d = diags
        .iter()
        .find(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .unwrap_or_else(|| panic!("expected undefined-method, got {diags:?}"));
    assert_eq!(d.message, "undefined method `upcase' for 1");
    assert_eq!(&src[d.start_offset..d.end_offset], b"upcase");
}

/// The same entry-scope replay, nested: the mutator call's own argument is
/// still typed from the scope that ran before it.
#[test]
fn arg_entry_scope_nested_call_arg_fires() {
    let src = b"b = [1, 2, 3]\nb.unshift(b.first.upcase)\n";
    let diags = run(src);
    let d = diags
        .iter()
        .find(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .unwrap_or_else(|| panic!("expected undefined-method, got {diags:?}"));
    assert_eq!(&src[d.start_offset..d.end_offset], b"upcase");
}

/// A straight rebind no longer leaks backwards across statements: the flat
/// env used to type `s.upcase` as `5` — a live false positive the oracle is
/// silent on (the statement-sequence analogue of the argument rule).
#[test]
fn entry_scope_rebind_does_not_reach_back() {
    let diags = run(b"s = \"x\"\ns.upcase\ns = 5\n");
    assert!(diags.is_empty(), "expected silent, got {diags:?}");
}

/// And in the other direction the write still reaches the later operand:
/// `n.even?` typed from the scope the FIRST arg was entered from fires
/// `for "x"` on both engines.
#[test]
fn arg_entry_scope_earlier_arg_keeps_entry_scope() {
    let src = b"n = \"x\"\nputs(n.even?, n = 5)\n";
    let diags = run(src);
    let d = diags
        .iter()
        .find(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .unwrap_or_else(|| panic!("expected undefined-method, got {diags:?}"));
    assert_eq!(d.message, "undefined method `even?' for \"x\"");
}

/// An `if` replays only the TAKEN branch's statements: the else body still
/// reads the pre-branch `b`, so `b.first.upcase` fires (the sibling branch's
/// `unshift` never reached the site's scope).
#[test]
fn arg_entry_scope_if_else_branch_is_exclusive() {
    let src =
        b"b = [1, 2, 3]\nc = true\nif c\n  b.unshift(\"s\")\nelse\n  b.first.upcase\nend\n";
    let diags = run(src);
    let d = diags
        .iter()
        .find(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .unwrap_or_else(|| panic!("expected undefined-method, got {diags:?}"));
    assert_eq!(&src[d.start_offset..d.end_offset], b"upcase");
}

// ---------------------------------------------------------------------------
// rigor-rs#306 — effect spans NOT linked in `flow_children` (a `for` index
// target, a `rescue =>` target, `Range` bounds) rode `path_unconditional`'s
// "inside `id` but inside no linked child" fallback, which answered TRUE and
// minted the unconditional mutator nominal where nothing was proven. Every
// row below is oracle-measured on the pinned reference (fresh cwd,
// `--no-cache`).
// ---------------------------------------------------------------------------

/// Headline row 1: the `[]=` store a `for h[:k]` index performs is per-
/// iteration and the loop may not run — the reference joins the
/// zero-iteration scope into `eval_for`'s continuation, so `h` keeps its
/// join, never the widened nominal the fallback minted.
#[test]
fn for_index_target_store_is_conditional() {
    let src = b"h = {}\nfor h[:k] in [[\"x\"]]; end\nh.frobnicate\n";
    let diags = run(src);
    assert!(
        diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "expected silent (reference is silent at e59b7b89), got {diags:?}"
    );
}

/// The store stays conditional in the other `for` index shapes too — a
/// multi-target slot and a bare splat index (`for *h[:k] in xs`).
#[test]
fn for_index_target_multi_and_splat_are_conditional() {
    for src in [
        &b"h = {}\nfor w, h[:k] in [[1, 2]]; end\nh.frobnicate\n"[..],
        &b"h = {}\nfor *h[:k] in [[1]]; end\nh.frobnicate\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent (reference is silent at e59b7b89), got {diags:?}"
        );
    }
}

/// Headline row 2: `rescue => h[:k]` stores the exception through `[]=` only
/// when the clause fires (`bind_rescue_reference` binds inside the clause's
/// edge), so `h` widens Dynamic — never the unconditional nominal.
#[test]
fn rescue_reference_store_is_conditional() {
    for src in [
        &b"h = {}\nbegin\n  raise StandardError\nrescue => h[:k]\nend\nh.frobnicate\n"[..],
        &b"h = {}\nbegin\n  raise StandardError\nrescue StandardError, RuntimeError => h[:k]\nend\nh.frobnicate\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent (reference is silent at e59b7b89), got {diags:?}"
        );
    }
}

/// Headline row 3: a range evaluates its bounds unconditionally in order
/// (the reference's `OPERAND_CONTAINERS` lists `RangeNode`), so the LEFT
/// bound's `unshift` widens `b` before `b.first` types inside the RIGHT
/// bound — silent on both engines.
#[test]
fn range_left_bound_effect_reaches_right_bound() {
    let src = b"b = [1, 2, 3]\nx = (b.unshift(\"s\"))..b.first.upcase\n";
    let diags = run(src);
    assert!(
        diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "expected silent (reference is silent at e59b7b89), got {diags:?}"
    );
}

/// Ordering control: the RIGHT bound's effect never reaches back — `b.first`
/// in the left bound still types the pre-mutation `Tuple`, so `upcase` on
/// `1` fires on both engines, and the post-statement `b` is the widened
/// carrier the unconditional bound mutation left (`frobnicate` fires too).
#[test]
fn range_right_bound_effect_does_not_reach_back() {
    let src = b"b = [1, 2, 3]\nx = b.first.upcase..(b.unshift(\"s\"))\n";
    let diags = run(src);
    let d = diags
        .iter()
        .find(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .unwrap_or_else(|| panic!("expected undefined-method, got {diags:?}"));
    assert_eq!(&src[d.start_offset..d.end_offset], b"upcase");

    let src = b"b = [1, 2, 3]\nx = b.first.upcase..(b.unshift(\"s\"))\nb.frobnicate\n";
    let diags = run(src);
    let names: Vec<&str> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| &src[d.start_offset..d.end_offset])
        .map(|s| std::str::from_utf8(s).unwrap())
        .collect();
    assert_eq!(names, ["upcase", "frobnicate"], "got {diags:?}");
}

/// Sibling exclusion preserved: a mutation inside a `for` BODY still widens
/// `Dynamic` (the loop may not run), so `b.frobnicate` stays silent — the
/// `Cond` edge, not the unconditional mint.
#[test]
fn loop_body_mutation_stays_conditional() {
    let src = b"b = [1, 2, 3]\nfor x in [1]; b.unshift(\"s\"); end\nb.frobnicate\n";
    let diags = run(src);
    assert!(
        diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
        "expected silent (reference is silent at e59b7b89), got {diags:?}"
    );
}

/// Issue #146 — a `lambda`/`proc`/ordinary-block body sitting in a TYPED
/// (operand) position is never scope-entered on the reference:
/// `propagate`/`closure_scope` fills it with the parent scope and floors the
/// closure's own locals to `Dynamic[top]`, so `Float(q)` declines. The same
/// body at statement level IS entered and fires.
#[test]
fn issue_146_closure_in_operand_position_is_silent() {
    // The issue's row 1, verbatim.
    assert!(run(b"NL3 = { a: lambda { |q| q = 1; Float(q).w_nl3 } }\n").is_empty());
    // Array / call-argument `lambda` bodies: both engines fire `for 1.0`
    // (oracle-probed). Hash-literal `->` stays reference-silent.
    let diags = run(b"x = [lambda { |q| q = 1; Float(q).wA }]\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    let diags = run(b"puts(lambda { |q| q = 1; Float(q).wB })\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert!(run(b"h = { a: ->(q) { q = 1; Float(q).wC } }\n").is_empty());
    // S12 enters `each` in value position too; both engines fire `for 1.0`.
    let diags = run(b"h = { a: [1].each { |n| Float(n).wD } }\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    let diags = run(b"h = { a: [1].each { |n| n = 2; Float(n).wE } }\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    let diags = run(
        b"h = { a: [1].each { |n| n = 2; Float(n).wF } }\nb = { c: [1].each { |n| Float(n).wG } }\n",
    );
    assert_eq!(diags.len(), 2, "each sibling body fires, got {diags:?}");
    // CONTROLS — the entered spellings keep firing (the reference answers
    // `for 1.0`; the port's `for Float` carrier is the recorded gap, not an
    // FP), and a captured OUTER local keeps its enclosing binding inside an
    // operand closure (`x` is not a block local there).
    let diags = run(b"lambda { |q| q = 1; Float(q).wK }\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    let diags = run(b"[1].each { |n| Float(n).wH }\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    let diags = run(b"x = 0\nh = { a: lambda { x = 1; Float(x).wX } }\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
}

/// Issue #146 — a `Constant`-receiver call whose argument reaches more than
/// one distinct precise value is folded member-wise on the reference
/// (`"abc"[v]` -> `"b" | "c"`), a union no negative rule fires on — never
/// the flat `method_return` class tier 3 minted.
#[test]
fn issue_146_multi_value_argument_stays_silent() {
    // The issue's row 2, verbatim.
    assert!(run(b"def g(c)\n  v = 1\n  v = 2 if c\n  \"abc\"[v].w_lit\nend\n").is_empty());
    // The same shape at top level, on another value-pinned receiver, and
    // with the join inlined into the argument.
    assert!(run(b"v = 1\nv = 2 if $c\n\"abc\"[v].wA\n").is_empty());
    assert!(run(b"def g(c)\n  v = 1\n  v = 2 if c\n  1.fdiv(v).wB\nend\n").is_empty());
    assert!(run(b"def g(c)\n  \"abc\"[c ? 1 : 2].wC\nend\n").is_empty());
    // CONTROLS — a literal argument still folds (`for "b"`). A single
    // reaching value no longer answers the nominal: #178 declines every
    // nilable String lookup the stale-env gate stands down on, so
    // `"abc"[v]` is silent where the reference folds `v` to `for "b"` —
    // a recorded coverage loss, never an FP.
    let diags = run(b"\"abc\"[1].wK\n");
    assert_eq!(diags.len(), 1, "expected one undefined-method, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `wK' for \"b\"");
    let diags = run(b"def g\n  v = 1\n  \"abc\"[v].wL\nend\n");
    assert_eq!(diags.len(), 1, "S12 serves the def-body local, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `wL' for \"b\"");
}

/// rigor-rs#309, adversarial review — a union of DISTINCT literal
/// collection carriers stays a union after a store mutator. The
/// reference's `widen_union` widens each arm memberwise (`widen_tuple`
/// mints `Array[element_type]`; `widen_hash_shape` mints key/value args)
/// and `Combinator.union` dedups only structurally identical arms, so
/// `Tuple[1] | Tuple[2]` under `push(3)` is `Array[1 | top] |
/// Array[2 | top]` — a union receiver no negative rule fires on. The
/// port's flow-env widening minted a bare `Nominal[Array]` per literal
/// arm, collapsed the union, and fired `frobnicate` where the oracle is
/// silent: a new FP family introduced by the first union-normalization
/// fix.
#[test]
fn issue_309_union_literal_arms_stay_distinct_end_to_end() {
    for src in [
        // The reviewer's bisected row: two distinct literal Tuple arms.
        b"def f(c)\n  a = c ? [1] : [2]\n  a.push(3)\n  a.frobnicate_zzz\nend\n" as &[u8],
        // The same union via the rescue join — a rebind on the protected
        // path unions with the entry literal.
        b"def f\n  b = [1]\n  begin\n    b = [2]\n  rescue\n    nil\n  end\n  b.push(3)\n  b.frobnicate_zzz\nend\n",
        // … and via a plain `if`-modifier rebind.
        b"def f(c)\n  a = [1]\n  a = [2] if c\n  a.push(3)\n  a.frobnicate_zzz\nend\n",
        // Empty against non-empty, longer literals, string members.
        b"def f(c)\n  a = c ? [1] : []\n  a.push(3)\n  a.frobnicate_zzz\nend\n",
        b"def f(c)\n  a = c ? [1, 2] : [3, 4]\n  a << 5\n  a.frobnicate_zzz\nend\n",
        b"def f(c)\n  a = c ? [\"s\"] : [\"t\"]\n  a << \"u\"\n  a.frobnicate_zzz\nend\n",
        // The Hash twin: distinct HashShape arms under `[]=`.
        b"def f(c)\n  h = c ? {a: \"s\"} : {b: 1}\n  h[:k] = 9\n  h.frobnicate_zzz\nend\n",
        // The gitlab changes_access_logger shape — the conditional `[]=`
        // edge's grown member evidence must survive `compact!` or the
        // `Hash#stringify_keys!` FP family returns.
        b"def f(error)\n  h = {a: 1, p: @x}\n  h[:e] = error if error\n  h.compact!\n  h.frobnicate_zzz\nend\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent (reference is silent at e59b7b89), got {diags:?} for {:?}",
            String::from_utf8_lossy(src),
        );
    }
    // The toplevel spellings of the two bisected rows — the flow-env
    // replay path that minted the collapsed carrier.
    for src in [
        b"a = $c ? [1] : [2]\na.push(3)\na.frobnicate_zzz\n" as &[u8],
        b"h = $c ? {a: \"s\"} : {b: 1}\nh[:k] = 9\nh.frobnicate_zzz\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent, got {diags:?} for {:?}",
            String::from_utf8_lossy(src),
        );
    }
}

/// The dedup is structural, not positional: arms that widen to the SAME
/// carrier still collapse and fire — identical literal seeds, and the
/// rescue join that unions a `Tuple`-grown `Nominal[Array]` arm with the
/// entry `Nominal` arm (`coll_union_literal_arms_converge_fires`'s
/// end-to-end twin).
#[test]
fn issue_309_union_converging_arms_still_fire_end_to_end() {
    let diags = run(b"def f(c)\n  a = c ? [1] : [1]\n  a.push(3)\n  a.frobnicate_zzz\nend\n");
    assert_eq!(
        diags.iter().filter(|d| d.rule_id == CALL_UNDEFINED_METHOD).count(),
        1,
        "expected the converged carrier to fire, got {diags:?}"
    );
    // The rescue-grown carrier row is a v0.5.1 retraction: the raise edge
    // floors `b` to `Dynamic[top]` so the call is silent (the v0.4.9 pin
    // reported `Array[1 | 2 | 3 | Dynamic[top] | Integer]`).
    let diags = run(
        b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(5)\n  rescue\n    nil\n  end\n  b.push(6)\n  b.frobnicate_zzz\nend\n",
    );
    assert_eq!(
        diags.iter().filter(|d| d.rule_id == CALL_UNDEFINED_METHOD).count(),
        0,
        "expected the rescue-floored carrier to be silent at v0.5.1, got {diags:?}"
    );
}

/// rigor-rs#1485 — `%a{implicitly-returns-nil}` predicates (`ARGV[0]`, an
/// optimistic `Array#[]` answer) must not elide a ternary arm: the reference's
/// `branch_certainty` vetoes `optimistic_carrier?`, keeping `[1] | [2]`,
/// `[1] | nil`, `"a" | singleton(String)` and `{a: 1} | {b: 2}` as unions.
/// All four shapes are oracle-measured silent at the pin, as is the mixed
/// carrier whose method one arm answers (`bytesize` on `"ab"`).
#[test]
fn issue_1485_optimistic_predicate_union_receivers_stay_silent() {
    for src in [
        &b"y = ARGV[0] ? [1] : [2]; y.nope\n"[..],
        b"y = ARGV[0] ? [1] : nil; y.frob!\n",
        b"y = ARGV[0] ? \"a\" : String; y.frob!\n",
        b"y = ARGV[0] ? {a: 1} : {b: 2}; y.nope\n",
        // The optimistic mark follows the local into a later predicate.
        b"c = ARGV[0]; y = c ? [1] : [2]; y.nope\n",
        // Mixed carrier where one arm answers the method.
        b"y = ARGV[0] ? [1] : \"ab\"; y.bytesize\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent, got {diags:?} for {:?}",
            String::from_utf8_lossy(src)
        );
    }
    // Must-still-fire control: absent on both arm classes.
    let diags = run(b"y = ARGV[0] ? [1] : \"ab\"; y.zark\n");
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `zark' for \"ab\" | [1]");
}

/// rigor-rs#341 — a local write inside a `when` clause's CONDITIONS or an
/// `in` clause's pattern/guard never binds: the reference shape-reads
/// those extents (`Narrowing.case_when_scopes`,
/// `apply_in_pattern_bindings`) and sub-evals only the clause body
/// (`StatementEvaluator#eval_when_or_in` walks `node.statements` alone),
/// so `case v; when (q = 1; Integer) then Float(q).w; end` is silent on
/// the oracle while `local_reach`'s lexical span scan collected the
/// write and minted `Float` — the `edge_evaluates` `when`-exclusion's
/// (rigor-rs#334) sibling hole. Every row below is oracle-measured
/// SILENT for `call.undefined-method` at e59b7b89.
#[test]
fn issue_341_case_clause_writes_stay_silent_end_to_end() {
    for src in [
        // The issue row — a multi-statement condition.
        b"def f(v)\n  case v\n  when (q = 1; Integer) then\n    Float(q).w\n  end\nend\n" as &[u8],
        // The bare-write condition.
        b"def f(v)\n  case v\n  when q = 1 then\n    Float(q).w\n  end\nend\n",
        // `&&` / `||` condition shapes.
        b"def f(v)\n  case v\n  when Integer && (q = 1) then\n    Float(q).w\n  end\nend\n",
        b"def f(v)\n  case v\n  when (q = 1) || Integer then\n    Float(q).w\n  end\nend\n",
        // One condition of several.
        b"def f(v)\n  case v\n  when Integer, (q = 1; String) then\n    Float(q).w\n  end\nend\n",
        // With an `else`: the write reaches neither body.
        b"def f(v)\n  case v\n  when (q = 1; Integer) then\n    Float(q).w\n  else\n    Float(q).w\n  end\nend\n",
        // Nor the post-`case` read.
        b"def f(v)\n  case v\n  when (q = 1; Integer) then\n    1\n  end\n  Float(q).w\nend\n",
        // A nested `case`'s own `when` conditions are just as inert.
        b"def f(v)\n  case v\n  when (case 1\n        when (q = 1; Integer) then 0\n        else 1\n        end; Integer) then\n    Float(q).w\n  end\nend\n",
        // `in` patterns and `if`/`unless` guards ride the same
        // never-evaluated extent (Prism folds the guard into the
        // pattern's `IfNode`).
        b"def f(v)\n  case v\n  in ^(q = 1) then\n    Float(q).w\n  end\nend\n",
        b"def f(v)\n  case v\n  in Integer if (q = 1; true) then\n    Float(q).w\n  end\nend\n",
        b"def f(v)\n  case v\n  in Integer unless (q = 1; false) then\n    Float(q).w\n  end\nend\n",
        // The read can sit inside the shape-only extent too — `q`'s
        // write must not pin it there either.
        b"def f(v)\n  case v\n  when (q = 1; q.is_a?(Integer)) then\n    1\n  end\nend\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent (reference is silent at e59b7b89), got {diags:?} for {:?}",
            String::from_utf8_lossy(src),
        );
    }
}

/// The exclusion is the clause's CONDITION/PATTERN extent, not the
/// `case`: a write before it, inside a branch body, or joining after it
/// still binds and still witnesses.
#[test]
fn issue_341_real_writes_still_witness_end_to_end() {
    for src in [
        // A pre-`case` write.
        b"def f(v)\n  q = 1\n  case v\n  when Integer then\n    Float(q).w\n  end\nend\n" as &[u8],
        // A `when`-BODY write reaches the body's own read…
        b"def f(v)\n  case v\n  when Integer then\n    q = 1\n    Float(q).w\n  end\nend\n",
        // …and the post-`case` read.
        b"def f(v)\n  case v\n  when Integer then\n    q = 1\n  end\n  Float(q).w\nend\n",
        // A real body write still lands beside an excluded condition
        // write for the post-`case` read.
        b"def f(v)\n  case v\n  when (q = 1; Integer) then\n    q = 2\n  end\n  Float(q).w\nend\n",
    ] {
        let diags = run(src);
        assert_eq!(
            diags.iter().filter(|d| d.rule_id == CALL_UNDEFINED_METHOD).count(),
            1,
            "expected one undefined-method, got {diags:?} for {:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#357 — the same never-evaluated `when`-condition / `in`-pattern
/// write under a rescue MODIFIER: `x = (case v when (q = 1; Integer) then
/// 1 end) rescue nil` flattens the `case` into a `Statements{Recovered}`
/// carrier, so no `Node::Case`/`Node::When` survives for
/// `unevaluated_case_clause_spans` to exclude — the leak path
/// `rigor-rs#341`'s span filter cannot see. The `Recovered::blocked` mark
/// the recovery walk already stamps on those children is recorded on the
/// AST instead, and reach/flow collectors skip writes inside it. Every row
/// below is oracle-measured SILENT for `call.undefined-method` at
/// e59b7b89.
#[test]
fn issue_357_modifier_rescue_blocked_writes_stay_silent_end_to_end() {
    for src in [
        // The issue row, top level and inside a `def`.
        b"x = (case v\nwhen (q = 1; Integer) then 1\nend) rescue nil\nFloat(q).w\n" as &[u8],
        b"def f(v)\n  x = (case v\n  when (q = 1; Integer) then 1\n  end) rescue nil\n  Float(q).w\nend\n",
        // The no-parens spelling reaches the same carrier.
        b"x = case v\nwhen (q = 1; Integer) then 1\nend rescue nil\nFloat(q).w\n",
        // Nested rescue modifiers.
        b"x = ((case v\nwhen (q = 1; Integer) then 1\nend) rescue nil) rescue nil\nFloat(q).w\n",
        // The `case` wrapped in a `begin` under the modifier.
        b"x = begin\ncase v\nwhen (q = 1; Integer) then 1\nend\nend rescue nil\nFloat(q).w\n",
        // An `in` pattern guard under the modifier.
        b"x = (case v\nin Integer if (q = 1) then 1\nend) rescue nil\nFloat(q).w\n",
        // Every arm terminated — the all-dead join still never evaluates
        // the conditions.
        b"x = (case v\nwhen (q = 1; Integer) then raise\nelse raise\nend) rescue nil\nFloat(q).w\n",
        // Other blocked positions the same carrier replays: a `super`
        // operand and the dead right of a short-circuit.
        b"x = (super(q = 1)) rescue nil\nFloat(q).w\n",
        b"x = (c && (q = 1; raise)) rescue nil\nFloat(q).w\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent (reference is silent at e59b7b89), got {diags:?} for {:?}",
            String::from_utf8_lossy(src),
        );
    }
}

/// The blocked exclusion is positional, not a rescue-modifier blanket: an
/// ordinary write under the modifier still binds, a `when`-BODY write still
/// lands, an `if`-arm write still lands, and a blocked write must not
/// overwrite an EARLIER binding either — `q = "s"` survives the discarded
/// `q = 1`, so `q.upcase.w` fires `for "S"` on the oracle. A blocked
/// content-mutation mark outside an iterated body never lands either, so
/// `h` keeps `[]` and `h.first` folds `nil` (`super(h.push(1))` —
/// rigor-rs#312's scan reaches only iterated bodies).
#[test]
fn issue_357_evaluated_writes_still_witness_end_to_end() {
    for src in [
        b"x = (q = 1) rescue nil\nFloat(q).w\n" as &[u8],
        b"x = (q = 1; q = \"s\") rescue nil\nFloat(q).w\n",
        // `when`-arm bodies still join into the post-scope.
        b"x = (case v\nwhen Integer then (q = 1)\nend) rescue nil\nFloat(q).w\n",
        b"x = (case v\nwhen Integer then (q = 1)\nelse (q = \"s\")\nend) rescue nil\nFloat(q).w\n",
        // An `if` arm under the modifier is an evaluated position.
        b"x = if c then (q = 1; 2) end rescue 1\nFloat(q).w\n",
        // A `begin` block under the modifier.
        b"x = (begin\nq = 1\nend) rescue nil\nFloat(q).w\n",
        // The prior binding survives the discarded write.
        b"q = \"s\"\nx = (case v\nwhen (q = 1; Integer) then 1\nend) rescue nil\nq.upcase.w\n",
        // The blocked mutation mark does not widen `h`.
        b"h = []\nx = (super(h.push(1))) rescue nil\nh.first.w\n",
    ] {
        let diags = run(src);
        assert_eq!(
            diags.iter().filter(|d| d.rule_id == CALL_UNDEFINED_METHOD).count(),
            1,
            "expected one undefined-method, got {diags:?} for {:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#368 — provably-DEAD positions never let a write bind or widen a
/// later read (the reference's `live_branch_for_if`/`live_rescues` drops).
/// Every row is oracle-measured at `e59b7b89`: a folded `if`/`unless` arm's
/// write reaches nothing, and a `rescue` arm that terminates (`raise`,
/// `raise if helper`) drops out of the post-`begin` scope and `ensure`.
#[test]
fn issue_368_dead_position_writes_stay_silent_end_to_end() {
    for src in [
        // A folded `if`/`unless` arm's write never joins the continuation.
        b"if true\n  1\nelse\n  q = 2\nend\nFloat(q).w\n" as &[u8],
        b"unless false\n  1\nelse\n  q = 2\nend\nFloat(q).w\n",
        // A terminating rescue arm drops out of the post-`begin` join…
        b"begin\n  1\nrescue\n  q = 1\n  raise\nend\nFloat(q).w\n",
        b"begin\n  1\nrescue\n  q = 1\n  return\nend\nFloat(q).w\n" as &[u8],
        // …and the arm's own writes never reach `ensure` either on the
        // oracle (`live_rescues` drops it from every continuation join).
        b"begin\n  1\nrescue\n  q = 1\n  raise\nensure\n  q.w\nend\n",
        // `x = raise` / `f(raise)` value positions terminate the arm too.
        b"def g(a) = a\nbegin\n  1\nrescue\n  q = 1\n  v = raise\nend\nFloat(q).w\n",
        b"def g(a) = a\nbegin\n  1\nrescue\n  q = 1\n  g(raise)\nend\nFloat(q).w\n",
        // A folded conditional tail decides the arm: `raise if helper`
        // exits when `helper` folds truthy.
        b"def helper = true\nbegin\n  1\nrescue\n  q = 1\n  raise if helper\nend\nFloat(q).w\n",
        // Nested dead arms stay dead.
        b"if false\n  if true\n    q = 1\n  end\nend\nFloat(q).w\n",
    ] {
        let diags = run(src);
        assert!(
            diags.iter().all(|d| d.rule_id != CALL_UNDEFINED_METHOD),
            "expected silent for call.undefined-method (oracle silent at e59b7b89), got {diags:?} for {:?}",
            String::from_utf8_lossy(src),
        );
    }
}

/// The dead-position exclusion is positional, not a blanket: reads inside a
/// terminating rescue arm still see the arm's own writes (`live_rescues`
/// drops the arm from the JOIN, not from its own body), the LIVE arm of a
/// folded conditional still binds, a rescue arm that falls through still
/// joins the post-`begin` scope, and a folded arm's pre-dead binding still
/// witnesses at its true value.
#[test]
fn issue_368_live_position_writes_still_witness_end_to_end() {
    for (src, want) in [
        // A read inside the terminating arm sees the arm's own write.
        ("begin\n  1\nrescue\n  x = 2\n  x.w\n  raise\nend\n", "for 2"),
        // The live arm's write binds for the post-`if` read.
        ("x = 1\nif true\n  x = \"s\"\nend\nx.w\n", "for \"s\""),
        // `unless`' dead arm drops; the live arm's write binds.
        ("x = 1\nunless true\n  x = \"s\"\nend\nx.w\n", "for 1"),
        // A dead-arm write cannot overwrite an earlier binding: `q` keeps
        // `"ok"`, so `q.w` fires `for "ok"` on the oracle — proof the arm
        // was dropped, not joined.
        ("q = \"ok\"\nif false\n  q = 1\nend\nq.w\n", "for \"ok\""),
        // A rescue arm that falls through still joins post-`begin`.
        ("begin\n  1\nrescue\n  q = 1\nend\nFloat(q).w\n", "for Float"),
        // The write INSIDE a live rescue arm still witnesses there.
        ("begin\n  1\nrescue\n  x = 2\n  x.w\nend\n", "for 2"),
    ] {
        let diags = run(src.as_bytes());
        let hits: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "expected one undefined-method, got {diags:?} for {src:?}"
        );
        assert!(
            hits[0].message.ends_with(want),
            "expected message ending {want:?}, got {:?} for {src:?}",
            hits[0].message
        );
    }
}

/// rigor-rs#700 — the #436 reaching-write fan-out cap is gone. The reference
/// fires on every row below, including past the old 256-write boundary, and
/// the port's write loop now answers the join instead of declining it.
#[test]
fn issue_436_reaching_writes_past_old_cap() {
    fn undefined(src: &str) -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    }
    // One plain write plus `n` conditional ones: `n + 1` reaching writes.
    // The probe call is `1.coerce(v)`, not `"abc"[v]` or `1.fdiv(v)`: #178
    // declines every nilable String lookup whose argument reads a local, and
    // rigor-rs#877 folds `fdiv` on the env's `Constant` pin (the oracle
    // answers `for 1.0` at ANY count — its forward join dedups `1 | 1`), so
    // the fan-out is observable only through a call whose fold declines and
    // whose RBS tier answers the pinned single value. `coerce` is that call:
    // RBS answers `for [Numeric, Numeric]` because every same-literal write
    // still collapses to one pin.
    let fan_def = |n: usize| {
        format!("def f(c)\n  v = 1\n{}  1.coerce(v).zz\nend\n", "  v = 1 if c\n".repeat(n))
    };
    let fan_top =
        |n: usize| format!("v = 1\n{}1.coerce(v).zz\n", "v = 1 if rand > 0.5\n".repeat(n));
    for (shape, fan) in [("def", &fan_def as &dyn Fn(usize) -> String), ("top", &fan_top)] {
        for n in [255, 256, 512] {
            assert_eq!(
                undefined(&fan(n)).len(),
                1,
                "{shape}: {} conditional writes must still fire",
                n + 1
            );
        }
    }
    // Only writes that pass `dead.write_reaches` count. 300 writes in a
    // rescue arm ending in `raise`, or under a folded-dead `if t`, are
    // collector events that never reach the read after them, which still
    // sees one write and fires. (A literal `if false` arm is no test: its
    // writes are not collector events at all.)
    let writes = "    v = 2\n".repeat(300);
    let read = "  1.coerce(v).zz\nend\n";
    let rescue_dead =
        format!("def f(c)\n  v = 1\n  begin\n    c.g\n  rescue\n{writes}    raise\n  end\n{read}");
    let fold_dead = format!("def f(c)\n  v = 1\n  t = nil\n  if t\n{writes}  end\n{read}");
    for (shape, src) in [("rescue", &rescue_dead), ("fold", &fold_dead)] {
        assert_eq!(undefined(src).len(), 1, "{shape}: dead writes must not count");
    }
    // A class guard answers inside the event loop, before the cap: past 256
    // writes `v` is still a `String` after the guard, so `Float(v)` types and
    // `.zz` fires `for Float`, as on the reference.
    let guard = format!(
        "def f(c)\n  v = c\n{}  return unless v.is_a?(String)\n  Float(v).zz\nend\n",
        "  v = 1 if c\n".repeat(300)
    );
    assert_eq!(undefined(&guard), ["undefined method `zz' for Float"]);
}

/// Cross-file: every diagnostic of `files[focus]` against a PROJECT source
/// built over all `files`, as `(rule, method)` pairs.
fn project_rule_methods(files: &[&[u8]], focus: usize) -> Vec<(&'static str, String)> {
    let asts: Vec<_> = files.iter().map(|s| lower(&parse(s))).collect();
    let refs: Vec<&LoweredAst> = asts.iter().collect();
    let index = CoreIndex::new();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    analyze_with_source(&asts[focus], &mut interner, &index, &source)
        .into_iter()
        .map(|d| (d.rule_id, d.method_name.unwrap_or_default()))
        .collect()
}

/// #904: foreign scalars answer direct qualified and ancestor reads. A
/// second write, a compound/multiwrite, a dynamic target, and a non-publishable
/// literal each decline; the publication must not drive a flow warning.
#[test]
fn foreign_scalar_constant_receivers_use_the_publication_census() {
    let files: [&[u8]; 3] = [
        b"Math::PI = 5\nclass PubBase; KEY = 5; SHADOW = 6; end\n\
          module PubConfig\n  FLAG = true\n  TEXT = 'x'\n  DATA = [1]\n  NOTHING = nil\n\
          REPEAT = 8\n  COMPOUND = 9\n  DESTRUCTURED = 10\n  WILDCARD = 11\nend\n",
        b"PubConfig::REPEAT = :other\nPubConfig::COMPOUND += 1\n\
          _unused, PubConfig::DESTRUCTURED = [1, 2]\n\
          [PubConfig].each { |owner| owner::WILDCARD = 'x' }\n",
        b"Math::PI.bogus\nclass PubSub < PubBase\n  SHADOW = ENV['X']\n  KEY.bogus\n  SHADOW.bogus\nend\n\
          PubConfig::FLAG.bogus\nPubConfig::TEXT.bogus\nPubConfig::DATA.bogus\nPubConfig::NOTHING.bogus\n\
          PubConfig::REPEAT.bogus\nPubConfig::COMPOUND.bogus\nPubConfig::DESTRUCTURED.bogus\n\
          PubConfig::WILDCARD.bogus\nif PubConfig::FLAG; puts :yes; end\n",
    ];
    let asts: Vec<_> = files.iter().map(|src| lower(&parse(src))).collect();
    let refs: Vec<_> = asts.iter().collect();
    let index = CoreIndex::new();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let rows: Vec<_> = analyze_with_source(&asts[2], &mut Interner::new(), &index, &source)
        .into_iter()
        .map(|d| {
            let line = files[2][..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1;
            (line, d.rule_id, d.message)
        })
        .collect();
    assert_eq!(rows, [
        (1, CALL_UNDEFINED_METHOD, "undefined method `bogus' for 5".into()),
        (4, CALL_UNDEFINED_METHOD, "undefined method `bogus' for 5".into()),
        (7, CALL_UNDEFINED_METHOD, "undefined method `bogus' for true".into()),
    ]);
}

/// #904 review: the typed path-write table is per-FILE. Two files may write
/// different literals to one constant; neither overwrites the other in table
/// iteration order, and each writing file keeps its own direct witness.
#[test]
fn path_write_typed_table_is_file_local() {
    let files: [&[u8]; 2] = [b"Math::PI = 5\nMath::PI.bogus\n", b"Math::PI = 6\nMath::PI.bogus\n"];
    let asts: Vec<_> = files.iter().map(|src| lower(&parse(src))).collect();
    let refs: Vec<_> = asts.iter().collect();
    let index = CoreIndex::new();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut rows = Vec::new();
    for (file, ast) in asts.iter().enumerate() {
        for d in analyze_with_source(ast, &mut Interner::new(), &index, &source) {
            if d.rule_id == CALL_UNDEFINED_METHOD {
                rows.push((file, d.message));
            }
        }
    }
    rows.sort();
    assert_eq!(rows, [
        (0, "undefined method `bogus' for 5".into()),
        (1, "undefined method `bogus' for 6".into()),
    ]);
}

/// #904 review: write-key namespace resolution knows exact raw declarations,
/// never a prefix synthesized from another file's compact header. Here
/// `Admin9::Holder` exists only as a prefix of `class Admin9::Holder::Inner`,
/// so `Holder::DEFAULT` inside `module Admin9` keeps its as-written key. The
/// in-namespace read still resolves to it through the nesting, while the
/// fully-qualified `Admin9::Holder::DEFAULT` read does not.
#[test]
fn path_write_namespace_resolution_uses_raw_declarations_only() {
    let a: &[u8] = b"module Admin9\n  Holder::DEFAULT = 5\n  Holder::DEFAULT.bogus\nend\nAdmin9::Holder::DEFAULT.bogus\nHolder::DEFAULT.bogus\n";
    let b: &[u8] = b"class Admin9::Holder::Inner; end\n";
    let asts: Vec<_> = [a, b].iter().map(|src| lower(&parse(src))).collect();
    let refs: Vec<_> = asts.iter().collect();
    let index = CoreIndex::new();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let rows: Vec<_> = analyze_with_source(&asts[0], &mut Interner::new(), &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| (line_col(a, d.start_offset), d.message))
        .collect();
    assert_eq!(rows, [
        ((3, 19), "undefined method `bogus' for 5".into()),
        ((6, 17), "undefined method `bogus' for 5".into()),
    ]);

    // A real top-level declaration IS exact namespace knowledge: `M12::K`
    // inside `module N12` writes the top-level `M12::K`, not `N12::M12::K`.
    let src = b"module M12; end\nmodule N12\n  M12::K = 5\n  M12::K.bogus\nend\nM12::K.bogus\nN12::M12::K.bogus\n";
    let rows: Vec<_> = run(src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| (line_col(src, d.start_offset), d.message))
        .collect();
    assert_eq!(rows, [
        ((4, 10), "undefined method `bogus' for 5".into()),
        ((6, 8), "undefined method `bogus' for 5".into()),
    ]);
}

/// #904 review: path-receiver mutations widen through the same lexical
/// candidate ladder as the write key. Without that, `M::H` inside `N904`
/// stayed exact while the write had resolved to `N904::M::H`.
#[test]
fn path_receiver_mutation_widens_the_resolved_write_key() {
    let src = b"module N904\n  module M; end\n  M::K = [1]\n  M::K << 2\n  M::K.bogus\n  M::H = { a: 1 }\n  M::H[:b] = 2\n  M::H.bogus\n  M::H[:b].bogus\nend\n";
    let rows: Vec<_> = run(src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| d.message)
        .collect();
    assert!(rows.is_empty(), "mutated containers must stay gradual, got {rows:?}");
}

/// Upstream v0.4.2 (#1706 / issue #1697), oracle-measured on a two-file
/// project: a top-level `include` in ONE file reaches every other file. An
/// unknown module silences each bare top-level call there but no explicit
/// receiver; a known module silences only the names it defines.
#[test]
fn toplevel_include_reaches_other_files() {
    let other: &[u8] = b"frob_b\n1.frob_int\nmine_x\n1.mine_x\n";
    // Unknown module: the bare call declines, the receiver call still fires.
    let got = project_rule_methods(&[b"include SomeGem::Helpers\n", other], 1);
    assert!(!got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "frob_b".into())), "{got:?}");
    assert!(!got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "mine_x".into())), "{got:?}");
    assert!(got.contains(&(CALL_UNDEFINED_METHOD, "frob_int".into())), "{got:?}");
    assert!(got.contains(&(CALL_UNDEFINED_METHOD, "mine_x".into())), "{got:?}");
    // Known module: its method declines on both forms, other names fire.
    let got =
        project_rule_methods(&[b"module Mine; def mine_x = 1; end\ninclude Mine\n", other], 1);
    assert!(got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "frob_b".into())), "{got:?}");
    assert!(got.contains(&(CALL_UNDEFINED_METHOD, "frob_int".into())), "{got:?}");
    assert!(!got.iter().any(|(_, m)| m == "mine_x"), "{got:?}");
    // MUST STILL FIRE: a receiver call is not silenced by an unnameable
    // `include(…)` (a spec matcher) inside the included module's body — the
    // concurrent-ruby shape that silenced `Benchmark.ips` project-wide.
    let got = project_rule_methods(
        &[
            b"module Wm\n  describe('x') { expect(1).to include(2) }\n  def mine_x = 1\nend\ninclude Wm\n",
            other,
        ],
        1,
    );
    assert!(got.contains(&(CALL_UNDEFINED_METHOD, "frob_int".into())), "{got:?}");
    assert!(!got.iter().any(|(_, m)| m == "mine_x"), "{got:?}");
    // Upstream v0.4.8 (#3007): an `include` inside a SELF-KEEPING iterator's
    // block on a literal receiver counts as `main.include` too, so both bare
    // calls decline project-wide here.
    let got = project_rule_methods(&[b"[1].each { include SomeGem::Helpers }\n", other], 1);
    assert!(!got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "frob_b".into())), "{got:?}");
    assert!(!got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "mine_x".into())), "{got:?}");
    assert!(got.contains(&(CALL_UNDEFINED_METHOD, "frob_int".into())), "{got:?}");
    assert!(got.contains(&(CALL_UNDEFINED_METHOD, "mine_x".into())), "{got:?}");
    // MUST STILL FIRE: an `include` inside an iterator block on a
    // NON-LITERAL receiver is not a `main.include`.
    let got = project_rule_methods(&[b"xs = [1]\nxs.each { include SomeGem::Helpers }\n", other], 1);
    assert!(got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "frob_b".into())), "{got:?}");
    assert!(got.contains(&(CALL_UNRESOLVED_TOPLEVEL, "mine_x".into())), "{got:?}");
}

/// Upstream v0.4.2 (#1662), oracle-measured with a project `sig/`: an RBS
/// declaration of the ivar (`@x: T` or an `attr_*` slot, own or inherited)
/// that admits both writes withholds `def.ivar-write-mismatch`; a narrower
/// declaration or none keeps it.
#[test]
fn ivar_write_mismatch_withheld_by_admitting_rbs_declaration() {
    let dir = std::env::temp_dir().join(format!("rigor-rules-ivar-sig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(
        dir.join("n.rbs"),
        "class Node\n  attr_reader label: String | Integer\nend\n\
         class Ivar\n  @v: String | Integer\nend\n\
         class Narrow\n  @w: String\nend\n\
         class Sub < Node\nend\n",
    )
    .expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let pair = |c: &str, iv: &str| {
        format!("class {c}\n  def initialize\n    @{iv} = \"a\"\n  end\n  def reset\n    @{iv} = 1\n  end\nend\n")
    };
    let src = [pair("Node", "label"), pair("Ivar", "v"), pair("Narrow", "w"), pair("Plain", "p"), pair("Sub", "label")]
        .concat();
    let ast = lower(&parse(src.as_bytes()));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let fired: Vec<String> = analyze_with_source(&ast, &mut interner, &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == DEF_IVAR_WRITE_MISMATCH)
        .map(|d| d.message)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(fired.len(), 2, "{fired:?}");
    assert!(fired[0].contains("`@w' on Narrow"), "{fired:?}");
    assert!(fired[1].contains("`@p' on Plain"), "{fired:?}");
}

/// Upstream v0.4.3 (#1836, rigor #1752), cross-file: a project module's
/// `refine(Object)` / `refine(Class)` names reach a class-object call under
/// its `using` (oracle-probed `frag/f2x`, `check` stdout identical). The
/// must-still-fire rows: the call before the `using`, `Class`'s name on a
/// MODULE object, and a name nothing refines.
#[test]
fn refinement_reaches_class_object_receivers_across_files() {
    let files: [&[u8]; 2] = [
        b"module RO\n  refine(Object) { def oo = :o }\n  refine(Class) { def cc = 1 }\nend\n",
        b"Integer.oo\nusing RO\nInteger.oo\nComparable.oo\nComparable.cc\nInteger.cc\nInteger.nothere\n",
    ];
    let asts: Vec<_> = files.iter().map(|s| lower(&parse(s))).collect();
    let refs: Vec<&LoweredAst> = asts.iter().collect();
    let index = CoreIndex::new();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let rows: Vec<String> = analyze_with_source(&asts[1], &mut interner, &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| String::from_utf8_lossy(&files[1][..d.start_offset]).lines().count().to_string()
            + ":" + d.method_name.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(rows, ["1:oo", "5:cc", "7:nothere"], "got {rows:?}");
}

/// rigor-rs#446 — the brief's three required forms, each oracle-probed at
/// the v0.4.8 pin (`harness/probe.py`, `check` identical): the RULE id
/// (`call.wrong-arity` declines under a `using`, T4), the NAME form (the
/// census harvests `alias`/`alias_method`/`attr_reader`/`define_method`
/// literals, T5) and the REGION form (a proc/lambda literal's `.refined(M)`
/// chain declines inside, T9). Every form keeps a must-still-fire control.
#[test]
fn refinement_decline_rule_name_and_region_forms() {
    let wrong_arity = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_WRONG_ARITY)
            .map(|d| d.message)
            .collect()
    };
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };

    // T4 — the rule id: `call.wrong-arity` declines under the `using`.
    assert_eq!(
        wrong_arity(
            b"module R4\n  refine(String) { def center(a, b, c); end }\nend\nusing R4\n\"x\".center(1, 2, 3)\n"
        ),
        Vec::<String>::new()
    );
    // Control: without the `using` the same call still fires.
    assert_eq!(
        wrong_arity(b"\"x\".center(1, 2, 3)\n").len(),
        1
    );

    // T5 — the name form: every census-harvested spelling declines.
    assert_eq!(
        undefined(
            b"module R5\n  refine(String) do\n    alias_method :am, :upcase\n    alias al upcase\n    attr_reader :ar\n    define_method(:dm) { 1 }\n  end\nend\nusing R5\n\"q\".am\n\"q\".al\n\"q\".ar\n\"q\".dm\n"
        ),
        Vec::<String>::new()
    );
    // Control: a name the refinement does not define still fires.
    assert_eq!(
        undefined(b"module R5\n  refine(String) { def dm; end }\nend\nusing R5\n\"q\".nope\n").len(),
        1
    );

    // T9 — the region form: `.refined(M)` on a proc/lambda/`Proc.new`
    // literal puts M in effect over the literal's span.
    assert_eq!(
        undefined(
            b"module R9\n  refine(String) { def zz9; end }\nend\nproc { \"a\".zz9 }.refined(R9)\n-> { \"b\".zz9 }.refined(R9)\nProc.new { \"c\".zz9 }.refined(R9)\n"
        ),
        Vec::<String>::new()
    );
    // Control: a `.refined` on a NON-literal receiver creates no region.
    assert_eq!(
        undefined(
            b"module R9B\n  refine(String) { def zzb; end }\nend\nx = proc { \"a\".zzb }\nx.refined(R9B)\n"
        ).len(),
        1
    );
}

/// rigor-rs#446 — `refined_redefinition_in_effect?`'s `OwnMethod` walk: a
/// refined level AT the first definer takes the dispatch (the reference's
/// `shadowing_definer?` asks each level before its entries), so the
/// definer's own level declines too. The re-triage's T6 row
/// (`refine(Comparable){def clamp}` + `1.clamp` — Comparable is the first
/// definer) and the T4 shape (`refine(String){def center}` — String at
/// position 0) both go silent; String's own definer still answers first
/// under `refine(Comparable)`, so that control keeps firing.
#[test]
fn refined_redefinition_declines_at_the_definers_level() {
    let wrong_arity = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_WRONG_ARITY)
            .map(|d| d.message)
            .collect()
    };
    // T6 as triaged: the refined level IS the first definer.
    assert_eq!(
        wrong_arity(
            b"module RC\n  refine(Comparable) { def clamp(a, b, c); end }\nend\nusing RC\n1.clamp(1, 2, 3)\n"
        ),
        Vec::<String>::new()
    );
    // T4: the definer's own level is the refined target.
    assert_eq!(
        wrong_arity(
            b"module R4\n  refine(String) { def center(a, b, c); end }\nend\nusing R4\n\"x\".center(1, 2, 3)\n"
        ),
        Vec::<String>::new()
    );
    // Control: String defines `center` ahead of the refined Comparable, so
    // the receiver's own lookup answers first and the arity fires.
    assert_eq!(
        wrong_arity(
            b"module R6\n  refine(Comparable) { def center(a, b, c); end }\nend\nusing R6\n\"x\".center(1, 2, 3)\n"
        ).len(),
        1
    );
}

/// rigor-rs#446 — the `RefineSelf` placement walk's class contexts (#1689):
/// a refine inside a class body's methods (`def`, `def self.x`, a
/// `define_method` block) has `self` a class or one of its instances, so
/// the census charges NOTHING — an unrelated `using` region is unaffected.
/// A module body's instance def charges the global wildcard (its `self`
/// is an unnameable includer), and so does a `Module` subclass's — its
/// instances are modules the walk cannot name.
#[test]
fn refine_placement_class_contexts_charge_nothing() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    // A class body's instance `def`: the unrelated `using RB` fires.
    assert_eq!(
        undefined(
            b"module RB; end\n\nclass C8\n  def mk\n    refine(String) { def www; end }\n  end\nend\nusing RB\n\"a\".qqq\n"
        ).len(),
        1
    );
    // A class body's `def self.x`.
    assert_eq!(
        undefined(
            b"module RB; end\n\nclass C9\n  def self.mk\n    refine(String) { def www; end }\n  end\nend\nusing RB\n\"a\".qqq\n"
        ).len(),
        1
    );
    // A class body's `define_method` block.
    assert_eq!(
        undefined(
            b"module RB; end\n\nclass C11\n  define_method(:mk) do\n    refine(String) { def www; end }\n  end\nend\nusing RB\n\"a\".qqq\n"
        ).len(),
        1
    );
    // Control: a MODULE body's instance def charges the global wildcard.
    assert_eq!(
        undefined(
            b"module RB; end\n\nmodule MC\n  def mk\n    refine(String) { def www; end }\n  end\nend\nusing RB\n\"a\".qqq\n"
        ),
        Vec::<String>::new()
    );
    // Control: a `Module` subclass's instances are unnameable modules —
    // its instance def charges the global wildcard too.
    assert_eq!(
        undefined(
            b"module RB; end\n\nclass Xmod < Module\n  def mk\n    refine(String) { def www; end }\n  end\nend\nusing RB\n\"a\".qqq\n"
        ),
        Vec::<String>::new()
    );
    // rigor-rs#1340: a `::`-rooted `Module` superclass counts as the same
    // syntactic `Module` subclass (reference `declaration_context`), nested
    // or not.
    assert_eq!(
        undefined(
            b"module RB; end\n\nclass XmodRooted < ::Module\n  def mk\n    refine(String) { def www; end }\n  end\nend\nusing RB\n\"a\".qqq\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        undefined(
            b"module RB; end\n\nmodule A\n  class XmodNested < ::Module\n    def mk\n      refine(String) { def www; end }\n    end\n  end\nend\nusing RB\n\"a\".qqq\n"
        ),
        Vec::<String>::new()
    );
    // The reference matches the bare spelling syntactically even when the
    // enclosing namespace defines its own `Module`.
    assert_eq!(
        undefined(
            b"module RB; end\n\nmodule M\n  class Module; end\n  class XmodShadow < Module\n    def mk\n      refine(String) { def www; end }\n    end\n  end\nend\nusing RB\n\"a\".qqq\n"
        ),
        Vec::<String>::new()
    );
    // Must-still-fire controls: a qualified, `self::` or dynamic-base
    // `Module` is not the syntactic `Module` superclass.
    for src in [
        &b"module RB; end\n\nmodule M\n  class Module; end\n  class XmodScoped < M::Module\n    def mk\n      refine(String) { def www; end }\n    end\n  end\nend\nusing RB\n\"a\".qqq\n"[..],
        &b"module RB; end\n\nmodule M\n  class Module; end\n  class XmodRootedScoped < ::M::Module\n    def mk\n      refine(String) { def www; end }\n    end\n  end\nend\nusing RB\n\"a\".qqq\n"[..],
        &b"module RB; end\n\nmodule M\n  class Module; end\n  class XmodSelf < self::Module\n    def mk\n      refine(String) { def www; end }\n    end\n  end\nend\nusing RB\n\"a\".qqq\n"[..],
    ] {
        assert_eq!(undefined(src).len(), 1, "{}", String::from_utf8_lossy(src));
    }
}

/// rigor-rs#1346 — block-pass `refine(String, &b)`, `send(:refine, String) { … }`
/// and a `refine` in a parameter default all charge the targets-wildcard the
/// reference records in a `< Module` / `::Module` subclass method and a plain
/// module instance `def`, while the class-DSL and module-body controls keep
/// firing (or charge only their own module).
#[test]
fn refine_block_pass_send_and_parameter_defaults_charge_like_reference() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };

    // Block-pass `refine(String, &b)`.
    for ctx in [
        "class X < Module; def go(&b) = refine(String, &b); end",
        "class X < ::Module; def go(&b) = refine(String, &b); end",
        "module M; def go(&b) = refine(String, &b); end",
    ] {
        let src = format!("{ctx}; module Q; end; using Q; \"a\".shout\n");
        assert_eq!(undefined(&src), Vec::<String>::new(), "{ctx}");
    }
    // Must-still-fire controls: a module body's block-pass `refine` raises
    // (the reference's `account_other_refine` needs a literal BlockNode), a
    // plain class's is the class DSL, and a module own method charges only
    // its own module.
    assert_eq!(
        undefined("module M; refine(String, &b); end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined("class X; def go(&b) = refine(String, &b); end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined("module M; def self.go(&b) = refine(String, &b); end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert!(undefined(
        "module M; def self.go(&b) = refine(String, &b); end; using M; \"a\".shout\n"
    )
    .is_empty());

    // `send(:refine, …)` and its literal spellings.
    for ctx in [
        "class X < Module; def go; send(:refine, String) { def shout = 1 }; end; end",
        "class X < ::Module; def go; send(:refine, String) { def shout = 1 }; end; end",
        "module M; def go; send(:refine, String) { def shout = 1 }; end; end",
        "class X < Module; def go; public_send(:refine, String) { def shout = 1 }; end; end",
        "class X < Module; def go; __send__(:refine, String) { def shout = 1 }; end; end",
        "class X < Module; def go; send(\"refine\", String) { def shout = 1 }; end; end",
    ] {
        let src = format!("{ctx}; module Q; end; using Q; \"a\".shout\n");
        assert_eq!(undefined(&src), Vec::<String>::new(), "{ctx}");
    }
    // Controls: a plain class method is data; a module body charges only its
    // own module; a non-refine symbol, a compared symbol and a hash key are
    // inert (the hash VALUE is not).
    assert_eq!(
        undefined("class X; def go; send(:refine, String) { def shout = 1 }; end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined("module M; send(:refine, String) { def shout = 1 }; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert!(undefined(
        "module M; send(:refine, String) { def shout = 1 }; end; using M; \"a\".shout\n"
    )
    .is_empty());
    assert_eq!(
        undefined("class X < Module; def go; send(:shout); end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined("class X < Module; def go; x == :refine; end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined("class X < Module; def go; h = { refine: 1 }; end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert!(undefined(
        "class X < Module; def go; h = { a: :refine }; end; end; module Q; end; using Q; \"a\".shout\n"
    )
    .is_empty());
    assert!(undefined(
        "class X < Module; def go; :refine; end; end; module Q; end; using Q; \"a\".shout\n"
    )
    .is_empty());

    // Parameter-default `refine` (positional, keyword, block and lambda).
    for ctx in [
        "class X < Module; def go(a = refine(String) { def shout = 1 }); end; end",
        "class X < ::Module; def go(a = refine(String) { def shout = 1 }); end; end",
        "module M; def go(a = refine(String) { def shout = 1 }); end; end",
        "class X < Module; def go(a: refine(String) { def shout = 1 }); end; end",
        "class X < Module; def go; foo { |a = refine(String) { def shout = 1 }| }; end; end",
        "class X < Module; def go; f = ->(a = refine(String) { def shout = 1 }) {}; end; end",
    ] {
        let src = format!("{ctx}; module Q; end; using Q; \"a\".shout\n");
        assert_eq!(undefined(&src), Vec::<String>::new(), "{ctx}");
    }
    // Controls: a plain class default is the class DSL; a module own method
    // or `def M.go` charges only its module; a plain default fires.
    assert_eq!(
        undefined("class X; def go(a = refine(String) { def shout = 1 }); end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined("module M; def self.go(a = refine(String) { def shout = 1 }); end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert!(undefined(
        "module M; def self.go(a = refine(String) { def shout = 1 }); end; end; using M; \"a\".shout\n"
    )
    .is_empty());
    assert_eq!(
        undefined("module M; def M.go(a = refine(String) { def shout = 1 }); end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
    assert!(undefined(
        "module M; def M.go(a = refine(String) { def shout = 1 }); end; end; using M; \"a\".shout\n"
    )
    .is_empty());
    assert_eq!(
        undefined("class X < Module; def go(a = 1); end; end; module Q; end; using Q; \"a\".shout\n").len(),
        1
    );
}

/// rigor-rs#1356 Round 1 review — a superclass header is lowered into the
/// refine-scan-only tree, so a local read there cannot take a later write's
/// type, and reverting the `call_toplevel` body-span change keeps an
/// interpolated heredoc at the end of an outermost class/module body from
/// being reported as a toplevel call.
#[test]
fn refine_followup_superclass_header_and_heredoc_body_stay_silent() {
    for src in [
        "x = \"a\"\nclass C < Struct.new(x.to_sym)\nend\nx = nil\nx\n",
        "class A\n  SQL = <<~S\n    #{table_name}\n  S\nend\n",
    ] {
        let diags = run(src.as_bytes());
        assert!(
            diags.is_empty(),
            "{src}: {:?}",
            diags
                .iter()
                .map(|d| (&d.rule_id, &d.message))
                .collect::<Vec<_>>()
        );
    }
}

/// rigor-rs#1356 — refine-body census scan, operands the walk did not reach,
/// and an own-method refine with an unreadable target. All are pre-existing
/// port-only FPs where the reference is silent.
#[test]
fn refine_body_scan_unreached_operands_and_own_method_unreadable_target() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };

    // 1. Refine bodies are scanned (census_scan(..., refine_body: true)).
    for ctx in [
        "module M; refine(Integer) { def x(&b); refine(String, &b); end }; end",
        "module M; refine(Integer) { def x; send(:refine, String) { def shout = 1 }; end }; end",
        "module M; refine(Integer) { def x(a = refine(String) { def shout = 1 }); end }; end",
        "module M; refine(Integer) { def x; refine(String) { def shout = 1 }; end }; end",
        "module M; refine(Integer) { def x; :refine; end }; end",
    ] {
        let src = format!("{ctx}; module Q; end; using Q; \"a\".shout\n");
        assert_eq!(undefined(&src), Vec::<String>::new(), "{ctx}");
    }
    // Directly in the refine body the literal charges only its own module M,
    // so `using M` declines while an unrelated `using Q` still fires.
    for ctx in [
        "module M; refine(Integer) { send(:refine, String) { def shout = 1 } }; end",
        "module M; refine(Integer) { :refine }; end",
    ] {
        let own = format!("{ctx}; using M; \"a\".shout\n");
        assert_eq!(undefined(&own), Vec::<String>::new(), "{ctx}");
        let other = format!("{ctx}; module Q; end; using Q; \"a\".shout\n");
        assert_eq!(undefined(&other).len(), 1, "{ctx}");
    }
    // A nested refine is `:nested` (no row): it marks the outer names
    // incomplete on Integer, which still does not reach String's `shout`.
    assert_eq!(
        undefined(
            "module M; refine(Integer) { refine(String) { def shout = 1 } }; end; using M; \"a\".shout\n"
        )
        .len(),
        1
    );
    // Must-still-fire controls: a refine body that only defines a method on
    // another class, and a class-body refine body (the class DSL, no charge).
    assert_eq!(
        undefined("module M; refine(Integer) { def x; end }; end; using M; \"a\".shout\n").len(),
        1
    );
    assert_eq!(
        undefined(
            "class X; refine(Integer) { def x; send(:refine, String) { def shout = 1 }; end }; end; module Q; end; using Q; \"a\".shout\n"
        )
        .len(),
        1
    );

    // 2. Operands the walk did not reach.
    for src in [
        "module M; def go; @y ||= send(:refine, String) { def shout = 1 }; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; @@z += :refine; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; @y ||= :refine; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go(&b); defined?(refine(String, &b)); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; defined?(send(:refine, String) { def shout = 1 }); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; send(*[:refine, String]) { def shout = 1 }; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; foo(*%i[refine]); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; yield :refine; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; super(:refine); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; super(&:refine); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; defined?(:refine); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; /#{:refine}/; end; end; module Q; end; using Q; \"a\".shout",
        "BEGIN { :refine }; module Q; end; using Q; \"a\".shout",
        "module M; def go; case 1; in [:refine, *]; end; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; case 1; in :a | :refine; end; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; case 1; in ^(:refine); end; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; 1 => :refine; end; end; module Q; end; using Q; \"a\".shout",
        "module M; undef refine; end; using M; \"a\".shout",
        "class C < foo(:refine); end; module Q; end; using Q; \"a\".shout",
        "class << foo(:refine); end; module Q; end; using Q; \"a\".shout",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src}");
    }
    // Must-still-fire controls: the same operands without `:refine`.
    for src in [
        "module M; def go; @y ||= 1; end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; send(*[:shout]); end; end; module Q; end; using Q; \"a\".shout",
        "module M; def go; case 1; in [:foo, *]; end; end; end; module Q; end; using Q; \"a\".shout",
        "module M; undef shout; end; using M; \"a\".shout",
        "class C < foo(:shout); end; module Q; end; using Q; \"a\".shout",
        "class << foo(:shout); end; module Q; end; using Q; \"a\".shout",
    ] {
        assert_eq!(undefined(src).len(), 1, "{src}");
    }

    // 3. An own-method refine with an unreadable target charges the
    // targets-wildcard (own_method_refine_target is nil).
    for src in [
        "module M; def self.go(k) = refine(k) { def other = 1 }; end; using M; \"a\".shout",
        "module M; def self.go(k) = refine(String, 1) { def other = 1 }; end; using M; \"a\".shout",
        "module M; def self.go(k) = refine(k) { :refine }; end; using M; \"a\".shout",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src}");
    }
    // Controls: a readable target defines only its own name; an unreadable
    // target charges only its module, so an unrelated `using` still fires.
    assert_eq!(
        undefined(
            "module M; def self.go; refine(String) { def other = 1 }; end; end; using M; \"a\".shout\n"
        )
        .len(),
        1
    );
    assert_eq!(
        undefined(
            "module M; def self.go(k) = refine(k) { def shout = 1 }; end; module Q; end; using Q; \"a\".shout\n"
        )
        .len(),
        1
    );
}

/// rigor-rs#472 item 3: a literal collection local inside a `def` names its
/// literal shape (the collection-shape snapshot's carrier) as the reference's
/// scope does; a mutated seed, or one whose element the port types
/// `Dynamic[top]`, keeps the bare class.
#[test]
fn def_local_literal_collection_names_its_shape() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    assert_eq!(undefined(b"def m\n  c = [1]\n  c.nope\nend\n"), ["undefined method `nope' for [1]"]);
    assert_eq!(undefined(b"def m\n  c = {}\n  c.nope\nend\n"), ["undefined method `nope' for {}"]);
    assert_eq!(
        undefined(b"def m\n  c = { a: [1, nil] }\n  c.nope\nend\n"),
        ["undefined method `nope' for { a: [1, nil] }"]
    );
    // A mutator widens the seed: the message keeps the class.
    // S11c: the evaluator's content join reaches the def-body splice, so the
    // message names the joined content exactly as the reference does
    // (oracle-probed at bbea1bac: `Array[1 | Dynamic[top] | Integer]`).
    assert_eq!(
        undefined(b"def m\n  c = [1]\n  c << 2\n  c.nope\nend\n"),
        ["undefined method `nope' for Array[1 | Dynamic[top] | Integer]"]
    );
    // A parameter element is `Dynamic[top]` here; the reference may type it.
    assert_eq!(undefined(b"def m(a)\n  c = [a]\n  c.nope\nend\n"), ["undefined method `nope' for [Dynamic[top]]"]);
}

/// Issue #473 — a file-scope block / lambda body reads a captured local's
/// binding AT the closure, never a write later in the file (the end-of-file
/// env used to leak in). Oracle-probed at the v0.4.7 pin.
#[test]
fn issue_473_closure_reads_binding_at_the_closure() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    assert!(undefined(b"y = \"s\"\n[1].each { y.upcase }\ny = 1\n").is_empty());
    assert!(undefined(b"y = \"s\"\nf = -> { y.upcase }\ny = 1\nf.call\n").is_empty());
    assert!(undefined(b"y = \"s\"\n[1].each { [2].each { y.upcase } }\ny = 1\n").is_empty());
    // The message names the binding the closure captured.
    assert_eq!(
        undefined(b"y = 1; [1].map { y.upcase }; y = [1]\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    // CONTROLS — an immediate block keeps its captured binding, and a block
    // that rebinds the captured local itself still declines. The deferred
    // lambda's later-write row is silent from #3884 (`DeferredCaptureWrites`):
    // a disclosed coverage loss against the v0.4.9 pin (the reference retracted
    // it at v0.5.0).
    assert_eq!(undefined(b"y = 1\n[1].each { y.upcase }\ny = \"s\"\n").len(), 1);
    assert!(undefined(b"y = 1\nl = -> { y.upcase }\ny = \"s\"\nl.call\n").is_empty());
    assert!(undefined(b"y = 1\n[1].each { y.upcase; y = \"s\" }\n").is_empty());
}

/// Phase 2.7 (#3884, #3815, #3744): deferred body entry and lazy/chunk-family
/// block timing. Non-nil constants are used for the port's rows (nil constants
/// are not served in def bodies — a pre-existing coverage gap recorded as
/// reference rows only).
#[test]
fn phase27_deferred_body_entry_stays_silent() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    // Fixture 165:45 shape: top-level lambda with a later write.
    assert!(undefined(b"i = 1\nl = -> { i.upcase }\ni = \"s\"\nl.call\n").is_empty());
    // Def-body lambda / lambda keyword / proc.
    assert!(undefined(
        b"def m\n  h = 1\n  f = -> { h.upcase }\n  h = \"s\"\n  f.call\nend\n"
    )
    .is_empty());
    assert!(undefined(
        b"def m\n  h = 1\n  f = lambda { h.upcase }\n  h = \"s\"\n  f.call\nend\n"
    )
    .is_empty());
    assert!(undefined(
        b"def m\n  h = 1\n  f = proc { h.upcase }\n  h = \"s\"\n  f.call\nend\n"
    )
    .is_empty());
    // Top-level proc.
    assert!(undefined(b"h = 1\nf = proc { h.upcase }\nh = \"s\"\nf.call\n").is_empty());
    // Deferred project call (def body and top level).
    assert!(undefined(
        b"def register(&blk) = blk\ndef m\n  h = 1\n  register { h.upcase }\n  h = \"s\"\nend\n"
    )
    .is_empty());
    assert!(undefined(
        b"def run_now = yield\ndef m\n  h = 1\n  run_now { h.upcase }\n  h = \"s\"\nend\n"
    )
    .is_empty());
    assert!(undefined(
        b"def register(&blk) = blk\nh = 1\nregister { h.upcase }\nh = \"s\"\n"
    )
    .is_empty());
    // Lazy chaining block capture.
    assert!(undefined(
        b"def m\n  h = 1\n  e = [1].lazy.map { h.upcase }\n  h = \"s\"\n  e.to_a\nend\n"
    )
    .is_empty());
    // Lowered write forms: multiple assignment target and rescue reference.
    assert!(undefined(
        b"def m\n  cb = 1\n  run = proc { cb.upcase }\n  cb, other = 1, 2\n  [run, other]\nend\n"
    )
    .is_empty());
    assert!(undefined(
        b"def m\n  e = 1\n  show = -> { e.upcase }\n  begin\n    raise \"x\"\n  rescue => e\n    show\n  end\nend\n"
    )
    .is_empty());
}

#[test]
fn phase27_deferred_controls_still_fire() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    // Immediate block with a later write keeps the creation-time binding.
    assert_eq!(
        undefined(b"def m\n  h = 1\n  [1].each { h.upcase }\n  h = \"s\"\nend\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    assert_eq!(
        undefined(b"y = 1\n[1].each { y.upcase }\ny = \"s\"\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    // No later write: the deferred closure keeps the captured binding.
    assert_eq!(
        undefined(b"def m\n  h = 1\n  f = -> { h.upcase }\n  f.call\nend\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    // A write in a nested def is another frame's local.
    assert_eq!(
        undefined(b"def m\n  h = 1\n  f = -> { h.upcase }\n  def inner\n    h = \"x\"\n  end\n  f.call\nend\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    // The frame continuation is not widened by the deferred body entry.
    assert_eq!(
        undefined(b"def m\n  h = \"s\"\n  f = -> { h.upcase }\n  h = 1\n  h.upcase\nend\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
}

#[test]
fn phase27_lazy_and_chunk_family_timing_rows_stay_silent() {
    let always_falsey = |src: &[u8]| -> usize {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == FLOW_ALWAYS_TRUTHY_CONDITION)
            .count()
    };
    // Lazy map / select with `hit = armed` (already silent on master because
    // the port lacks an `Enumerator::Lazy` core carrier; kept as a guard).
    assert_eq!(
        always_falsey(b"def probe\n  armed = false\n  hit = false\n  e = [1, 2, 3].lazy.map { |_l| hit = armed; 1 }\n  armed = true\n  e.to_a\n  hit ? :yes : :no\nend\n"),
        0
    );
    assert_eq!(
        always_falsey(b"def probe\n  armed = false\n  hit = false\n  e = [1, 2, 3].lazy.select { |_l| hit = armed; true }\n  armed = true\n  e.to_a\n  hit ? :yes : :no\nend\n"),
        0
    );
    // Chunk family and tally are deferred: no always-falsey fold.
    assert_eq!(
        always_falsey(b"def c\n  armed = false\n  hit = false\n  %w[a b c].chunk { |_l| hit = armed }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        0
    );
    assert_eq!(
        always_falsey(b"def c\n  armed = false\n  hit = false\n  [1, 2].chunk_while { |a, b| hit = armed; a == b }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        0
    );
    assert_eq!(
        always_falsey(b"def c\n  armed = false\n  hit = false\n  { a: 1, b: 2 }.slice_when { |_x, _y| hit = armed }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        0
    );
    assert_eq!(
        always_falsey(b"def c\n  armed = false\n  hit = false\n  %w[a b].slice_before { |_l| hit = armed }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        0
    );
    assert_eq!(
        always_falsey(b"def c\n  armed = false\n  hit = false\n  %w[a b].tally { |_l| hit = armed }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        0
    );
}

#[test]
fn phase27_timing_controls_still_fire() {
    let always_falsey = |src: &[u8]| -> usize {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == FLOW_ALWAYS_TRUTHY_CONDITION)
            .count()
    };
    // Eager map.
    assert_eq!(
        always_falsey(b"def probe\n  armed = false\n  hit = false\n  [1, 2, 3].map { |_l| hit = armed; 1 }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        1
    );
    // Eager each_with_index.
    assert_eq!(
        always_falsey(b"def probe\n  armed = false\n  hit = false\n  %w[a b c].each_with_index { |_l, _i| hit = armed }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        1
    );
    // Eager Enumerator#each (the Enumerator carrier exists in the port;
    // `[1,2,3].lazy...each` is already silent — a pre-existing coverage gap
    // recorded in the PR body).
    assert_eq!(
        always_falsey(b"def probe\n  armed = false\n  hit = false\n  e = Enumerator.new { |y| y << 1 }\n  e.each { |_l| hit = armed }\n  armed = true\n  hit ? :yes : :no\nend\n"),
        1
    );
}

#[test]
fn phase27_already_silent_guards() {
    // The plan's proc nil probe.
    assert!(run(b"def pr\n  cb = nil\n  run = proc { cb.call }\n  cb = -> { :ok }\n  run.call\nend\n").is_empty());
    // Lazy each_slice / each_with_index result (no LazyEnumeratorResult lift).
    assert!(run(b"def lz2\n  [1, 2].lazy.each_slice(2).force\n  [1, 2].lazy.each_with_index.map { |x, i| x }.first(1)\nend\n").is_empty());
    // delete_at (no remover narrowing).
    assert!(run(b"def f(n)\n  a = Array.new(n, \"a\")\n  a << nil\n  a.delete_at(-1)\n  a.each { |s| s.upcase }\nend\n").is_empty());
    // Optimistic case (flow.unreachable-clause has no emitter).
    assert!(run(b"def probe\n  xs = [:a]\n  xs.shift\n  x = xs.shift\n  case x\n  when Symbol then :sym\n  when NilClass then :none\n  end\nend\n").is_empty());
}

// --- call.argument-type-mismatch: `describe(:short)` expected labels (#384) --
//
// Each row's message is the live reference's byte-for-byte output (probed
// with `harness/probe.py --dir` on a project `sig/` holding these methods).

/// The ATM messages for `src` analysed against a project `sig/` holding
/// `sig` (written to a per-test temp dir; see `run_with_widget_sig`).
fn atm_messages_with_sig(label: &str, sig: &str, src: &[u8]) -> Vec<String> {
    let dir = std::env::temp_dir()
        .join(format!("rigor-rules-atm-sig-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("box.rbs"), sig).expect("write sig");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let msgs = analyze_with_source(&ast, &mut interner, &index, &source)
        .into_iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .map(|d| d.message)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    msgs
}

#[test]
fn atm_describe_label_flattens_nested_optionals_and_keeps_inner_separators() {
    let sig = "module MyClass\n  class Sub\n  end\nend\n\
               type si = String | Integer\n\
               class Box\n  def initialize: () -> void\n\
               \x20 def t1: (String | Integer? x) -> void\n\
               \x20 def t2: ((Integer?)? x) -> void\n\
               \x20 def t3: (Array[\"a::b\"] x) -> void\n\
               \x20 def t4: (Array[singleton(::MyClass::Sub)] x) -> void\n\
               \x20 def t5: (Array[:\"a::b\"] x) -> void\n\
               \x20 def t6: ((String | Integer)? | Float x) -> void\n\
               \x20 def t7: (Array[\"::x\"] x) -> void\n\
               \x20 def t8: (Array[{ a: ::Integer }] x) -> void\n\
               \x20 def t9: (Array[si?] x) -> void\nend\n";
    let src = b"class Box\n  def initialize; end\n  def t1(x) = nil\n  def t2(x) = nil\n\
                \x20 def t3(x) = nil\n  def t4(x) = nil\n  def t5(x) = nil\n  def t6(x) = nil\n\
                \x20 def t7(x) = nil\n  def t8(x) = nil\n  def t9(x) = nil\nend\n\
                b = Box.new\nb.t1(:s)\nb.t2(:s)\nb.t3(\"x\")\nb.t4(\"x\")\nb.t5(\"x\")\n\
                b.t6(:s)\nb.t7(\"x\")\nb.t8(\"x\")\nb.t9(\"x\")\n";
    let msgs = atm_messages_with_sig("describe384", sig, src);
    let expected = |m: &str, label: &str, got: &str| {
        format!("argument type mismatch at parameter `x' of `{m}' on Box: expected {label}, got {got}")
    };
    assert_eq!(
        msgs,
        vec![
            expected("t1", "Integer | String | nil", ":s"),
            expected("t2", "Integer?", ":s"),
            expected("t3", "Array[\"a::b\"]", "\"x\""),
            expected("t4", "Array[singleton(MyClass::Sub)]", "\"x\""),
            expected("t5", "Array[:\"a::b\"]", "\"x\""),
            expected("t6", "Float | Integer | String | nil", ":s"),
            expected("t7", "Array[\"::x\"]", "\"x\""),
            expected("t8", "Array[{ a: Integer }]", "\"x\""),
            expected("t9", "Array[Integer | String | nil]", "\"x\""),
        ]
    );
}

/// rigor-rs#817 rows 2–4: a NAMESPACED receiver's signature is read over the
/// qualified registry (the short-key tables key `A::B` by its leaf). Each
/// FIRE message is the live reference's output (`harness/probe.py --dir`);
/// the SILENT rows decline where the reference reads the receiver as
/// `Dynamic[top]` (an unresolvable superclass, a cyclic ancestry).
#[test]
fn issue_817_qualified_receiver_signatures() {
    let sig = "module A\n  class X\n  end\n  module B\n    def self.take: (X x) -> void\n  end\nend\n\
               module Digest\nend\n\
               class Digest::Zed\n  def self.t: (Class c) -> void\nend\n\
               module Bar\n  class String\n  end\n  class Box\n    def put: (String s) -> void\n  end\nend\n\
               module R\n  class Base\n    def go: (Integer y) -> void\n    alias run go\n  end\n\
               \x20 class Sub < Base\n  end\nend\n\
               module U\n  class Sub < Missing\n    def go: (Integer y) -> void\n  end\nend\n\
               module Cyc\n  class A < B\n    def go: (Integer y) -> void\n  end\n  class B < A\n  end\nend\n";
    let src = b"A::B.take(1)\nDigest::Zed.t(1)\nBar::Box.new.put(1)\nR::Sub.new.run(\"s\")\n\
                U::Sub.new.go(\"s\")\nCyc::A.new.go(\"s\")\n";
    assert_eq!(
        atm_messages_with_sig("issue817", sig, src),
        vec![
            "argument type mismatch at parameter `x' of `take' on A::B: expected A::X, got 1",
            "argument type mismatch at parameter `c' of `t' on Digest::Zed: expected Class, got 1",
            "argument type mismatch at parameter `s' of `put' on Bar::Box: expected Bar::String, got 1",
            "argument type mismatch at parameter `y' of `run' on R::Sub: expected Integer, got \"s\"",
        ]
    );
}

/// rigor-rs#817 review: a name project `sig/` only REFERENCES is a synthesized
/// stub, and the reference trusts no inherited signature on it
/// (`unauthoritative_inherited_signature?` via `synthesized_stub_receiver?`):
/// `Object#open` / `Kernel#load` / `Object#is_a?` must not decide a call on a
/// Ruby-only `App::Config` (nor the toplevel `Config` twin). The control is a
/// DECLARED member-less sig class, which keeps its inherited signatures.
#[test]
fn issue_817_synthesized_stub_receiver_trusts_no_inherited_signature() {
    let sig = "module App\n  class User\n    def config: () -> App::Config\n  end\n\
               \x20 class Svc\n  end\nend\n\
               class TUser\n  def config: () -> Config\nend\n";
    let src = b"module App\n  class Config\n    def open(name) = name\n  end\nend\n\
                class Config\n  def open(name) = name\nend\n\
                App::Config.new.open(1)\nApp::User.new.config.open(1)\nApp::Config.new.is_a?(1)\n\
                Config.new.open(1)\nApp::Svc.new.load(1)\n";
    assert_eq!(
        atm_messages_with_sig("issue817stub", sig, src),
        vec!["argument type mismatch at parameter `filename' of `load' on App::Svc: expected String, got 1"]
    );
}

/// rigor-rs#492 (upstream #2013) — a `define_method` / `alias` / `attr_*`
/// after the parent's `def` gives the name a visibility the walk cannot
/// read, so the override's inherited visibility is not provable and the
/// reference stays silent. Probed identical on the oracle for each row.
#[test]
fn issue_492_override_silent_when_parent_def_replaced() {
    let silent = [
        // `attr_reader` in a reopening supersedes the def-node slot.
        b"class B\n  private def foo = 1\nend\n\nclass B\n  attr_reader :foo\nend\n\nclass S < B\n  protected\n  def foo = 3\nend\n" as &[u8],
        // …and in the same body.
        b"class B\n  private def foo = 1\n  attr_reader :foo\nend\n\nclass S < B\n  protected\n  def foo = 3\nend\n",
        // `define_method` in a reopening contests the visibility slot.
        b"class B\n  def foo = 1\nend\n\nclass B\n  define_method(:foo) { 2 }\nend\n\nclass S < B\n  protected\n  def foo = 3\nend\n",
        // …under a condition too (the upstream #2013 spec row).
        b"class P\n  def x = 1\nend\n\nclass K < P\n  private def x = 2\n  define_method(:x) { 3 } if ENV[\"X\"]\nend\n",
        // `alias` in a reopening (already silent on master).
        b"class B\n  def bar = 1\n  private def foo = 1\nend\n\nclass B\n  alias foo bar\nend\n\nclass S < B\n  protected\n  def foo = 3\nend\n",
    ];
    for src in silent {
        let diags = override_vis(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
}

/// Upstream #2013's control rows — a `private :x` after the replacer SETTLES
/// the slot, so the reduction still reports; and a bare `private def` with
/// no replacer fires as before.
#[test]
fn issue_492_override_fires_when_later_visibility_settles() {
    let src = b"class P\n  def x = 1\nend\n\nclass K < P\n  private def x = 2\nend\n\nclass L < P\n  private def x = 2\n  define_method(:x) { 3 }\n  private :x\nend\n";
    let diags = override_vis(src);
    assert_eq!(diags.len(), 2, "expected K and L to report, got {diags:?}");
    assert!(diags.iter().all(|d| d.message.contains("public to private")));
}

/// rigor-rs#492 (upstream #2013) — a `define_method` or `alias` in a SIBLING
/// file contests the slot either file order (the replaced mark survives the
/// project fold); the override lint declines. Already matched on master —
/// kept as a must-stay-silent control.
#[test]
fn issue_492_override_silent_cross_file_replacer() {
    let p = b"class P\n  def x = 1\nend\n" as &[u8];
    let private_def = b"class K < P\n  private def x = 2\nend\n" as &[u8];
    let define = b"class K < P\n  define_method(:x) { 3 }\nend\n" as &[u8];
    assert!(override_vis_project(&[p, private_def, define], 1).is_empty());
    assert!(override_vis_project(&[p, define, private_def], 2).is_empty());
}

/// rigor-rs#492 — a block (or any interpolation) inside a HEREDOC reads the
/// env at the closure, not the end-of-file env: the heredoc body lies
/// outside its statement's span, so `check_env_at` used to hand the site
/// the flat env and leak a later write in. Probed on the oracle.
#[test]
fn issue_492_heredoc_interpolation_reads_env_at_closure() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    // The issue's row — a block inside the interpolation.
    assert!(undefined(b"y = \"s\"\nx = <<~EOS\n  #{[1].map { y.upcase }}\nEOS\ny = 1\n").is_empty());
    // The same with a bare interpolated call.
    assert!(undefined(b"y = \"s\"\nx = <<~EOS\n  #{y.upcase}\nEOS\ny = 1\n").is_empty());
    // The reverse leak: the env AT the interpolation holds `1`, and a later
    // write must not reach back (the oracle fires `for 1` here).
    assert_eq!(
        undefined(b"y = 1\nx = <<~EOS\n  #{y.upcase}\nEOS\ny = \"s\"\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    // Controls: a real use after the rebind still fires …
    assert_eq!(
        undefined(b"y = \"s\"\nx = <<~EOS\n  #{[1].map { y.upcase }}\nEOS\ny = 1\ny.upcase\n"),
        vec!["undefined method `upcase' for 1".to_string()]
    );
    // …and the parenthesised-group form stays silent (already matched).
    assert!(
        undefined(b"y = \"s\"\nx = (y = \"s\"; <<~EOS\n  #{y.upcase}\nEOS\n)\ny = 1\n").is_empty()
    );
}

/// rigor-rs#681, review round 1 — the loop-pass entry edge narrows predicate
/// subjects through `predicate_edge_locals` + `dead_subject_type`, and every
/// shape the reference CANNOT narrow must keep the subject's binding: an
/// unresolved or project-only class (`narrow_class` answers `untyped`, never
/// `Bot`, on an `:unknown` ordering — `declines_bot?`, narrowing.rb:3651),
/// `eql?`/`equal?` (absent from `simple_dispatch_name?`), a `==` peer that is
/// not a literal NODE (`static_literal_type` reads no local), and a `==`
/// literal whose domain is not all trusted literals
/// (`finite_trusted_literal_domain?` — a Float member keeps the whole
/// union). Every row silent on BOTH engines; each was a false positive on
/// the first cut.
#[test]
fn issue_681_loop_entry_narrowing_stays_silent_on_unnarrowable_predicates() {
    for src in [
        // Class the index cannot resolve → `untyped`, not `Bot`.
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Unresolved); x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Unresolved); x = y; end\nx.zz\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nuntil y.is_a?(Unresolved); x = y; end\nx.upcase\n"[..],
        // A project class is unknown to the RBS ordering the same way.
        &b"class Bar; end\ny = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Bar); x = y; end\nx.upcase\n"[..],
        &b"class Bar; end\ny = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Bar); x = y; end\nx.zz\n"[..],
        // `C === local` mints `Isa` for ANY static constant receiver; an
        // undeclared, project-only or namespaced name answers `untyped`.
        &b"class Bar; end\ny = gets ? 1 : \"s\"\nx = 0\nwhile Bar === y; x = y; end\nx.upcase\n"[..],
        &b"class Bar; end\ny = gets ? 1 : \"s\"\nx = 0\nwhile Bar === y; x = y; end\nx.zz\n"[..],
        &b"module Mo; end\ny = gets ? 1 : \"s\"\nx = 0\nwhile Mo === y; x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile Foo === y; x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile Foo === y; x = y; end\nx.zz\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile Foo::Bar === y; x = y; end\nx.upcase\n"[..],
        &b"FOO = 5\ny = gets ? 1 : \"s\"\nx = 0\nwhile FOO === y; x = y; end\nx.upcase\n"[..],
        // `eql?`/`equal?` narrow nothing on either edge.
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.eql?(1); x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.equal?(1); x = y; end\nx.upcase\n"[..],
        // `==` declines when the peer is a pinned LOCAL (not a literal
        // node) …
        &b"y = gets ? 1 : \"s\"\nz = 1\nx = 0\nwhile y == z; x = y; end\nx.upcase\n"[..],
        // … or a Float literal …
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y == 2.0; x = y; end\nx.upcase\n"[..],
        // … or the domain holds an untrusted member (`1 | 2.0` under
        // `== 1`: `1.0 == 1` can be true, so `2.0` survives).
        &b"y = gets ? 1 : 2.0\nx = 0\nwhile y == 1; x = y; end\nx.nan?\n"[..],
        // v0.5.1 argument floor: `Integer === y` in an `until` predicate
        // floors `y` through the call, making the later read silent at
        // v0.5.1. Disclosed coverage loss at the v0.4.9 pin, which still
        // fires `call.undefined-method@4:3 [error] undefined method `zz'
        // for "s" | 0`.
        &b"y = gets ? 1 : \"s\"\nx = 0\nuntil Integer === y; x = y; end\nx.zz\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#681 — the must-still-fire controls beside the silent rows: the
/// entry edge narrows where the reference narrows (`is_a?`/`kind_of?` /
/// `instance_of?` on a resolvable class, `C === local`, `==`/`!=` against a
/// trusted literal on a finite domain, `nil?`, `!`), and nowhere wider.
/// Messages probed on the oracle at the pin.
#[test]
fn issue_681_loop_entry_narrowing_keeps_firing() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for (src, expect) in [
        // The issue's rows.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer); x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0 | 1",
        ),
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y == 1; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0 | 1",
        ),
        // Message drift: the v0.4.9 pin fires the same key/position with
        // `for 0 | 1`; the port reports `for 0 | 1 | Integer` (disclosed).
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile Integer === y; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0 | 1 | Integer",
        ),
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y != 1; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for \"s\" | 0",
        ),
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y == \"s\"; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for \"s\" | 0",
        ),
        // `eql?` narrows nothing — the whole union survives and still fires.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.eql?(1); x = y; end\nx.zz\n"[..],
            "undefined method `zz' for \"s\" | 0 | 1",
        ),
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y == z; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for \"s\" | 0 | 1",
        ),
        // A Float member keeps the whole domain (untrusted literal domain).
        (
            &b"y = gets ? 1 : 2.0\nx = 0\nwhile y == 1; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0 | 1 | 2.0",
        ),
        // `instance_of?` is exempt from `declines_bot?`: the exact-class
        // test narrows to `Bot` even for an unresolvable class — the
        // reference fires `for 0` on this row.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.instance_of?(Unresolved); x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0",
        ),
        // `nil` is a singleton literal — `== nil` on `1 | "s"` leaves `Bot`,
        // so `x` converges to `0`.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y == nil; x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0",
        ),
    ] {
        let diags = undefined(src);
        assert_eq!(
            diags,
            vec![expect.to_string()],
            "row {:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#681, review round 2 — the loop-entry edge applies EVERY
/// conjunct's op per subject in order (`predicate_edge_locals_ordered`),
/// matching the reference's left-to-right scope chaining: a second `is_a?`
/// on the same local narrows the FIRST narrowing's result, so
/// `is_a?(Integer) && is_a?(Unresolved)` ends `untyped`, not `Integer`.
/// Every silent row verified on both engines.
#[test]
fn issue_681_loop_entry_conjuncts_chain_silently_on_unknown_class() {
    for src in [
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer) && y.is_a?(Unresolved); x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer) && y.is_a?(Unresolved); x = y; end\nx.zz\n"[..],
        &b"class Bar; end\ny = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer) && y.is_a?(Bar); x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer) && Foo === y; x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y == 1 && y.is_a?(Unresolved); x = y; end\nx.upcase\n"[..],
        // Reversed order is silent the same way (`untyped` keeps the
        // decline side under a known-class `is_a?`).
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Unresolved) && y.is_a?(Integer); x = y; end\nx.upcase\n"[..],
        &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Unresolved) && y.is_a?(Integer); x = y; end\nx.zz\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#681, review round 2 — the ordered chain's controls: a second
/// RESOLVABLE conjunct still narrows (`Comparable` is a module — the
/// `untyped` guard resolves through the qualified registry, not
/// `class_id`), and disjoint known-class conjuncts still reach `Bot`.
#[test]
fn issue_681_loop_entry_conjuncts_keep_firing() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for (src, expect) in [
        // `1` survives `is_a?(Comparable)` — Integer includes it.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer) && y.is_a?(Comparable); x = y; end\nx.upcase\n"[..],
            "undefined method `upcase' for 0 | 1",
        ),
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(Integer) && y.is_a?(Comparable); x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0 | 1",
        ),
        // Disjoint known classes chain to `Bot`.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nwhile y.is_a?(String) && y.is_a?(Integer); x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0",
        ),
        // A module asked directly still narrows.
        (
            &b"y = gets ? 1 : \"s\"\nx = 0\nuntil y.is_a?(Comparable); x = y; end\nx.zz\n"[..],
            "undefined method `zz' for 0",
        ),
    ] {
        let diags = undefined(src);
        assert_eq!(
            diags,
            vec![expect.to_string()],
            "row {:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#820 — parenthesised SUBJECT reads are unread upstream:
/// `analyse`'s gates (`receiver_slot`, `analyse_nil_predicate`,
/// `analyse_class_predicate`, `comparison_local_literal`,
/// `equality_local_literal`) match `LocalVariableReadNode`-class operands,
/// so a `ParenthesesNode` receiver or operand narrows nothing — the
/// carrier keeps BOTH edges (`(x).is_a?(C)`, `C === (x)`, `(x).nil?`,
/// `(x) < 2`, `(x) =~ /re/`, `case (x)` all fire inside and out). A
/// paren'd `&.` receiver declines the whole call — upstream never reaches
/// the `nil&.m` fold — while a provably-nil UNparen'd `x&.m` receiver
/// still dies on the truthy edge. `x&.nil?` narrows like `x.nil?`
/// upstream (`analyse_nil_predicate` has no `safe_navigation?` decline):
/// the truthy edge binds `x` to nil, the falsey edge to non-nil — the
/// `dead.folded` fill must carry that `NilQ` subject or the port emits
/// inside a folded-dead arm where the reference's edge scope is `Bot`.
///
/// Rows oracle-measured at pin `bbea1bac` (fresh-dir probes): each entry
/// is `(source, expected undefined-method messages in order)`.
#[test]
fn issue_820_parenthesised_subject_matrix() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for (src, expect) in [
        // `(x)` receiver / operand — both edges keep the carrier.
        (
            &b"x = \"s\"\nif (x).is_a?(Integer)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for \"s\"",
                "undefined method `foo_b' for \"s\"",
            ],
        ),
        (
            &b"x = \"s\"\nif Integer === (x)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for \"s\"",
                "undefined method `foo_b' for \"s\"",
            ],
        ),
        (
            &b"x = \"s\"\nif (x).nil?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for \"s\"",
                "undefined method `foo_b' for \"s\"",
            ],
        ),
        (
            &b"x = \"s\"\nif ((x)).is_a?(Integer)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for \"s\"",
                "undefined method `foo_b' for \"s\"",
            ],
        ),
        (
            &b"x = \"s\"\nif (x) =~ /s/\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for \"s\"",
                "undefined method `foo_b' for \"s\"",
            ],
        ),
        (
            &b"x = 1\nif (x) < 2\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for 1",
                "undefined method `foo_b' for 1",
            ],
        ),
        (
            &b"x = \"s\"\nif nil == (x)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for \"s\"",
                "undefined method `foo_b' for \"s\"",
            ],
        ),
        (
            &b"x = \"s\"\ncase (x)\nwhen Integer\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_b' for \"s\""],
        ),
        (
            &b"x = 1\nwhile (x) < 2\n  break\nend\nx.frob\n"[..],
            vec!["undefined method `frob' for 1"],
        ),
        // `x&.m` — `safe_navigation_call_type`: a provably-nil carrier
        // still dies on the truthy edge; a paren'd receiver keeps both.
        (
            &b"x = nil\nif (x)&.frozen?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for nil",
                "undefined method `foo_b' for nil",
            ],
        ),
        (
            &b"x = [nil].first\nif (x)&.is_a?(Integer)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for nil",
                "undefined method `foo_b' for nil",
            ],
        ),
        (
            &b"x = [nil].first\nif x&.is_a?((Integer))\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_b' for nil"],
        ),
        (
            &b"x = [nil].first\nif (x)&.empty?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for nil",
                "undefined method `foo_b' for nil",
            ],
        ),
        // `x&.nil?` narrows like `x.nil?` — truthy binds nil, falsey
        // non-nil (a nil carrier Bots the falsey arm).
        (
            &b"x = nil\nif x&.nil?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_a' for nil"],
        ),
        (
            &b"x = \"s\"\nif x&.nil?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_b' for \"s\""],
        ),
        (
            &b"x = nil\nif (x)&.nil?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec![
                "undefined method `foo_a' for nil",
                "undefined method `foo_b' for nil",
            ],
        ),
        // `!(x)` — predicate-position parens DO read (`analyse` recurses
        // into them): the `nil` carrier dies on the truthy edge.
        (
            &b"x = nil\nif !(x)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_a' for nil"],
        ),
        // Must-still-narrow controls: the unparen'd spellings decide.
        (
            &b"x = \"s\"\nif x.is_a?(Integer)\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_b' for \"s\""],
        ),
        (
            &b"x = \"s\"\nif x.nil?\n  x.foo_a\nelse\n  x.foo_b\nend\n"[..],
            vec!["undefined method `foo_b' for \"s\""],
        ),
        // The `empty?` falsy edge narrows only a `Nominal[Array]` carrier
        // (`analyse_array_emptiness_predicate`) — resolved through the
        // CORE index (`source.class_name_for_id` answers `None` for a
        // core-range `ClassId`; review-blocker row, rigor-rs#820).
        (
            &b"x = ENV.keys\nif x.empty? || rand > 0.5\n  x.foo_a\nend\n"[..],
            vec![],
        ),
        (
            &b"x = Dir.glob(\"*\")\nx.frob if x.empty? || x.size > 3\n"[..],
            vec![],
        ),
        (
            &b"x = [1, 2].shuffle\nuntil x.empty?\n  break\nend\nx.frob\n"[..],
            vec![],
        ),
    ] {
        let diags = undefined(src);
        let expect: Vec<String> = expect.iter().map(|s| s.to_string()).collect();
        assert_eq!(diags, expect, "row {:?}", String::from_utf8_lossy(src));
    }
}

/// rigor-rs#862 — `x&.m` re-admits the skipped-call nil
/// (`safe_navigation_call_type`, `expression_typer.rb:2042`): the call
/// dispatches on the nil-stripped receiver and unions `nil` back in, so a
/// chained `.zzz` on `s&.[](0)` reads `1 | nil` and stays silent where the
/// bare `1` fragment used to witness `undefined method 'zzz' for 1`. A
/// LITERAL `nil&.m` is the statically-skipped call (folds `nil` — the chain
/// still witnesses `for nil`); an INFERRED exactly-nil receiver keeps the
/// plain pipeline, matching the port's own `nil.m` fold gap. The compound
/// `&.` write unions the nil in too (`with_compound_write_safe_nav`).
///
/// Rows oracle-measured at pin `bbea1bac` (fresh-dir probes): each entry is
/// `(source, expected undefined-method messages in order)`.
#[test]
fn issue_862_safe_navigation_nil_arm() {
    let undefined = |src: &[u8]| -> Vec<String> {
        run(src)
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for (src, expect) in [
        // The issue's headline rows: `s&.[](0)` is `1 | nil` upstream, not `1`.
        (
            &b"s = c ? [1] : nil\ns&.[](0).zzz\n"[..],
            vec![],
        ),
        (
            &b"u = c ? [1] : (c ? [2] : nil)\nu&.[](0).zzz\n"[..],
            vec![],
        ),
        (
            &b"x = c ? \"s\" : nil\nx&.upcase.frobnicate\n"[..],
            vec![],
        ),
        // Non-nil receiver: `non_nil == receiver` ⇒ no phantom nil — the
        // chain keeps witnessing exactly as a plain call does.
        (
            &b"x = \"s\"\nx&.upcase.frobnicate\n"[..],
            vec!["undefined method `frobnicate' for \"S\""],
        ),
        // A LITERAL `nil&.m` folds to nil — the chain witnesses `for nil`.
        (
            &b"nil&.to_s.frobnicate\n"[..],
            vec!["undefined method `frobnicate' for nil"],
        ),
        // `x&.m` itself never fires the union rule either
        // (`union_undefined_method_diagnostic` declines on
        // `safe_navigation?` AND on the nil arm).
        (
            &b"x = c ? 1 : nil\nx&.nonexistent_zz\n"[..],
            vec![],
        ),
        // `recv&.attr ||= v` — the skipped write's nil unions in
        // (`with_compound_write_safe_nav`), same nil-arm drop.
        (
            &b"h = c ? {a: 1} : nil\nx = h&.a ||= \"s\"\nx.zzz\n"[..],
            vec![],
        ),
        // Must-still-fire controls: the same chains WITHOUT `&.` keep the
        // reference's firings — `s = c ? [1] : nil; s[0]` stays silent
        // upstream too (union receiver), but a non-nil carrier fires.
        (
            &b"s = c ? [1] : [2]\ns[0].zzz\n"[..],
            vec!["undefined method `zzz' for 1 | 2"],
        ),
        (
            &b"x = \"s\"\nx.upcase.frobnicate\n"[..],
            vec!["undefined method `frobnicate' for \"S\""],
        ),
    ] {
        let diags = undefined(src);
        let expect: Vec<String> = expect.iter().map(|s| s.to_string()).collect();
        assert_eq!(diags, expect, "row {:?}", String::from_utf8_lossy(src));
    }
}

// -- rigor-rs#891: Logical operand writes + sigilled write binding -------

/// `call.undefined-method` messages for `src` (the `#891` probe rows' rule).
fn undefined_891(src: &str) -> Vec<String> {
    run(src.as_bytes())
        .into_iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .map(|d| d.message)
        .collect()
}

#[test]
fn logical_left_operand_write_witnesses_downstream_call() {
    // rigor-rs#891, oracle-probed: `eval_and_or`'s LEFT operand always
    // runs, so a write directly in it binds in the continuation —
    // `x = (v = 1) || 2` reads `v : 1`, and the `or`-statement's left
    // write (`(x = [1]) or [2]`) binds `x : [1]`.
    assert_eq!(
        undefined_891("x = (v = 1) || 2\nv.zzz\n"),
        vec!["undefined method `zzz' for 1"]
    );
    assert_eq!(
        undefined_891("x = [1] or [2]\nx.zzz\n"),
        vec!["undefined method `zzz' for [1]"]
    );
    // The RIGHT operand's writes stay declined: the reference
    // nil-injects them (`v : 2 | nil`), and a receiver with a nil arm
    // never fires `call.undefined-method` — every row is
    // reference-silent.
    for src in [
        "x = 1 or (v = 2)\nv.zzz\n",
        "false or (v = 2)\nv.zzz\n",
        "c = nil\nc or (v = 2)\nv.zzz\n",
        "x = 1 || (v = 2)\nv.zzz\n",
        "x = [1] || (v = 2)\nv.zzz\n",
        "x = [1] or (a = 2; raise \"e\")\na.zzz\n",
    ] {
        assert_eq!(undefined_891(src), Vec::<String>::new(), "{src:?}");
    }
}

#[test]
fn straight_line_sigilled_writes_bind_the_check_env() {
    // rigor-rs#891, oracle-probed: a straight-line `@x = v` / `$g = v` /
    // `@@c = v` binds the flat env (`Scope#ivar`/`cvar`/`global`), so the
    // read side fires exactly as the reference does — including a
    // Logical-valued write and a rebind keeping the last value.
    for (src, msg) in [
        ("@x = 1 || 2\n@x.zzz\n", "undefined method `zzz' for 1"),
        ("$x = 1 || 2\n$x.zzz\n", "undefined method `zzz' for 1"),
        ("@@x = 1 || 2\n@@x.zzz\n", "undefined method `zzz' for 1"),
        ("@x = \"s\"\n@x.zzz\n", "undefined method `zzz' for \"s\""),
        ("$x = \"s\"\n$x.zzz\n", "undefined method `zzz' for \"s\""),
        ("@@x = \"s\"\n@@x.zzz\n", "undefined method `zzz' for \"s\""),
        ("@x = \"s\"; @x = 1\n@x.zzz\n", "undefined method `zzz' for 1"),
        ("@x = \"s\"\nx = (@x = 1) || 2\n@x.zzz\n", "undefined method `zzz' for 1"),
    ] {
        assert_eq!(undefined_891(src), vec![msg.to_string()], "{src:?}");
    }
    // A write at a position its statement does not run unconditionally
    // declines — the reference joins the arms (`"s" | 1`), which the flat
    // env declines instead. A conditional IVAR row is reference-silent
    // too; the `$g` variant fires on the reference and stays a filed
    // coverage loss.
    for src in [
        "@x = \"s\" if c\n@x.zzz\n",
        "@x = \"s\"\nif c\n  @x = 1\nend\n@x.zzz\n",
        "@x = \"s\"\ncase c\nwhen 1 then @x = 1\nend\n@x.zzz\n",
    ] {
        assert_eq!(undefined_891(src), Vec::<String>::new(), "{src:?}");
    }
    // S12 write-back: a non-escaping block's ivar rebind joins the seed.
    // Oracle-probed: `"s" | 1`.
    assert_eq!(
        undefined_891("@x = \"s\"\n[1].each { @x = 1 }\n@x.zzz\n"),
        vec!["undefined method `zzz' for \"s\" | 1"]
    );
    // Must-still-fire controls: the stale-binding widen must not reach a
    // write the dead set proves never ran, an inert (`defined?`)
    // operand, a nested `def` body, or the loop fixpoint's joined ivar.
    assert_eq!(
        undefined_891("@x = \"s\"\nif false\n  @x = 1\nend\n@x.zzz\n"),
        vec!["undefined method `zzz' for \"s\""]
    );
    assert_eq!(
        undefined_891("@x = \"s\"\nif true\n  @x = 1\nend\n@x.zzz\n"),
        vec!["undefined method `zzz' for 1"]
    );
    assert_eq!(
        undefined_891("@x = \"s\"\ny = defined?(@x = 1)\n@x.zzz\n"),
        vec!["undefined method `zzz' for \"s\""]
    );
    assert_eq!(
        undefined_891("@x = \"s\"\ndef f\n  @x = 1\nend\n@x.zzz\n"),
        vec!["undefined method `zzz' for \"s\""]
    );
    assert_eq!(
        undefined_891("@x = \"s\"\nwhile c\n  @x = 1\nend\n@x.zzz\n"),
        vec!["undefined method `zzz' for \"s\" | 1"]
    );
    // A call between write and read keeps the binding (the reference
    // resets only NARROWED ivars, never a plain binding).
    assert_eq!(
        undefined_891("@x = \"s\"\nputs 1\n@x.zzz\n"),
        vec!["undefined method `zzz' for \"s\""]
    );
    // A sigilled op/and/or write the port cannot fold widens the name —
    // the reference folds `1 + 1` to `2`; the port declines.
    for src in [
        "@n = 1\n@n += 1\n@n.zzz\n",
        "$n = 1\n$n ||= 5\n$n.zzz\n",
        "@@n = 1\n@@n += 1\n@@n.zzz\n",
    ] {
        assert_eq!(undefined_891(src), Vec::<String>::new(), "{src:?}");
    }
    // An unbound sigilled read stays `untyped` (never guess).
    assert_eq!(undefined_891("@y.zzz\n"), Vec::<String>::new());
}

/// rigor-rs#972 — a receiver read inside a top-level retrying `begin` reads
/// the retry edge's widened entry on the reference (`eval_retried_begin`): a
/// write the body makes later, a retrying clause's write, or one on an
/// exclusive sibling path reaches it, and the port declines it. Each row is
/// reference-silent; master fired `undefined-method` on the entry carrier.
#[test]
fn retry_edge_writes_decline_reads_inside_the_begin() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for src in [
        "h = {a: 1}; begin; h.zark; rescue; h[:b] = 2; retry; end\n",
        "h = {a: 1}; begin; h.zark; rescue; h = {b: 2}; retry; end\n",
        "c = [1]; begin; c.nope; rescue; c << 2; retry; end\n",
        "c = [1]; begin; begin; c.nope; rescue; c = [2]; retry; end; rescue; c = [3]; retry; end\n",
        "c = [1]; begin; c.nope; c = [2]; rescue; retry; end\n",
        "c = [1]; begin; c.nope; c << 2; rescue; retry; end\n",
        "c = [1]; begin; raise; rescue; c.nope; c << 2; retry; end\n",
        "c = [1]; begin; raise; rescue; c = [2]; retry; else; c.nope; end\n",
        "c = [1]; begin; c.nope; rescue ArgumentError; c << 2; retry; rescue; c = [5]; end\n",
        "c = [1]; begin; if rand > 0; c.nope; end; rescue; c = [2]; retry; end\n",
        "c = [1]; [1].each { begin; c.nope; rescue; c << 2; retry; end }\n",
        "c = [1]; f = -> { begin; c.nope; rescue; c << 2; retry; end }\n",
        "c = [1]; while rand > 0; begin; c.nope; rescue; c << 2; retry; end; end\n",
        "c = [1]; begin; c.nope; rescue; c << 2; retry if rand > 0; end\n",
        "h = {a: \"s\"}; begin; h[:a].zork; rescue; h[:a] = 1; retry; end\n",
        // v0.5.1 Phase 2.4: the bare `c.nope` floors `c` in the retrying
        // begin, so the entry witness is retracted (v0.4.9 fired these).
        "c = [1]; begin; c.nope; rescue; retry; end\n",
        "c = [1]; begin; c.nope; rescue => e; retry; end\n",
        "c = [1]; d = [1]; begin; c.nope; rescue; d << 2; retry; end\n",
        "c = [1]; begin; c.nope; rescue ArgumentError; retry; rescue; c = [5]; end\n",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src:?}");
    }
    // Controls the reference still fires: no edge write to the local, a
    // non-retrying clause's write, a fresh rebind earlier in the same
    // sequence, and a body mutation that runs before the read.
    for (src, msg) in [
        ("c = [1]; begin; c.nope; rescue; c << 2; end\n", "for [1]"),
        ("c = [1]; begin; c = [2]; c.nope; rescue; c = [3]; retry; end\n", "for [2]"),
        ("c = [1]; begin; raise; rescue; c = [2]; c.nope; retry; end\n", "for [2]"),
        ("c = [1]; [1].each { begin; c = [2]; c.nope; rescue; retry; end }\n", "for [2]"),
        (
            "c = [1]; begin; c << 2; c.nope; rescue; retry; end\n",
            "for Array[1 | Dynamic[top] | Integer]",
        ),
    ] {
        let got = undefined(src);
        assert_eq!(got.len(), 1, "{src:?}: {got:?}");
        assert!(got[0].ends_with(msg), "{src:?}: {got:?}");
    }
}

/// rigor-rs#987 — inside a retrying `begin`, a local or ivar derived from a
/// local the edge reaches (`d = c`, `@iv = c`, `d = c.first`, `e = d`) reads
/// the widened entry on the oracle, and so does a local or ivar an index write
/// stores through on the edge (`d[0] = 9`): the re-run pushes the entry to the
/// envelope pass. Both decline, and the index-written local also widens past
/// the `begin`.
#[test]
fn retry_edge_derived_and_index_writes_decline() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for src in [
        "c = [1]; begin; d = c; d.nope; rescue; c << 2; retry; end\n",
        "c = [1]; begin; @iv = c; @iv.nope; rescue; c << 2; retry; end\n",
        "d = [1]; begin; c = d; c.nope; rescue; d << 2; retry; end\n",
        "c = [1]; begin; d = c; e = d; e.nope; rescue; c << 2; retry; end\n",
        "c = [1]; begin; d = c.first; d.nope; rescue; c << 2; retry; end\n",
        "c = [1]; begin; d = c.dup; d.nope; rescue; c << 2; retry; end\n",
        "c = [1]; begin; foo; rescue; c << 2; retry; else; d = c; d.nope; end\n",
        "d = [\"a\"]; begin; d[0] = 9; d.zork; rescue; retry; end\n",
        "d = [\"a\"]; begin; raise; rescue; d[0] = 9; d.zork; retry; end\n",
        "d = [\"a\"]; begin; d.[]=(0, 9); d.zork; rescue; retry; end\n",
        "d = [\"a\"]; begin; d[0] ||= 9; d.zork; rescue; retry; end\n",
        "h = {a: 1}; begin; h[:b] = \"s\"; h.zork; rescue; retry; end\n",
        "h = {a: 1}; begin; h.store(:b, \"s\"); h.zork; rescue; retry; end\n",
        "@d = [\"a\"]; begin; @d[0] = 9; @d.zork; rescue; retry; end\n",
        "d = [\"a\"]; begin; d[0] = 9; rescue; retry; end; d.zork\n",
        "h = {a: 1}; begin; h[:b] = \"s\"; rescue; retry; end; h.zork\n",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src:?}");
    }
    // Controls the reference still fires: no edge write to the derived
    // local's source, a fresh rebind after the derived write, in-order
    // derivation from a mutation that ran first, and a rebind past the
    // index-written `begin`.
    for (src, msg) in [
        ("c = [1]; begin; d = c; d.nope; rescue; retry; end\n", "for [1]"),
        ("c = [1]; begin; d = c; d = [7]; d.nope; rescue; c << 2; retry; end\n", "for [7]"),
        (
            "c = [1]; begin; c << 2; d = c; d.nope; rescue; retry; end\n",
            "for Array[1 | Dynamic[top] | Integer]",
        ),
        ("d = [\"a\"]; begin; d[0] = 9; rescue; retry; end; d = [5]; d.zork\n", "for [5]"),
    ] {
        let got = undefined(src);
        assert_eq!(got.len(), 1, "{src:?}: {got:?}");
        assert!(got[0].ends_with(msg), "{src:?}: {got:?}");
    }
}

/// rigor-rs#1030 — a kill whose target the retry edge itself mutates does
/// not sever the edge when the kill's value can alias the mutated object:
/// `d = c` runs again on the retry, but `d << 2` already mutated the object
/// `c` both names share. Local, ivar, cvar and gvar targets all decline.
#[test]
fn retry_edge_mutation_of_kills_target_declines_aliased_write() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for src in [
        "c = [1]; begin; d = c; d.nope; rescue; d << 2; retry; end\n",
        "c = [1]; begin; @x = c; @x.nope; rescue; @x << 2; retry; end\n",
        "c = [1]; begin; @@q = c; @@q.nope; rescue; @@q << 2; retry; end\n",
        "c = [1]; begin; $g = c; $g.nope; rescue; $g << 2; retry; end\n",
        "c = [1]; begin; d = c; d.nope; rescue; d[0] = 2; retry; end\n",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src:?}");
    }
    // Controls the reference still fires: a fresh literal is allocated again
    // on every pass, and an edge REBIND (rather than an in-place mutation)
    // does not mutate the object the kill's value aliases.
    for (src, msg) in [
        ("begin; d = [1]; d.nope; rescue; d << 2; retry; end\n", "for [1]"),
        ("begin; d = [1]; d.nope; rescue; d[0] = \"s\"; retry; end\n", "for [1]"),
        ("c = [1]; begin; d = c; d.nope; rescue; d = [2]; retry; end\n", "for [1]"),
    ] {
        let got = undefined(src);
        assert_eq!(got.len(), 1, "{src:?}: {got:?}");
        assert!(got[0].ends_with(msg), "{src:?}: {got:?}");
    }
}

/// rigor-rs#1031 — `eval_retried_begin` replay under the existing decline
/// overlay: a second in-order walk from the local/ivar-widened entry closes
/// post-begin derived copies (#999), T-level ivar self-rebinds (#1002) and
/// intra-holder derived writes (#1010). #1009 / sigilled ordering still ride
/// the span-keyed table (over-decline, the safe side).
#[test]
fn retried_begin_replay_matches_oracle_ordering() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for src in [
        "c = [1]; n = nil; begin; c[0] = \"s\"; n = c; rescue; retry; end; n.zork\n",
        "@iv = [4]; begin; foo; rescue; @iv.nope; @iv = @iv + [1]; retry; end\n",
        "x = nil; c = [1]; begin; d = [0]; p(d = c, d.nope); rescue; c << 2; retry; end\n",
        "x = nil; c = [1]; begin; d = [0]; (d = c) && d.nope; rescue; c << 2; retry; end\n",
        // PR #1040 review: interior reads must not see the post-begin last
        // write (ivar/cvar/gvar-only begins have empty `retry_edges`).
        "@x = 1; begin; @x.abs; @x = \"s\"; rescue; retry; end\n",
        "$g = 1; begin; $g.abs; $g = \"s\"; rescue; retry; end\n",
        "@@c = 1; begin; @@c.abs; @@c = \"s\"; rescue; retry; end\n",
        "@x = 1; begin; @x.abs; @x = \"s\"; c = 1; rescue; retry; end\n",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src:?}");
    }
    // Ensure write must not land on a body read (oracle `for [1]`).
    let src = "@x = [1]; begin; @x.nope; rescue; retry; ensure; @x = [2]; end\n";
    let got = undefined(src);
    assert_eq!(got.len(), 1, "{src:?}: {got:?}");
    assert!(got[0].ends_with("for [1]"), "{src:?}: {got:?}");
}

/// rigor-rs#1003 — the paths `declined_names`' dedup and the `kill_free`
/// precompute serve: nested retrying `begin`s decline the same local once,
/// a fresh rebind still kills the edge for the reads after it, and an
/// indexed-narrowing read declines with its carrier.
#[test]
fn retry_edge_nested_begins_and_kill_controls() {
    let undefined = |src: &str| -> Vec<String> {
        run(src.as_bytes())
            .into_iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .map(|d| d.message)
            .collect()
    };
    for src in [
        // Both `begin`s hold `v.nope` and both decline `v` — the dedup set
        // keeps one entry (oracle: silent).
        "c = [1]; begin; begin; v = c; v.nope; rescue; c << 2; retry; end; rescue; c << 3; retry; end\n",
        // An `h[k]` read mints a narrowing key; the edge's `h[k] =` write
        // declines the reads the key fed (oracle: silent).
        "h = {a: 1}; begin; x = h[:a]; x.nope; rescue; h[:a] = 9; retry; end\n",
    ] {
        assert_eq!(undefined(src), Vec::<String>::new(), "{src:?}");
    }
    // `v = [5]` is a real (non-derived) kill: the edge write reaches
    // `v.nope` before it but not `v.nada` after it (oracle: `for [5]`).
    let src = "c = [1]; begin; v = c; v.nope; v = [5]; v.nada; rescue; c << 2; retry; end\n";
    let got = undefined(src);
    assert_eq!(got.len(), 1, "{src:?}: {got:?}");
    assert!(got[0].ends_with("for [5]"), "{src:?}: {got:?}");
}

/// rigor-rs#1017 — a write in a rescue clause's exception-designator list
/// types the expression itself, but its resulting scope is discarded with
/// the designator evaluation on the reference: it does not rebind the local
/// in the clause body or in the post-`begin` continuation. The port used to
/// count it as an ordinary conditional write and widened the entry binding
/// to `Dynamic`, losing the post-`begin` witness.
#[test]
fn rescue_exception_designator_write_does_not_leak_to_continuation() {
    for src in [
        b"x = \"a\"; begin; raise; rescue (x = StandardError); end; x.w\n".as_slice(),
        b"x = \"a\"; if true; begin; raise; rescue (x = StandardError); end; end; x.w\n".as_slice(),
        b"x = \"a\"; begin; raise; rescue x = StandardError; end; x.w\n".as_slice(),
        b"x = \"a\"; begin; raise; rescue ArgumentError, (x = StandardError); end; x.w\n".as_slice(),
        // With no assignment in the rescue list, the ensure call still fires.
        b"x = \"a\"; begin; raise; rescue StandardError; ensure; x.w; end\n".as_slice(),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, "undefined method `w' for \"a\"");
        assert_eq!(diags[0].start_offset, src.iter().rposition(|&b| b == b'w').unwrap());
    }

    // The ensure mentions the name, so `ClauseWidening` still hides the
    // in-ensure call; v0.5.1 Phase 2.4 also floors `x` at that in-ensure
    // `x.w`, so the continuation call is silent (v0.4.9 reported it).
    assert!(run(b"x = \"a\"; begin; raise; rescue (x = StandardError); ensure; x.w; end; x.w\n").is_empty());

    // A real rescue-body rebind is not a discarded designator effect.
    assert!(run(b"x = \"a\"; begin; raise; rescue; x = StandardError; end; x.w\n").is_empty());
    assert!(run(b"x = \"a\"; begin; raise; rescue (x = StandardError); end; x.upcase\n").is_empty());

    // Phase 2.8 raise-edge recording drops the designator write from the
    // clause entry, so the pre-begin pin of x survives both dead writes and
    // the continuation call fires (matching the v0.5.1 oracle). A nested
    // begin's designator write is still a raise source of the outer begin,
    // which floors x before its rescue clause.
    let diags = run(b"x = \"a\"; begin; if false; x = 1; x = 2; end; raise; rescue (x = StandardError); end; x.w\n");
    assert_eq!(diags.len(), 2, "expected the dead-branch warning and the continuation call, got {diags:?}");
    assert_eq!(diags[0].rule_id, "flow.unreachable-branch");
    assert_eq!(diags[1].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[1].message, "undefined method `w' for \"a\"");
    assert!(run(b"x = \"a\"; begin; begin; raise; rescue (x = StandardError); end; rescue; x.upcase; end; x.w\n").is_empty());

    // A heredoc interpolation is a structural child of the construct even
    // when its bytes sit after `end`. Filtering the designator must not
    // restore the pre-begin pin over that write.
    assert!(run(
        b"x = \"a\"\nbegin\n  raise <<~TXT; rescue (x = StandardError); x.to_s; end\n    #{x = 1}\n  TXT\nx.w\n"
    )
    .is_empty());
    assert!(run(
        b"x = \"a\"\nbegin\n  raise\nrescue (x = StandardError)\nensure\n  puts <<~TXT; end\n    #{x = 1}\n  TXT\nx.odd?\n"
    )
    .is_empty());
    let diags = run(
        b"x = \"a\"\nbegin\n  raise <<~TXT; rescue (x = StandardError); x.to_s; end\n    no write\n  TXT\nx.w\n",
    );
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `w' for \"a\"");

    // The designator expression itself still evaluates in order: the write
    // is visible to a read later in that same expression on both engines.
    let diags = run(b"begin; raise; rescue (x = StandardError; x.w); end\n");
    assert_eq!(diags.len(), 1, "expected one diagnostic, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `w' for singleton(StandardError)");
}

// --- rigor-rs#666: project reopening of an RBS class keeps the singleton ---

/// A TOPLEVEL `class`/`module` decl of an RBS-toplevel name is a reopen of
/// `::name`, not a shadow: `class Integer; extend W` still resolves
/// `Integer` to `singleton(Integer)`, and `Integer.zzz` witnesses exactly
/// like the call-form `Integer.extend(W)`.
#[test]
fn reopened_rbs_class_still_witnesses_singleton() {
    // The issue's three repros — a class-body `extend` on an RBS class or
    // module must not silence `Class.zzz`.
    for src in [
        &b"module W0; def d; end; end\nclass Integer; extend W0; end\nInteger.zzz\n"[..],
        &b"module W0; def d; end; end\nmodule Comparable; extend W0; end\nComparable.zzz\n"[..],
        &b"module W0; def d; end; end\nmodule String; extend W0; end\nString.zzz\n"[..],
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert!(diags[0].message.contains("for singleton("), "{}", diags[0].message);
    }
    // Must-still-fire control: the call-form `Integer.extend(W0)` row.
    let diags = run(b"module W0; def d; end; end\nInteger.extend(W0)\nInteger.zzz\n");
    assert_eq!(diags.len(), 1);
    assert_eq!(
        diags[0].message,
        "undefined method `zzz' for singleton(Integer)"
    );
    // A bare reopen too: `class Integer; end` is `::Integer` itself.
    let diags = run(b"class Integer; end\nInteger.zzz\n");
    assert_eq!(diags.len(), 1);
    assert_eq!(
        diags[0].message,
        "undefined method `zzz' for singleton(Integer)"
    );
}

/// The silencers the reopen needs so a project contribution keeps answering:
/// a singleton-side `def` (own / superclass chain / `class <<` /
/// `def C.x` / `instance_eval` / `define_singleton_method`), and an
/// `include`/`prepend` naming a module no side declares.
#[test]
fn reopened_rbs_class_singleton_silencers_hold() {
    for src in [
        // `def self.q` on the reopen (empty body included).
        &b"class Integer\n  def self.q; end\nend\nInteger.q\n"[..],
        // `def C.q` outside the class body names C's singleton.
        &b"class Integer; end\ndef Integer.q; end\nInteger.q\n"[..],
        &b"def Integer.q; end\nInteger.q\n"[..],
        // `class << self` defs on the reopen.
        &b"class Integer\n  class << self\n    def q; end\n  end\nend\nInteger.q\n"[..],
        &b"class << Integer\n  def q; end\nend\nInteger.q\n"[..],
        // `instance_eval` / `define_singleton_method` singleton defs.
        &b"Integer.instance_eval { def q; end }\nInteger.q\n"[..],
        &b"class Integer; define_singleton_method(:q) { }; end\nInteger.q\n"[..],
        &b"class Integer\n  class << self\n    attr_accessor :q\n  end\nend\nInteger.q\n"[..],
        // The written superclass chain's singleton defs.
        &b"class Base; def self.q; end; end\nclass Integer < Base; end\nInteger.q\n"[..],
        // An unresolvable `include`/`prepend` on the reopen opens the
        // class object's surface (`unknown_mixin_includer?`'s singleton half).
        &b"class Integer; include NonexistentMod; end\nInteger.zzz\n"[..],
        &b"class Integer; prepend NonexistentMod; end\nInteger.zzz\n"[..],
        // A project `method_missing` on the singleton side.
        &b"class Integer\n  def self.method_missing(*a); end\nend\nInteger.zzz\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
}

/// What the silencers must NOT cover: an INSTANCE def or attr on the reopen
/// (`Integer.q` is a class-object call), a resolvable include (its own
/// methods are instance-side), a `def self.q` on an RBS *ancestor* (the
/// reference's singleton chain reads only project edges).
#[test]
fn reopened_rbs_class_singleton_still_fires() {
    for (src, msg) in [
        (
            &b"class Integer\n  def q; end\nend\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        (
            &b"class Integer; attr_accessor :q; end\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        (
            &b"class Integer; include Comparable; end\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"module M; def zzz; end; end\nclass Integer; include M; end\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"class Numeric; def self.q; end; end\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        // `def self.d` on the extended MODULE is not on Integer's singleton.
        (
            &b"module W0; def self.d; end; end\nclass Integer; extend W0; end\nInteger.d\n"[..],
            "undefined method `d' for singleton(Integer)",
        ),
        // A `::`-rooted read escapes a nested `class Integer` shadow.
        (
            &b"module M\n  class Integer; end\n  ::Integer.zzz\nend\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // An order-only taint (the include/prepend clash records both
        // modules) opens nothing: the class object's surface is enumerable.
        (
            &b"module W0; end\nclass Integer; include W0; prepend W0; end\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // A receiver-form include of a module either side declares.
        (
            &b"module W0; def d; end; end\nInteger.include(W0)\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"Integer.include(Comparable)\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, msg);
    }
    // A NESTED `class Integer` still shadows the un-rooted read inside it.
    let diags = run(b"module M\n  class Integer; end\n  Integer.zzz\nend\n");
    assert!(diags.is_empty(), "expected silent, got {diags:?}");
}

/// The edges a toplevel reopen exposes that no strict-constant table holds
/// (rigor-rs#666's FP family, found re-probing the mint fix): a self-extend's
/// contributed INSTANCE defs silence the declared walk (the reference's
/// `discovered_method_through_ancestors?` chain holds the extended module as
/// an entry even when it is the receiver itself), and an include/prepend
/// operand that names no module (`include(*MODS)`, `include helper`,
/// `include nil`, a conditional or receiver-form `include Foo`) opens the
/// class object's surface — the reference's `:include_hook` mark
/// (`unnamed_instance_mixin?`) and `unknown_mixin_includer?`'s
/// pre-early-return includes line.
#[test]
fn reopened_rbs_class_singleton_unnamed_edges_silent() {
    for src in [
        // A self-extend (either spelling) contributes the receiver's own
        // INSTANCE defs to the singleton surface.
        &b"module Math; def q; end; end\nMath.extend(Math)\nMath.q\n"[..],
        &b"module Math; extend self; def q; end; end\nMath.q\n"[..],
        &b"class Integer; def q; end; end\nInteger.extend(Integer)\nInteger.q\n"[..],
        // An include/prepend argument that names no module: the class's
        // `included` hook may extend the class object with anything.
        &b"class Integer; include(*MODS); end\nInteger.zzz\n"[..],
        &b"class Integer; include(*[]); end\nInteger.zzz\n"[..],
        &b"class Integer; include(nil); end\nInteger.zzz\n"[..],
        &b"class Integer; include helper; end\nInteger.zzz\n"[..],
        &b"class Integer; prepend(*MODS); end\nInteger.zzz\n"[..],
        // The receiver-form splat, no project reopen needed.
        &b"Integer.include(*MODS)\nInteger.zzz\n"[..],
        // A name beside one the census cannot spell taints the whole edge.
        &b"module W0; def d; end; end\nclass Integer; include W0, h; end\nInteger.zzz\n"[..],
        // A module the class includes whose own include side is unnamed.
        &b"module Inc; include(*MODS); end\nclass Integer; include Inc; end\nInteger.zzz\n"[..],
        // A conditional include still reaches the includes listing.
        &b"class Integer; if $x; include Foo; end; end\nInteger.zzz\n"[..],
        // A receiver-form include of a module no side declares.
        &b"Integer.include(Foo)\nInteger.zzz\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
}

/// A bare `module_function` in a reopened RBS module makes the module
/// extend itself (`ModuleFunctionState.extends_self?`, #526), so its
/// instance defs answer class-object calls; a NAMED call's singleton copy
/// is unmodelled and keeps firing (rigor-rs#666 review round 1).
#[test]
fn reopened_rbs_module_function_bare_extends_self() {
    for src in [
        &b"module Comparable; module_function; def q; end; end\nComparable.q\n"[..],
        &b"module Kernel; module_function; def q; end; end\nKernel.q\n"[..],
        &b"module Math; module_function; def q; end; end\nMath.q\n"[..],
        &b"module Comparable; module_function; define_method(:q) { }; end\nComparable.q\n"[..],
        // A later bare `public` resets the visibility default, not the
        // module_function coverage — "whatever a later public says".
        &b"module Comparable; module_function; def q; end; public; def r; end; end\nComparable.r\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
    // The named and modifier-def spellings keep firing on both engines.
    for (src, msg) in [
        (
            &b"module Comparable; module_function :q; def q; end; end\nComparable.q\n"[..],
            "undefined method `q' for singleton(Comparable)",
        ),
        (
            &b"module Comparable; module_function def q; end; end\nComparable.q\n"[..],
            "undefined method `q' for singleton(Comparable)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].message, msg);
    }
}

/// rigor-rs#186 — full tuple + exit code helpers for the singleton-def table
/// rows (measured against the pinned v0.4.9 oracle).
type SingletonDefRow = (&'static str, usize, usize, Severity, String);

fn singleton_def_rows(src: &[u8], diags: Vec<Diagnostic>) -> (i32, Vec<SingletonDefRow>) {
    let exit = i32::from(diags.iter().any(|d| d.severity == Severity::Error));
    let rows = diags
        .into_iter()
        .map(|d| {
            let (line, col) = line_col(src, d.start_offset);
            (d.rule_id, line, col, d.severity, d.message)
        })
        .collect();
    (exit, rows)
}

fn undefined_for(line: usize, col: usize, method: &str, receiver: &str) -> SingletonDefRow {
    (
        CALL_UNDEFINED_METHOD,
        line,
        col,
        Severity::Error,
        format!("undefined method `{method}' for {receiver}"),
    )
}

/// rigor-rs#186 — the singleton-side def table on the core index:
/// `X.instance_eval` / `instance_exec`, module accessor macros,
/// `define_singleton_method` and `singleton_class.class_eval` answer on the
/// owner's singleton, while the must-still-fire controls keep firing.
#[test]
fn singleton_def_table_186_core_rows() {
    for (label, src) in [
        (
            "instance_eval",
            &b"String.instance_eval do\n  def str_singleton_def = 1\nend\nString.str_singleton_def\n"[..],
        ),
        (
            "instance_exec",
            &b"String.instance_exec { def str_singleton_exec = 1 }\nString.str_singleton_exec\n"[..],
        ),
        (
            "nested",
            &b"class D\n  String.instance_eval do\n    def nested_singleton_def = 1\n  end\nend\nString.nested_singleton_def\n"[..],
        ),
        (
            "module-macros",
            &b"class String\n  mattr_accessor :foo\n  cattr_accessor :bar\n  class_attribute :baz\nend\nString.foo\nString.bar\nString.baz?\n"[..],
        ),
        (
            "bare-module-function",
            &b"module Comparable\n  module_function\n  def q = 1\nend\nComparable.q\n"[..],
        ),
        (
            "define-singleton-method",
            &b"String.define_singleton_method(:dsm) { 1 }\nString.dsm\n"[..],
        ),
        (
            "singleton-class-eval",
            &b"String.singleton_class.class_eval { def scm = 1 }\nString.scm\n"[..],
        ),
    ] {
        let (exit, rows) = singleton_def_rows(src, run(src));
        assert_eq!((exit, rows), (0, vec![]), "{label}");
    }

    for (label, src, expected) in [
        (
            "other-name",
            &b"String.instance_eval { def a = 1 }\nString.b\n"[..],
            undefined_for(2, 8, "b", "singleton(String)"),
        ),
        (
            "instance-side",
            &b"String.instance_eval { def str_singleton_def = 1 }\n\"x\".str_singleton_def\n"[..],
            undefined_for(2, 5, "str_singleton_def", "\"x\""),
        ),
        (
            "class-eval-instance-side",
            &b"String.class_eval { def m = 1 }\nString.m\n"[..],
            undefined_for(2, 8, "m", "singleton(String)"),
        ),
        (
            "define-method-instance-side",
            &b"String.instance_eval { define_method(:m) { 1 } }\nString.m\n"[..],
            undefined_for(2, 8, "m", "singleton(String)"),
        ),
        (
            "defined-plus-other",
            &b"String.instance_eval { def a = 1 }\nString.a\nString.nope\n"[..],
            undefined_for(3, 8, "nope", "singleton(String)"),
        ),
        (
            "core-named-module-function-still-fires",
            &b"module Comparable\n  def q = 1\n  module_function :q\nend\nComparable.q\n"[..],
            undefined_for(5, 12, "q", "singleton(Comparable)"),
        ),
    ] {
        let (exit, rows) = singleton_def_rows(src, run(src));
        assert_eq!((exit, rows), (1, vec![expected]), "{label}");
    }
}

/// rigor-rs#186 — the same rows with a project `sig/` declaring the class or
/// module: the sidecar makes the class witnessable, the singleton-side def
/// table silences the defined method, and named `module_function :m` copies
/// only a `def m` written earlier in the same body (unless rebound).
#[test]
fn singleton_def_table_186_project_sig_rows() {
    let rbs = "class C\n  def existing: () -> Integer\nend\nmodule M\n  def existing_m: () -> Integer\nend\n";
    for (label, src) in [
        (
            "instance_eval",
            &b"class C; end\nC.instance_eval { def m = 1 }\nC.m\n"[..],
        ),
        (
            "instance_exec",
            &b"class C; end\nC.instance_exec { def m = 1 }\nC.m\n"[..],
        ),
        (
            "module-macros",
            &b"class C\n  mattr_accessor :foo\n  cattr_accessor :bar\nend\nC.foo\nC.bar\n"[..],
        ),
        (
            "bare-module-function",
            &b"module M\n  module_function\n  def mf = 1\nend\nM.mf\n"[..],
        ),
        (
            "named-module-function-after-def",
            &b"module M\n  def mf = 1\n  module_function :mf\nend\nM.mf\n"[..],
        ),
        (
            "named-module-function-string",
            &b"module M\n  def mf = 1\n  module_function \"mf\"\nend\nM.mf\n"[..],
        ),
        (
            "named-module-function-implicit-rescue",
            &b"module M\n  def mf = 1\n  module_function :mf\nrescue\nend\nM.mf\n"[..],
        ),
        (
            "named-module-function-extra-arg",
            &b"module M\n  def mf = 1\n  module_function :mf, 1\nend\nM.mf\n"[..],
        ),
    ] {
        let (exit, rows) = singleton_def_rows(src, run_with_project_sig(label, rbs, src));
        assert_eq!((exit, rows), (0, vec![]), "{label}");
    }

    for (label, src, expected) in [
        (
            "instance-eval-plus-other",
            &b"class C; end\nC.instance_eval { def m = 1 }\nC.m\nC.nope\n"[..],
            undefined_for(4, 3, "nope", "singleton(C)"),
        ),
        (
            "class-eval-instance-side",
            &b"class C; end\nC.class_eval { def m = 1 }\nC.m\n"[..],
            undefined_for(3, 3, "m", "singleton(C)"),
        ),
        (
            "instance-eval-instance-side",
            &b"class C; end\nC.instance_eval { def m = 1 }\nC.new.m\n"[..],
            undefined_for(3, 7, "m", "C"),
        ),
        (
            "named-module-function-before-def",
            &b"module M\n  module_function :mf\n  def mf = 1\nend\nM.mf\n"[..],
            undefined_for(5, 3, "mf", "singleton(M)"),
        ),
        (
            "named-module-function-rebound",
            &b"module M\n  def mf = 1\n  attr_reader :mf\n  module_function :mf\nend\nM.mf\n"[..],
            undefined_for(6, 3, "mf", "singleton(M)"),
        ),
        (
            "named-module-function-other-name",
            &b"module M\n  def mf = 1\n  module_function :mf\nend\nM.nope\n"[..],
            undefined_for(5, 3, "nope", "singleton(M)"),
        ),
        (
            "named-module-function-modifier-form",
            &b"module M\n  module_function def mf = 1\nend\nM.mf\n"[..],
            undefined_for(4, 3, "mf", "singleton(M)"),
        ),
    ] {
        let (exit, rows) =
            singleton_def_rows(src, run_with_project_sig(label, rbs, src));
        assert_eq!((exit, rows), (1, vec![expected]), "{label}");
    }
}

/// rigor-rs#186 — cross-file: a singleton def or named `module_function` copy
/// in `a.rb` answers a call in `b.rb`; an undefined singleton method still
/// fires in `b.rb`.
#[test]
fn singleton_def_table_186_cross_file() {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-singleton-def-186-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp project dir");
    std::fs::write(
        dir.join("t.rbs"),
        "class C\n  def existing: () -> Integer\nend\nmodule M\n  def existing_m: () -> Integer\nend\n",
    )
    .expect("write sig");
    let a = b"module M\n  def mf = 1\n  module_function :mf\nend\nclass C; end\nC.instance_eval { def ie = 1 }\n";
    let b = b"M.mf\nC.ie\nC.nope\n";
    std::fs::write(dir.join("a.rb"), a).expect("write a");
    std::fs::write(dir.join("b.rb"), b).expect("write b");
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let asts = [lower(&parse(a)), lower(&parse(b))];
    let refs: Vec<&_> = asts.iter().collect();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&asts[1], &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    let (exit, rows) = singleton_def_rows(b, diags);
    assert_eq!(
        (exit, rows),
        (1, vec![undefined_for(3, 3, "nope", "singleton(C)")])
    );
}

/// The hook edges an included module's `included`/`prepended` body and a
/// concern's blocks put on the INCLUDER's singleton chain
/// (`record_hook_extends` / `record_concern_class_methods`, #2975/#1592/
/// #3005) — review round 1's second blocking family.
#[test]
fn reopened_rbs_class_singleton_hook_edges_silent() {
    for src in [
        // A hook's direct `base.extend(X)` names a module the includer is
        // extended with; its instance defs answer the class-object call.
        &b"module W0; module CM; def q; end; end; def self.included(b); b.extend(CM); end; end\n\
            class Integer; include W0; end\nInteger.q\n"[..],
        &b"module W0; module ClassMethods; def q; end; end; def self.included(b); b.extend(ClassMethods); end; end\n\
            class Integer; include W0; end\nInteger.q\n"[..],
        &b"module W1; def q; end; end\nmodule W0; def self.included(b); b.extend(W1); end; end\n\
            class Integer; include W0; end\nInteger.q\n"[..],
        // An unresolved `base.extend(Foo)` is the opaque external that
        // opens the surface — any name may come from it.
        &b"module W0; def self.included(b); b.extend(Foo); end; end\nclass Integer; include W0; end\nInteger.zzz\n"[..],
        &b"module W0; def self.prepended(b); b.extend(Foo); end; end\nclass Integer; prepend W0; end\nInteger.zzz\n"[..],
        // A conditional extend is the OPEN mark.
        &b"module W0; def self.included(b); if $x; b.extend(Foo); end; end; end\n\
            class Integer; include W0; end\nInteger.zzz\n"[..],
        // A concern's `class_methods` block is a module_eval of
        // `Owner::ClassMethods`, drawn by `append_features`' const_get.
        &b"module W0; extend ActiveSupport::Concern; class_methods do; def q; end; end; end\n\
            class Integer; include W0; end\nInteger.q\n"[..],
        // An `included do … end` block runs in the includer's class body:
        // its `def self.x` defines there.
        &b"module W0; extend ActiveSupport::Concern; included do; def self.q; end; end; end\n\
            class String; include W0; end\nString.q\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
    // The controls: an empty hook opens nothing, a
    // `b.define_singleton_method` through the hook is not read, and a
    // resolved hook module with a CLOSED surface still fires elsewhere.
    for (src, msg) in [
        (
            &b"module W0; def self.included(b); end; end\nclass Integer; include W0; end\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"module W0; def self.included(b); b.define_singleton_method(:q); end; end\n\
               class Integer; include W0; end\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        (
            &b"module W1; def q; end; end\nmodule W0; def self.included(b); b.extend(W1); end; end\n\
               class Integer; include W0; end\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].message, msg);
    }
}

/// A NESTED non-memo constant write of an RBS name owns the read: the
/// reference resolves the written value (its `in_source_constants`), so a
/// literal folds (`Integer = 3` + `Integer.zzz` fires `for 3`), a
/// non-literal leaves the read `Dynamic` (silent), and neither mints the
/// RBS class object. A toplevel write keeps the RBS reading, a memo
/// (`||=`) assigns nothing, and a COMPACT `class Foo::Bar` use site does
/// not see a constant written in `module Foo` (#682's cref). Review round
/// 1's third blocking family, plus the `.new` seam it exposed.
#[test]
fn nested_constant_write_owns_the_reopen_read() {
    for src in [
        // A literal write folds to its value.
        &b"class Integer; end\nmodule Foo; Integer = \"s\"; Integer.upcase; end\n"[..],
        &b"class Integer; end\nclass Foo; Integer = \"s\"; def m; Integer.upcase; end; end\n"[..],
        &b"class Integer; end\nclass Foo; Integer = \"s\"; class << self; def m; Integer.upcase; end; end; end\n"[..],
        &b"class Integer; end\nFoo::Integer = \"s\"\nmodule Foo; Integer.upcase; end\n"[..],
        // A non-literal write leaves the read Dynamic.
        &b"class String; end\nmodule Foo; String = Class.new { def self.q; end }; String.q; end\n"[..],
        &b"class String; end\nmodule Foo; String = Class.new; end\nmodule Foo; String.q; end\n"[..],
        &b"class Integer; end\nmodule Foo; class Bar; end; Integer = Bar; Integer.zzz; end\n"[..],
        &b"class Integer; end\nmodule Foo; Integer = Struct.new(:a); Integer.new(1).a; end\n"[..],
        // The `.new` seam: the mint there follows the same resolution.
        &b"class Integer; end\nmodule Foo; Integer = Struct.new(:a); Integer.new(1).nope; end\n"[..],
        &b"module M; class Integer; end; Integer.new(1).zzz; end\n"[..],
        // A write beside a same-body declaration keeps the class reading.
        &b"module A; class B; end; B = 3; B.zzz; end\n"[..],
        &b"class Foo; end\nFoo = 3\nFoo.zzz\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
    for (src, msg) in [
        // The literal's VALUE is what fires, not the RBS class object.
        (
            &b"class Integer; end\nmodule Foo; Integer = 3; def m; Integer.zzz; end; end\n"[..],
            "undefined method `zzz' for 3",
        ),
        (
            &b"module Foo; Integer = 3; Integer.zzz; end\n"[..],
            "undefined method `zzz' for 3",
        ),
        // A memo write assigns nothing when the name is defined.
        (
            &b"class Integer; end\nmodule Foo; Integer ||= \"s\"; Integer.upcase; end\n"[..],
            "undefined method `upcase' for singleton(Integer)",
        ),
        // A COMPACT use site does not see a constant written in the
        // enclosing module's own namespace.
        (
            &b"class Integer; end\nmodule Foo; Integer = 1; end\nclass Foo::Bar; Integer.zzz; end\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // A toplevel write of an RBS name keeps the RBS reading.
        (
            &b"class Integer; end\nInteger = 3\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].message, msg);
    }
}

/// Forwardable's delegator macros inside a SINGLETON-side body define the
/// delegated names on the class object; the INSTANCE side stays untouched
/// (review round 1's fourth blocking family).
#[test]
fn forwardable_delegators_in_singleton_body_silent() {
    for src in [
        &b"require \"forwardable\"\nclass Integer; class << self; extend Forwardable; def_delegators :x, :q; end; end\nInteger.q\n"[..],
        &b"class Integer; class << self; def_delegators :x, :q, :r; end; end\nInteger.r\n"[..],
        &b"class Integer; class << self; def_delegator :@x, :q; end; end\nInteger.q\n"[..],
        // The alias form defines the ALIAS, not the original name.
        &b"class Integer; class << self; def_delegator :@x, :q, :qq; end; end\nInteger.qq\n"[..],
        // A name no literal spells opens the surface.
        &b"class Integer; class << self; def_delegators :x, \"q#{1}\"; end; end\nInteger.zzz\n"[..],
        &b"class Integer; class << self; def_delegators :x, *names; end; end\nInteger.zzz\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
    for (src, msg) in [
        // The instance-side spelling defines an INSTANCE delegate.
        (
            &b"require \"forwardable\"\nclass Integer\n  extend Forwardable\n  def_delegator :@x, :q\nend\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        // The delegated names are enumerable: other names still fire.
        (
            &b"class Integer; class << self; def_delegators :x, :q; end; end\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // The alias form defines ONLY the alias.
        (
            &b"class Integer; class << self; def_delegator :@x, :q, :qq; end; end\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].message, msg);
    }
}

/// rigor-rs#813: a reopened class/module whose singleton surface carries an
/// OPEN delegation or a computed singleton definer cannot enumerate its
/// singleton methods, so a typo on the class object stays silent. The marks
/// propagate through the project singleton chain (including the instance
/// expansion of extended modules) without reaching implicit core ancestors.
#[test]
fn reopened_rbs_singleton_open_names_silent() {
    for src in [
        // Ambiguous Forwardable spellings are sideless once a name cannot
        // be enumerated, whichever `extend` spelling settles their literal
        // side. The marks do not depend on the mixin modules being present.
        &b"name = :q\nclass Integer\n  extend SingleForwardable\n  def_delegator :@x, name\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nclass Integer\n  extend Forwardable\n  def_delegators :@x, *N\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nclass Integer\n  def_delegators :@x, *N\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nmodule Comparable\n  extend SingleForwardable\n  delegate [*N] => :@x\nend\nComparable.zzz\n"[..],
        // Always-singleton spellings have no `extend` dependency.
        &b"name = :q\nclass Integer\n  def_single_delegator :@x, name\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nclass Integer\n  def_single_delegators :@x, *N\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nclass Integer\n  single_delegate [*N] => :@x\nend\nInteger.zzz\n"[..],
        // The census keeps literal names beside an open delegation, so the
        // enumerable hit is silent through `singleton_def_may_be_declared`
        // and an unenumerable typo is silent through the open-names mark.
        &b"N = [:r]\nclass Integer\n  def_single_delegators :@x, :q, *N\nend\nInteger.q\n"[..],
        &b"N = [:r]\nclass Integer\n  def_single_delegators :@x, :q, *N\nend\nInteger.zzz\n"[..],
        // Computed definers are sided on the lexical `self`: a computed
        // `define_singleton_method`, or a computed `define_method`/attr in
        // `class << self`, marks the owner's singleton surface.
        &b"name = :q\nclass Integer\n  define_singleton_method(name) { 1 }\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nclass Integer\n  class << self\n    attr_accessor(*N)\n  end\nend\nInteger.zzz\n"[..],
        &b"name = :q\nclass Integer\n  class << self\n    define_method(name) { 1 }\n  end\nend\nInteger.zzz\n"[..],
        &b"name = :q\nclass Integer\n  class << self\n    send(:define_method, name) { 1 }\n  end\nend\nInteger.zzz\n"[..],
        // The walk follows an extended module's INSTANCE expansion, but the
        // mark itself is selected by the singleton query's side.
        &b"name = :q\nmodule M\n  define_singleton_method(name) { 1 }\nend\nclass Integer\n  extend M\nend\nInteger.zzz\n"[..],
        &b"name = :q\nmodule Inner\n  define_singleton_method(name) { 1 }\nend\nmodule M\n  include Inner\nend\nclass Integer\n  extend M\nend\nInteger.zzz\n"[..],
        &b"N = [:q]\nmodule Inner\n  extend SingleForwardable\n  def_delegators :@x, *N\nend\nmodule M\n  include Inner\nend\nclass Integer\n  extend M\nend\nInteger.zzz\n"[..],
        // The project's WRITTEN singleton superclass chain is walked.
        &b"name = :q\nclass Base\n  define_singleton_method(name) { 1 }\nend\nclass Child < Base; end\nChild.zzz\n"[..],
        // Eval and reopened bodies contribute to the same owner's census:
        // the forwardable `extend` state is keyed by owner and ordered by
        // the walk, not reset at each lexical body.
        &b"Integer.class_eval do\n  extend SingleForwardable\n  def_delegator :@x, :q\nend\nInteger.q\n"[..],
        &b"Integer.instance_eval do\n  extend SingleForwardable\n  def_delegator :@x, :q\nend\nInteger.q\n"[..],
        &b"name = :q\nInteger.instance_eval do\n  define_singleton_method(name) { 1 }\nend\nInteger.zzz\n"[..],
        // A computed definer on a constant receiver over-marks every name
        // that spelling can denote; the send spelling is not a definer.
        &b"name = :q\nInteger.define_singleton_method(name) { 1 }\nend\nInteger.zzz\n"[..],
        &b"name = :q\nclass Other\n  Integer.define_singleton_method(name) { 1 }\nend\nInteger.zzz\n"[..],
        &b"class Integer\n  extend SingleForwardable\nend\nclass Integer\n  def_delegator :@x, :q\nend\nInteger.q\n"[..],
        &b"Integer.class_eval do\n  extend SingleForwardable\nend\nclass Integer\n  def_delegator :@x, :q\nend\nInteger.q\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }

    for (src, msg) in [
        // Enumerable literal delegations do not open the surface.
        (
            &b"class Integer\n  extend SingleForwardable\n  def_delegator :@x, :q\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"class Integer\n  def_single_delegators :@x, :q, :r\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // Instance-side computed definers do not mark the singleton query.
        (
            &b"name = :q\nclass Integer\n  define_method(name) { 1 }\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"N = [:q]\nclass Integer\n  attr_accessor(*N)\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        (
            &b"name = :q\nclass Integer\n  send(:define_method, name) { 1 }\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // `define_singleton_method` inside `class << self` would write the
        // singleton's own singleton, not the class object's surface.
        (
            &b"name = :q\nclass Integer\n  class << self\n    define_singleton_method(name) { 1 }\n  end\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // Mixed Forwardable + SingleForwardable resolves ambiguous literal
        // spellings to the instance side upstream.
        (
            &b"class Integer\n  extend Forwardable\n  extend SingleForwardable\n  def_delegator :@x, :q\nend\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        // An open mark on an implicit RBS superclass does not enter the
        // project singleton chain.
        (
            &b"name = :q\nclass Numeric\n  define_singleton_method(name) { 1 }\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // The walk meets an `extend` only where it is written: a delegator
        // before the `extend SingleForwardable` is instance-side, and one
        // owner's extends never settle another owner's ambiguous spelling.
        (
            &b"class Integer\n  def_delegator :@x, :q\n  extend SingleForwardable\nend\nInteger.q\n"[..],
            "undefined method `q' for singleton(Integer)",
        ),
        (
            &b"class Integer\n  extend SingleForwardable\nend\nclass String\n  def_delegator :@x, :q\nend\nString.q\n"[..],
            "undefined method `q' for singleton(String)",
        ),
        // `send(:define_singleton_method, …)` is not one of the reference's
        // computed-definer spellings, even on a constant receiver.
        (
            &b"name = :q\nInteger.send(:define_singleton_method, name) { 1 }\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, msg);
    }
}

/// Review round 2's blocking shapes — the extends walk's reach and the
/// adjacent spellings of the round-1 families (rigor-rs#666 round 2).
#[test]
fn reopened_rbs_singleton_round2_edges_silent() {
    for src in [
        // `ModuleFunctionState`'s extends walk reaches a bare
        // `module_function` inside a `def` body and inside a block that
        // provably runs once with the body's `self`.
        &b"module Comparable\n  def self.x\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  def self.x = module_function\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  def r\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  [1].each do\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  [1].each { |i| module_function }\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  [1, 2].map do\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  3.times do\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
        &b"module Comparable\n  {a: 1}.each do\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
        // A concern's `Owner::ClassMethods` const_get edge exists for ANY
        // concern body, however ClassMethods is defined; a hook's
        // `b.send(:extend, W1)` and `b.singleton_class.include(W1)` are the
        // OPEN mark.
        &b"module W0\n  extend ActiveSupport::Concern\n  module ClassMethods\n    def q; end\n  end\nend\n\
           class Integer; include W0; end\nInteger.q\n"[..],
        &b"module W1; def q; end; end\nmodule W0\n  def self.included(b)\n    b.send(:extend, W1)\n  end\nend\n\
           class Integer; include W0; end\nInteger.q\n"[..],
        &b"module W1; def q; end; end\nmodule W0\n  def self.included(b)\n    b.singleton_class.include(W1)\n  end\nend\n\
           class Integer; include W0; end\nInteger.q\n"[..],
        // Multi-target and `self::`-anchored constant writes.
        &b"class Integer; end\nmodule Foo\n  Integer, X = \"s\", 1\n  Integer.upcase\nend\n"[..],
        &b"class Integer; end\nmodule Foo\n  self::Integer = \"s\"\n  Integer.upcase\nend\n"[..],
        // Forwardable's `delegate` hash spelling and SingleForwardable at
        // class-body level define SINGLETON names.
        &b"class Integer\n  class << self\n    extend Forwardable\n    delegate [:q] => :x\n  end\nend\nInteger.q\n"[..],
        &b"class Integer\n  class << self\n    extend Forwardable\n    instance_delegate [:q] => :x\n  end\nend\nInteger.q\n"[..],
        &b"require \"forwardable\"\nclass Integer\n  extend SingleForwardable\n  def_delegators :x, :q\nend\nInteger.q\n"[..],
    ] {
        let diags = run(src);
        assert!(diags.is_empty(), "expected silent, got {diags:?}");
    }
    for (src, msg) in [
        // The walk does NOT reach an ordinary block, a lambda or a
        // receiverless `tap`.
        (
            &b"module Comparable\n  some_dsl do\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
            "undefined method `q' for singleton(Comparable)",
        ),
        (
            &b"module Comparable\n  x = lambda { module_function }\n  def q; end\nend\nComparable.q\n"[..],
            "undefined method `q' for singleton(Comparable)",
        ),
        (
            &b"module Comparable\n  tap do\n    module_function\n  end\n  def q; end\nend\nComparable.q\n"[..],
            "undefined method `q' for singleton(Comparable)",
        ),
        // SingleForwardable's delegated names are enumerable.
        (
            &b"require \"forwardable\"\nclass Integer\n  extend SingleForwardable\n  def_delegators :x, :q\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
        // The delegator alias form with a non-literal METHOD still defines
        // the literal ALIAS, and only it.
        (
            &b"require \"forwardable\"\nclass Integer\n  class << self\n    extend Forwardable\n    def_delegator :x, \"q#{1}\", :r\n  end\nend\nInteger.zzz\n"[..],
            "undefined method `zzz' for singleton(Integer)",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "expected one diagnostic on {diags:?}");
        assert_eq!(diags[0].message, msg);
    }
}

/// rigor-rs#185 (ADR-17): `call.undefined-method` on a method the project
/// defines on the receiver's class in ANOTHER file names that file's first-seen
/// `"path:line"` (in the driver's discovery order, with its spelling) and
/// points at `pre_eval:`. Oracle rows: last `def` in a file wins; an alias
/// names the `def` it copied; an alias written before any `def` of its old
/// name copies nothing; the singleton side and an unknown name carry no site.
#[test]
fn undefined_method_names_the_project_definition_site() {
    let files: [&[u8]; 3] = [
        b"class String\n  def twice_m = 1\nend\n",
        b"class String\n  def twice_m = 1\n\n  def twice_m = 2\n  def orig_m = 3\n  alias al_m orig_m\n\
          alias_method :am_m, :orig_m\n  alias early_al later_m\n  def later_m = 4\nend\n\
          class Integer\n  def self.cls_only = 1\nend\n",
        b"\"s\".twice_m\n\"s\".al_m\n\"s\".am_m\n\"s\".early_al\n\"s\".zz_none\n1.cls_only\n",
    ];
    let asts: Vec<_> = files.iter().map(|src| lower(&parse(src))).collect();
    let refs: Vec<_> = asts.iter().collect();
    let index = CoreIndex::new();
    let mut source = rigor_infer::SourceIndex::build_project(&refs, &index);
    // Discovery walks `lib/b.rb` before `a.rb`: the first-seen file wins.
    source.resolve_def_sources([(1, "lib/b.rb"), (0, "a.rb"), (2, "calls.rb")]);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&asts[2], &mut interner, &index, &source);
    let suffix = |owner: &str, site: &str| {
        format!(
            "; the project defines `{owner}' at {site} \u{2014} Rigor does not apply project \
             monkey-patches cross-file; list that file in `.rigor.yml`'s `pre_eval:` (ADR-17)"
        )
    };
    let got: Vec<(String, Option<String>)> = diags
        .into_iter()
        .filter(|d| d.rule_id == "call.undefined-method")
        .map(|d| (d.message, d.project_definition_site))
        .collect();
    let row = |m: &str, recv: &str, owner: &str, site: Option<&str>| {
        let base = format!("undefined method `{m}' for {recv}");
        match site {
            Some(s) => (format!("{base}{}", suffix(owner, s)), Some(s.to_string())),
            None => (base, None),
        }
    };
    assert_eq!(
        got,
        [
            row("twice_m", "\"s\"", "String#twice_m", Some("lib/b.rb:4")),
            row("al_m", "\"s\"", "String#al_m", Some("lib/b.rb:5")),
            row("am_m", "\"s\"", "String#am_m", Some("lib/b.rb:5")),
            // A recorded port FP (#185 comments): the reference is silent on
            // an alias written before its old name's `def`. Pinned here only
            // for "copies no site"; a fix that silences it removes this row.
            row("early_al", "\"s\"", "", None),
            row("zz_none", "\"s\"", "", None),
            row("cls_only", "1", "", None),
        ]
    );
    // Without the driver's order (the port's LSP, single-file builds) no site
    // is named. The reference's LSP does name it (upstream #2147 seeds
    // `discovered_def_sources`); that is a port LSP gap, not parity.
    let plain = rigor_infer::SourceIndex::build_project(&refs, &index);
    let msgs: Vec<String> = analyze_with_source(&asts[2], &mut interner, &index, &plain)
        .into_iter()
        .map(|d| d.message)
        .collect();
    assert_eq!(msgs[0], "undefined method `twice_m' for \"s\"");
}

/// PR #1219 review B1: the legacy collection walker's rescue-arm liveness
/// must not change the reference scope `locals`. A collection literal in
/// scope must not turn a rescue arm whose tail is non-syntactic Bot
/// (`Process.exit`, `exit!`, `Kernel.raise`, `raise ... unless false`) into a
/// live join arm that introduces a port-only possible-nil reading.
#[test]
fn collection_rescue_live_arm_does_not_change_reference_scope() {
    const PRELUDE: &str = "def m\n";
    const WITH_OPTS: &str = "  opts = { a: 1 }\n";
    const BODY: &str = "  x = [1, nil].sample\n  begin\n    x = 1\n  rescue\n    x = nil\n";
    const SUFFIX: &str = "  end\n  x.succ\nend\n";
    let src = |opts: bool, tail: &str| {
        format!(
            "{PRELUDE}{}{BODY}{tail}{SUFFIX}",
            if opts { WITH_OPTS } else { "" }
        )
    };
    let cases = [
        ("opts + Process.exit(1)", src(true, "    Process.exit(1)\n")),
        ("no opts control", src(false, "    Process.exit(1)\n")),
        ("exit!", src(true, "    exit!\n")),
        ("Kernel.raise e", src(true, "    Kernel.raise e\n")),
        ("Kernel.raise(e)", src(true, "    Kernel.raise(e)\n")),
        (
            "raise unless false",
            src(true, "    raise ArgumentError, \"a\" unless false\n"),
        ),
    ];
    for (label, source) in cases {
        let diags = run(source.as_bytes());
        assert!(
            diags
                .iter()
                .all(|d| d.rule_id != CALL_POSSIBLE_NIL_RECEIVER),
            "{label}: unexpected possible-nil: {diags:?}"
        );
    }
    // The reference's always-truthy warning survives the same collection
    // prelude (B1 g05).
    let if_src = format!(
        "{PRELUDE}{WITH_OPTS}{BODY}    Process.exit(1)\n  end\n  if x\n  end\nend\n"
    );
    let diags = run(if_src.as_bytes());
    assert!(
        diags
            .iter()
            .all(|d| d.rule_id != CALL_POSSIBLE_NIL_RECEIVER),
        "unexpected possible-nil: {diags:?}"
    );
    assert_eq!(
        diags
            .iter()
            .filter(|d| d.rule_id == FLOW_ALWAYS_TRUTHY_CONDITION)
            .count(),
        1,
        "expected reference always-truthy warning, got {diags:?}"
    );
}

/// PR #1219 review B2: when both arms of an `if` end in Bot, the legacy
/// both-arms-Bot rejoin may shape only the legacy fact fields, never the
/// reference receiver scope. Master is silent here (reference emits
/// undefined-method on nil); the legacy join must not introduce a port-only
/// `call.possible-nil-receiver`.
#[test]
fn both_arms_bottom_if_keeps_reference_scope() {
    let src = b"def m(c)\n  x = 1\n  if c\n    x = nil\n    Kernel.raise \"a\"\n  else\n    x = 2\n    Kernel.raise \"b\"\n  end\n  x.succ\nend\n";
    let diags = run(src);
    assert!(
        diags.is_empty(),
        "both-arms-Bot if must stay silent like master, got {diags:?}"
    );
}

/// rigor-rs#1113: an `Object` / `Kernel` declaration answers an explicit
/// receiver ahead of the project body; a name no RBS declares still types.
/// rigor-rs#1241: the RBS return (`String` for `to_s`) is answered instead of
/// `Dynamic`, while a `self`/nilable return (`tap`, `dup`, `__dir__`) stays
/// declined.
#[test]
fn object_override_declines_the_body_answer() {
    let src = b"class Foo\n  def to_s = 1\n  def tap = 1\n  def dup = 1\n  def __dir__ = 1\n  def custom = 1\nend\nFoo.new.to_s.zzz\nFoo.new.tap.zzz\nFoo.new.dup.zzz\nFoo.new.__dir__.zzz\nFoo.new.custom.zzz\n";
    let diags = run(src);
    assert_eq!(diags.len(), 2, "to_s (String) and custom (1) fire, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zzz' for String");
    assert_eq!(diags[1].message, "undefined method `zzz' for 1");
}

/// rigor-rs#1113: a private `Object` method (module functions included) does
/// not answer an explicit receiver, so the body still types it.
#[test]
fn private_object_name_keeps_the_body_answer() {
    for name in ["format", "raise", "puts", "sprintf"] {
        let src = format!("class Foo\n  def {name}(*a) = 1\nend\nFoo.new.{name}.zzz\n");
        let diags = run(src.as_bytes());
        assert_eq!(diags.len(), 1, "{name}: got {diags:?}");
    }
}

/// rigor-rs#1113: a written `include Kernel` puts its declarations ahead of
/// the `Object` fallback, so the body answers.
#[test]
fn written_kernel_include_keeps_the_body_answer() {
    let src = b"class Foo\n  include Kernel\n  def to_s = 1\nend\nFoo.new.to_s.zzz\n";
    assert_eq!(run(src).len(), 1);
}

/// rigor-rs#1113: a project `sig/` declaration answers ahead of the body,
/// for explicit and implicit self; an own `def` shadows a project ancestor's.
/// rigor-rs#1241: the implicit call answers the sig's concrete `String` return
/// (`first.b1` for `String`), not the body literal (`42`).
#[test]
fn project_sig_declaration_declines_the_body_answer() {
    let rbs = "class Feature\n  def name: () -> untyped\n  def v: () -> void\n  def first: () -> String\nend\nclass Kid < Feature\nend\n";
    let src = b"class Feature\n  def name = 1\n  def v = 1\n  def first = 42\n  def use\n    first.b1\n  end\nend\nclass Kid < Feature\n  def v = 7\nend\nf = Feature.new\nf.name.zzz\nf.v.zzz\nKid.new.v.zzz\n";
    let diags = run_with_sig("rbs-surface-1113", rbs, src);
    assert_eq!(
        diags,
        vec![(6, Some("String".into())), (15, Some("Integer".into()))],
        "implicit first (String) and Kid's own def fire, got {diags:?}"
    );
}

/// rigor-rs#1241: a declined RBS-answered call used as a condition narrows by
/// the RBS truthy type instead of leaving the nil arm live.
#[test]
fn rbs_answered_condition_narrows_by_truthy_type() {
    let explicit = b"class O\n  def to_s = \"o\"\n  def hash = 1\nend\nc = nil\nc = 1 if O.new.to_s\nc.succ\nd = nil\nd = 1 if O.new.hash\nd.succ\n";
    let diags = run(explicit);
    assert!(
        diags.is_empty(),
        "explicit Object-override condition must narrow truthy, got {diags:?}"
    );

    let implicit = b"class O\n  def to_s = \"o\"\n  def use\n    x = nil\n    x = 1 if to_s\n    x.succ\n  end\nend\n";
    let diags = run(implicit);
    assert!(
        diags.is_empty(),
        "implicit-self condition must narrow truthy, got {diags:?}"
    );

    let rbs = "class Feature\n  def name: () -> String\n  def yes: () -> true\n  def no: () -> false\nend\n";
    let sig_src = b"class Feature\n  def name = 1\n  def yes = 1\n  def no = 1\n  def use\n    c = nil\n    c = 1 if name\n    c.succ\n    d = nil\n    d = 1 if yes\n    d.succ\n  end\nend\n";
    let diags: Vec<_> = run_with_project_sig("rbs-condition-1241", rbs, sig_src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .collect();
    assert!(
        diags.is_empty(),
        "project-sig String/true conditions must narrow truthy, got {diags:?}"
    );

    // `false` keeps its falsey edge (the then-arm is dead, `e` stays nil).
    let false_src = b"class Feature\n  def no = 1\n  def use\n    e = nil\n    e = 1 if no\n    e.succ\n  end\nend\n";
    let diags: Vec<_> = run_with_project_sig("rbs-condition-false-1241", rbs, false_src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .collect();
    assert!(
        diags.is_empty(),
        "a falsey RBS condition must not leave a possible-nil arm, got {diags:?}"
    );
}

/// rigor-rs#1258: a project `sig/` return the port cannot intern (`Time`,
/// `Comparable`, generic classes, unions, overloads, aliases, procs, records,
/// singletons, `BasicObject`, tuples, `self`, `instance`) still proves the
/// condition truthy, so the nil arm does not stay live. `nil` proves it falsey
/// (`unless`'s then-arm runs; `flow.always-truthy-condition` fires as on the
/// reference). Every row was probed against the pinned reference: the
/// reference's `def.return-type-mismatch` is an unported coverage gap, so the
/// port-side assertion checks the possible-nil row is gone.
#[test]
fn non_internable_rbs_returns_narrow_condition_1258() {
    let sigs = [
        ("Time", "m_time", "Time"),
        ("Comparable", "m_comp", "Comparable"),
        ("Enumerable", "m_enum", "Enumerable[Integer]"),
        ("Enumerator", "m_enumr", "Enumerator[Integer, void]"),
        ("union", "m_union", "(Integer | String)"),
        (
            "overload",
            "m_over",
            "String | (Integer) -> Integer",
        ),
        ("alias", "m_alias", "str"),
        ("proc", "m_proc", "^() -> Integer"),
        ("record", "m_rec", "{ a: Integer }"),
        ("singleton", "m_sing", "singleton(Foo)"),
        ("BasicObject", "m_basic", "BasicObject"),
        ("tuple", "m_tuple", "[Integer, String]"),
        ("self", "m_self", "self"),
        ("instance", "m_inst", "instance"),
    ];
    // One project-sig load covers every shape, explicit and implicit.
    let mut rbs = String::from("type str = String\nclass Foo\n");
    for (_, method, ret) in sigs {
        rbs.push_str(&format!("  def {method}: () -> {ret}\n"));
    }
    rbs.push_str("end\n");
    let mut src = String::from("class Foo\n");
    for (_, method, _) in sigs {
        src.push_str(&format!("  def {method} = 1\n"));
    }
    src.push_str("  def go\n    c = nil\n");
    for (_, method, _) in sigs {
        src.push_str(&format!("    c = 1 if {method}\n    c.succ\n"));
    }
    src.push_str("  end\nend\n");
    for (_, method, _) in sigs {
        src.push_str(&format!(
            "c = nil\nc = 1 if Foo.new.{method}\nc.succ\n"
        ));
    }
    let diags = run_with_project_sig("1258-shapes", &rbs, src.as_bytes());
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert!(
        !ids.contains(&CALL_POSSIBLE_NIL_RECEIVER),
        "all non-internable shapes must narrow, got {diags:?}"
    );

    // `nil` is falsey: `y = 1 unless m` always runs, and the reference emits
    // always-truthy (the unported `def.return-type-mismatch` is ignored).
    let nil_rbs = "class Foo\n  def m: () -> nil\nend\n";
    let nil_src = "class Foo\n  def m = 1\n  def go\n    y = 1 unless m\n    y.succ\n  end\nend\ny = 1 unless Foo.new.m\ny.succ\n";
    let ids: Vec<_> = run_with_project_sig("1258-nil", nil_rbs, nil_src.as_bytes())
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(
        ids,
        [FLOW_ALWAYS_TRUTHY_CONDITION, FLOW_ALWAYS_TRUTHY_CONDITION],
        "nil return falsey rows"
    );

    // Must-still-fire controls: `bool`, nilable `Time?`, `untyped`, and a
    // body the port cannot type with no RBS declaration all keep both arms.
    let ctrl_rbs = "class Foo\n  def maybe: () -> bool\n  def opt: () -> Time?\n  def unk: () -> untyped\nend\n";
    let ctrl_src = "class Foo\n  def maybe = compute\n  def opt = compute\n  def unk = compute\nend\nc = nil\nc = 1 if Foo.new.maybe\nc.succ\nd = nil\nd = 1 if Foo.new.opt\nd.succ\ne = nil\ne = 1 if Foo.new.unk\ne.succ\n";
    let ids: Vec<_> = run_with_project_sig("1258-ctrl", ctrl_rbs, ctrl_src.as_bytes())
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(
        ids,
        [
            CALL_POSSIBLE_NIL_RECEIVER,
            CALL_POSSIBLE_NIL_RECEIVER,
            CALL_POSSIBLE_NIL_RECEIVER
        ],
        "bool/opt/untyped controls"
    );
    let no_sig = "class Foo\n  def yes = compute\nend\nc = nil\nc = 1 if Foo.new.yes\nc.succ\n";
    let ids: Vec<_> = run(no_sig.as_bytes()).iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "no-sig untyped body control");
}

/// rigor-rs#1258: no-`sig/` literal-body overrides of `Object` / `Kernel`
/// methods still narrow by the RBS declaration's truthiness (the reference
/// dispatches to RBS ahead of the body). Covers explicit and implicit rows,
/// plus the private implicit-only Kernel names, with an override control that
/// must still fire.
#[test]
fn object_kernel_overrides_narrow_condition_1258() {
    let explicit_names = [
        "dup",
        "clone",
        "freeze",
        "itself",
        "tap",
        "yield_self",
        "extend",
        "to_enum",
        "enum_for",
        "method",
        "public_method",
        "singleton_method",
    ];
    for name in explicit_names {
        let src = format!(
            "class Foo\n  def {name} = 1\nend\nc = nil\nc = 1 if Foo.new.{name}\nc.succ\n"
        );
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "explicit {name}: got {diags:?}");
    }
    for name in explicit_names
        .iter()
        .copied()
        .chain(["caller", "caller_locations", "loop", "rand", "untrace_var"])
    {
        let src = format!(
            "class Foo\n  def {name} = 1\n  def go\n    c = nil\n    c = 1 if {name}\n    c.succ\n  end\nend\n"
        );
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "implicit {name}: got {diags:?}");
    }
    // Control: a related override of a project method still degrades its
    // literal return, so the nil arm stays live.
    let ctrl = b"class O\n  def flag = 1\nend\nclass P < O\n  def flag = nil\nend\nc = nil\nc = 1 if O.new.flag\nc.succ\n";
    let ids: Vec<_> = run(ctrl).iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "override control");
}

/// rigor-rs#1310: a project class with no RBS whose public `Object` / `Kernel`
/// name is defined by a macro or factory — `attr_*`, `define_method`,
/// Forwardable's `def_delegator`, or a `Struct` / `Data` member — answers
/// `Dynamic`, not the `Object` RBS return. Every row below was probed silent
/// on reference `v0.4.8` (Ruby 4.0.5).
#[test]
fn object_rbs_fallback_yields_to_discovered_definers_1310() {
    let names = [
        "hash",
        "display",
        "inspect",
        "to_s",
        "methods",
        "object_id",
        "instance_variables",
        "frozen?",
        "method",
        "then",
        "freeze",
        "dup",
        "itself",
        "tap",
        "extend",
        "singleton_class",
    ];
    let attr_list = names.iter().map(|n| format!(":{n}")).collect::<Vec<_>>().join(", ");
    for attr in ["attr_reader", "attr_accessor"] {
        let mut src = format!("class Foo\n  {attr} {attr_list}\nend\n");
        for name in names {
            src.push_str(&format!("Foo.new.{name}.upcase\n"));
        }
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "{attr} all names: got {diags:?}");
    }
    for quote in ['"', '\''] {
        let mut src = String::from("class Foo\n");
        for name in names {
            let literal = if quote == '"' { format!("\"{name}\"") } else { format!(":{name}") };
            src.push_str(&format!("  define_method({literal}) {{ 1 }}\n"));
        }
        src.push_str("end\n");
        for name in names {
            src.push_str(&format!("Foo.new.{name}.upcase\n"));
        }
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "define_method {quote} names: got {diags:?}");
    }
    for src in [
        &b"class Commit\n  attr_reader :hash\n  def initialize(hash)\n    @hash = hash\n  end\nend\nputs Commit.new(\"deadbeef\").hash.upcase\n"[..],
        &b"class Widget\n  attr_accessor :display\nend\nw = Widget.new\nw.display = \"block\"\nw.display.upcase\n"[..],
        &b"class Foo\n  attr_accessor :display\nend\n1 + Foo.new.display\nInteger.sqrt(Foo.new.display)\nraise Foo.new.display\n"[..],
        &b"require \"forwardable\"\nclass Foo\n  extend Forwardable\n  def_delegator :@x, :hash\nend\nFoo.new.hash.upcase\n"[..],
        &b"class Foo < Struct.new(:display, :hash)\nend\nFoo.new(\"x\", \"y\").display.upcase\nFoo.new(\"x\", \"y\").hash.upcase\n"[..],
        &b"class Foo < Data.define(:display, :hash)\nend\nFoo.new(\"x\", \"y\").display.upcase\nFoo.new(\"x\", \"y\").hash.upcase\n"[..],
        &b"Foo = Struct.new(:display, :hash)\nFoo.new(\"x\", \"y\").display.upcase\nFoo.new(\"x\", \"y\").hash.upcase\n"[..],
        &b"Foo = Data.define(:display, :hash)\nFoo.new(\"x\", \"y\").display.upcase\nFoo.new(\"x\", \"y\").hash.upcase\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silent for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }

    // The Dynamic answer restores the reference's possible-nil diagnostic
    // for a name whose RBS return the port cannot intern.
    let method_src = "class Foo\n  attr_accessor :method\nend\nc = nil\nc = 1 if Foo.new.method\nc.succ\n";
    let ids: Vec<_> = run(method_src.as_bytes())
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "attr_accessor :method");

    // A plain `def hash` keeps the body path and the reference's Integer
    // answer (the `Object` RBS return is not consulted ahead of it).
    let plain_def = b"class Foo\n  def hash = @h\nend\nFoo.new.hash.upcase\n";
    let diags = run(plain_def);
    assert_eq!(diags.len(), 1, "plain def hash: {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for Integer");

    // A class with its own RBS is untouched: its declared `Integer` return
    // still answers ahead of the `attr_reader` body.
    let rbs = "class Foo\n  def hash: () -> Integer\nend\n";
    let src = b"class Foo\n  attr_reader :hash\nend\nFoo.new.hash.upcase\n";
    let diags = run_with_project_sig("1310-own-rbs", rbs, src);
    assert_eq!(diags.len(), 1, "own RBS: {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for Integer");
}

/// rigor-rs#1325: a non-member `Object` / `Kernel` name on a closed
/// `Struct` / `Data` header class (a member carrier) and a name introduced by
/// `send(:define_method, …)` / `__send__(:define_method, …)` answer Dynamic,
/// not the `Object` RBS return. Every row below was probed silent on reference
/// `v0.4.8` (Ruby 4.0.5).
#[test]
fn object_rbs_fallback_nonmember_carriers_and_sent_define_method_1325() {
    for src in [
        &b"class Foo < Struct.new(:a)\nend\nFoo.new(1).to_s.squish\nFoo.new(1).hash.upcase\n"[..],
        &b"class Foo < Data.define(:a)\nend\nFoo.new(1).to_s.squish\nFoo.new(1).hash.upcase\n"[..],
        &b"class Foo < Struct.new(:a)\nend\nFoo.new(1).display.upcase\n"[..],
        &b"class Foo < Class.new(Struct.new(:a))\nend\nFoo.new(1).to_s.squish\nFoo.new(1).hash.upcase\n"[..],
        &b"class Foo < Struct.new(\"Named\", :a)\nend\nFoo.new(1).to_s.squish\nStruct::Named.new(1).to_s.squish\n"[..],
        &b"class Foo\n  send(:define_method, :hash) { \"x\" }\nend\nFoo.new.hash.upcase\n"[..],
        &b"class Foo\n  __send__(:define_method, :hash) { \"x\" }\nend\nFoo.new.hash.upcase\n"[..],
        &b"class Foo\n  public_send(:define_method, :hash) { \"x\" }\nend\nFoo.new.hash.upcase\n"[..],
        &b"class Foo\n  self.send(:define_method, :hash) { \"x\" }\nend\nFoo.new.hash.upcase\n"[..],
        &b"class Foo\n  send(:define_method, \"hash\") { \"x\" }\nend\nFoo.new.hash.upcase\n"[..],
        &b"class Foo\n  send(:define_method, :display) { \"x\" }\nend\nFoo.new.display.upcase\n"[..],
        &b"class Foo\n  class << self\n    send(:define_method, :hash) { \"x\" }\n  end\nend\nFoo.hash.upcase\n"[..],
        &b"class Foo < Struct.new(:a)\n  def hash = @h\nend\nFoo.new(1).hash.upcase\n"[..],
        // v0.5.1 #3653 records a constant-receiver `Other.send(:define_method)`
        // too (v0.4.9 left the Integer fallback and reported `upcase`).
        &b"class Foo; end\nFoo.send(:define_method, :hash) { \"x\" }\nFoo.new.hash.upcase\n"[..],
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silent for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }

    // Must-still-fire controls: an open or empty member list keeps the
    // nominal fallback, a subclass is nominal, and another name still gets
    // the Object fallback.
    for src in [
        &b"F = [:a]\nclass Foo < Struct.new(*F)\nend\nFoo.new(1).to_s.squish\nFoo.new(1).hash.upcase\n"[..],
        &b"class Foo < Data.define()\nend\nFoo.new.to_s.squish\nFoo.new.hash.upcase\n"[..],
        &b"class Foo < Struct.new(:a)\nend\nclass Bar < Foo\nend\nBar.new(1).to_s.squish\nBar.new(1).hash.upcase\n"[..],
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 2, "control {:?}: {diags:?}", String::from_utf8_lossy(src));
        assert!(diags.iter().all(|d| d.rule_id == CALL_UNDEFINED_METHOD));
    }
    for (src, expected) in [
        (
            &b"class Foo\n  attr_writer :hash\nend\nFoo.new.hash.upcase\n"[..],
            "undefined method `upcase' for Integer",
        ),
        (
            &b"class Foo\n  send(:define_method, :hash) { \"x\" }\nend\nFoo.new.to_s.squish\n"[..],
            "undefined method `squish' for String",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "control {:?}: {diags:?}", String::from_utf8_lossy(src));
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, expected);
    }

    // A class with its own RBS is untouched: its declared `Integer` return
    // still answers ahead of both the carrier and discovered declines.
    let rbs = "class Foo\n  def hash: () -> Integer\nend\n";
    let src = b"class Foo < Struct.new(:a)\nend\nFoo.new(1).hash.upcase\n";
    let diags = run_with_project_sig("1325-own-rbs-struct", rbs, src);
    assert_eq!(diags.len(), 1, "own RBS on struct header: {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for Integer");
    let src = b"class Foo\n  send(:define_method, :hash) { \"x\" }\nend\nFoo.new.hash.upcase\n";
    let diags = run_with_project_sig("1325-own-rbs-send", rbs, src);
    assert_eq!(diags.len(), 1, "own RBS with send define_method: {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `upcase' for Integer");
}

/// rigor-rs#1258: tier 4b consults RBS before the project-body absence and
/// before the overridable degrade, and `.class` on a known receiver is
/// truthy (while a Dynamic receiver stays unknown like the reference).
#[test]
fn rbs_dispatch_precedes_body_and_override_1258() {
    // `def yes = compute` has no body answer, but the sig's `true` answers.
    let rbs = "class Foo\n  def yes: () -> true\nend\n";
    let yes_src = "class Foo\n  def yes = compute\n  def go\n    c = nil\n    c = 1 if yes\n    c.succ\n  end\nend\nc = nil\nc = 1 if Foo.new.yes\nc.succ\n";
    let ids: Vec<_> = run_with_project_sig("1258-yes", rbs, yes_src.as_bytes())
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(
        ids,
        [FLOW_ALWAYS_TRUTHY_CONDITION, FLOW_ALWAYS_TRUTHY_CONDITION],
        "yes explicit+implicit"
    );
    // Control: a `bool` sig over the same untyped body keeps both arms.
    let bool_rbs = "class Foo\n  def yes: () -> bool\nend\n";
    let explicit = "class Foo\n  def yes = compute\nend\nc = nil\nc = 1 if Foo.new.yes\nc.succ\n";
    let ids: Vec<_> = run_with_project_sig("1258-yes-bool", bool_rbs, explicit.as_bytes())
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "bool control");

    // `instance_return_overridden` used to return Dynamic before RBS.
    let overridden =
        "class O\n  def to_s = \"o\"\nend\nclass P < O\n  def to_s = \"p\"\nend\nc = nil\nc = 1 if O.new.to_s\nc.succ\n";
    let diags = run(overridden.as_bytes());
    assert!(diags.is_empty(), "overridden to_s: got {diags:?}");

    // `.class` on a known receiver is a truthy Class object; a Dynamic
    // receiver stays untyped (probed: the reference fires there).
    for src in [
        "class Foo\nend\nc = nil\nc = 1 if Foo.new.class\nc.succ\n",
        "class Foo\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
        "class Foo\n  def go\n    c = nil\n    c = 1 if \"a\".class\n    c.succ\n  end\nend\n",
    ] {
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), ".class row: {src} got {diags:?}");
    }
    let dyn_class = "def f(x)\n  c = nil\n  c = 1 if x.class\n  c.succ\nend\n";
    let ids: Vec<_> = run(dyn_class.as_bytes()).iter().map(|d| d.rule_id).collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "dynamic .class control");
}

/// rigor-rs#1311: every other reader of the RBS truthiness marker (`nil?`,
/// `&.`, chained `.to_s`), the call shapes that were dropped (implicit-self
/// arguments, block calls, overloads chosen by argument type), the definer
/// shapes (`attr_reader` on implicit self, generic type aliases), and `.class`
/// on receivers the port leaves untyped must narrow like the reference.
/// Every row was probed against pin `v0.4.8`; the reference's unported
/// `def.return-type-mismatch` is ignored.
#[test]
fn rbs_truthiness_reads_shapes_and_untyped_class_1311() {
    let rbs = "type t[T] = T\nclass Foo\n  def tim: () -> Time\n  def opt: () -> Time?\n  def m_arg: (Integer) -> Time\n  def m_str: (Integer) -> String\n  def m_blk: () { () -> void } -> Time\n  def m_nil: () { () -> void } -> nil\n  def m_over: (Integer) -> Time | (String) -> nil\n  attr_reader m_attr: Time\n  attr_reader m_opt: Time?\n  def m_alias: () -> t[String]\n  def m_alias_opt: () -> t[String?]\nend\n";
    let src = concat!(
        "class Foo\n",
        "  def tim = 1\n  def opt = 1\n  def m_arg(x) = 1\n  def m_str(x) = 1\n",
        "  def m_blk = 1\n  def m_nil = 1\n  def m_over(x) = 1\n",
        "  attr_reader :m_attr\n  attr_reader :m_opt\n",
        "  def m_alias = 1\n  def m_alias_opt = 1\n",
        "  def go\n",
        "    c = 1\n    c = nil if Foo.new.tim.nil?\n    c.succ\n",
        "    t = Foo.new.tim\n    d = 1\n    d = nil if t.nil?\n    d.succ\n",
        "    e = nil\n    e = 1 if Foo.new.tim&.to_s\n    e.succ\n",
        "    f = nil\n    f = 1 if Foo.new.tim.to_s\n    f.succ\n",
        "    g = nil\n    g = 1 if m_arg(1)\n    g.succ\n",
        "    h = nil\n    h = 1 if m_str(1)\n    h.succ\n",
        "    i = nil\n    i = 1 if m_blk { 2 }\n    i.succ\n",
        "    j = nil\n    j = 1 if m_over(1)\n    j.succ\n",
        "    k = nil\n    k = 1 if m_attr\n    k.succ\n",
        "    l = nil\n    l = 1 if m_alias\n    l.succ\n",
        "  end\n",
        "end\n",
        "c = nil\nc = 1 if Foo.new.m_arg(1)\nc.succ\n",
        "d = nil\nd = 1 if Foo.new.m_blk { 2 }\nd.succ\n",
        "e = nil\ne = 1 if Foo.new.m_over(1)\ne.succ\n",
        "f = nil\nf = 1 if Foo.new.m_alias\nf.succ\n",
        // A falsey overload selected by argument type keeps the other arm.
        "g = 1\ng = nil if Foo.new.m_over(\"s\")\ng.succ\n",
    );
    let diags = run_with_project_sig("1311-reads-shapes", rbs, src.as_bytes());
    assert!(
        !diags.iter().any(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER),
        "all truthiness reads/shapes must narrow, got {diags:?}"
    );

    // Must-still-fire controls: nilable returns, nilable attr_reader, nilable
    // generic alias, safe navigation on nilable, and an untyped overload arg.
    let controls = [
        "class Foo\n  def opt = 1\nend\nc = nil\nc = 1 if Foo.new.opt&.to_s\nc.succ\n",
        "class Foo\n  attr_reader :m_opt\n  def go\n    c = nil\n    c = 1 if m_opt\n    c.succ\n  end\nend\n",
        "class Foo\n  def m_alias_opt = 1\nend\nc = nil\nc = 1 if Foo.new.m_alias_opt\nc.succ\n",
        "class Foo\n  def m_over(x) = 1\nend\ndef f(x)\n  c = nil\n  c = 1 if Foo.new.m_over(x)\n  c.succ\nend\n",
    ];
    for (i, control) in controls.iter().enumerate() {
        let ids: Vec<_> = run_with_project_sig("1311-controls", rbs, control.as_bytes())
            .iter()
            .map(|d| d.rule_id)
            .collect();
        assert_eq!(
            ids,
            [CALL_POSSIBLE_NIL_RECEIVER],
            "nilable control {i}: {control}"
        );
    }
    // A falsey block overload still proves the condition falsey.
    let falsey_block = "class Foo\n  def m_nil = 1\nend\nc = nil\nc = 1 if Foo.new.m_nil { 2 }\nc.succ\n";
    let ids: Vec<_> = run_with_project_sig("1311-falsey-block", rbs, falsey_block.as_bytes())
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(ids, [FLOW_ALWAYS_TRUTHY_CONDITION], "falsey block control");
}

/// rigor-rs#1311: `.class` on receivers the port leaves untyped (literals,
/// `__FILE__`, Kernel helpers, anonymous struct instances, ivars typed by the
/// class-level write census) is a truthy Class object, while a genuinely
/// Dynamic receiver still keeps the nil arm live.
#[test]
fn class_on_untyped_receivers_is_truthy_1311() {
    let rbs = "class Foo\n  def tim: () -> Time\nend\n";
    let rows = [
        "c = nil\nc = 1 if /a/.class\nc.succ\n",
        "c = nil\nc = 1 if ->{}.class\nc.succ\n",
        "c = nil\nc = 1 if __FILE__.class\nc.succ\n",
        "c = nil\nc = 1 if binding.class\nc.succ\n",
        "c = nil\nc = 1 if method(:p).class\nc.succ\n",
        "c = nil\nc = 1 if Struct.new(:a).new(1).class\nc.succ\n",
        "class Foo\nend\nc = nil\nc = 1 if Foo.class\nc.succ\n",
        "class Foo\n  def initialize\n    @x = \"s\"\n  end\n  def go\n    c = nil\n    c = 1 if @x.class\n    c.succ\n  end\nend\n",
        "def f\n  @x = \"s\"\n  c = nil\n  c = 1 if @x.class\n  c.succ\nend\n",
    ];
    for row in rows {
        let diags = run_with_project_sig("1311-class", rbs, row.as_bytes());
        assert!(diags.is_empty(), ".class row: {row} got {diags:?}");
    }
    let controls = [
        "def f(x)\n  c = nil\n  c = 1 if x.class\n  c.succ\nend\n",
        "def f\n  c = nil\n  c = 1 if @y.class\n  c.succ\nend\n",
        "def f\n  c = nil\n  c = 1 if yield.class\n  c.succ\nend\n",
        "class Foo\n  def go\n    c = nil\n    c = 1 if super.class\n    c.succ\n  end\nend\n",
        "def f\n  c = nil\n  c = 1 if UnknownConst.class\n  c.succ\nend\n",
        "class Foo\n  def initialize(x)\n    @x = x\n  end\n  def go\n    c = nil\n    c = 1 if @x.class\n    c.succ\n  end\nend\n",
    ];
    for control in controls {
        let ids: Vec<_> = run_with_project_sig("1311-class-controls", rbs, control.as_bytes())
            .iter()
            .map(|d| d.rule_id)
            .collect();
        assert_eq!(
            ids,
            [CALL_POSSIBLE_NIL_RECEIVER],
            "dynamic .class control: {control}"
        );
    }
}

/// rigor-rs#1312: `self.class` inside an RBS-known module answers
/// `Dynamic[Class]` on the reference (`meta_class` checks `rbs_module?`) and
/// does not narrow; a module without RBS stays truthy. An RBS intersection
/// takes its first member carrying static evidence, so `bool & Integer` keeps
/// both arms (`bool` is evidence with unknown truthiness) while
/// `Integer & bool` reads truthy from `Integer`.
#[test]
fn rbs_module_self_class_and_bool_intersection_1312() {
    let rbs = "module M\n  def go: () -> void\nend\nclass Foo\n  def m: () -> (bool & Integer)\n  def m_rev: () -> (Integer & bool)\nend\n";
    let module_src = "module M\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n";
    let ids: Vec<_> = run_with_project_sig("1312-module", rbs, module_src.as_bytes())
        .iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "RBS module self.class");

    // Core RBS modules (`Comparable`, `Kernel`) match the reference; a module
    // without RBS and a class keep `self.class` truthy (both silent).
    for src in [
        "module Comparable\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
        "module Kernel\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
    ] {
        let ids: Vec<_> = run(src.as_bytes()).iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "core RBS module: {src}");
    }
    for src in [
        "module N\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
        "class Foo\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
        "module M\n  def self.go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
    ] {
        let diags = run(src.as_bytes());
        assert!(diags.is_empty(), "must-still-fire control: {src} got {diags:?}");
    }

    let intersection_src = "class Foo\n  def m = compute\n  def m_rev = compute\nend\nc = nil\nc = 1 if Foo.new.m\nc.succ\nd = nil\nd = 1 if Foo.new.m_rev\nd.succ\n";
    let ids: Vec<_> = run_with_project_sig("1312-intersection", rbs, intersection_src.as_bytes())
        .iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(ids, [CALL_POSSIBLE_NIL_RECEIVER], "bool & Integer fires, Integer & bool silent");
}

/// rigor-rs#1343: the unified evidence/truthiness walk keeps `top` apart from
/// `untyped`, reads an intersection's first static-evidence member, and keeps
/// alias-RHS intersections structured. The #1343 FP rows stay silent while
/// the opposite-direction coverage rows (and the near controls `bool & Integer`,
/// `top | Integer`, `bool`, `Integer?`) still fire.
#[test]
fn intersection_evidence_walk_1343() {
    let rbs = "\
class Nd
end
interface _N
end
interface _Foo
end
type b = top | Integer
type nd = Nd & _N
type zz = Integer & bool
type zz2 = (Integer & _Foo) | String
class Foo
  def m_top_int: () -> ((top | Integer) & String)
  def m_top_bool: () -> ((top | bool) & Integer)
  def m_top_nil: () -> ((top | nil) & Integer)
  def m_alias_b: () -> (b & Integer)
  def m_alias_nd: () -> (nd & Comparable)
  def m_alias_zz: () -> (zz & String)
  def m_top: () -> (top & Integer)
  def m_untyped: () -> (untyped & Integer)
  def m_alias_zz2: () -> (zz2 & String)
  def m_untyped_q: () -> (untyped? & String)
  def m_iface_q: () -> (_Foo? & String)
  def m_bot: () -> (bot & Integer)
  def m_bool_int: () -> (bool & Integer)
  def m_plain_union_top: () -> (top | Integer)
  def m_plain_bool: () -> bool
  def m_plain_opt: () -> Integer?
end
";
    let run_row = |label: &str, method: &str| {
        let src = format!(
            "c = nil\nc = 1 if Foo.new.{method}\nc.succ\n"
        );
        run_with_project_sig(label, rbs, src.as_bytes())
            .iter()
            .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
            .count()
    };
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
            run_row(&format!("1343-silent-{method}"), method),
            0,
            "{method} must be silent (truthy)"
        );
    }
    for method in [
        "m_untyped_q",
        "m_iface_q",
        "m_bot",
        "m_bool_int",
        "m_plain_union_top",
        "m_plain_bool",
        "m_plain_opt",
    ] {
        assert_eq!(
            run_row(&format!("1343-fire-{method}"), method),
            1,
            "{method} must still fire (unknown truthiness)"
        );
    }
}

/// rigor-rs#1351: an intersection return reaching a `type` alias in the
/// method-return context expands the alias (matching the reference's loader
/// expander) instead of skipping it and landing on the next member; a generic
/// class/method intersection return substitutes its type argument before the
/// evidence walk, so `Box[top]` stays silent while `Box[Integer]` still fires.
/// Constants keep the reference's no-expander translation.
#[test]
fn rbs_intersection_alias_and_generic_arg_1351() {
    let rbs = "\
type ali = Integer
type alo = top | Integer
class Nd
end
class Box[T]
  def v1: () -> (T? & String)
end
class Mk
  def self.t: () -> Box[top]
  def self.tn: () -> Box[nil]
  def self.tb: () -> Box[bot]
  def self.ti: () -> Box[Integer]
end
class G
  def self.m: [X] (X) -> (X? & String)
end
class Foo
  def self.a1: () -> ((ali & String) | bot)
  def self.a2: () -> ((ali & Nd) | bot)
  def self.a3: () -> ((top & ali & String) | bot)
  def self.a4: () -> ((ali & String) | (bot & Integer))
  def self.a5: () -> ((alo & String) | bot)
  def to_s: () -> ((ali & String) | bot)
end
KK: (ali & String) | bot
";
    let src = b"\
Foo.a1.bit_length
Foo.a1.nope
Foo.a1[:a]
Foo.a2.nope
Foo.a3.nope
Foo.a4.nope
Foo.a5.nope
Foo.new.to_s.bit_length
Foo.new.to_s.nope
KK.bit_length
KK.nope
";
    let diags = run_with_project_sig("1351-alias", rbs, src);
    let rows: Vec<(&str, &str)> = diags
        .iter()
        .map(|d| (d.rule_id, d.message.as_str()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for Integer"),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                "argument type mismatch at `[]' on Integer: expected int | Range[::int], got :a",
            ),
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for Integer"),
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for Integer"),
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for Integer"),
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for String"),
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for Integer"),
            (
                CALL_UNDEFINED_METHOD,
                "undefined method `bit_length' for String",
            ),
            (CALL_UNDEFINED_METHOD, "undefined method `nope' for String"),
        ],
        "F1 alias rows (singleton, instance, and the unexpanded constant control)"
    );

    let f2 = b"\
c = nil
c = 1 if Mk.t.v1
c.succ
d = 1
d = nil if Mk.tn.v1
d.succ
e = 1
e = nil if Mk.tb.v1
e.succ
f = nil
f = 1 if Mk.ti.v1
f.succ
g = 1
g = nil if G.m(nil)
g.succ
h = nil
h = 1 if G.m(1)
h.succ
";
    let diags = run_with_project_sig("1351-generic", rbs, f2);
    let rows: Vec<(&str, usize)> = diags
        .iter()
        .map(|d| {
            let line =
                f2[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1;
            (d.rule_id, line)
        })
        .collect();
    assert_eq!(
        rows,
        vec![(CALL_POSSIBLE_NIL_RECEIVER, 12), (CALL_POSSIBLE_NIL_RECEIVER, 18)],
        "only Box[Integer] and G.m(1) keep the unknown truthiness arm"
    );
}

/// rigor-rs#1351 interaction rows: a project-sig generic return whose receiver
/// class failed to build stays `Dynamic[top]` (#1357's failure guards), and an
/// overloaded truthiness return on a `Box[...]` receiver keeps #1358's
/// first-strict-overload selection after type-argument substitution.
#[test]
fn rbs_generic_failed_receiver_and_overload_1351() {
    let failed_rbs = "\
class Bad[T] < Missing
  def v1: () -> (T? & String)
  def self.m: () -> (T? & String)
end
class MkBad
  def self.t: () -> Bad[top]
end
";
    let failed_src = b"\
c = nil
c = 1 if MkBad.t.v1
c.succ
d = nil
d = 1 if Bad.new.v1
d.succ
e = nil
e = 1 if Bad.m
e.succ
";
    let lines = |src: &[u8], diags: &[Diagnostic]| -> Vec<usize> {
        diags
            .iter()
            .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
            .map(|d| src[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1)
            .collect()
    };
    let diags = run_with_project_sig("1351-failed-receiver", failed_rbs, failed_src);
    assert_eq!(
        lines(failed_src, &diags),
        vec![3, 6, 9],
        "failed-receiver generic returns must decline to Dynamic"
    );

    let overload_rbs = "\
class Box[T]
  def m1: (Integer) -> (T? & String) | (Integer) -> bool
  def m2: (Integer) -> bool | (Integer) -> (T? & String)
end
class Mk
  def self.t: () -> Box[top]
end
";
    let overload_src = b"\
c = nil
c = 1 if Mk.t.m1(1)
c.succ
d = nil
d = 1 if Mk.t.m2(1)
d.succ
";
    let diags = run_with_project_sig("1351-box-overload", overload_rbs, overload_src);
    assert_eq!(
        lines(overload_src, &diags),
        vec![6],
        "the first strict overload decides the Box[top] truthiness"
    );
}

/// rigor-rs#1351: `render_tos` mirrors `RBS::Types::*#to_s(level)`, so a union
/// or optional inside an intersection parenthesises as the reference prints it.
#[test]
fn render_tos_parenthesizes_union_in_intersection_1351() {
    let rbs = "\
class Nd
end
class Mx
end
class Foo
  def self.m: (Array[(Nd | String) & Mx] x) -> void
  def self.o: (Array[(Nd | String)? & Mx] y) -> void
  def self.p: (Array[(Nd & Mx) | String] z) -> void
  def self.q: (Array[(Nd & Mx)? | String] w) -> void
end
";
    let src = b"Foo.m(nil)\nFoo.o(nil)\nFoo.p(nil)\nFoo.q(nil)\n";
    let msgs: Vec<String> = run_with_project_sig("1351-render-tos", rbs, src)
        .into_iter()
        .filter(|d| d.rule_id == CALL_ARGUMENT_TYPE_MISMATCH)
        .map(|d| d.message)
        .collect();
    assert_eq!(
        msgs,
        vec![
            "argument type mismatch at parameter `x' of `m' on Foo: expected Array[(::Nd | ::String) & ::Mx], got nil",
            "argument type mismatch at parameter `y' of `o' on Foo: expected Array[(::Nd | ::String)? & ::Mx], got nil",
            "argument type mismatch at parameter `z' of `p' on Foo: expected Array[(::Nd & ::Mx) | ::String], got nil",
            "argument type mismatch at parameter `w' of `q' on Foo: expected Array[(::Nd & ::Mx)? | ::String], got nil",
        ]
    );
}

/// rigor-rs#1372 finding 1: a top-level alias wins over a namespaced alias
/// with the same leaf name in either declaration order, while a nested lookup
/// still resolves its own namespaced alias and `::id` reaches the root alias.
#[test]
fn leaf_name_alias_precedence_1372() {
    let ns_first = "\
module App
  type id = Integer
  class User
    def self.f: () -> id
    def self.abs: () -> ::id
  end
  class Inner
    def self.g: () -> id
    def self.abs: () -> ::id
  end
end
module Other
  type id = Symbol
  class User
    def self.f: () -> id
  end
end
type id = String
class User
  def self.first_id: () -> id
  def self.ids: () -> Array[id]
end
";
    let top_first = "\
type id = String
class User
  def self.first_id: () -> id
  def self.ids: () -> Array[id]
end
module App
  type id = Integer
  class User
    def self.f: () -> id
    def self.abs: () -> ::id
  end
  class Inner
    def self.g: () -> id
    def self.abs: () -> ::id
  end
end
module Other
  type id = Symbol
  class User
    def self.f: () -> id
  end
end
";
    let src = b"\
User.first_id.upcase
User.ids.each { |i| i.upcase }
App::User.f.upcase
App::User.abs.upcase
App::Inner.g.upcase
App::Inner.abs.upcase
Other::User.f.upcase
User.f.upcase
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    for (label, rbs) in [
        ("1372-alias-ns-first", ns_first),
        ("1372-alias-top-first", top_first),
    ] {
        let rows: Vec<(&str, usize, String)> = run_with_project_sig(label, rbs, src)
            .into_iter()
            .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    CALL_UNDEFINED_METHOD,
                    3,
                    "undefined method `upcase' for Integer".to_string()
                ),
                (
                    CALL_UNDEFINED_METHOD,
                    5,
                    "undefined method `upcase' for Integer".to_string()
                ),
            ],
            "{label}"
        );
    }
}

/// rigor-rs#1372 finding 2: a method type variable bound by two arguments is
/// the union of both, on the instance and singleton paths; equal arguments
/// stay the single type and a single argument is unchanged.
#[test]
fn repeated_type_var_args_union_1372() {
    let rbs = "\
class G
  def self.m: [X] (X) -> (X? & String)
  def self.two: [X] (X, X) -> (X? & String)
  def self.o2: [X] (X, X) -> (X | nil)
  def pick: [X] (X, X) -> X
  def m: [X] (X) -> (X? & String)
end
";
    let src = b"\
G.new.pick(nil, 'x').upcase
G.new.pick(1, 2.5).nan?
G.o2(nil, 1).succ
x = G.new.pick(nil, 1); puts 1 if x
c = nil; c = 1 if G.two(nil, 1); c.succ
c = nil; c = 1 if G.m(1); c.succ
G.new.pick(1, 2).succ
G.new.pick('a', 'b').upcase
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> = run_with_project_sig("1372-repeated-typevars", rbs, src)
        .into_iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                5,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                6,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
        ]
    );
}

/// rigor-rs#1372 finding 3: argument-derived type-variable binding declines
/// when the project defines the method in source (direct class or top-level
/// def), but not for an unrelated class or an inherited source definition.
#[test]
fn arg_binding_source_guard_1372() {
    let rbs = "\
class G
  def self.m: [X] (X) -> (X? & String)
  def m: [X] (X) -> (X? & String)
  def self.lst: [X] (X) -> Array[X]
end
";
    let src = b"\
class G
  def self.m(x) = x
  def m(x) = x
  def self.lst(x) = [x]
end
x = G.m(nil); puts 1 if x
x = G.new.m(nil); puts 1 if x
G.lst(nil).first.upcase
";
    let diags = run_with_project_sig("1372-source-guard", rbs, src);
    assert!(
        diags.is_empty(),
        "a direct source definition must decline argument binding: {diags:?}"
    );

    let line_of = |src: &[u8], off: usize| {
        src[..off].iter().filter(|&&b| b == b'\n').count() + 1
    };
    let unrelated = b"\
class Other
  def m(x) = x
end
x = G.new.m(nil); puts 1 if x
";
    let rows: Vec<(&str, usize)> = run_with_project_sig("1372-source-unrelated", rbs, unrelated)
        .iter()
        .map(|d| (d.rule_id, line_of(unrelated, d.start_offset)))
        .collect();
    assert_eq!(rows, vec![(FLOW_ALWAYS_TRUTHY_CONDITION, 4)]);

    let inherited = b"\
class Base
  def m(x) = x
end
class G < Base
end
x = G.new.m(nil); puts 1 if x
";
    let rows: Vec<(&str, usize)> = run_with_project_sig("1372-source-inherited", rbs, inherited)
        .iter()
        .map(|d| (d.rule_id, line_of(inherited, d.start_offset)))
        .collect();
    assert_eq!(rows, vec![(FLOW_ALWAYS_TRUTHY_CONDITION, 6)]);

    let toplevel = b"\
def m(x) = x
x = G.new.m(nil); puts 1 if x
";
    let diags = run_with_project_sig("1372-source-toplevel", rbs, toplevel);
    assert!(
        diags.is_empty(),
        "a top-level def declines argument binding: {diags:?}"
    );
}

/// rigor-rs#1372 findings 4 and 5: an intersection stops at a static member
/// the port cannot name instead of skipping to a later one, an optional with
/// an unbound member keeps its static evidence, and a literal type argument
/// substituted into a generic alias stays that literal.
#[test]
fn intersection_unsupported_and_literal_alias_arg_1372() {
    let rbs = "\
type rcd = { a: Integer }
type gid[T] = T
class Nd
  def nd: () -> Integer
end
class PL
  def self.c: () -> (Comparable & Nd)
  def self.e: () -> (Enumerable[Integer] & Nd)
  def self.r: () -> (rcd & String)
  def self.i: () -> (instance & String)
  def self.dy: () -> (untyped? & String)
  def self.un: [X] (Integer) -> (X? & String)
  def self.req: [X] (X) -> (X? & String)
  def self.g3: () -> gid[3]
  def self.its: () -> Array[instance]
  def self.ai: () -> Array[Integer]
  def id: [X] (X) -> X
end
";
    let src = b"\
PL.c.clamp(1, 2)
PL.e.first
PL.r.fetch(:a)
PL.i.hey
PL.dy.nope
PL.un(1).nope
c = nil; c = 1 if PL.dy; c.succ
c = nil; c = 1 if PL.req(Nd.new); c.succ
c = nil; c = 1 if PL.req([1]); c.succ
PL.g3.succ
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> =
        run_with_project_sig("1372-intersection-literal", rbs, src)
            .into_iter()
            .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
            .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                4,
                "undefined method `hey' for PL".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                7,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                8,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                9,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
        ]
    );
}

/// rigor-rs#1342: `self.class` in an RBS-known module is `Dynamic[Class]`
/// on the reference (`meta_class` checks `rbs_module?`), so chained calls
/// dispatch against the `Class` facet: `.nil?` folds to `false`, `.class`
/// stays truthy, safe navigation matches, and the wrapper itself still does
/// not narrow. Every row from #1342 plus must-still-fire controls.
#[test]
fn rbs_module_self_class_dynamic_nominal_dispatch_1342() {
    type Row = (&'static str, usize, usize);
    type Case = (&'static str, &'static str, Vec<Row>);
    let rbs = "module M\n  def go: () -> void\nend\n";
    let rows = |label: &str, src: &str| -> Vec<Row> {
        let bytes = src.as_bytes();
        run_with_project_sig(label, rbs, bytes)
            .into_iter()
            .map(|d| {
                let line = bytes[..d.start_offset]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                let line_start = bytes[..d.start_offset]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                (d.rule_id, line, d.start_offset - line_start + 1)
            })
            .collect()
    };

    let issue_rows: [Case; 5] = [
        (
            "1342-unless-nil",
            "module M\n  def go\n    y = nil\n    y = 2 unless self.class.nil?\n    y.succ\n  end\nend\n",
            vec![],
        ),
        (
            "1342-class-class",
            "module M\n  def go\n    c = nil\n    c = 1 if self.class.class\n    c.succ\n  end\nend\n",
            vec![],
        ),
        (
            "1342-safe-nav-class",
            "module M\n  def go\n    c = nil\n    c = 1 if self.class&.class\n    c.succ\n  end\nend\n",
            vec![],
        ),
        (
            "1342-not-nil",
            "module M\n  def go\n    y = nil\n    y = 2 if !self.class.nil?\n    y.succ\n  end\nend\n",
            vec![(FLOW_ALWAYS_TRUTHY_CONDITION, 4, 14)],
        ),
        // Reference fires `call.undefined-method@5:7` here; the port's
        // pre-existing exact-nil-local-in-def coverage gap keeps the dead
        // branch's `c` silent (base was silent too — safe coverage loss, no
        // possible-nil FP).
        (
            "1342-nil-branch-dead",
            "module M\n  def go\n    c = nil\n    c = 1 if self.class.nil?\n    c.succ\n  end\nend\n",
            vec![],
        ),
    ];
    for (label, src, expected) in issue_rows {
        assert_eq!(rows(label, src), expected, "{label}");
    }

    // Must-still-fire controls: `self.class` still does not narrow in the
    // RBS module, a dynamic receiver's `.nil?` / `.class` stays unknown, and
    // a literal `nil.nil?` still folds to `true`.
    let controls: [Case; 4] = [
        (
            "1342-control-module-truthy",
            "module M\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
            vec![(CALL_POSSIBLE_NIL_RECEIVER, 5, 7)],
        ),
        (
            "1342-control-dynamic-nil",
            "def f(x)\n  y = nil\n  y = 2 unless x.nil?\n  y.succ\nend\n",
            vec![(CALL_POSSIBLE_NIL_RECEIVER, 4, 5)],
        ),
        (
            "1342-control-dynamic-class",
            "def f(x)\n  c = nil\n  c = 1 if x.class\n  c.succ\nend\n",
            vec![(CALL_POSSIBLE_NIL_RECEIVER, 4, 5)],
        ),
        (
            "1342-control-literal-nil-question",
            "def f\n  if !nil.nil?\n    1\n  end\nend\n",
            vec![(FLOW_ALWAYS_TRUTHY_CONDITION, 2, 6)],
        ),
    ];
    for (label, src, expected) in controls {
        assert_eq!(rows(label, src), expected, "{label}");
    }

    // A module without RBS, a class, and a singleton `self` keep the truthy
    // marker and stay silent.
    for src in [
        "module N\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
        "class Foo\n  def go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
        "module M\n  def self.go\n    c = nil\n    c = 1 if self.class\n    c.succ\n  end\nend\n",
    ] {
        assert_eq!(
            rows("1342-control-silent", src),
            vec![],
            "silent control: {src}"
        );
    }
}

/// rigor-rs#1353: `Object#class` answers `singleton(C)` for core values and
/// `Nominal[C].class` answers `singleton(C)` (an RBS module answers
/// `Dynamic[Class]`), ported from the reference `meta_class` /
/// `constant_metaclass`. F1 source reopen rows, F2 witness/message rows, the
/// must-still-fire controls, and the failed-definition and union guards.
#[test]
fn meta_class_core_values_and_nominal_1353() {
    type Row = (&'static str, usize, usize, String);
    let rows = |label: &str, rbs: &str, src: &str| -> Vec<Row> {
        let bytes = src.as_bytes();
        run_with_project_sig(label, rbs, bytes)
            .into_iter()
            .map(|d| {
                let line = bytes[..d.start_offset]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                let line_start = bytes[..d.start_offset]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                (
                    d.rule_id,
                    line,
                    d.start_offset - line_start + 1,
                    d.message,
                )
            })
            .collect()
    };
    let undef = |line: usize, col: usize, method: &str, recv: &str| -> Row {
        (
            CALL_UNDEFINED_METHOD,
            line,
            col,
            format!("undefined method `{method}' for {recv}"),
        )
    };

    // F2: every core value literal answers its singleton class with the
    // reference's exact receiver spelling (including the block-call shape).
    for (src, line, col, recv) in [
        ("1.class.zork", 1, 9, "singleton(Integer)"),
        ("1.0.class.zork", 1, 11, "singleton(Float)"),
        ("'a'.class.zork", 1, 11, "singleton(String)"),
        (":a.class.zork", 1, 10, "singleton(Symbol)"),
        ("(1..2).class.zork", 1, 14, "singleton(Range)"),
        ("true.class.zork", 1, 12, "singleton(TrueClass)"),
        ("false.class.zork", 1, 13, "singleton(FalseClass)"),
        ("nil.class.zork", 1, 11, "singleton(NilClass)"),
        ("1.class { }.zork", 1, 13, "singleton(Integer)"),
    ] {
        assert_eq!(
            rows("1353-singleton", "", src),
            vec![undef(line, col, "zork", recv)],
            "{src}"
        );
    }

    // F1: reopening `class Class` in source must not let the project body
    // answer on `1.class` / `'a'.class`; the reference stops at the singleton.
    let reopen_src = "class Class\n  def zork = 'a'\n  def nilly = nil\nend\n1.class.zork\n";
    assert_eq!(
        rows("1353-src-reopen", "", reopen_src),
        vec![undef(5, 9, "zork", "singleton(Integer)")]
    );
    let reopen_src2 =
        "class Class\n  def zork = 'a'\n  def nilly = nil\nend\n'a'.class.nilly\n";
    assert_eq!(
        rows("1353-src-reopen2", "", reopen_src2),
        vec![undef(5, 11, "nilly", "singleton(String)")]
    );

    // sig/ reopening Class with `def class` keeps `1.class.zork` firing for
    // singleton(Integer); a `zork` declaration resolves it (silent), and a
    // later typo still fires for singleton(Integer).
    let class_rbs = "class Class\n  def class: () -> String\nend\n";
    assert_eq!(
        rows("1353-sig-reopen", class_rbs, "1.class.zork\n"),
        vec![undef(1, 9, "zork", "singleton(Integer)")]
    );
    let zork_rbs = "class Class\n  def zork: () -> String\nend\n";
    assert_eq!(rows("1353-sig-zork", zork_rbs, "1.class.zork\n"), vec![]);
    assert_eq!(
        rows("1353-sig-zork-nope", zork_rbs, "1.class.nope\n"),
        vec![undef(1, 9, "nope", "singleton(Integer)")]
    );

    // A project class (project sig) answers singleton(Foo) ahead of its own
    // `def class`; an open project class without RBS stays silent.
    let foo_rbs = "class Foo\nend\n";
    assert_eq!(
        rows(
            "1353-foo",
            foo_rbs,
            "class Foo\nend\nFoo.new.class.zork\n"
        ),
        vec![undef(3, 15, "zork", "singleton(Foo)")]
    );
    assert_eq!(
        rows(
            "1353-foo-defclass",
            foo_rbs,
            "class Foo\n  def class = 123\nend\nFoo.new.class.zork\n"
        ),
        vec![undef(4, 15, "zork", "singleton(Foo)")]
    );
    assert_eq!(
        rows("1353-foo-open", "", "class Foo\nend\nFoo.new.class.zork\n"),
        vec![]
    );

    // Nominal RBS module -> Dynamic[Class]: no singleton witness, but the
    // Class facet still resolves `.name` to String.
    let m_rbs = "module M\n  def f: () -> M\nend\nclass Foo\n  def f: () -> M\nend\n";
    assert_eq!(
        rows("1353-module", m_rbs, "Foo.new.f.class.nope\n"),
        vec![]
    );
    assert_eq!(
        rows("1353-module-name", m_rbs, "Foo.new.f.class.name.nope\n"),
        vec![undef(1, 22, "nope", "String")]
    );

    // Failed Class definition (#1357/#1363): meta_class still types
    // singleton(Integer), but the failed singleton build silences the chain.
    let fail_rbs = "class Class\n  include NoSuchMod\nend\n";
    assert_eq!(
        rows("1353-failed-class", fail_rbs, "1.class.zork\n"),
        vec![]
    );

    // A union receiver falls through to the later tiers (Class), never
    // collapsing to a member singleton.
    assert_eq!(
        rows(
            "1353-union",
            "",
            "x = 1\nx = 'a' if rand > 0.5\nx.class.zork\n"
        ),
        vec![]
    );
}

/// rigor-rs#1383 (slice 1): a `Singleton` receiver resolves the inherited
/// `Class` -> `Module` -> `Object` -> `Kernel` -> `BasicObject` instance
/// methods (and their `self`/`instance` returns) through the ordinary
/// instance-method overload tables, with the class object as receiver.
/// Covers findings 1 and 2 (first five rows), the plain-constant twin, module
/// object controls, source-definition precedence, and #1363's failed-base
/// guards.
#[test]
fn singleton_inherited_base_instance_methods_1383() {
    type Row = (&'static str, usize, usize, String);
    let rows = |label: &str, rbs: &str, src: &str| -> Vec<Row> {
        let bytes = src.as_bytes();
        let mut out: Vec<Row> = run_with_project_sig(label, rbs, bytes)
            .into_iter()
            .filter(|d| d.rule_id != "rbs.coverage.definition-build-failed")
            .map(|d| {
                let line = bytes[..d.start_offset]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                let line_start = bytes[..d.start_offset]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                (
                    d.rule_id,
                    line,
                    d.start_offset - line_start + 1,
                    d.message,
                )
            })
            .collect();
        out.sort_by_key(|r| (r.1, r.2, r.0));
        out
    };
    let undef = |line: usize, col: usize, method: &str, recv: &str| -> Row {
        (
            CALL_UNDEFINED_METHOD,
            line,
            col,
            format!("undefined method `{method}' for {recv}"),
        )
    };
    let nilrecv = |line: usize, col: usize, method: &str| -> Row {
        (
            CALL_POSSIBLE_NIL_RECEIVER,
            line,
            col,
            format!("possible nil receiver: `{method}' is undefined on NilClass"),
        )
    };
    let class_sig = "class Class\n  def zork: () -> String\nend\n";

    // Finding 1: a never-nil inherited base method on x.class used as a
    // condition; the nil branch is dead / the possible-nil channel is silent.
    for (label, src) in [
        ("1383-f1a", "y = 1.class.inspect ? 1 : nil\ny.succ\n"),
        ("1383-f1b", "y = StandardError.new.class.inspect ? 1 : nil\ny.succ\n"),
        ("1383-f1d", "x = 1.class.inspect\ny = x.nil? ? nil : 1\ny.succ\n"),
    ] {
        assert_eq!(rows(label, "", src), vec![], "{label}");
    }
    assert_eq!(
        rows("1383-f1c", "", "y = 1.class.inspect ? nil : 1\ny.succ\n"),
        vec![undef(2, 3, "succ", "nil")]
    );
    for (label, src) in [
        ("1383-f1e", "y = 1.class.zork ? 1 : nil\ny.succ\n"),
        ("1383-f1f", "c = nil\nc = 1 if 1.class.zork\nc.succ\n"),
    ] {
        assert_eq!(rows(label, class_sig, src), vec![], "{label}");
    }

    // Finding 2, first five rows: inherited base returns feed chained calls.
    assert_eq!(
        rows("1383-f2a", class_sig, "1.class.zork.nope\n"),
        vec![undef(1, 14, "nope", "String")]
    );
    assert_eq!(
        rows("1383-f2b", "", "1.class.inspect.nope\n"),
        vec![undef(1, 17, "nope", "String")]
    );
    assert_eq!(
        rows("1383-f2c", "", "1.class.hash.nope\n"),
        vec![undef(1, 14, "nope", "Integer")]
    );
    assert_eq!(
        rows("1383-f2d", "", "1.class.superclass.name.nope\n"),
        vec![undef(1, 25, "nope", "String")]
    );
    assert_eq!(
        rows("1383-f2e", "", "1.class.class.name.nope\n"),
        vec![undef(1, 20, "nope", "String")]
    );
    // The plain-constant twin (already an FP before #1377).
    assert_eq!(
        rows(
            "1383-const-inspect",
            "",
            "y = Integer.inspect ? 1 : nil\ny.succ\n"
        ),
        vec![]
    );

    // `self` returns on a class object stay the class object; block `tap`
    // keeps it and still honours break arms.
    for (src, line, col, recv) in [
        ("1.class.dup.zork", 1, 13, "singleton(Integer)"),
        ("1.class.itself.zork", 1, 16, "singleton(Integer)"),
        ("1.class.freeze.zork", 1, 16, "singleton(Integer)"),
        ("1.class.tap { |x| x }.zork", 1, 23, "singleton(Integer)"),
    ] {
        assert_eq!(
            rows("1383-self-return", "", src),
            vec![undef(line, col, "zork", recv)],
            "{src}"
        );
    }
    assert_eq!(
        rows(
            "1383-tap-break",
            "",
            "y = 1.class.tap { break 'a' }\ny.zork\n"
        ),
        vec![undef(2, 3, "zork", "\"a\"")]
    );

    // A module object is an instance of `Module`, not `Class`: `new` and
    // `superclass` stay undefined, while Module/Object/Kernel methods resolve.
    assert_eq!(
        rows("1383-mod-new", "", "Comparable.new\n"),
        vec![undef(1, 12, "new", "singleton(Comparable)")]
    );
    assert_eq!(
        rows("1383-mod-superclass", "", "Comparable.superclass\n"),
        vec![undef(1, 12, "superclass", "singleton(Comparable)")]
    );
    assert_eq!(
        rows("1383-mod-inspect", "", "Comparable.inspect.nope\n"),
        vec![undef(1, 20, "nope", "String")]
    );
    assert_eq!(
        rows("1383-mod-hash", "", "Comparable.hash.nope\n"),
        vec![undef(1, 17, "nope", "Integer")]
    );
    assert_eq!(
        rows("1383-mod-dup", "", "Comparable.dup.zork\n"),
        vec![undef(1, 16, "zork", "singleton(Comparable)")]
    );
    // A private base-instance method (`Kernel#select`, `puts`, `sleep`) is
    // not callable with an explicit receiver on a class object: the reference
    // keeps the chain Dynamic rather than minting `Kernel#select`'s
    // `Array[String]` (the mastodon `Account.select(...).find_remote` FP).
    assert_eq!(
        rows(
            "1383-private-base",
            "",
            "class Account\nend\nAccount.select([], [], []).find_remote('x')\n"
        ),
        vec![]
    );
    assert_eq!(
        rows(
            "1383-private-base-rbs",
            "",
            "Integer.select([], [], []).find_remote('x')\n"
        ),
        vec![]
    );
    // A top-level project-sig CLASS whose leaf collides with a nested stdlib
    // MODULE (`Digest::Instance`, `AST::Processor::Mixin`) must still read
    // `Class#new`, not the module base chain (snapshot fixtures 70 and 177).
    assert_eq!(
        rows(
            "1383-nested-module-leaf-instance",
            "class Instance\n  def clusters: () -> Array[untyped]\nend\n",
            "Instance.new\n"
        ),
        vec![]
    );
    assert_eq!(
        rows(
            "1383-nested-module-leaf-mixin",
            "class Mixin\n  def take: (Integer b) -> void\nend\n",
            "Mixin.new.take(1)\n"
        ),
        vec![]
    );

    // Source definitions on a source-only class win over the base RBS answer;
    // an RBS-known class keeps the reference's RBS dispatch answer.
    assert_eq!(
        rows(
            "1383-src-only-def",
            "",
            "class Foo\n  def self.inspect = nil\nend\ny = Foo.inspect ? 1 : nil\ny.succ\n"
        ),
        vec![
            (
                "flow.always-truthy-condition",
                4,
                5,
                "condition is always falsey (the surrounding flow proves it folds to a constant)"
                    .to_string()
            ),
            undef(5, 3, "succ", "nil"),
        ]
    );
    assert_eq!(
        rows(
            "1383-src-only-control",
            "",
            "class Foo\nend\ny = Foo.inspect ? 1 : nil\ny.succ\n"
        ),
        vec![]
    );
    assert_eq!(
        rows(
            "1383-core-source-def",
            "",
            "class Integer\n  def self.inspect = nil\nend\ny = 1.class.inspect ? 1 : nil\ny.succ\n"
        ),
        vec![]
    );
    assert_eq!(
        rows(
            "1383-class-reopen",
            "",
            "class Class\n  def inspect = nil\nend\ny = 1.class.inspect ? 1 : nil\ny.succ\n"
        ),
        vec![]
    );

    // Failed `Class` base (#1363): the inherited base surface must decline.
    let failed_class = "class Class\n  include NoSuchMod\nend\n";
    assert_eq!(
        rows(
            "1383-failed-class",
            failed_class,
            "y = 1.class.inspect ? 1 : nil\ny.succ\n"
        ),
        vec![nilrecv(2, 3, "succ")]
    );
    assert_eq!(
        rows(
            "1383-failed-class-chain",
            failed_class,
            "1.class.inspect.nope\n1.class.zork\n"
        ),
        vec![]
    );

    // Must-still-fire controls from #1377 / #1342.
    assert_eq!(
        rows("1383-ctrl-zork", "", "1.class.zork\n"),
        vec![undef(1, 9, "zork", "singleton(Integer)")]
    );
    assert_eq!(
        rows("1383-ctrl-name", "", "1.class.name.nope\n"),
        vec![undef(1, 14, "nope", "String")]
    );
}

/// rigor-rs#1383 Round 1: a `break` inside an `if`/`unless`/ternary predicate
/// must not re-enter the block call being typed (the `span_on_dead_branch`
/// stack overflow), and a `break` operand/guard reading a local written by a
/// nested statement or reached after control flow must not use the stale flat
/// overlay (`w = nil` -> nil PNR).
#[test]
fn block_break_predicate_recursion_and_stale_locals_1383() {
    let silent = |label: &str, rbs: &str, src: &str| {
        let d = run_with_project_sig(label, rbs, src.as_bytes());
        assert!(d.is_empty(), "{label}: expected silent, got {d:?}");
    };
    for (label, src) in [
        ("1383-rec-mod-if", "y = 1 if ARGV.each { |v| break 1 if v }\n"),
        ("1383-rec-ternary", "y = ARGV.each { |v| break 1 if v } ? 1 : nil\n"),
        ("1383-rec-unless", "unless ARGV.each { |v| break 1 if v }; p 1; end\n"),
        ("1383-rec-assign-if", "if (r = ARGV.each { |v| break 1 if v }); p 1; end\n"),
        ("1383-rec-return-if", "return if ARGV.each { |v| break 1 if v }\n"),
        ("1383-rec-any", "if ARGV.any? { |v| break true if v }; p 1; end\n"),
        (
            "1383-rec-prime",
            "def f(n)\n  self_minus_1 = n - 1\n  r = 2\n  x = 1\n  return false if r.times do\n    x = x.pow(2, n)\n    break if x == self_minus_1\n  end\nend\n",
        ),
    ] {
        silent(label, "", src);
    }
    silent(
        "1383-rec-sig-repo",
        "class Repo\nend\n",
        "if Repo.tap { |r| break 1 if r }; p 1; end\n",
    );
    for (label, src) in [
        (
            "1383-stale-if",
            "x = [1, 2].each { |v| w = nil; if v; w = 'a'; break w; end }\nx.first\n",
        ),
        (
            "1383-stale-orwrite",
            "x = [1, 2].each { |v| w = nil; w ||= 'a'; break w }\nx.first\n",
        ),
        (
            "1383-stale-else",
            "x = [1, 2].each { |v| w = nil; if rand > 1 then w = 'a' else w = 'b' end; break w }\nx.first\n",
        ),
        (
            "1383-stale-begin",
            "x = [1, 2].each { |v| w = nil; begin; w = 'a'; end; break w }\nx.first\n",
        ),
        (
            "1383-stale-case",
            "x = [1, 2].each { |v| w = nil; case v; when 1 then w = 'a'; break w; end }\nx.first\n",
        ),
        (
            "1383-stale-while",
            "x = [1, 2].each { |v| w = nil; while w.nil?; w = 'a'; end; break w }\nx.first\n",
        ),
        (
            "1383-stale-next",
            "x = [1, 2].each { |v| w = nil; next unless w; break w }\nx.first\n",
        ),
        (
            "1383-stale-unless",
            "x = [1, 2].each { |v| s = v.to_s; break unless s }\nx.first\n",
        ),
    ] {
        silent(label, "", src);
    }
    // Controls: the #1383 / #1388 finding-1 break rows keep matching.
    let undef = |label: &str, rbs: &str, src: &str, recv: &str| {
        let d = run_with_project_sig(label, rbs, src.as_bytes());
        assert_eq!(d.len(), 1, "{label}: {d:?}");
        assert_eq!(d[0].rule_id, CALL_UNDEFINED_METHOD, "{label}");
        assert!(
            d[0].message.ends_with(&format!("for {recv}")),
            "{label}: {}",
            d[0].message
        );
    };
    undef(
        "1383-break-literal",
        "",
        "y = [1].each { |x| break 'a' }\ny.zork\n",
        "\"a\" | Array",
    );
    undef(
        "1383-break-class",
        "",
        "y = 1.class.tap { break 'a' }\ny.zork\n",
        "\"a\"",
    );
    silent(
        "1383-break-repo-size",
        "class Repo\n  def self.open: () { (Repo) -> void } -> Repo\n  def size: () -> Integer\nend\n",
        "x = Repo.open { |r| break r.size }; x.succ\n",
    );
}

/// rigor-rs#1383 (step 2): `x.class` where the reference holds a wider carrier
/// than the port (conditional/block constant writes, block `break` arms,
/// literal-container/string folds to Tuple/Constant, `Array.new`/`Regexp.new`
/// lifts, refined `IntegerRange#abs`) declines `meta_class`, so `.class` falls
/// through to plain `Class`. Controls keep firing.
#[test]
fn meta_class_wider_receiver_declines_1383() {
    type Row = (&'static str, usize, usize, String);
    let rows = |label: &str, rbs: &str, src: &str| -> Vec<Row> {
        let bytes = src.as_bytes();
        run_with_project_sig(label, rbs, bytes)
            .into_iter()
            .map(|d| {
                let line = bytes[..d.start_offset]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                let line_start = bytes[..d.start_offset]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                (
                    d.rule_id,
                    line,
                    d.start_offset - line_start + 1,
                    d.message,
                )
            })
            .collect()
    };
    let undef = |line: usize, col: usize, method: &str, recv: &str| -> Row {
        (
            CALL_UNDEFINED_METHOD,
            line,
            col,
            format!("undefined method `{method}' for {recv}"),
        )
    };
    for (label, src) in [
        ("1383-f3a", "X = 1\nX = 'a' if ARGV.empty?\nX.class.zork\n"),
        ("1383-f3b", "X = 1\n[1].each { X = 'a' }\nX.class.zork\n"),
        ("1383-f3c", "X = 1.class\nX = String if ARGV.empty?\nX.zork\n"),
        ("1383-f3d", "x = 1.class { break 'a' }\nx.zork\n"),
        ("1383-f3e", "y = [1].each { |x| break 'a' }\ny.class.zork\n"),
        ("1383-f3f", "[1].uniq.class.zork\n"),
        ("1383-f3g", "Array.new(3).class.zork\n"),
        ("1383-f3h", "Regexp.new('a').class.zork\n"),
        ("1383-f3-map", "[1].map(&:to_s).class.zork\n"),
        ("1383-f3-dup", "[1].dup.class.zork\n"),
        ("1383-f3-rev", "[1].reverse.class.zork\n"),
        ("1383-f3-cmp", "[1].compact.class.zork\n"),
        ("1383-f3-flat", "[[1]].flatten.class.zork\n"),
        ("1383-f3-chars", "\"ab\".chars.class.zork\n"),
        ("1383-f3-keys", "{a: 1}.keys.class.zork\n"),
        ("1383-f3-toa", "{a: 1}.to_a.class.zork\n"),
    ] {
        assert_eq!(rows(label, "", src), vec![], "{label}");
    }
    // The #1383 comment row: `a.size.abs` is a refined non-negative-int on the
    // reference, so `.class` is plain Class.
    let ir_sig = "class IR\n  def self.a: () -> Array[Integer]\nend\n";
    assert_eq!(
        rows(
            "1383-comment-row",
            ir_sig,
            "a = IR.a; a.size.abs.class.zork\n"
        ),
        vec![]
    );
    // Controls: carriers the reference keeps as Nominal (or a Constant in the
    // eight metaclasses) still mint their singleton.
    for (label, src, line, col, recv) in [
        ("1383-ctrl-join", "[1].join.class.zork\n", 1, 16, "singleton(String)"),
        ("1383-ctrl-upcase", "\"a\".upcase.class.zork\n", 1, 18, "singleton(String)"),
        ("1383-ctrl-hashnew", "Hash.new(0).class.zork\n", 1, 19, "singleton(Hash)"),
        ("1383-ctrl-first", "[1].first.class.zork\n", 1, 17, "singleton(Integer)"),
        ("1383-ctrl-size", "[1].size.class.zork\n", 1, 16, "singleton(Integer)"),
        ("1383-ctrl-err", "StandardError.new.class.zork\n", 1, 25, "singleton(StandardError)"),
    ] {
        assert_eq!(
            rows(label, "", src),
            vec![undef(line, col, "zork", recv)],
            "{label}"
        );
    }
}

/// rigor-rs#1383 (step 3): singleton methods the port cannot see
/// (`Struct.new` / `Data.define` member-layout superclasses, module-attr
/// macros), an RBS `method_missing` on the singleton side, and refinements of
/// `class`.
#[test]
fn singleton_surface_invisible_methods_and_refinements_1383() {
    type Row = (&'static str, usize, usize, String);
    let rows = |label: &str, rbs: &str, src: &str| -> Vec<Row> {
        let bytes = src.as_bytes();
        run_with_project_sig(label, rbs, bytes)
            .into_iter()
            .map(|d| {
                let line = bytes[..d.start_offset]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                let line_start = bytes[..d.start_offset]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                (
                    d.rule_id,
                    line,
                    d.start_offset - line_start + 1,
                    d.message,
                )
            })
            .collect()
    };
    let undef = |line: usize, col: usize, method: &str, recv: &str| -> Row {
        (
            CALL_UNDEFINED_METHOD,
            line,
            col,
            format!("undefined method `{method}' for {recv}"),
        )
    };
    let foo_sig = "class Foo\n  def a: () -> Integer\nend\n";

    // Finding 4: Struct.new / Data.define superclass instances are member
    // carriers on the reference, so `.class` is plain Class.
    for (label, src) in [
        (
            "1383-f4-struct",
            "class Foo < Struct.new(:a); end\nFoo.new(1).class.members\n",
        ),
        (
            "1383-f4-data",
            "class Foo < Data.define(:a); end\nFoo.new(1).class.members\n",
        ),
    ] {
        assert_eq!(rows(label, foo_sig, src), vec![], "{label}");
    }
    // `cattr_accessor` defines the name on both sides; `attr_reader` only on
    // instances, and an unknown macro defines nothing visible to the table.
    for (label, src) in [
        (
            "1383-f4-cattr-instance",
            "class Foo\n  cattr_accessor :conf\nend\nFoo.new.class.conf\n",
        ),
        (
            "1383-f4-cattr-singleton",
            "class Foo\n  cattr_accessor :conf\nend\nFoo.conf\n",
        ),
    ] {
        assert_eq!(rows(label, foo_sig, src), vec![], "{label}");
    }
    assert_eq!(
        rows(
            "1383-f4-attr-control",
            foo_sig,
            "class Foo\n  attr_reader :conf\nend\nFoo.conf\n"
        ),
        vec![undef(4, 5, "conf", "singleton(Foo)")]
    );
    assert_eq!(
        rows(
            "1383-f4-macro-control",
            foo_sig,
            "class Foo\n  some_dsl :conf\nend\nFoo.conf\n"
        ),
        vec![undef(4, 5, "conf", "singleton(Foo)")]
    );

    // Finding 5: a project `sig/` singleton-side `method_missing` answers any
    // class-method name; the no-sig control still fires.
    let mm_sig =
        "class Integer\n  def self.method_missing: (Symbol, *untyped) -> untyped\nend\n";
    assert_eq!(
        rows("1383-f5-mm-sig", mm_sig, "1.class.nope\n"),
        vec![]
    );
    assert_eq!(
        rows("1383-f5-mm-control", "", "1.class.nope\n"),
        vec![undef(1, 9, "nope", "singleton(Integer)")]
    );

    // Finding 5: an in-effect `refine(String) { def class ... }` wins ahead
    // of meta_class; without `using` the refinement is not in effect.
    let refine_src = "module Zz\n  refine String do\n    def class = 1\n  end\nend\nusing Zz\n'a'.class.succ\n";
    assert_eq!(rows("1383-f5-refine", "", refine_src), vec![]);
    assert_eq!(
        rows(
            "1383-f5-refine-control",
            "",
            "module Zz\n  refine String do\n    def class = 1\n  end\nend\n'a'.class.succ\n"
        ),
        vec![undef(6, 11, "succ", "singleton(String)")]
    );
}

/// rigor-rs#1383 (step 4): a `Singleton` argument feeds the single-overload
/// argument-type-mismatch channel as a class object (`Class` acceptance), so
/// `Foo.new.t(1.class)` reports the reference's `got singleton(Integer)`.
#[test]
fn singleton_argument_atm_1383() {
    let rbs = "class Foo\n  def t: (String x) -> String\nend\n";
    let diags = run_with_project_sig("1383-singleton-atm", rbs, b"Foo.new.t(1.class)\n");
    assert_eq!(diags.len(), 1, "expected one ATM, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_ARGUMENT_TYPE_MISMATCH);
    assert_eq!(
        diags[0].message,
        "argument type mismatch at parameter `x' of `t' on Foo: expected String, got singleton(Integer)"
    );
    assert!(run_with_project_sig(
        "1383-singleton-atm-ok",
        "class Foo\n  def t: (Class x) -> String\nend\n",
        b"Foo.new.t(1.class)\n"
    )
    .is_empty());
}

/// rigor-rs#1352: overloads that disagree on truthiness answer the reference's
/// selected overload (its strict pass picks the first matching overload), not
/// an all-overloads agreement. The first-truthy rows stay silent; the
/// first-unknown/only-unknown and imprecise-argument controls still fire
/// `call.possible-nil-receiver`.
#[test]
fn overload_truthiness_selection_1352() {
    let rbs = "\
type str = String
class Foo
  def r_bool: () -> Integer | () -> bool
  def r_opt: () -> Integer | () -> Integer?
  def r_untyped: () -> Integer | () -> (untyped? & String)
  def r_false: () -> Integer | () -> false
  def r_nil: () -> Integer | () -> nil
  def r_bool_rev: () -> bool | () -> Integer
  def r_opt_rev: () -> Integer? | () -> Integer
  def r_untyped_rev: () -> (untyped? & String) | () -> Integer
  def r_bool_only: () -> bool
  def r_opt_only: () -> Integer?
  def r_untyped_only: () -> (untyped? & String)
  def m_over: (Integer) -> Integer | (String) -> nil
  def m_int_bool: (Integer) -> Integer | (Integer) -> bool
  def m_alias_strict: (str) -> nil | (String) -> Integer
  def m_union_arg: (Integer | String) -> Integer | (String) -> nil
end
";
    let src = b"class Foo
end
c0 = nil
c0 = 1 if Foo.new.r_bool
c0.succ
c1 = nil
c1 = 1 if Foo.new.r_opt
c1.succ
c2 = nil
c2 = 1 if Foo.new.r_untyped
c2.succ
c3 = nil
c3 = 1 if Foo.new.r_false
c3.succ
c4 = nil
c4 = 1 if Foo.new.r_nil
c4.succ
d0 = nil
d0 = 1 if Foo.new.r_bool_rev
d0.succ
d1 = nil
d1 = 1 if Foo.new.r_opt_rev
d1.succ
d2 = nil
d2 = 1 if Foo.new.r_untyped_rev
d2.succ
e0 = nil
e0 = 1 if Foo.new.r_bool_only
e0.succ
e1 = nil
e1 = 1 if Foo.new.r_opt_only
e1.succ
e2 = nil
e2 = 1 if Foo.new.r_untyped_only
e2.succ
f0 = nil
f0 = 1 if Foo.new.m_over(1)
f0.succ
f1 = nil
f1 = 1 if Foo.new.m_over(\"s\")
f1.succ
f2 = nil
f2 = 1 if Foo.new.m_int_bool(1)
f2.succ
f3 = nil
f3 = 1 if Foo.new.m_alias_strict(\"s\")
f3.succ
f4 = nil
f4 = 1 if Foo.new.m_union_arg(\"s\")
f4.succ
def dyn(x)
  g0 = nil
  g0 = 1 if Foo.new.m_over(x)
  g0.succ
end
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let diags = run_with_project_sig("1352-overloads", rbs, src);
    let possible: Vec<usize> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .map(|d| line_of(d.start_offset))
        .collect();
    assert_eq!(
        possible,
        vec![20, 23, 26, 29, 32, 35, 54],
        "only the first-unknown/only-unknown/dynamic-argument controls fire: {diags:?}"
    );
}

/// rigor-rs#1352 Round 1 review: the selector must return one overload only
/// when the pick is proven. Undecidable param shapes (`nil`, literals, `bool`,
/// `T?`, tuples, `self`), engaged rest/trailing params, a declared-order vs
/// affinity-order disagreement, and missing passes 0/1.5 must fall back to
/// every match and require agreement. Uses the ternary/reassignment shape that
/// exposes a wrong definite Truthy/Falsey as `call.undefined-method`.
#[test]
fn overload_selection_proven_only_1352() {
    let rbs = "\
class Foo
  def m_nil: (nil) -> nil | (String) -> Integer
  def m_opt: (Integer?) -> nil | (String) -> Integer
  def m_sym: (:a) -> nil | (:b) -> Integer
  def m_obj: (Integer) -> Integer | (Object) -> nil
  def m_untyped: (untyped) -> nil | (int) -> Integer
  def m_rest: (*String) -> nil | (*Integer) -> Integer
  def m_one: (1) -> nil | (String) -> Integer
  def m_bool: (bool) -> nil | (String) -> Integer
  def m_tuple: ([Integer]) -> nil | (String) -> Integer
  def m_self: (self) -> nil | (String) -> Integer
  def c_opt: (Integer?) -> Integer | (String) -> bool
  def c_nil: (nil) -> Integer | (String) -> bool
  def c_obj: (Integer) -> bool | (Object) -> Integer
  def c_untyped: (untyped) -> Integer | (int) -> bool
  def go: () -> void
end
";
    let silent_src = b"class Foo
end
x0 = Foo.new.m_nil(\"s\") ? \"s\" : 1
x0.upcase
x1 = Foo.new.m_opt(\"s\") ? \"s\" : 1
x1.upcase
x2 = Foo.new.m_sym(:b) ? \"s\" : 1
x2.upcase
x3 = Foo.new.m_obj(1) ? \"s\" : 1
x3.upcase
x4 = Foo.new.m_untyped(1) ? \"s\" : 1
x4.upcase
x5 = Foo.new.m_rest(1) ? \"s\" : 1
x5.upcase
x6 = Foo.new.m_one(\"s\") ? \"s\" : 1
x6.upcase
x7 = Foo.new.m_bool(\"s\") ? \"s\" : 1
x7.upcase
x8 = Foo.new.m_tuple(\"s\") ? \"s\" : 1
x8.upcase
x9 = Foo.new.m_self(\"s\") ? \"s\" : 1
x9.upcase
y = 1
if Foo.new.m_nil(\"s\")
  y = \"s\"
end
y.upcase
class Foo
  def go
    z = m_nil(\"s\") ? \"s\" : 1
    z.upcase
    r = rand(1..2) ? 1 : \"s\"
    r.upcase
  end
end
";
    let diags = run_with_project_sig("1352-proven-silent", rbs, silent_src);
    assert!(
        diags.is_empty(),
        "proven-only selection must keep every blocking row silent: {diags:?}"
    );

    // Must-still-fire controls that master matches and an unproven single pick
    // would lose.
    let ctrl_src = b"c0 = nil
c0 = 1 if Foo.new.c_opt(\"s\")
c0.succ
c1 = nil
c1 = 1 if Foo.new.c_nil(\"s\")
c1.succ
c2 = nil
c2 = 1 if Foo.new.c_obj(1)
c2.succ
c3 = nil
c3 = 1 if Foo.new.c_untyped(1)
c3.succ
";
    let line_of = |off: usize| ctrl_src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let diags = run_with_project_sig("1352-proven-controls", rbs, ctrl_src);
    let possible: Vec<usize> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER)
        .map(|d| line_of(d.start_offset))
        .collect();
    assert_eq!(
        possible,
        vec![3, 6, 9, 12],
        "all four controls must still fire: {diags:?}"
    );
}

/// rigor-rs#1272: a block that lowers to nothing — the bare anonymous `&`
/// pass or an empty literal block (`{ }`, `{ |x| }`, comment-only
/// `do…end`) — is still a block call. Before the fix, `expr_type` tested
/// `block_body.is_empty()`, so these calls took the block-free path and #1270's
/// `Enumerator[...]` answer (or the range/tuple constant fold) fired FPs.
#[test]
fn empty_and_anonymous_blocks_are_not_block_free_calls_1272() {
    // First table: block-free Enumerator answer must not reach block calls.
    for src in [
        &b"def g(n, &) = (1..n).map(&).join(\",\")\n"[..],
        b"def g(n, &) = (1..n).select(&).length\n",
        b"def g(n, &) = (1..n).each(&).last\n",
        b"def g(n, &) = (1..n).group_by(&).keys\n",
        b"def g(n, &) = (1..n).find(&).upcase\n",
        b"class K; def each(&) = (1..3).each(&); end; K.new.each { }.begin\n",
        b"def g(&) = ENV.select(&).keys\n",
        b"(1..3).map { }.join(\",\")\n",
        b"(1..3).map { |x| }.join\n",
        b"def g(n) = (1..n).each { |x| }.last\n",
        b"ENV.select { }.keys\n",
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "expected silence for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
    // Second table: folds must not ignore the block (`sum`/`min` must not pin
    // 6/1, and count { } must not emit a wrong always-truthy warning).
    for src in [
        &b"def g(&) = (1..3).sum(&).zork\n"[..],
        b"def g(&) = (1..3).min(&).zork\n",
        b"def g(&) = [1, 2].count(&) == 2 ? 1 : 2\n",
        b"def g(&) = (1..3).count(&) == 3 ? 1 : 2\n",
        b"(1..3).sum { }.zork\n",
        b"(1..3).min { }.zork\n",
        b"[1, 2].count { } == 2 ? 1 : 2\n",
        b"(1..3).count { } == 3 ? 1 : 2\n",
        b"if [1, 2].count { } == 2 then 1 else 2 end\n",
        b"if (1..3).count { } == 3 then 1 else 2 end\n",
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "block fold must decline, got {diags:?} for {:?}",
            String::from_utf8_lossy(src)
        );
    }
    // Controls that were already correct: named block-pass and non-empty
    // block stay silent; the block-FREE call must still fire.
    for src in [
        &b"def g(n, &b) = (1..n).map(&b).join(\",\")\n"[..],
        b"(1..3).map { nil }.join\n",
        b"def g(&) = [1, 2].select(&).length\n",
    ] {
        let diags = run(src);
        assert!(
            diags.is_empty(),
            "control must stay silent for {:?}, got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
    let diags = run(b"(1..3).map.join(\",\")\n");
    assert_eq!(diags.len(), 1, "block-free control must still fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
}

/// rigor-rs#1347: failed-receiver `nil?` folds decline like the return lookups
/// do — the reference's `nil?` on a non-nil scalar goes through RBS dispatch,
/// which reads `Dynamic[top]` when the class build failed. The direct call,
/// local, safe-nav and interprocedural tail fold all stay silent; buildable
/// and instance-only-failure controls still fold and fire.
#[test]
fn failed_receiver_nil_question_fold_declines() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let bad = "class String\n  include NoSuchMod\nend\n";
    for (label, src) in [
        ("direct", &b"\"x\".nil?.nope\n"[..]),
        ("local", b"a = \"x\"; a.nil?.nope\n"),
        ("safe-nav", b"\"x\"&.nil?.nope\n"),
        ("interproc", b"def f; \"x\".nil?; end; a = f; a.nope\n"),
        ("interproc-endless", b"def f = \"x\".nil?; a = f; a.nope\n"),
    ] {
        let diags = call_diags(&format!("nil-failed-{label}"), bad, src);
        assert!(
            diags.is_empty(),
            "{label}: failed String must not fold nil?, got {diags:?}"
        );
    }
    // Controls: a buildable String folds to false and witnesses the typo; an
    // `extend` failure leaves the instance build standing so the instance fold
    // still fires, while the class object's singleton fold declines.
    let good = "class String\n  include Comparable\nend\n";
    let diags = call_diags("nil-control", good, b"\"x\".nil?.nope\n");
    assert_eq!(diags.len(), 1, "control must fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `nope' for false");
    let extend_bad = "class String\n  extend NoSuchMod\nend\n";
    let diags = call_diags("nil-extend-instance", extend_bad, b"\"x\".nil?.nope\n");
    assert_eq!(diags.len(), 1, "instance fold control must fire, got {diags:?}");
    let diags = call_diags("nil-extend-singleton", extend_bad, b"String.nil?.nope\n");
    assert!(diags.is_empty(), "failed singleton must decline, got {diags:?}");
}

/// rigor-rs#1347: a singleton-only unresolved `extend` type argument reaches
/// the subclass's singleton build, and reopening `Class` / `Module` with a
/// missing mixin fails class-object singletons — no port-only typo fires.
#[test]
fn singleton_failure_propagation_and_class_object_build() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let extend_sig = "module GG[T]\nend\nclass String\n  extend GG[Unkn]\nend\nclass Sub < String\n  def self.u: () -> Integer\nend\n";
    for src in [&b"a = Sub.u; a.nope\n"[..], b"Sub.u.nope\n"] {
        let diags = call_diags("extend-unresolved-sub", extend_sig, src);
        assert!(diags.is_empty(), "Sub.u must read Dynamic, got {diags:?}");
    }
    // Control: Sub's instance build still stands and witnesses the typo.
    let diags = call_diags("extend-unresolved-instance", extend_sig, b"Sub.new.nope\n");
    assert_eq!(diags.len(), 1, "Sub instance control must fire, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for Sub");

    let class_bad = "class Class\n  include NoSuchMod\nend\n";
    for src in [&b"Integer.zork\n"[..], b"Integer.name.nope\n"] {
        let diags = call_diags("class-missing-mixin", class_bad, src);
        assert!(diags.is_empty(), "class object must read Dynamic, got {diags:?}");
    }
    let module_bad = "class Module\n  include NoSuchMod\nend\n";
    for src in [&b"Integer.zork\n"[..], b"Enumerable.zork\n"] {
        let diags = call_diags("module-missing-mixin", module_bad, src);
        assert!(diags.is_empty(), "class/module object must read Dynamic, got {diags:?}");
    }
    // Control: intact Class reopen still witnesses the class-level typo.
    let diags = call_diags("class-control", "class Class\nend\n", b"Integer.zork\n");
    assert_eq!(diags.len(), 1, "class-level control must fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
}

/// rigor-rs#1347: the missing-type stub pass runs before the mixin check, so a
/// mixin naming a namespace prefix (`include CoreExt` with only
/// `module CoreExt::Sym` declared) builds and restores its rows; a genuinely
/// missing mixin still declines.
#[test]
fn namespace_stub_mixin_restores_rows() {
    let sig = "class Symbol\n  include CoreExt\n  def shout: () -> Integer\nend\nmodule CoreExt::Sym\nend\n";
    let diags = run_with_project_sig(
        "namespace-stub-mixin",
        sig,
        b":a.shout.nope\n:a.zork\n:a.shout(1)\n",
    );
    let ids: Vec<_> = diags.iter().map(|d| d.rule_id).collect();
    assert_eq!(
        ids,
        [
            CALL_UNDEFINED_METHOD,
            CALL_UNDEFINED_METHOD,
            CALL_WRONG_ARITY
        ],
        "stubbed mixin must restore rows, got {diags:?}"
    );
    let missing_sig = "class Symbol\n  include Missing\n  def shout: () -> Integer\nend\n";
    let mut missing = run_with_project_sig(
        "namespace-stub-missing-control",
        missing_sig,
        b":a.shout.nope\n",
    );
    missing.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
    assert!(missing.is_empty(), "missing mixin control must stay silent, got {missing:?}");
}

/// rigor-rs#1360: a project-sig singleton chain follows `extend`ed modules
/// (own alias vs extended method, last extend wins, included module, namespaced
/// module, generic `extend M[Integer]`, block-free return) with argument-type
/// lookup, and the must-still-fire controls stay diagnostic.
#[test]
fn project_sig_singleton_extends_1360() {
    let rbs = r#"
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

module MD1
  def dup: (String) -> Integer
end
module MD2
  def dup: (String) -> String
end
class Foo4
  extend MD1
  extend MD2
end
class Foo4r
  extend MD2
  extend MD1
end

module NE
  def incm: (String) -> String
end
module ME
  include NE
end
class Foo5
  extend ME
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

module MBF
  def bf: (String) -> String
        | (String) { (String) -> void } -> nil
end
class FooBF
  extend MBF
end

module GMT[T]
  def gv: (T) -> T
  def gs: (T) -> String
end
class GFoo
  extend GMT[Integer]
end

module MEmpty
end
class FooE < Base
  extend MEmpty
end
"#;
    let src = b"FooA.sy(\"x\").upcase\n\
FooA.sya(\"x\").upcase\n\
Foo.sya(\"x\").upcase\n\
Foo.sya(\"x\").nope\n\
Ctl.sya(\"x\").upcase\n\
Foo2.sya(\"x\").nope\n\
FooB.sy(\"x\").nope\n\
FooB.sya(\"x\").nope\n\
Foo.sya(1)\n\
Foo.sy(\"x\").upcase\n\
Foo4.dup(\"x\").nope\n\
Foo4r.dup(\"x\").upcase\n\
Foo5.incm(\"x\").nope\n\
Foo6.sya(\"x\").nope\n\
FooBF.bf(\"x\").nope\n\
GFoo.gv(1).upcase\n\
GFoo.gs(\"x\")\n\
FooE.sya(\"x\").upcase\n";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let mut rows: Vec<(&str, usize, String)> = run_with_project_sig("issue1360", rbs, src)
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message.clone()))
        .collect();
    rows.sort_by_key(|(_, line, _)| *line);
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                2,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                4,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                6,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                7,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                8,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                9,
                "argument type mismatch at `sya' on Foo: expected String, got 1"
                    .to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                10,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                11,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                12,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                13,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                14,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                15,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                16,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                17,
                "argument type mismatch at `gs' on GFoo: expected Integer, got \"x\""
                    .to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                18,
                "undefined method `upcase' for Integer".to_string()
            ),
        ]
    );
}

/// rigor-rs#1367: a method-level type parameter shadows the module's type
/// parameter, repeated `extend`s keep the later position, and the controls
/// (module-level substitution, non-nilable core singleton return, repeated
/// extend in a subclass) still fire.
#[test]
fn issue1367_extended_singleton_returns_and_repeated_extends() {
    let rbs = r#"
module A1M[T]
  def m: [T] (T) -> T
end
class A1
  extend A1M[Integer]
end

module A2X
  def m: () -> Integer
end
module A2Y
  def m: () -> String
end
class A2
  extend A2X
  extend A2Y
end
class A2
  extend A2X
end

module A3M[T]
  def m: () -> T
end
class A3
  extend A3M[Integer]
end
class A3
  extend A3M[String]
end

module GMT[T]
  def gv: (T) -> T
end
class GFoo
  extend GMT[Integer]
end

module SubM
  def sm: () -> Integer
end
class SubBase
  extend SubM
end
class SubR < SubBase
  extend SubM
end
"#;
    let src = b"A1.m(\"x\")\n\
A1.m(\"x\").upcase\n\
A3.m.upcase\n\
A3.m.nope\n\
A2.m.nope\n\
A2.m.upcase\n\
GFoo.gv(1).upcase\n\
GFoo.gv(\"x\")\n\
SubR.sm.nope\n\
SubR.sm.upcase\n";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let mut rows: Vec<(&str, usize, String)> = run_with_project_sig("issue1367", rbs, src)
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message.clone()))
        .collect();
    rows.sort_by_key(|(_, line, _)| *line);
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                4,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `nope' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                6,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                7,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                8,
                "argument type mismatch at `gv' on GFoo: expected Integer, got \"x\""
                    .to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                9,
                "undefined method `nope' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                10,
                "undefined method `upcase' for Integer".to_string()
            ),
        ]
    );
}

/// rigor-rs#1367 N6: no project `sig/` needed — a nilable core singleton
/// return (`RubyVM::InstructionSequence.of`) must stay silent through both
/// `.to_h` and `&.nope`, while a non-nilable core singleton return still fires.
#[test]
fn issue1367_nilable_core_singleton_return_stays_silent() {
    assert!(run(b"RubyVM::InstructionSequence.of(proc {}).to_h\n").is_empty());
    assert!(run(b"RubyVM::InstructionSequence.of(proc {})&.nope\n").is_empty());
    let diags = run(b"Dir.pwd.nope\n");
    assert_eq!(diags.len(), 1, "expected one witness, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `nope' for String");
}

/// rigor-rs#1363 F1: a failed nested same-leaf `Class` / `Module` /
/// `Object` + `Kernel` twin must not leak through the short-name map into
/// top-level class/module objects. Real top-level failures and the intact
/// control keep their rows.
#[test]
fn failed_nested_class_module_twins_do_not_leak() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let foo_class = "module Foo\n  class Class\n    include Missing\n  end\nend\n";
    let diags = call_diags(
        "nested-class-nilq",
        foo_class,
        b"y = Integer.nil? ? nil : 1; y.succ\n",
    );
    assert!(diags.is_empty(), "nested Foo::Class leaked nil?, got {diags:?}");
    for (label, src, message) in [
        ("zork", &b"Integer.zork\n"[..], "undefined method `zork' for singleton(Integer)"),
        ("join", b"File.join(\"a\",\"b\").nope\n", "undefined method `nope' for String"),
    ] {
        let diags = call_diags(&format!("nested-class-{label}"), foo_class, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, message, "{label}");
    }
    let diags = call_diags("nested-class-raise", foo_class, b"raise Integer\n");
    assert_eq!(diags.len(), 1, "raise control must fire, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_RAISE_NON_EXCEPTION);

    let foo_module = "module Foo\n  module Module\n    include Missing\n  end\nend\n";
    let diags = call_diags(
        "nested-module-nilq",
        foo_module,
        b"y = Integer.nil? ? nil : 1; y.succ\n",
    );
    assert!(diags.is_empty(), "nested Foo::Module leaked nil?, got {diags:?}");
    for (label, src, message) in [
        ("int", &b"Integer.zork\n"[..], "undefined method `zork' for singleton(Integer)"),
        ("enum", b"Enumerable.zork\n", "undefined method `zork' for singleton(Enumerable)"),
    ] {
        let diags = call_diags(&format!("nested-module-{label}"), foo_module, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, message, "{label}");
    }

    let foo_object_kernel = "module Foo\n  class Object\n    include Missing\n  end\n  module Kernel\n    include Missing\n  end\nend\n";
    for (label, src, message) in [
        ("int", &b"Integer.zork\n"[..], "undefined method `zork' for singleton(Integer)"),
        ("enum", b"Enumerable.zork\n", "undefined method `zork' for singleton(Enumerable)"),
    ] {
        let diags = call_diags(&format!("nested-object-kernel-{label}"), foo_object_kernel, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, message, "{label}");
    }

    // Controls: Foo::String and Foo::Range do not leak; the clean environment
    // fires; a real top-level Class failure stays silent.
    let foo_string = "module Foo\n  class String\n    include Missing\n  end\nend\n";
    for (label, src, message) in [
        ("int", &b"Integer.zork\n"[..], "undefined method `zork' for singleton(Integer)"),
        ("join", b"File.join(\"a\",\"b\").nope\n", "undefined method `nope' for String"),
        ("string", b"String.zork\n", "undefined method `zork' for singleton(String)"),
    ] {
        let diags = call_diags(&format!("nested-string-{label}"), foo_string, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, message, "{label}");
    }
    let foo_range = "module Foo\n  class Range\n    include Missing\n  end\nend\n";
    for (label, src, message) in [
        ("int", &b"Integer.zork\n"[..], "undefined method `zork' for singleton(Integer)"),
        ("range", b"Range.zork\n", "undefined method `zork' for singleton(Range)"),
    ] {
        let diags = call_diags(&format!("nested-range-{label}"), foo_range, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, message, "{label}");
    }

    let diags = call_diags("nested-clean", "module Foo\nend\n", b"Integer.zork\n");
    assert_eq!(diags.len(), 1, "clean control must fire, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for singleton(Integer)");
    let class_bad = "class Class\n  include NoSuchMod\nend\n";
    let diags = call_diags("top-class-failed", class_bad, b"Integer.zork\n");
    assert!(diags.is_empty(), "real top-level Class failure must decline, got {diags:?}");
}

/// rigor-rs#1363 F2: an `IntegerRange` receiver checks the failed build of
/// `Integer`, not `Range` (reference `value_class` maps it to `Integer`).
#[test]
fn integer_range_checks_integer_failure_not_range() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let integer_bad = "class Integer\n  include NoSuchMod\nend\n";
    let diags = call_diags(
        "range-int-failed",
        integer_bad,
        b"x = [1]; x << 2; x.size.nil?.nope\n",
    );
    assert!(diags.is_empty(), "failed Integer must decline, got {diags:?}");

    let range_bad = "class Range[out Elem]\n  include NoSuchMod\nend\n";
    let diags = call_diags(
        "range-range-failed",
        range_bad,
        b"x = [1]; x << 2; x.size.nil?.nope\n",
    );
    assert_eq!(diags.len(), 1, "failed Range must still fold Integer, got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `nope' for false");

    let diags = call_diags(
        "range-range-failed-ternary",
        range_bad,
        b"x = [1]; x << 2; y = x.size.nil? ? nil : 1; y.succ\n",
    );
    assert!(diags.is_empty(), "failed Range ternary must stay silent, got {diags:?}");

    // Control: a real Range value whose class failed stays silent.
    let diags = call_diags("range-real-failed", range_bad, b"r = (1..3); r.zork\n");
    assert!(diags.is_empty(), "failed Range instance must decline, got {diags:?}");
}

/// rigor-rs#1363 F3: failed union members must not collapse to a truthy
/// marker, and `.new` / explicit `Kernel.` intrinsic dispatch must decline
/// when the class object's singleton build failed.
#[test]
fn failed_build_guards_union_constructor_and_kernel_dispatch() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let string_bad = "class String\n  include NoSuchMod\nend\nclass Q\n  def os: () -> (String | Integer)\nend\n";
    let diags = call_diags("union-string-failed", string_bad, b"Q.new.os.nil?.nope\n");
    assert!(diags.is_empty(), "failed String union member must decline, got {diags:?}");

    let q_good = "class Q\n  def os: () -> (String | Integer)\nend\n";
    let diags = call_diags("union-control", q_good, b"Q.new.os.nil?.nope\n");
    assert_eq!(diags.len(), 1, "buildable union control must fire, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for false");

    let class_bad = "class Class\n  include NoSuchMod\nend\n";
    let diags = call_diags("new-class-failed", class_bad, b"Regexp.new(\"a\").zork\n");
    assert!(diags.is_empty(), "failed Class must decline Regexp.new, got {diags:?}");

    let module_bad = "class Module\n  include NoSuchMod\nend\n";
    let diags = call_diags("kernel-module-failed", module_bad, b"Kernel.rand.nope\n");
    assert!(diags.is_empty(), "failed Module must decline Kernel.rand, got {diags:?}");

    let diags = call_diags("kernel-control", "module M\nend\n", b"Kernel.rand.nope\n");
    assert_eq!(diags.len(), 1, "Kernel.rand control must fire, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for Float");
}

/// rigor-rs#1363 F7: `self.class.name` declines when the enclosing class's
/// singleton build or the `Class` / `Module` base failed; the intact control
/// still fires.
#[test]
fn self_class_name_declines_on_failed_class_or_module_base() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let src = b"module Mo; def q; self.class.name.nope; end; end\n";
    let mo = "module Mo\n  def q: () -> void\nend\n";
    for (label, rbs) in [
        ("class-failed", format!("class Class\n  include NoSuchMod\nend\n{mo}")),
        ("module-failed", format!("class Module\n  include NoSuchMod\nend\n{mo}")),
        ("mo-singleton-failed", "class Mo\n  extend NoSuchMod\nend\n".to_string()),
    ] {
        let diags = call_diags(&format!("self-class-{label}"), &rbs, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    let diags = call_diags("self-class-control", mo, src);
    assert_eq!(diags.len(), 1, "intact self.class.name control must fire, got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for String");
}

/// rigor-rs#1378 findings 1, 9, 10-A1 and 11 (first two rows): a failed
/// definition keeps its union/type-variable truthiness; only a `nil?` dispatch
/// on a failed CLASS member declines, while a failed module answers through
/// the reference's `Object` fallback.
#[test]
fn failed_build_truthiness_union_type_var_and_module_fallback_1378() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let failed_class = "class Repo\n  include NoSuchMod\nend\nclass Good\nend\nclass Q\n  def find: () -> (Repo | Integer)\n  def tt: [T] (T, T) -> T\n  def tut: [T] (T, T) -> (T | Good)\nend\n";
    for (label, src) in [
        ("truthy-ternary", &b"y = Q.new.find ? 1 : nil; y.succ\n"[..]),
        ("truthy-if", b"y = nil; y = 1 if Q.new.find; y.succ\n"),
        ("typevar-ternary", b"y = Q.new.tt(Repo.new, Good.new) ? 1 : nil; y.succ\n"),
        ("typevar-if", b"y = nil; y = 1 if Q.new.tt(Repo.new, Good.new); y.succ\n"),
        ("typevar-tut", b"y = Q.new.tut(Good.new, Repo.new) ? 1 : nil; y.succ\n"),
        ("typevar-nilq", b"Q.new.tt(Repo.new, Good.new).nil?.nope\n"),
        ("failed-class-nilq", b"Q.new.find.nil?.nope\n"),
    ] {
        let diags = call_diags(label, failed_class, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    let diags = call_diags(
        "truthy-and",
        failed_class,
        b"(Q.new.find && 1).nope\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 1");

    let diags = call_diags(
        "typevar-and",
        failed_class,
        b"(Q.new.tt(Repo.new, Good.new) && 1).nope\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 1");

    // Failed module: truthiness still narrows, and nil? answers false through
    // the Object fallback.
    let failed_module = "module Repo\n  include NoSuchMod\nend\nclass Q\n  def find: () -> (Repo | Integer)\n  def self.um: () -> (Repo | Integer)\nend\n";
    for (label, src) in [
        ("module-ternary", &b"y = Q.new.find ? 1 : nil; y.succ\n"[..]),
        ("module-if", b"w = nil; w = 1 if Q.new.find; w.succ\n"),
        ("module-singleton-ternary", b"z = Q.um.nil? ? nil : 1; z.succ\n"),
    ] {
        let diags = call_diags(label, failed_module, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    for (label, src, col) in [
        ("module-nilq", &b"Q.new.find.nil?.nope\n"[..], 17usize),
        ("module-singleton-nilq", b"Q.um.nil?.nope\n", 11),
    ] {
        let diags = call_diags(label, failed_module, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, "undefined method `nope' for false");
        assert_eq!(diags[0].start_offset, col - 1, "{label}");
    }
    let diags = call_diags(
        "module-and",
        failed_module,
        b"(Q.new.find && 1).nope\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 1");

    // The remaining failure shapes: a class failing only through `extend` keeps
    // its instance dispatch; `module Repo : Integer` and an Object alias fail
    // the module and still answer nil? through Object.
    for (label, rbs) in [
        (
            "class-extend",
            "class Repo\n  extend NoSuchMod\nend\nclass Q\n  def find: () -> (Repo | Integer)\nend\n".to_string(),
        ),
        (
            "module-self",
            "module Repo : Integer\nend\nclass Q\n  def find: () -> (Repo | Integer)\nend\n".to_string(),
        ),
        (
            "object-alias",
            "class Object\n  alias my_id __id__\nend\nmodule Repo\nend\nclass Q\n  def find: () -> (Repo | Integer)\nend\n".to_string(),
        ),
    ] {
        let diags = call_diags(&format!("{label}-truthy"), &rbs, b"y = Q.new.find ? 1 : nil; y.succ\n");
        assert!(diags.is_empty(), "{label} truthy: got {diags:?}");
        let diags = call_diags(&format!("{label}-nilq"), &rbs, b"Q.new.find.nil?.nope\n");
        assert_eq!(diags.len(), 1, "{label} nilq: got {diags:?}");
        assert_eq!(diags[0].message, "undefined method `nope' for false");
    }

    // FalseClass failed keeps falsey evidence: the ternary binds nil and the
    // receiver fires `for nil` (not a possible-nil receiver).
    let false_class = "class FalseClass\n  include NoSuchMod\nend\nclass Q\n  def falsy: () -> (NilClass | FalseClass)\nend\n";
    for (label, src) in [
        ("false-ternary", &b"y = Q.new.falsy ? 1 : nil; y.succ\n"[..]),
        ("false-or", b"v = Q.new.falsy; y = (v || nil); y.succ\n"),
    ] {
        let diags = call_diags(label, false_class, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, "undefined method `succ' for nil");
    }

    // Intersection with a failed core module answers nil? through Object.
    let comparable = "module Comparable\n  include NoSuchMod\nend\nclass Q\n  def interl: () -> (Comparable & String)\nend\n";
    let diags = call_diags("intersection-nilq", comparable, b"Q.new.interl.nil?.nope\n");
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for false");
    let diags = call_diags(
        "intersection-ternary",
        comparable,
        b"y = Q.new.interl.nil? ? nil : 1; y.succ\n",
    );
    assert!(diags.is_empty(), "got {diags:?}");

    // Controls: the same rows in a clean project keep their calls, and the
    // failed-class `Q.new.os.nil?.nope` row from #1366 stays silent.
    let clean = "class Q\n  def find: () -> (Integer | String)\n  def self.um: () -> (Integer | String)\nend\n";
    let diags = call_diags("clean-union-nilq", clean, b"Q.new.find.nil?.nope\n");
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for false");
    let diags = call_diags("clean-union-ternary", clean, b"y = Q.new.find ? 1 : nil; y.succ\n");
    assert!(diags.is_empty(), "got {diags:?}");
    let string_failed = "class String\n  include NoSuchMod\nend\nclass Q\n  def os: () -> (String | Integer)\nend\n";
    let diags = call_diags("failed-class-string-nilq", string_failed, b"Q.new.os.nil?.nope\n");
    assert!(diags.is_empty(), "got {diags:?}");
}

/// rigor-rs#1378 findings 4 and 10-A2: `self.class.name` / `.to_s` in a
/// module is an instance call on `Class` (the module's own failure does not
/// matter); in a class it is a singleton call on the enclosing class (a
/// `Class`/`Module` extend failure does not reach it).
#[test]
fn self_class_name_checks_module_class_not_singleton_base_1378() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let name_src = b"module Mo; def q; self.class.name.nope; end; end\n";
    let to_s_src = b"module Mo; def q2; z = self.class.to_s ? 1 : nil; z.succ; end; end\n";
    for (label, rbs) in [
        ("mo-include", "module Mo\n  include NoSuchMod\n  def q: () -> void\nend\n".to_string()),
        ("mo-extend", "module Mo\n  extend NoSuchMod\n  def q: () -> void\nend\n".to_string()),
        ("mo-self-type", "module Mo : Integer\n  def q: () -> void\nend\n".to_string()),
    ] {
        let diags = call_diags(&format!("name-{label}"), &rbs, name_src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, "undefined method `nope' for String");
        let diags = call_diags(&format!("tos-{label}"), &rbs, to_s_src);
        assert!(diags.is_empty(), "{label} to_s: got {diags:?}");
    }
    let mo = "module Mo\n  def q: () -> void\nend\n";
    for (label, prefix) in [
        ("class-include", "class Class\n  include NoSuchMod\nend\n"),
        ("module-include", "class Module\n  include NoSuchMod\nend\n"),
    ] {
        let diags = call_diags(
            &format!("decline-{label}"),
            &format!("{prefix}{mo}"),
            name_src,
        );
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    let diags = call_diags(
        "decline-mo-class-extend",
        "class Mo\n  extend NoSuchMod\nend\n",
        name_src,
    );
    assert!(diags.is_empty(), "class Mo singleton failed: got {diags:?}");

    let ko_src = b"class Ko; def q; self.class.name.nope; end; end\n";
    let ko_tos = b"class Ko; def q; z = self.class.to_s ? 1 : nil; z.succ; end; end\n";
    for (label, prefix) in [
        ("class-extend", "class Class\n  extend NoSuchMod\nend\n"),
        ("module-extend", "class Module\n  extend NoSuchMod\nend\n"),
    ] {
        let diags = call_diags(
            &format!("ko-{label}"),
            &format!("{prefix}{mo}class Ko\nend\n"),
            ko_src,
        );
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, "undefined method `nope' for String");
        let diags = call_diags(
            &format!("ko-tos-{label}"),
            &format!("{prefix}{mo}class Ko\nend\n"),
            ko_tos,
        );
        assert!(diags.is_empty(), "{label} to_s: got {diags:?}");
    }
    let diags = call_diags(
        "ko-class-include",
        "class Class\n  include NoSuchMod\nend\nclass Ko\nend\n",
        ko_src,
    );
    assert!(diags.is_empty(), "failed Class base: got {diags:?}");

    let diags = call_diags("clean", mo, name_src);
    assert_eq!(diags.len(), 1, "clean control: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for String");
}

/// rigor-rs#1378 findings 2, 8 and 10-A3 (core `.new`): the reference's
/// `meta_new` answers before RBS dispatch, so a failed build does not silence
/// a core-class `.new`; a literal-pattern `Regexp.new` folds to a constant
/// and stays silent.
#[test]
fn core_dot_new_runs_before_failed_build_dispatch_1378() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let class_failed = "class Class\n  include NoSuchMod\nend\n";
    for (label, src, message) in [
        ("string", &b"String.new.zork\n"[..], "undefined method `zork' for String"),
        ("standard-error", b"StandardError.new(\"a\").zork\n", "undefined method `zork' for StandardError"),
    ] {
        let diags = call_diags(&format!("class-failed-{label}"), class_failed, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, message);
    }
    for (label, src) in [
        ("string-ternary", &b"y = String.new.nil? ? nil : 1; y.succ\n"[..]),
        ("hash-ternary", b"y = Hash.new(0).nil? ? nil : 1; y.succ\n"),
        ("regexp-literal", b"Regexp.new(\"a\").zork\n"),
        ("regexp-literal-opts", b"Regexp.new(\"a\", 2).zork\n"),
    ] {
        let diags = call_diags(&format!("class-failed-{label}"), class_failed, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    let diags = call_diags(
        "module-failed-string",
        "class Module\n  include NoSuchMod\nend\n",
        b"String.new.zork\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for String");
    let diags = call_diags(
        "object-extend-failed",
        "class Object\n  extend NoSuchMod\nend\n",
        b"String.new.zork\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for String");
    let diags = call_diags(
        "string-extend-failed",
        "class String\n  extend NoSuchMod\nend\n",
        b"String.new(\"a\").zork\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for String");

    // Finding 8 / clean controls: the literal lift is independent of failure.
    for (label, rbs) in [("clean", ""), ("failed-class", class_failed)] {
        let diags = call_diags(
            &format!("regexp-{label}"),
            rbs,
            b"Regexp.new(\"a\").zork\n",
        );
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    let diags = call_diags("clean-string-new", "", b"String.new.zork\n");
    assert_eq!(diags.len(), 1, "clean control: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `zork' for String");
}

/// rigor-rs#1378 finding 3, 10-A3 (Kernel) and 11 (`Math.sqrt`): Kernel
/// intrinsics and the literal Math fold answer before RBS dispatch; the
/// failed-build guard applies only when the fold itself declines.
#[test]
fn kernel_intrinsics_and_math_sqrt_fold_before_failed_build_1378() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let module_failed = "class Module\n  include NoSuchMod\nend\n";
    for (label, src, message) in [
        ("format", &b"Kernel.format(\"%d\", 1).nope\n"[..], "undefined method `nope' for \"1\""),
        ("integer", b"Kernel.Integer(\"1\").nope\n", "undefined method `nope' for 1"),
        ("array", b"Kernel.Array(1).nope\n", "undefined method `nope' for Array[1]"),
        ("sprintf", b"Kernel.sprintf(\"%d\", 1).nope\n", "undefined method `nope' for \"1\""),
        ("float", b"Kernel.Float(\"1\").nope\n", "undefined method `nope' for 1.0"),
        ("string", b"Kernel.String(1).nope\n", "undefined method `nope' for \"1\""),
        ("hash", b"Kernel.Hash(nil).nope\n", "undefined method `nope' for {}"),
        ("p", b"Kernel.p(1).nope\n", "undefined method `nope' for 1"),
        ("pp", b"Kernel.pp(1).nope\n", "undefined method `nope' for 1"),
        ("rooted", b"::Kernel.format(\"%d\", 1).nope\n", "undefined method `nope' for \"1\""),
        ("safe-nav", b"Kernel&.format(\"%d\", 1).nope\n", "undefined method `nope' for \"1\""),
    ] {
        let diags = call_diags(&format!("kernel-{label}"), module_failed, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[0].message, message, "{label}");
    }
    let diags = call_diags(
        "kernel-ternary",
        module_failed,
        b"y = Kernel.format(\"%d\", 1).nil? ? nil : 1; y.succ\n",
    );
    assert!(diags.is_empty(), "got {diags:?}");
    let diags = call_diags(
        "kernel-rand-range",
        module_failed,
        b"Kernel.rand(1..3).nope\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    for (label, src) in [
        ("rand-zero", &b"Kernel.rand.nope\n"[..]),
        ("rand-arg", b"Kernel.rand(3).nope\n"),
    ] {
        let diags = call_diags(&format!("kernel-{label}"), module_failed, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    // A Kernel INSTANCE failure fails the result classes too on the
    // reference, so the chained call stays silent rather than firing.
    let kernel_inc = "module Kernel\n  include NoSuchMod\nend\n";
    for (label, src) in [
        ("format", &b"Kernel.format(\"%d\", 1).nope\n"[..]),
        ("integer", b"Kernel.Integer(\"1\").nope\n"),
        ("array", b"Kernel.Array(1).nope\n"),
        ("printer", b"Kernel.p(1).nope\n"),
    ] {
        let diags = call_diags(&format!("kernel-inc-{label}"), kernel_inc, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    for (label, rbs) in [
        ("kernel-extend", "module Kernel\n  extend NoSuchMod\nend\n"),
        ("module-mx", "class U\n  alias a nope\nend\nclass U2 = U\nmodule MX : U2\nend\nclass Module\n  include MX\nend\n"),
    ] {
        let diags = call_diags(
            &format!("kernel-format-{label}"),
            rbs,
            b"Kernel.format(\"%d\", 1).nope\n",
        );
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].message, "undefined method `nope' for \"1\"");
        let diags = call_diags(
            &format!("kernel-rand-{label}"),
            rbs,
            b"Kernel.rand.nope\n",
        );
        assert!(diags.is_empty(), "{label} rand: got {diags:?}");
    }
    let diags = call_diags(
        "kernel-clean-format",
        "",
        b"Kernel.format(\"%d\", 1).nope\n",
    );
    assert_eq!(diags.len(), 1, "clean control: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for \"1\"");
    let diags = call_diags("kernel-clean-rand", "", b"Kernel.rand.nope\n");
    assert_eq!(diags.len(), 1, "clean rand control: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for Float");

    // Finding 11 / 6: Math.sqrt on a numeric literal folds before dispatch.
    let math_failed = "module Math\n  include NoSuchMod\nend\n";
    let diags = call_diags(
        "math-sqrt-condition",
        math_failed,
        b"c = nil; c = 1 if Math.sqrt(4.0); c.succ\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].rule_id, FLOW_ALWAYS_TRUTHY_CONDITION);
    let diags = call_diags(
        "math-sqrt-message",
        "module Foo\n  class Object\n    include Missing\n  end\nend\n",
        b"Math.sqrt(4).nope\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 2.0");
    let diags = call_diags(
        "math-sqrt-unfoldable",
        math_failed,
        b"c = nil; c = 1 if Math.sqrt(rand); c.succ\n",
    );
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
}

/// rigor-rs#1378 finding 9 (#1376 rows) and finding 7: `.class` on a
/// receiver whose `Class` definition or member class failed stays truthy but
/// declines dispatch; a retained alias to a failed class does the same for
/// `nil?`.
#[test]
fn failed_class_dot_class_and_retained_alias_1378() {
    let call_diags = |label: &str, rbs: &str, src: &[u8]| {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let class_failed = "class Class\n  include NoSuchMod\nend\nclass Q\n  def tt: [T] (T, T) -> T\nend\n";
    for (label, src) in [
        ("class-to-s", &b"Q.new.tt(\"a\", 1).class.to_s.nope\n"[..]),
        ("class-nilq", b"Q.new.tt(\"a\", 1).class.nil?.nope\n"),
    ] {
        let diags = call_diags(&format!("class-failed-{label}"), class_failed, src);
        assert!(diags.is_empty(), "{label}: got {diags:?}");
    }
    let me_failed = "class Repo\n  include NoSuchMod\nend\nclass Q\n  def self.me: () -> (self | Repo)\nend\n";
    let diags = call_diags("me-failed", me_failed, b"Q.me.class.to_s.nope\n");
    assert!(diags.is_empty(), "me failed: got {diags:?}");

    let alias_failed = "class String\n  include NoSuchMod\nend\ntype al = String\nclass Q\n  def al: () -> al\nend\n";
    let diags = call_diags("alias-failed", alias_failed, b"Q.new.al.nil?.nope\n");
    assert!(diags.is_empty(), "alias failed: got {diags:?}");

    // Clean controls keep firing.
    let clean_tt = "class Q\n  def tt: [T] (T, T) -> T\nend\n";
    let diags = call_diags(
        "clean-class-to-s",
        clean_tt,
        b"Q.new.tt(\"a\", 1).class.to_s.nope\n",
    );
    assert_eq!(diags.len(), 1, "clean class to_s: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for String");
    let diags = call_diags(
        "clean-class-nilq",
        clean_tt,
        b"Q.new.tt(\"a\", 1).class.nil?.nope\n",
    );
    assert_eq!(diags.len(), 1, "clean class nil?: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for false");
    let clean_me = "class Repo\nend\nclass Q\n  def self.me: () -> (self | Repo)\nend\n";
    let diags = call_diags("clean-me", clean_me, b"Q.me.class.to_s.nope\n");
    assert_eq!(diags.len(), 1, "clean me: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for String");
    let clean_alias = "type al = String\nclass Q\n  def al: () -> al\nend\n";
    let diags = call_diags("clean-alias", clean_alias, b"Q.new.al.nil?.nope\n");
    assert_eq!(diags.len(), 1, "clean alias: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for false");
}

/// Analyze `src` against a project `sig/` made of several named files
/// (for multi-file alias-duplication probes, rigor-rs#1381).
fn run_with_project_sig_files(
    label: &str,
    files: &[(&str, &str)],
    src: &[u8],
) -> Vec<Diagnostic> {
    let dir = std::env::temp_dir()
        .join(format!("rigor-rules-projsigfiles-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    for (name, rbs) in files {
        std::fs::write(dir.join(name), rbs).expect("write sig");
    }
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let ast = lower(&parse(src));
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    diags
}

/// rigor-rs#1381 A: an intersection or plain return whose static first
/// member the port cannot represent still proves truthiness (and stays silent
/// for dispatch) without inventing a class. `untyped`/`top`/`void`, unbound
/// variables, optionals, unresolved aliases and nilable unions keep their
/// unknown truthiness; `BasicObject` gets truthiness without a `nil?` fold.
#[test]
fn nonnil_evidence_unrepresentable_returns_1381() {
    let f45 = "\
type rcd = { a: Integer }
type gid[T] = T
class Nd
  def nd: () -> Integer
end
class PL
  def self.c: () -> (Comparable & Nd)
  def self.e: () -> (Enumerable[Integer] & Nd)
  def self.r: () -> (rcd & String)
  def self.i: () -> (instance & String)
  def self.dy: () -> (untyped? & String)
  def self.un: [X] (Integer) -> (X? & String)
  def self.req: [X] (X) -> (X? & String)
  def self.g3: () -> gid[3]
  def self.its: () -> Array[instance]
  def self.ai: () -> Array[Integer]
  def id: [X] (X) -> X
end
";
    let src = b"\
c = nil; c = 1 if PL.c; c.succ
c = nil; c = 1 if PL.e; c.succ
c = nil; c = 1 if PL.r; c.succ
kn = nil; kn = \"a\" if PL.e; kn.upcase
kl = (PL.r ? 1 : \"a\"); kl.hey
kk = PL.c && \"a\"; kk.hey
c = nil; c = 1 if PL.dy; c.succ
c = nil; c = 1 if PL.un(1); c.succ
c = nil; c = 1 if PL.req(Nd.new); c.succ
PL.g3.succ
PL.i.hey
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> =
        run_with_project_sig("1381-f45", f45, src)
            .into_iter()
            .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
            .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `hey' for 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                6,
                "undefined method `hey' for \"a\"".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                7,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                8,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                9,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                11,
                "undefined method `hey' for PL".to_string()
            ),
        ]
    );

    let sig = "\
interface _N
end
type rcd = { a: Integer }
class Nd
end
class W
  def self.g: () -> Comparable
  def self.r: () -> rcd
  def self.s: () -> self
  def self.p: () -> ^() -> void
  def self.u: () -> (rcd | String)
  def self.inter: () -> (Comparable & Nd)
  def self.with_block: () { () -> void } -> Comparable
  def self.with_block_inter: () { () -> void } -> (Comparable & Nd)
end
class Ctl
  def self.b: () -> BasicObject
  def self.iface: () -> _N
  def self.top_t: () -> top
  def self.void_t: () -> void
  def self.untyped_t: () -> untyped
  def self.cls: () -> class
  def self.opt: () -> Comparable?
  def self.union_nil: () -> (Comparable | nil)
  def self.bool_t: () -> bool
  def self.inter_bot: () -> (bot & Comparable)
end
";
    let ok = b"\
c = nil; c = 1 if W.g; c.succ
c = nil; c = 1 if W.r; c.succ
c = nil; c = 1 if W.s; c.succ
c = nil; c = 1 if W.p; c.succ
c = nil; c = 1 if W.u; c.succ
c = nil; c = 1 if W.inter; c.succ
c = nil; c = 1 if W.with_block { 1 }; c.succ
c = nil; c = 1 if W.with_block_inter { 1 }; c.succ
c = nil; c = 1 if Ctl.b; c.succ
class W
  def self.use_g; c = nil; c = 1 if g; c.succ; end
  def self.use_inter; c = nil; c = 1 if inter; c.succ; end
end
W.use_g
W.use_inter
";
    let diags = run_with_project_sig("1381-paths", sig, ok);
    assert!(
        !diags.iter().any(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER),
        "unrepresentable truthy returns must narrow: {diags:?}"
    );

    let controls = b"\
c = nil; c = 1 if Ctl.iface; c.succ
c = nil; c = 1 if Ctl.top_t; c.succ
c = nil; c = 1 if Ctl.void_t; c.succ
c = nil; c = 1 if Ctl.untyped_t; c.succ
c = nil; c = 1 if Ctl.cls; c.succ
c = nil; c = 1 if Ctl.opt; c.succ
c = nil; c = 1 if Ctl.union_nil; c.succ
c = nil; c = 1 if Ctl.bool_t; c.succ
c = nil; c = 1 if Ctl.inter_bot; c.succ
";
    let ids: Vec<&str> = run_with_project_sig("1381-controls", sig, controls)
        .iter()
        .map(|d| d.rule_id)
        .collect();
    assert_eq!(
        ids,
        vec![CALL_POSSIBLE_NIL_RECEIVER; 9],
        "unknown-truthiness controls must still fire"
    );

    // `nil?` folds where the reference folds it; `BasicObject` has no nil?,
    // so the truthiness-only marker must not invent an ATC warning. `!`, `==`,
    // `&.` and `case` keep the reference's silence.
    let ops = b"\
x = W.g.nil?; puts 1 if x
if W.g.nil?; 1; end
x = !W.g; puts 1 if x
x = W.g == 1; puts 1 if x
c = nil; c = 1 if W.g&.to_s; c.succ
x = W.g; case x; when nil then 2; end
if W.g; 1; end
x = Ctl.b.nil?; puts 1 if x
if Ctl.b.nil?; 1; end
x = !Ctl.b; puts 1 if x
x = Ctl.b == 1; puts 1 if x
c = nil; c = 1 if Ctl.b&.to_s; c.succ
x = Ctl.b; case x; when nil then 2; end
";
    let line_of = |off: usize| ops[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let mut rows: Vec<(&str, usize)> = run_with_project_sig("1381-ops", sig, ops)
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset)))
        .collect();
    rows.sort_by_key(|(_, line)| *line);
    assert_eq!(
        rows,
        vec![
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1),
            (CALL_POSSIBLE_NIL_RECEIVER, 12),
        ],
        "nil? folds only where the reference knows it; no new ATC on BasicObject"
    );
}

/// rigor-rs#1381 H: a namespaced type alias no longer gets a leaf fallback the
/// reference cannot resolve; valid lexical/absolute/top-level resolution keeps
/// working; a duplicate alias follows the reference's per-file quarantine in
/// both file orders.
#[test]
fn alias_leaf_fallback_and_duplicate_1381() {
    let h1 = "module App\n  type id = Integer\nend\nclass V\n  def self.f: () -> id\nend\n";
    let src = b"V.f.nope\nc = nil\nc = 1 if V.f\nc.succ\n";
    let rows: Vec<(&str, usize, String)> = run_with_project_sig("1381-h1", h1, src)
        .into_iter()
        .map(|d| {
            let line = src[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1;
            (d.rule_id, line, d.message)
        })
        .collect();
    assert_eq!(
        rows,
        vec![(
            CALL_POSSIBLE_NIL_RECEIVER,
            4,
            "possible nil receiver: `succ' is undefined on NilClass".to_string()
        )],
        "unresolved namespaced alias must stay untyped"
    );

    let ctrl = "\
type id = String
module App
  type id = Integer
  class V
    def self.f: () -> id
    def self.abs: () -> ::id
  end
  module Inner
    class V
      def self.f: () -> id
    end
  end
end
class TopV
  def self.f: () -> id
end
";
    let ctrl_src = b"\
App::V.f.nope
App::V.abs.nope
App::Inner::V.f.nope
TopV.f.nope
";
    let line_of = |off: usize| ctrl_src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> = run_with_project_sig("1381-hctrl", ctrl, ctrl_src)
        .into_iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
        .collect();
    assert_eq!(
        rows,
        vec![
            (CALL_UNDEFINED_METHOD, 1, "undefined method `nope' for Integer".to_string()),
            (CALL_UNDEFINED_METHOD, 2, "undefined method `nope' for String".to_string()),
            (CALL_UNDEFINED_METHOD, 3, "undefined method `nope' for Integer".to_string()),
            (CALL_UNDEFINED_METHOD, 4, "undefined method `nope' for String".to_string()),
        ]
    );

    let int_alias = "module App\n  type id = Integer\nend\n";
    let str_alias = "module App\n  type id = String\nend\n";
    let v_decl = "module App\n  class V\n    def self.f: () -> id\n  end\nend\n";
    let dup_src = b"App::V.f.nope\n";
    // First sorted file wins; the second duplicate file is dropped whole.
    for (label, files, expect) in [
        (
            "int-then-str-v-in-first",
            vec![
                ("a.rbs", "module App\n  type id = Integer\nend\nmodule App\n  class V\n    def self.f: () -> id\n  end\nend\n"),
                ("b.rbs", str_alias),
            ],
            Some("undefined method `nope' for Integer"),
        ),
        (
            "str-then-int-v-in-second",
            vec![
                ("a.rbs", str_alias),
                ("b.rbs", "module App\n  type id = Integer\nend\nmodule App\n  class V\n    def self.f: () -> id\n  end\nend\n"),
            ],
            None,
        ),
        (
            "int-then-str-v-in-third",
            vec![("a.rbs", int_alias), ("b.rbs", str_alias), ("c.rbs", v_decl)],
            Some("undefined method `nope' for Integer"),
        ),
        (
            "str-then-int-v-in-third",
            vec![("a.rbs", str_alias), ("b.rbs", int_alias), ("c.rbs", v_decl)],
            Some("undefined method `nope' for String"),
        ),
    ] {
        let diags = run_with_project_sig_files(&format!("1381-{label}"), &files, dup_src);
        let msgs: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        match expect {
            Some(msg) => assert_eq!(msgs, vec![msg], "{label}"),
            None => assert!(msgs.is_empty(), "{label}: {diags:?}"),
        }
    }
}

/// rigor-rs#1381 I: a `def` after a bare `module_function` is a singleton
/// method for the source-definition guard — across resets, reopens and nested
/// class/module scopes, while named `module_function :m` / `module_function
/// def m` keep the reference's arg-binding behavior.
#[test]
fn bare_module_function_singleton_guard_1381() {
    let sig = "\
module MF
  def self.m: [X] (X) -> (X? & String)
  def self.n: [X] (X) -> (X? & String)
  def self.p: [X] (X) -> (X? & String)
  class C
    def self.m: [X] (X) -> (X? & String)
  end
  module Inner
    def self.m: [X] (X) -> (X? & String)
  end
end
";
    let src = b"\
module MF; module_function; def m(x) = x; end; x = MF.m(nil); puts 1 if x
module MF; module_function; def m(x) = x; public; def m(x) = x; end; x = MF.m(nil); puts 1 if x
module MF; module_function; def n(x) = x; private; def n(x) = x; end; x = MF.n(nil); puts 1 if x
module MF; module_function; end; module MF; def p(x) = x; end; x = MF.p(nil); puts 1 if x
module MF; def p(x) = x; end; module MF; module_function; end; x = MF.p(nil); puts 1 if x
module MF; module_function; class C; def self.m(x) = x; end; end; x = MF::C.m(nil); puts 1 if x
module MF; module_function; module Inner; def self.m(x) = x; end; end; x = MF::Inner.m(nil); puts 1 if x
";
    let diags = run_with_project_sig("1381-i-bare", sig, src);
    assert!(diags.is_empty(), "bare module_function rows must be silent: {diags:?}");

    // Nested class/module controls: the toggle stays scoped to MF's own body.
    let scoped = b"\
module MF; module_function; class C; def m(x) = x; end; end; x = MF::C.m(nil); puts 1 if x
module MF; module_function; module Inner; def m(x) = x; end; end; x = MF::Inner.m(nil); puts 1 if x
";
    let line_of = |off: usize| scoped[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize)> = run_with_project_sig("1381-i-scoped", sig, scoped)
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset)))
        .collect();
    assert_eq!(
        rows,
        vec![
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1),
            (FLOW_ALWAYS_TRUTHY_CONDITION, 2),
        ]
    );

    // Named `module_function` forms are not the bare toggle on the reference.
    let named = b"\
module MF; def m(x) = x; module_function :m; end; x = MF.m(nil); puts 1 if x
module MF; module_function def m(x) = x; end; x = MF.m(nil); puts 1 if x
";
    let rows: Vec<(&str, usize)> = run_with_project_sig("1381-i-named", sig, named)
        .iter()
        .map(|d| {
            let line = named[..d.start_offset].iter().filter(|&&b| b == b'\n').count() + 1;
            (d.rule_id, line)
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (FLOW_ALWAYS_TRUTHY_CONDITION, 1),
            (FLOW_ALWAYS_TRUTHY_CONDITION, 2),
        ]
    );
}

/// rigor-rs#1381 follow-up rows: an intersection first member `Comparable`
/// stays truthy in a ternary arm and chains through `nil?` to the constant
/// `false` the reference folds.
#[test]
fn intersection_ternary_and_nil_chain_1381() {
    let sig = "class S\n  def self.s: () -> (Comparable & String)\nend\n";
    let src = b"y = S.s ? 1 : nil; y.succ\nS.s.nil?.nope\n";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> = run_with_project_sig("1381-s", sig, src)
        .into_iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
        .collect();
    assert_eq!(
        rows,
        vec![(
            CALL_UNDEFINED_METHOD,
            2,
            "undefined method `nope' for false".to_string()
        )]
    );
}

/// rigor-rs#1368: `| ...` overload continuation carries the methods seen so
/// far through the singleton layer walk (own first, then the continued
/// definition in import order), including extended/included modules, reopened
/// declarations, generic `extend` substitution, aliases/private methods, block
/// overloads, and return selection. Controls without `...` still fire.
#[test]
fn project_sig_singleton_overload_continuation_1368() {
    let rbs = r#"
module B3Z
  def x: (Integer) -> Integer
end
module B3M
  include B3Z
  def x: (String) -> Integer | ...
end
class B3
  extend B3M
end
module B3MPlain
  include B3Z
  def x: (String) -> Integer
end
class B3Ctl
  extend B3MPlain
end

class B2A
  def self.x: (Integer) -> Integer
end
module B2M
  def x: (String) -> String
end
class B2 < B2A
  extend B2M
  def self.x: (Symbol) -> Symbol | ...
end
module B2MPlain
  def x: (String) -> String
end
class B2Ctl < B2A
  extend B2MPlain
  def self.x: (Symbol) -> Symbol
end

module IZ
  def x: (Integer) -> Integer
end
module IM
  include IZ
  def x: (String) -> Integer | ...
end
class IC
  include IM
end

module SBaseM
  def y: (String) -> String
end
class S
  extend SBaseM
  def self.y: (Symbol) -> Symbol | ...
end

module TZ
  def z: (Integer) -> Integer
end
module TM1
  include TZ
  def z: (String) -> Integer | ...
end
module TM2
  include TM1
  def z: (Symbol) -> Integer | ...
end
class T
  extend TM2
end

class UBase
  def self.u: (Integer) -> Integer
end
module UM
  def u: (String) -> Integer | ...
end
class U < UBase
  extend UM
end

module NM
  def n: (String) -> Integer | ...
end
class N
  extend NM
end

module GM[T]
  def g: (T) -> T
end
module GN
  def g: (String) -> String | ...
end
class G
  extend GM[Integer]
  extend GN
end

module BM
  def b: (Integer) -> Integer
       | (Integer) { (Integer) -> void } -> nil
end
module BN
  def b: (String) -> String | ...
end
class Bk
  extend BM
  extend BN
end
"#;
    let src = b"\
B3.x(1)
B3.x(:a)
B3Ctl.x(1)
B2.x(\"a\")
B2.x(\"a\").nope
B2.x(1)
B2Ctl.x(\"a\")
IC.new.x(1)
IC.new.x(:a)
S.y(1.0)
T.z(1.0)
U.u(1.0)
G.g(1).upcase
G.g(\"a\").nope
B2.x
Bk.b(1) { |x| x }.nope
Bk.b(\"a\").nope
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let mut diags = run_with_project_sig("issue1368", rbs, src);
    diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
    let rows: Vec<(&str, usize, String)> = diags
        .iter()
        .map(|d| (d.rule_id, line_of(d.start_offset), d.message.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                2,
                "argument type mismatch at `x' on B3: expected String | Integer, got :a"
                    .to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                3,
                "argument type mismatch at `x' on B3Ctl: expected String, got 1".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                5,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                6,
                "argument type mismatch at `x' on B2: expected Symbol | String, got 1"
                    .to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                7,
                "argument type mismatch at `x' on B2Ctl: expected Symbol, got \"a\""
                    .to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                9,
                "argument type mismatch at `x' on IC: expected String | Integer, got :a"
                    .to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                10,
                "argument type mismatch at `y' on S: expected Symbol | String, got 1.0"
                    .to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                11,
                "argument type mismatch at `z' on T: expected Symbol | String | Integer, got 1.0"
                    .to_string()
            ),
            (
                CALL_ARGUMENT_TYPE_MISMATCH,
                12,
                "argument type mismatch at `u' on U: expected String | Integer, got 1.0"
                    .to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                13,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                14,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_WRONG_ARITY,
                15,
                "wrong number of arguments to `x' on B2 (given 0, expected 1)".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                16,
                "undefined method `nope' for nil".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                17,
                "undefined method `nope' for String".to_string()
            ),
        ]
    );

    // Nothing to continue: InvalidOverloadMethodError drops the definition;
    // no port-only call diagnostic fires (the run-level warning is checked in
    // the probe table and by the index definition-build facts).
    let bad = run_with_project_sig(
        "issue1368-bad",
        "module NM\n  def n: (String) -> Integer | ...\nend\nclass N\n  extend NM\nend\n",
        b"N.nope\nN.n(1)\n",
    );
    let bad: Vec<_> = bad
        .into_iter()
        .filter(|d| d.rule_id != "rbs.coverage.definition-build-failed")
        .collect();
    assert!(bad.is_empty(), "no call diagnostics, got {bad:?}");
}

/// rigor-rs#1388 finding 1 / PR #1386 review finding 2: a class-object block
/// call with a block-level `break` declines to `untyped` (no false positive);
/// the same calls without `break`, with a nested/loop `break`, or with
/// `next`/`return` keep their existing return typing. The reference still
/// reports PNR on the two rows where the break value is checked; the port is
/// silent there (disclosed coverage loss).
#[test]
fn project_sig_singleton_block_break_1388() {
    let rbs = r#"
class Repo
  def self.each_row: () { (Integer) -> void } -> Integer
  def self.nilr: () { (Integer) -> void } -> nil
  def self.arr: () { (Integer) -> void } -> Array[Integer]
  def self.slf: () { (Integer) -> void } -> self
  def self.open: () { (Repo) -> void } -> Repo
  def self.cmp: () { (Integer) -> void } -> Comparable
  def size: () -> Integer
end
"#;
    let src = b"\
row = Repo.nilr { |r| break r if r > 1 }; puts 1 if row
row = Repo.nilr { |r| break r if r > 1 }; row.succ
row = Repo.arr { |r| break r if r > 1 }; row.succ
row = Repo.slf { |r| break r if r > 1 }; row.succ
Repo.each_row { |r| break r.to_s if r > 1 }.upcase
x = Repo.open { |r| break r.size }; x.succ
x = Repo.open { |v| break \"a\" }; x.upcase
x = Repo.cmp { |v| break nil }; z = x.nil?; puts 1 if z
x = Repo.open { break }; y = nil; y = 1 if x; y.succ
row = Repo.nilr { |r| r }; row.succ
row = Repo.arr { |r| r }; row.succ
row = Repo.slf { |r| r }; row.succ
Repo.each_row { |r| r.to_s }.upcase
x = Repo.open { |r| r.size }; x.succ
x = Repo.open { |v| \"a\" }; x.upcase
row = Repo.nilr { |r| [1].each { break r }; r }; row.succ
row = Repo.nilr { |r| while true; break; end; r }; row.succ
row = Repo.nilr { |r| next r }; row.succ
def f; Repo.nilr { return 1 }; end; f.succ
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> =
        run_with_project_sig("issue1388-break", rbs, src)
            .into_iter()
            .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
            .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_POSSIBLE_NIL_RECEIVER,
                9,
                "possible nil receiver: `succ' is undefined on NilClass".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                10,
                "undefined method `succ' for nil".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                11,
                "undefined method `succ' for Array[Integer]".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                12,
                "undefined method `succ' for singleton(Repo)".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                13,
                "undefined method `upcase' for Integer".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                14,
                "undefined method `succ' for Repo".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                15,
                "undefined method `upcase' for Repo".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                16,
                "undefined method `succ' for nil".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                17,
                "undefined method `succ' for nil".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                18,
                "undefined method `succ' for nil".to_string()
            ),
        ]
    );
}

/// rigor-rs#1388 finding 7: `tap` / `then` / `yield_self` bind the block
/// parameter to the receiver's `self` projection. A disagreeing union (`bool`,
/// `String | Integer`, `Array[Integer] | Array[String]`) declines to untyped;
/// an agreeing union or a single class keeps firing.
#[test]
fn project_sig_tap_block_self_type_1388() {
    let rbs = r#"
class W
  def self.b: () -> bool
  def self.t: () -> true
  def self.s: () -> String
  def self.u: () -> (String | Integer)
  def self.ss: () -> ("a" | "b")
  def self.arrs: () -> (Array[Integer] | Array[String])
  def self.one: () -> Array[Integer]
end
"#;
    let src = b"\
W.b.tap { |v| v.nope }
W.b.then { |v| v.nope }
W.b.yield_self { |v| v.nope }
W.u.tap { |v| v.nope }
W.u.then { |v| v.nope }
W.arrs.tap { |v| v.nope }
W.s.tap { |v| v.nope }
W.t.tap { |v| v.nope }
W.ss.tap { |v| v.nope }
W.one.tap { |v| v.nope }
\"s\".tap { |v| v.nope }
1.tap { |v| v.upcase }
";
    let line_of = |off: usize| src[..off].iter().filter(|&&b| b == b'\n').count() + 1;
    let rows: Vec<(&str, usize, String)> =
        run_with_project_sig("issue1388-tap-bool", rbs, src)
            .into_iter()
            .map(|d| (d.rule_id, line_of(d.start_offset), d.message))
            .collect();
    assert_eq!(
        rows,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                7,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                8,
                "undefined method `nope' for TrueClass".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                9,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                10,
                "undefined method `nope' for Array[Integer]".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                11,
                "undefined method `nope' for String".to_string()
            ),
            (
                CALL_UNDEFINED_METHOD,
                12,
                "undefined method `upcase' for Integer".to_string()
            ),
        ]
    );
}

/// rigor-rs#1410: a literal `send` / `__send__` / `public_send` with a
/// Symbol selector dispatches to the named method; when the receiver's
/// project defines `send` (own or inherited from an included module) the
/// call is that project `send` body instead (`GenuineSend` / `own_send_type`).
/// Every tuple below is oracle-measured at pin `v0.4.9`.
#[test]
fn literal_send_project_definition_inherited_from_module_1410() {
    let rows = |src: &[u8]| -> Vec<(&'static str, (usize, usize), Severity, String)> {
        run(src)
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset), d.severity, d.message))
            .collect()
    };
    let always_truthy = |line, col| {
        (
            FLOW_ALWAYS_TRUTHY_CONDITION,
            (line, col),
            Severity::Warning,
            "condition is always truthy (the surrounding flow proves it folds to a constant)".to_string(),
        )
    };
    let possible_nil = |line, col| {
        (
            CALL_POSSIBLE_NIL_RECEIVER,
            (line, col),
            Severity::Error,
            "possible nil receiver: `succ' is undefined on NilClass".to_string(),
        )
    };
    let undefined = |line, col, name: &str, recv: &str| {
        (
            CALL_UNDEFINED_METHOD,
            (line, col),
            Severity::Error,
            format!("undefined method `{name}' for {recv}"),
        )
    };

    // The issue row: `send` inherited from an included module returns its
    // second argument (`0`), so the ternary condition folds truthy.
    let issue = b"module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
y = Ml.new.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(issue), vec![always_truthy(3, 5)]);

    // The issue's coverage-gap mention and the same result used directly.
    let upcase = b"module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
Ml.new.send(:hello, 0).upcase\n";
    assert_eq!(rows(upcase), vec![undefined(3, 24, "upcase", "0")]);

    // Upstream #3254's neighbouring rule: a class's own `send` is not read
    // as a literal send.
    let own_send = b"class Mailer\n  def send(name, n) = n\n  def hello(n) = \"s\"\nend\n\
Mailer.new.send(:hello, 0).upcase\n";
    assert_eq!(rows(own_send), vec![undefined(5, 28, "upcase", "0")]);
    let own_send_cond = b"class Mailer\n  def send(name, n) = n\nend\n\
y = Mailer.new.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(own_send_cond), vec![always_truthy(4, 5)]);

    // `__send__` / `public_send` keep the reflective literal reading even
    // when the receiver's module defines `send`.
    let reflective = b"module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
Ml.new.__send__(:hello, 0).upcase\n\
Ml.new.public_send(:hello, 0).upcase\n";
    assert!(rows(reflective).is_empty());
    for method in ["__send__", "public_send"] {
        let src = format!(
            "module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
y = Ml.new.{method}(:hello, 0) ? 1 : nil\n\
y.succ\n"
        );
        assert_eq!(rows(src.as_bytes()), vec![always_truthy(3, 5)], "{method}");
    }

    // A non-literal first argument does not take the literal-send reading.
    let nonliteral = b"module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
def n = :hello\n\
y = Ml.new.send(n, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(nonliteral), vec![possible_nil(5, 3)]);

    // A receiver whose class has no project `send` still dispatches the
    // literal selector to `:hello` (`"s"` is truthy).
    let no_send = b"class Ml; def hello(n) = \"s\"; end\n\
y = Ml.new.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(no_send), vec![always_truthy(2, 5)]);

    // Must-still-fire: a real undefined method on the result still fires.
    let must_fire = b"module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
y = Ml.new.send(:hello, 0) ? 1 : nil\n\
y.nope\n";
    assert_eq!(rows(must_fire), vec![undefined(4, 3, "nope", "1"), always_truthy(3, 5)]);
    let missing_target = b"module SendM; def send(n, x) = x; end\n\
class Ml; include SendM; def hello(n) = \"s\"; end\n\
Ml.new.send(:nope, 0).upcase\n";
    assert_eq!(rows(missing_target), vec![undefined(3, 23, "upcase", "0")]);
}

/// rigor-rs#1410 review round 1: `GenuineSend.project_definer` is an
/// existence read over project ancestors in Ruby MRO (`prepend` ahead of the
/// class, include order, extended modules and singleton prepends), and a
/// project class/module constant receiver is a `Singleton` carrier. Every
/// tuple below is oracle-measured at pin `v0.4.9`.
#[test]
fn literal_send_project_definer_mro_and_singleton_1410() {
    let rows = |src: &[u8]| -> Vec<(&'static str, (usize, usize), Severity, String)> {
        run(src)
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset), d.severity, d.message))
            .collect()
    };
    let always_truthy = |line, col| {
        (
            FLOW_ALWAYS_TRUTHY_CONDITION,
            (line, col),
            Severity::Warning,
            "condition is always truthy (the surrounding flow proves it folds to a constant)".to_string(),
        )
    };
    let always_falsey = |line, col| {
        (
            FLOW_ALWAYS_TRUTHY_CONDITION,
            (line, col),
            Severity::Warning,
            "condition is always falsey (the surrounding flow proves it folds to a constant)".to_string(),
        )
    };
    let possible_nil = |line, col| {
        (
            CALL_POSSIBLE_NIL_RECEIVER,
            (line, col),
            Severity::Error,
            "possible nil receiver: `succ' is undefined on NilClass".to_string(),
        )
    };
    let undefined = |line, col, name: &str, recv: &str| {
        (
            CALL_UNDEFINED_METHOD,
            (line, col),
            Severity::Error,
            format!("undefined method `{name}' for {recv}"),
        )
    };

    // `prepend` wins over the class's own `send`; the typing read declines
    // (prepend wedge) and the ordinary path stays possible-nil like master.
    let prepend_over_own = b"module P; def send(n, x) = nil; end\n\
class C; prepend P; def send(n, x) = \"s\"; def hello(n) = \"s\"; end\n\
y = C.new.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(prepend_over_own), vec![possible_nil(4, 3)]);

    // Last `include` wins: the ordering is ambiguous to the typing read, so
    // the literal-send rung falls back to master's silent path.
    let include_order = b"module M1; def send(n, x) = nil; end\n\
module M2; def send(n, x) = \"s\"; end\n\
class C; include M1; include M2; def hello(n) = nil; end\n\
C.new.send(:hello, 0).upcase\n";
    assert!(rows(include_order).is_empty());

    // Class's own `def self.send`, an extended module's `send`, and a
    // module's own `def self.send` are all non-genuine on the class object.
    let own_self_send = b"class C\n  def self.send(n, x) = \"s\"\n  def self.hello(n) = nil\nend\n\
C.send(:hello, 0).upcase\n";
    assert!(rows(own_self_send).is_empty());
    let extend_send = b"module E; def send(n, x) = \"s\"; end\n\
class C; extend E; def self.hello(n) = nil; end\n\
C.send(:hello, 0).upcase\n";
    assert!(rows(extend_send).is_empty());
    let module_self_send = b"module M\n  def self.send(n, x) = \"s\"\n  def self.hello(n) = nil\nend\n\
M.send(:hello, 0).upcase\n";
    assert!(rows(module_self_send).is_empty());

    let own_self_send_ternary = b"class C\n  def self.send(n, x) = \"s\"\n  def self.hello(n) = nil\nend\n\
y = C.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(own_self_send_ternary), vec![always_truthy(5, 5)]);

    // The nil-returning singleton bodies now resolve and fire like the
    // reference, including the always-falsey ternary.
    let own_self_send_nil = b"class C\n  def self.send(n, x) = nil\n  def self.hello(n) = \"s\"\nend\n\
C.send(:hello, 0).upcase\n";
    assert_eq!(rows(own_self_send_nil), vec![undefined(5, 19, "upcase", "nil")]);
    let extend_send_nil = b"module E; def send(n, x) = nil; end\n\
class C; extend E; def self.hello(n) = \"s\"; end\n\
C.send(:hello, 0).upcase\n";
    assert_eq!(rows(extend_send_nil), vec![undefined(3, 19, "upcase", "nil")]);
    let extend_send_nil_ternary = b"module E; def send(n, x) = nil; end\n\
class C; extend E; def self.hello(n) = \"s\"; end\n\
y = C.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(
        rows(extend_send_nil_ternary),
        vec![undefined(4, 3, "succ", "nil"), always_falsey(3, 5)]
    );

    // `prepend P` (nil) ahead of `include I` ("s"): P wins, falsey ternary.
    let prepend_include = b"module P; def send(n, x) = nil; end\n\
module I; def send(n, x) = \"s\"; end\n\
class C; prepend P; include I; def hello(n) = \"s\"; end\n\
y = C.new.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(
        rows(prepend_include),
        vec![undefined(5, 3, "succ", "nil"), always_falsey(4, 5)]
    );

    // Singleton-side prepend and `extend` on a module, plus the
    // `define_method(:send)` macro control (not a project `def`).
    let singleton_prepend = b"module P; def send(n, x) = nil; end\n\
class C\n  class << self\n    prepend P\n  end\n  def self.hello(n) = \"s\"\nend\n\
C.send(:hello, 0).upcase\n";
    assert_eq!(
        rows(singleton_prepend),
        vec![undefined(8, 19, "upcase", "nil")]
    );
    let module_extend = b"module E; def send(n, x) = nil; end\n\
module M; extend E; def self.hello(n) = \"s\"; end\n\
M.send(:hello, 0).upcase\n";
    assert_eq!(rows(module_extend), vec![undefined(3, 19, "upcase", "nil")]);
    let define_method = b"class Ml\n  define_method(:send) { |n, x| x }\n  def hello(n) = \"s\"\nend\n\
y = Ml.new.send(:hello, 0) ? 1 : nil\n\
y.succ\n";
    assert_eq!(rows(define_method), vec![always_truthy(5, 5)]);
}

/// rigor-rs#1444: an explicit `self.send` receiver is `SelfNode` in the
/// reference, typed to `scope.self_type` (`Nominal[enclosing]` in an instance
/// method), so `GenuineSend.type?` sees the project `send` and the call is
/// that body instead of the inner selector. Every tuple below is
/// oracle-measured at pin `v0.4.9`.
#[test]
fn literal_send_explicit_self_receiver_1444() {
    let rows = |src: &[u8]| -> Vec<(&'static str, (usize, usize), Severity, String)> {
        run(src)
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset), d.severity, d.message))
            .collect()
    };
    let always_truthy = |line, col| {
        (
            FLOW_ALWAYS_TRUTHY_CONDITION,
            (line, col),
            Severity::Warning,
            "condition is always truthy (the surrounding flow proves it folds to a constant)".to_string(),
        )
    };
    let undefined = |line, col, name: &str, recv: &str| {
        (
            CALL_UNDEFINED_METHOD,
            (line, col),
            Severity::Error,
            format!("undefined method `{name}' for {recv}"),
        )
    };

    // Blocking rows: the class's own `send` and a superclass `send` return
    // `"s"`, so the chained `upcase` stays silent rather than dispatching the
    // inner `:hello` (which returns nil).
    let own_send = b"class C\n  def send(n, x) = \"s\"\n  def hello(n) = nil\n  def run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert!(rows(own_send).is_empty());
    let superclass_send = b"class P; def send(n, x) = \"s\"; end\n\
class C < P\n  def hello(n) = nil\n  def run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert!(rows(superclass_send).is_empty());

    // Convergence rows: the own `send` body's nil return now fires on the
    // chain, and the ternary condition takes the project `send`'s truthiness.
    let own_send_nil = b"class C\n  def send(n, x) = nil\n  def hello(n) = \"s\"\n  def run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert_eq!(rows(own_send_nil), vec![undefined(5, 26, "upcase", "nil")]);
    let own_send_ternary = b"class C\n  def send(n, x) = \"s\"\n  def hello(n) = nil\n  def run\n    y = self.send(:hello, 0) ? 1 : nil\n    y.succ\n  end\nend\n";
    assert_eq!(rows(own_send_ternary), vec![always_truthy(5, 9)]);
    let include_send_ternary = b"module M; def send(n, x) = \"s\"; end\n\
class C\n  include M\n  def hello(n) = nil\n  def run\n    y = self.send(:hello, 0) ? 1 : nil\n    y.succ\n  end\nend\n";
    assert_eq!(rows(include_send_ternary), vec![always_truthy(6, 9)]);

    // Singleton `self` resolves to `Singleton[enclosing]`: the reference's
    // `own_send_type` declines the non-Nominal carrier and falls to ordinary
    // dispatch, which still sees the project singleton `send`.
    let singleton_send = b"class C\n  def self.send(n, x) = \"s\"\n  def self.hello(n) = nil\n  def self.run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert!(rows(singleton_send).is_empty());
    let singleton_send_nil = b"class C\n  def self.send(n, x) = nil\n  def self.hello(n) = \"s\"\n  def self.run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert_eq!(
        rows(singleton_send_nil),
        vec![undefined(5, 26, "upcase", "nil")]
    );

    // Must-still-fire controls: the project `send` result is still checked,
    // a genuine `Kernel#send` still dispatches the inner selector, and
    // `__send__` / `public_send` keep the reflective reading.
    let must_fire = b"class C\n  def send(n, x) = \"s\"\n  def hello(n) = \"s\"\n  def run\n    self.send(:hello, 0).nope\n  end\nend\n";
    assert_eq!(rows(must_fire), vec![undefined(5, 26, "nope", "\"s\"")]);
    let param_bound = b"class C\n  def send(n, x) = x\n  def hello(n) = \"s\"\n  def run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert_eq!(rows(param_bound), vec![undefined(5, 26, "upcase", "0")]);
    let genuine = b"class C\n  def hello(n) = nil\n  def run\n    self.send(:hello, 0).upcase\n  end\nend\n";
    assert_eq!(rows(genuine), vec![undefined(4, 26, "upcase", "nil")]);
    let reflective = b"class C\n  def send(n, x) = \"s\"\n  def hello(n) = nil\n  def run\n    self.__send__(:hello, 0).upcase\n    self.public_send(:hello, 0).upcase\n  end\nend\n";
    assert_eq!(
        rows(reflective),
        vec![
            undefined(5, 30, "upcase", "nil"),
            undefined(6, 33, "upcase", "nil")
        ]
    );
}

/// Issue #1413 — the 13 rows the upstream #3347 decline still reported on
/// v0.4.9, measured on the pin. Twelve are silent on both engines (exit 0);
/// row 7 reports the reference's one diagnostic on the unfloored `else` arm
/// (`zork for 1` at 2:55) with the extra port row gone.
type Issue1413Diag = (&'static str, (usize, usize));
type Issue1413Row = (&'static [u8], &'static [Issue1413Diag]);

#[test]
fn issue1413_opaque_mutation_residuals_match_the_oracle() {
    let rows: &[Issue1413Row] = &[
        (
            b"def m(c)\n  o = {a: 1}; while c; yield o; break if c; o = {a: 1}; end; puts 1 if o[:a] == 1\nend\n",
            &[],
        ),
        (
            b"def m(c)\n  o = [1]; while c; yield o; break; o = [1]; end; o[0].zork\nend\n",
            &[],
        ),
        (
            b"def m(c)\n  o = {a: 1}; until c; yield o; break if c; o = {a: 1}; end; puts 1 if o[:a] == 1\nend\n",
            &[],
        ),
        (
            b"def m(c)\n  o = [1]; 3.times { yield o; next if c; o = [1] }; o[0].zork\nend\n",
            &[],
        ),
        (
            b"def m(c)\n  o = [1]; while c; o[0].zork; o = [1]; yield o; end\nend\n",
            &[],
        ),
        (
            b"def m\n  o = [1, 2]; yield o; v = o.first; v.zork\nend\n",
            &[],
        ),
        (
            b"def m\n  o = [1, 2]; if block_given?; yield o; else; o.first.zork; end; o.first.zork; o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 55))],
        ),
        (
            b"def m(xs, name)\n  xs = [1]; d = xs; d.send(name); xs[0].zork\nend\n",
            &[],
        ),
        (
            b"def m(c, name)\n  xs = [1]; ys = [1]; (c ? xs : ys).send(name); xs[0].zork\nend\n",
            &[],
        ),
        (
            b"xs = [1]; begin; [xs].each(&:clear); rescue; xs[0].zork; end; xs[0].zork\n",
            &[],
        ),
        (
            b"k = {a: 1}; f = -> { k.default = 3 }; k[:zz].zork\n",
            &[],
        ),
        (
            b"def m(blk)\n  xs = [1]; blk.call(xs.dup); blk.call([xs]); blk.call(k: xs); xs[0].zork\nend\n",
            &[],
        ),
    ];
    for (src, expected) in rows {
        let got: Vec<Issue1413Diag> = run(src)
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset)))
            .collect();
        assert_eq!(&got, expected, "source: {}", String::from_utf8_lossy(src));
    }

    // Must-still-fire controls: the value-dependent rows the reference
    // keeps (a class-level row on the floored local itself, a plain local,
    // a known default key, a non-mutating block, an after-rebind read, both
    // arms floored, a class-preserving derived read), plus the round-2
    // `redo` and lambda-symbol-proc coverage-loss regressions.
    let controls: &[Issue1413Row] = &[
        (
            b"def j200\n  s = \"x\"; yield s; s.upcas\n  t = \"x\"; yield t; t.upcase(1, 2, 3, 4)\n  u = [1]; yield u; u.zork; u[0].zork\nend\n",
            &[
                (CALL_UNDEFINED_METHOD, (2, 23)),
                (CALL_WRONG_ARITY, (3, 23)),
                (CALL_UNDEFINED_METHOD, (4, 23)),
            ],
        ),
        (
            b"def f\n  xs = [1]; xs[0].zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 19))],
        ),
        (
            b"k = {a: 1}; f = -> { k.default = 3 }; k[:a].zork\n",
            &[(CALL_UNDEFINED_METHOD, (1, 45))],
        ),
        (
            b"def m(blk)\n  xs = [1]; blk.call([xs]); xs[0].zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 35))],
        ),
        (
            b"def f(c)\n  o = [1]; while c; o[0].zork; yield o; o = [1]; end\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 26))],
        ),
        (
            b"def f(c)\n  o = 'x'; if c; yield o; end; o.upcas\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 34))],
        ),
        (
            b"def f(c)\n  o = [1, 2]; if c; yield o; else; yield o; end; o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 52))],
        ),
        (
            b"def f\n  o = [1, 2]; yield o; v = o.size; v.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (2, 38))],
        ),
        (
            b"def m(c)\n  o = [1]\n  while c\n    yield o\n    redo if c\n    o = [1]\n  end\n  o[0].zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (8, 8))],
        ),
        (
            b"def m(c)\n  o = {a: 1}\n  while c\n    yield o\n    redo if c\n    o = {a: 1}\n  end\n  puts 1 if o[:a] == 1\nend\n",
            &[(FLOW_ALWAYS_TRUTHY_CONDITION, (8, 13))],
        ),
        (
            b"def m\n  xs = [1]\n  f = -> { [xs].each(&:clear) }\n  xs[0].zork\nend\n",
            &[
                (CALL_UNDEFINED_METHOD, (4, 9)),
                (FLOW_DEAD_ASSIGNMENT, (3, 3)),
            ],
        ),
        (
            b"def m\n  xs = [1]\n  f = -> { [xs].each(&:clear) }\n  f.call\n  xs[0].zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (5, 9))],
        ),
    ];
    for (src, expected) in controls {
        let got: Vec<Issue1413Diag> = run(src)
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset)))
            .collect();
        assert_eq!(&got, expected, "control: {}", String::from_utf8_lossy(src));
    }

}

/// Issue #1457 / upstream #3341 (`LoopStoreSites`) — a store in a
/// `while` / `until` body is typed in the scope the loop's rebind fixpoint
/// leaves there, not in the continuation join. Every row below was probed on
/// the pinned v0.4.9 oracle with a fresh cwd (`harness/probe.py`), full tuple
/// including message and exit code: an error row exits 1, a silent control 0.
#[test]
fn issue_1457_loop_store_site_scopes_match_the_oracle() {
    type DiagRow = (&'static str, (usize, usize), Severity, String);
    let run_full = |src: &[u8]| -> (Vec<DiagRow>, i32) {
        let diags = run(src);
        let exit = if diags.iter().any(|d| d.severity == Severity::Error) {
            1
        } else {
            0
        };
        let rows = diags
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset), d.severity, d.message))
            .collect();
        (rows, exit)
    };
    type Row = (&'static str, (usize, usize), Severity, &'static str);
    type Case = (&'static [u8], &'static [Row]);
    let rows: &[Case] = &[
        // The issue's confirmed row: the store reads the loop-carried `i` at
        // its settled `Integer`, so the collected element is `Integer`.
        (
            b"xs = []\ni = 0\nwhile i < 2\n  xs << i\n  i += 1\nend\nxs[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (7, 7),
                Severity::Error,
                "undefined method `nope' for Integer",
            )],
        ),
        // A body-first local the body always assigns a String: the store
        // never ran on the zero-iteration path whose `nil` seed the
        // continuation join carries.
        (
            b"out = []\ni = 0\nwhile i < 3\n  s = \"a\"\n  out << s\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
        // A rebind AFTER the store is not what the store pushed.
        (
            b"out = []\ni = 0\nwhile i < 3\n  s = \"a\"\n  out << s\n  s = nil\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (9, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
        // Stored before the body's assignment: the first iteration pushes
        // the pre-loop `nil`, so the continuation binding stays.
        (
            b"first = nil\nout = []\ni = 0\nwhile i < 2\n  out << first\n  first = \"a\"\n  i += 1\nend\nout.nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (9, 5),
                Severity::Error,
                "undefined method `nope' for Array[String?]",
            )],
        ),
        // A guarded store narrows its argument to String.
        (
            b"out = []\ni = 0\nwhile i < 3\n  g = rand > 0.5 ? \"a\" : nil\n  out << g if g\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
        // A conditional write is not an assignment the store follows; the
        // continuation binding (and the value an earlier iteration left) joins.
        (
            b"out = []\ni = 0\nwhile i < 3\n  if rand > 0.5 then c = 1 end\n  out << c\n  c = \"x\"\n  i += 1\nend\nout.nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (9, 5),
                Severity::Error,
                "undefined method `nope' for Array[Integer | String | nil]",
            )],
        ),
        // A capped fixpoint widens the binding at the store; the store keeps
        // the loop-carried counter at `Integer`.
        (
            b"out = []\ni = 0\nwhile i < 3\n  n = i\n  out << n\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 8),
                Severity::Error,
                "undefined method `nope' for Integer",
            )],
        ),
        // `until` and the `begin … end while` body share the seam.
        (
            b"out = []\ni = 0\nuntil i >= 3\n  s = \"a\"\n  out << s\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
        (
            b"out = []\ni = 0\nbegin\n  s = \"a\"\n  out << s\n  i += 1\nend while i < 3\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
        // Hash `store` / `[]=` stores the same way.
        (
            b"h = {}\ni = 0\nwhile i < 3\n  s = \"a\"\n  h.store(s, i)\n  i += 1\nend\nh.nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 3),
                Severity::Error,
                "undefined method `nope' for Hash[String, Integer]",
            )],
        ),
        // Nested loops share the outer table.
        (
            b"out = []\ni = 0\nwhile i < 3\n  j = 0\n  while j < 2\n    inner = \"a\"\n    out << inner\n    j += 1\n  end\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (12, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
        // A stored collection the body goes on mutating joins the non-nil
        // part of the continuation binding. Message drift: the v0.4.9 pin
        // emits the same key/position with `Array[Array[1 | Dynamic[top] |
        // Integer] | [1]]` (disclosed).
        (
            b"rows = []\ni = 0\nwhile i < 2\n  row = [1]\n  rows << row\n  row << 2\n  i += 1\nend\nrows.nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (9, 6),
                Severity::Error,
                "undefined method `nope' for Array[Dynamic[Array[Dynamic[top]]] | [1]]",
            )],
        ),
        // Array-or-String seed joins member by member.
        (
            b"text_or_list = rand > 0.5 ? [] : +\"ab\"\ni = 0\nwhile i < 3\n  s = \"a\"\n  text_or_list << s\n  i += 1\nend\ntext_or_list.nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (8, 14),
                Severity::Error,
                "undefined method `nope' for Array[String] | String",
            )],
        ),
        // A store in a block parameter default is non-overlaid and typed at
        // `post_loop` (review round 1, `scan` traversal fix).
        (
            b"out = [\"a\"]\ni = 0\nwhile i < 2\n  [1].each { |x = (out << 1)| x }\n  i += 1\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (7, 8),
                Severity::Error,
                "undefined method `nope' for \"a\" | 1",
            )],
        ),
        // Must-still-fire shadow control: a superclass block writing its OWN
        // parameter is depth 0, not a closure write of the loop local `s`.
        (
            b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\nclass C < (proc { |s| s = :sym }.call)\nend\nout[0].nope\n",
            &[(
                CALL_UNDEFINED_METHOD,
                (12, 8),
                Severity::Error,
                "undefined method `nope' for String",
            )],
        ),
    ];
    for (src, expected) in rows {
        let want: Vec<_> = expected
            .iter()
            .map(|&(rule, loc, severity, message)| (rule, loc, severity, message.to_string()))
            .collect();
        let (got, exit) = run_full(src);
        assert_eq!(got, want, "row: {}", String::from_utf8_lossy(src));
        assert_eq!(exit, 1, "expected exit 1 for {}", String::from_utf8_lossy(src));
    }

    // Controls: stores in bodies that run later/again keep the continuation
    // binding, so their elements stay nilable/Dynamic and the diagnostic the
    // precise store would draw stays silent on both engines.
    for src in [
        // Block body inside the loop.
        &b"out = []\ni = 0\nwhile i < 2\n  s = \"a\"\n  [1, 2].each { out << s; s = 5 }\n  i += 1\nend\nout[0].upcase\n"[..],
        // `for` body has no rebind fixpoint.
        &b"out = []\ni = 0\nwhile i < 2\n  s = \"a\"\n  for x in [1, 2]\n    out << s\n    s = 5\n  end\n  i += 1\nend\nout[0].upcase\n"[..],
        // Rescue / ensure clause store.
        &b"out = []\ni = 0\nwhile i < 2\n  n = 1\n  begin\n    n = \"s\"\n    Integer(\"z\") if i.zero?\n    n = :t\n  rescue ArgumentError\n    out << n\n  ensure\n    out << n\n  end\n  i += 1\nend\nout[0].upcase\n"[..],
        // A closure that writes the local anywhere in the frame.
        &b"out = []\ni = 0\ns = nil\nf = -> { s = :sym }\nwhile i < 2\n  s = \"a\"\n  f.call\n  out << s\n  i += 1\nend\nout[0].upcase\n"[..],
        // A conditional store argument stays nilable.
        &b"out = []\ni = 0\nwhile i < 3\n  s = \"a\" if rand > 0.5\n  out << s\n  i += 1\nend\nout[0].nope\n"[..],
        // Round-1 review counterexample 1a: a lambda parameter-default
        // rewrite (`map!`) is re-applied by `local_rewrites`.
        &b"out = [1]\ni = 0\nwhile i < 2\n  f = ->(x = out.map!(&:to_s)) { x }\n  out << 1\n  i += 1\nend\nout[0].upcase\n"[..],
        // Counterexample 1b: the same rewrite in a block parameter default.
        &b"out = [1]\ni = 0\nwhile i < 2\n  [1].each { |x = out.map!(&:to_s)| x }\n  out << 1\n  i += 1\nend\nout[0].upcase\n"[..],
        // Counterexample 2a: `closure_written` sees a write in a block
        // parameter default (the proc runs in the frame).
        &b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\n[1].each { |x = (proc { s = :sym }.call)| x }\nout[0].nope\n"[..],
        // Counterexample 2b: a class superclass expression reflective write
        // (`binding`) joins every store in the frame.
        &b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\nclass C < (binding)\nend\nout[0].nope\n"[..],
        // Counterexample 2c (g8): the reflective write in a block parameter
        // default inside a method frame.
        &b"def f\n  out = []\n  i = 0\n  s = nil\n  while i < 2\n    s = \"a\"\n    out << s\n    s = 5\n    i += 1\n  end\n  [1].each { |x = binding.local_variable_set(:s, :sym)| x }\n  out[0].nope\nend\n"[..],
        // Counterexample 3: a store in a block parameter default is scanned
        // as a non-overlaid store typed at `post_loop`.
        &b"out = [1]\ni = 0\nwhile i < 2\n  [1].each { |x = (out << gets)| x }\n  i += 1\nend\nout[0].upcase\n"[..],
        // Round-2 g10: a closure write inside a class superclass expression
        // (lowered refine-only tree) joins the loop stores.
        &b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\nclass C < (proc { s = :sym }.call)\nend\nout[0].nope\n"[..],
        &b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\nclass C < (-> { s = :sym }.call)\nend\nout[0].nope\n"[..],
        // Round-2 receiver-bearing `def`: reflective call and closure write in
        // the receiver expression are visible to `closure_written`.
        &b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\ndef (binding).m\nend\nout[0].nope\n"[..],
        &b"out = []\ni = 0\ns = nil\nwhile i < 2\n  s = \"a\"\n  out << s\n  s = 5\n  i += 1\nend\ndef (proc { s = :sym }.call).m\nend\nout[0].nope\n"[..],
    ] {
        let (rows, exit) = run_full(src);
        assert!(
            rows.is_empty(),
            "expected silence (exit 0), got {rows:?} for {}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(exit, 0, "expected exit 0 for {}", String::from_utf8_lossy(src));
    }

    // Must-still-fire control: a loop with no content store keeps its own
    // fixpoint answer.
    let src = b"x = 1\nc = gets\nwhile c\n  x = 2\nend\nx.nope\n";
    let (rows, exit) = run_full(src);
    assert_eq!(exit, 1, "expected exit 1");
    assert_eq!(rows.len(), 1, "expected one diagnostic, got {rows:?}");
    assert_eq!(rows[0].0, CALL_UNDEFINED_METHOD);
    assert_eq!(rows[0].2, Severity::Error);
    assert_eq!(rows[0].3, "undefined method `nope' for 1 | 2");
}

// --- v0.5.1 Phase 2.4 (N2): content floor + receiver_floor / frame_floor ---
// Upstream #3653. The retraction rows match the v0.5.1 reference's full
// tuples (the pin v0.4.9 still reported them); the controls keep firing.

#[test]
fn phase24_receiver_floor_retractions_and_controls() {
    // R1: a core-unanswered call floors the local, retracting the later typo.
    let diags = run(b"a = [1]\na.frob!\na.first.nope\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `frob!' for [1]");

    // R5: frame access (string eval) floors every literal-shape local.
    assert!(run(b"a = [1]\neval(\"a << 's'\")\na.first.nope\n").is_empty());

    // R8: a closed hash shape keeps its keys, floors its values.
    let diags = run(b"h = { name: \"x\" }\nh.frob!\nh[:name].upcase.nope\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `frob!' for { name: \"x\" }");

    // C3: the kept key still answers nil for an absent key.
    let diags = run(b"h = { name: \"x\" }\nh.frob!\nh[:typo].upcase\n");
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert_eq!(diags[1].message, "undefined method `upcase' for nil");

    // C1 / C2: must-still-fire controls (plain literal, after answered call).
    let diags = run(b"a = [1]\na.first.nope\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 1");
    let diags = run(b"a = [1]\na.size\na.first.nope\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 1");

    // R6 / R7: literal-name Binding reads floor nothing (negative controls).
    for src in [
        b"a = [1]\nbinding.local_variable_get(:a)\na.first.nope\n".as_ref(),
        b"a = [1]\nbinding.local_variable_defined?(:a)\na.first.nope\n".as_ref(),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].message, "undefined method `nope' for 1");
    }

    // R11: a block parameter shadows the outer local (depth test).
    let diags = run(b"a = [1]\n[[2]].each { |a| a.frob! }\na.first.nope\n");
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `frob!' for [2]");
    assert_eq!(diags[1].message, "undefined method `nope' for 1");

    // R12 / C12: attribute writes floor the receiver local.
    assert!(run(b"a = [1]\na.zz += 1\na.first.nope\n").is_empty());
    assert!(run(b"a = [1]\na.first += 1\na.first.nope\n").is_empty());

    // C4 / C5: per-object definers floor the target local.
    assert!(run(b"v = \"v\"\nv.define_singleton_method(:vv) { 1 }\nv.vx\n").is_empty());
    assert!(run(b"a = \"a\"\ndef a.da = 1\na.db\n").is_empty());

    // C10: two typos on one literal local, only the first fires.
    let diags = run(b"s = \"anagram\"\ns.lenght\ns.lenght\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `lenght' for \"anagram\"");

    // C8: literal-name local_variable_set floors only the named local.
    let diags = run(b"a = [1]\nc = [2]\nb = binding\nb.local_variable_set(:a, [1, \"s\"])\na.first.nope\nc.first.nope\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for 2");
}

#[test]
fn phase24_floored_local_feeds_typed_call_arity_and_decisions_silently() {
    // A floored local passed to a typed call stays gradual: no ATM.
    let sig = "class Box\n  def take: (Integer x) -> Integer\nend\n";
    let diags = run_with_project_sig(
        "phase24-atm",
        sig,
        b"class Box\n  def initialize; end\n  def take(x) = x\nend\nb = Box.new\na = \"s\"\na.frob!\nb.take(a)\n",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `frob!' for \"s\"");

    // Control: the unfloored literal still trips the same typed call.
    let diags = run_with_project_sig(
        "phase24-atm-control",
        sig,
        b"class Box\n  def initialize; end\n  def take(x) = x\nend\nb = Box.new\nb.take(\"s\")\n",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, CALL_ARGUMENT_TYPE_MISMATCH);

    // A floored receiver of an answered call does not gain a wrong-arity row.
    let diags = run(b"a = [1]\na.frob!\na.first(1, 2)\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    let control = run(b"a = [1]\na.first(1, 2)\n");
    assert_eq!(control.len(), 1, "{control:?}");
    assert_eq!(control[0].rule_id, CALL_WRONG_ARITY);

    // A floored local in a decision loses the constant proof: no new
    // always-truthy row (and the control still fires).
    assert_eq!(run(b"a = \"s\"\na.frob!\nif a\n  1\nend\n").len(), 1);
    let control = run(b"a = \"s\"\nif a\n  1\nend\n");
    assert_eq!(control.len(), 1, "{control:?}");
    assert_eq!(control[0].rule_id, FLOW_ALWAYS_TRUTHY_CONDITION);
}

// --- v0.5.1 Phase 2.5 (N2): argument_floor, FrozenLocal, element floor ---
// Upstream #3660 and #4031. The retraction rows match the v0.5.1 reference
// (the pin v0.4.9 still reported them); the controls keep firing.

#[test]
fn phase25_argument_floor_frozen_local_and_element_floor() {
    // Retractions: argument hand-offs floor the literal local.
    for src in [
        b"def ho2; a = [1]; puts a; a.first.upcase; end\n".as_slice(),
        b"class K; def initialize(x); @x = x; end; end\ndef ho3; a = [1]; K.new(a); a.first.upcase; end\n",
        b"def ho4(out); a = [1]; out << a; a.first.upcase; end\n",
        b"class Base; def take(x)=x; end; class Sub<Base; def take(x); a=[1]; super(a); a.first.upcase; end; end\n",
        b"def give; a=[1]; puts(yield(a)); a.first.upcase; end\n",
        b"def kw(o); a=[1]; o.keep(k: a); a.first.upcase; end\n",
        b"def kw2(o); a=[1]; o.keep(a: a); a.first.upcase; end\n",
        b"def bp(o); s=+\"to_s\"; o.keep(&s); s.no_such; end\n",
        b"def ho2; a = [1]; puts a; a.first.succ.upcase; 1 + a.first; end\n",
        b"def ho2(o); a = [1]; o.keep(a); a.first.succ.upcase; 1 + a.first; end\n",
        b"def u(flag, o); u = flag ? [1] : 3; o.keep(u); u.no_such; end\n",
        b"def u(flag, o); u = flag ? [1] : nil; o.keep(u); u.first.upcase; end\n",
        b"s = \"abc\"; o.keep(s); s.no_such\n",
        b"def go(o); s = \"lit\"; o.keep(s); s.no_such; end\n",
        b"def go(o); s = \"lit\"; s = +\"other\"; o.keep(s); s.no_such; end\n",
        b"def go(o); s = \"lit\"; s += \"more\"; o.keep(s); s.no_such; end\n",
        b"def go(o); s = \"lit\"; [1].each { |s| s }; o.keep(s); s.no_such; end\n",
        b"def go(s); s = \"lit\"; o.keep(s); s.no_such; end\n",
        b"s = +\"str\"; o.keep(*s); s.no_such\n",
        b"def fill(xs) = xs << \"s\"\na = [1]; fill(a); a.first.upcase\n",
    ] {
        let diags = run(src);
        let meaningful: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id != CALL_UNRESOLVED_TOPLEVEL)
            .collect();
        assert!(
            meaningful.is_empty(),
            "expected retraction, got {meaningful:?} for {}",
            String::from_utf8_lossy(src)
        );
    }

    // The filed `sink` FP: a callee returning its parameter floors it.
    let sink = b"def sink(a) = a\ndef el; a = [1]; sink(a); a.first.succ.upcase; end\n";
    assert!(run(sink).is_empty(), "{:?}", run(sink));

    // Controls: proven borrows keep firing.
    for src in [
        b"a = [1]\n[0].concat(a)\na.first.upcase\n".as_slice(),
        b"a = [1]\n{ k: 0 }.key?(a)\na.first.upcase\n",
        b"a = [1]\n[[1]].include?(a)\na.first.upcase\n",
        b"def own(x) = x.size\ndef go; a = [1]; own(a); a.first.upcase; end\n",
    ] {
        let diags = run(src);
        let undefined: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .collect();
        assert_eq!(undefined.len(), 1, "{undefined:?} for {}", String::from_utf8_lossy(src));
        assert_eq!(undefined[0].message, "undefined method `upcase' for 1");
    }

    // Deep-frozen locals keep their literal; shallow-frozen containers keep
    // their shape and floor their slots.
    let diags = run(b"# frozen_string_literal: true\ndef go(o); s = \"lit\"; o.keep(s); s.no_such; end\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `no_such' for \"lit\"");
    let diags = run(b"def go(o); s = \"lit\".freeze; o.keep(s); s.no_such; end\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `no_such' for \"lit\"");
    let diags = run(b"# frozen_string_literal: true\ndef go(o); t = [\"a\", \"b\"].freeze; o.keep(t); t.no_such; end\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `no_such' for [\"a\", \"b\"]");
    let diags = run(b"t = [\"a\", \"b\"].freeze; o.keep(t); t.no_such\n");
    let diags: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .collect();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(
        diags[0].message,
        "undefined method `no_such' for [Dynamic[String], Dynamic[String]]"
    );
    let diags = run(b"h = { k: \"v\" }.freeze; o.keep(h); h[:k].no_such; h.no_such\n");
    let diags: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .collect();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `no_such' for { k: Dynamic[String] }");
    let diags = run(b"t = [[1], 2].freeze; o.keep(t); t.first.upcase; t.last.upcase\n");
    let diags: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .collect();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `upcase' for 2");

    // Other must-still-fire controls.
    let diags = run(b"c = ARGV.dup; o.keep(c); c.no_such\n");
    assert!(diags.iter().any(|d| d.rule_id == CALL_UNDEFINED_METHOD && d.message.contains("no_such")));
    let diags = run(b"def u(flag, o); u = flag ? ARGV.dup : nil; o.keep(u); u.first.upcase; end\n");
    assert!(diags.iter().any(|d| d.rule_id == CALL_POSSIBLE_NIL_RECEIVER), "{diags:?}");
    let diags = run(b"a = [1, [2]]; o.keep(*a); a.first.upcase; a.last.upcase\n");
    let diags: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .collect();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `upcase' for 1");
    let diags = run(b"h = { a: \"x\" }; o.keep(h); h[:typo].no_such; h[:a].no_such\n");
    let diags: Vec<_> = diags
        .iter()
        .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
        .collect();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `no_such' for nil");
}

// --- v0.5.1 Phase 2.6 (N2): unique-borrow floor guard (#3628) ---
// Neutral guard at the v0.4.9 pin: the port has no callee-body argument
// binding, so the unique-borrow rows are already silent; these tests keep
// them silent when a later precision slice (ADR-135 S5) lands, beside the
// must-still-fire frame controls and the Phase 2.5 boundary rows.

#[test]
fn phase26_unique_borrow_floor_guard_rows() {
    let twice = "def twice(x, y)\n  y << \"s\"\n  x.last\nend\n";
    let with_block = "def with_block(x)\n  yield\n  x.last\nend\n";
    // UB1, UB2, C3, C4, C12, C13, C14: shared-slot / unique-borrow rows are
    // silent at v0.5.1 and must stay silent.
    let shared_rows = [
        format!("{twice}def ub\n  a = [1]\n  twice(a, a).bytesize\nend\n"),
        format!("{with_block}def ub2\n  a = [1]\n  with_block(a) {{ a << \"s\" }}.bytesize\nend\n"),
        format!("{twice}a = [1]\nb = a\ntwice(a, b).bytesize\n"),
        "def kw(x:, y:)\n  y << \"s\"\n  x.last\nend\na = [1]\nkw(x: a, y: a).bytesize\n"
            .to_string(),
        format!("{twice}a = [1]\ntwice(a, b = a).bytesize\n"),
        format!("{twice}a = [1]\ntwice(*[a, a]).bytesize\n"),
        "module Poke\n  refine Array do\n    def push_then_last(x)\n      self << \"s\"\n      x.last\n    end\n  end\nend\nusing Poke\na = [1]\na.push_then_last(a).bytesize\n".to_string(),
    ];
    for src in &shared_rows {
        let diags = run(src.as_bytes());
        assert!(
            diags.is_empty(),
            "expected silent shared-slot row, got {diags:?} for {src}"
        );
    }

    // C6, C7, C7b: the non-borrowed / deep-frozen controls keep firing.
    for (src, want) in [
        (
            "def own(x) = x.size\na = [1]\nown(a)\na.first.upcase\n",
            "undefined method `upcase' for 1",
        ),
        (
            "# frozen_string_literal: true\ndef sink(x) = x.size\nt = [\"a\", \"b\"].freeze\nsink(t)\nt.first.nope\n",
            "undefined method `nope' for \"a\"",
        ),
        (
            "# frozen_string_literal: true\nt = [\"a\", \"b\"].freeze\nputs t\nt.first.nope\n",
            "undefined method `nope' for \"a\"",
        ),
    ] {
        let diags = run(src.as_bytes());
        let undefined: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id == CALL_UNDEFINED_METHOD)
            .collect();
        assert_eq!(undefined.len(), 1, "{undefined:?} for {src}");
        assert_eq!(undefined[0].message, want);
    }

    // C9 / C10b: the Phase 2.5 argument / frozen-container boundary rows
    // stay silent.
    for src in [
        "t = [\"a\", \"b\"]\nputs t\nt.first.nope\n",
        "t = [\"a\", \"b\"].freeze\nputs t\nt.first.nope\n",
    ] {
        let diags = run(src.as_bytes());
        assert!(
            diags.is_empty(),
            "expected Phase 2.5 boundary row silent, got {diags:?} for {src}"
        );
    }
    // C1/C2/C5/C11 (the reference's live precision rows) are a pre-existing
    // callee-side coverage gap of the port and are deliberately not asserted
    // here: they fire on both pins, and this slice does not close them.
}

/// rigor-rs#1400 finding 1: a union return whose member class failed to build
/// still keeps `.class` dispatchless (silent on `.class.to_s.nope` /
/// `.class.nil?.nope`), while a failed MODULE member keeps `nil?` through the
/// Object fallback and declines `to_s`. The measured reference tuples are
/// encoded with must-still-fire clean controls.
#[test]
fn failed_class_union_dot_class_and_failed_module_to_s_1400() {
    let call = |label: &str, rbs: &str, src: &[u8]| -> Vec<Diagnostic> {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let a = "class Repo\n  include NoSuchMod\nend\nclass Q\n  def find: () -> (Repo | Integer)\nend\n";
    for (i, src) in [
        &b"Q.new.find.class.to_s.nope\n"[..],
        b"Q.new.find.class.nil?.nope\n",
        b"x = Q.new.find; x.class.to_s.constantize\n",
        b"Q.new.find.class.name.nope\n",
        b"Q.new.find.class.inspect.nope\n",
        b"Q.new.find.inspect.nope\n",
        b"Q.new.find.nil?.nope\n",
    ]
    .iter()
    .enumerate()
    {
        let diags = call(&format!("1400-f1-a-{i}"), a, src);
        assert!(diags.is_empty(), "A row {i}: got {diags:?}");
    }

    let b = "module Repo\n  include NoSuchMod\nend\nclass Q\n  def find: () -> (Repo | Integer)\nend\n";
    let diags = call("1400-f1-b-to-s", b, b"Q.new.find.to_s.nope\n");
    assert!(diags.is_empty(), "B to_s: got {diags:?}");
    let diags = call("1400-f1-b-nilq", b, b"Q.new.find.nil?.nope\n");
    assert_eq!(diags.len(), 1, "B nil?: got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(line_col(b"Q.new.find.nil?.nope\n", diags[0].start_offset), (1, 17));
    assert_eq!(diags[0].message, "undefined method `nope' for false");
    let diags = call("1400-f1-b-class-to-s", b, b"Q.new.find.class.to_s.nope\n");
    assert_eq!(diags.len(), 1, "B class.to_s: got {diags:?}");
    assert_eq!(line_col(b"Q.new.find.class.to_s.nope\n", diags[0].start_offset), (1, 23));
    assert_eq!(diags[0].message, "undefined method `nope' for String");

    // Clean controls keep firing.
    let clean = "class Repo\nend\nclass Q\n  def find: () -> (Repo | Integer)\nend\n";
    let diags = call("1400-f1-clean-to-s", clean, b"Q.new.find.class.to_s.nope\n");
    assert_eq!(diags.len(), 1, "clean class.to_s: got {diags:?}");
    assert_eq!(line_col(b"Q.new.find.class.to_s.nope\n", diags[0].start_offset), (1, 23));
    assert_eq!(diags[0].message, "undefined method `nope' for String");
    let diags = call("1400-f1-clean-nilq", clean, b"Q.new.find.class.nil?.nope\n");
    assert_eq!(diags.len(), 1, "clean class.nil?: got {diags:?}");
    assert_eq!(diags[0].message, "undefined method `nope' for false");
}

/// rigor-rs#1400 finding 2: `self.class.name` / `.to_s` decline where the
/// enclosing definition is not the one that answers (undeclared classes and
/// modules, module objects, leaf twins), and restore the reference's
/// possible-nil row on the ternary.
#[test]
fn self_class_name_undeclared_module_object_and_leaf_twin_1400() {
    let call = |label: &str, rbs: &str, src: &[u8]| -> Vec<Diagnostic> {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let name = b"class Ku; def q; self.class.name.nope; end; end\n";
    let to_s = b"class Ku; def q; y = self.class.to_s ? 1 : nil; y.succ; end; end\n";
    for (label, rbs) in [
        ("class-extend", "class Class\n  extend NoSuchMod\nend\n"),
        ("module-extend", "class Module\n  extend NoSuchMod\nend\n"),
    ] {
        let diags = call(&format!("1400-f2-ku-{label}-name"), rbs, name);
        assert!(diags.is_empty(), "{label} name: got {diags:?}");
        let diags = call(&format!("1400-f2-ku-{label}-tos"), rbs, to_s);
        assert_eq!(diags.len(), 1, "{label} to_s: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
        assert_eq!(line_col(to_s, diags[0].start_offset), (1, 51));
        assert_eq!(
            diags[0].message,
            "possible nil receiver: `succ' is undefined on NilClass"
        );
    }
    // Clean undeclared class keeps firing `.name`.
    let clean = "class Ku; def q; self.class.name.nope; end; end\n";
    let diags = call("1400-f2-ku-clean", "", clean.as_bytes());
    assert_eq!(diags.len(), 1, "clean undeclared: got {diags:?}");
    assert_eq!(line_col(clean.as_bytes(), diags[0].start_offset), (1, 34));
    assert_eq!(diags[0].message, "undefined method `nope' for String");

    // Module objects (`def self.` and module body) and module instance methods.
    let mo_inst = "module Mo\n  include NoSuchMod\n  def q: () -> void\nend\n";
    let diags = call(
        "1400-f2-mo-self",
        mo_inst,
        b"module Mo; def self.q; self.class.name.nope; end; end\n",
    );
    assert!(diags.is_empty(), "module def self: got {diags:?}");
    let me_ext = "module Me\n  extend NoSuchMod\nend\n";
    for (label, src) in [
        ("self-q", &b"module Me; def self.q; self.class.name.nope; end; end\n"[..]),
        ("body", b"module Me; self.class.name.nope; end\n"),
    ] {
        let diags = call(&format!("1400-f2-me-{label}"), me_ext, src);
        assert!(diags.is_empty(), "Me {label}: got {diags:?}");
    }
    let me_tos = b"module Me; def self.q; y = self.class.to_s ? 1 : nil; y.succ; end; end\n";
    let diags = call("1400-f2-me-tos", me_ext, me_tos);
    assert_eq!(diags.len(), 1, "Me to_s: got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(line_col(me_tos, diags[0].start_offset), (1, 57));

    // Module instance method with failed Class: silent; clean control fires.
    let class_inst = "class Class\n  include NoSuchMod\nend\nmodule Mo\n  def q: () -> void\nend\n";
    let diags = call(
        "1400-f2-mo-class-inst",
        class_inst,
        b"module Mo; def q; self.class.name.nope; end; end\n",
    );
    assert!(diags.is_empty(), "module instance failed Class: got {diags:?}");
    let clean_mod = "module Mo\n  def q: () -> void\nend\n";
    let diags = call(
        "1400-f2-mo-clean",
        clean_mod,
        b"module Mo; def q; self.class.name.nope; end; end\n",
    );
    assert_eq!(diags.len(), 1, "clean module instance: got {diags:?}");
    assert_eq!(line_col(b"module Mo; def q; self.class.name.nope; end; end\n", diags[0].start_offset), (1, 35));

    // Leaf twin: a nested Out::Ke module must not make the top-level class Ke
    // look like a module, and an undeclared Ke must use the Class fallback.
    let ke_leaf = "class Ke\n  extend NoSuchMod\nend\nmodule Out\n  module Ke\n  end\nend\n";
    let diags = call(
        "1400-f2-ke-name",
        ke_leaf,
        b"class Ke; def q; self.class.name.nope; end; end\n",
    );
    assert!(diags.is_empty(), "leaf twin name: got {diags:?}");
    let ke_tos = b"class Ke; def q; y = self.class.to_s ? 1 : nil; y.succ; end; end\n";
    let diags = call("1400-f2-ke-tos", ke_leaf, ke_tos);
    assert_eq!(diags.len(), 1, "leaf twin to_s: got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(line_col(ke_tos, diags[0].start_offset), (1, 51));

    let leaf_only = "class Class\n  extend NoSuchMod\nend\nmodule Out\n  module Ke\n  end\nend\n";
    let diags = call(
        "1400-f2-ke-only-name",
        leaf_only,
        b"class Ke; def q; self.class.name.nope; end; end\n",
    );
    assert!(diags.is_empty(), "leaf-only name: got {diags:?}");
    let diags = call("1400-f2-ke-only-tos", leaf_only, ke_tos);
    assert_eq!(diags.len(), 1, "leaf-only to_s: got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
}

/// rigor-rs#1400 findings 3 and 4: literal `Regexp.new` (and the sibling
/// Set/Pathname/Date constant lifts) fold to truthy constants, restoring the
/// always-truthy row and the chained reader rows; invalid patterns/options
/// stay `Nominal[Regexp]` and witness.
#[test]
fn regexp_constructor_constant_and_truthiness_1400() {
    let atc = |col: usize| {
        (
            FLOW_ALWAYS_TRUTHY_CONDITION,
            1usize,
            col,
            Severity::Warning,
            "condition is always truthy (the surrounding flow proves it folds to a constant)"
                .to_string(),
        )
    };
    let um = |col: usize, msg: &str| {
        (
            CALL_UNDEFINED_METHOD,
            1usize,
            col,
            Severity::Error,
            format!("undefined method `zork' for {msg}"),
        )
    };
    let rows = |src: &[u8]| -> Vec<(&'static str, usize, usize, Severity, String)> {
        run(src)
            .into_iter()
            .map(|d| {
                let (line, col) = line_col(src, d.start_offset);
                (d.rule_id, line, col, d.severity, d.message)
            })
            .collect()
    };

    for (src, expected) in [
        (
            &b"y = Regexp.new(\"a\") ? 1 : nil; y.succ\n"[..],
            vec![atc(5)],
        ),
        (
            b"y = Regexp.new(\"a\").nil? ? nil : 1; y.succ\n",
            vec![],
        ),
        (
            b"def f(p); rx = p.is_a?(String) ? Regexp.new(p) : Regexp.new(\"a\"); y = rx ? 1 : nil; y.succ; end\n",
            vec![],
        ),
        (
            b"rx = Regexp.new(\"a\"); y = rx ? 1 : nil; y.succ\n",
            vec![atc(27)],
        ),
        (
            b"RX = Regexp.new(\"a\"); y = RX ? 1 : nil; y.succ\n",
            vec![atc(27)],
        ),
        (
            b"y = ::Regexp.new(\"a\") ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (
            b"y = Regexp.new(\"a\", 2) ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (
            b"y = Regexp.new(\"a\").source ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (
            b"y = Regexp.new(\"a\").to_s ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (b"y = Set.new ? 1 : nil; y.succ\n", vec![atc(5)]),
        (b"y = Set.new([1]) ? 1 : nil; y.succ\n", vec![atc(5)]),
        (
            b"y = Pathname.new(\"a\") ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (
            b"y = Date.new(2020, 1, 1) ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (
            b"y = DateTime.new(2020, 1, 1) ? 1 : nil; y.succ\n",
            vec![atc(5)],
        ),
        (
            b"Regexp.new(\"a\").source.zork\n",
            vec![um(24, "\"a\"")],
        ),
        (
            b"Regexp.new(\"a\").to_s.zork\n",
            vec![um(22, "\"(?-mix:a)\"")],
        ),
        (
            b"Regexp.new(\"a\").nil?.zork\n",
            vec![um(22, "false")],
        ),
        (
            b"Regexp.new(\"a\").options.zork\n",
            vec![um(25, "0")],
        ),
        (
            b"Regexp.new(\"a\").names.zork\n",
            vec![um(23, "[]")],
        ),
        (
            b"Regexp.new(\"a\").inspect.zork\n",
            vec![um(25, "\"/a/\"")],
        ),
        (
            b"Regexp.new(\"a\").hash.zork\n",
            vec![um(22, "Integer")],
        ),
        (
            b"Regexp.new(\"a\").class.name.zork\n",
            vec![um(28, "String")],
        ),
        (
            b"Regexp.new(\"a\").tap { |r| r }.zork\n",
            vec![um(31, "Regexp")],
        ),
        (
            b"Regexp.new(\"a\").then { |r| r.zork }\n",
            vec![um(30, "Regexp")],
        ),
        (
            b"Regexp.new(\"(\").zork\n",
            vec![um(17, "Regexp")],
        ),
        (
            b"Regexp.new(\"a\", \"zz\").zork\n",
            vec![um(23, "Regexp")],
        ),
        (b"Regexp.new(\"a\").class.zork\n", vec![]),
        (b"Regexp.new(\"a\").zork\n", vec![]),
        (
            b"Regexp.new(\"(?<x>a)\").names.zork\n",
            vec![um(29, "[\"x\"]")],
        ),
        (
            b"Regexp.new(\"a\", 2).to_s.zork\n",
            vec![um(25, "\"(?x-mi:a)\"")],
        ),
        (
            b"Regexp.new(\"a\", 2).inspect.zork\n",
            vec![um(28, "\"/a/x\"")],
        ),
    ] {
        assert_eq!(
            rows(src),
            expected,
            "row: {}",
            String::from_utf8_lossy(src)
        );
    }
}

/// rigor-rs#1400 finding 5: a nested same-leaf twin of a core class that
/// fails to build must not poison the top-level class's short entry; the
/// top-level singleton typo still witnesses.
#[test]
fn nested_core_class_twin_build_failure_1400() {
    let call = |label: &str, rbs: &str, src: &[u8]| -> Vec<Diagnostic> {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    for (label, rbs, src, col, class) in [
        (
            "object-include",
            "module Foo\n  class Object\n    include Missing\n  end\nend\n",
            &b"Kernel.zork\n"[..],
            8usize,
            "Kernel",
        ),
        (
            "kernel-extend",
            "module Foo\n  class Kernel\n    extend Missing\n  end\nend\n",
            b"Kernel.zork\n",
            8,
            "Kernel",
        ),
        (
            "integer-extend",
            "module Foo\n  class Integer\n    extend Missing\n  end\nend\n",
            b"Integer.zork\n",
            9,
            "Integer",
        ),
        (
            "string-extend",
            "module Foo\n  class String\n    extend Missing\n  end\nend\n",
            b"String.zork\n",
            8,
            "String",
        ),
    ] {
        let diags = call(&format!("1400-f5-{label}"), rbs, src);
        assert_eq!(diags.len(), 1, "{label}: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(line_col(src, diags[0].start_offset), (1, col));
        assert_eq!(
            diags[0].message,
            format!("undefined method `zork' for singleton({class})")
        );
    }
    // Must-still-fire clean controls.
    for (src, col, class) in [
        (&b"Kernel.zork\n"[..], 8usize, "Kernel"),
        (b"Integer.zork\n", 9, "Integer"),
        (b"String.zork\n", 8, "String"),
        (b"Object.zork\n", 8, "Object"),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 1, "clean control: got {diags:?}");
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(line_col(src, diags[0].start_offset), (1, col));
        assert_eq!(
            diags[0].message,
            format!("undefined method `zork' for singleton({class})")
        );
    }
}

/// rigor-rs#1400 comment finding (from #1401/#1394): a project-sig class whose
/// superclass is unresolved fails its instance definition too, so `nil?` on a
/// method returning it stays untyped (silent `.zork`, restored PNR).
#[test]
fn failed_superclass_return_nil_question_1400() {
    let call = |label: &str, rbs: &str, src: &[u8]| -> Vec<Diagnostic> {
        let mut diags = run_with_project_sig(label, rbs, src);
        diags.retain(|d| d.rule_id != "rbs.coverage.definition-build-failed");
        diags
    };
    let failed = "class X < Nope\nend\nclass W\n  def self.one: () -> X\n  def one: () -> X\nend\n";
    for (i, src) in [
        &b"class W; def q; self.one.nil?.zork; end; end\n"[..],
        b"class W; def q; one.nil?.zork; end; end\n",
        b"class W; def self.q; self.one.nil?.zork; end; end\n",
    ]
    .iter()
    .enumerate()
    {
        let diags = call(&format!("1400-comment-{i}"), failed, src);
        assert!(diags.is_empty(), "row {i}: got {diags:?}");
    }
    let pnr = b"class W; def q; c = 1 if self.one.nil?; c.succ; end; end\n";
    let diags = call("1400-comment-pnr", failed, pnr);
    assert_eq!(diags.len(), 1, "PNR row: got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_POSSIBLE_NIL_RECEIVER);
    assert_eq!(line_col(pnr, diags[0].start_offset), (1, 43));

    // Clean control: X builds, `nil?` folds false, `.zork` fires.
    let clean = "class X\nend\nclass W\n  def self.one: () -> X\n  def one: () -> X\nend\n";
    let src = b"class W; def q; self.one.nil?.zork; end; end\n";
    let diags = call("1400-comment-clean", clean, src);
    assert_eq!(diags.len(), 1, "clean control: got {diags:?}");
    assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
    assert_eq!(diags[0].message, "undefined method `zork' for false");
}

/// rigor-rs#1400 round-1 review counterexamples: invalid-Ruby `Date.new`
/// String/arity shapes decline to `Nominal[Date]` (no invented always-truthy
/// row; the port's pre-existing argument-type-mismatch/wrong-arity gap is
/// disclosed), and `ruby_regexp_valid` rejects `{m,n}` with m > n and the
/// `\k`/`\g` backreference family so those patterns fall back to
/// `Nominal[Regexp]` and witness like the reference.
#[test]
fn date_and_regexp_validator_counterexamples_1400() {
    let rows = |src: &[u8]| -> Vec<(&'static str, usize, usize, Severity, String)> {
        run(src)
            .into_iter()
            .map(|d| {
                let (line, col) = line_col(src, d.start_offset);
                (d.rule_id, line, col, d.severity, d.message)
            })
            .collect()
    };
    // Invalid-Ruby Date shapes: no ATC on the condition, and the `.zork`
    // rows still witness the Nominal Date.
    for src in [
        &b"y = Date.new(\"2020-01-01\") ? 1 : nil; y.succ\n"[..],
        b"y = Date.new(2020, \"1\", 1) ? 1 : nil; y.succ\n",
        b"y = Date.new(2020, 1, 1, 1, 1) ? 1 : nil; y.succ\n",
    ] {
        let diags = rows(src);
        assert!(
            diags
                .iter()
                .all(|(rule, ..)| *rule != FLOW_ALWAYS_TRUTHY_CONDITION
                    && *rule != CALL_POSSIBLE_NIL_RECEIVER),
            "no invented condition diagnostic for {}: got {diags:?}",
            String::from_utf8_lossy(src)
        );
    }
    let date_zork = b"Date.new(\"2020-01-01\").zork\n";
    assert_eq!(
        rows(date_zork),
        vec![(
            CALL_UNDEFINED_METHOD,
            1,
            24,
            Severity::Error,
            "undefined method `zork' for Date".to_string()
        )]
    );
    let date_month_zork = b"Date.new(2020, \"1\", 1).zork\n";
    assert_eq!(
        rows(date_month_zork),
        vec![(
            CALL_UNDEFINED_METHOD,
            1,
            24,
            Severity::Error,
            "undefined method `zork' for Date".to_string()
        )]
    );

    // Invalid regexp patterns: silent in condition, Nominal[Regexp] readers
    // witness (and valid quantifier controls still fold).
    for src in [
        &b"y = Regexp.new(\"a{2,1}\") ? 1 : nil; y.succ\n"[..],
        b"y = Regexp.new(\"(?<x>a)\\\\k<y>\") ? 1 : nil; y.succ\n",
        b"y = Regexp.new(\"(?<x>a)\\\\g<y>\") ? 1 : nil; y.succ\n",
    ] {
        assert!(
            rows(src).is_empty(),
            "expected silent condition for {}",
            String::from_utf8_lossy(src)
        );
    }
    for (src, col, msg) in [
        (
            &b"Regexp.new(\"a{2,1}\").zork\n"[..],
            22usize,
            "undefined method `zork' for Regexp",
        ),
        (
            b"Regexp.new(\"a{2,1}\").source.zork\n",
            29,
            "undefined method `zork' for String",
        ),
        (
            b"Regexp.new(\"(?<x>a)\\\\k<y>\").source.zork\n",
            36,
            "undefined method `zork' for String",
        ),
    ] {
        assert_eq!(
            rows(src),
            vec![(
                CALL_UNDEFINED_METHOD,
                1,
                col,
                Severity::Error,
                msg.to_string()
            )],
            "row: {}",
            String::from_utf8_lossy(src)
        );
    }
    for (src, msg) in [
        (
            &b"Regexp.new(\"a{2}\").source.zork\n"[..],
            "undefined method `zork' for \"a{2}\"",
        ),
        (
            b"Regexp.new(\"a{2,}\").source.zork\n",
            "undefined method `zork' for \"a{2,}\"",
        ),
    ] {
        assert_eq!(rows(src)[0].4, msg, "valid quantifier control");
    }

    // An Integer option outside C int range raises in Ruby and declines.
    assert!(rows(b"y = Regexp.new(\"a\", 2147483648) ? 1 : nil; y.succ\n").is_empty());
    assert_eq!(
        rows(b"Regexp.new(\"a\", 2147483648).options.zork\n"),
        vec![(
            CALL_UNDEFINED_METHOD,
            1,
            37,
            Severity::Error,
            "undefined method `zork' for Integer".to_string()
        )]
    );

    // A block-bearing Set.new keeps the plain Nominal[Set] mint.
    assert!(rows(b"y = Set.new([1,2]) { |o| o.to_s } ? 1 : nil; y.succ\n").is_empty());
    assert_eq!(
        rows(b"Set.new([1,2]) { |o| o.to_s }.zork\n"),
        vec![(
            CALL_UNDEFINED_METHOD,
            1,
            31,
            Severity::Error,
            "undefined method `zork' for Set".to_string()
        )]
    );
}


/// rigor-rs#1402: an interface alias in a class build resolves against the
/// class's inherited surface (so `_Named`'s `alias describe inspect` builds
/// and `User#i` still answers String), while an alias through an included
/// interface fails the class build (so the reference is silent on `C#i`).
#[test]
fn interface_alias_in_class_build_parity() {
    let named_rbs = "interface _Named\n  def label: () -> String\n  alias describe inspect\nend\nclass User\n  include _Named\n  def i: () -> String\nend\n";
    let named_src = b"User.new.i.zork\nUser.new.i(1)\n";
    let line_col = |off: usize| {
        let before = &named_src[..off];
        let line = before.iter().filter(|&&b| b == b'\n').count() + 1;
        let col = before
            .iter()
            .rev()
            .take_while(|&&b| b != b'\n')
            .count()
            + 1;
        (line, col)
    };
    let named: Vec<_> = run_with_project_sig("issue1402-named", named_rbs, named_src)
        .into_iter()
        .map(|d| {
            (
                d.rule_id,
                line_col(d.start_offset),
                d.severity,
                d.message,
            )
        })
        .collect();
    assert_eq!(
        named,
        vec![
            (
                CALL_UNDEFINED_METHOD,
                (1, 12),
                Severity::Error,
                "undefined method `zork' for String".to_string()
            ),
            (
                CALL_WRONG_ARITY,
                (2, 10),
                Severity::Error,
                "wrong number of arguments to `i' on User (given 1, expected 0)".to_string()
            ),
        ]
    );

    let included_rbs = "interface _J\n  def m0: () -> String\nend\ninterface _I\n  include _J\n  alias m3 m0\nend\nclass C\n  include _I\n  def i: () -> String\nend\n";
    let included = run_with_project_sig(
        "issue1402-included",
        included_rbs,
        b"C.new.i.zork\nC.new.i(1)\n",
    );
    assert!(
        included.is_empty(),
        "the failed C build must be silent, got {included:?}"
    );

    let control_rbs = "interface _J\n  def m0: () -> String\nend\ninterface _I\n  include _J\n  alias m3 m0\nend\nmodule MS : _I\n  def i: () -> String\nend\nclass CM\n  include MS\nend\n";
    let control = run_with_project_sig(
        "issue1402-selftype-control",
        control_rbs,
        b"CM.new.i.zork\n",
    );
    assert_eq!(
        control.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
        [CALL_UNDEFINED_METHOD],
        "module self-type control must build, got {control:?}"
    );
}

/// Issue #1449 — an exhaustive `case` whose arms all floor the same local
/// keeps the reference's class-level read, as an `if` with both arms
/// floored does. Every row below was measured on the v0.4.9 pin: a
/// non-empty diagnostic list is exit 1, an empty one exit 0.
#[test]
fn issue1449_case_all_arms_floor_keeps_class() {
    let rows: &[Issue1413Row] = &[
        // Both `when` and `else` floor `o` -> class-level `Array[...]` kept.
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        // Three arms all floor -> kept.
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  when 2 then yield o\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (8, 5))],
        ),
        // Multiple values in one `when` still one arm -> kept.
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1, 2 then yield o\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        // Subjectless `case` joins the same way -> kept.
        (
            b"def m(c)\n  o = [1, 2]\n  case\n  when c then yield o\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        // `case/in` with both arms floored -> kept.
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  in Integer then yield o\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        // Nested exhaustive `case` floors its arm on every path -> kept.
        (
            b"def m(c, d)\n  o = [1, 2]\n  case c\n  when 1\n    case d\n    when 1 then yield o\n    else yield o\n    end\n  else\n    yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (12, 5))],
        ),
        // A floor in a `when` condition runs before the body -> kept.
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when (yield o) then 1\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        // Pre-existing `if` both-arms-floor control -> kept.
        (
            b"def m(c)\n  o = [1, 2]\n  if c\n    yield o\n  else\n    yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (8, 5))],
        ),
        // No `else`: implicit nil arm does not floor -> conditional (silent).
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Only one arm floors -> conditional (silent).
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else 1\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Explicit empty `else` does not floor -> conditional (silent).
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Empty `when` arm does not floor -> conditional (silent).
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1\n  else yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        // A sibling arm whose floor is itself conditional does not floor
        // every path -> conditional (silent).
        (
            b"def m(c, d)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else\n    if d\n      yield o\n    end\n  end\n  o.zork\nend\n",
            &[],
        ),
        // A rebind after the floor in the sibling arm replaces it ->
        // conditional (silent).
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else\n    yield o\n    o = [3, 4]\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Pre-existing `if` one-arm control -> conditional (silent).
        (
            b"def m(c)\n  o = [1, 2]\n  if c\n    yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Round-1 review: a closure floor in one arm is not the yield
        // arm's floor state -> conditional (silent).
        (
            b"def m(c, x)\n  o = [1, 2]\n  case c\n  when 1 then -> { o.send(x) }\n  else yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then -> { o << 3 }\n  else yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        (
            b"def m(c, x)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else -> { o.send(x) }\n  end\n  o.zork\nend\n",
            &[],
        ),
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then yield o\n  else -> { o << 3 }\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Round-1 review: an opaque-callee argument floor is the top floor
        // state, not the yield arm's -> conditional (silent).
        (
            b"def m(c, pr)\n  o = [1, 2]\n  case c\n  when 1 then pr.call(o)\n  else yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        (
            b"def m(c, obj)\n  o = [1, 2]\n  case c\n  when 1 then obj.method(:poke).call(o)\n  else yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        (
            b"def m(c, x)\n  o = [1, 2]\n  case c\n  in Integer then -> { o.send(x) }\n  else yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        (
            b"def m(c, d, x)\n  o = [1, 2]\n  case c\n  when 1\n    case d\n    when 1 then -> { o.send(x) }\n    else yield o\n    end\n  else\n    yield o\n  end\n  o.zork\nend\n",
            &[],
        ),
        // Controls: same floor state in both arms still keeps the class.
        (
            b"def m(c, x)\n  o = [1, 2]\n  case c\n  when 1 then -> { o.send(x) }\n  else -> { o.send(x) }\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        (
            b"def m(c)\n  o = [1, 2]\n  case c\n  when 1 then -> { o << 3 }\n  else -> { o << 3 }\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        (
            b"def m(c, pr)\n  o = [1, 2]\n  case c\n  when 1 then pr.call(o)\n  else pr.call(o)\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        (
            b"def m(c, obj)\n  o = [1, 2]\n  case c\n  when 1 then obj.method(:poke).call(o)\n  else obj.method(:poke).call(o)\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
        (
            b"def m(c, x)\n  o = [1, 2]\n  case c\n  when 1 then o.send(x)\n  else yield o\n  end\n  o.zork\nend\n",
            &[(CALL_UNDEFINED_METHOD, (7, 5))],
        ),
    ];
    for (src, expected) in rows {
        let got: Vec<Issue1413Diag> = run(src)
            .into_iter()
            .map(|d| (d.rule_id, line_col(src, d.start_offset)))
            .collect();
        assert_eq!(&got, expected, "source: {}", String::from_utf8_lossy(src));
    }
}


/// Issue #1455 — the #3446 exhaustive-case decline's non-local and
/// dynamic-subject rows, measured against the `v0.4.9` oracle. Every row
/// below is a full `(rule, line, col, severity, message)` tuple plus exit
/// code (1 when an error diagnostic is emitted, 0 otherwise). Controls are
/// the exhaustive class / integer / range / Symbol / ivar / global / constant
/// cases, `else` present, multiple `when` values, `case`/`in`, and the
/// reference-silent `Array#sample` / `bool` subject declines.
type Issue1455Diag = (String, (usize, usize), Severity, String);
type Issue1455Row = (&'static [u8], Vec<Issue1455Diag>);

const PNR_1455: &str = "possible nil receiver: `upcase' is undefined on NilClass";

fn issue1455_diags(src: &[u8], diags: &[Diagnostic]) -> Vec<Issue1455Diag> {
    diags
        .iter()
        .map(|d| {
            let (line, col) = line_col(src, d.start_offset);
            (
                d.rule_id.to_string(),
                (line, col),
                d.severity,
                d.message.clone(),
            )
        })
        .collect()
}

fn issue1455_exit(diags: &[Diagnostic]) -> i32 {
    if diags.iter().any(|d| d.severity == Severity::Error) {
        1
    } else {
        0
    }
}

#[test]
fn issue1455_exhaustive_case_residuals_match_the_oracle() {
    let pnr = |line, col| {
        vec![(
            CALL_POSSIBLE_NIL_RECEIVER.to_string(),
            (line, col),
            Severity::Error,
            PNR_1455.to_string(),
        )]
    };
    let rows: Vec<Issue1455Row> = vec![
        // Confirmed row 1: a local the port reads Dynamic under class conditions.
        (
            b"def m(o)\n  x = o.kind\n  r = case x when Integer then \"i\" when String then \"s\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // Confirmed row 2: a def-local union with a clause missing.
        (
            b"def m(s)\n  x = s ? 1 : 2\n  case x when 1 then z = \"i\" end\n  z.upcase\nend\n",
            pnr(4, 5),
        ),
        // Dynamic local under Integer conditions.
        (
            b"def m(o)\n  x = o.kind\n  r = case x when 1 then \"i\" when 2 then \"s\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // Dynamic local under Symbol conditions.
        (
            b"def m(o)\n  x = o.kind\n  r = case x when :a then \"i\" when :b then \"s\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // Ivar subject under Symbol conditions (untyped ctor write).
        (
            b"class C\n  def initialize(k)\n    @k = k\n  end\n  def m\n    r = case @k when :a then \"i\" when :b then \"s\" end\n    r.upcase\n  end\nend\n",
            pnr(7, 7),
        ),
        // Ivar union left uncovered.
        (
            b"class C\n  def initialize(s)\n    @k = s ? 1 : \"a\"\n  end\n  def m\n    r = case @k when Integer then \"i\" end\n    r.upcase\n  end\nend\n",
            pnr(7, 7),
        ),
        // An unwritten ivar has no slot on the reference: the nil arm stays.
        (
            b"class C\n  def m\n    r = case @k when Integer then \"i\" when String then \"s\" end\n    r.upcase\n  end\nend\n",
            pnr(4, 7),
        ),
        // Class and String conditions mixed.
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer then \"i\" when \"s\" then \"x\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // Frozen/String mix (a non-class condition).
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer then \"i\" when \"s\".freeze then \"x\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // A constant that is not a class as a condition.
        (
            b"C = 1\ndef m(o)\n  x = o.kind\n  r = case x when C then \"i\" end\n  r.upcase\nend\n",
            pnr(5, 5),
        ),
        // An empty else is a present nil arm.
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer then \"i\" when String then \"s\" else end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        (
            b"def m(s)\n  x = s ? 1 : 2\n  r = case x when 1 then \"i\" when 2 then \"s\" else end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // A Symbol union with a missing clause.
        (
            b"def m(s)\n  x = s ? :a : :c\n  r = case x when :a then \"i\" when :b then \"s\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // A global union with a missing clause.
        (
            b"$g = rand(1..3)\ndef m\n  r = case $g when 1 then \"i\" when 2 then \"s\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // Regexp / String-range conditions never exhaust and keep the nil arm.
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer then \"i\" when /x/ then \"s\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        (
            b"def m(s)\n  x = s ? \"a\" : \"b\"\n  r = case x when \"a\"..\"m\" then \"low\" end\n  r.upcase\nend\n",
            pnr(4, 5),
        ),
        // A call subject and an untyped parameter are never exhausted.
        (
            b"def m(o)\n  r = case o.kind when Integer then \"i\" when String then \"s\" end\n  r.upcase\nend\n",
            pnr(3, 5),
        ),
        (
            b"def m(x)\n  r = case x when Integer then \"i\" when String then \"s\" end\n  r.upcase\nend\n",
            pnr(3, 5),
        ),
    ];
    for (src, expected) in &rows {
        let diags = run(src);
        let got = issue1455_diags(src, &diags);
        let expected_exit = if expected.is_empty() { 0 } else { 1 };
        assert_eq!(
            issue1455_exit(&diags),
            expected_exit,
            "exit: {}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(&got, expected, "source: {}", String::from_utf8_lossy(src));
    }

    let controls: Vec<Issue1455Row> = vec![
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer then \"i\" when String then \"s\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? 1 : 2\n  r = case x when 1 then \"i\" when 2 then \"s\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? 1 : 2\n  r = case x when 1..1 then \"i\" when 2 then \"s\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? :a : :b\n  r = case x when :a then \"i\" when :b then \"s\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"class C\n  def initialize(s)\n    @k = s ? 1 : \"a\"\n  end\n  def m\n    r = case @k when Integer then \"i\" when String then \"s\" end\n    r.upcase\n  end\nend\n",
            vec![],
        ),
        (
            b"$g = rand(1..2)\ndef m\n  r = case $g when 1 then \"i\" when 2 then \"s\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"C = rand(1..2)\ndef m\n  r = case C when 1 then \"i\" when 2 then \"s\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer then \"i\" else \"o\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x when Integer, String then \"i\" end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? 1 : \"a\"\n  r = case x\n  in Integer then \"i\"\n  in String then \"s\"\n  end\n  r.upcase\nend\n",
            vec![],
        ),
        (
            b"def m(s)\n  x = s ? 1 : 2\n  case x when 1 then z = \"i\" when 2 then z = \"s\" end\n  z.upcase\nend\n",
            vec![],
        ),
        // Reference-silent subjects the port declines (kept silent, no FP).
        (
            b"t1 = [1, \"a\"].sample\nr = case t1 when Integer then \"i\" when String then \"s\" end\nr.upcase\n",
            vec![],
        ),
        (
            b"t2 = ARGV.empty?\nr = case t2 when true then \"a\" when false then \"b\" end\nr.upcase\n",
            vec![],
        ),
        // The CI-subset regressions (#1455 follow-up): a seeded class ivar
        // must not fold a method-body predicate. `@flag ||= 1` leaves the
        // reference's seed `false | 1`, and a read-before-write ivar gets the
        // census's `nil` member; both conditions stay non-constant.
        (
            b"class C\n  def initialize\n    @flag = false\n  end\n  def m\n    if @flag\n      1\n    end\n  end\n  def set\n    @flag ||= 1\n  end\nend\n",
            vec![],
        ),
        (
            b"class C\n  def m\n    return if @warned\n    @warned = true\n  end\nend\n",
            vec![],
        ),
    ];
    for (src, expected) in &controls {
        let diags = run(src);
        let got = issue1455_diags(src, &diags);
        assert_eq!(
            issue1455_exit(&diags),
            0,
            "control exit: {}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(&got, expected, "control: {}", String::from_utf8_lossy(src));
    }
}

// -- issue #1468: optimistic-origin certainty gate ---------------------
//
// The reporting reader declines `flow.always-truthy-condition` on any
// optimistic doubt (`:any_doubt`). The rows below were probed fresh-dir against
// the v0.4.9 and v0.5.1 references with `Array(1).first` as the carrier: both
// references are silent on the direct rows, and v0.5.1 retracts the control-
// flow forms v0.4.9 still warns on. The proven-value controls must still fire.

#[test]
fn always_truthy_optimistic_direct_carrier_is_silent() {
    let rows: &[&[u8]] = &[
        b"def m\n  v = Array(1).first\n  return :miss unless v\n  :hit\nend\n",
        b"def m\n  v = Array(1).first\n  if v\n    :hit\n  end\nend\n",
        b"def m\n  v = Array(1).first\n  return :miss if !v.nil?\n  :hit\nend\n",
        b"def m\n  xs = Array(1)\n  v = xs[0]\n  return :miss if !v.nil?\n  :hit\nend\n",
    ];
    for src in rows {
        assert!(
            always_truthy(src).is_empty(),
            "optimistic carrier must be silent: {}",
            String::from_utf8_lossy(src)
        );
    }
}

#[test]
fn always_truthy_optimistic_control_flow_forms_are_retracted() {
    let rows: &[&[u8]] = &[
        b"def m(k)\n  v = begin; Array(1).first; end\n  return :miss unless v\n  :hit\nend\n",
        b"def m(k)\n  v = [Array(1).first, 2][0]\n  return :miss unless v\n  :hit\nend\n",
        b"def m(k)\n  h = { v: Array(1).first }\n  v = h[:v]\n  return :miss unless v\n  :hit\nend\n",
        b"def m(k)\n  v = Array(1).first.itself\n  return :miss unless v\n  :hit\nend\n",
    ];
    for src in rows {
        assert!(
            always_truthy(src).is_empty(),
            "v0.5.1 retracted form must be silent: {}",
            String::from_utf8_lossy(src)
        );
    }
}

#[test]
fn always_truthy_proven_controls_still_fire() {
    let cases: &[(&[u8], (usize, usize), &str)] = &[
        (
            b"def m\n  v = 1\n  return :miss unless v\n  :hit\nend\n",
            (3, 23),
            "always truthy",
        ),
        (
            b"def m\n  v = 1\n  if v\n    :hit\n  end\nend\n",
            (3, 6),
            "always truthy",
        ),
        (
            b"def m\n  v = 1\n  return :miss if !v.nil?\n  :hit\nend\n",
            (3, 19),
            "always truthy",
        ),
        (
            b"def m\n  v = \"s\"\n  return :miss if !v.nil?\n  :hit\nend\n",
            (3, 19),
            "always truthy",
        ),
        (
            b"def m(c)\n  v = c ? 1 : \"s\"\n  return :miss if !v.nil?\n  :hit\nend\n",
            (3, 19),
            "always truthy",
        ),
        (
            b"def m(k)\n  v = begin; 1; end\n  return :miss unless v\n  :hit\nend\n",
            (3, 23),
            "always truthy",
        ),
        (
            b"def m(k)\n  v = [1, 2][0]\n  return :miss unless v\n  :hit\nend\n",
            (3, 23),
            "always truthy",
        ),
        (
            b"def m(k)\n  h = { v: 1 }\n  v = h[:v]\n  return :miss unless v\n  :hit\nend\n",
            (4, 23),
            "always truthy",
        ),
        (
            b"def m(k)\n  v = 1.itself\n  return :miss unless v\n  :hit\nend\n",
            (3, 23),
            "always truthy",
        ),
    ];
    for (src, position, word) in cases {
        let diags = always_truthy(src);
        assert_eq!(
            diags.len(),
            1,
            "proven control must fire: {}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(line_col(src, diags[0].start_offset), *position);
        assert!(diags[0].message.contains(word), "{}", diags[0].message);
    }
}

#[test]
fn always_truthy_pinned_unchanged_stores_keep_the_reference_verdict() {
    // v0.5.1 leaves global stores, compound `||=` and method returns as
    // leaks (`L` in the truthy column): the slice does not mark them, so the
    // proven-value warning stays, matching both references.
    let warning_rows: &[(&[u8], (usize, usize))] = &[
        (
            b"def m\n  $g = Array(1).first\n  v = $g\n  return :miss unless v\n  :hit\nend\n",
            (4, 23),
        ),
        (
            b"def m\n  v = nil\n  v ||= Array(1).first\n  return :miss unless v\n  :hit\nend\n",
            (4, 23),
        ),
    ];
    for (src, position) in warning_rows {
        let diags = always_truthy(src);
        assert_eq!(
            diags.len(),
            1,
            "pinned leak must keep firing: {}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(line_col(src, diags[0].start_offset), *position);
    }
    // Class and module bodies are arm K: their value is not a marked local,
    // and both references stay silent.
    let silent_rows: &[&[u8]] = &[
        b"class C\n  Array(1).first\nend\ndef m\n  v = C\n  return :miss unless v\n  :hit\nend\n",
        b"module M\n  Array(1).first\nend\ndef m\n  v = M\n  return :miss unless v\n  :hit\nend\n",
    ];
    for src in silent_rows {
        assert!(
            always_truthy(src).is_empty(),
            "pinned class/module row must stay silent: {}",
            String::from_utf8_lossy(src)
        );
    }
}

// --- Phase 2.4 pin-safety guards for Dynamic[String] dispatch ---
// The floor makes a literal String `Dynamic[String]`; these chains must stay
// silent beyond the floor-triggering call so the slice remains a strict
// zero-FP subset of v0.4.9 (v0.5.1 emits the extra rows).
#[test]
fn phase24_floored_dynamic_string_dispatch_stays_pin_safe() {
    for src in [
        b"s = \"abc\"\ns.frob!\ns.concat(\"a\").nope\n".as_slice(),
        b"s = \"abc\"\ns.frob!\ns.concat(\"a\").upcase.nope\n".as_slice(),
        b"s = \"abc\"\ns.frob!\ns << \"a\"\n".as_slice(),
    ] {
        let diags = run(src);
        assert_eq!(
            diags.len(),
            1,
            "only the floor-triggering call may fire: {}: {diags:?}",
            String::from_utf8_lossy(src)
        );
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert!(diags[0].message.contains("frob!"), "{diags:?}");
    }
    for method in ["upcase", "downcase", "capitalize", "swapcase"] {
        for literal in ["\\xff", "\\x80\\x81"] {
            let src = format!("s = \"{literal}\"\ns.frob!\ns.{method}.nope\n");
            let diags = run(src.as_bytes());
            assert_eq!(
                diags.len(),
                1,
                "broken String floor must not dispatch `{method}`: {src:?}: {diags:?}"
            );
            assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
            assert!(diags[0].message.contains("frob!"), "{diags:?}");
            // Without the floor-triggering call all engines are silent.
            let unfloored = format!("s = \"{literal}\"\ns.{method}.nope\n");
            assert!(run(unfloored.as_bytes()).is_empty(), "{unfloored:?}");
        }
    }
    // Must-still-fire controls: a valid floored String keeps its upcase
    // witness (both oracles report it), and an answered chain stays silent.
    let diags = run(b"s = \"abc\"\ns.frob!\ns.upcase.nope\n");
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(diags[1].message.contains("nope"), "{diags:?}");
    assert_eq!(
        run(b"s = \"abc\"\ns.frob!\ns.concat(\"a\").size\n").len(),
        1
    );
}

// --- rigor-rs#1484: Dynamic[facet] dispatch after the Phase 2.4 floor ---
// Every row below is reported by both the v0.4.9 pin and the v0.5.1
// reference; the port was silent after the floor-triggering call.
#[test]
fn issue1484_dynamic_facet_dispatch_after_floor() {
    for (src, second) in [
        (
            b"a = [1]\na.frob!\na.empty?.nope\n".as_slice(),
            "undefined method `nope' for bool",
        ),
        (
            b"a = [1]\na.frob!\na.each_slice(1).to_a.nope\n".as_slice(),
            "undefined method `nope' for Array",
        ),
        (
            b"h = { a: 1 }\nh.frob!\nh.default.nope\n".as_slice(),
            "undefined method `nope' for nil",
        ),
        (
            b"s = \"\\xff\"\ns.frob!\ns.valid_encoding?.nope\n".as_slice(),
            "undefined method `nope' for bool",
        ),
        (
            b"s = \"abc\"\ns.frob!\ns.gsub(\"a\", \"b\").nope\n".as_slice(),
            "undefined method `nope' for String",
        ),
    ] {
        let diags = run(src);
        assert_eq!(diags.len(), 2, "{}: {diags:?}", String::from_utf8_lossy(src));
        assert_eq!(diags[0].rule_id, CALL_UNDEFINED_METHOD);
        assert!(diags[0].message.contains("frob!"), "{diags:?}");
        assert_eq!(diags[1].rule_id, CALL_UNDEFINED_METHOD);
        assert_eq!(diags[1].message, second);
    }
    // Must-still-fire controls: unfloored literal, the Phase 2.4 `.first`
    // retraction, the broken-String fold guard, and an answered chain.
    assert_eq!(run(b"a = [1]\na.empty?.nope\n").len(), 1);
    assert_eq!(run(b"a = [1]\na.frob!\na.first.nope\n").len(), 1);
    assert_eq!(run(b"s = \"\\xff\"\ns.frob!\ns.upcase.nope\n").len(), 1);
    assert_eq!(run(b"s = \"abc\"\ns.frob!\ns.gsub(\"a\", \"b\").size\n").len(), 1);
    // The Binding residual is pin-correct and left alone (v0.5.1 floors).
    let diags = run(b"b = binding\nb.irb\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "undefined method `irb' for Binding");
}

// --- v0.5.1 Phase 2.8 (ADR-139 E1/E2) — raise-edge identity probes and
// statement-level rescue / rescue-modifier controls -------------------------

fn raise_edge_errors(src: &[u8]) -> Vec<String> {
    run(src)
        .into_iter()
        .filter(|d| {
            matches!(
                d.rule_id,
                CALL_UNDEFINED_METHOD | CALL_POSSIBLE_NIL_RECEIVER | CALL_ARGUMENT_TYPE_MISMATCH
            )
        })
        .map(|d| format!("{}: {}", d.rule_id, d.message))
        .collect()
}

#[test]
fn raise_edge_identity_probes_and_controls() {
    // I-1: a same-value rewrite floors (always-stamp), silent like the pin.
    assert!(raise_edge_errors(
        b"x = 1\nbegin\n  x = 1\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n"
    )
    .is_empty());
    // I-2: shared Constant[nil] recovery is a recorded coverage loss vs
    // v0.5.1 (the pin is silent); always-stamp keeps the port silent.
    assert!(raise_edge_errors(
        b"x = nil\nbegin\n  x = nil\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n"
    )
    .is_empty());
    // I-3: an unbound / guarded binding stays silent.
    assert!(raise_edge_errors(
        b"x = c ? 1 : nil\nbegin\n  return unless x\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n"
    )
    .is_empty());
    // I-4: must-still-fire control (unmoved binding keeps its type).
    assert_eq!(
        raise_edge_errors(
            b"x = 1\nbegin\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n"
        ),
        vec!["call.undefined-method: undefined method `upcase' for 1"]
    );
    assert_eq!(
        raise_edge_errors(
            b"x = nil\nbegin\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n"
        ),
        vec!["call.undefined-method: undefined method `upcase' for nil"]
    );
    // A binding the body leaves alone keeps its type in the clause.
    assert!(raise_edge_errors(
        b"x = \"k\"\nbegin\n  y = 1\nrescue ArgumentError\n  x.upcase\nend\n"
    )
    .is_empty());
    // A rescue arm's own write is not floored.
    assert_eq!(
        raise_edge_errors(b"begin\n  raise\nrescue\n  x = nil\nend\nx.upcase\n"),
        vec!["call.undefined-method: undefined method `upcase' for nil"]
    );
    // Same-value modifier control: the port floors where the pin reports
    // (disclosed coverage loss at the pin; silent at v0.5.1).
    assert!(raise_edge_errors(b"w = \"s\"; (w = \"s\") rescue nil; w.frob\n").is_empty());
    // A moved modifier binding is withheld.
    assert!(raise_edge_errors(b"w = \"s\"; (w = 1) rescue nil; w.frob\n").is_empty());
    // Operand-position rescue readers stay silent.
    assert!(raise_edge_errors(
        b"x = nil; y = [((x = \"s\"; Integer(\"x\")) rescue x)]; y.first.upcase\n"
    )
    .is_empty());
    assert!(raise_edge_errors(
        b"x = nil; y = [begin; x = \"s\"; Integer(\"x\"); rescue ArgumentError; x; end]; y.first.upcase\n"
    )
    .is_empty());
}
