//! The single converged walk (ADR-0005): `analyze*` builds the typer and the
//! envs once and runs every rule pass over the file.

use rigor_index::CoreIndex;
use rigor_infer::Typer;
use rigor_parse::{LoweredAst, Node};
use rigor_types::Interner;

use crate::{
    arg_is_pure_nil, check_always_raises, check_always_truthy, check_argument_type_mismatch,
    check_call, check_collection_call, check_narrowed_call, check_nil_receiver,
    check_override_visibility, check_unreachable_branch, check_wrong_arity, dead_assignments_in_def,
    duplicate_hash_key_diagnostics, ivar_write_mismatch_diagnostics, qualified_class_names,
    DeadAssignmentIndex,
    raise_non_exception_diagnostics, return_in_ensure_diagnostics, unresolved_toplevel_diagnostics,
    Diagnostic, KeyedDiagnostic, ScopedEnv,
};

// ---------------------------------------------------------------------------
// analyze()
// ---------------------------------------------------------------------------

/// Analyze a lowered AST and return all diagnostics, in source order.
///
/// This is the single converged walk (ADR-0005): it builds the top-level type
/// environment once, then visits every node, applying every call rule
/// (`call.undefined-method`, `call.wrong-arity`, `call.possible-nil-receiver`)
/// in the SAME pass. At most one diagnostic is emitted per call site, matching
/// the reference's one-diagnostic-per-offending-call discipline.
pub fn analyze(ast: &LoweredAst, interner: &mut Interner, index: &CoreIndex) -> Vec<Diagnostic> {
    // Single-file API: build a per-file source index then delegate. Preserves the
    // existing signature + tests. The project pass (the CLI) builds ONE
    // project-wide source over all files and calls `analyze_with_source` directly.
    let source = rigor_infer::SourceIndex::build(ast, index);
    analyze_with_source(ast, interner, index, &source)
}

/// Analyze a lowered AST against an EXTERNALLY-built [`SourceIndex`] — the
/// project-wide variant the CLI builds once over every file. Splitting this out
/// lets the bare-constant singleton gate (`!source.knows_class(name)`) see class
/// names defined in OTHER files, so a project model referenced in a file that
/// does not define it (`Group.where(...)`) is never singleton-typed and stays
/// silent (the cross-file zero-FP keystone).
pub fn analyze_with_source(
    ast: &LoweredAst,
    interner: &mut Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
) -> Vec<Diagnostic> {
    analyze_with_source_and_folder(ast, interner, index, source, None)
}

/// As [`analyze_with_source`], plus the optional ADR-0008 real-Ruby folder for
/// sidecar-routed constant folds (full-fidelity mode). `folder = None` is
/// byte-identical to [`analyze_with_source`] (the sound subset). The folder must
/// be `Sync` — one instance is shared across the file-parallel analysis.
pub fn analyze_with_source_and_folder(
    ast: &LoweredAst,
    interner: &mut Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    folder: Option<&(dyn rigor_infer::RubyFolder + Sync)>,
) -> Vec<Diagnostic> {
    // A typer over the real RBS index AND the (project-wide) source index, so
    // `X.new` types to an instance and a bare constant `X` types to its class
    // object (`Singleton(X)`) for class-method witnessing. The source index also
    // drives RETURN-TYPE inference for chaining. The folder (if wired) lets a
    // sidecar-foldable literal call the Rust core declined resolve to a `Constant`.
    // C1: attach the current file's lexical class/module scopes so the typer's
    // `ConstantRead` arm resolves each use site's lexical prefix (span
    // containment) and applies the precise constant-shadow gate.
    let scopes = rigor_infer::lexical_scopes(ast);
    let typer = Typer::with_source_and_folder(index, source, folder)
        .with_lexical_scopes(&scopes)
        .with_file_key(ast.file_key());
    let env = ScopedEnv::build(&typer, ast, interner);
    // The refinement declines (ADR-121 WD7, rigor-rs#446). Computed here
    // because `call.argument-type-mismatch`'s interface rule asks
    // `call.undefined-method`'s question of a synthetic call site and must
    // apply the same post-pass declines (issue #1522).
    let regions = refinement_regions(ast, source, index, &scopes);
    // ADR-0047 S14: the class-narrowing and collection-shape readers now use
    // the evaluator's Scope table directly; their transitional env walkers
    // are gone. The earlier nilable/always-truthy readers retain their dark
    // comparison path while their switch remains available.
    let rigor_infer::ScopeReadings {
        always_truthy_types,
        nil_receiver_arms,
        class_narrowing,
        collection_shapes,
    } = rigor_infer::scope_readings_with_flow(ast, &typer, interner, env.check_flow());
    // ADR-0038 Slice 1: the per-call nil-receiver snapshot map (call node id ->
    // non-nil core arm), computed ONCE over the whole program via the threaded
    // flow-eval. `check_nil_receiver` fires from it (block / top-level scopes,
    // not only inside a named `def`).
    let nil_snaps = if rigor_infer::SCOPE_READERS_SWITCH_DEFAULT {
        nil_receiver_arms
    } else {
        typer.nilable_receiver_snapshots(ast, interner)
    };
    // Class-narrowing snapshot map (census mechanism 1): call node id -> class
    // name `C` the receiver local was `is_a?`/`case-when` narrowed to (from
    // `Dynamic`/`Top` only). `check_narrowed_call` fires `call.undefined-method`
    // from it — and ONLY that rule (spec pitfall 7: a narrowed receiver must not
    // become witnessable by wrong-arity/ATM in this slice).
    // …and, from the SAME pass, the disjoint-guard suppression set: call node
    // ids whose bare-local receiver the reference collapsed to `Bot`
    // (docs/notes/20260808-disjoint-guard-suppression.md). `Bot` has no dispatch
    // surface, so the reference emits NOTHING at those sites — measured across
    // `undefined-method`, `wrong-arity` and `argument-type-mismatch` — and the
    // whole call site is skipped rather than one rule.
    let class_snaps = class_narrowing.calls;
    let mut dead_calls = class_narrowing.dead;
    // Upstream `1be2fd0b`: a constant receiver under a guard on the same
    // constant, and any receiver under its own `respond_to?(:m)` guard, may
    // read a narrowed (often `Dynamic[top]`) binding on the reference where
    // the port still holds the unguarded carrier — skipped the same way.
    dead_calls.extend(typer.guard_suppressed_calls(ast, interner));
    // Collection-shape snapshot map (collection-shape slice, stage 1): call node
    // id -> "Array"/"Hash", the class a bare-local receiver's collection carrier
    // (literal seed, mutator-widened kept nominal, or tier-folded chain result)
    // dispatches on. `check_collection_call` fires `call.undefined-method` from
    // it — and ONLY that rule, same envelope as the class-narrowing map.
    let coll_snaps = collection_shapes;

    // rigor-rs#328 — the reference emits each file's diagnostics grouped by
    // RULE STAGE, not positionally: the converged walk's per-node rows first
    // (in pre-order VISIT order — a parent node's diagnostics precede every
    // descendant's — with each node's rules in its fixed emission-array
    // order), then each collector's results in
    // `COLLECTOR_DIAGNOSTIC_BUILDERS` order (`value-use-void` →
    // `always-truthy` → `unreachable-clause` → `shadowed-rescue` →
    // `ivar-write` → `dead-assignment` → `duplicate-hash-key` →
    // `return-in-ensure`), then the `suppression.*` marker rows (appended by
    // the caller before `filter_suppressed`). Every pass below queues its
    // rows keyed by the OWNING node's span and the rule's slot in the
    // reference's per-node emission array; `drain_ordered` stable-sorts a
    // stage into `out`.
    let mut main_rows: Vec<KeyedDiagnostic> = Vec::new();
    let mut truthy_rows: Vec<KeyedDiagnostic> = Vec::new();
    let mut dead_rows: Vec<KeyedDiagnostic> = Vec::new();
    let mut dup_key_rows: Vec<KeyedDiagnostic> = Vec::new();
    let mut ensure_rows: Vec<KeyedDiagnostic> = Vec::new();
    let mut out = Vec::new();

    // Visit nodes in id order, which is source-discovery order, so diagnostics
    // come out deterministically (ADR-0020 determinism).
    let calls: Vec<_> = ast
        .iter()
        .filter_map(|(id, node)| match node {
            Node::Call {
                receiver: Some(recv),
                method,
                args,
                block_body,
                message_span,
                safe_nav,
                args_all_plain,
                args_plain_positional,
                ..
            } => Some((
                id,
                *recv,
                method.clone(),
                args.clone(),
                !block_body.is_empty(),
                *message_span,
                *safe_nav,
                *args_all_plain,
                *args_plain_positional,
            )),
            _ => None,
        })
        .collect();

    for (call_id, recv, method, args, has_block, message_span, safe_nav, args_all_plain, args_plain_positional) in calls {
        // DEAD RECEIVER (disjoint-guard suppression): the reference's guarded
        // scope binds this receiver to `Bot`, which responds to no method and
        // carries no signature, so no receiver-driven rule of the reference can
        // fire here — `undefined-method`, `wrong-arity` and
        // `argument-type-mismatch` are each measured silent inside the branch
        // while an unguarded control fires. Skipping the whole site (including
        // the independent argument-type axis below) is what the oracle shows;
        // calls whose receiver is a DIFFERENT local, and a call nested in this
        // one's ARGUMENTS, keep their own node ids and are untouched (probes
        // `scope_other_local`, `nest_arg_other`).
        if dead_calls.contains(&call_id) {
            continue;
        }
        // Rule precedence at one call site (avoid double-emit):
        //   1. undefined-method  (method absent on the receiver class, incl. nil)
        //   2. wrong-arity       (method present but arg count out of envelope)
        //   3. possible-nil-receiver (union receiver with a nil arm)
        // The reference emits exactly one of these per call; we mirror that by
        // returning the first that fires.
        // Ruby method bodies are independent local scopes, so a use site inside a
        // `def` never reads the file's top-level locals (`ScopedEnv::at`);
        // at file scope the env replays to the call's entry scope — the
        // reference's `OperandWalk` index (rigor-rs#136) — and a local a
        // literal block/lambda binds reads `Dynamic[top]` inside its body
        // (rigor-rs#137 — the closure shadow boundary, on top of the
        // resolved env).
        let scoped = &env;
        let gate_env = env.gate_at(message_span);
        let site_env = env.at(ast, &typer, message_span, call_id, interner);
        let env = site_env.as_ref();
        // `nil&.m` never dispatches: the reference's `safe_navigation_receiver`
        // turns a receiver that is exactly nil into `bot` for undefined-method.
        // A `T | nil` union still flows through unchanged, as it does there.
        let nil_skip = safe_nav && {
            let recv_ty = typer.type_of(ast, recv, env, interner);
            arg_is_pure_nil(interner, index, typer.source(), recv_ty)
        };
        // Upstream #1961/#2036 — a receiver reading a local a `when` test
        // wrote reads `Dynamic[top]` in the port
        // (`ScopedEnv::case_widened_names`). The snapshot rules below witness
        // from passes that never saw that widening (a Dynamic carrier OPENS
        // their gates), so they stand down on such a receiver.
        let case_widened = scoped.case_widened_names(message_span);
        let snap_skip = !case_widened.is_empty() && {
            let rspan = ast.get(recv).span();
            ast.iter().any(|(_, n)| {
                matches!(n, Node::LocalVariableRead { name, span }
                    if crate::span_within(*span, rspan) && case_widened.contains(&name.as_str()))
            })
        };
        // Upstream v0.4.5 (#2086 / issue #1722, `singleton_local_def?`): a
        // local whose object this scope gives singleton methods (`def o.m`,
        // `o.extend(M)`, `class << o`, …) declines `call.undefined-method`.
        let singleton_local = match ast.get(recv) {
            Node::LocalVariableRead { name, .. } => ast.ancestry_facts().singleton_locals.holds(
                name,
                &method,
                ast.get(call_id).span().0,
            ),
            _ => false,
        };
        let diag = (!nil_skip && !singleton_local)
            .then(|| {
                check_call(
                    ast, recv, &method, message_span, safe_nav, env, &typer, interner, index,
                )
            })
            .flatten()
            .or_else(|| {
                if snap_skip || singleton_local {
                    return None;
                }
                check_narrowed_call(
                    call_id, ast, recv, &method, message_span, safe_nav, gate_env, &typer,
                    interner, index, &class_snaps,
                )
            })
            .or_else(|| {
                // The collection gate reads `env` (the widened check env), not
                // `gate_env`: a local a receiver MUTATION widened to `Dynamic`
                // in the check env (`a << 1` inside an `if`) must still reach
                // the snapshot — the snap itself is the witness that the coll
                // pass saw the carrier converge, exactly the reference's
                // union-then-rejoin on both edges (rigor-rs#139). `gate_env`'s
                // unwidened bindings stay for the narrowing rule, whose snaps
                // replace a Dynamic carrier rather than witness a concrete one.
                if snap_skip || singleton_local {
                    return None;
                }
                check_collection_call(
                    call_id, ast, recv, &method, message_span, safe_nav, env, &typer,
                    interner, index, &coll_snaps,
                )
            })
            .or_else(|| {
                check_wrong_arity(
                    ast, recv, &method, &args, args_plain_positional, has_block, message_span,
                    env, &typer, interner, index,
                )
            })
            .or_else(|| {
                if snap_skip {
                    return None;
                }
                check_nil_receiver(call_id, &method, message_span, safe_nav, &nil_snaps, index)
            })
            .or_else(|| {
                check_always_raises(
                    ast, call_id, recv, &method, &args, has_block, message_span, env, &typer,
                    interner, index,
                )
            });
        let call_span = ast.get(call_id).span();
        if let Some(diag) = diag {
            main_rows.push((call_span, call_rule_slot(diag.rule_id), diag));
        }

        // `call.argument-type-mismatch` is an INDEPENDENT axis (argument types),
        // NOT part of the one-per-site validity precedence above: the reference
        // emits it ALONGSIDE `call.wrong-arity` at the same call site (a bad-arity
        // AND wrong-typed-first-arg call yields both). Its own gate keeps it off
        // sites the undefined-method rule owns (it requires the method to be
        // RBS-known on the receiver). In the reference's per-node array it sits
        // AFTER wrong-arity but BEFORE nil-receiver / always-raises — its slot
        // (3) orders the pair where a late-slot winner fires alongside it.
        if let Some(diag) = check_argument_type_mismatch(
            ast,
            recv,
            &method,
            &args,
            args_all_plain,
            message_span,
            scoped,
            &typer,
            interner,
            index,
            &regions,
        ) {
            main_rows.push((call_span, 3, diag));
        }
    }

    // Second pass — `flow.dead-assignment` (ADR-0030). A pure AST/structural
    // check, independent of the typer/index above: it walks each NAMED method
    // body and fires on a plain local write never read in that body. Mirrors the
    // reference `DeadAssignmentCollector` exactly (see `dead_assignments_in_def`).
    // Every NAMED `def` — top-level, class/module body, or nested — lowers to a
    // `Node::Definition { name: Some(..) }` in the arena (a class's direct `def`s
    // are lowered statements, not synthetic copies), so iterating the arena hits
    // each method body EXACTLY ONCE, matching the reference's full DFS over every
    // `DefNode`. A name-less Definition (`class << self`) is skipped — the
    // reference fires only inside named `DefNode`s. The `MethodBody` harvest on
    // ClassDef/ModuleDef is a duplicate VIEW of these same defs (for tier-4b
    // return inference); we deliberately do NOT walk it here, to avoid a double
    // emit.
    let dead_index = DeadAssignmentIndex::build(ast);
    for (def_id, node) in ast.iter() {
        if let Node::Definition {
            name: Some(def_name),
            body,
            span,
            param_span,
            ..
        } = node
        {
            dead_assignments_in_def(
                ast,
                &dead_index,
                def_id,
                def_name,
                body,
                *span,
                *param_span,
                &mut dead_rows,
            );
        }
    }

    // Third pass — `def.override-visibility-reduced` (ADR-35 slice 1). A purely
    // STRUCTURAL def-family check: iterate every `ClassDef`/`ModuleDef`, and for
    // each instance method in its discovered visibility table, fire iff the
    // override strictly REDUCES the visibility of the nearest project ancestor
    // method it overrides. The override span is the method-NAME token of the
    // matching `Definition` in the class body. The OVERRIDING class is identified
    // by its FULLY LEXICALLY-QUALIFIED name (so the project-wide qualified
    // override index resolves its ancestors precisely — the zero-FP keystone).
    // See `check_override_visibility` for the full gate.
    let qualified_names = qualified_class_names(ast);
    // A same-file reopening of the overriding class can re-mark a method's
    // visibility (`class S; public :foo; end`), and the per-body table does not
    // see it. The reference is silent there, so a method that another body of the
    // same class records, or any body that runs a visibility modifier, declines.
    let reopened_touches = |class_id, qualified: &String, method: &str| {
        ast.iter().any(|(other_id, other)| {
            if other_id == class_id || qualified_names.get(&other_id) != Some(qualified) {
                return false;
            }
            let (Node::ClassDef { body, method_visibilities, .. }
            | Node::ModuleDef { body, method_visibilities, .. }) = other
            else {
                return false;
            };
            method_visibilities.iter().any(|(m, _)| m == method)
                || body.iter().any(|&c| {
                    matches!(ast.get(c), Node::Call { receiver: None, method, .. }
                        if matches!(method.as_str(),
                            "private" | "protected" | "public" | "module_function"))
                })
        })
    };
    for (class_id, node) in ast.iter() {
        let (body, method_visibilities) = match node {
            Node::ClassDef { name, body, method_visibilities, .. }
            | Node::ModuleDef { name, body, method_visibilities, .. }
                if !name.is_empty() =>
            {
                (body, method_visibilities)
            }
            _ => continue,
        };
        let Some(qualified) = qualified_names.get(&class_id) else {
            continue; // un-namable ⇒ skip.
        };
        // Iterate the class body's DIRECT named `Definition` children (the
        // overriding defs), anchoring on each one's name token, plus the defs a
        // direct receiverless `private` / `protected` / `public` call wraps
        // (`private def foo`, which the table records at the call's visibility
        // since v0.4.4, #1819). A def's recorded visibility comes from the
        // per-node table (by name).
        let defs = body.iter().flat_map(|&child_id| match ast.get(child_id) {
            Node::Call { receiver: None, method, args, .. }
                if matches!(method.as_str(), "private" | "protected" | "public") =>
            {
                args.clone()
            }
            _ => vec![child_id],
        });
        for child_id in defs {
            let Node::Definition {
                name: Some(method),
                name_span: Some(name_span),
                ..
            } = ast.get(child_id)
            else {
                continue;
            };
            let Some(override_vis) = method_visibilities
                .iter()
                .find(|(m, _)| m == method)
                .map(|(_, v)| *v)
            else {
                continue; // not in the table (singleton / untracked) ⇒ silent.
            };
            if reopened_touches(class_id, qualified, method) {
                continue;
            }
            // Upstream v0.4.6 (#2237 / issue #2013): a `define_method` or an
            // alias of the name (later, conditional, or in a sibling file)
            // contests the slot, which proves no reduction.
            let owner_segment = qualified.rsplit("::").next().unwrap_or(qualified);
            if source.visibility_replaced(owner_segment, method) {
                continue;
            }
            // Upstream #1569 (`module_function_def?`): a module function's
            // instance copy is private because `module_function` made it so,
            // and the reference does not report that reduction. A bare
            // `module_function` anywhere earlier in the body (resets
            // ignored — the decline side), one wrapping this def, or a
            // later one naming it, declines.
            let def_start = ast.get(child_id).span().0;
            let class_span = node.span();
            let module_function_def = ast.iter().any(|(_, n)| {
                let Node::Call { receiver: None, method: m, args, span, .. } = n else {
                    return false;
                };
                if m != "module_function" || !crate::span_within(*span, class_span) {
                    return false;
                }
                (args.is_empty() && span.0 < def_start)
                    || args.contains(&child_id)
                    || (span.0 > def_start
                        && args.iter().any(|&a| matches!(ast.get(a),
                            Node::SymbolLit { value, .. } | Node::StringLit { value, .. }
                                if value == method)))
            });
            if module_function_def {
                continue;
            }
            // The reference fires this on the `DefNode` VISIT — the queue key
            // is the def's own span, and slot 1 is its place in the def-node
            // emission array (after `return-type-mismatch`, which is unported).
            if let Some(diag) =
                check_override_visibility(source, index, qualified, method, override_vis, *name_span)
            {
                main_rows.push((ast.get(child_id).span(), 1, diag));
            }
        }
    }

    // Fourth pass — `flow.unreachable-branch` (ADR-0030). A purely SYNTACTIC,
    // AST/structural check, independent of the typer/index above: it walks every
    // `Node::If` (`if`/`unless`/ternary — Prism parses a ternary as an IfNode too)
    // and fires iff the predicate is a LITERAL node and the resulting dead branch
    // is non-empty. The keyword-inversion (read from `is_unless`) decides which
    // branch is dead, so the diagnostic anchors on the DEAD branch — never on live
    // code. Mirrors the reference's `unreachable_branch_diagnostic`. Iterating the
    // arena hits every `if`/`unless` exactly once (each lowers to one Node::If).
    for (_id, node) in ast.iter() {
        if let Node::If {
            predicate,
            then_body,
            else_body,
            is_unless,
            ..
        } = node
        {
            // The reference fires this on the `IfNode`/`UnlessNode` VISIT, so
            // the row precedes every diagnostic the dead arm's own nodes emit
            // even though it anchors inside the arm — keyed by the if's span.
            if let Some(diag) =
                check_unreachable_branch(ast, *predicate, then_body, else_body, *is_unless)
            {
                main_rows.push((node.span(), 0, diag));
            }
        }
    }

    // Fifth pass — `flow.always-truthy-condition` (ADR-0022 first flow slice). The
    // inferred-constant counterpart to the syntactic `unreachable-branch`: a
    // predicate that the dominating flow scope folds to a `Type::Constant` (e.g.
    // `x = 5; if x`). `always_truthy_snapshots` runs ONE flow-sensitive
    // constant-propagation pass over the file and records, per non-loop/block
    // `if`/`unless`, the predicate's folded type under branch-joined bindings —
    // a strict under-approximation of the reference folder (zero-FP keystone).
    // The rule then applies the reference's remaining skip envelope (syntactic
    // literal → owned by unreachable-branch; defensive predicate call) and fires
    // when the snapshot is a constant. Loop/block suppression is already baked in
    // (those predicates are absent from the snapshot map).
    let truthy_snapshots = if rigor_infer::SCOPE_READERS_SWITCH_DEFAULT {
        always_truthy_types
    } else {
        typer.always_truthy_snapshots(ast, interner)
    };
    for (id, node) in ast.iter() {
        if let Node::If { predicate, .. } = node {
            // Upstream #2036: a `when` test that writes a local is evaluated in
            // order, so the snapshot's pre-`case` binding is stale for a
            // predicate after it. Decline on a predicate that reads such a local.
            let pspan = ast.get(*predicate).span();
            let widened = env.case_widened_names(pspan);
            if !widened.is_empty()
                && ast.iter().any(|(_, n)| {
                    matches!(n, Node::LocalVariableRead { name, span }
                        if crate::span_within(*span, pspan) && widened.contains(&name.as_str()))
                })
            {
                continue;
            }
            // `AlwaysTruthyConditionCollector` results come out in `IfNode`
            // visit order — keyed by the if's span.
            if let Some(diag) =
                check_always_truthy(ast, id, *predicate, &truthy_snapshots, interner)
            {
                truthy_rows.push((node.span(), 0, diag));
            }
        }
    }

    // Sixth pass — `call.unresolved-toplevel` (ref ADR-34). An implicit-self call
    // (`receiver: None`) at TOPLEVEL scope whose name resolves against NEITHER the
    // `Object`/`Kernel` instance surface NOR a same-file toplevel `def`. Toplevel
    // = the call's span is not contained in any `def`/`class`/`module` span
    // (span-containment, orphan-proof; ADR-24 leniency keeps in-body implicit-self
    // calls silent). See `check_unresolved_toplevel` for the gate.
    unresolved_toplevel_diagnostics(ast, index, source, &mut main_rows);

    // Seventh pass — `call.raise-non-exception` (v0.3.0). Its OWN walk over
    // receiver-None `raise`/`fail` calls (the main call walk is receiver-Some
    // only) — NOT toplevel-restricted, so it fires inside method bodies too. The
    // operand is typed through the shared typer; the verdict + FP gates
    // (project-class bail, module bail, duck `#exception`, redefinition, unknown
    // decline) mirror the reference exactly.
    raise_non_exception_diagnostics(ast, index, source, &typer, &env, interner, &mut main_rows);

    // Eighth pass — `flow.duplicate-hash-key` (v0.3.0). Purely syntactic: walk
    // every Hash literal's precomputed value-pinned key list and fire on a repeat.
    duplicate_hash_key_diagnostics(ast, &mut dup_key_rows);

    // Ninth pass — `flow.return-in-ensure` (v0.3.0). Purely syntactic with a
    // frame-aware envelope: walk every `begin/ensure`'s ensure body for `return`s.
    return_in_ensure_diagnostics(ast, &mut ensure_rows);

    // Tenth pass — `def.ivar-write-mismatch` (since 0.1.2). Groups each class's
    // instance-method `@x = value` writes by (qualified class, ivar) and fires
    // when a later write's concrete class differs from the canonical one. Types
    // each rvalue through the shared typer (empty local env) plus the rescue-bound
    // exception resolution (increment a); the `Integer()`/`Float()`/`String()`
    // NOMINAL fold (increment b) lives in the typer, so it flows through
    // `type_of` transparently here. Its rows are already in the reference's
    // group order, so they append as a plain stage.
    let mut ivar_rows = Vec::new();
    ivar_write_mismatch_diagnostics(ast, interner, index, source, &typer, &mut ivar_rows);

    // Assemble the reference's stage order (rigor-rs#328): the converged walk's
    // rows first, then each collector stage — `value-use-void` and
    // `shadowed-rescue` are produced by the CALLER and slot in via
    // `emission_stage`, so what leaves here is [main walk, always-truthy,
    // ivar-write, dead-assignment, duplicate-hash-key, return-in-ensure].
    drain_ordered(&mut main_rows, &mut out);
    drain_ordered(&mut truthy_rows, &mut out);
    out.append(&mut ivar_rows);
    drain_ordered(&mut dead_rows, &mut out);
    drain_ordered(&mut dup_key_rows, &mut out);
    drain_ordered(&mut ensure_rows, &mut out);

    // The refinement declines (ADR-121 WD7, rigor-rs#446). One pass now
    // carries all four activation shapes the reference walks
    // (`in_effect_refinements.rb`): a `using`/`refined` of an unreadable
    // module (opaque), a `using` whose module set the walk cannot expand
    // or a non-constant `using`/`refined` argument (`unknown_refinement`),
    // a `using`/`refined` of declared modules (include-expanded), and a
    // `refine` block's own activation — each over its lexical or literal
    // span. Name rules (`refined_method_in_effect?` readers) decline where
    // a module refining the name is in effect; the redefinition rules
    // (`refined_redefinition_in_effect?` — `call.wrong-arity` and
    // `call.argument-type-mismatch`) decline where the receiver's own
    // lookup cannot be proven to answer first
    // (`RefinedDispatch::OwnMethod`).
    if !regions.is_empty() {
        out.retain(|d| !refinement_declined(index, source, &regions, d));
    }

    // Upstream v0.4.2 (#1700/#1701): a `require "prime"` in any analysed file
    // loads the vendored prime signatures, which declare `Integer#prime?`,
    // `#prime_division`, `Integer.each_prime` and `.from_prime_division`. The
    // port does not vendor them (loading them unconditionally would fire where
    // the reference, without the require, stays lenient), so it declines
    // `call.undefined-method` on those names wherever the require exists.
    if source.requires_vendored_feature("prime") {
        out.retain(|d| {
            d.rule_id != crate::CALL_UNDEFINED_METHOD
                || !d.method_name.as_deref().is_some_and(|m| PRIME_INTEGER_METHODS.contains(&m))
        });
    }

    // Upstream v0.4.2 (#1706 / issue #1697): a module the project mixes into
    // `Object` gives every object its instance methods, so no receiver's
    // `call.undefined-method` can witness a name such a module declares (the
    // reference's `object_mixin_may_define?`, asked last in both the scalar and
    // the union rule). Applied once here over every undefined-method path; the
    // reference's "the receiver reaches `Object`" gate is not modelled, so a
    // `BasicObject` receiver declines too (a superset).
    out.retain(|d| {
        d.rule_id != crate::CALL_UNDEFINED_METHOD
            || !d
                .method_name
                .as_deref()
                .is_some_and(|m| source.object_mixin_may_define(index, m, true))
    });

    // Upstream v0.4.7 (ADR-127), PR #481 review: the port's callee floor
    // over-approximates the reference's, so a local it floors may keep a
    // precise binding on the reference. A value-dependent row whose
    // expression reads such a local (or one derived from it) could carry a
    // different receiver or fold than the reference's, so it declines
    // (`rigor_infer::floor_tainted_reads`).
    // rigor-rs#482: an arm the reference elides (its predicate folds) but
    // the port's syntax-level dead set keeps live. The reference evaluates
    // nothing inside it, so its own writes never reach its reads there
    // (`h = {format: "text"}; if h[:format] == "json"; z = nil; z.upcase;
    // end` is silent on the oracle); the port reads them. Every row inside
    // such an arm declines. The outer predicate's row and the arm's
    // liveness stay as they were.
    let typed_dead = typer.typed_only_dead_arms(ast, &truthy_snapshots, interner);
    if !typed_dead.is_empty() {
        out.retain(|d| !typed_dead.iter().any(|h| h.0 <= d.start_offset && d.start_offset < h.1));
    }

    let tainted = rigor_infer::floor_tainted_reads(ast, source);
    if !tainted.is_empty() {
        out.retain(|d| {
            use rigor_infer::TaintAnchor;
            let anchor = match d.rule_id {
                crate::CALL_UNDEFINED_METHOD | crate::CALL_WRONG_ARITY => {
                    TaintAnchor::ReceiverClass
                }
                crate::CALL_POSSIBLE_NIL_RECEIVER => TaintAnchor::Receiver,
                crate::CALL_ARGUMENT_TYPE_MISMATCH | crate::CALL_RAISE_NON_EXCEPTION => {
                    TaintAnchor::ReceiverAndArguments
                }
                crate::FLOW_ALWAYS_TRUTHY_CONDITION => TaintAnchor::Expression,
                _ => return true,
            };
            !rigor_infer::diagnostic_reads_floor_taint(ast, d.start_offset, anchor, &tainted)
        });
    }

    out
}

/// Stable-order a stage's queued rows by the reference's emission key — the
/// owning node's span start (its pre-order visit position: a parent's span
/// starts before every descendant's, and at an equal start the parent sorts
/// first by its larger end — `foo.bar.baz`'s outer call precedes `foo.bar`)
/// — then the rule's slot in the per-node emission array. Drain into `out`.
fn drain_ordered(rows: &mut Vec<KeyedDiagnostic>, out: &mut Vec<Diagnostic>) {
    rows.sort_by(|a, b| {
        (a.0 .0, std::cmp::Reverse(a.0 .1), a.1).cmp(&(b.0 .0, std::cmp::Reverse(b.0 .1), b.1))
    });
    out.extend(rows.drain(..).map(|row| row.2));
}

/// The slot a `call.*` rule holds in the reference's per-`CallNode` emission
/// array (`call_node_diagnostics`): undefined-method 0, unresolved-toplevel 1,
/// wrong-arity 2, argument-type-mismatch 3, possible-nil-receiver 4,
/// (dump/assert-type 5–6, unported), always-raises 7, raise-non-exception 8,
/// (visibility-mismatch 9, unported).
fn call_rule_slot(rule_id: &str) -> u8 {
    match rule_id {
        crate::CALL_UNRESOLVED_TOPLEVEL => 1,
        crate::CALL_WRONG_ARITY => 2,
        crate::CALL_ARGUMENT_TYPE_MISMATCH => 3,
        crate::CALL_POSSIBLE_NIL_RECEIVER => 4,
        crate::FLOW_ALWAYS_RAISES => 7,
        crate::CALL_RAISE_NON_EXCEPTION => 8,
        _ => 0,
    }
}

/// The `Integer` methods the vendored prime signatures (`integer-extension.rbs`)
/// declare, instance and singleton.
pub(crate) const PRIME_INTEGER_METHODS: &[&str] =
    &["prime?", "prime_division", "each_prime", "from_prime_division"];

/// The rules the reference withholds where an unreadable refinement is in
/// effect (ADR-121 WD7): every reader of `refined_method_in_effect?` /
/// `refined_redefinition_in_effect?` / `opaque_refinement_in_effect?` the port
/// carries.
const REFINEMENT_DECLINED_RULES: &[&str] = &[
    crate::CALL_UNDEFINED_METHOD,
    crate::CALL_UNRESOLVED_TOPLEVEL,
    crate::CALL_POSSIBLE_NIL_RECEIVER,
    crate::CALL_WRONG_ARITY,
    crate::CALL_ARGUMENT_TYPE_MISMATCH,
    crate::FLOW_ALWAYS_RAISES,
];

/// One refinement activation region — the four kinds
/// `in_effect_refinements.rb` records, each carrying what the decline
/// questions need of it.
pub(crate) enum RefineRegion {
    /// `opaque_in?` — an unreadable module is in effect: a `using` of a
    /// name neither the project nor core/stdlib declares, a `.refined`
    /// argument of the same kind, an expansion that met one, a `refine`
    /// block whose charged owner is the wildcard, or the project-wide
    /// `{*:{*:[*]}}` row making every module opaque. Declines every
    /// [`REFINEMENT_DECLINED_RULES`] diagnostic inside it.
    Opaque,
    /// `UNKNOWN` — `unknown_refinement` sits in the in-effect list: a
    /// non-constant `using`/`refined` argument or an expansion the chain
    /// walk could not finish. Declines the redefinition rules outright
    /// and the call-name rules wherever
    /// [`rigor_infer::SourceIndex::refining_modules`] answers.
    Unknown,
    /// A resolved module set — `using`/`refined` of declared modules,
    /// include-closure expanded. Name rules decline where a module
    /// refining the name meets the set; the redefinition rules ask
    /// [`rigor_infer::SourceIndex::own_method_answers`] over the set's
    /// rows for the name.
    Modules(Vec<String>),
    /// A `refine` block's own activation, charged to `module`: the block
    /// is covered, so `refinement_active?` answers true — the name rules
    /// decline wherever `refining_modules` answers at all, and the
    /// redefinition rules ask `own_method_answers` over `module`'s rows.
    RefineBlock(String),
}

/// The name rules — `refined_method_in_effect?` readers — and the fixed
/// receiver class each asks with when the diagnostic carries none.
fn name_rule_class(d: &Diagnostic) -> Option<Vec<(String, bool)>> {
    match d.rule_id {
        crate::CALL_UNRESOLVED_TOPLEVEL => Some(vec![("Object".to_string(), false)]),
        crate::CALL_POSSIBLE_NIL_RECEIVER => Some(vec![("NilClass".to_string(), false)]),
        crate::FLOW_ALWAYS_RAISES => Some(vec![("Integer".to_string(), false)]),
        crate::CALL_UNDEFINED_METHOD => {
            Some(receiver_arms(d))
        }
        _ => None,
    }
}

/// `d.receiver_classes` as `(class, singleton?)` pairs.
fn receiver_arms(d: &Diagnostic) -> Vec<(String, bool)> {
    d.receiver_classes
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|c| match c.strip_prefix("singleton(").and_then(|s| s.strip_suffix(')')) {
            Some(inner) => (inner.to_string(), true),
            None => (c.clone(), false),
        })
        .collect()
}

/// Whether the refinement regions covering `d`'s site decline it — the
/// `refined_method_in_effect?` / `refined_redefinition_in_effect?` reads.
pub(crate) fn refinement_declined(
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    regions: &[(usize, usize, RefineRegion)],
    d: &Diagnostic,
) -> bool {
    if !REFINEMENT_DECLINED_RULES.contains(&d.rule_id) {
        return false;
    }
    let Some(method) = d.method_name.as_deref() else {
        return false;
    };
    // The redefinition rules (`wrong-arity`, `argument-type-mismatch`) vs
    // the call-name readers. `argument-type-mismatch`'s singleton flag is
    // lost, so its receiver is read as instance — the decline direction.
    enum Ask<'a> {
        /// `refined_method_in_effect?` per receiver arm.
        Names(&'a [(String, bool)]),
        /// `refined_redefinition_in_effect?` on one receiver class.
        Redefinition(String),
    }
    let arms_storage;
    let ask = match d.rule_id {
        crate::CALL_WRONG_ARITY | crate::CALL_ARGUMENT_TYPE_MISMATCH => {
            let Some((class, _)) = receiver_arms(d).into_iter().next() else {
                return false;
            };
            Ask::Redefinition(class)
        }
        _ => {
            let Some(classes) = name_rule_class(d) else {
                return false;
            };
            arms_storage = classes;
            Ask::Names(&arms_storage)
        }
    };

    let module_set_opaque = |modules: &[String]| {
        source.refinement_global_wildcard()
            || modules.iter().any(|m| {
                source
                    .refinements_of(m)
                    .iter()
                    .any(|r| r.target.is_none() && r.names_wildcard)
            })
    };
    // `raw_targets` for the in-effect `modules` — the target spellings of
    // every row recording `method` (a wildcard/names-wildcard row's `*`
    // makes `own_method_answers` decline outright).
    let raw_targets = |modules: &[String]| -> Vec<String> {
        let mut targets = Vec::new();
        for m in modules {
            for r in source.refinements_of(m) {
                if r.names_wildcard || r.names.iter().any(|n| n == method) {
                    targets.push(r.target.clone().unwrap_or_else(|| "*".to_string()));
                }
            }
        }
        targets
    };

    regions
        .iter()
        .filter(|(start, end, _)| *start <= d.start_offset && d.start_offset < *end)
        .any(|(_, _, region)| match region {
            RefineRegion::Opaque => true,
            RefineRegion::Unknown => match &ask {
                Ask::Redefinition(_) => true,
                Ask::Names(classes) => classes.iter().any(|(class, singleton)| {
                    !source
                        .refining_modules(index, class, method, *singleton)
                        .is_empty()
                }),
            },
            RefineRegion::Modules(modules) => {
                if module_set_opaque(modules) {
                    return true;
                }
                match &ask {
                    Ask::Names(classes) => classes.iter().any(|(class, singleton)| {
                        source
                            .refining_modules(index, class, method, *singleton)
                            .iter()
                            .any(|m| modules.contains(m))
                    }),
                    Ask::Redefinition(class) => {
                        let raw = raw_targets(modules);
                        !raw.is_empty()
                            && !source.own_method_answers(index, class, method, &raw)
                    }
                }
            }
            RefineRegion::RefineBlock(owner) => {
                if module_set_opaque(std::slice::from_ref(owner)) {
                    return true;
                }
                match &ask {
                    // `refine_block && covers` — the block is active
                    // regardless of membership, so any refining module
                    // declines the name rules here.
                    Ask::Names(classes) => classes.iter().any(|(class, singleton)| {
                        !source
                            .refining_modules(index, class, method, *singleton)
                            .is_empty()
                    }),
                    Ask::Redefinition(class) => {
                        let raw = raw_targets(std::slice::from_ref(owner));
                        !raw.is_empty()
                            && !source.own_method_answers(index, class, method, &raw)
                    }
                }
            }
        })
}

/// The refinement activation regions of `ast` — the four kinds of
/// [`RefineRegion`], collected from `using` calls, `…refined(…)` chains
/// on proc literals, and the census walk's refine-block activations.
fn refinement_regions(
    ast: &LoweredAst,
    source: &rigor_infer::SourceIndex,
    index: &CoreIndex,
    scopes: &[(rigor_parse::Span, Vec<String>)],
) -> Vec<(usize, usize, RefineRegion)> {
    let file_end = ast.iter().map(|(_, n)| n.span().1).max().unwrap_or(0);
    let def_spans = rigor_infer::method_body_spans(ast);
    let in_def = |off: usize| def_spans.iter().any(|s| s.0 <= off && off < s.1);
    let enclosing = |span: rigor_parse::Span| -> (usize, &[String]) {
        scopes
            .iter()
            .filter(|(s, _)| s.0 <= span.0 && span.1 <= s.1)
            .min_by_key(|(s, _)| s.1 - s.0)
            .map(|(s, p)| (s.1, p.as_slice()))
            .unwrap_or((file_end, &[]))
    };
    let mut out: Vec<(usize, usize, RefineRegion)> = Vec::new();
    for (_, n) in ast.iter() {
        let Node::Call {
            receiver,
            method,
            args,
            ..
        } = n
        else {
            continue;
        };
        let span = n.span();
        let self_call = matches!(
            receiver.map(|r| ast.get(r)),
            None | Some(Node::SelfExpr { .. })
        );
        if method == "using" && self_call && args.len() == 1 && !in_def(span.0) {
            let (end, prefix) = enclosing(span);
            match ast.get(args[0]) {
                Node::ConstantRead {
                    name,
                    dynamic_base: false,
                    self_anchored: false,
                    rooted,
                    ..
                } => {
                    let raw = if *rooted {
                        format!("::{name}")
                    } else {
                        name.to_string()
                    };
                    match source.resolve_declared_constant_at(prefix, &raw) {
                        Some(module) => {
                            out.push((span.1, end, expansion_region(source, index, &module)));
                        }
                        // A core/stdlib module refines nothing the walk
                        // can see; its name still joins the in-effect
                        // list (an activated module is never opaque).
                        None if index.is_module(name)
                            || index.is_qualified_module(name)
                            || index.knows_class(name)
                            || index.knows_qualified_class(name) =>
                        {
                            out.push((
                                span.1,
                                end,
                                RefineRegion::Modules(vec![name.to_string()]),
                            ));
                        }
                        None => {
                            out.push((span.1, end, RefineRegion::Opaque));
                        }
                    }
                }
                Node::ConstantRead { .. } => {
                    // A `self::` / dynamic-base path names nothing — the
                    // unnameable spelling enters the list and is opaque.
                    out.push((span.1, end, RefineRegion::Opaque));
                }
                // A non-constant `using` argument records the
                // `unknown_refinement` activation — file-wide.
                _ => out.push((0, file_end, RefineRegion::Unknown)),
            }
            continue;
        }
        if method == "refined" {
            let Some(lit_span) = refined_literal_span(ast, *receiver) else {
                continue;
            };
            let (_, prefix) = enclosing(span);
            for &arg in args {
                match ast.get(arg) {
                    Node::ConstantRead {
                        name,
                        dynamic_base: false,
                        self_anchored: false,
                        rooted,
                        ..
                    } => {
                        let raw = if *rooted {
                            format!("::{name}")
                        } else {
                            name.to_string()
                        };
                        match source.resolve_declared_constant_at(prefix, &raw) {
                            Some(module) => {
                                out.push((
                                    lit_span.0,
                                    lit_span.1,
                                    expansion_region(source, index, &module),
                                ));
                            }
                            None if index.is_module(name)
                                || index.is_qualified_module(name)
                                || index.knows_class(name)
                                || index.knows_qualified_class(name) =>
                            {
                                out.push((
                                    lit_span.0,
                                    lit_span.1,
                                    RefineRegion::Modules(vec![name.to_string()]),
                                ));
                            }
                            None => {
                                out.push((lit_span.0, lit_span.1, RefineRegion::Opaque));
                            }
                        }
                    }
                    Node::ConstantRead { .. } => {
                        out.push((lit_span.0, lit_span.1, RefineRegion::Opaque));
                    }
                    _ => out.push((lit_span.0, lit_span.1, RefineRegion::Unknown)),
                }
            }
            continue;
        }
    }
    for (span, owner) in rigor_infer::scan_refinements(ast).block_regions {
        match owner {
            Some(module) => out.push((span.0, span.1, RefineRegion::RefineBlock(module))),
            // A wildcard-charged `refine` block is opaque inside itself.
            None => out.push((span.0, span.1, RefineRegion::Opaque)),
        }
    }
    out
}

/// `activated_modules`' outcome as a [`RefineRegion`].
fn expansion_region(
    source: &rigor_infer::SourceIndex,
    index: &CoreIndex,
    module: &str,
) -> RefineRegion {
    match source.expand_using(index, module) {
        rigor_infer::UsingExpansion::Modules(modules) => RefineRegion::Modules(modules),
        rigor_infer::UsingExpansion::Unknown => RefineRegion::Unknown,
        rigor_infer::UsingExpansion::Opaque => RefineRegion::Opaque,
    }
}

/// `ProcLiterals.refinable_literal?` + `chain` — the span a `.refined` /
/// `.dup` / `.clone` chain's literal base defines, when it is one: the
/// `proc { … }` / `lambda { … }` / `-> { … }` / `Proc.new { … }` block.
fn refined_literal_span(
    ast: &LoweredAst,
    receiver: Option<rigor_parse::NodeId>,
) -> Option<rigor_parse::Span> {
    let mut cur = receiver?;
    loop {
        match ast.get(cur) {
            Node::Call {
                receiver,
                method,
                args,
                block_span,
                ..
            } => match method.as_str() {
                "refined" => {
                    cur = (*receiver)?;
                }
                "dup" | "clone" if args.is_empty() && block_span.is_none() => {
                    cur = (*receiver)?;
                }
                "proc" | "lambda" if block_span.is_some() => {
                    let recv_ok = match receiver.map(|r| ast.get(r)) {
                        None => true,
                        Some(Node::ConstantRead { name, .. }) => name == "Kernel",
                        _ => false,
                    };
                    if recv_ok {
                        return Some(block_span.unwrap());
                    }
                    return None;
                }
                "new" if block_span.is_some() => {
                    if matches!(
                        receiver.map(|r| ast.get(r)),
                        Some(Node::ConstantRead { name, .. }) if name == "Proc"
                    ) {
                        return Some(block_span.unwrap());
                    }
                    return None;
                }
                _ => return None,
            },
            Node::Lambda { span, .. } => return Some(*span),
            _ => return None,
        }
    }
}
