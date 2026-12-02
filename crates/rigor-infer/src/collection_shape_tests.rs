use super::*;
use rigor_parse::{lower, parse, Node};

/// The collection-shape snapshot map for `src`, wired exactly as the analyze
/// pass wires it (per-file source index + lexical scopes).
fn coll_snaps(src: &[u8]) -> (LoweredAst, HashMap<NodeId, &'static str>) {
    let ast = lower(&parse(src));
    let index = CoreIndex::new();
    let source = SourceIndex::build(&ast, &index);
    let scopes = lexical_scopes(&ast);
    let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
    let mut i = Interner::new();
    let snaps = typer.collection_shape_snapshots(&ast, &mut i);
    (ast, snaps.into_iter().map(|(id, snap)| (id, snap.class)).collect())
}

/// The node id of the first call named `method`, or panic.
fn call_named(ast: &LoweredAst, method: &str) -> NodeId {
    ast.iter()
        .find_map(|(id, n)| match n {
            Node::Call { method: m, .. } if m == method => Some(id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("call `{method}` present"))
}

fn snap(src: &[u8], method: &str) -> Option<&'static str> {
    let (ast, snaps) = coll_snaps(src);
    snaps.get(&call_named(&ast, method)).copied()
}

// --- FIRES ------------------------------------------------------------

/// m01: straight-line `<<` widens the seed to `Array`, and the branch-
/// contained mutation that follows joins IDENTICALLY (both edges already
/// `Nominal[Array]`), so the use after the `if` still dispatches on Array.
#[test]
fn coll_m01_straight_line_then_branch_mutation_fires() {
    assert_eq!(
        snap(
            b"def f(c)\n  output = []\n  output << 'a'\n  output << 'b' if c\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// m02: a block-contained `<<` on a captured local REPLACES the outer
/// binding (`widen_after_block`) — an unmutated seed is enough.
#[test]
fn coll_m02_each_block_mutation_fires() {
    assert_eq!(
        snap(
            b"def f(xs)\n  output = []\n  xs.each do |x|\n    output << x\n  end\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// m02b: the mutation inside the block is itself BRANCH-contained. The
/// reference's `widen_after_block` is a syntactic walk against the outer
/// scope (its doc names `arr.push(x) if cond`), so this still fires — unlike
/// the same shape in the METHOD body (m20), which goes through `Scope#join`.
/// The gitlab jira-tracker / ddl-lock survey rows have exactly this shape.
#[test]
fn coll_m02b_branch_contained_block_mutation_fires() {
    assert_eq!(
        snap(
            b"def f(xs, c)\n  output = []\n  xs.each do |x|\n    if c\n      output << x\n    end\n  end\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
    // …and the modifier form behind a `next` guard (the ddl-lock row).
    assert_eq!(
        snap(
            b"def f(xs)\n  output = []\n  xs.each do |x|\n    next if x.nil?\n\n    output << x if x\n  end\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// A block-local seed must not leak outwards: only a local ALREADY carrying
/// a collection at the call can widen.
#[test]
fn coll_block_mutation_needs_outer_carrier() {
    assert_eq!(
        snap(
            b"def f(xs)\n  xs.each do |x|\n    inner = []\n    inner << x\n  end\n  inner.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m03: `[]=` on a `{}` seed widens to `Hash` and STAYS Hash across further
/// index assignments (the already-nominal carrier re-asserts itself).
#[test]
fn coll_m03_hash_index_assign_fires() {
    assert_eq!(
        snap(
            b"def f(v)\n  project = {}\n  project[:a] = v\n  project[:b] = v\n  project.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Hash"),
    );
}

/// `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` — a compound index write stores
/// through `[]=` on the receiver, so the reference's `IndexWriteWidening`
/// (`index_write_widening.rb`, upstream #560) routes it into the same `[]=`
/// widening `h[k] = v` takes: the literal shape is gone, the carrier widens
/// to the nominal, and a later use still dispatches. Before `Node::IndexWrite`
/// existed these rows read the STALE shape (`h[:a].upcase` fired `for 1`
/// where the oracle is silent — rigor-rs#135).
#[test]
fn coll_index_compound_write_widens_receiver() {
    for (src, cls) in [
        (&b"def f\n  h = {}\n  h[:a] ||= 1\n  h.frobnicate_zzz\nend\n"[..], "Hash"),
        (&b"def f\n  h = {}\n  h[:a] &&= 1\n  h.frobnicate_zzz\nend\n"[..], "Hash"),
        (&b"def f\n  h = {}\n  h[:a] += 1\n  h.frobnicate_zzz\nend\n"[..], "Hash"),
        (&b"def f\n  a = []\n  a[0] += 1\n  a.frobnicate_zzz\nend\n"[..], "Array"),
        (&b"def f\n  a = []\n  a[0] ||= 1\n  a.frobnicate_zzz\nend\n"[..], "Array"),
    ] {
        assert_eq!(
            snap(src, "frobnicate_zzz"),
            Some(cls),
            "expected {cls} for {:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// The widening keeps the `[]=` `Call` arm's envelope: a param (an untyped
/// seed) mints no carrier, and a branch-contained compound write leaves
/// divergent edges — both decline (the zero-FP side).
#[test]
fn coll_index_compound_write_silent_rows() {
    for src in [
        &b"def f(h)\n  h[:a] ||= 1\n  h.frobnicate_zzz\nend\n"[..],
        &b"def f(c)\n  h = {}\n  h[:a] ||= 1 if c\n  h.frobnicate_zzz\nend\n"[..],
    ] {
        assert_eq!(
            snap(src, "frobnicate_zzz"),
            None,
            "expected silence for {:?}",
            String::from_utf8_lossy(src)
        );
    }
}

/// m06: no alias tracking — `b = a; b << 1` widens only `b`; `a` keeps its
/// `Tuple[]`, which dispatches as Array all the same
/// (`receiver_descriptor:209`). BOTH uses fire.
#[test]
fn coll_m06_alias_both_locals_fire() {
    let (ast, snaps) =
        coll_snaps(b"def f\n  a = []\n  b = a\n  b << 1\n  a.first_zzz\n  b.second_zzz\nend\n");
    assert_eq!(snaps.get(&call_named(&ast, "first_zzz")).copied(), Some("Array"));
    assert_eq!(snaps.get(&call_named(&ast, "second_zzz")).copied(), Some("Array"));
}

/// m07: an escape into an UNRESOLVED callee does not widen (the reference
/// does not model unknown-callee mutation either).
#[test]
fn coll_m07_unknown_callee_escape_fires() {
    assert_eq!(
        snap(
            b"def f\n  output = []\n  output << 'a'\n  helper_zzz(output)\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// m14: a multi-write seeds each target with its own `Tuple[]`; mutating one
/// leaves the other a bare Tuple. Both dispatch as Array.
#[test]
fn coll_m14_multi_write_seeds_both_fire() {
    let (ast, snaps) =
        coll_snaps(b"def f\n  a, b = [], []\n  a << 1\n  a.first_zzz\n  b.second_zzz\nend\n");
    assert_eq!(snaps.get(&call_named(&ast, "first_zzz")).copied(), Some("Array"));
    assert_eq!(snaps.get(&call_named(&ast, "second_zzz")).copied(), Some("Array"));
}

/// m17: `push` then `concat` — a chain of mutators all keeps the nominal.
#[test]
fn coll_m17_push_then_concat_fires() {
    assert_eq!(
        snap(
            b"def f(xs)\n  output = []\n  output.push('a')\n  output.concat(xs)\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// m19: straight-line widening BEFORE a `case` makes every clause's join
/// edge agree, so the use after the `case` still dispatches on Array. This
/// is the exact contrast with m18 below.
#[test]
fn coll_m19_prewidened_case_mutation_fires() {
    assert_eq!(
        snap(
            b"def f(x)\n  output = []\n  output << 'a'\n  case x\n  when 1 then output << 'b'\n  when 2 then output << 'c'\n  end\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// A plain literal seed with NO mutation at all still dispatches as Array /
/// Hash inside a `def` body (`Tuple`/`HashShape` project to the collection
/// descriptor) — the base case the mutation rows build on.
#[test]
fn coll_bare_literal_seed_fires() {
    assert_eq!(
        snap(b"def f\n  output = [1, 2]\n  output.frobnicate_zzz\nend\n", "frobnicate_zzz"),
        Some("Array"),
    );
    assert_eq!(
        snap(b"def f\n  h = { a: 1 }\n  h.frobnicate_zzz\nend\n", "frobnicate_zzz"),
        Some("Hash"),
    );
}

// --- SILENT (the FP-safety envelope) ----------------------------------

/// m04: a straight-line rebind kills the carrier.
#[test]
fn coll_m04_rebind_silent() {
    assert_eq!(
        snap(
            b"def f(x)\n  output = []\n  output << 'a'\n  output = x\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m05: a BRANCH rebind kills it too — the join sees two different carriers.
#[test]
fn coll_m05_branch_rebind_silent() {
    assert_eq!(
        snap(
            b"def f(x, c)\n  output = []\n  output << 'a'\n  output = x if c\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m08: a Dynamic (parameter) seed is never MINTED into a collection by a
/// mutation — the decline that keeps us out of the reference's own
/// runtime-wrong `[]=`-on-a-String rows (bucket E, probe c12).
#[test]
fn coll_m08_param_seed_silent() {
    assert_eq!(snap(b"def f(a)\n  a << 1\n  a.frobnicate_zzz\nend\n", "frobnicate_zzz"), None);
}

/// m13: same, for a local bound to a Dynamic value.
#[test]
fn coll_m13_dynamic_carrier_mutation_silent() {
    assert_eq!(
        snap(
            b"def f(x)\n  output = x\n  output << 1\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m15: a REBIND inside a block body kills the outer carrier (only a kept
/// nominal ever propagates out of a block).
#[test]
fn coll_m15_block_rebind_silent() {
    assert_eq!(
        snap(
            b"def f(xs)\n  output = []\n  output << 'a'\n  xs.each { |_x| output = nil }\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// rigor-rs#493: the reference never enters a `super` block (nor a lambda
/// in a `super`/`yield` operand) and reads every enclosing local such a
/// closure writes as `Dynamic[top]`, before or after the write; a `def`
/// crossed inside one reads its own locals. A closure that only mutates, a
/// call's own block in an argument, and a use outside still fire.
#[test]
fn coll_unentered_closure_write_declines_use() {
    for src in [
        &b"def m\n  c = [1]\n  super { c.zzz; c = [2] }\nend\n"[..],
        b"def m\n  c = [1]\n  super { c = [2]; c.zzz }\nend\n",
        b"def m\n  c = [1]\n  super(1) { |x| y = c.zzz; [1].each { c = [2] } }\nend\n",
        b"def m\n  c = [1]\n  super(-> { c.zzz; c = [2] })\nend\n",
        b"def m\n  c = [1]\n  yield(-> { c.zzz; c += [2] })\nend\n",
        b"def m\n  c = [1]\n  super { def q; c = [1]; c.zzz; end }\nend\n",
    ] {
        assert_eq!(snap(src, "zzz"), None, "{}", String::from_utf8_lossy(src));
    }
    for src in [
        &b"def m\n  c = [1]\n  super { c.zzz }\nend\n"[..],
        b"def m\n  c = [1]\n  super { c.zzz; c << 2 }\nend\n",
        b"def m\n  c = [1]\n  super(foo { c.zzz; c = [2] })\nend\n",
        b"def m\n  c = [1]\n  super(c.zzz) { c = [2] }\nend\n",
    ] {
        assert!(snap(src, "zzz").is_some(), "{}", String::from_utf8_lossy(src));
    }
}

/// rigor-rs#493 item 1: a block body that rebinds a captured local reaches
/// a use EARLIER in the body on a later run (the reference's ADR-56
/// write-back records the body from the converged `[1] | [2]` entry), so
/// that use declines. A use after the rebind in the same pass, a block that
/// rebinds only another local, and a rebind of a block-bound name still fire.
#[test]
fn coll_block_back_edge_rebind_declines_earlier_use() {
    for src in [
        &b"def m\n  c = [1]\n  3.times { c.zzz; c = [2] }\nend\n"[..],
        b"def m\n  c = [1]\n  [1].each { c.zzz; c = [c] }\nend\n",
        b"def m\n  c = { a: 1 }\n  [1].each { c.zzz; c = { b: 2 } if c }\nend\n",
        b"c = [1]\n3.times { c.zzz; c = [2] }\n",
    ] {
        assert_eq!(snap(src, "zzz"), None, "{}", String::from_utf8_lossy(src));
    }
    for src in [
        &b"def m\n  c = [1]\n  3.times { c = [2]; c.zzz }\nend\n"[..],
        b"def m\n  c = [1]\n  3.times { c.zzz }\nend\n",
        b"def m\n  c = [1]\n  3.times { x = 1; c.zzz; x = [2] }\nend\n",
        b"def m\n  c = [1]\n  3.times { |x| c.zzz; x = [2] }\nend\n",
    ] {
        assert_eq!(snap(src, "zzz"), Some("Array"), "{}", String::from_utf8_lossy(src));
    }
}

/// m18 — LOAD-BEARING: a `case`-contained mutation on a NOT-yet-widened seed
/// leaves `Tuple[] | Array[…]` after the reference's `Scope#join`, and
/// `receiver_descriptor` has no `Type::Union` arm, so the reference is
/// SILENT. We must never model that union.
#[test]
fn coll_m18_unwidened_case_mutation_silent() {
    assert_eq!(
        snap(
            b"def f(x)\n  output = []\n  case x\n  when 1 then output << 'a'\n  when 2 then output << 'b'\n  end\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m20 — LOAD-BEARING, the `if` twin of m18.
#[test]
fn coll_m20_unwidened_if_mutation_silent() {
    assert_eq!(
        snap(
            b"def f(c)\n  output = []\n  output << 'a' if c\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m16: an op-write (`output += [1]`) FIRES in the reference (the `Tuple +
/// Tuple` fold keeps the literal shape) — a deliberate coverage give-up
/// here, per §5.5 of the spec. Pinned so the give-up stays visible.
#[test]
fn coll_m16_op_write_silent_coverage_giveup() {
    assert_eq!(
        snap(
            b"def f\n  output = []\n  output += [1]\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// m09 / bucket B: an IVAR carrier is never typed by this slice (the
/// reference DOES fire cross-method; that substrate is its own future
/// slice).
#[test]
fn coll_ivar_carrier_silent() {
    assert_eq!(
        snap(
            b"class K\n  def g\n    @h = {}\n    @h[:a] = 1\n    @h.frobnicate_zzz\n  end\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// Safe-nav dispatch is outside the envelope on BOTH sides: a `&.` mutation
/// widens nothing and a `&.` use records nothing.
#[test]
fn coll_safe_nav_silent() {
    assert_eq!(
        snap(
            b"def f\n  output = []\n  output << 'a'\n  output&.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// `while`/`until` bodies are unmodeled (the reference fires — probe m10 —
/// but its `break`/`next` join edges are unprobed, so stage 1 declines).
#[test]
fn coll_while_loop_silent() {
    assert_eq!(
        snap(
            b"def f(c)\n  output = []\n  while c\n    output << 1\n  end\n  output.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// A `def` body is an INDEPENDENT local scope: a top-level seed never leaks
/// into it.
#[test]
fn coll_def_body_scope_isolation_silent() {
    assert_eq!(
        snap(b"output = []\ndef f\n  output.frobnicate_zzz\nend\n", "frobnicate_zzz"),
        None,
    );
}

/// rigor-rs#309: a mutation inside a `begin`/`rescue` protected body is on an
/// ALTERNATIVE exit path — the reference's `eval_begin` evaluates every rescue
/// arm from the ENTRY scope and joins the live ones
/// (`live_rescue_results` / `reduce_scopes_with_nil_injection`), so the
/// post-`begin` binding is a union `receiver_descriptor` declines:
/// `begin; b.unshift("s"); rescue; nil; end; b.frobnicate` is silent on the
/// oracle.
#[test]
fn coll_rescue_protected_body_mutation_silent() {
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(\"s\")\n  rescue\n    nil\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
    // … and the Hash index-store shape of the same carrier.
    assert_eq!(
        snap(
            b"def f\n  h = {a: 1}\n  begin\n    h[:a] = 2\n  rescue\n    nil\n  end\n  h.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// A `begin` with NO `rescue` — and an `ensure`-only one — keeps its body
/// unconditional: the clause-less `BeginRescue` carrier is the same shape the
/// `else`/`when`/`in`/parens carriers reuse (rigor-rs#139 convergence), so
/// the mutation mints the carrier exactly like straight-line code.
#[test]
fn coll_begin_without_rescue_mutation_fires() {
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(\"s\")\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    nil\n  rescue\n    nil\n  ensure\n    b.unshift(\"s\")\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// A rescue arm that never falls through (`branch_terminates?` — `return`,
/// `raise`, an all-diverging `if`/`case`) contributes NO scope: the primary
/// body alone is the exit, so its mutation still mints the carrier.
#[test]
fn coll_rescue_dead_arm_keeps_primary_fires() {
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(\"s\")\n  rescue\n    return\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
    assert_eq!(
        snap(
            b"def f(c)\n  b = [1, 2, 3]\n  begin\n    b.unshift(\"s\")\n  rescue\n    if c\n      return\n    else\n      return\n    end\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

#[test]
fn coll_rescue_bot_evidence_keeps_only_proven_exits_out_of_join() {
    // A case tail needs Bot evidence, not the syntactic predicate. A missing
    // when-else yields nil, while the flattened in-else cannot distinguish
    // no else (Bot on a miss) from an explicit empty else (nil).
    for (tail, expected) in [
        ("case c; when 1; raise; else; raise; end", Some("Array")),
        ("case c; when 1; raise; end", None),
        ("case c; in Integer; raise; else; raise; end", Some("Array")),
        ("case c; in Integer; raise; else; end", None),
    ] {
        let src = format!(
            "def f(c); x = [1]; begin; x << 2; rescue; x = [7]; {tail}; end; x.zzz; end"
        );
        assert_eq!(snap(src.as_bytes(), "zzz"), expected, "{tail}");
    }
    // A helper's last statement is not proof of its return type. Dropping
    // this rescue arm would report `zzz for [1]`, unlike the reference.
    assert_eq!(
        snap(
            b"def die; return 1 if rand > 0; raise; end\ndef f(c); x = [1]; begin; Kernel.raise if c; rescue; x << 2; die; end; x.zzz; end\n",
            "zzz",
        ),
        None,
    );
}

/// A `retry` arm contributes the RE-RUN primary scope
/// (`eval_retried_begin` → `eval_begin_paths`): the protected body's own
/// mutation lands again, so the carrier survives. An arm-side mutation
/// crosses the retry edge the other way — it enters the re-run's entry and
/// joins the unmutated primary as a union — silent.
#[test]
fn coll_rescue_retry_replays_primary() {
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(\"s\")\n  rescue\n    retry\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    nil\n  rescue\n    b.unshift(\"s\")\n    retry\n  end\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// The retry RE-RUN re-evaluates the protected body over the arm's scope —
/// a bare-local call inside the body records its carrier a second time. The
/// site's true carrier is the JOIN of the two passes (`c` reads `[1] | [2]`
/// on the reference), which the snapshot does not model, so a site whose
/// passes disagree declines (rigor-rs#493 item 4, #969).
#[test]
fn coll_rescue_retry_rebind_declines_site() {
    assert_eq!(
        snap(
            b"def f\n  c = [1]\n  begin\n    c.nope\n  rescue\n    c = [2]\n    retry\n  end\nend\n",
            "nope",
        ),
        None,
    );
    // An arm that leaves the local alone re-records the SAME carrier — the
    // snap stands (`begin; c.nope; rescue; retry; end` fires `for [1]` on the
    // reference).
    assert_eq!(
        snap(
            b"def f\n  c = [1]\n  begin\n    c.nope\n  rescue\n    retry\n  end\nend\n",
            "nope",
        ),
        Some("Array"),
    );
    // A non-collection re-run value declines too (`c = "s"`).
    assert_eq!(
        snap(
            b"def f\n  c = [1]\n  begin\n    c.zark\n  rescue\n    c = \"s\"\n    retry\n  end\nend\n",
            "zark",
        ),
        None,
    );
}

/// A disagreeing pass must not be JOINED into the recorded carrier:
/// `Algebra::join` absorbs into `Dynamic`, and the joined `[1] | Dynamic`
/// came out a bare `Dynamic` that kept the `Array` class (`c = x` in the arm
/// fired `for Array`; reference silent). And a first pass with NO collection
/// carrier must leave a tombstone, or a later pass's lone carrier stands in
/// for the join (`c` typed `Dynamic` or `[1-ish] | [2]` on entry, then
/// `c = [2]; retry`, fired `for [2]`; reference silent) — rigor-rs#969 review.
#[test]
fn coll_retry_disagreeing_passes_decline() {
    let entry_union = "def f(foo)\n  c = [1]\n  if foo\n    c << 1\n  else\n    c = [2]\n  end\n";
    for src in [
        "def f(x)\n  c = [1]\n  begin\n    c.nope\n  rescue\n    c = x\n    retry\n  end\nend\n".to_owned(),
        "def f(x)\n  c = [1]\n  c = x if x\n  begin\n    c.nope\n  rescue\n    c = [2]\n    retry\n  end\nend\n".to_owned(),
        format!("{entry_union}  begin\n    c.nope\n  rescue TypeError\n    c = [2]\n    retry\n  end\nend\n"),
        // The fast path's shapes: an entry-preserving arm after a rebinding
        // one, and the same nested.
        format!("{entry_union}  begin\n    c.nope\n  rescue TypeError\n    c = [2]\n    retry\n  rescue ArgumentError\n    retry\n  end\nend\n"),
        format!("{entry_union}  begin\n    begin\n      c.nope\n    rescue TypeError\n      c = [2]\n      retry\n    end\n  rescue\n    retry\n  end\nend\n"),
    ] {
        assert_eq!(snap(src.as_bytes(), "nope"), None, "{src}");
    }
}

/// `depth` nested `begin … rescue; <arm>; retry; end` levels around
/// `c.nope`, then `c.zark` after them.
fn nested_retry_src(depth: usize, arm: &str) -> Vec<u8> {
    let mut s = String::from("def f\n  c = [1]\n");
    s.push_str(&"  begin\n".repeat(depth));
    s.push_str("  c.nope\n");
    for _ in 0..depth {
        s.push_str("  rescue\n");
        s.push_str(arm);
        s.push_str("  retry\n  end\n");
    }
    s.push_str("  c.zark\nend\n");
    s.into_bytes()
}

/// A retry arm that leaves the entry scope unchanged replays the primary
/// walk verbatim, so the walker reuses the primary's scope instead of
/// re-walking `main_body` — one walk per level, not two (rigor-rs#969: the
/// re-walk doubled per nesting level, and 40 levels never finished). The
/// snaps match the shallow shapes above: an unchanged arm keeps the carrier
/// at both sites; an arm rebind still re-walks and declines the site.
#[test]
fn coll_nested_retry_is_not_exponential() {
    let src = nested_retry_src(40, "");
    assert_eq!(snap(&src, "nope"), Some("Array"));
    assert_eq!(snap(&src, "zark"), Some("Array"));
    // An arm write the entry lacks (`e = 1`): the first visit of each level
    // re-walks, every later visit enters with `e` already bound.
    let src = nested_retry_src(40, "  e = 1\n");
    assert_eq!(snap(&src, "nope"), Some("Array"));
    // A rebinding arm re-walks once per level; the disagreeing passes
    // decline the site.
    let src = nested_retry_src(40, "  c = [2]\n");
    assert_eq!(snap(&src, "nope"), None);
}

/// `depth` nested `begin … <body>` levels whose level-`i` rescue clauses are
/// `arms(i)` (each a full `rescue …` clause, `retry` included), then
/// `c.zark` after them.
fn nested_retry_levels_src(
    depth: usize,
    body: &str,
    arms: impl Fn(usize) -> String,
) -> Vec<u8> {
    let mut s = String::from("def f\n  c = [1]\n");
    s.push_str(&"  begin\n".repeat(depth));
    s.push_str(body);
    for i in 0..depth {
        s.push_str(&arms(i));
        s.push_str("  end\n");
    }
    s.push_str("  c.zark\nend\n");
    s.into_bytes()
}

/// Arms that change the scope DIFFERENTLY per level still re-walk the
/// protected body, but a repeated `(begin, entry env)` pair reuses its
/// memoised walk (rigor-rs#973): `c = [i]` per level leaves O(depth)
/// distinct entries per level, not 2^depth walks of the innermost body.
/// Master took 37s at depth 20 for the `c = [i]` row. The snaps match the
/// shallow shapes: the disagreeing passes decline both sites.
#[test]
fn coll_nested_retry_distinct_arms_memoise() {
    let one = |i: usize| format!("  rescue\n  c = [{}]\n  retry\n", i + 2);
    for depth in [3, 30] {
        let src = nested_retry_levels_src(depth, "  c.nope\n", one);
        assert_eq!(snap(&src, "nope"), None, "depth {depth}");
        assert_eq!(snap(&src, "zark"), None, "depth {depth}");
    }
    let two = |i: usize| {
        format!(
            "  rescue ArgumentError\n  c = [{}]\n  retry\n  rescue\n  c = [{}]\n  retry\n",
            i + 2,
            i + 100
        )
    };
    let src = nested_retry_levels_src(20, "  c.nope\n", two);
    assert_eq!(snap(&src, "nope"), None);
    // Per-level mutations that converge on one nominal keep firing.
    let push = |_: usize| "  rescue\n  c << 2\n  retry\n".to_string();
    let src = nested_retry_levels_src(30, "  c << 1\n  c.nope\n", push);
    assert_eq!(snap(&src, "zark"), Some("Array"));
}

/// A level that binds a NEW local per nesting doubles the distinct entries
/// of the level below it, so memoising alone stays exponential. Past
/// `BEGIN_WALK_BUDGET` distinct entries a `begin` declines (rigor-rs#973):
/// the sites inside it drop out of the snapshot, and the locals it writes
/// widen. A local it does not write keeps its carrier after it.
#[test]
fn coll_nested_retry_walk_budget_declines() {
    let fresh = |i: usize| format!("  rescue\n  v{i} = [{i}]\n  retry\n");
    // Under the budget: every walk runs, the inner site fires.
    let src = nested_retry_levels_src(4, "  c.nope\n", fresh);
    assert_eq!(snap(&src, "nope"), Some("Array"));
    assert_eq!(snap(&src, "zark"), Some("Array"));
    // Past it: the inner site declines; `c` is written nowhere inside, so
    // the site after the `begin`s still fires.
    let src = nested_retry_levels_src(40, "  c.nope\n", fresh);
    assert_eq!(snap(&src, "nope"), None);
    assert_eq!(snap(&src, "zark"), Some("Array"));
    // A local the declined `begin` mutates widens after it.
    let src = nested_retry_levels_src(4, "  c << 1\n", fresh);
    assert_eq!(snap(&src, "zark"), Some("Array"));
    let src = nested_retry_levels_src(40, "  c << 1\n", fresh);
    assert_eq!(snap(&src, "zark"), None);
    // So does a name a declined `rescue => c` binds.
    let bind = |i: usize| format!("  rescue => c\n  v{i} = [{i}]\n  retry\n");
    let src = nested_retry_levels_src(40, "", bind);
    assert_eq!(snap(&src, "zark"), None);
}

/// rigor-rs#972 — a site inside a retrying `begin` that the retry edge
/// reaches with a write the walk saw out of order declines: the body's own
/// later write (`raise_scopes`), a retrying clause's later write, and the
/// `else` after a retrying clause's write are all reference-silent. A write
/// that runs before the site in the same sequence keeps the snap, and so do
/// the sites after the `begin` (the walk's exit scope is unchanged).
#[test]
fn coll_retry_edge_reads_decline_inside_the_begin() {
    for src in [
        "def f\n  c = [1]\n  begin\n    c.nope\n    c = [2]\n  rescue\n    retry\n  end\nend\n",
        "def f\n  c = [1]\n  begin\n    c.nope\n    c << 2\n  rescue\n    retry\n  end\nend\n",
        "def f\n  c = [1]\n  begin\n    raise\n  rescue\n    c.nope\n    c << 2\n    retry\n  end\nend\n",
        "def f\n  c = [1]\n  begin\n    raise\n  rescue\n    c = [2]\n    retry\n  else\n    c.nope\n  end\nend\n",
        "def f\n  c = [1]\n  begin\n    c.nope\n  rescue\n    c << 2\n    retry if rand > 0\n  end\nend\n",
    ] {
        assert_eq!(snap(src.as_bytes(), "nope"), None, "{src}");
    }
    for src in [
        "def f\n  c = [1]\n  begin\n    c = [2]\n    c.nope\n  rescue\n    c = [3]\n    retry\n  end\nend\n",
        "def f\n  c = [1]\n  begin\n    c << 2\n    c.nope\n  rescue\n    retry\n  end\nend\n",
        "def f\n  c = [1]\n  begin\n    c.nope\n  rescue ArgumentError\n    retry\n  rescue\n    c = [5]\n  end\nend\n",
    ] {
        assert_eq!(snap(src.as_bytes(), "nope"), Some("Array"), "{src}");
    }
    let after = "def f\n  c = [1]\n  begin\n    c << 1\n    c.nope\n  rescue\n    c << 2\n    retry\n  end\n  c.zark\nend\n";
    assert_eq!(snap(after.as_bytes(), "nope"), None);
    assert_eq!(snap(after.as_bytes(), "zark"), Some("Array"));
}

/// rigor-rs#987 — a derived local (`d = c`) of a local the retry edge
/// reaches, and a local an index write stores through on the edge, decline
/// inside the `begin`; the index-written one also widens past it. Each row is
/// silent on the oracle.
#[test]
fn coll_retry_edge_derived_and_index_writes_decline() {
    let wrap = |body: &str| format!("def f\n{}\nend\n", body.replace("; ", "\n"));
    for (body, method) in [
        ("c = [1]; begin; d = c; d.nope; rescue; c << 2; retry; end", "nope"),
        ("d = [1]; begin; c = d; c.nope; rescue; d << 2; retry; end", "nope"),
        ("c = [1]; begin; d = c; e = d; e.nope; rescue; c << 2; retry; end", "nope"),
        ("d = [\"a\"]; begin; d[0] = 9; d.zork; rescue; retry; end", "zork"),
        ("d = [\"a\"]; begin; raise; rescue; d[0] = 9; d.zork; retry; end", "zork"),
        ("h = {a: 1}; begin; h.store(:b, \"s\"); h.zork; rescue; retry; end", "zork"),
        ("d = [\"a\"]; begin; d[0] ||= 9; rescue; retry; end; d.zork", "zork"),
        ("d = [\"a\"]; begin; d[0] = 9; rescue; retry; end; d.zork", "zork"),
    ] {
        let src = wrap(body);
        assert_eq!(snap(src.as_bytes(), method), None, "{src}");
    }
    // Controls the reference still fires: a derived local with no edge write
    // to its source, a fresh rebind after the derived one, an in-order
    // mutation, and a rebind past the index-written `begin`.
    for (body, method) in [
        ("c = [1]; begin; d = c; d.nope; rescue; retry; end", "nope"),
        ("c = [1]; begin; d = c; d = [7]; d.nope; rescue; c << 2; retry; end", "nope"),
        ("c = [1]; begin; c << 2; c.nope; rescue; retry; end", "nope"),
        ("d = [\"a\"]; begin; d[0] = 9; rescue; retry; end; d = [5]; d.zork", "zork"),
    ] {
        let src = wrap(body);
        assert_eq!(snap(src.as_bytes(), method), Some("Array"), "{src}");
    }
}

/// rigor-rs#1000 — a kill holds only until the next derived write to the
/// same local: `d = [0]` kills the edge, but the second pass binds `d` from
/// the widened entry again at `d = c`, so a read after it still declines.
/// The kill keeps its cover when every derived write runs before it, or
/// sits in a holder-element arm the read's path never takes.
#[test]
fn coll_retry_edge_kill_holds_only_until_next_derived_write() {
    let wrap = |body: &str| format!("def f\n{}\nend\n", body.replace("; ", "\n"));
    // Silent on the oracle: a derived write between the kill and the read.
    for (body, method) in [
        // The issue row: `d = [0]` stays a kill, but `d = c` rebinds `d`
        // from the widened entry on the second pass.
        ("c = [1]; begin; d = [0]; d = c; d.nope; rescue; c << 2; retry; end", "nope"),
        // The derived write in an arm of an element before the read.
        ("x = ENV[\"K\"]; c = [1]; begin; d = [0]; if x; d = c; end; d.nope; rescue; c << 2; retry; end", "nope"),
        // …a derived masgn between kill and read counts too.
        ("c = [1]; begin; d = [0]; d, e = c, 1; d.nope; rescue; c << 2; retry; end", "nope"),
        // The LAST kill-shaped write is derived: kill, derived, read.
        ("c = [1]; begin; d = c; d = [0]; d = c; d.nope; rescue; c << 2; retry; end", "nope"),
    ] {
        let src = wrap(body);
        assert_eq!(snap(src.as_bytes(), method), None, "{src}");
    }
    // A derived OP-write (`d += c` is not kill-shaped) breaks the kill the
    // same way; the oracle renders `Array[0 | Dynamic[top]]`, a shape the
    // port cannot produce, so it declines.
    let src = wrap("c = [1]; begin; d = [0]; d += c; d.nope; rescue; c << 2; retry; end");
    assert_eq!(snap(src.as_bytes(), "nope"), None, "{src}");
    // The oracle still fires: every derived write is before the kill, or a
    // fresh rebind lands between the derived write and the read.
    for (body, method) in [
        ("c = [1]; begin; d = c; d = [0]; d.nope; rescue; c << 2; retry; end", "nope"),
        ("c = [1]; begin; d = [0]; d = c; d = [2]; d.nope; rescue; c << 2; retry; end", "nope"),
        // A read before the derived write keeps the kill's binding…
        ("c = [1]; begin; d = [0]; d.nope; d = c; rescue; c << 2; retry; end", "nope"),
        // …and a derived write in a sibling arm of the read's holder never
        // runs on the read's path.
        ("x = ENV[\"K\"]; c = [1]; begin; d = [0]; x ? (d.nope) : (d = c); rescue; c << 2; retry; end", "nope"),
    ] {
        let src = wrap(body);
        assert_eq!(snap(src.as_bytes(), method), Some("Array"), "{src}");
    }
}

/// A mutation AFTER the rescued `begin` widens the joined union memberwise
/// (`widen_union`, mutation_widening.rb:316): the literal arm grows to the
/// same nominal the mutated arm holds, the union collapses, and the use
/// fires — `begin; b.unshift(5); rescue; nil; end; b.push(6)` fires on the
/// reference.
#[test]
fn coll_rescue_mutation_then_later_mutation_fires() {
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(5)\n  rescue\n    nil\n  end\n  b.push(6)\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
    // … while a member the arms do NOT converge on keeps the union — silent.
    assert_eq!(
        snap(
            b"def f\n  b = [1, 2, 3]\n  begin\n    b.unshift(5)\n  rescue\n    nil\n  end\n  b.push(\"x\")\n  b.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// `rescue => e` rebinds `e` to the exception inside the arm
/// (`bind_rescue_reference` → `rescue_exception_type`): an `e` that was a
/// collection before the `begin` must not read the entry carrier inside the
/// arm, nor carry it through the join.
#[test]
fn coll_rescue_bound_name_drops_entry_carrier() {
    assert_eq!(
        snap(
            b"def f\n  e = []\n  begin\n    nil\n  rescue => e\n    e.frobnicate_zzz\n  end\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
    assert_eq!(
        snap(
            b"def f\n  e = []\n  begin\n    nil\n  rescue => e\n    nil\n  end\n  e.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// `rescue => h[:k]` stores through `[]=` on `h` in the ARM's entry scope —
/// the store widens the arm's `h`, and the join keeps the divergence silent.
#[test]
fn coll_rescue_index_reference_silent() {
    assert_eq!(
        snap(
            b"def f\n  h = {a: 1}\n  begin\n    nil\n  rescue => h[:k]\n    nil\n  end\n  h.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        None,
    );
}

/// Union-member growth dedups on the arm's WHOLE widened content, so literal
/// seeds keep the arms distinct (`widen_union` memberwise + `Combinator.union`
/// structural dedup): `c ? [1] : [2]` under `a.push(3)` is `Array[1 | …] |
/// Array[2 | …]` in the reference — a union `receiver_descriptor` declines.
/// Member sets that read only the erased classes mint one `Array[Integer]`
/// and fired `frobnicate` where the oracle is silent (adversarial review of
/// rigor-rs#309).
#[test]
fn coll_union_literal_arms_stay_distinct() {
    for src in [
        // The ternary join the reviewer bisected to: two literal Tuple arms.
        b"def f(c)\n  a = c ? [1] : [2]\n  a.push(3)\n  a.frobnicate_zzz\nend\n" as &[u8],
        // The same union through the rescue join — a rebind on the
        // protected path unions with the entry literal.
        b"def f\n  b = [1]\n  begin\n    b = [2]\n  rescue\n    nil\n  end\n  b.push(3)\n  b.frobnicate_zzz\nend\n",
        // … and through a plain `if` modifier rebind.
        b"def f(c)\n  a = [1]\n  a = [2] if c\n  a.push(3)\n  a.frobnicate_zzz\nend\n",
        // Empty against non-empty, longer literals, string members: every
        // pair of DISTINCT literal seeds keeps two arms.
        b"def f(c)\n  a = c ? [1] : []\n  a.push(3)\n  a.frobnicate_zzz\nend\n",
        b"def f(c)\n  a = c ? [1, 2] : [3, 4]\n  a << 5\n  a.frobnicate_zzz\nend\n",
        b"def f(c)\n  a = c ? [\"s\"] : [\"t\"]\n  a << \"u\"\n  a.frobnicate_zzz\nend\n",
        // The Hash twin — distinct HashShape arms under `[]=`.
        b"def f(c)\n  h = c ? {a: \"s\"} : {b: 1}\n  h[:k] = 9\n  h.frobnicate_zzz\nend\n",
        // A grown edge must not collapse onto the untouched edge either:
        // the content-adder's `gradual_floor` (an `untyped` member in the
        // reference's bound) is what separated the gitlab
        // `attributes[:error] = error if error` edge from the bare
        // `HashShape` edge all the way to `compact!`.
        b"def f(c)\n  h = {a: 1}\n  h[:e] = c if c\n  h.compact!\n  h.frobnicate_zzz\nend\n",
    ] {
        assert_eq!(snap(src, "frobnicate_zzz"), None, "{src:?}");
    }
}

/// The other direction still converges: literal seeds whose grown member
/// sets AGREE mint the same arm, the union dedups, and the use fires —
/// `Combinator.union`'s structural dedup is symmetric.
#[test]
fn coll_union_literal_arms_converge_fires() {
    assert_eq!(
        snap(
            b"def f(c)\n  a = c ? [1] : [1]\n  a.push(3)\n  a.frobnicate_zzz\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}

/// rigor-rs#424 review F1: the `changed` set the delta join re-joins must
/// come from the env keys the walk actually inserted ([`CollCtx::dirty`]),
/// not a syntax enumeration — a block/lambda-bound local's write or
/// MUTATION lands on the block env while the write collector drops the
/// record for being bound-local. Before the dirty-key tracking, the join
/// kept one edge's carrier and `check_collection_call` fired where the
/// oracle is silent.
#[test]
fn coll_block_bound_mutation_under_condition_silent() {
    for src in [
        // `args` bound to the BLOCK env, mutated under `unless` in the
        // block — out of `writes` AND out of the local-write nodes.
        b"def f(xs)\n  xs.map do |u|\n    args = [1, 2]\n    args << u unless u.nil?\n    args.frobnicate_zzz\n  end\nend\n" as &[u8],
        // … `each` + `if` — the reviewer's second row.
        b"def f(xs)\n  xs.each do |u|\n    args = [1, 2]\n    args << u if u\n    args.frobnicate_zzz\n  end\nend\n",
        // Block-bound Hash mutated by `[]=` under `if`.
        b"def f(xs)\n  xs.each do |u|\n    h = {a: 1}\n    if u\n      h[:b] = 2\n    end\n    h.frobnicate_zzz\n  end\nend\n",
        // The gitlab `schema_checker` shape — `[]=` on a block-bound
        // literal under `if`, then a use inside the same block.
        b"def f(es)\n  es.map do |entry|\n    base_entry = {name: entry}\n    base_entry[:details] = entry.to_s if entry\n    base_entry.frobnicate_zzz\n  end\nend\n",
        // `case`/`when` on a block-bound local.
        b"def f(xs)\n  xs.each do |u|\n    a = []\n    case u when 1 then a << u end\n    a.frobnicate_zzz\n  end\nend\n",
        // A `loop`'s own scope is a block env too: the `a.push(2) if xs`
        // mutation is bound-local to it.
        b"def f(xs)\n  loop do\n    a = [1]\n    a.push(2) if xs\n    a.frobnicate_zzz\n    break\n  end\nend\n",
    ] {
        assert_eq!(snap(src, "frobnicate_zzz"), None, "{src:?}");
    }
}

/// The same rows still FIRE when the block-bound mutation is unconditional
/// — the union member growth is not suppressed, the join just sees the
/// change. Must-still-fire control for the dirty-key tracking.
#[test]
fn coll_block_bound_mutation_unconditional_fires() {
    assert_eq!(
        snap(
            b"def f(xs)\n  xs.each do |u|\n    args = [1, 2]\n    args << u\n    args.frobnicate_zzz\n  end\nend\n",
            "frobnicate_zzz",
        ),
        Some("Array"),
    );
}
