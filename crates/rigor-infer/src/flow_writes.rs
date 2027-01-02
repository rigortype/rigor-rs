//! Flow writes: the span-keyed `(span, name)` tables of local rebinds and
//! in-place mutations that the flow passes widen by span containment
//! ([`collect_flow_writes`], [`toplevel_rebinds`], [`indexed_flow_writes`]),
//! the mutator-method tables behind them, and the env joins/widenings that
//! consume them.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::{Compound, IndexTargetKey, LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Interner, ShapeKey};

use crate::span_index::{SpanCover, SpanForest};
use crate::{SourceIndex, TypeEnv};

/// Whether `name` is REBOUND (not merely mutated) somewhere inside `span`.
pub(crate) fn rebound_within(
    rebinds: &[(rigor_parse::Span, String)],
    span: rigor_parse::Span,
    name: &str,
) -> bool {
    rebinds.iter().any(|(ws, n)| n == name && span.0 <= ws.0 && ws.1 <= span.1)
}

/// The smallest span covering every node in `ids`, or `None` when empty.
pub(crate) fn span_hull(ast: &LoweredAst, ids: &[NodeId]) -> Option<rigor_parse::Span> {
    let mut it = ids.iter().map(|&id| ast.get(id).span());
    let first = it.next()?;
    Some(it.fold(first, |acc, s| (acc.0.min(s.0), acc.1.max(s.1))))
}

// The `SHAPE_MUTATORS` name tables
// (`reference/rigor/lib/rigor/inference/mutation_widening.rb:85-110` plus
// `hash_lookup_mutation.rb:22` and `string_mutation.rb:25`) live in
// `rigor_parse::mutators`: the `OperandEffects.any?` gate the lowering now
// applies (rigor-rs#361) needs `is_shape_mutator` there, and `rigor-parse`
// cannot depend on this crate. Re-exported so the existing
// `crate::flow_writes::…` / `crate::{ARRAY_MUTATORS,…}` paths keep working.
pub(crate) use rigor_parse::mutators::{
    ARRAY_MUTATORS, HASH_LOOKUP_MUTATORS, HASH_MUTATORS, STRING_MUTATOR_EMPTY_PRESERVING,
    STRING_MUTATORS, is_content_mutator, is_shape_mutator,
};
// The derived `SHAPE_MUTATORS` union and `CENSUS_RECEIVER_RESULTS` projection
// from the generated object-effects tables (the reference's projections).
pub(crate) use rigor_parse::object_effects_tables::{
    SHAPE_MUTATORS as MUTATOR_METHODS,
};
use rigor_parse::object_effects_tables::{ARGUMENT_RESULTS, RECEIVER_RESULTS};

/// The REBIND half of [`collect_flow_writes`] — local assignments only, with the
/// in-place-mutation entries left out. The collection-shape pass needs the two
/// apart: a mutation KEEPS the nominal while a rebind kills it, and the merged
/// table cannot tell them apart.
pub(crate) fn collect_rebind_writes(ast: &LoweredAst) -> Vec<(rigor_parse::Span, String)> {
    let mut out: Vec<(NodeId, rigor_parse::Span, String)> = ast
        .iter()
        .flat_map(|(id, n)| match n {
            Node::LocalVariableWrite { name, span, .. }
            | Node::LocalVariableOpWrite { name, span, .. } => vec![(id, *span, name.clone())],
            Node::MultiWrite { targets, span, .. } => targets
                .bound_names()
                .into_iter()
                .map(|(name, _)| (id, *span, name))
                .collect(),
            Node::Loop { index, .. } => for_index_rebinds(index)
                .into_iter()
                .map(|(s, n)| (id, s, n))
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    drop_shadowed_writes(ast, &mut out);
    let mut out: Vec<(rigor_parse::Span, String)> =
        out.into_iter().map(|(_, s, n)| (s, n)).collect();
    drop_inert_writes(ast, &mut out);
    drop_blocked_writes(ast, &mut out);
    out
}

/// The `(name, span)` entries an `h[k]` index target contributes to a write
/// table — `h[k], z = …` stores through `[]=` on `h` (a mutation, NOT a rebind:
/// the receiver keeps its binding and widens its carrier, exactly as `h[k] = v`
/// does — `IndexWriteWidening` / `MutationWidening.widen_receiver_aliases`,
/// rigor-rs#134). Each entry is keyed by the TARGET's own span: it sits inside
/// the owning `MultiWrite` / `for` / `rescue` construct, so span-containment
/// widening in the enclosing flow constructs sees it. The stored `drop key`
/// is the narrowing-invalidation half — [`toplevel_mutations`] consumes it;
/// this rebind/mutation widening table does not.
fn index_target_writes(entries: rigor_parse::IndexWrites) -> Vec<(rigor_parse::Span, String)> {
    entries
        .into_iter()
        .map(|(name, span, _)| (span, name))
        .collect()
}

/// The [`ShapeKey`] half of a [`rigor_parse::IndexTargetKey`] — the literal
/// index a `h[k]` index-target `[]=` store addresses, for
/// [`crate::flow_eval::Typer::drop_indexed_mutation`] to drop exactly that
/// slot's record (rigor-rs#342).
pub(crate) fn index_target_drop_key(key: Option<IndexTargetKey>) -> Option<ShapeKey> {
    key.map(|k| match k {
        IndexTargetKey::Sym(s) => ShapeKey::Sym(s),
        IndexTargetKey::Str(s) => ShapeKey::Str(s),
        IndexTargetKey::BrokenStr(b) => ShapeKey::BrokenStr(b),
        IndexTargetKey::Int(i) => ShapeKey::Int(i),
    })
}

/// Drop every `(id, _, name)` write that sits inside a closure's shadow scope
/// and names a local the closure BINDS — it rebinds the closure's own
/// parameter/local, never the outer binding of the same name (rigor-rs#166 for
/// literal blocks; rigor-rs#137 extends the scope set with `block_params` and
/// the crossed-closure recovered children, [`closure_shadow_scopes`]).
fn drop_shadowed_writes(
    ast: &LoweredAst,
    writes: &mut Vec<(NodeId, rigor_parse::Span, String)>,
) {
    let shadow_scopes = closure_shadow_scopes(ast);
    writes.retain(|(id, _, name)| {
        !shadow_scopes.iter().any(|(descendants, bound)| {
            descendants.contains(id) && bound.contains(name)
        })
    });
}

/// A `for` index's bound names as rebind entries, each keyed by its own target
/// span — which lies inside the loop's span, so the loop widens them at its exit
/// exactly as it widens a body write (rigor-rs#151). The reference binds the
/// element type; widening is the FP-safe floor of that.
fn for_index_rebinds(index: &[(String, rigor_parse::Span)]) -> Vec<(rigor_parse::Span, String)> {
    index.iter().map(|(name, span)| (*span, name.clone())).collect()
}

/// Drop every write that sits inside a [`StatementsKind::Inert`] carrier (a
/// `defined?` operand, an `END` / `BEGIN` body): the reference never evaluates
/// it in sequence, so it neither binds nor widens (rigor-rs#153). With the
/// entry gone, the construct that holds it widens nothing for it.
///
/// [`StatementsKind::Inert`]: rigor_parse::StatementsKind::Inert
fn drop_inert_writes(ast: &LoweredAst, writes: &mut Vec<(rigor_parse::Span, String)>) {
    writes.retain(|(span, _)| !ast.in_inert_carrier(*span));
}

/// Drop every write that sits inside a `Recovered::blocked` position — the
/// wrapper-flattened never-bound sibling of [`drop_inert_writes`]: a
/// `when`/`in` condition under a rescue modifier, a dead arm, a `super`/
/// `yield` operand under a wrapper. The reference discards that position's
/// post-scope, so the write neither binds nor widens — `x = (case v when
/// (q = 1; Integer) then 1 end) rescue nil` must not rebind `q`
/// (rigor-rs#357).
fn drop_blocked_writes(ast: &LoweredAst, writes: &mut Vec<(rigor_parse::Span, String)>) {
    writes.retain(|(span, _)| !ast.in_blocked_carrier(*span));
}

/// In-place mutator methods that invalidate a value-pinned literal carrier
/// (`Tuple` / `HashShape` / a `Constant` String) bound to a local — the
/// generated `SHAPE_MUTATORS` union of `ARRAY_MUTATORS`, `HASH_MUTATORS`,
/// `HashLookupMutation::MUTATORS` and `StringMutation::MUTATORS`.
///
/// The String half is upstream's `StringMutation.widen_constant`, which the port
/// had never carried: `s = "ab"; s.upcase!; if s == "ab"` folded here and fired
/// `flow.always-truthy-condition` where the oracle widens `s` to `String`.
///
/// `HashLookupMutation::MUTATORS` (`default=` / `default_proc=` /
/// `compare_by_identity`) belongs here too: those calls rewrite the carrier's
/// extra-key policy rather than its pair set. `widen_mutated_binding` mirrors
/// `HashLookupMutation.widen_shape` — `default=` / `default_proc=` open the
/// shape in place (present keys keep their values), while an identity-stable
/// `compare_by_identity` changes nothing and answers `None` there.
/// Collect every flow-write `(span, name)` in the arena, once, for
/// span-containment widening in the flow passes. Orphan-proof: a write under a
/// lossily-lowered wrapper is still found by its span. Records two kinds:
///
/// - local-variable rebinds (`LocalVariableWrite`/`LocalVariableOpWrite`) — the
///   assignment invalidates the prior binding;
/// - **multi-write targets** (`a, (b, c), *rest = rhs`) — every local name the
///   destructure binds, keyed by the WHOLE multi-write span (the same
///   whole-statement key a single-target write uses). Before `Node::MultiWrite`
///   existed these names were absent from the arena entirely, so a multi-write
///   rebind never widened an earlier straight-line binding — a live
///   `flow.always-truthy-condition` false positive;
/// - **in-place content mutations** — a call `local.<mutator>(…)` whose receiver
///   is a bare local read and whose method is in [`MUTATOR_METHODS`], keyed by the
///   whole-call span. This is the port of the reference's `MutationWidening`
///   (`widen_after_call` + `widen_after_block`): the mutator forgets the literal
///   shape, so the containing flow construct widens `local` the same way a rebind
///   inside it would. `ast.iter()` already descends nested block/case bodies, so a
///   mutation deep inside an `each`/`case` is found and its span is contained by
///   the enclosing construct; a straight-line mutation is its own containing span
///   and widens through the catch-all/`If` arms;
/// - **index-target stores** — `h[k]` as a multi-assign target (`h[:a], z = 1, 2`),
///   `for` index (`for h[:k] in xs`) or `rescue` reference (`rescue => h[:e]`):
///   each stores through `[]=` on `h` (`IndexWriteWidening`, rigor-rs#134). Keyed
///   by the TARGET's span, so it widens inside whichever construct owns it.
///
/// The unfiltered mark list [`collect_flow_writes`] filters: every
/// `(node, span, local, scan_visible)` write/mutation in the file, in every
/// scope (def bodies and shadowed block scopes included). `scan_visible`
/// marks a CONTENT mutation the reference's writeback text scan
/// (`content_mutation_target` — a mutator `CallNode`, a compound index
/// write, or an `IndexTargetNode`) sees even inside a never-evaluated
/// operand of an iterated body (rigor-rs#312); rebinds are never
/// scan-visible.
fn raw_flow_writes(ast: &LoweredAst) -> Vec<(NodeId, rigor_parse::Span, String, bool)> {
    let mut out: Vec<(NodeId, rigor_parse::Span, String, bool)> = ast
        .iter()
        .flat_map(|(id, n)| match n {
            Node::LocalVariableWrite { name, span, .. }
            | Node::LocalVariableOpWrite { name, span, .. } => {
                vec![(id, *span, name.clone(), false)]
            }
            Node::MultiWrite { targets, span, .. } => {
                let mut entries: Vec<(NodeId, rigor_parse::Span, String, bool)> = targets
                    .bound_names()
                    .into_iter()
                    .map(|(name, _)| (id, *span, name, false))
                    .collect();
                // An `h[k]` target stores through `[]=` on `h` — a receiver
                // MUTATION at the target's span, not a rebind (rigor-rs#134).
                entries.extend(
                    index_target_writes(targets.index_writes())
                        .into_iter()
                        .map(|(s, n)| (id, s, n, true)),
                );
                entries
            }
            // A literal-target `send` (`f.send(:<<, 2)`, symbol or string)
            // is the mutator call it makes — upstream #2335 normalises it
            // before `widen_after_call`, so it marks the receiver exactly
            // as `f << 2` does.
            Node::Call {
                receiver: Some(r),
                method,
                span,
                ..
            } if MUTATOR_METHODS.contains(&method.as_str()) => {
                // `mutated_reads`: the receiver may be a selection or a
                // write, not only a bare read — `(c ? g : h) << 2` marks
                // both `g` and `h` (rigor-rs#603). A sigilled receiver
                // marks its name too (rigor-rs#891).
                let mut names = Vec::new();
                let _ = receiver_alias_locals(ast, *r, &mut names);
                sigilled_alias_targets(ast, *r, &mut names);
                names
                    .into_iter()
                    .map(|name| (id, *span, name, true))
                    .collect()
            }
            Node::Call {
                receiver: Some(r),
                span,
                ..
            } if literal_send_target(ast, n).is_some_and(|m| MUTATOR_METHODS.contains(&m.as_str())) =>
            {
                let mut names = Vec::new();
                let _ = receiver_alias_locals(ast, *r, &mut names);
                sigilled_alias_targets(ast, *r, &mut names);
                names
                    .into_iter()
                    .map(|name| (id, *span, name, true))
                    .collect()
            }
            // `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` — a compound index
            // write stores through `[]=` on its receiver, so a bare-local
            // receiver is a content mutation of the binding, keyed by the
            // whole-statement span exactly like the `[]=` `Call` arm. The
            // reference routes all three into `widen_for_mutator` /
            // `widen_receiver_aliases` with method `[]=` (`index_write_
            // widening.rb`, upstream #560).
            Node::IndexWrite { receiver: Some(r), span, .. } => {
                // `(c ? g : h)[k] ||= v` stores through `[]=` on whichever
                // arm the selection answered — `mutated_reads` marks both.
                let mut names = Vec::new();
                let _ = receiver_alias_locals(ast, *r, &mut names);
                sigilled_alias_targets(ast, *r, &mut names);
                names
                    .into_iter()
                    .map(|name| (id, *span, name, true))
                    .collect()
            }
            Node::Loop { index, index_writes, .. } => {
                let mut entries: Vec<(NodeId, rigor_parse::Span, String, bool)> =
                    for_index_rebinds(index)
                        .into_iter()
                        .map(|(s, n)| (id, s, n, false))
                        .collect();
                // `for h[:k] in xs` stores each element through `[]=` on `h`.
                entries.extend(
                    index_target_writes(index_writes.clone())
                        .into_iter()
                        .map(|(s, n)| (id, s, n, true)),
                );
                entries
            }
            // `rescue => h[:e]` stores the exception through `[]=` on `h`
            // (rigor-rs#134); `bound_name` stays out here — a method-level
            // `rescue => e` keeps folding on the reference too (see
            // `indexed_flow_writes`).
            Node::BeginRescue { clauses, .. } => clauses
                .iter()
                .flat_map(|c| index_target_writes(c.index_writes.clone()))
                .map(|(s, n)| (id, s, n, true))
                .collect(),
            // A pattern-binding marker's `names` are real local rebinds on
            // the oracle (`case v; in [s]; end`, `v => s`, `v in [s]`) —
            // counted so `widen_flow_writes` widens the rebound name like any
            // other write (rigor-rs#352 review). Not scan-visible.
            Node::UnmodeledWrite { span, names, .. } => names
                .iter()
                .map(|name| (id, *span, name.clone(), false))
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    // Upstream v0.4.6 (#2285, `DeepErasure.widen_element_aliases`): a block
    // call or `for` whose body mutates an element in place drops the shapes
    // its receiver's locals carry at every depth. Recorded as a content
    // mutation of each local, keyed by the whole call / loop span (the
    // reference widens on the scope AFTER the construct), so the binding
    // widens — coarser than `DeepErasure.widen`, never more diagnostics.
    let element_mutations = ast.element_mutations();
    if !element_mutations.is_empty() {
        for (id, n) in ast.iter() {
            let span = match n {
                Node::Call { span, .. } | Node::Loop { span, .. } => *span,
                _ => continue,
            };
            for (s, names) in element_mutations {
                if *s == span {
                    out.extend(names.iter().map(|name| (id, span, name.clone(), true)));
                }
            }
        }
    }
    out
}

/// The staleness map behind [`Typer::stale_local`]: per local, a rebind
/// count and the content-mutation mark spans (rigor-rs#499). Counted on the
/// RAW marks — a write a scope filter would drop still invalidates a fold
/// reading that name (a shadowed block's mutation lands on the captured
/// local the flat env pinned).
#[derive(Default)]
pub struct StaleLocals {
    rebinds: HashMap<String, u32>,
    mutation_spans: HashMap<String, Vec<rigor_parse::Span>>,
}

impl StaleLocals {
    /// `name` carries any content mutation OR a second rebind — the pinned
    /// literal a read's env kept can no longer be trusted.
    pub fn stale(&self, name: &str) -> bool {
        self.rebinds.get(name).is_some_and(|c| *c >= 2)
            || self.mutation_spans.contains_key(name)
    }

    /// [`Self::stale`] ignoring mutation marks AT `except` — the
    /// `current` read inside `s[9] ||= v` evaluates BEFORE its own
    /// statement mutates, so that statement's mark does not invalidate the
    /// pin it reads.
    pub fn stale_except(&self, name: &str, except: rigor_parse::Span) -> bool {
        self.rebinds.get(name).is_some_and(|c| *c >= 2)
            || self
                .mutation_spans
                .get(name)
                .is_some_and(|spans| spans.iter().any(|s| *s != except))
    }
}

/// The unfiltered staleness table — see [`StaleLocals`].
pub fn stale_local_names(ast: &LoweredAst) -> StaleLocals {
    let mut table = StaleLocals::default();
    for (_id, span, name, scan_visible) in raw_flow_writes(ast) {
        if scan_visible {
            table.mutation_spans.entry(name).or_default().push(span);
        } else {
            *table.rebinds.entry(name).or_insert(0) += 1;
        }
    }
    // Upstream #2677 — a copy `bound = source` may share one object, so a
    // content mutation through either name stales the other's literal
    // carrier, and the reach closes over chained copies (`a = b; b = c`
    // stale `a` on `c << x`). Every mutation mark propagates across the
    // copy links whose site may have run first ([`alias_floor_reaches`]),
    // to a fixpoint: the bare-receiver marks above, the element mutators
    // like `f[0] << 2` the named slot-mutation table names (`raw_flow_
    // writes` only marks bare-local receivers), and the unfiltered
    // `alias_mutations` (a block- or def-local's mutator can reach a
    // shared object upstream's `aliased_at` covers). A compound index
    // write's `[]=` mark (`non_floorable`) never propagates — upstream
    // triggers the floor on `CallNode` mutators and the plain store
    // only.
    //
    // rigor-rs#605: each origin mark's closure is one [`alias_reach`] walk
    // over the name-indexed links — the link test depends on the mark's
    // span alone, so the old links × marks fixpoint's answer is the
    // filtered component of each origin. The fixpoint also landed the mark
    // back on its origin through any passing link of the origin's own
    // (`f[0] << 2` with `g = f` stales `f` too); `origin_linked` keeps
    // that.
    let indexed = collect_indexed_flow(ast);
    if !indexed.alias_links.is_empty() {
        let mut origins: Vec<(rigor_parse::Span, String)> = Vec::new();
        for (name, spans) in &table.mutation_spans {
            for s in spans {
                origins.push((*s, name.clone()));
            }
        }
        for m in &indexed.slot_mutations {
            origins.push((m.span, m.name.clone()));
        }
        for m in &indexed.alias_mutations {
            origins.push((m.span, m.name.clone()));
        }
        let mut walked: HashSet<(rigor_parse::Span, String)> = HashSet::new();
        let mut landed: HashSet<(rigor_parse::Span, String)> = table
            .mutation_spans
            .iter()
            .flat_map(|(n, ss)| ss.iter().map(move |s| (*s, n.clone())))
            .collect();
        for (wspan, name) in origins {
            if indexed.non_floorable.contains(&wspan) || !walked.insert((wspan, name.clone())) {
                continue;
            }
            let (reached, origin_linked) = alias_reach(ast, &indexed, &name, wspan);
            let origin = origin_linked.then_some(name);
            for other in reached.into_iter().chain(origin) {
                if landed.insert((wspan, other.clone())) {
                    table.mutation_spans.entry(other).or_default().push(wspan);
                }
            }
        }
    }
    table
}

/// Whether a copy-link site at `lspan` may have run before a mutation at
/// `wspan`. Upstream compares the link's key — the write's HANDED-BY
/// offset (its own end, or its enclosing loop's start) — against the
/// call's `message_loc`: a copy inside the mutator's RECEIVER ran before
/// the message fired (`(g = f) << 2` floors `f` on the oracle), while one
/// inside a later argument did not. [`IndexedFlow::mutation_offsets`]
/// holds each mutator call's message start; a mark whose span has no
/// entry keeps the whole-span start. The iterated-body half is unchanged:
/// a copy inside an iterated body the mutation also sits in may have run
/// on an earlier pass. [`floor_alias_linked`] applies the same rule in
/// the check env.
pub(crate) fn alias_floor_reaches(
    ast: &LoweredAst,
    indexed: &IndexedFlow,
    lspan: rigor_parse::Span,
    wspan: rigor_parse::Span,
) -> bool {
    let woffset = indexed
        .mutation_offsets
        .get(&wspan)
        .copied()
        .unwrap_or(wspan.0);
    lspan.1 <= woffset
        || ast.iterated_body_spans().iter().any(|ib| {
            ib.0 <= lspan.0 && lspan.1 <= ib.1 && ib.0 <= wspan.0 && wspan.1 <= ib.1
        })
}

fn filtered_flow_writes(
    ast: &LoweredAst,
) -> Vec<(NodeId, rigor_parse::Span, String, bool)> {
    let mut out = raw_flow_writes(ast);
    // rigor-rs#409: a scan-visible mark inside a `while`/`until` body
    // survives a deeper shadow scope — see [`loop_body_spans`].
    let iterated_bodies = loop_body_spans(ast);
    let shadow_scopes = closure_shadow_scopes(ast);
    out.retain(|(id, w, name, scan)| {
        (*scan && iterated_bodies.iter().any(|s| s.0 <= w.0 && w.1 <= s.1))
            || !shadow_scopes.iter().any(|(descendants, bound)| {
                descendants.contains(id) && bound.contains(name)
            })
    });
    // The inert filter: a write inside a never-evaluated operand binds
    // nothing, so its mark always drops — EXCEPT a scan-visible content
    // mutation inside an ITERATED body's scanned operand, which the
    // reference's writeback applies anyway (rigor-rs#312). The blocked
    // filter is the same shape for `Recovered::blocked` positions (a
    // `when`/`in` condition under a rescue modifier, a dead arm — the
    // reference discards their post-scope, rigor-rs#357).
    out.retain(|(id, w, _, scan)| {
        // A NAMED `UnmodeledWrite` (pattern-binding locals) survives an inert
        // carrier only when that carrier is the `in` clause the marker itself
        // stands on — `in_outer_inert_carrier` — never a blocked carrier
        // (`case … in [s] rescue …` discards the scope, rigor-rs#357).
        let pattern_bind =
            matches!(ast.get(*id), Node::UnmodeledWrite { names, .. } if !names.is_empty());
        (!ast.in_inert_carrier(*w)
            || (*scan && ast.in_scanned_inert_carrier(*w))
            || (pattern_bind && !ast.in_outer_inert_carrier(*w)))
            && (!ast.in_blocked_carrier(*w)
                || (*scan && ast.in_iterative_blocked_carrier(*w)))
    });
    out
}

pub fn collect_flow_writes(ast: &LoweredAst) -> Vec<(rigor_parse::Span, String)> {
    filtered_flow_writes(ast)
        .into_iter()
        .map(|(_, s, n, _)| (s, n))
        .collect()
}

/// The in-place content-mutation half of [`collect_flow_writes`], with the
/// rebinds left out. The retry-edge table needs the distinction: a mutation
/// of the kill's own target can reach an object the kill's value aliases
/// across the re-evaluation (rigor-rs#1030), while a rebind cannot.
pub(crate) fn collect_content_mutations(ast: &LoweredAst) -> Vec<(rigor_parse::Span, String)> {
    filtered_flow_writes(ast)
        .into_iter()
        .filter(|(_, _, _, scan_visible)| *scan_visible)
        .map(|(_, s, n, _)| (s, n))
        .collect()
}

/// Every rebind of a TOP-LEVEL local, span-keyed for [`widen_flow_writes`]: a
/// plain, operator or multiple write, and a `rescue => e` binding, outside any
/// `def` / `class` / `module` body (each its own local scope). Unlike
/// [`collect_flow_writes`] it carries no receiver mutation — a mutator changes a
/// value's contents, not which value the local names.
///
/// A block (`foo { |w| … }` / `do…end`) or lambda (`->(w) { … }`) opens a
/// SHADOW scope rather than an excluded one: a write inside it to a name the
/// block binds — any parameter form, a `;`-declared block-local, a numbered
/// param, or a name first assigned in the body — is a block-scoped write, not
/// a rebind of the top-level local it shadows (rigor-rs#166, a #148 coverage
/// regression). Prism's `locals` list for the block/lambda node is the exact
/// bound set: it already excludes captured outer locals, so a write to a
/// name the block does NOT bind (`{ |x| w = 2 }`, `w` top-level) still counts
/// as a rebind — the must-stay-declined rows. The nested-block case is covered
/// STRUCTURALLY, not by span: an inner block's body stays reachable from the
/// enclosing block's body roots, so the enclosing `locals` list shadows a
/// write there (a heredoc's body escapes its opener's span — see below).
pub(crate) fn toplevel_rebinds(ast: &LoweredAst) -> Vec<(rigor_parse::Span, String)> {
    let (scopes, shadow_scopes) = toplevel_scope_filters(ast);
    let mut out = collect_rebind_entries(ast);
    out.retain(|(id, w, name)| {
        !scopes.covers(*w)
            && !shadow_scopes.iter().any(|(descendants, bound)| {
                descendants.contains(id) && bound.contains(name)
            })
    });
    retain_flowable_rebinds(ast, &mut out);
    out.into_iter().map(|(_, s, n)| (s, n)).collect()
}

/// The rebind entries [`toplevel_rebinds`]/[`local_rebinds`] filter —
/// `(node, span, name)` per local-variable write, masgn bound name, `rescue`
/// reference binding and `for` index rebind — before any scope filter runs.
fn collect_rebind_entries(ast: &LoweredAst) -> Vec<(NodeId, rigor_parse::Span, String)> {
    let mut out: Vec<(NodeId, rigor_parse::Span, String)> = Vec::new();
    for (id, n) in ast.iter() {
        match n {
            Node::LocalVariableWrite { name, span, .. }
            | Node::LocalVariableOpWrite { name, span, .. } => {
                out.push((id, *span, name.clone()));
            }
            Node::MultiWrite { targets, span, .. } => {
                out.extend(
                    targets
                        .bound_names()
                        .into_iter()
                        .map(|(name, _)| (id, *span, name)),
                );
            }
            Node::BeginRescue { clauses, .. } => out.extend(
                clauses
                    .iter()
                    .filter_map(|c| c.bound_name.clone().map(|name| (id, c.span, name))),
            ),
            Node::Loop { index, .. } => {
                out.extend(for_index_rebinds(index).into_iter().map(|(s, n)| (id, s, n)));
            }
            // A pattern-binding marker's `names` rebind locals exactly like a
            // plain write on the oracle (`case v; in [s]; end` inside a `for
            // s[0] in …` span makes the post-join `s` NOT the pre-loop String
            // — rigor-rs#352 review).
            Node::UnmodeledWrite { span, names, .. } => {
                out.extend(names.iter().map(|name| (id, *span, name.clone())));
            }
            _ => {}
        }
    }
    // Upstream v0.4.6 (#2285, `DeepErasure.widen_element_aliases`): a block
    // call / `for` whose body mutates an element in place re-binds its
    // receiver's locals with every shape dropped. Read as a rebind of each
    // local at the whole call / loop span — the binding widens, which only
    // declines more than the reference's nominal-keeping widen.
    let element_mutations = ast.element_mutations();
    if !element_mutations.is_empty() {
        for (id, n) in ast.iter() {
            let span = match n {
                Node::Call { span, .. } | Node::Loop { span, .. } => *span,
                _ => continue,
            };
            for (s, names) in element_mutations {
                if *s == span {
                    // Upstream v0.4.7 (#2395, `ElementReadWidening.
                    // widen_element_read`): a mutator call keyed by its own
                    // span whose receiver is an element-read chain rooted at
                    // a local (`h[:a] << 1`, `b[0][0] << 1`, `a.first << 1`,
                    // `h.dig(:a, 0) << 1`, `a[i] << 1`, `a[0].map! { … }`)
                    // rebuilds the receiver's binding through that chain at
                    // the slot landing (`apply_slot_mutation` for a
                    // single-literal-key `[]` read the slot table records,
                    // `apply_element_read` for every other chain) — it is
                    // NOT a rebind. Keeping the rebind here would floor the
                    // binding to `untyped` before the rebuild reads it (`h =
                    // {a: []}; h[:a] << 1` would lose the whole record
                    // shape); a rebuild that declines leaves the binding
                    // standing, the reference's own nil (`a = [1]; a[0] <<
                    // 2` keeps `[1]`). A block call (a `Loop`, or a block
                    // call whose BODY mutates an element) keeps its rebind.
                    if matches!(n, Node::Call { .. }) && ast.element_read_path(span).is_some() {
                        continue;
                    }
                    out.extend(names.iter().map(|name| (id, span, name.clone())));
                }
            }
        }
    }
    out
}

/// The statement spans of every `while`/`until` body — the region
/// `loop_content_writeback` text-scans by receiver name at ANY depth
/// (`content_mutation_target { |_r| true }`), so a `|h|` bound inside
/// one still marks the OUTER `h` and the shadow filters must not drop
/// the mark (rigor-rs#409). Outside an iterated body the closure's own
/// binding wins: `{ |h| h[:a] = 9 }` at top level shadows `h` on the
/// oracle too — `content_writeback_block_captures` honors the param
/// binding. A `for` body is no iterated body — it joins scopes rather
/// than writing back (same shape test as
/// `flow_eval::Typer::path_content_writeback`).
fn loop_body_spans(ast: &LoweredAst) -> Vec<rigor_parse::Span> {
    ast.iter()
        .flat_map(|(_, n)| match n {
            Node::Loop {
                predicate: Some(_),
                index,
                index_writes,
                body,
                ..
            } if index.is_empty() && index_writes.is_empty() => body
                .iter()
                .map(|b| ast.get(*b).span())
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// [`toplevel_rebinds`] WITHOUT the `def`/`class`/`module` scope exclusion —
/// rebinds in EVERY local scope, still minus the block/lambda shadow filter,
/// inert carriers and blocked-carrier writes. The nilable walker
/// (`nilable.rs`) descends a `def` body with a fresh env, so a
/// `for h[k] in xs; h = …; end` INSIDE one still needs its inner rebinds
/// listed to tell a rebind of the index-target local from the `[]=` mutation
/// the target performs (rigor-rs#352 review). A write inside a NESTED def may
/// wrongly count for an enclosing construct's `rebound_within` test — a
/// one-way decline, never a new fire.
pub(crate) fn local_rebinds(ast: &LoweredAst) -> Vec<(rigor_parse::Span, String)> {
    let shadow_scopes = closure_shadow_scopes(ast);
    let mut out = collect_rebind_entries(ast);
    out.retain(|(id, _w, name)| {
        !shadow_scopes.iter().any(|(descendants, bound)| {
            descendants.contains(id) && bound.contains(name)
        })
    });
    retain_flowable_rebinds(ast, &mut out);
    out.into_iter().map(|(_, s, n)| (s, n)).collect()
}

/// [`drop_inert_writes`] + [`drop_blocked_writes`] on id-carrying rebind
/// entries, so a NAMED `UnmodeledWrite` (pattern-binding locals) survives the
/// `in` clause's own inert carrier — `in_outer_inert_carrier`, the marker is a
/// sibling sharing the carrier's span — while still dropping inside a wider
/// inert carrier or any blocked position (`case … in [s] rescue …`,
/// rigor-rs#357 / #352 review).
fn retain_flowable_rebinds(ast: &LoweredAst, out: &mut Vec<(NodeId, rigor_parse::Span, String)>) {
    out.retain(|(id, w, _)| {
        let pattern_bind =
            matches!(ast.get(*id), Node::UnmodeledWrite { names, .. } if !names.is_empty());
        (!ast.in_inert_carrier(*w) || (pattern_bind && !ast.in_outer_inert_carrier(*w)))
            && !ast.in_blocked_carrier(*w)
    });
}

/// Every TOP-LEVEL-scope sigilled write — `@x = v` / `@@c = v` / `$g = v` —
/// as `(write span, sigilled name)`, for the check binder's stale-binding
/// widen (rigor-rs#891): a sigilled write at a position its statement does
/// not run unconditionally must not leave the name's earlier binding live,
/// because the reference joins the construct's arms (`@x = "s"; if c; @x =
/// 1; end` reads `"s" | 1`), a join the flat env cannot reproduce — it
/// declines instead.
///
/// The filters mirror [`toplevel_rebinds`]'s: a write inside a nested
/// `def` / `class` / `module` body belongs to that body's own scope and never
/// reaches the top-level continuation (`$g = 0; class C; $g = "s"; end; $g`
/// keeps `0` on the oracle), and one inside an inert (`defined?` operand) or
/// blocked carrier never evaluates (`y = defined?(@x = 1)` keeps `@x`). No
/// block shadow filter: a block body's sigilled write DOES reach the
/// top-level continuation — a captured ivar/global is the block's too — so
/// the widen's caller declines it like any other may-run write.
pub(crate) fn sigilled_flow_writes(ast: &LoweredAst) -> Vec<(rigor_parse::Span, String)> {
    let scopes = toplevel_scope_spans(ast);
    let mut out = Vec::new();
    for (_, n) in ast.iter() {
        if let Some(names) = n.multi_write_non_local_targets() {
            let span = n.span();
            if !scopes.covers(span)
                && !ast.in_inert_carrier(span)
                && !ast.in_blocked_carrier(span)
            {
                for (name, _) in names {
                    out.push((span, name));
                }
            }
            continue;
        }
        let (name, span) = match n {
            Node::InstanceVariableWrite { name, span, .. } | Node::VariableWrite { name, span, .. } => {
                (name, *span)
            }
            // A sigilled op/and/or write (`@x += v`, `$g ||= v`) rebinds
            // the name no binder can fold — the stale-binding widen must
            // see it exactly like a plain write.
            Node::UnmodeledWrite { span, ivar_write: Some(w), .. } => (&w.name, *span),
            _ => continue,
        };
        if scopes.covers(span) {
            continue;
        }
        if ast.in_inert_carrier(span) || ast.in_blocked_carrier(span) {
            continue;
        }
        out.push((span, name.clone()));
    }
    out
}

/// The two scope filters [`toplevel_rebinds`] and [`toplevel_mutations`]
/// share: the `def` / `class` / `module` spans (each an independent local
/// scope) and the block/lambda SHADOW scopes as `(body descendant ids, names
/// the scope binds)` — a write or mutation of a name a block binds is
/// block-scoped, not a top-level-local one (rigor-rs#166). The membership
/// test is STRUCTURAL, never span-based: a heredoc's body lines follow its
/// opener, so an interpolation write lies inside the enclosing span while
/// evaluating in the outer scope.
/// A block/lambda shadow scope: its body's reachable nodes plus the names it
/// binds (owned — [`closure_shadow_scopes`] unions the Prism `locals` with the
/// lowered `block_params` and the recovered-child bindings table).
type ShadowScope = (HashSet<NodeId>, Vec<String>);

fn toplevel_scope_filters(ast: &LoweredAst) -> (SpanCover, Vec<ShadowScope>) {
    (toplevel_scope_spans(ast), closure_shadow_scopes(ast))
}

/// Every `def` / `class` / `module` span — each an independent local scope —
/// as a containment index: a file of thousands of methods answers "is this
/// write inside one" per write without a scan (rigor-rs#1107).
fn toplevel_scope_spans(ast: &LoweredAst) -> SpanCover {
    SpanCover::new(
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                    Some(n.span())
                }
                _ => None,
            })
            .collect(),
    )
}

/// Every in-place mutation of a TOP-LEVEL local — a `local.<mutator>(…)` call
/// with a bare `LocalVariableRead` receiver, plus the `[]=` store an `h[k]`
/// index target performs in a `MultiWrite`, `for` index or `rescue` reference
/// (rigor-rs#134) — as `(call span, name, method, drop_key)`, subject to the same
/// def/class/module and block-binding filters as
/// [`toplevel_rebinds`]. [`crate::flow_eval::Typer::build_toplevel_check_env`]
/// widens these statements: a mutator call rewrites the literal carrier the
/// binding tracked (a `Tuple`'s arity, a `HashShape`'s pair set, a `Constant`
/// String's value) exactly as the reference's `MutationWidening` does
/// (`mutation_widening.rb`). Without it `a = []; a[0, 2] = [1, 2]` kept `a` at
/// `Tuple[]`, so `a.last` folded to `nil` and `x.succ` fired `for nil` where
/// both references are silent (rigor-rs#139). The caller decides whether a
/// contained mutation rewrote its receiver unconditionally (the statement IS
/// the call — mint the nominal) or conditionally (inside a branch, block or
/// value position — it widens to `Dynamic`, handing the convergence question
/// to the collection-shape pass).
/// The tuple is `(call span, receiver name, method, drop_key)`:
/// `drop_key` is the literal index a `[]=` store addresses — a real
/// `local[key] = v` call OR an `h[k]` index target (`h[k], z = …`,
/// `for h[k] in xs`, `rescue => h[k]`), both of which the reference routes
/// through `IndexedNarrowing.invalidate_indexed_write` to drop the one
/// `(local, key)` record (a `[]=` `CallNode` via `invalidate_after_call`,
/// rigor-rs#325; an `IndexTargetNode` via `widen_index_target`,
/// rigor-rs#342). `None` everywhere else — a compound index write does NOT
/// invalidate the record (`eval_index_write` / `eval_index_or_write` never
/// run `invalidate_after_call`), and a non-`[]=` mutator drops every record
/// rooted at the receiver.
pub(crate) fn toplevel_mutations(
    ast: &LoweredAst,
) -> Vec<(rigor_parse::Span, String, String, Option<ShapeKey>)> {
    let (scopes, shadow_scopes) = toplevel_scope_filters(ast);
    let mut out: Vec<(NodeId, rigor_parse::Span, String, String, Option<ShapeKey>)> = Vec::new();
    for (id, n) in ast.iter() {
        match n {
            Node::Call {
                receiver: Some(r),
                method,
                args,
                span,
                ..
            } => {
                // A literal-target `send` (`f.send(:<<, 2)`) is the mutator
                // call it makes — upstream #2335 `literal_send_target`
                // normalises it before `widen_after_call`. `IndexedNarrowing.
                // mutator?` then reads the whole SHAPE_MUTATORS table — the
                // HashLookupMutation names (`default=` …) included: they
                // never change a binding here, but they DO drop indexed
                // narrowings rooted at the receiver.
                let effective = literal_send_target(ast, n).unwrap_or_else(|| method.clone());
                if !is_shape_mutator(&effective) {
                    continue;
                }
                // `mutated_reads`: the receiver may select or write, not
                // only read — `(c ? g : h) << 2` marks `g` and `h`,
                // `(g = f) << 2` marks `g` (rigor-rs#603). A SIGILLED
                // receiver (`@x`, a direct `@@c`/`$g`) marks its name the
                // same way (rigor-rs#891): the reference's
                // `MutationWidening` widens the binding the call mutates.
                let mut names = Vec::new();
                let _ = receiver_alias_locals(ast, *r, &mut names);
                sigilled_alias_targets(ast, *r, &mut names);
                if !names.is_empty() {
                    let drop_key = if effective == "[]=" {
                        // `f[k] = v` keys on `args[0]`; `f.send(:[]=, k, v)`
                        // on `args[1]`.
                        let key_arg = if method == "[]=" {
                            args.first()
                        } else {
                            args.get(1)
                        };
                        key_arg.and_then(|&a| stable_index_key(ast.get(a)))
                    } else {
                        None
                    };
                    for name in names {
                        out.push((id, *span, name, effective.clone(), drop_key.clone()));
                    }
                }
            }
            // An `h[k]` index target is a `[]=` call whose call node Prism
            // does not make: `h[k], z = …`, `for h[k] in xs`,
            // `rescue => h[k]` all store through `[]=` on `h`
            // (`IndexWriteWidening`, rigor-rs#134). Keyed by the TARGET span —
            // inside the owning construct, so a contained store widens
            // conditionally and `bind_check_statement`'s `MultiWrite` arm can
            // still mint the unconditional carrier by widening that span.
            // The literal `k` rides `drop_key`: `widen_index_target` runs
            // `invalidate_indexed_write` on the target exactly as a `[]=`
            // `CallNode` (rigor-rs#342) — without it the `h[k] ||= v` slot
            // record survived the overwrite and a later `h[k]` read the
            // stale narrowing where the oracle reads the stored value.
            Node::MultiWrite { targets, .. } => {
                for (name, tspan, key) in targets.index_writes() {
                    out.push((
                        id,
                        tspan,
                        name,
                        "[]=".to_string(),
                        index_target_drop_key(key),
                    ));
                }
            }
            Node::Loop { index_writes, .. } => {
                for (name, tspan, key) in index_writes {
                    out.push((
                        id,
                        *tspan,
                        name.clone(),
                        "[]=".to_string(),
                        index_target_drop_key(key.clone()),
                    ));
                }
            }
            Node::BeginRescue { clauses, .. } => {
                for c in clauses {
                    for (name, tspan, key) in &c.index_writes {
                        out.push((
                            id,
                            *tspan,
                            name.clone(),
                            "[]=".to_string(),
                            index_target_drop_key(key.clone()),
                        ));
                    }
                }
            }
            _ => {}
        }
        // `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` — the reference's
        // `IndexWriteWidening` (`index_write_widening.rb`, upstream #560)
        // routes all three into `widen_for_mutator` with method `[]=`,
        // widening the bare-local receiver's carrier exactly as `h[k] = v`.
        // `drop_key` stays `None`: `eval_index_write` /
        // `eval_index_or_write` do not run `invalidate_after_call`, so an
        // earlier `h[k]` record survives the compound write.
        if let Node::IndexWrite {
            receiver: Some(r),
            span,
            ..
        } = n
        {
            // A bare-LOCAL or direct-SIGILLED receiver (`@h[:k] = v`,
            // `$g[:k] = v` — rigor-rs#891) widens its binding's carrier
            // exactly as `h[k] = v` does.
            let mut names = Vec::new();
            if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                names.push(name.clone());
            }
            sigilled_alias_targets(ast, *r, &mut names);
            for name in names {
                out.push((id, *span, name, "[]=".to_string(), None));
            }
        }
        // `h.attr ||= v` / `h.attr &&= v` / `h.attr op= v` — a compound
        // ATTRIBUTE write on a bare-local receiver. `eval_attribute_compound_write`
        // (`statement_evaluator.rb:980`) applies `widen_attribute_write` with
        // the WRITER name (`attr=`), so `default`/`default_proc`/
        // `compare_by_identity` — and every other shape mutator — open their
        // carrier and drop the indexed narrowings rooted at `h`
        // (`IndexWriteInvalidation.mutator?` accepts
        // `HashLookupMutation::MUTATORS`, rigor-rs#343). `drop_key` is `None`:
        // a non-`[]=` mutator drops every record rooted at the receiver.
        //
        // Only a write the reference EVALUATES widens — `evaluated` is false
        // for the operand positions `OperandEffects` never hands to
        // `evaluate` (call receiver/argument, splat, literal container,
        // interpolation, `return`, `rescue` modifier, `in` pattern), under a
        // suppressed carrier, and inside a deferred block/lambda body.
        if let Node::AttrWrite {
            receiver: Some(r),
            write_name,
            evaluated: true,
            span,
            ..
        } = n
        {
            if is_shape_mutator(write_name) {
                // A bare-LOCAL or direct-SIGILLED receiver (`@h.default
                // ||= v` — rigor-rs#891).
                let mut names = Vec::new();
                if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                    names.push(name.clone());
                }
                sigilled_alias_targets(ast, *r, &mut names);
                for name in names {
                    out.push((id, *span, name, write_name.clone(), None));
                }
            }
        }
    }
    let iterated_bodies = loop_body_spans(ast);
    out.retain(|(id, w, name, method, _)| {
        (!ast.in_inert_carrier(*w)
            // …unless an iterated body's writeback TEXT SCAN covers the
            // position — `while c; END { h[:a] = 9 }; break; end` still
            // drops `h[:a]` post-loop on the oracle (rigor-rs#363
            // review). The operand never evaluates, so only a
            // CONTENT_MUTATORS mark survives here — a compound ATTRIBUTE
            // write's widening stays suppressed (`END { h.default ||=
            // 0 }` keeps the record on both).
            || (is_content_mutator(method) && ast.in_scanned_inert_carrier(*w)))
            // A mutation mark under a `Recovered::blocked` position never
            // lands — unless an ITERATED body's writeback text scan covers
            // it (rigor-rs#312) or the mark is a compound ATTRIBUTE write,
            // whose `widen_attribute_write` the reference lands even in
            // never-evaluated positions (rigor-rs#343, rigor-rs#357).
            && (!ast.in_blocked_carrier(*w)
                || ast.in_iterative_blocked_carrier(*w)
                || matches!(ast.get(*id), Node::AttrWrite { .. }))
            && !scopes.covers(*w)
            // rigor-rs#409: a content-mutation mark inside a `while`/`until`
            // body survives a deeper shadow scope — the iterated body's
            // writeback text scan matches the receiver name at any depth,
            // so `|h|`'s own `h[:a] = 9` still rejoins the OUTER `h`.
            // Compound ATTRIBUTE writes are not scanned
            // (`content_mutation_target` reads mutator CallNodes and index
            // writes only), so they keep the shadow filter.
            && ((is_content_mutator(method)
                && iterated_bodies.iter().any(|s| s.0 <= w.0 && w.1 <= s.1))
                || !shadow_scopes.iter().any(|(descendants, bound)| {
                    descendants.contains(id) && bound.contains(name)
                }))
    });
    out.into_iter()
        .map(|(_, s, n, m, k)| (s, n, m, k))
        .collect()
}

/// Every compound ATTRIBUTE write a literal block/lambda body's OWN scope
/// evaluates — `(owning body node, write span, receiver name)` — for the
/// use-site replay `check_env_at` runs inside a barrier scope
/// (rigor-rs#366). `x.each { h.default ||= 0; h[:a].m }` still runs
/// `widen_attribute_write` — inside the block's scope — dropping every
/// indexed narrowing rooted at `h` for the in-body reads that follow it,
/// while the OUTER env's records survive. `evaluated` is `false` there (the
/// effect never lands on the enclosing scope, rigor-rs#343), so these live
/// in a separate side table keyed by the INNERMOST deferred body: a write
/// in a nested block belongs to the inner body, and one in a
/// `def`/`class`/`module` body to no closure's scope — its `h` is a
/// different local entirely.
///
/// The writer must be a shape mutator exactly as `toplevel_mutations`
/// requires (`IndexedNarrowing.mutator?` — `h.foo ||= 0` drops nothing), and
/// the receiver a bare local, as `widen_attribute_write`'s
/// `local_variable_node?` gate requires. `None`-owner writes (top level or
/// a fresh scope) are `toplevel_mutations`' business.
/// Whether `node` owns a deferred body whose writes
/// [`closure_mutations`] keys to the node itself — a `Call` with a
/// literal block (`block_span` set) or a `Lambda`. Shared with
/// `flow_eval`'s `closure_descend`, which re-keys the replay owner on
/// exactly this predicate: the collection key and the replay must agree
/// (rigor-rs#379).
pub(crate) fn owns_deferred_body(node: &Node) -> bool {
    matches!(
        node,
        Node::Call {
            block_span: Some(_),
            ..
        } | Node::Lambda { .. }
    )
}

pub(crate) fn closure_mutations(
    ast: &LoweredAst,
) -> Vec<(NodeId, rigor_parse::Span, String)> {
    let mut out = Vec::new();
    // (node, innermost deferred body it belongs to). `NodeId` suffices —
    // the owner's identity is what the replay matches, never its span.
    let mut stack: Vec<(NodeId, Option<NodeId>)> = vec![(ast.root(), None)];
    while let Some((id, owner)) = stack.pop() {
        let n = ast.get(id);
        if owner.is_some() {
            if let Node::AttrWrite {
                receiver: Some(r),
                write_name,
                closure_evaluated: true,
                span,
                ..
            } = n
            {
                // `toplevel_mutations`' `in_inert_carrier` retain, mirrored:
                // a write inside a `defined?` operand / `END { }` /
                // `BEGIN { }` / `super`/`yield` operand never evaluates, so
                // replaying it inside the block's scope drops indexed
                // records the reference keeps — `each { END {
                // h.default ||= 0 }; h[:a].frobnicate }` must keep
                // `h[:a]`'s `"s" | 1` (rigor-rs#381).
                if !ast.in_inert_carrier(*span)
                    && is_shape_mutator(write_name)
                    && let Node::LocalVariableRead { name, .. } = ast.get(*r)
                {
                    out.push((owner.unwrap(), *span, name.clone()));
                }
            }
        }
        match n {
            Node::Call {
                receiver,
                args,
                block_body,
                ..
            } => {
                // A `&expr` block-pass (`block_span` `None`) is an operand
                // evaluated in the CALL's scope — its writes stay owned by
                // the enclosing body; a literal block body is the next
                // innermost deferred scope.
                let inner = if owns_deferred_body(n) { Some(id) } else { owner };
                for &c in receiver.iter().chain(args.iter()) {
                    stack.push((c, owner));
                }
                for &c in block_body {
                    stack.push((c, inner));
                }
            }
            Node::Lambda { body, .. } => {
                for &c in body {
                    stack.push((c, Some(id)));
                }
            }
            Node::Definition { body, .. }
            | Node::ClassDef { body, .. }
            | Node::ModuleDef { body, .. } => {
                for &c in body {
                    stack.push((c, None));
                }
            }
            _ => {
                let mut children = Vec::new();
                node_child_ids(n, &mut children);
                for c in children {
                    stack.push((c, owner));
                }
            }
        }
    }
    out
}

/// Every literal block/lambda SHADOW scope — `(structural body descendants,
/// bound names)` — as an OWNED table for use-site lookups outside the
/// rebind/mutation filters (rigor-rs#137, upstream rigor#1245). A local a
/// closure binds reads `Dynamic[top]` at any use site inside its body: the
/// closure is a lexical boundary, its `locals` the bound set, so the
/// inherited outer binding of the same name does not reach inside.
///
/// The name set is `block_locals` ∪ `block_params`: Prism's `locals` already
/// covers every parameter form, `;` locals, and body-introduced names; the
/// parameter list adds only the implicit `it`, which Prism keeps out of
/// `locals` but which still binds (and can only ever shadow an env binding,
/// so the union is the safe set). Membership is STRUCTURAL — the same
/// [`descendants_of`] walk `toplevel_rebinds` relies on — never span-based:
/// a heredoc body escapes its opener's span while evaluating in its scope.
pub fn closure_shadow_scopes(ast: &LoweredAst) -> Vec<(HashSet<NodeId>, Vec<String>)> {
    let mut scopes: Vec<(HashSet<NodeId>, Vec<String>)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Call {
                block_body,
                block_locals,
                block_params,
                ..
            } => {
                let mut bound = block_locals.clone();
                for (name, _) in block_params {
                    if !bound.contains(name) {
                        bound.push(name.clone());
                    }
                }
                (!bound.is_empty()).then(|| (descendants_of(ast, block_body), bound))
            }
            Node::Lambda { body, locals, .. } if !locals.is_empty() => {
                Some((descendants_of(ast, body), locals.clone()))
            }
            _ => None,
        })
        .collect();
    // A block/lambda CROSSED by a wrapper's recovery (`super { |o| o + 1 }` —
    // no `Node::Call` carries its `locals`) records the same shadow set on the
    // recovered child id, whose subtree IS the closure body.
    for &(id, ref bound) in ast.closure_bindings() {
        scopes.push((descendants_of(ast, &[NodeId(id)]), bound.clone()));
    }
    scopes
}

/// Every UNENTERED-closure widening scope — `(structural body descendants,
/// widened names)` — for use-site lookups outside the flow passes
/// (rigor-rs#493). A `super` / forwarding-`super` block, or a lambda in a
/// never-evaluated operand, rebinds every enclosing local it writes to
/// `Dynamic[top]` in the reference's `closure_scope`. The lowering records
/// those names on each outermost recovered child; the widening applies to
/// that child's whole structural subtree, exactly like
/// [`closure_shadow_scopes`]'s bound-name shadow.
pub fn closure_widened_scopes(ast: &LoweredAst) -> Vec<(HashSet<NodeId>, Vec<String>)> {
    ast.iter()
        .filter_map(|(id, _)| {
            let widened = ast.closure_widened_names(id);
            (!widened.is_empty()).then(|| (descendants_of(ast, &[id]), widened.to_vec()))
        })
        .collect()
}

/// The local names a literal block binds — `block_locals` ∪ `block_params`
/// ([`closure_shadow_scopes`]'s name set), for the flow passes that seed a
/// block body's env from the outer bindings: a bound name must not carry its
/// outer binding into the block (rigor-rs#137).
pub(crate) fn block_bound_names<'a>(
    block_locals: &'a [String],
    block_params: &'a [(String, rigor_parse::BlockParamKind)],
) -> impl Iterator<Item = &'a str> {
    block_locals
        .iter()
        .map(String::as_str)
        .chain(block_params.iter().map(|(n, _)| n.as_str()))
}

/// Every node reachable from `roots` through child links, roots included —
/// the structural "inside a block body" test for [`toplevel_rebinds`]. This
/// walk's own child table ([`node_child_ids`]) still leaves a `Range` bound
/// unlinked — `flow_children` links it for the eval-order replay
/// (rigor-rs#306), but for shadow-scope membership the safe side is keeping
/// the write a rebind, so a write in one declines rather than risks a false
/// positive. A `def` parameter default is likewise unreachable here,
/// but the `def`-scope span filter already drops it before this test runs.
fn descendants_of(ast: &LoweredAst, roots: &[NodeId]) -> HashSet<NodeId> {
    let mut seen = HashSet::new();
    let mut stack: Vec<NodeId> = roots.to_vec();
    while let Some(id) = stack.pop() {
        if seen.insert(id) {
            node_child_ids(ast.get(id), &mut stack);
        }
    }
    seen
}

/// Push `n`'s child node ids — every variant field that links lowered children
/// into the arena. Used only by [`descendants_of`]; missing a variant can only
/// under-mark a body descendant, which keeps the write a rebind and declines
/// (the zero-FP-safe direction).
pub(crate) fn node_child_ids(n: &Node, out: &mut Vec<NodeId>) {
    match n {
        Node::Program { body, .. }
        | Node::Statements { body, .. }
        | Node::Definition { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. }
        | Node::Lambda { body, .. } => out.extend_from_slice(body),
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => out.push(*value),
        Node::MultiWrite { value, target_exprs, .. } => {
            out.push(*value);
            out.extend_from_slice(target_exprs);
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(indices);
            out.push(*value);
        }
        // `recv.attr op= v` — receiver + value are the node's children
        // (rigor-rs#343).
        Node::AttrWrite {
            receiver, value, ..
        } => {
            out.extend(receiver.iter().copied());
            out.push(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            out.extend_from_slice(parts);
        }
        Node::Call {
            receiver,
            args,
            block_body,
            ..
        } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(args);
            out.extend_from_slice(block_body);
        }
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            out.push(*predicate);
            out.extend_from_slice(then_body);
            out.extend_from_slice(else_body);
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            out.extend(predicate.iter().copied());
            out.extend_from_slice(branches);
            out.extend_from_slice(else_body);
        }
        Node::When {
            conditions, body, ..
        } => {
            out.extend_from_slice(conditions);
            out.extend_from_slice(body);
        }
        Node::Loop {
            predicate, body, ..
        } => {
            out.extend(predicate.iter().copied());
            out.extend_from_slice(body);
        }
        // `body` is the flat superset: the protected statements
        // (`main_body`), every rescue clause's exceptions and statements,
        // the `else` and the `ensure` all ride it. Descending the views as
        // well visited each section twice — ×2 per nesting level
        // (rigor-rs#963).
        Node::BeginRescue { body, .. } => out.extend_from_slice(body),
        Node::Logical { left, right, .. } => {
            out.push(*left);
            out.push(*right);
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            out.extend_from_slice(elements);
        }
        Node::Return { values, .. } => out.extend_from_slice(values),
        _ => {}
    }
}

/// The flow writes that need the project index or a cross-node lookup, appended
/// to [`collect_flow_writes`]'s per-node set. Two kinds, both pure widening:
///
/// - **argument-position mutation** — a call `f(…, local, …)` whose callee
///   mutates the matching POSITIONAL parameter in place
///   (`SourceIndex::method_mutates_param`). Keyed by the whole-call span, like
///   the receiver-side mutator entry, so the enclosing construct widens `local`.
///   This is the caller-side half of the reference's `MutationWidening`;
///   `xs = []; fill xs; if xs.length == 1` must not fold (rigor-survey
///   `rspec-core/lib/rspec/core/world.rb:179`).
/// - **block-scoped rescue binding** — a `rescue => e` clause inside a BLOCK
///   body writes `e` in the enclosing method's scope when `e` is already a local
///   there, and a block runs an unknown number of times, so the binding must
///   widen. `RescueClause::bound_name` is not a `LocalVariableWrite` node, so
///   the per-node scan cannot see it. Keyed by the enclosing BLOCK CALL's span,
///   NOT the clause's: a method-level `begin … rescue => e; end` must keep
///   folding, because the reference keeps folding it (probed both ways), and
///   keying on the clause would widen that case too — a coverage loss, not a
///   false positive, but a needless one. rigor-survey
///   `net-imap-0.6.4.1/lib/net/imap.rb:1470`.
pub(crate) fn indexed_flow_writes(
    ast: &LoweredAst,
    source: &SourceIndex,
) -> Vec<(rigor_parse::Span, String)> {
    let mut out = argument_floor_writes(ast, source);

    // Spans of every call that carries a block, innermost-first per clause.
    let block_calls: Vec<rigor_parse::Span> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Call { block_body, span, .. } if !block_body.is_empty() => Some(*span),
            _ => None,
        })
        .collect();
    for (_, n) in ast.iter() {
        let Node::BeginRescue { clauses, .. } = n else {
            continue;
        };
        for clause in clauses {
            let Some(name) = &clause.bound_name else {
                continue;
            };
            let enclosing = block_calls
                .iter()
                .filter(|b| b.0 <= clause.span.0 && clause.span.1 <= b.1)
                .min_by_key(|b| b.1 - b.0);
            if let Some(b) = enclosing {
                out.push((*b, name.clone()));
            }
        }
    }

    drop_inert_writes(ast, &mut out);
    out
}

/// Upstream v0.4.7 (ADR-127, #2515 and its follow-ups) — the callee
/// mutation floor, as an FP-safe over-approximation. The reference floors a
/// mutable local a call passes when the callee's write census (aliases,
/// `tap`, keyword / rest / kwrest parameters, hand-offs, returns, blocks;
/// `callee_write_census.rb`, `callee_mutation_chain.rb`) says the body may
/// write it, and outright (`FLOOR_ALL` / `FLOOR_EVERY` / `OPAQUE_CALLEES`)
/// for an inherited or ambiguous def, a `method_missing`, a literal
/// definer and an opaque sink. The port does not resolve receivers, so it
/// floors every local a call passes when the call MAY reach a project body:
///
/// - the call's name has a project body in any form
///   ([`SourceIndex::call_may_mutate_arguments`]), or the project defines
///   `method_missing`;
/// - an opaque sink: `call` / `instance_exec` / `class_exec` / `module_exec`
///   on an explicit receiver, or a `send` / `__send__` / `public_send`
///   whose target is no literal (a literal target is read as that name).
///
/// A local is passed when its bare read is an argument value — positional,
/// a keyword value, `*splat` / `**splat`, nested in a literal, an arm of a
/// conditional, or the receiver of `tap` / `itself` — or when it was stored
/// into a passed local (`args = [p, o]; add(*args)`, `args << o`,
/// `y = o`), transitively. A local whose every write in the file is an
/// immutable literal (Integer, Float, Symbol, `nil`, `true`, `false`) is
/// skipped: the reference gates its floor on a mutable carrier, so `n = 1;
/// go(n); n == 1` keeps folding there.
///
/// Every entry only widens, so an extra one costs coverage and never adds a
/// diagnostic. Keyed by the call's span, like the receiver-side mutator
/// entry: a call inside a block widens at the enclosing block call (#2400).
pub(crate) fn argument_floor_writes(
    ast: &LoweredAst,
    source: &SourceIndex,
) -> Vec<(rigor_parse::Span, String)> {
    argument_floor_writes_impl(ast, source, true)
}

/// The direct-local half of [`argument_floor_writes`]: only a local read
/// handed as a positional argument, a splat, a keyword value or `**h`
/// (`ast.hand_off`), plus a `tap`/`itself` receiver. A local nested in a
/// literal argument (`blk.call([xs])`) is not passed to the callee's
/// parameter slot, so the evaluator callee floor leaves it alone.
pub(crate) fn direct_argument_floor_writes(
    ast: &LoweredAst,
    source: &SourceIndex,
) -> Vec<(rigor_parse::Span, String)> {
    argument_floor_writes_impl(ast, source, false)
}

fn argument_floor_writes_impl(
    ast: &LoweredAst,
    source: &SourceIndex,
    nested: bool,
) -> Vec<(rigor_parse::Span, String)> {
    use std::collections::HashMap;
    let mut out = Vec::new();
    // Which locals each local may hold: `y = <expr>` and the content
    // mutators `y << x` / `y.push(x)` / `y[k] = x` / ….
    let mut holds: HashMap<String, HashSet<String>> = HashMap::new();
    // Names with a write whose value is not an immutable literal (or that
    // is not a plain write at all).
    let mut mutable_names: HashSet<String> = HashSet::new();
    for (_, n) in ast.iter() {
        match n {
            Node::LocalVariableWrite { name, value, .. } => {
                let mut held = Vec::new();
                passed_locals(ast, *value, &mut held);
                holds.entry(name.clone()).or_default().extend(held);
                if !matches!(
                    ast.get(*value),
                    Node::IntegerLit { .. }
                        | Node::FloatLit { .. }
                        | Node::SymbolLit { .. }
                        | Node::NilLit { .. }
                        | Node::TrueLit { .. }
                        | Node::FalseLit { .. }
                ) {
                    mutable_names.insert(name.clone());
                }
            }
            Node::LocalVariableOpWrite { name, .. } => {
                mutable_names.insert(name.clone());
            }
            Node::MultiWrite { targets, .. } => {
                for (name, _) in targets.bound_names() {
                    mutable_names.insert(name);
                }
            }
            Node::Call { receiver: Some(r), method, args, .. }
                if FLOOR_STORE_METHODS.contains(&method.as_str()) =>
            {
                if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                    let mut held = Vec::new();
                    for &a in args {
                        passed_locals(ast, a, &mut held);
                    }
                    holds.entry(name.clone()).or_default().extend(held);
                }
            }
            Node::IndexWrite { receiver: Some(r), value, .. } => {
                if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                    let mut held = Vec::new();
                    passed_locals(ast, *value, &mut held);
                    holds.entry(name.clone()).or_default().extend(held);
                }
            }
            _ => {}
        }
    }
    // A name never plainly written (a parameter, a block or pattern binding)
    // may hold anything.
    let written: HashSet<&str> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::LocalVariableWrite { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let immutable = |name: &str| written.contains(name) && !mutable_names.contains(name);
    let def_spans: Vec<rigor_parse::Span> = ast
        .iter()
        .filter_map(|(_, n)| matches!(n, Node::Definition { .. }).then(|| n.span()))
        .collect();
    let inside = |o: rigor_parse::Span, i: rigor_parse::Span| o.0 <= i.0 && i.1 <= o.1;
    // Built on the first call that can have an exempt position.
    let mut readonly: Option<ReadonlyPositions> = None;
    for (call_id, n) in ast.iter() {
        let Node::Call { receiver, method, args, span, .. } = n else {
            continue;
        };
        if args.is_empty() || !call_may_floor(ast, source, receiver.is_some(), method, args) {
            continue;
        }
        // `ReadonlyPositions` can exempt only a position whose argument is
        // itself a bare local read. When no argument has that shape the
        // exemption set is necessarily empty, so the index is not even built:
        // the `def raise(*); end` variant of rigor-rs#980, thousands of
        // `raise 'x'` calls all naming the one project body.
        let has_bare_local_arg = args
            .iter()
            .any(|&a| matches!(ast.get(a), Node::LocalVariableRead { .. }));
        let exempt = if has_bare_local_arg {
            readonly.get_or_insert_with(|| ReadonlyPositions::new(ast)).of(source, n)
        } else {
            HashSet::new()
        };
        let mut passed = Vec::new();
        if nested {
            for (i, &a) in args.iter().enumerate() {
                if !exempt.contains(&i) {
                    passed_locals(ast, a, &mut passed);
                }
            }
        } else {
            let exempt_nodes: HashSet<NodeId> = exempt
                .iter()
                .filter_map(|&i| args.get(i).copied())
                .collect();
            if let Some(hand) = ast.hand_off(call_id) {
                for arg in &hand.args {
                    if exempt_nodes.contains(&arg.node) {
                        continue;
                    }
                    if let Node::LocalVariableRead { name, .. } = ast.get(arg.node) {
                        passed.push(name.clone());
                    }
                }
            }
            if method == "tap" || method == "itself" {
                if let Some(r) = receiver {
                    if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                        passed.push(name.clone());
                    }
                }
            }
        }
        // The transitive closure over `holds`.
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(name) = passed.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(h) = holds.get(&name) {
                passed.extend(h.iter().cloned());
            }
        }
        // A local holding a floored one changed too (`alias_args = args`).
        // The first iteration cannot grow an empty `seen` either, so skip the
        // whole-table scan in that common case.
        while !seen.is_empty() {
            let grown: Vec<String> = holds
                .iter()
                .filter(|(z, held)| !seen.contains(*z) && held.iter().any(|h| seen.contains(h)))
                .map(|(z, _)| z.clone())
                .collect();
            if grown.is_empty() {
                break;
            }
            seen.extend(grown);
        }
        // `floor_splat_arguments`' documented limit: only the type says which
        // local a splatted element is, so an equal literal another local
        // holds floors too. Over-approximated as every local of the scope.
        let splat = args.iter().any(|&a| {
            matches!(ast.get(a), Node::Statements { kind: StatementsKind::Recovered, .. })
        });
        if splat && !seen.is_empty() {
            let scope = def_spans
                .iter()
                .filter(|d| inside(**d, *span))
                .min_by_key(|d| d.1 - d.0)
                .copied();
            for (_, w) in ast.iter() {
                let Node::LocalVariableWrite { name, span: ws, .. } = w else {
                    continue;
                };
                let innermost = def_spans
                    .iter()
                    .filter(|d| inside(**d, *ws))
                    .min_by_key(|d| d.1 - d.0)
                    .copied();
                if innermost == scope {
                    seen.insert(name.clone());
                }
            }
        }
        let mut names: Vec<String> = seen.into_iter().filter(|n| !immutable(n)).collect();
        names.sort();
        out.extend(names.into_iter().map(|name| (*span, name)));
    }
    out
}

/// `OpaqueMutation.opaque_receiver`, for a receiver expression the alias walk
/// can resolve to locals: a bare local, a copy write, a ternary or `if`
/// selection, or a short-circuit operand (`ReceiverAlias.candidates`). The
/// local a call hands to code that may mutate it without spelling a mutator —
/// `xs.send(name)` with a computed name (or a literal mutator's name and a
/// block), `xs.instance_eval` / `instance_exec` whose literal block calls a
/// mutator on `self` (or whose code the call does not show), and
/// `xs.method(name).call` (`.()`, `[]`, `===`; `public_method` too) under a
/// computed name. Also the receiver of a LITERAL `send` of a mutator, which
/// the straight-line walk reads at the call but a `rescue` entry must be
/// told about (`call_reads`).
pub(crate) fn opaque_receiver_locals(ast: &LoweredAst, call: &Node) -> Vec<String> {
    let Node::Call { receiver: Some(r), method, args, block_body, block_span, .. } = call else {
        return Vec::new();
    };
    let locals_of = |id: NodeId| -> Vec<String> {
        let mut out = Vec::new();
        let _ = receiver_alias_locals(ast, id, &mut out);
        out
    };
    let literal_name = |id: NodeId| match ast.get(id) {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => Some(value.clone()),
        _ => None,
    };
    let mutator = |name: &str| {
        is_shape_mutator(name) || FLOOR_STORE_METHODS.contains(&name) || matches!(name, "send" | "public_send" | "__send__")
    };
    match method.as_str() {
        "send" | "public_send" | "__send__" => {
            let Some(&first) = args.first() else {
                return Vec::new();
            };
            match literal_name(first) {
                None => locals_of(*r),
                Some(name) if mutator(&name) => locals_of(*r),
                Some(_) => Vec::new(),
            }
        }
        "instance_eval" | "instance_exec" => {
            if block_span.is_none() {
                return locals_of(*r);
            }
            // A literal block: a mutator called on `self`, at any depth
            // outside a nested `def`.
            let mut stack: Vec<NodeId> = block_body.clone();
            while let Some(id) = stack.pop() {
                let node = ast.get(id);
                match node {
                    Node::Definition { .. } => continue,
                    Node::Call { receiver, method, .. } if mutator(method) => {
                        let on_self = match receiver {
                            None => true,
                            Some(recv) => matches!(ast.get(*recv), Node::SelfExpr { .. }),
                        };
                        if on_self {
                            return locals_of(*r);
                        }
                    }
                    _ => {}
                }
                stack.extend(crate::evaluator::children_of(node));
            }
            Vec::new()
        }
        "call" | "[]" | "===" => {
            // `recv.method(name).call`: the taker is this call's receiver.
            let Node::Call { receiver: Some(inner), method: taker, args: taker_args, block_span: None, .. } =
                ast.get(*r)
            else {
                return Vec::new();
            };
            if !matches!(taker.as_str(), "method" | "public_method") || taker_args.len() != 1 {
                return Vec::new();
            }
            match literal_name(taker_args[0]) {
                None => locals_of(*inner),
                Some(name) if mutator(&name) => locals_of(*inner),
                Some(_) => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// `DeepErasure.symbol_proc_mutation?` for the lowered AST: a `&:mutator`
/// block-pass whose symbol is a shape mutator. The lowered expression rides
/// `block_body`; a literal block has `block_span`, a bare `&` lowers empty.
fn symbol_proc_mutator(ast: &LoweredAst, call: &Node) -> Option<String> {
    let Node::Call { block_body, block_span: None, has_block: true, .. } = call else {
        return None;
    };
    let [only] = block_body.as_slice() else {
        return None;
    };
    match ast.get(*only) {
        Node::SymbolLit { value, .. } if is_shape_mutator(value) => Some(value.clone()),
        _ => None,
    }
}

/// The local reads a keyword-hash value hands over (`OpaqueMutation.local_arguments`):
/// a bare local value, not a positional Array literal or a call result.
fn keyword_local_values(ast: &LoweredAst, id: NodeId, out: &mut HashSet<String>) {
    let Node::HashLit { elements, all_assoc: false, assoc_keys, .. } = ast.get(id) else {
        return;
    };
    for &e in elements {
        if !assoc_keys.contains(&e) {
            if let Node::LocalVariableRead { name, .. } = ast.get(e) {
                out.insert(name.clone());
            }
        }
    }
}

/// The post-scope a floor leaves on the reference's branch join. Two arms
/// keep the floored class only when they end in the SAME state: a `yield` /
/// opaque receiver floor (`Array[Dynamic[Integer]]`), an opaque-callee
/// argument or storing lambda floor (`Array[Dynamic[top]]`), and a literal
/// block's closure floor are distinct; a lambda that only calls an opaque
/// receiver leaves the local unfloored (`NoFloor`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum FloorKind {
    Direct,
    Top,
    Block,
    Clause,
    NoFloor,
}

/// One [`unspelled_mutation_writes`] entry: reads of `name` in
/// `[span.0, until)` see a shape the reference has forgotten. `span` is the
/// construct, and also what places the entry in its `def` scope.
pub(crate) struct UnspelledMutation {
    pub(crate) span: rigor_parse::Span,
    pub(crate) until: usize,
    pub(crate) name: String,
    /// The construct is a lambda or a literal block (its own scope).
    pub(crate) closure: bool,
    /// The construct sits in a conditional arm or a loop body, so the floor
    /// may not run on every path (a class-level row on a shape local loses
    /// its class on the join there).
    pub(crate) conditional: bool,
    /// A `default=` in a lambda: only a read of a missing hash key sees the
    /// opened default (a present key keeps its shape).
    pub(crate) missing_keys: bool,
    /// Which post-arm floor state this entry represents.
    kind: FloorKind,
}

/// The `yield` carriers whose yield runs as a STATEMENT
/// (`OpaqueMutation.yielded` / `reset_ivars_past_unknown_code` skips
/// `@in_operand`): `foo(yield o)`, `return yield(o)` and `yield(o) && bar`
/// are operands; an assignment's value (`x = yield(f)`) is evaluated as a
/// statement there.
pub(crate) fn statement_yield_spans(
    ast: &LoweredAst,
) -> HashSet<rigor_parse::Span> {
    let yields = ast.yield_spans();
    if yields.is_empty() || yields.iter().all(|(_, l)| l.is_empty()) {
        return HashSet::new();
    }
    let mut out: HashSet<rigor_parse::Span> =
        yields.iter().map(|(span, _)| *span).collect();
    for (_, parent) in ast.iter() {
        for child in crate::evaluator::children_of(parent) {
            let Node::Statements { span, kind: StatementsKind::Inert, .. } = ast.get(child)
            else {
                continue;
            };
            if !out.contains(span) {
                continue;
            }
            let operand = match parent {
                Node::Return { .. } | Node::Logical { .. } => true,
                Node::Call { receiver, args, .. } => {
                    *receiver == Some(child) || args.contains(&child)
                }
                _ => false,
            };
            if operand {
                out.remove(span);
            }
        }
    }
    out
}

/// Upstream #3347 (v0.4.9) — the content mutations a call site does not
/// spell as `local.<mutator>`, as an FP-safe over-approximation of
/// `OpaqueMutation`, `ClauseWidening.content_entry` and the closure half of
/// `MutationWidening`. Each entry names a local whose literal shape the
/// reference forgets from the construct on. The port does not floor its own
/// binding: the entries feed [`floor_tainted_reads`], so a value-dependent
/// row reading the local in the entry's range declines (a coverage loss
/// where the reference's floored binding would still fire a row, never a
/// diagnostic):
///
/// - a statement `yield` that passes the local as a bare read, positionally
///   or as a keyword's value (`OpaqueMutation.yielded` /
///   `local_arguments`): the method's block receives it as an opaque callee
///   would. A splat, a literal holding it, a ternary, a copy, and a `yield`
///   that is a call's operand, a `return` value or an `&&` / `||` operand
///   do not floor; neither does `super`, which shares the inert carrier.
/// - a lambda literal whose body stores into the local — a content adder
///   or an index write (`-> { f << 2 }`, `-> { h[:b] = 2 }`) — or calls any
///   mutator on a local the body assigned from a value that may be it
///   (`-> { g = (f rescue nil); g << 2 }`, flow row 626-1). A remover
///   spelled on the local itself (`-> { f.clear }`, `-> { h.delete(:a) }`)
///   leaves the shape on the reference, and here. A literal block takes
///   the in-body alias half only; the port reads a block's direct mutators
///   itself.
/// - the rescue clauses of a `begin` whose body mutates the local in place
///   or yields it (`content_entry`): a clause runs after any prefix of the
///   body, and the clause entry's floor joins the post-`begin` scope. One
///   range per clause, reaching past the construct until the next plain
///   write. A symbol block over a literal Array (`[xs].each(&:clear)`) is
///   one of the body mutations (`OpaqueMutation.call_reads` /
///   `DeepErasure.symbol_proc_mutation?`).
///
/// A local whose every write is an immutable literal is skipped, as in
/// [`argument_floor_writes`].
pub(crate) fn unspelled_mutation_writes(ast: &LoweredAst) -> Vec<UnspelledMutation> {
    let yields: std::collections::HashMap<rigor_parse::Span, &Vec<String>> =
        ast.yield_spans().iter().map(|(span, locals)| (*span, locals)).collect();
    let statement_yields = statement_yield_spans(ast);
    let is_mutator =
        |method: &str| is_shape_mutator(method) || FLOOR_STORE_METHODS.contains(&method);
    let alias_links = toplevel_alias_links(ast);
    let iterated = ast.iterated_body_spans();
    let expand_aliases = |name: &str, at: rigor_parse::Span| -> Vec<String> {
        let mut out = vec![name.to_string()];
        let mut seen: HashSet<String> = out.iter().cloned().collect();
        let mut queue = vec![name.to_string()];
        let mut i = 0;
        while i < queue.len() {
            let cur = queue[i].clone();
            i += 1;
            for (lspan, bound, source) in &alias_links {
                let other = if bound == &cur {
                    source
                } else if source == &cur {
                    bound
                } else {
                    continue;
                };
                let reaches = lspan.1 <= at.0
                    || iterated.iter().any(|ib| {
                        ib.0 <= lspan.0
                            && lspan.1 <= ib.1
                            && ib.0 <= at.0
                            && at.1 <= ib.1
                    });
                if reaches && seen.insert(other.clone()) {
                    out.push(other.clone());
                    queue.push(other.clone());
                }
            }
        }
        out
    };
    let branches = branching_nodes(ast);
    let conditional_at = |span: rigor_parse::Span| -> bool {
        branches.iter().any(|&(bs, node)| {
            bs.0 <= span.0
                && span.1 <= bs.1
                && match ast.get(node) {
                    Node::If { .. } | Node::Case { .. } | Node::Logical { .. } => {
                        branch_group(ast, node, span.0) != 0
                    }
                    Node::Loop { .. } => true,
                    _ => false,
                }
        })
    };
    // The mutator receivers, content-store receivers, in-body alias writes
    // and yielded locals under `roots`, outside a nested `def` / `class` /
    // `module`.
    struct BodyScan {
        receivers: HashSet<String>,
        stored: HashSet<String>,
        /// The stores that are direct content/index writes (`o << 3`,
        /// `h[:k] = v`), as opposed to an opaque receiver call's
        /// over-approximated store.
        stored_direct: HashSet<String>,
        alias_writes: Vec<(String, Vec<String>)>,
        yielded: HashSet<String>,
        default_opened: HashSet<String>,
    }
    let scan = |roots: &[NodeId], symbol_proc: bool| -> BodyScan {
        let mut out = BodyScan {
            receivers: HashSet::new(),
            stored: HashSet::new(),
            stored_direct: HashSet::new(),
            alias_writes: Vec::new(),
            yielded: HashSet::new(),
            default_opened: HashSet::new(),
        };
        let mut stack: Vec<NodeId> = roots.to_vec();
        while let Some(id) = stack.pop() {
            let node = ast.get(id);
            match node {
                Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                    continue;
                }
                Node::Call { receiver: Some(r), method, .. } if is_mutator(method) => {
                    if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                        out.receivers.insert(name.clone());
                        if method == "default=" {
                            out.default_opened.insert(name.clone());
                        } else if !crate::mutation_content::VALUE_PRESERVING_MUTATORS
                            .contains(&method.as_str())
                        {
                            // Everything but a remover or reorderer may store
                            // (`merge!`, `map!`, `flatten!`, …); `default=`
                            // leaves the shape on the reference, but opens a
                            // missing key's default.
                            out.stored.insert(name.clone());
                            out.stored_direct.insert(name.clone());
                        }
                    }
                }
                Node::Call { .. } if !opaque_receiver_locals(ast, node).is_empty() => {
                    for name in opaque_receiver_locals(ast, node) {
                        out.receivers.insert(name.clone());
                        out.stored.insert(name);
                    }
                }
                Node::Call { receiver: Some(r), .. }
                    if symbol_proc && symbol_proc_mutator(ast, node).is_some() =>
                {
                    if let Node::ArrayLit { elements, .. } = ast.get(*r) {
                        for &e in elements {
                            let mut names = Vec::new();
                            let _ = receiver_alias_locals(ast, e, &mut names);
                            for name in names {
                                out.receivers.insert(name.clone());
                                out.stored.insert(name.clone());
                                out.stored_direct.insert(name);
                            }
                        }
                    }
                }
                Node::IndexWrite { receiver: Some(r), .. } => {
                    if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                        out.receivers.insert(name.clone());
                        out.stored.insert(name.clone());
                        out.stored_direct.insert(name.clone());
                    }
                }
                Node::LocalVariableWrite { name, value, .. } => {
                    let mut held = Vec::new();
                    passed_locals(ast, *value, &mut held);
                    if !held.is_empty() {
                        out.alias_writes.push((name.clone(), held));
                    }
                }
                // `reached_reads`: any `yield` under the body, operand or
                // not, with its direct local arguments.
                Node::Statements { span, kind: StatementsKind::Inert, .. } => {
                    if let Some(locals) = yields.get(span) {
                        out.yielded.extend(locals.iter().cloned());
                    }
                }
                _ => {}
            }
            stack.extend(crate::evaluator::children_of(node));
        }
        out
    };
    // What an in-body alias with a mutator receiver may hold, transitively.
    let through_aliases = |found: &BodyScan| -> HashSet<String> {
        let mut reached: HashSet<String> = found.receivers.clone();
        let mut held_out: HashSet<String> = HashSet::new();
        loop {
            let before = held_out.len();
            for (alias, held) in &found.alias_writes {
                if reached.contains(alias) {
                    held_out.extend(held.iter().cloned());
                    reached.extend(held.iter().cloned());
                }
            }
            if held_out.len() == before {
                break;
            }
        }
        held_out
    };
    let mut out: Vec<UnspelledMutation> = Vec::new();
    let mut push = |span: rigor_parse::Span,
                    until: usize,
                    closure: bool,
                    missing_keys: bool,
                    kind: FloorKind,
                    names: HashSet<String>| {
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort();
        let conditional = conditional_at(span);
        out.extend(names.into_iter().map(|name| UnspelledMutation {
            span,
            until,
            name,
            closure,
            conditional,
            missing_keys,
            kind,
        }));
    };
    for (_, n) in ast.iter() {
        match n {
            Node::Statements { span, kind: StatementsKind::Inert, .. }
                if statement_yields.contains(span) =>
            {
                let names: HashSet<String> = yields[span].iter().cloned().collect();
                push(*span, usize::MAX, false, false, FloorKind::Direct, names);
            }
            // `OpaqueMutation.floor`: the receiver handed to unread code.
            // The reference's `floor_after_written_local` also floors every
            // local that may hold the same object through a copy link
            // (`d = xs; d.send(name)` floors `xs` too).
            Node::Call { span, .. } if !opaque_receiver_locals(ast, n).is_empty() => {
                let names: HashSet<String> = opaque_receiver_locals(ast, n)
                    .into_iter()
                    .flat_map(|name| expand_aliases(&name, *span))
                    .collect();
                push(*span, usize::MAX, false, false, FloorKind::Direct, names);
            }
            // An opaque proc called with the local (`blk.call(xs)`,
            // `blk.(xs)`, `blk.call(k: xs)`): ADR-127's `OPAQUE_CALLEES`,
            // which the reference already floored at v0.4.8.
            Node::Call { receiver: Some(_), method, args, span, .. }
                if method == "call" && !args.is_empty() =>
            {
                let mut names: HashSet<String> = HashSet::new();
                for &a in args {
                    match ast.get(a) {
                        Node::LocalVariableRead { name, .. } => {
                            names.insert(name.clone());
                        }
                        _ => keyword_local_values(ast, a, &mut names),
                    }
                }
                push(*span, usize::MAX, false, false, FloorKind::Top, names);
            }
            Node::Lambda { body, span, .. } => {
                let found = scan(body, false);
                let mut top_names = through_aliases(&found);
                top_names.extend(found.stored_direct.iter().cloned());
                let opaque_only: HashSet<String> = found
                    .stored
                    .iter()
                    .filter(|name| !top_names.contains(*name))
                    .cloned()
                    .collect();
                push(*span, usize::MAX, true, false, FloorKind::Top, top_names);
                push(*span, usize::MAX, true, false, FloorKind::NoFloor, opaque_only);
                push(
                    *span,
                    usize::MAX,
                    true,
                    true,
                    FloorKind::NoFloor,
                    found.default_opened.clone(),
                );
            }
            Node::Call { block_body, block_span: Some(_), span, .. } if !block_body.is_empty() => {
                let found = scan(block_body, false);
                push(
                    *span,
                    usize::MAX,
                    true,
                    false,
                    FloorKind::Block,
                    through_aliases(&found),
                );
            }
            Node::BeginRescue { main_body, clauses, .. } if !clauses.is_empty() => {
                let found = scan(main_body, true);
                let mut names = through_aliases(&found);
                names.extend(found.receivers.iter().cloned());
                names.extend(found.yielded.iter().cloned());
                // One range per clause: a rebind in one clause says nothing
                // about its siblings. The floor also reaches the code after
                // the `begin`: the rescue entry's floor joins the body's
                // post-scope, so a read after the construct sees it too.
                for clause in clauses {
                    push(
                        clause.span,
                        usize::MAX,
                        false,
                        false,
                        FloorKind::Clause,
                        names.clone(),
                    );
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return out;
    }
    // A floor in one arm of an `if` whose other arm also floors the same
    // local runs on every path, so the reference's join keeps the class
    // (`if c; yield o; else; yield o; end; o.zork` still reports).
    let mut flags = Vec::with_capacity(out.len());
    for m in &out {
        // A lambda body does not run at its literal's creation; a floor
        // inside it is not a branch-arm floor of the enclosing scope.
        let inside_lambda = branches.iter().any(|&(ls, node)| {
            matches!(ast.get(node), Node::Lambda { .. })
                && ls.0 <= m.span.0
                && m.span.1 <= ls.1
                && ls != m.span
        });
        if m.kind == FloorKind::NoFloor || inside_lambda || !m.conditional {
            flags.push(false);
            continue;
        }
        let mut still_conditional = false;
        for &(bs, node) in &branches {
            if !(bs.0 <= m.span.0 && m.span.1 <= bs.1) {
                continue;
            }
            match ast.get(node) {
                Node::If { then_body, else_body, .. } => {
                    let g = branch_group(ast, node, m.span.0);
                    if g == 0 {
                        continue;
                    }
                    let other = if g == 1 { else_body } else { then_body };
                    let other_floors = span_hull(ast, other).is_some_and(|os| {
                        out.iter().any(|x| {
                            x.name == m.name
                                && os.0 <= x.span.0
                                && x.span.1 <= os.1
                        })
                    });
                    if !other_floors {
                        still_conditional = true;
                    }
                }
                Node::Case { branches, else_body, .. } => {
                    let g = branch_group(ast, node, m.span.0);
                    if g == 0 {
                        continue;
                    }
                    // Every other arm must END floored for the same local in
                    // the SAME floor state, as the reference's branch join
                    // keeps the floored class only when both sides carry the
                    // same type (`case c; when 1 then yield o; else yield o;
                    // end`). A closure floor or an opaque-callee argument
                    // floor is not the `yield` / opaque-receiver state, an
                    // absent `else` (the implicit nil arm), an arm whose
                    // floor is itself conditional, and a later rebind all
                    // leave that arm unfloored.
                    let arm_kind = |arm: &[NodeId]| -> Option<FloorKind> {
                        body_ends_floored(ast, &out, arm, &m.name, None)
                    };
                    let mut all_other_floor = true;
                    for (i, &b) in branches.iter().enumerate() {
                        if g == 10 + i as u32 {
                            continue;
                        }
                        let floors = match ast.get(b) {
                            Node::When { conditions, body, .. } => {
                                let after = body_ends_floored(
                                    ast, &out, conditions, &m.name, None,
                                );
                                body_ends_floored(ast, &out, body, &m.name, after)
                            }
                            Node::BeginRescue { body, .. } => arm_kind(body),
                            _ => arm_kind(std::slice::from_ref(&b)),
                        };
                        if floors != Some(m.kind) {
                            all_other_floor = false;
                            break;
                        }
                    }
                    if all_other_floor && g != 2 && arm_kind(else_body) != Some(m.kind) {
                        all_other_floor = false;
                    }
                    if !all_other_floor {
                        still_conditional = true;
                    }
                }
                Node::Logical { .. } => {
                    if branch_group(ast, node, m.span.0) != 0 {
                        still_conditional = true;
                    }
                }
                Node::Loop { .. } => still_conditional = true,
                _ => {}
            }
        }
        flags.push(still_conditional);
    }
    for (m, flag) in out.iter_mut().zip(flags) {
        m.conditional = flag;
    }
    // `argument_floor_writes`' immutable-literal rule.
    let mut written: HashSet<&str> = HashSet::new();
    let mut mutable_names: HashSet<&str> = HashSet::new();
    for (_, n) in ast.iter() {
        match n {
            Node::LocalVariableWrite { name, value, .. } => {
                written.insert(name.as_str());
                if !matches!(
                    ast.get(*value),
                    Node::IntegerLit { .. }
                        | Node::FloatLit { .. }
                        | Node::SymbolLit { .. }
                        | Node::NilLit { .. }
                        | Node::TrueLit { .. }
                        | Node::FalseLit { .. }
                ) {
                    mutable_names.insert(name.as_str());
                }
            }
            Node::LocalVariableOpWrite { name, .. } => {
                mutable_names.insert(name.as_str());
            }
            _ => {}
        }
    }
    out.retain(|m| {
        !written.contains(m.name.as_str()) || mutable_names.contains(m.name.as_str())
    });
    out
}

/// [`argument_floor_writes`] for the TOP-LEVEL scope: a call inside a
/// `def` / `class` / `module` body floors that scope's locals, not the
/// top-level ones. A block's call still counts (it may name a captured
/// top-level local; a name the block binds itself only over-widens).
pub(crate) fn toplevel_argument_floor(
    ast: &LoweredAst,
    source: &SourceIndex,
) -> Vec<(rigor_parse::Span, String)> {
    let (scopes, _) = toplevel_scope_filters(ast);
    let mut out = argument_floor_writes(ast, source);
    out.retain(|(w, _)| !scopes.covers(*w));
    // A call inside a block or lambda floors its captured top-level locals
    // at the enclosing top-level statement (upstream #2400): the block may
    // run before the continuation reads them, and the flat replay applies
    // rebinds at statement boundaries.
    let top_stmts: Vec<rigor_parse::Span> = match ast.get(ast.root()) {
        Node::Program { body, .. } => body.iter().map(|&id| ast.get(id).span()).collect(),
        _ => Vec::new(),
    };
    let outer_of = |span: rigor_parse::Span| -> rigor_parse::Span {
        top_stmts
            .iter()
            .filter(|b| b.0 <= span.0 && span.1 <= b.1)
            .min_by_key(|b| b.1 - b.0)
            .copied()
            .unwrap_or(span)
    };
    for (span, _) in &mut out {
        *span = outer_of(*span);
    }
    drop_inert_writes(ast, &mut out);
    out
}

/// The nodes whose value an OVER-APPROXIMATED callee floor may have made
/// less precise than the reference's (PR #481 review, scratch
/// `review/f/e03.rb`). [`argument_floor_writes`] floors a local the
/// reference may keep precise (its write census proves the callee
/// read-only). A floored local reads `Dynamic`, which fires nothing itself,
/// but a JOIN whose predicate the reference folds through that local keeps
/// both arms here: `go(h); w = h[:f] == "json" ? 1 : "s"; w.foo` reads
/// `"s" | 1` where the reference reads `"s"` — a matched row with another
/// message, or a `nil` arm the reference never has. The rules decline a
/// diagnostic whose judged value reaches one of these nodes
/// ([`diagnostic_reads_floor_taint`]).
///
/// Floored: a `(call, local)` entry the Pass-1e census does not prove (it
/// proves what the reference floors too), for a local some write of which
/// in its scope (the innermost `def`, or the top level) is a literal or
/// constant carrier the reference could fold through. Tainted: a join
/// (`if` / ternary / `case` / loop / `&&` / `||`) whose predicate's value
/// reaches a floored or tainted local; a local written inside a tainted
/// join's region, or from a value reaching a tainted join or local; to a
/// fixpoint. The result holds the tainted joins and every read of a
/// tainted local.
pub fn floor_tainted_reads(ast: &LoweredAst, source: &SourceIndex) -> FloorTaint {
    let floors = argument_floor_writes(ast, source);
    // Upstream #3347: the mutations no call site spells. The port's env
    // keeps the local's shape past these, so every read from the construct
    // on is tainted itself (not only what a join derives from it).
    let unspelled_writes = unspelled_mutation_writes(ast);
    if floors.is_empty() && unspelled_writes.is_empty() {
        return FloorTaint::default();
    }
    // Proven floors: the old positional census.
    let mut proven: HashSet<(rigor_parse::Span, String)> = HashSet::new();
    for (_, n) in ast.iter() {
        if let Node::Call { method, args, span, .. } = n {
            for (i, &a) in args.iter().enumerate() {
                if let Node::LocalVariableRead { name, .. } = ast.get(a) {
                    if source.method_mutates_param(method, i) {
                        proven.insert((*span, name.clone()));
                    }
                }
            }
        }
    }
    // The innermost `def` around a span, through a containment forest
    // rather than a scan of every def per query (rigor-rs#1107).
    let defs = SpanForest::new(
        ast.iter()
            .filter_map(|(_, n)| matches!(n, Node::Definition { .. }).then(|| n.span()))
            .collect(),
    );
    let scope_of = |s: rigor_parse::Span| defs.innermost_span(s);
    type Key = (Option<rigor_parse::Span>, String);
    // The scope a local lives in (PR #1406 review, cause 2): the innermost
    // literal block or lambda around the position that binds the name —
    // a parameter, a `;` block-local, or a local first written inside it —
    // else the innermost `def`. A name a closure only captures resolves
    // past it. Keying by `def` alone let a lambda-local `out` taint an
    // unrelated `out` after the lambda, or in a sibling block.
    let mut closure_names: Vec<HashSet<&str>> = Vec::new();
    let mut closure_spans: Vec<rigor_parse::Span> = Vec::new();
    for (_, n) in ast.iter() {
        match n {
            Node::Lambda { locals, span, .. } => {
                closure_spans.push(*span);
                closure_names.push(locals.iter().map(String::as_str).collect());
            }
            Node::Call { block_span: Some(block), block_locals, block_params, .. } => {
                closure_spans.push(*block);
                closure_names.push(
                    block_locals
                        .iter()
                        .map(String::as_str)
                        .chain(block_params.iter().map(|(name, _)| name.as_str()))
                        .collect(),
                );
            }
            _ => {}
        }
    }
    let closures = SpanForest::new(closure_spans.clone());
    let key_at = |name: &str, at: rigor_parse::Span| -> Key {
        let frame = scope_of(at);
        let owner = closures
            .containing(at)
            .into_iter()
            .map(|i| i as usize)
            .filter(|&i| closure_names[i].contains(name))
            .map(|i| closure_spans[i])
            // A closure outside the innermost `def` is another frame.
            .filter(|c| frame.is_none_or(|f| f.0 <= c.0 && c.1 <= f.1))
            .min_by_key(|c| c.1 - c.0);
        (owner.or(frame), name.to_string())
    };
    // Value roots, each with its local key.
    type Keyed = Vec<(NodeId, Option<Key>)>;
    // Locals with a literal / constant carrier write.
    let mut carriers: HashSet<Key> = HashSet::new();
    let mut string_carriers: HashSet<Key> = HashSet::new();
    for (_, n) in ast.iter() {
        if let Node::LocalVariableWrite { name, value, span, .. } = n {
            let mut root = *value;
            while let Node::Call { receiver: Some(r), .. } = ast.get(root) {
                root = *r;
            }
            if matches!(
                ast.get(root),
                Node::ArrayLit { .. }
                    | Node::HashLit { .. }
                    | Node::StringLit { .. }
                    | Node::ConstantRead { .. }
            ) {
                let key = key_at(name, *span);
                if matches!(ast.get(root), Node::StringLit { .. }) {
                    string_carriers.insert(key.clone());
                }
                carriers.insert(key);
            }
        }
    }
    // A multiple assignment binds its targets to slots of the right side
    // (`xs, ys = [1], 2`): any of them may hold a literal carrier.
    for (_, n) in ast.iter() {
        if let Node::MultiWrite { targets, span, .. } = n {
            for (name, _) in targets.bound_names() {
                carriers.insert(key_at(&name, *span));
            }
        }
    }
    let floored: HashSet<Key> = floors
        .into_iter()
        .filter(|f| !proven.contains(f))
        .map(|(s, name)| key_at(&name, s))
        .filter(|k| carriers.contains(k))
        .collect();
    // The unspelled floors, by key: the ranges whose reads are tainted,
    // each with whether the reference keeps the binding's class there.
    let mut unspelled: std::collections::HashMap<Key, Vec<(usize, usize, bool)>> =
        std::collections::HashMap::new();
    // `default=` in a lambda: ranges where a missing hash key reads the
    // opened default rather than `nil`.
    let mut default_opened: std::collections::HashMap<Key, Vec<(usize, usize)>> =
        std::collections::HashMap::new();
    // The earliest write of each key, for the closure rule below.
    let mut first_write: std::collections::HashMap<Key, usize> = std::collections::HashMap::new();
    for (_, n) in ast.iter() {
        if let Node::LocalVariableWrite { name, span, .. }
        | Node::LocalVariableOpWrite { name, span, .. } = n
        {
            let at = first_write.entry(key_at(name, *span)).or_insert(span.0);
            *at = (*at).min(span.0);
        }
    }
    for m in unspelled_writes {
        let at = (m.span.0, m.span.0 + 1);
        let key = if m.closure {
            // A lambda or block names a local of the scope AROUND it: the
            // key is read with the closure's own bindings set aside, and
            // only a local some write binds before the closure can be the
            // one its body mutates. A name first written inside the body
            // is the closure's own (`f = -> { out = []; out << 1 }` leaves
            // a later `out` alone). A parameter of the same name does not
            // hide the outer local from the reference (`xs = [1];
            // ->(xs) { xs << 2 }; xs[0].zork` is silent there), so it does
            // not here either.
            let frame = scope_of(at);
            let owner = closures
                .containing(at)
                .into_iter()
                .map(|i| i as usize)
                .filter(|&i| closure_names[i].contains(m.name.as_str()))
                .map(|i| closure_spans[i])
                .filter(|c| !(m.span.0 <= c.0 && c.1 <= m.span.1))
                .filter(|c| frame.is_none_or(|f| f.0 <= c.0 && c.1 <= f.1))
                .min_by_key(|c| c.1 - c.0);
            let key: Key = (owner.or(frame), m.name.clone());
            if first_write.get(&key).is_none_or(|&first| first >= m.span.0) {
                continue;
            }
            key
        } else {
            key_at(&m.name, at)
        };
        if !carriers.contains(&key) {
            continue;
        }
        if m.missing_keys {
            default_opened
                .entry(key)
                .or_default()
                .push((m.span.0, m.until));
        } else {
            // A conditional floor loses a shape's class on the reference's
            // join with the unfloored arm (`if c; yield o; end; o.zork` is
            // silent there); a literal String keeps its class (`"x" | String`
            // still reports).
            let keep_shape = !m.conditional || string_carriers.contains(&key);
            unspelled
                .entry(key)
                .or_default()
                .push((m.span.0, m.until, keep_shape));
        }
    }
    if floored.is_empty() && unspelled.is_empty() && default_opened.is_empty() {
        return FloorTaint::default();
    }
    let key_of = |id: NodeId| match ast.get(id) {
        Node::LocalVariableRead { name, span } => Some(key_at(name, *span)),
        _ => None,
    };
    // A value root with its key, computed once: the fixpoint below re-reads
    // every root per round.
    let keyed = |roots: Vec<NodeId>| -> Keyed {
        roots.into_iter().map(|r| (r, key_of(r))).collect()
    };
    // Every join: its node, the value roots of its predicate, its span.
    let mut conds: Vec<(NodeId, Keyed, rigor_parse::Span)> = Vec::new();
    for (id, n) in ast.iter() {
        let preds: Vec<NodeId> = match n {
            Node::If { predicate, .. } => vec![*predicate],
            Node::Case { predicate, branches, .. } => {
                let mut p: Vec<NodeId> = predicate.iter().copied().collect();
                for &b in branches {
                    if let Node::When { conditions, .. } = ast.get(b) {
                        p.extend_from_slice(conditions);
                    }
                }
                p
            }
            Node::Loop { predicate: Some(p), .. } => vec![*p],
            Node::Logical { left, .. } => vec![*left],
            _ => continue,
        };
        let mut roots = Vec::new();
        for p in preds {
            value_roots(ast, p, &mut roots);
        }
        if !roots.is_empty() {
            conds.push((id, keyed(roots), n.span()));
        }
    }
    let cond_spans = SpanForest::new(conds.iter().map(|(_, _, r)| *r).collect());
    // Each plain local write: its target, the joins around it, its value's
    // roots, and the value node.
    let mut writes: Vec<(Key, Vec<NodeId>, Keyed, rigor_parse::Span, NodeId)> = Vec::new();
    for (_, n) in ast.iter() {
        let (Node::LocalVariableWrite { name, value, span, .. }
        | Node::LocalVariableOpWrite { name, value, span, .. }) = n
        else {
            continue;
        };
        let around: Vec<NodeId> = cond_spans
            .containing(*span)
            .into_iter()
            .map(|i| conds[i as usize].0)
            .collect();
        let mut roots = Vec::new();
        value_roots(ast, *value, &mut roots);
        writes.push((key_at(name, *span), around, keyed(roots), *span, *value));
    }
    // Where an unspelled range ends (PR #1406 review, cause 1): at the end
    // of the first later plain write of the local that runs whenever
    // control passes it after the construct — every branching construct
    // around the write also holds the range's start, in the same arm. The
    // reference rebinds there, and the fresh binding is not floored.
    let branching = branching_nodes(ast);
    let plain_writes: Vec<(Key, rigor_parse::Span)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::LocalVariableWrite { name, span, .. } => Some((key_at(name, *span), *span)),
            _ => None,
        })
        .collect();
    // Jump targets for `break` / `next`: the innermost loop or block call
    // around the jump. A write inside that same target after the jump can be
    // skipped, so it does not end the floor range. (`redo` restarts the body,
    // so the rebind after it is reached before the loop can exit.)
    let jump_targets: Vec<(rigor_parse::Span, rigor_parse::Span)> = ast
        .iter()
        .filter_map(|(_, n)| {
            let (jspan, kind) = match n {
                Node::Statements {
                    span,
                    kind: StatementsKind::Jump(kind),
                    ..
                }
                | Node::Other {
                    span,
                    jump: Some(kind),
                } => (*span, *kind),
                _ => return None,
            };
            if !matches!(
                kind,
                rigor_parse::JumpKind::Break | rigor_parse::JumpKind::Next
            ) {
                return None;
            }
            let target = branching
                .iter()
                .filter(|&&(ts, node)| {
                    matches!(ast.get(node), Node::Loop { .. } | Node::Call { .. })
                        && ts.0 <= jspan.0
                        && jspan.1 <= ts.1
                })
                .min_by_key(|&&(ts, _)| ts.1 - ts.0)
                .map(|&(ts, _)| ts)?;
            Some((jspan, target))
        })
        .collect();
    let range_end = |key: &Key, from: usize, until: usize| -> usize {
        plain_writes
            .iter()
            .filter(|(k, w)| k == key && w.1 > from && w.0 < until)
            .filter(|(_, w)| {
                branching.iter().all(|&(span, node)| {
                    if !(span.0 <= w.0 && w.1 <= span.1) {
                        return true;
                    }
                    span.0 <= from
                        && from < span.1
                        && branch_group(ast, node, w.0) == branch_group(ast, node, from)
                })
            })
            .filter(|(_, w)| {
                !jump_targets.iter().any(|&(jspan, target)| {
                    from <= jspan.0
                        && jspan.1 <= w.0
                        && target.0 <= w.0
                        && w.1 <= target.1
                })
            })
            .map(|(_, w)| w.1)
            .min()
            .map_or(until, |end| end.min(until))
    };
    for (key, ranges) in unspelled.iter_mut() {
        for range in ranges.iter_mut() {
            range.1 = range_end(key, range.0, range.1);
        }
    }
    for (key, ranges) in default_opened.iter_mut() {
        for range in ranges.iter_mut() {
            range.1 = range_end(key, range.0, range.1);
        }
    }
    // A construct inside a loop whose floor survives to the loop's back edge
    // also floors the loop's earlier reads on the next iteration (row 5:
    // `while c; o[0].zork; o = [1]; yield o; end`).
    let loop_spans: Vec<rigor_parse::Span> = ast
        .iter()
        .filter_map(|(_, n)| matches!(n, Node::Loop { .. }).then(|| n.span()))
        .collect();
    let wraps: Vec<(Key, (usize, usize, bool))> = unspelled
        .iter()
        .flat_map(|(key, ranges)| {
            ranges.iter().filter_map(|&(from, until, keep)| {
                loop_spans.iter().find_map(|&lspan| {
                    if lspan.0 <= from && from < lspan.1 && until >= lspan.1 {
                        Some((key.clone(), (lspan.0, from, keep)))
                    } else {
                        None
                    }
                })
            })
        })
        .collect();
    for (key, range) in wraps {
        let ranges = unspelled.entry(key).or_default();
        if !ranges.contains(&range) {
            ranges.push(range);
        }
    }
    // A read in the OTHER arm of an `if` / `case` that holds the range's
    // start never runs after the construct, unless a loop, block or lambda
    // around that `if` / `case` can bring control back.
    let iterating: Vec<rigor_parse::Span> = branching
        .iter()
        .filter(|&&(_, node)| {
            matches!(ast.get(node), Node::Loop { .. } | Node::Lambda { .. } | Node::Call { .. })
        })
        .map(|&(span, _)| span)
        .collect();
    let exclusive_arm = |from: usize, at: usize| -> bool {
        branching.iter().any(|&(span, node)| {
            if !matches!(ast.get(node), Node::If { .. } | Node::Case { .. }) {
                return false;
            }
            if !(span.0 <= from && from < span.1 && span.0 <= at && at < span.1) {
                return false;
            }
            let (a, b) = (branch_group(ast, node, from), branch_group(ast, node, at));
            a != 0
                && b != 0
                && a != b
                && !iterating.iter().any(|m| m.0 <= span.0 && span.1 <= m.1)
        })
    };
    // An unspelled floor is positional: a read is wider than the
    // reference's only inside one of its key's ranges. So the key never
    // enters `tainted` (which is whole-scope); each root is tested where it
    // stands. `d = c` taken BEFORE the construct copies the shape the
    // reference still has, and `d` stays clean (PR #1406 review, cause 4).
    let in_unspelled =
        |unspelled: &std::collections::HashMap<Key, Vec<(usize, usize, bool)>>, id: NodeId, k: &Key| {
            let at = ast.get(id).span().0;
            unspelled.get(k).is_some_and(|ranges| {
                ranges.iter().any(|&(from, until, _)| {
                    from <= at && at < until && !exclusive_arm(from, at)
                })
            })
        };
    let keep_shape_at = |unspelled: &std::collections::HashMap<Key, Vec<(usize, usize, bool)>>,
                         id: NodeId,
                         k: &Key|
     -> bool {
        let at = ast.get(id).span().0;
        unspelled.get(k).is_some_and(|ranges| {
            let mut any = false;
            for &(from, until, keep) in ranges {
                if from <= at && at < until && !exclusive_arm(from, at) {
                    any = true;
                    if !keep {
                        return false;
                    }
                }
            }
            any
        })
    };
    let mut tainted: HashSet<Key> = floored.clone();
    // The keys a tainted join or value wrote (never a floored one).
    let mut derived: HashSet<Key> = HashSet::new();
    let mut tainted_joins: HashSet<NodeId> = HashSet::new();
    loop {
        let mut grown = false;
        for (cid, roots, _) in &conds {
            if !tainted_joins.contains(cid)
                && roots.iter().any(|(r, k)| {
                    k.as_ref()
                        .is_some_and(|k| tainted.contains(k) || in_unspelled(&unspelled, *r, k))
                })
            {
                tainted_joins.insert(*cid);
                grown = true;
            }
        }
        for (target, around, roots, wspan, value) in &writes {
            if derived.contains(target) || floored.contains(target) {
                continue;
            }
            let hit = around.iter().any(|c| tainted_joins.contains(c))
                || roots.iter().any(|(r, k)| {
                    tainted_joins.contains(r) || k.as_ref().is_some_and(|k| tainted.contains(k))
                });
            if hit {
                tainted.insert(target.clone());
                derived.insert(target.clone());
                grown = true;
                continue;
            }
            // A copy of an in-range read holds the same object: the target
            // is wider than the reference's from the end of this write on.
            let copies = roots
                .iter()
                .any(|(r, k)| k.as_ref().is_some_and(|k| in_unspelled(&unspelled, *r, k)));
            if copies {
                // A call on an in-range read hands back a value typed
                // through the floored binding (`o.first` is `Dynamic` on
                // the reference's `Array[Dynamic[Integer]]`), so its class
                // is unknown too; a plain copy keeps the class.
                let element_call = matches!(
                    ast.get(*value),
                    Node::Call { receiver: Some(_), method, .. }
                        if ELEMENT_READ_METHODS.contains(&method.as_str())
                );
                if element_call {
                    if !derived.contains(target) {
                        tainted.insert(target.clone());
                        derived.insert(target.clone());
                        grown = true;
                    }
                    continue;
                }
                let keep_shape = roots.iter().all(|(r, k)| {
                    let Some(k) = k else { return true };
                    if !in_unspelled(&unspelled, *r, k) {
                        return true;
                    }
                    keep_shape_at(&unspelled, *r, k)
                });
                let range = (wspan.1, range_end(target, wspan.1, usize::MAX), keep_shape);
                let ranges = unspelled.entry(target.clone()).or_default();
                if !ranges.contains(&range) {
                    ranges.push(range);
                    grown = true;
                }
            }
        }
        if !grown {
            break;
        }
    }
    let mut out: HashSet<NodeId> = tainted_joins;
    let mut shape_only: HashSet<NodeId> = HashSet::new();
    for (id, _) in ast.iter() {
        if let Some(k) = key_of(id) {
            // A floored local alone reads `Dynamic` and fires nothing; only
            // a local a tainted join wrote carries a wider-than-reference
            // value.
            // An unspelled floor: the env still holds the shape, so the
            // read itself is the wider-than-reference value, in its range.
            let ranged = in_unspelled(&unspelled, id, &k);
            let joined = derived.contains(&k);
            if ranged || joined {
                out.insert(id);
            }
            // The reference's floor keeps the class (`[1]` becomes
            // `Array[Dynamic[Integer]]`, `"x"` `String`): only the shape
            // is unknown at such a read. A conditional floor of a shape
            // loses the class on the reference's join.
            if ranged && !joined && keep_shape_at(&unspelled, id, &k) {
                shape_only.insert(id);
            }
        }
    }
    // `default=` in a lambda opens the hash's missing keys: a read of a
    // key that is not in the literal shape's known keys sees the default
    // (a known key keeps its value and still reports).
    if !default_opened.is_empty() {
        let mut known_keys: HashMap<Key, HashSet<String>> = HashMap::new();
        for (_, n) in ast.iter() {
            if let Node::LocalVariableWrite { name, value, span, .. } = n {
                if let Node::HashLit { elements, assoc_keys, .. } = ast.get(*value) {
                    let entry = known_keys.entry(key_at(name, *span)).or_default();
                    for &e in elements {
                        if !assoc_keys.contains(&e) {
                            continue;
                        }
                        match ast.get(e) {
                            Node::SymbolLit { value, .. } => {
                                entry.insert(format!("s:{value}"));
                            }
                            Node::StringLit { value, .. } => {
                                entry.insert(format!("t:{value}"));
                            }
                            Node::IntegerLit { value: Some(i), .. } => {
                                entry.insert(format!("i:{i}"));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        for (_, n) in ast.iter() {
            let Node::Call { receiver: Some(r), method, args, .. } = n else {
                continue;
            };
            if !matches!(method.as_str(), "[]" | "fetch" | "dig") {
                continue;
            }
            let Node::LocalVariableRead { name, span } = ast.get(*r) else {
                continue;
            };
            let key = key_at(name, *span);
            let Some(ranges) = default_opened.get(&key) else {
                continue;
            };
            let at = ast.get(*r).span().0;
            if !ranges.iter().any(|&(from, until)| from <= at && at < until) {
                continue;
            }
            let known = args.first().and_then(|&a| match ast.get(a) {
                Node::SymbolLit { value, .. } => Some(format!("s:{value}")),
                Node::StringLit { value, .. } => Some(format!("t:{value}")),
                Node::IntegerLit { value: Some(i), .. } => Some(format!("i:{i}")),
                _ => None,
            });
            if !known.is_some_and(|k| known_keys.get(&key).is_some_and(|ks| ks.contains(&k))) {
                out.insert(*r);
            }
        }
    }
    FloorTaint { nodes: out, shape_only }
}

/// Methods whose result is one of the receiver's elements (`Array#first`,
/// `Hash#[]`, …): on a floored binding that element's class is unknown, so a
/// copy of the call result is fully tainted, not merely shape-only.
const ELEMENT_READ_METHODS: &[&str] = &[
    "first", "last", "[]", "at", "fetch", "dig", "pop", "shift", "sample", "min", "max", "find",
    "detect",
];

/// The join of two paths' floor states: the same kind keeps that floor
/// state; anything else (one side unfloored or a different kind) collapses.
fn join_floor_kind(
    left: Option<FloorKind>,
    right: Option<FloorKind>,
) -> Option<FloorKind> {
    match (left, right) {
        (Some(a), Some(b)) if a == b => Some(a),
        _ => None,
    }
}

/// The floor state `name` ends in at the END of `body` on every path, given
/// the state it already had at entry. Mirrors the reference's per-arm
/// post-scope join: a floor only carries its class out of an arm when no
/// later plain rebind on that path replaces it, and a nested conditional
/// arm keeps a floor state only when all its own arms agree on it.
fn body_ends_floored(
    ast: &LoweredAst,
    floors: &[UnspelledMutation],
    ids: &[NodeId],
    name: &str,
    mut floored: Option<FloorKind>,
) -> Option<FloorKind> {
    for &id in ids {
        floored = node_ends_floored(ast, floors, id, name, floored);
    }
    floored
}

fn node_ends_floored(
    ast: &LoweredAst,
    floors: &[UnspelledMutation],
    id: NodeId,
    name: &str,
    floored: Option<FloorKind>,
) -> Option<FloorKind> {
    let node = ast.get(id);
    let span = node.span();
    let floor_kind = floors
        .iter()
        .filter(|m| m.name == name && m.span == span && !m.missing_keys)
        .map(|m| m.kind)
        .find(|&k| k != FloorKind::NoFloor);
    if let Some(kind) = floor_kind {
        return Some(kind);
    }
    match node {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => floored,
        Node::Statements { body, .. } => body_ends_floored(ast, floors, body, name, floored),
        Node::If { then_body, else_body, .. } => join_floor_kind(
            body_ends_floored(ast, floors, then_body, name, floored),
            body_ends_floored(ast, floors, else_body, name, floored),
        ),
        Node::Case { branches, else_body, .. } => {
            let mut joined: Option<Option<FloorKind>> = None;
            for &b in branches {
                let result = match ast.get(b) {
                    Node::When { conditions, body, .. } => {
                        let after = body_ends_floored(ast, floors, conditions, name, floored);
                        body_ends_floored(ast, floors, body, name, after)
                    }
                    Node::BeginRescue { body, .. } => {
                        body_ends_floored(ast, floors, body, name, floored)
                    }
                    _ => node_ends_floored(ast, floors, b, name, floored),
                };
                joined = Some(match joined {
                    None => result,
                    Some(prev) => join_floor_kind(prev, result),
                });
            }
            let else_state = body_ends_floored(ast, floors, else_body, name, floored);
            match joined {
                None => else_state,
                Some(prev) => join_floor_kind(prev, else_state),
            }
        }
        Node::BeginRescue {
            main_body,
            clauses,
            ensure_body,
            ..
        } => {
            let mut after = body_ends_floored(ast, floors, main_body, name, floored);
            for clause in clauses {
                after = join_floor_kind(
                    after,
                    body_ends_floored(ast, floors, &clause.body, name, floored),
                );
            }
            if !ensure_body.is_empty() {
                after = body_ends_floored(ast, floors, ensure_body, name, after);
            }
            after
        }
        Node::Loop { body, .. } => {
            if body.iter().any(|&b| node_may_rebind(ast, b, name)) {
                None
            } else {
                floored
            }
        }
        Node::Logical { .. } | Node::Lambda { .. } => floored,
        Node::LocalVariableWrite { name: n, .. } | Node::LocalVariableOpWrite { name: n, .. } => {
            if n == name {
                None
            } else {
                floored
            }
        }
        Node::MultiWrite { targets, .. } => {
            if targets.bound_names().iter().any(|(n, _)| n == name) {
                None
            } else {
                floored
            }
        }
        Node::UnmodeledWrite { names, .. } => {
            if names.iter().any(|n| n == name) {
                None
            } else {
                floored
            }
        }
        Node::Call {
            receiver, args, ..
        } => {
            let mut after = floored;
            if let Some(r) = receiver {
                after = node_ends_floored(ast, floors, *r, name, after);
            }
            for &a in args {
                after = node_ends_floored(ast, floors, a, name, after);
            }
            after
        }
        _ => floored,
    }
}

/// Whether any write of the local `name` sits in the subtree of `id`.
fn node_may_rebind(ast: &LoweredAst, id: NodeId, name: &str) -> bool {
    match ast.get(id) {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => false,
        Node::LocalVariableWrite { name: n, .. } | Node::LocalVariableOpWrite { name: n, .. } => {
            n == name
        }
        Node::MultiWrite { targets, .. } => {
            targets.bound_names().iter().any(|(n, _)| n == name)
        }
        Node::UnmodeledWrite { names, .. } => names.iter().any(|n| n == name),
        Node::Loop { index, .. } => index.iter().any(|(n, _)| n == name),
        _ => crate::evaluator::children_of(ast.get(id))
            .into_iter()
            .any(|c| node_may_rebind(ast, c, name)),
    }
}

/// The constructs under which a statement may not run, or may run more
/// than once, for the range arithmetic of an unspelled floor
/// ([`floor_tainted_reads`]): `(span, node)` of every `if` / `case` /
/// `begin` with clauses / `&&` `||` / loop / block call / lambda.
fn branching_nodes(ast: &LoweredAst) -> Vec<(rigor_parse::Span, NodeId)> {
    ast.iter()
        .filter_map(|(id, n)| {
            let branching = match n {
                Node::If { .. } | Node::Case { .. } | Node::Logical { .. } | Node::Loop { .. } => true,
                Node::Lambda { .. } => true,
                Node::Call { block_span, .. } => block_span.is_some(),
                Node::BeginRescue { clauses, ensure_body, .. } => {
                    !clauses.is_empty() || !ensure_body.is_empty()
                }
                _ => false,
            };
            branching.then(|| (n.span(), id))
        })
        .collect()
}

/// Which exclusive part of a branching node `pos` lies in: `1` / `2` for an
/// `if`'s arms, `10 + i` for a `case` branch or a `rescue` clause, `1` /
/// `2` for a `begin`'s body / `ensure`, `1` for the right operand of `&&`
/// / `||`, `0` for anything else (a predicate, a loop or block body).
fn branch_group(ast: &LoweredAst, node: NodeId, pos: usize) -> u32 {
    let within = |ids: &[NodeId]| match (ids.first(), ids.last()) {
        (Some(&first), Some(&last)) => {
            ast.get(first).span().0 <= pos && pos < ast.get(last).span().1
        }
        _ => false,
    };
    match ast.get(node) {
        Node::If { then_body, else_body, .. } => {
            if within(then_body) {
                1
            } else if within(else_body) {
                2
            } else {
                0
            }
        }
        Node::Case { branches, else_body, .. } => {
            for (i, &b) in branches.iter().enumerate() {
                let span = ast.get(b).span();
                if span.0 <= pos && pos < span.1 {
                    return 10 + i as u32;
                }
            }
            if within(else_body) { 2 } else { 0 }
        }
        Node::BeginRescue { main_body, clauses, ensure_body, .. } => {
            for (i, clause) in clauses.iter().enumerate() {
                if clause.span.0 <= pos && pos < clause.span.1 {
                    return 10 + i as u32;
                }
            }
            if within(ensure_body) {
                2
            } else if within(main_body) {
                1
            } else {
                0
            }
        }
        Node::Logical { right, .. } => {
            let span = ast.get(*right).span();
            u32::from(span.0 <= pos && pos < span.1)
        }
        _ => 0,
    }
}

/// The nodes an expression's VALUE may come from: a local read, a join
/// (and its arms), a literal container's elements, a call's receiver (and
/// a receiverless call's arguments, which a parameter-bound return may
/// hand back). An interpolation, an explicit-receiver call's arguments, a
/// splat and a predicate are not value sources.
fn value_roots(ast: &LoweredAst, id: NodeId, out: &mut Vec<NodeId>) {
    match ast.get(id) {
        Node::LocalVariableRead { .. } => out.push(id),
        Node::If { then_body, else_body, .. } => {
            out.push(id);
            for &e in then_body.iter().chain(else_body) {
                value_roots(ast, e, out);
            }
        }
        Node::Case { branches, else_body, .. } => {
            out.push(id);
            for &b in branches {
                if let Node::When { body, .. } = ast.get(b) {
                    for &e in body {
                        value_roots(ast, e, out);
                    }
                }
            }
            for &e in else_body {
                value_roots(ast, e, out);
            }
        }
        Node::Logical { left, right, .. } => {
            out.push(id);
            value_roots(ast, *left, out);
            value_roots(ast, *right, out);
        }
        Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
            if let Some(&last) = body.last() {
                value_roots(ast, last, out);
            }
        }
        Node::BeginRescue { body, .. } => {
            if let Some(&last) = body.last() {
                value_roots(ast, last, out);
            }
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            for &e in elements {
                value_roots(ast, e, out);
            }
        }
        Node::LocalVariableWrite { value, .. } | Node::LocalVariableOpWrite { value, .. } => {
            value_roots(ast, *value, out);
        }
        Node::Call { receiver: Some(r), .. } => value_roots(ast, *r, out),
        Node::Call { receiver: None, args, .. } => {
            for &a in args {
                value_roots(ast, a, out);
            }
        }
        _ => {}
    }
}

/// Which part of the expression a diagnostic judges, for
/// [`diagnostic_reads_floor_taint`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaintAnchor {
    /// The receiver of the call whose method name starts at the anchor
    /// (`call.undefined-method`, `call.wrong-arity`,
    /// `call.possible-nil-receiver`).
    Receiver,
    /// Its receiver, judged by CLASS only (`call.undefined-method`,
    /// `call.wrong-arity`): a receiver that is itself a shape-only read
    /// ([`FloorTaint`]) keeps the row — the reference reports `upcas` on
    /// the floored `String` as it does on `"x"` (PR #1406 review, cause 5).
    ReceiverClass,
    /// Its receiver and arguments (`call.argument-type-mismatch`,
    /// `call.raise-non-exception`).
    ReceiverAndArguments,
    /// Every node starting at the anchor (a flow rule's predicate).
    Expression,
}

/// [`floor_tainted_reads`]' answer: the nodes whose value may be less
/// precise on the reference, and among them the local reads where only the
/// SHAPE is — an unspelled floor (upstream #3347) keeps the binding's
/// class, so a row that depends on the class alone still holds there.
#[derive(Default)]
pub struct FloorTaint {
    nodes: HashSet<NodeId>,
    shape_only: HashSet<NodeId>,
}

impl FloorTaint {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Whether the value a diagnostic anchored at `start` judges may come from
/// a [`floor_tainted_reads`] node ([`value_roots`]). Over-matching only
/// declines more.
pub fn diagnostic_reads_floor_taint(
    ast: &LoweredAst,
    start: usize,
    anchor: TaintAnchor,
    taint: &FloorTaint,
) -> bool {
    let tainted = &taint.nodes;
    let mut roots: Vec<NodeId> = Vec::new();
    for (id, n) in ast.iter() {
        match anchor {
            TaintAnchor::Expression => {
                if n.span().0 == start {
                    value_roots(ast, id, &mut roots);
                    // A predicate's fold reads every operand.
                    if let Node::Call { args, .. } = n {
                        for &a in args {
                            value_roots(ast, a, &mut roots);
                        }
                    }
                }
            }
            _ => {
                if let Node::Call { receiver, args, message_span, .. } = n {
                    if message_span.0 == start {
                        if let Some(r) = receiver {
                            if anchor == TaintAnchor::ReceiverClass && taint.shape_only.contains(r)
                            {
                                continue;
                            }
                            value_roots(ast, *r, &mut roots);
                        }
                        if anchor == TaintAnchor::ReceiverAndArguments {
                            for &a in args {
                                value_roots(ast, a, &mut roots);
                            }
                        }
                    }
                }
            }
        }
    }
    roots.iter().any(|r| tainted.contains(r))
}

/// rigor-rs#363, re-measured at v0.4.7: whether a mutation at `span` inside
/// a lexical loop's `break` argument stays off the post-loop scope (the
/// locals-only `join_break_scopes`). At v0.4.7 only a compound ATTRIBUTE
/// write (`break h.default ||= 0`, a `Node::AttrWrite`) keeps the indexed
/// record there; a mutator CALL — `break h.merge!(…)`, `h.clear`,
/// `h.delete(:a)`, `h.compare_by_identity`, `(h.default = 0)`, `h[:a] << 2`,
/// `for …; break h.store(:a, 9)`, a block's `h[:a] = 9` — drops it on both
/// v0.4.6 and v0.4.7 (scratch `frag/brk/t05`–`t16`, `brk3/w1`–`w7`).
/// Answering `false` only keeps a drop, so it can never add a diagnostic.
pub(crate) fn break_join_suppresses(ast: &LoweredAst, span: rigor_parse::Span, method: &str) -> bool {
    ast.locals_only_suppresses(span, is_content_mutator(method))
        && ast.iter().any(|(_, n)| matches!(n, Node::AttrWrite { span: s, .. } if *s == span))
}

/// Receiver methods whose result is never the receiver nor one of its
/// elements, and which write nothing: a parameter read only through these is
/// read-only for [`ReadonlyPositions`]. `to_s` / `to_a` / `to_h` are out
/// (they may return the receiver: `CalleeWriteCensus::SELF_RETURNERS`).
const READONLY_METHODS: &[&str] = &[
    "size", "length", "count", "empty?", "any?", "none?", "nil?", "key?", "has_key?",
    "include?", "member?", "is_a?", "kind_of?", "instance_of?", "respond_to?", "frozen?",
    "hash", "==", "!=", "eql?", "equal?", "inspect",
];

/// Store methods whose result is their receiver: a parameter handed to one
/// on another parameter is held, not written (`acc.push(flag)`).
const HOLDING_STORES: &[&str] = &["push", "<<", "append", "unshift", "add"];

/// The argument positions of a call the reference keeps reading precisely
/// after it: a receiverless call of a name exactly one project body answers
/// (a plain top-level `def` of this file with plain positional parameters,
/// no `method_missing` anywhere), made at the top level or in a top-level
/// `def` outside any block, whose parameter at that position the def only
/// reads ([`READONLY_METHODS`] receivers, or a [`HOLDING_STORES`] argument
/// on another parameter the def only stores into or reads). The reference's
/// write census finds no write there, so its floor leaves the local alone
/// (`def ro(h) = h.size; ro(h7); h7[:a].upcase` still fires). Everything
/// else is empty: an allow-list, so a shape it does not name floors.
///
/// What the answer scans the file for is built once per file here and the
/// per-def answer memoized, so a file of N such calls costs O(N log N), not
/// one whole-arena scan per call (rigor-rs#1103).
struct ReadonlyPositions<'a> {
    ast: &'a LoweredAst,
    /// A call inside one of these is out: a class / module body, a lambda,
    /// a block body's hull, an anonymous (non-top-level) def.
    call_scopes: SpanCover,
    /// A def strictly inside one of these is not top-level: a class /
    /// module / def / lambda / call.
    def_scopes: SpanCover,
    /// Every named `Definition`, by name.
    defs: HashMap<&'a str, Vec<NodeId>>,
    /// Every node as `(start, end, id)`, start-sorted: the nodes inside a
    /// def's span without a scan.
    by_start: Vec<(usize, usize, NodeId)>,
    /// Per def: the parameter positions the def only reads, or `None` when
    /// the def is not top-level or a node in its span is unlinked.
    per_def: HashMap<NodeId, Option<HashSet<usize>>>,
}

impl<'a> ReadonlyPositions<'a> {
    fn new(ast: &'a LoweredAst) -> ReadonlyPositions<'a> {
        let mut call_scopes = Vec::new();
        let mut def_scopes = Vec::new();
        let mut defs: HashMap<&'a str, Vec<NodeId>> = HashMap::new();
        let mut by_start = Vec::new();
        for (id, n) in ast.iter() {
            let s = n.span();
            by_start.push((s.0, s.1, id));
            match n {
                Node::ClassDef { .. } | Node::ModuleDef { .. } | Node::Lambda { .. } => {
                    call_scopes.push(s);
                    def_scopes.push(s);
                }
                Node::Call { block_body, .. } => {
                    if !block_body.is_empty() {
                        if let Some(h) = span_hull(ast, block_body) {
                            call_scopes.push(h);
                        }
                    }
                    def_scopes.push(s);
                }
                Node::Definition { name, .. } => {
                    match name {
                        Some(name) => defs.entry(name.as_str()).or_default().push(id),
                        None => call_scopes.push(s),
                    }
                    def_scopes.push(s);
                }
                _ => {}
            }
        }
        by_start.sort_unstable();
        ReadonlyPositions {
            ast,
            call_scopes: SpanCover::new(call_scopes),
            def_scopes: SpanCover::new(def_scopes),
            defs,
            by_start,
            per_def: HashMap::new(),
        }
    }

    /// The exempt argument positions of `call` (see the type's doc).
    fn of(&mut self, source: &SourceIndex, call: &Node) -> HashSet<usize> {
        let none = HashSet::new();
        let Node::Call { receiver: None, method, args, span, args_plain_positional: true, .. } =
            call
        else {
            return none;
        };
        if !source.unique_project_body(method) {
            return none;
        }
        // The call's context: no class/module body, block, lambda or
        // non-top-level def around it.
        if self.call_scopes.covers(*span) {
            return none;
        }
        let Some(&[def_id]) = self.defs.get(method.as_str()).map(Vec::as_slice) else {
            return none;
        };
        let Node::Definition { params: Some(names), .. } = self.ast.get(def_id) else {
            return none;
        };
        if names.len() != args.len() {
            return none;
        }
        if !self.per_def.contains_key(&def_id) {
            let answer = self.def_readonly_params(def_id);
            self.per_def.insert(def_id, answer);
        }
        let Some(Some(params)) = self.per_def.get(&def_id) else {
            return none;
        };
        params
            .iter()
            .copied()
            .filter(|&i| matches!(self.ast.get(args[i]), Node::LocalVariableRead { .. }))
            .collect()
    }

    /// The positions of `def_id`'s parameters the def only reads, whatever
    /// the call passes; `None` when no call of it has any.
    fn def_readonly_params(&self, def_id: NodeId) -> Option<HashSet<usize>> {
        let ast = self.ast;
        let Node::Definition {
            name: def_name,
            params: Some(names),
            body: def_body,
            span: dspan,
            ..
        } = ast.get(def_id)
        else {
            return None;
        };
        let returned = def_name
            .as_deref()
            .filter(|name| crate::callee_returns::returns_counted(name))
            .map(|_| crate::callee_returns::returned_local_names(ast, def_body))
            .unwrap_or_default();
        // The def itself sits at the top level: no scope node encloses it.
        if self.def_scopes.strictly_covers(*dspan) {
            return None;
        }
        // Parent links over the def's subtree.
        let mut parent: HashMap<NodeId, NodeId> = HashMap::new();
        let mut stack = vec![def_id];
        let mut seen: HashSet<NodeId> = HashSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let mut kids = Vec::new();
            node_child_ids(ast.get(id), &mut kids);
            for k in kids {
                parent.entry(k).or_insert(id);
                stack.push(k);
            }
        }
        // Every node inside the def's span must be linked: an unlinked read
        // could be anywhere.
        let lo = self.by_start.partition_point(|e| e.0 < dspan.0);
        let hi = self.by_start.partition_point(|e| e.0 <= dspan.1);
        let in_def: Vec<(NodeId, &Node)> = self.by_start[lo..hi]
            .iter()
            .filter(|e| e.2 != def_id && e.1 <= dspan.1)
            .map(|e| (e.2, ast.get(e.2)))
            .collect();
        if in_def.iter().any(|(id, _)| !seen.contains(id)) {
            return None;
        }
        let rebound = |p: &str| {
            in_def.iter().any(|(_, n)| match n {
                Node::LocalVariableWrite { name, .. } | Node::LocalVariableOpWrite { name, .. } => {
                    name == p
                }
                Node::MultiWrite { targets, .. } => {
                    targets.bound_names().iter().any(|(b, _)| b == p)
                }
                Node::UnmodeledWrite { names, .. } => names.iter().any(|b| b == p),
                _ => false,
            })
        };
        let reads = |p: &str| -> Vec<NodeId> {
            in_def
                .iter()
                .filter(|(_, n)| matches!(n, Node::LocalVariableRead { name, .. } if name == p))
                .map(|(id, _)| *id)
                .collect()
        };
        let read_only_receiver = |id: NodeId| match parent.get(&id).map(|&p| ast.get(p)) {
            Some(Node::Call { receiver: Some(r), method, block_body, .. }) => {
                *r == id && block_body.is_empty() && READONLY_METHODS.contains(&method.as_str())
            }
            _ => false,
        };
        let store_receiver = |id: NodeId| match parent.get(&id).map(|&p| ast.get(p)) {
            Some(Node::Call { receiver: Some(r), method, block_body, .. }) => {
                *r == id && block_body.is_empty() && HOLDING_STORES.contains(&method.as_str())
            }
            _ => false,
        };
        // A parameter the def only stores into or reads: nothing takes an
        // element back out of it.
        let store_only = |q: &str| {
            !rebound(q)
                && reads(q).into_iter().all(|id| read_only_receiver(id) || store_receiver(id))
        };
        let held_by_store = |id: NodeId, p: &str| match parent.get(&id).map(|&x| ast.get(x)) {
            Some(Node::Call { receiver: Some(r), method, args, block_body, .. })
                if block_body.is_empty()
                    && HOLDING_STORES.contains(&method.as_str())
                    && args.contains(&id) =>
            {
                matches!(ast.get(*r), Node::LocalVariableRead { name, .. }
                    if name != p && names.contains(name) && store_only(name))
            }
            _ => false,
        };
        let mut out = HashSet::new();
        for (i, p) in names.iter().enumerate() {
            if rebound(p) || returned.contains(p) {
                continue;
            }
            if reads(p).into_iter().all(|id| read_only_receiver(id) || held_by_store(id, p)) {
                out.insert(i);
            }
        }
        Some(out)
    }
}

/// The methods whose argument a receiver local holds afterwards (the
/// `holds` table of [`argument_floor_writes`]).
const FLOOR_STORE_METHODS: &[&str] = &[
    "<<", "push", "append", "unshift", "prepend", "insert", "[]=", "store", "concat", "add",
    "merge!", "update", "replace",
];

/// Whether a call of `method` may run a project body (or code no def shows)
/// against its arguments. See [`argument_floor_writes`].
fn call_may_floor(
    ast: &LoweredAst,
    source: &SourceIndex,
    has_receiver: bool,
    method: &str,
    args: &[NodeId],
) -> bool {
    if source.call_may_mutate_arguments(method) {
        return true;
    }
    match method {
        // A receiverless `call` is a self-call to a def of that name;
        // `instance_exec` and the rest run their block on any receiver.
        "call" => has_receiver,
        "instance_exec" | "class_exec" | "module_exec" => true,
        "send" | "__send__" | "public_send" => match ast.get(args[0]) {
            Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
                source.call_may_mutate_arguments(value)
            }
            _ => true,
        },
        _ => false,
    }
}

/// The locals whose object `id`'s value may be: a bare read, through a
/// literal container, a splat carrier, a conditional arm, an assignment's
/// value or a `tap` / `itself` receiver. See [`argument_floor_writes`].
fn passed_locals(ast: &LoweredAst, id: NodeId, out: &mut Vec<String>) {
    match ast.get(id) {
        Node::LocalVariableRead { name, .. } => out.push(name.clone()),
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            for &e in elements {
                passed_locals(ast, e, out);
            }
        }
        Node::Statements { body, .. } => {
            for &e in body {
                passed_locals(ast, e, out);
            }
        }
        Node::If { then_body, else_body, .. } => {
            for &e in then_body.iter().chain(else_body) {
                passed_locals(ast, e, out);
            }
        }
        Node::Logical { left, right, .. } => {
            passed_locals(ast, *left, out);
            passed_locals(ast, *right, out);
        }
        // An `else` arm lowers as a `BeginRescue` carrier.
        // `body` already holds every rescue clause's statements (#963).
        Node::BeginRescue { body, .. } => {
            for &e in body {
                passed_locals(ast, e, out);
            }
        }
        Node::Case { branches, else_body, .. } => {
            for &e in branches.iter().chain(else_body) {
                passed_locals(ast, e, out);
            }
        }
        Node::When { body, .. } => {
            for &e in body {
                passed_locals(ast, e, out);
            }
        }
        Node::LocalVariableWrite { value, .. } | Node::LocalVariableOpWrite { value, .. } => {
            passed_locals(ast, *value, out);
        }
        Node::Call { receiver: Some(r), method, .. } if method == "tap" || method == "itself" => {
            passed_locals(ast, *r, out);
        }
        _ => {}
    }
}

/// Extend a lexical self-qualified name with a nested class/module `name`,
/// mirroring the `SourceIndex` qualified-owner walk so the flow-eval self context
/// and the fold table agree (`Some("Gitlab")` + `"Database"` -> `Gitlab::
/// Database`). An empty enclosing prefix (top level) yields the bare name.
pub(crate) fn qualify_self(prefix: Option<&str>, name: &str) -> String {
    match prefix {
        Some(p) if !p.is_empty() => format!("{p}::{name}"),
        _ => name.to_string(),
    }
}

/// Widen (to `Dynamic`) every tracked local whose write span is contained in
/// `span` — the conservative invalidation a control-flow construct applies.
/// The `writes` entries that can lie inside `span`: the tables
/// [`Typer::class_narrowing_pass`] / [`Typer::collection_shape_snapshots`]
/// thread are start-sorted, so this is a binary search, not a linear scan —
/// a flat generated file used to pay a whole-table scan once per
/// `if`/`case`/call (rigor-rs#424). Callers keep their own
/// `wspan.0 >= span.0 && wspan.1 <= span.1` filter — the slice is only a
/// superset bound (an entry starting inside may end past `span`).
pub(crate) fn writes_within(
    writes: &[(rigor_parse::Span, String)],
    span: rigor_parse::Span,
) -> &[(rigor_parse::Span, String)] {
    let lo = writes.partition_point(|(w, _)| w.0 < span.0);
    let hi = writes.partition_point(|(w, _)| w.0 <= span.1);
    &writes[lo..hi.max(lo)]
}

pub(crate) fn widen_flow_writes<'w>(
    writes: impl Iterator<Item = &'w (rigor_parse::Span, String)>,
    span: rigor_parse::Span,
    env: &mut TypeEnv,
    interner: &mut Interner,
) {
    let u = interner.untyped();
    for (wspan, name) in writes {
        if span.0 <= wspan.0 && wspan.1 <= span.1 {
            env.insert(Rc::from(name.as_str()), u);
            crate::match_facts::drop_local(env, name);
        }
    }
}

/// Upstream #1837 (rigor #1231 / #1457, `widen_clause_entry`): a `rescue`
/// arm runs after the `begin` body raised from any point in it, and an
/// `ensure` clause after the body, its `else` or a rescue arm raised or
/// finished, so the clause reads each local those wrote as `Dynamic[top]`.
/// `region` is the span of the writing statements (the protected body for a
/// rescue arm; everything before the `ensure` statements for an `ensure`).
/// A write inside a `def` / `class` / `module` nested in the region belongs to
/// another scope and does not count; a block's write does (it may rebind an
/// outer local). Only a name `env` already binds, to something other than
/// `Dynamic[top]`, is rebound. `writes` may over-approximate the reference's
/// rebind set (it carries in-place mutations): every extra name only widens,
/// which can take a diagnostic away and never adds one.
pub(crate) fn widen_clause_entry(
    writes: &[(rigor_parse::Span, String)],
    region: rigor_parse::Span,
    scope_spans: &[rigor_parse::Span],
    env: &mut TypeEnv,
    interner: &mut Interner,
) {
    let u = interner.untyped();
    let inside = |outer: rigor_parse::Span, inner: rigor_parse::Span| {
        outer.0 <= inner.0 && inner.1 <= outer.1
    };
    for (wspan, name) in writes {
        if !inside(region, *wspan)
            || scope_spans.iter().any(|s| inside(region, *s) && inside(*s, *wspan))
        {
            continue;
        }
        if let Some(ty) = env.get_mut(name.as_str()) {
            *ty = u;
        }
    }
}

/// Drop the `Array.new`-provenance of every local whose write span is contained
/// in `span` — the `penv` counterpart of [`widen_flow_writes`] (a reassignment
/// inside `span` invalidates the "still bound to `Array.new(nominal)`" fact).
pub(crate) fn widen_penv_writes(
    writes: &[(rigor_parse::Span, String)],
    span: rigor_parse::Span,
    penv: &mut HashSet<String>,
) {
    for (wspan, name) in writes {
        if span.0 <= wspan.0 && wspan.1 <= span.1 {
            penv.remove(name);
        }
    }
}

/// Join two branch environments: a binding survives only when both sides map it
/// to the IDENTICAL `TypeId`; every disagreement, and every local bound in only
/// one branch, widens to `Dynamic`. This is the branch-merge that makes a
/// surviving `Type::Constant` sound to witness as always-truthy/falsey.
pub(crate) fn join_flow_envs(a: &TypeEnv, b: &TypeEnv, interner: &mut Interner) -> TypeEnv {
    let u = interner.untyped();
    let mut out = TypeEnv::with_capacity(a.len());
    for (k, av) in a {
        if crate::match_facts::is_fact_key(k) {
            // A local match fact survives only when both arms hold it.
            if let Some(bv) = b.get(k) {
                if bv == av {
                    out.insert(k.clone(), *av);
                }
            }
            continue;
        }
        let v = match b.get(k) {
            Some(bv) if bv == av => *av,
            _ => u,
        };
        out.insert(k.clone(), v);
    }
    for k in b.keys() {
        if !a.contains_key(k) && !crate::match_facts::is_fact_key(k) {
            out.insert(k.clone(), u);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Indexed stored-slot narrowing (rigor-rs#325) — the port of the reference's
// `IndexedNarrowing` side table (`indexed_narrowing.rb` +
// `Scope#with_indexed_narrowing`). A `h[k] ||= v` that evaluated inline
// records `h[k] -> narrow_truthy(h[k]) | v`; a later `h[k]` reads it.
// The record lives in the flat `TypeEnv` under a synthetic key that can
// never collide with a local name, so env joins intersect it away for
// free and rebind/mutator invalidation is an env edit.
// ---------------------------------------------------------------------------

// The flat-env key encoder now lives with its authority, `Scope`'s indexed
// table (`scope::indexed_narrowing_key`). The legacy reproducer and the
// check-env splice still address records by this string, so keep the crate
// path stable.
pub(crate) use crate::scope::indexed_narrowing_key;

/// Drop every indexed narrowing rooted at `name` — the reference's
/// `Scope#without_indexed_narrowings_for`: a rebind of `name` or a
/// shape-mutator call on it invalidates all of its slot records.
pub fn drop_indexed_narrowings(env: &mut TypeEnv, name: &str) {
    let prefix = format!("{name}\u{1f}");
    env.retain(|k, _| !k.starts_with(prefix.as_str()));
}

/// [`drop_indexed_narrowings`] for several roots in ONE `env` pass — a
/// `retain` per name scans the whole env each time, which is quadratic
/// when a retry edge declines hundreds of locals at one site
/// (rigor-rs#1003).
pub fn drop_indexed_narrowings_for(env: &mut TypeEnv, names: &[&str]) {
    let roots: HashSet<&str> = names.iter().copied().collect();
    env.retain(|k, _| match k.find('\u{1f}') {
        Some(i) => !roots.contains(&k[..i]),
        None => true,
    });
}

/// `IndexedNarrowing.stable_key` (`indexed_narrowing.rb:63`): the literal
/// `ShapeKey` an index argument names — Symbol / String / Integer literals
/// only (`STABLE_KEY_NODES`); a variable, splat or interpolated key
/// declines. Symbols use `unescaped` here (the reference's `node.unescaped.to_sym`);
/// type pins and `HashShape` keys use `raw` (`symbol_type_for` / `static_hash_key`).
pub(crate) fn stable_index_key(node: &Node) -> Option<ShapeKey> {
    match node {
        Node::SymbolLit { value, .. } => Some(ShapeKey::Sym(value.clone())),
        Node::StringLit { broken: Some(bytes), .. } => Some(ShapeKey::BrokenStr(bytes.to_vec())),
        Node::StringLit { value, .. } => Some(ShapeKey::Str(value.clone())),
        Node::IntegerLit {
            value: Some(v), ..
        } => Some(ShapeKey::Int(*v)),
        _ => None,
    }
}

/// `IndexedNarrowing.element_address` (`indexed_narrowing.rb:198`): the
/// `(receiver_local, literal_key)` address of a single-key element read
/// `h[k]` — or of a compound index write `h[k] ||= v`, whose stored value
/// IS that element — bare (parentheses are already unwrapped at lower
/// time). `None` for any other receiver shape, a missing `[]` argument, a
/// `h[k] { }` read with a block, or a multi-index form.
pub(crate) fn element_slot(ast: &LoweredAst, id: NodeId) -> Option<(String, ShapeKey)> {
    let (receiver, key_node) = match ast.get(id) {
        Node::Call {
            receiver: Some(r),
            method,
            args,
            block_body,
            ..
        } if method == "[]" && args.len() == 1 && block_body.is_empty() => (*r, args[0]),
        Node::IndexWrite {
            receiver: Some(r),
            indices,
            ..
        } if indices.len() == 1 => (*r, indices[0]),
        _ => return None,
    };
    let Node::LocalVariableRead { name, .. } = ast.get(receiver) else {
        return None;
    };
    stable_index_key(ast.get(key_node)).map(|key| (name.clone(), key))
}

/// A `h[k] ||= v` write that evaluated inline (`operand`): records
/// `h[k] -> narrow_truthy(h[k]) | v` under [`indexed_narrowing_key`].
#[derive(Clone, Debug)]
pub(crate) struct SlotWrite {
    /// The `IndexWrite` node's id — the scope filters key on it.
    pub id: NodeId,
    /// The write's whole span — the same key `mutations` applies it under.
    pub span: rigor_parse::Span,
    /// The receiver local (`h`).
    pub name: String,
    /// The literal index (`:a`).
    pub key: ShapeKey,
    /// The receiver node — `slot_stored_type` reads `receiver[k]` through it
    /// for the `current` half (`index_read_type`).
    pub receiver: NodeId,
    /// The single index node.
    pub key_node: NodeId,
    /// The rvalue node.
    pub value: NodeId,
}

/// A `h[k].<mutator>` or `h[k][j] = v` call — the reference's
/// `widen_mutated_slot`: the mutator widens the RECORDED slot's value
/// (`MutationWidening.widen_for_mutator` + the `string_slot_floor`
/// fallback), never the receiver binding.
#[derive(Clone, Debug)]
pub(crate) struct SlotMutation {
    /// The call node's id — the scope filters key on it.
    pub id: NodeId,
    /// The call's whole span.
    pub span: rigor_parse::Span,
    /// The slot's receiver local (`h`).
    pub name: String,
    /// The slot's literal key.
    pub key: ShapeKey,
    /// The mutator method (`<<`, `[]=`, `strip!`, …).
    pub method: String,
}

/// A mutator call whose receiver is an element-read chain the slot table
/// cannot express — a chained read (`b[0][0] << 1`), a `first` / `last` /
/// `dig` step, a non-literal key (`h[k] << 1`) — upstream v0.4.7's
/// `ElementReadWidening.widen_element_read`: the mutator widens the element
/// the chain selects inside the root local's literal-shape carrier.
#[derive(Clone, Debug)]
pub(crate) struct ElementReadMutation {
    /// The call's whole span.
    pub span: rigor_parse::Span,
    /// The chain's root local (`b`).
    pub name: String,
    /// The chain's steps, outermost first.
    pub steps: Vec<rigor_parse::ElementReadStep>,
    /// The mutator method (`<<`, `[]=`, `map!`, …).
    pub method: String,
}

// Calls whose result is their receiver — upstream #2677
// `AliasMutationFloor::SELF_RETURNERS` (`CalleeWriteCensus`'s reading),
// generated as `CENSUS_RECEIVER_RESULTS`.

/// Calls `send` / `public_send` / `__send__` spell —
/// `AliasMutationFloor.literal_send_target` / `CalleeWriteCensus.
/// literal_send?` (#2335 / #2677).
const SEND_SELECTORS: &[&str] = &["send", "public_send", "__send__"];

/// The method a literal-target `send` makes — upstream
/// `AliasMutationFloor.literal_send_target`: a `send` / `public_send` /
/// `__send__` with no block whose first argument is a Symbol or String
/// literal IS the named call (`a.send(:push, x)` is `a.push(x)`); anything
/// else (a computed selector, a block, a splat the lowering leaves in
/// `args`) names no method.
pub(crate) fn literal_send_target(ast: &LoweredAst, node: &Node) -> Option<String> {
    let Node::Call {
        method,
        args,
        block_body,
        block_span,
        ..
    } = node
    else {
        return None;
    };
    // Upstream's `call_node.block.nil?` — ANY block (a literal `{ }`, even
    // an empty-bodied one, or a `&expr` pass) declines the literal-target
    // reading. `block_body` alone misses `send(:push, 2) { }` — an empty
    // block still has `block_span` (rigor-rs#603).
    if !SEND_SELECTORS.contains(&method.as_str())
        || block_span.is_some()
        || !block_body.is_empty()
    {
        return None;
    }
    match args.first().map(|a| ast.get(*a)) {
        Some(Node::SymbolLit { value, .. }) | Some(Node::StringLit { value, .. }) => {
            Some(value.clone())
        }
        _ => None,
    }
}

/// `AliasMutationFloor`'s `SELECTION_DEPTH`: a selection nested deeper
/// reads as no local upstream.
const SELECTION_DEPTH: u32 = 6;

/// The locals `node`'s value may evaluate to — upstream
/// `AliasMutationFloor.each_may_be`: the local itself, a write of it
/// (upstream's `ReceiverAlias.candidates` answers a local write by the
/// variable it leaves — `g = (h = f)` links `g`-`h` while `h`-`f` rides the
/// inner write's own bind), one branch of a selection that may answer it
/// (`if`/`unless`/ternary, `||`/`&&`, `case`/`when`, `case`/`in`, a
/// `begin` body's own/rescue/`else` statements, a `rescue` modifier's two
/// operands), a statement sequence's tail, or a call that answers its
/// receiver. A `dup`/`a.size`/container read hands nothing on whole, so
/// it contributes no name.
///
/// Where upstream takes each branch's LAST statement the port reads the
/// whole arm — a superset that only ever links MORE, the
/// silence-safe direction the `if` arm already took.
pub(crate) fn may_be_locals(ast: &LoweredAst, id: NodeId, out: &mut Vec<String>) {
    may_be_locals_at(ast, id, 0, out);
}

fn may_be_locals_at(ast: &LoweredAst, id: NodeId, depth: u32, out: &mut Vec<String>) {
    if depth > SELECTION_DEPTH {
        return;
    }
    match ast.get(id) {
        Node::LocalVariableRead { name, .. } => out.push(name.clone()),
        Node::LocalVariableWrite { name, .. }
        | Node::LocalVariableOpWrite { name, .. } => out.push(name.clone()),
        Node::Call {
            receiver: Some(r),
            method,
            args,
            block_span,
            ..
        } => {
            if let Some((_, indices)) =
                ARGUMENT_RESULTS.iter().find(|(name, _)| *name == method.as_str())
            {
                for &index in *indices {
                    if let Some(&arg) = args.get(index) {
                        may_be_locals_at(ast, arg, depth + 1, out);
                    }
                }
            }
            let receiver_result = RECEIVER_RESULTS.iter().any(|(group, names)| {
                names.contains(&method.as_str())
                    && (*group == "always" || (*group == "with_block" && block_span.is_some()))
            }) || (block_span.is_some()
                && matches!(method.as_str(), "then" | "yield_self"));
            if receiver_result {
                may_be_locals_at(ast, *r, depth + 1, out);
            }
        }
        Node::If {
            then_body, else_body, ..
        } => {
            // Upstream `selection_branches` yields the `then` statements
            // plus the `subsequent` (else/elsif chain).
            for arm in then_body.iter().chain(else_body) {
                may_be_locals_at(ast, *arm, depth + 1, out);
            }
        }
        Node::Logical { left, right, .. } => {
            may_be_locals_at(ast, *left, depth + 1, out);
            may_be_locals_at(ast, *right, depth + 1, out);
        }
        // `case`/`when` and `case`/`in` — upstream `selection_branches`'
        // `CaseNode`/`CaseMatchNode` row: each condition's statements plus
        // the `else` clause.
        Node::Case {
            branches, else_body, ..
        } => {
            for arm in branches {
                match ast.get(*arm) {
                    Node::When { body, .. } => {
                        if let Some(last) = body.last() {
                            may_be_locals_at(ast, *last, depth + 1, out);
                        }
                    }
                    // An `in` clause's reused `BeginRescue` carrier:
                    // `body[0]` is the pattern (never a value), the rest
                    // its statements.
                    Node::BeginRescue { body, .. } => {
                        if let Some(last) = body[1.min(body.len())..].last() {
                            may_be_locals_at(ast, *last, depth + 1, out);
                        }
                    }
                    _ => may_be_locals_at(ast, *arm, depth + 1, out),
                }
            }
            if let Some(last) = else_body.last() {
                may_be_locals_at(ast, *last, depth + 1, out);
            }
        }
        // A real `begin` — upstream `begin_branches`: the protected body,
        // each rescue clause's statements, and the `else` — never the
        // `ensure` (it contributes no value) and never a clause's
        // exception designators. The reused carriers (a multi-statement
        // parens, an `else`, an `in` clause) share the shape with
        // `main_body == body`, no clauses and no ensure — reading
        // `main_body` alone unwraps them to their last statements, which
        // is what upstream's `ParenthesesNode`/`ElseNode` rows answer.
        Node::BeginRescue {
            body,
            main_body,
            ensure_body,
            clauses,
            ..
        } => {
            // Upstream answers each section's LAST statement — a non-last
            // write like `when 1 then s = f; +"x"` names nothing there,
            // and reading it floors `f` where the oracle keeps its pin
            // (`for "ab"`, not `for String`; review F1).
            if let Some(last) = main_body.last() {
                may_be_locals_at(ast, *last, depth + 1, out);
            }
            for c in clauses {
                if let Some(last) = c.body.last() {
                    may_be_locals_at(ast, *last, depth + 1, out);
                }
            }
            // The `else` statements ride `body` between the clause parts
            // (exceptions + bodies) and the `ensure` tail.
            let clause_len: usize = clauses
                .iter()
                .map(|c| c.exceptions.len() + c.body.len())
                .sum();
            let else_start = main_body.len() + clause_len;
            let else_end = body.len() - ensure_body.len();
            if let Some(last) = body[else_start.min(else_end)..else_end].last() {
                may_be_locals_at(ast, *last, depth + 1, out);
            }
        }
        // A statement sequence's value is its last statement — upstream
        // `StatementsNode` answers `[node.body.last]`.
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } => {
            if let Some(last) = body.last() {
                may_be_locals_at(ast, *last, depth + 1, out);
            }
        }
        // A `rescue` MODIFIER — upstream `selection_branches` yields both
        // `[expression, rescue_expression]`; the `Recovered` carrier's
        // children are those two operands' contents. Any OTHER `Recovered`
        // carrier (`super`, a splat, `defined?`) names nothing — upstream
        // `ReceiverAlias.candidates` answers [] for it.
        Node::Statements {
            body,
            kind: StatementsKind::Recovered,
            ..
        } if ast.is_rescue_modifier(id) => {
            for s in body {
                may_be_locals_at(ast, *s, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// `ReceiverAlias.candidates`' LOCAL names — the locals a mutator call's
/// receiver EXPRESSION may evaluate to (`ReceiverAlias.mutated_reads` for
/// the local half): a read or write of the local itself (`(g = f) << 2`,
/// `(g ||= f) << 2`), one arm of an `if`/`unless`/ternary or `||`/`&&`
/// selection (`(c ? g : h) << 2`), or the last statement of a parenthesized
/// sequence. Every other form names no local the copy-link floor can carry.
/// Returns whether a NON-LOCAL candidate was also seen (an ivar read or
/// write anywhere in the walk, a cvar/gvar at the direct receiver): then
/// upstream `receiver_targets` answers `targets(nil)` — the aliased set the
/// port does not model — so the caller marks the locals it found but flags
/// the span `non_floorable` (the mark never propagates over copy links).
/// Depth-capped like upstream's `WALK_DEPTH_CAP`.
pub(crate) fn receiver_alias_locals(ast: &LoweredAst, id: NodeId, out: &mut Vec<String>) -> bool {
    let mut non_local = false;
    receiver_alias_locals_at(ast, id, 0, out, true, &mut non_local);
    non_local
}

fn receiver_alias_locals_at(
    ast: &LoweredAst,
    id: NodeId,
    depth: u32,
    out: &mut Vec<String>,
    direct: bool,
    non_local: &mut bool,
) {
    if depth > SELECTION_DEPTH {
        return;
    }
    let mut push = |name: &String| {
        if !out.contains(name) {
            out.push(name.clone());
        }
    };
    match ast.get(id) {
        // `variable_write?` — a local write answers the variable it leaves.
        Node::LocalVariableRead { name, .. }
        | Node::LocalVariableWrite { name, .. }
        | Node::LocalVariableOpWrite { name, .. } => push(name),
        // An ivar read or write is a candidate that is not a local —
        // `mutated_reads` includes it wherever the walk reaches it
        // (`variable_write?` covers ivar writes too). A cvar/gvar counts
        // only AS the direct receiver (`NON_ALIASED_READS` /
        // `non_aliased_write?` read the unwrapped head, never a branch
        // that selects it).
        Node::InstanceVariableWrite { .. } => *non_local = true,
        Node::VariableRead { name, .. } | Node::VariableWrite { name, .. } => {
            // `name` carries the sigil: `@x` is the ivar read; `@@x`/`$x`
            // count only in the direct position.
            if (name.starts_with('@') && !name.starts_with("@@")) || direct {
                *non_local = true;
            }
        }
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } => {
            if let Some(last) = body.last() {
                receiver_alias_locals_at(ast, *last, depth + 1, out, false, non_local);
            }
        }
        // A multi-statement parens or an `else` clause unwraps to its
        // last statement; the carrier shape is shared with `begin`/`in`,
        // which name nothing — `is_paren_carrier` / `is_else_carrier`
        // tell them apart. The parens peel keeps the `direct` position
        // (upstream's `mutated_reads` unwraps it for `NON_ALIASED_READS`);
        // a selection arm does not.
        Node::BeginRescue { body, .. }
            if ast.is_paren_carrier(id) || ast.is_else_carrier(id) =>
        {
            if let Some(last) = body.last() {
                receiver_alias_locals_at(
                    ast,
                    *last,
                    depth + 1,
                    out,
                    direct && ast.is_paren_carrier(id),
                    non_local,
                );
            }
        }
        Node::If {
            then_body, else_body, ..
        } => {
            // Upstream takes each arm's LAST statement (`statements`,
            // `subsequent`).
            if let Some(last) = then_body.last() {
                receiver_alias_locals_at(ast, *last, depth + 1, out, false, non_local);
            }
            if let Some(last) = else_body.last() {
                receiver_alias_locals_at(ast, *last, depth + 1, out, false, non_local);
            }
        }
        Node::Logical { left, right, .. } => {
            receiver_alias_locals_at(ast, *left, depth + 1, out, false, non_local);
            receiver_alias_locals_at(ast, *right, depth + 1, out, false, non_local);
        }
        _ => {}
    }
}

/// The SIGILLED names a mutator's receiver may evaluate to — `@x` at any
/// selection depth, `@@c`/`$g` only in the direct (or parens-unwrapped)
/// position, mirroring [`receiver_alias_locals`]'s walk shape. The
/// mutation tables mark these exactly like a bare-local receiver
/// (rigor-rs#891): the reference's `MutationWidening` widens an
/// ivar/cvar/gvar binding the call mutates (`@x << "t"` on `@x = "s"`
/// reads `String`), and the port's sigilled bindings need the same
/// invalidation or they leak the stale literal carrier. Kept SEPARATE
/// from `receiver_alias_locals` on purpose: the alias-mutation floor's
/// upstream `targets(nil)` semantics keep a MIXED candidate set
/// (`(c ? f : @a) << 2`) non-floorable, which pushing sigilled names
/// into the shared walk would break.
pub(crate) fn sigilled_alias_targets(ast: &LoweredAst, id: NodeId, out: &mut Vec<String>) {
    sigilled_alias_targets_at(ast, id, 0, out, true);
}

fn sigilled_alias_targets_at(
    ast: &LoweredAst,
    id: NodeId,
    depth: u32,
    out: &mut Vec<String>,
    direct: bool,
) {
    if depth > SELECTION_DEPTH {
        return;
    }
    let mut push = |name: &String| {
        if !out.contains(name) {
            out.push(name.clone());
        }
    };
    match ast.get(id) {
        // `variable_write?` covers ivar writes too; a cvar/gvar write
        // counts only in the direct position.
        Node::InstanceVariableWrite { name, .. } => push(name),
        Node::VariableRead { name, .. } | Node::VariableWrite { name, .. } => {
            if (name.starts_with('@') && !name.starts_with("@@")) || direct {
                push(name);
            }
        }
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } => {
            if let Some(&last) = body.last() {
                sigilled_alias_targets_at(ast, last, depth + 1, out, false);
            }
        }
        Node::BeginRescue { body, .. }
            if ast.is_paren_carrier(id) || ast.is_else_carrier(id) =>
        {
            if let Some(&last) = body.last() {
                sigilled_alias_targets_at(
                    ast,
                    last,
                    depth + 1,
                    out,
                    direct && ast.is_paren_carrier(id),
                );
            }
        }
        Node::If {
            then_body, else_body, ..
        } => {
            if let Some(&last) = then_body.last() {
                sigilled_alias_targets_at(ast, last, depth + 1, out, false);
            }
            if let Some(&last) = else_body.last() {
                sigilled_alias_targets_at(ast, last, depth + 1, out, false);
            }
        }
        Node::Logical { left, right, .. } => {
            sigilled_alias_targets_at(ast, *left, depth + 1, out, false);
            sigilled_alias_targets_at(ast, *right, depth + 1, out, false);
        }
        _ => {}
    }
}

/// Copy links `bound, c = …` inside a multi-assign: each `Local` (or
/// `Nested`) target pairs positionally with its `ArrayLit` element —
/// `b, c = a, 1` links `b` to `a`. A non-array RHS (`b, c = a`) binds
/// elements, which the slice does not model; a splat slot binds a fresh
/// remainder array, which links nothing.
fn multi_target_alias_links(
    ast: &LoweredAst,
    targets: &rigor_parse::MultiTargets,
    elements: &[NodeId],
    span: rigor_parse::Span,
    out: &mut Vec<(rigor_parse::Span, String, String)>,
) {
    for (target, element) in targets.lefts.iter().zip(elements.iter()) {
        match target {
            rigor_parse::MultiTarget::Local { name, .. } => {
                let mut sources = Vec::new();
                may_be_locals(ast, *element, &mut sources);
                out.extend(sources.into_iter().map(|s| (span, name.clone(), s)));
            }
            rigor_parse::MultiTarget::Nested(nested) => {
                if let Node::ArrayLit {
                    elements: nested_elems,
                    ..
                } = ast.get(*element)
                {
                    multi_target_alias_links(ast, nested, nested_elems, span, out);
                }
            }
            rigor_parse::MultiTarget::Ivar { .. }
            | rigor_parse::MultiTarget::ClassVariable { .. }
            | rigor_parse::MultiTarget::GlobalVariable { .. }
            | rigor_parse::MultiTarget::Index { .. }
            | rigor_parse::MultiTarget::Ignored { .. }
            | rigor_parse::MultiTarget::CallTarget { .. } => {}
        }
    }
}

/// Upstream v0.4.8 (`alias_mutation_floor.rb`, #2677) — the copy links
/// `bound = source` whose names then may hold ONE object, so a mutation
/// through either reaches the other local's binding. Covers the
/// `LocalVariableWrite` value forms upstream's `SiteCollector` links:
/// a bare read, a self-returning call (`tap`/`itself`/`freeze`/`to_a`/
/// `to_h`/`to_s`), a selection branch (`if`/`ternary`, `||`, `&&`), a
/// `||=`/`&&=` write, and a positional multi-assign target — in every
/// local scope, not only the top level (a `def` body's own copy+mutation
/// floors the same way upstream; a name-keyed link may over-link across
/// scopes, the silence-safe direction). The full upstream scan also
/// links container elements, ivars, arguments and foreign locals; the
/// port's slice covers the copy link only (see
/// `docs/notes/20261115-repin-v048.md` §3). `(write span, bound, source)`.
pub(crate) fn toplevel_alias_links(
    ast: &LoweredAst,
) -> Vec<(rigor_parse::Span, String, String)> {
    let mut out = Vec::new();
    for (_, n) in ast.iter() {
        match n {
            Node::LocalVariableWrite {
                name, value, span, ..
            } => {
                let mut sources = Vec::new();
                may_be_locals(ast, *value, &mut sources);
                out.extend(sources.into_iter().map(|s| (*span, name.clone(), s)));
            }
            Node::LocalVariableOpWrite {
                name,
                value,
                op: rigor_parse::OpWriteKind::Or | rigor_parse::OpWriteKind::And,
                span,
            } => {
                let mut sources = Vec::new();
                may_be_locals(ast, *value, &mut sources);
                out.extend(sources.into_iter().map(|s| (*span, name.clone(), s)));
            }
            // A direct sigilled copy (`$h = $g`, `@x = c`, and either side
            // a local) makes the local reachable through an object the
            // named-local census cannot itself mutate. The reference keeps
            // the sigil out of its local link table and instead counts the
            // write value as handed-on; keyed by name, the same adjacency is
            // the conservative top-level slice here.
            Node::VariableWrite { name, value, span, .. }
            | Node::InstanceVariableWrite { name, value, span, .. } => {
                let mut sources = Vec::new();
                may_be_locals(ast, *value, &mut sources);
                if let Node::VariableRead { name: source, .. } = ast.get(*value) {
                    sources.push(source.clone());
                }
                out.extend(sources.into_iter().map(|s| (*span, name.clone(), s)));
            }
            Node::MultiWrite {
                targets, value, span, ..
            } => {
                if let Node::ArrayLit { elements, .. } = ast.get(*value) {
                    multi_target_alias_links(ast, targets, elements, *span, &mut out);
                } else {
                    // `g, h = f` — upstream `value_bound` binds EVERY
                    // target to each name the RHS may be (the precise
                    // element shapes are out of the slice); `g << x`
                    // floors `f` on the oracle.
                    let mut sources = Vec::new();
                    may_be_locals(ast, *value, &mut sources);
                    if !sources.is_empty() {
                        let mut bound = Vec::new();
                        targets.collect_bound_names(&mut bound);
                        for (name, _) in bound {
                            out.extend(
                                sources.iter().cloned().map(|s| (*span, name.clone(), s)),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A mutator call the alias floor (`floor_alias_linked`) may trigger on —
/// `(span, receiver local, method, part_only)` — collected WITHOUT the
/// scope and shadow filters the named tables apply: a mutation inside a
/// block or `def` body may still reach a shared object upstream's
/// `aliased_at` says a deferred-closure call sees (`[1].each { b = a;
/// b << "s" }` floors `a`, oracle-measured). `part_only` marks the
/// element-path mutations (`f[0] << x`), floored on a copy only under
/// `mutable_parts`.
#[derive(Clone, Debug)]
pub(crate) struct AliasMutation {
    pub span: rigor_parse::Span,
    pub name: String,
    pub method: String,
    pub part_only: bool,
}

/// The indexed-narrowing facts one file contributes (rigor-rs#325).
#[derive(Default)]
pub(crate) struct IndexedFlow {
    /// The `h[k] ||= v` records — `eval_index_or_write`'s
    /// `with_indexed_narrowing` half.
    pub slot_writes: Vec<SlotWrite>,
    /// The span of every `operand`-flagged `IndexWrite` — including the
    /// `slot_writes` — the lenient carrier mint applies to (an evaluated
    /// `h[k] op= v` mints `h`'s nominal rather than `Dynamic` exactly as
    /// `eval_index_write` widens the receiver).
    pub operand_spans: HashSet<rigor_parse::Span>,
    /// Element-mutator calls on a recorded slot.
    pub slot_mutations: Vec<SlotMutation>,
    /// Element-mutator calls through every other element-read chain,
    /// sorted by span start.
    pub element_reads: Vec<ElementReadMutation>,
    /// The span of every `def` / `class` / `module` / `class <<` node — the
    /// reference's `SCOPE_BODY_NODES`, whose writes are another scope's
    /// ([`widen_clause_entry`], upstream #1837).
    pub scope_spans: Vec<rigor_parse::Span>,
    /// Upstream #2677 copy links `bound = source` (see
    /// [`toplevel_alias_links`]). Filled by the check flow after the dead
    /// filter; empty for every other consumer.
    pub alias_links: Vec<(rigor_parse::Span, String, String)>,
    /// [`Self::alias_links`] indexed by name (rigor-rs#605): every link
    /// name interned once, and per name id the `(link span, other end)`
    /// pairs in link order — the reach walk visits a name's own links
    /// instead of scanning the file's every link per hop.
    pub alias_link_index: AliasLinkIndex,
    /// rigor-rs#605 — `(mutation span, name) -> reach`: the alias reach
    /// depends on the AST and the links alone, never on the env, so a
    /// replayed mutation (`check_env_at` re-lands every in-span mutation
    /// per site) reuses the first walk's answer.
    pub alias_reach_memo: AliasReachMemo,
    /// Mutator calls the alias floor may trigger on (see
    /// [`AliasMutation`]), in every scope — the named `flow.mutations` /
    /// `slot_mutations` tables' filters do not apply to a mutation whose
    /// receiver is a block- or def-local bound to a shared object.
    pub alias_mutations: Vec<AliasMutation>,
    /// Any shape-mutator call span and effective method (the held-local
    /// floor triggers on these too, even when the receiver names no local).
    pub held_mutations: Vec<(rigor_parse::Span, String)>,
    /// Locals handed to another holder at a site (`(site span, names)`):
    /// deferred-closure captures, container-literal elements, reflective
    /// receivers, write values. Upstream `AliasMutationFloor`'s `held`.
    pub held_locals: Vec<(rigor_parse::Span, Vec<String>)>,
    /// Scopes whose body calls `binding` / `eval` / a frame-name call: every
    /// local is aliased (`held = ALL`).
    pub held_all_spans: Vec<rigor_parse::Span>,
    /// Locals whose binding may hold an object from elsewhere (a non-fresh
    /// value, an operator/multi write, a block/lambda parameter).
    pub foreign_names: HashSet<String>,
    /// Spans whose `[]=` mark must NOT floor aliased copies: the compound
    /// index writes (`h[k] ||= v` / `&&=` / `op=` — every [`Node::IndexWrite`]
    /// is one; a plain `h[k] = v` stays a `[]=` [`Node::Call`]). Upstream's
    /// floor triggers only on `CallNode` shape mutators and the plain
    /// index store — `g[:b] += 9` leaves `f`'s slot `1` on the oracle
    /// (review finding, oracle-verified).
    pub non_floorable: std::collections::HashSet<rigor_parse::Span>,
    /// `(mutator call span -> message_loc start)` — upstream `offset_of`'
    /// `call_node.message_loc`, the offset a mutation's reach test
    /// compares link keys against (`alias_floor_reaches`, rigor-rs#603):
    /// a copy inside the RECEIVER (`(g = f) << 2`) ran before `<<` fired.
    /// Only `Node::Call` mutations get an entry; every other mark reads
    /// its own span start.
    pub mutation_offsets: std::collections::HashMap<rigor_parse::Span, usize>,
    /// `(mutation span -> node)` for every candidate mutator `Call` and
    /// every `IndexWrite` — the site a mutation's `arg_types`
    /// (`mutator_arg_types` / `index_write_arg_types`, rigor-rs#771) read
    /// its call arguments / index arguments + rvalue from. Keyed by the
    /// whole-node span the `mutations` table carries.
    pub arg_sites: std::collections::HashMap<rigor_parse::Span, NodeId>,
}

impl IndexedFlow {
    /// The [`Self::element_reads`] entries inside `span`, by binary search
    /// on the start-sorted table.
    pub(crate) fn element_reads_within(
        &self,
        span: rigor_parse::Span,
    ) -> impl Iterator<Item = (usize, &ElementReadMutation)> {
        let lo = self.element_reads.partition_point(|m| m.span.0 < span.0);
        self.element_reads[lo..]
            .iter()
            .enumerate()
            .take_while(move |(_, m)| m.span.0 < span.1)
            .filter(move |(_, m)| m.span.1 <= span.1)
            .map(move |(i, m)| (lo + i, m))
    }
}

/// Collect the file's [`IndexedFlow`]. Mirrors `collect_flow_writes`'s
/// filters: closure-shadowed receivers drop out structurally, and an
/// `Inert`-carrier write drops unless it is a scan-visible content
/// mutation inside an iterated body's scanned operand (rigor-rs#312) —
/// every indexed write is content-shaped, so `scan_visible` holds for all
/// of them. `def`/`class`/`module` scope filtering happens at the consumers
/// (`flow_eval_scope`'s `use_scopes` retain), the same place the write
/// tables get theirs.
pub(crate) fn collect_indexed_flow(ast: &LoweredAst) -> IndexedFlow {
    let shadow_scopes = closure_shadow_scopes(ast);
    let shadowed = |id: NodeId, name: &str| {
        shadow_scopes
            .iter()
            .any(|(descendants, bound)| descendants.contains(&id) && bound.contains(&name.to_string()))
    };
    // The same inert-carrier gate `collect_flow_writes` applies to
    // scan-visible content mutations.
    let write_dropped = |span: rigor_parse::Span| {
        ast.in_inert_carrier(span) && !ast.in_scanned_inert_carrier(span)
    };
    let mut flow = IndexedFlow::default();
    for (id, n) in ast.iter() {
        match n {
            Node::IndexWrite {
                receiver: Some(r),
                indices,
                value,
                compound,
                operand,
                span,
            } => {
                // Every `IndexWrite` is a compound (`||=`/`&&=`/`op=`) —
                // upstream's alias floor does not trigger on it.
                flow.non_floorable.insert(*span);
                flow.arg_sites.insert(*span, id);
                if !*operand {
                    continue;
                }
                if !write_dropped(*span) {
                    flow.operand_spans.insert(*span);
                }
                // `single_index_argument` + `stable_address`: only a
                // single-literal-key `||=` on a bare local records.
                if !matches!(compound, Compound::Or)
                    || indices.len() != 1
                    || write_dropped(*span)
                {
                    continue;
                }
                let Node::LocalVariableRead { name, .. } = ast.get(*r) else {
                    continue;
                };
                if shadowed(id, name) {
                    continue;
                }
                if let Some(key) = stable_index_key(ast.get(indices[0])) {
                    flow.slot_writes.push(SlotWrite {
                        id,
                        span: *span,
                        name: name.clone(),
                        key,
                        receiver: *r,
                        key_node: indices[0],
                        value: *value,
                    });
                }
            }
            Node::Call {
                receiver: Some(r),
                method,
                span,
                ..
            } if method == "[]="
                || is_shape_mutator(method)
                || literal_send_target(ast, n).is_some_and(|m| is_shape_mutator(&m)) =>
            {
                if write_dropped(*span) {
                    continue;
                }
                flow.arg_sites.insert(*span, id);
                // A literal-target `send` (`f[0].send(:<<, 2)`) mutates
                // under the call it makes, as `literal_send_target`
                // normalises it upstream.
                let effective = literal_send_target(ast, n)
                    .filter(|m| is_shape_mutator(m))
                    .unwrap_or_else(|| method.clone());
                // Upstream `offset_of` keys the reach on the message
                // token, not the whole call — a write inside the receiver
                // precedes it.
                if let Node::Call { message_span, .. } = n {
                    flow.mutation_offsets.insert(*span, message_span.0);
                }
                // Upstream `receiver_targets`: `ReceiverAlias.candidates`
                // of the receiver FIRST — every local the receiver may
                // evaluate to triggers on its own name — and only a
                // candidate-free receiver falls to the element path. A
                // MIXED candidate set (`(c ? f : @a) << 2`) fails
                // `reads.all?(LocalVariableReadNode)` upstream, where the
                // answer is `targets(nil)` — the unmodelled aliased set —
                // so the local marks stand but never propagate over copy
                // links (`non_floorable`, review finding: `(c ? f : @a)
                // << 2` must not stale `g` where `g = f`).
                let mut names = Vec::new();
                if receiver_alias_locals(ast, *r, &mut names) {
                    flow.non_floorable.insert(*span);
                }
                if !names.is_empty() {
                    // A bare or selecting receiver (`f << x`, `f[k] = v`,
                    // `f.send(:<<)`, `(c ? g : h) << 2`, `(g = f) << 2`) —
                    // the alias floor sees it even under a shadow scope or
                    // inside a `def`/`class` body.
                    for name in names {
                        flow.alias_mutations.push(AliasMutation {
                            span: *span,
                            name,
                            method: effective.clone(),
                            part_only: false,
                        });
                    }
                } else if let Some((name, key)) = element_slot(ast, *r) {
                    // An element-path mutation (`f[0] << x`) — the alias
                    // floor sees it even when the receiver local is
                    // block-shadowed (a block's `b` may share `a`'s
                    // object); the named slot table keeps the filter.
                    flow.alias_mutations.push(AliasMutation {
                        span: *span,
                        name: name.clone(),
                        method: effective.clone(),
                        part_only: true,
                    });
                    if shadowed(id, &name) {
                        continue;
                    }
                    flow.slot_mutations.push(SlotMutation {
                        id,
                        span: *span,
                        name,
                        key,
                        method: effective.clone(),
                    });
                } else if let Some((name, steps)) = ast.element_read_path(*span) {
                    // A chain the slot table cannot express (`b[0][0] <<
                    // 1`, `a.first << 1`, `h[k] << 1`): the binding half
                    // alone (`ElementReadWidening.widen_element_read`).
                    if shadowed(id, name) {
                        continue;
                    }
                    flow.element_reads.push(ElementReadMutation {
                        span: *span,
                        name: name.to_string(),
                        steps: steps.to_vec(),
                        method: effective.clone(),
                    });
                } else {
                    flow.held_mutations.push((*span, effective.clone()));
                }
            }
            Node::Definition { span, .. }
            | Node::ClassDef { span, .. }
            | Node::ModuleDef { span, .. } => flow.scope_spans.push(*span),
            _ => {}
        }
    }
    // Sorted by span start so a landing slices its in-span entries
    // ([`IndexedFlow::element_reads_within`]) instead of scanning the
    // file's every chain per replayed statement.
    flow.element_reads.sort_by_key(|m| m.span);
    flow.alias_links = toplevel_alias_links(ast);
    flow.alias_link_index = AliasLinkIndex::build(&flow.alias_links);
    let (held_locals, held_all_spans, foreign_names) = collect_held_and_foreign(ast);
    flow.held_locals = held_locals;
    flow.held_all_spans = held_all_spans;
    flow.foreign_names = foreign_names;
    flow
}

/// Upstream `RemoverHolderScan` / `AliasMutationFloor::ForeignLocals`'s
/// alias-floor slice: the locals handed to another holder (closure captures,
/// container elements, reflective receivers, frame calls) and the locals that
/// may hold an object from elsewhere (non-fresh writes, block parameters).
type HeldAndForeign = (
    Vec<(rigor_parse::Span, Vec<String>)>,
    Vec<rigor_parse::Span>,
    HashSet<String>,
);

fn collect_held_and_foreign(ast: &LoweredAst) -> HeldAndForeign {
    const REFLECTIVE_CALLS: &[&str] = &[
        "send", "public_send", "__send__", "instance_eval", "instance_exec",
        "tap", "then", "yield_self", "itself", "method", "define_singleton_method",
    ];
    const FRAME_ANY: &[&str] = &[
        "binding", "eval", "local_variable_get", "local_variable_set",
    ];
    let program_span = ast.get(ast.root()).span();
    let defs: Vec<rigor_parse::Span> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Definition { span, .. } | Node::Lambda { span, .. } => Some(*span),
            _ => None,
        })
        .collect();
    let mut held: Vec<(rigor_parse::Span, Vec<String>)> = Vec::new();
    let mut held_all: Vec<rigor_parse::Span> = Vec::new();
    let mut foreign: HashSet<String> = HashSet::new();
    let mut push_held = |span: rigor_parse::Span, names: &HashSet<String>| {
        if !names.is_empty() {
            let mut names: Vec<String> = names.iter().cloned().collect();
            names.sort();
            held.push((span, names));
        }
    };
    for (_, n) in ast.iter() {
        match n {
            Node::LocalVariableWrite { name, value, .. } => {
                let fresh = matches!(
                    ast.get(*value),
                    Node::ArrayLit { .. }
                        | Node::HashLit { .. }
                        | Node::StringLit { .. }
                        | Node::InterpolatedString { .. }
                        | Node::IntegerLit { .. }
                        | Node::FloatLit { .. }
                        | Node::RationalLit { .. }
                        | Node::ImaginaryLit { .. }
                        | Node::SymbolLit { .. }
                        | Node::InterpolatedSymbol { .. }
                        | Node::NilLit { .. }
                        | Node::TrueLit { .. }
                        | Node::FalseLit { .. }
                        | Node::Range { .. }
                        | Node::RegexpLit { .. }
                );
                if !fresh {
                    foreign.insert(name.clone());
                }
            }
            Node::LocalVariableOpWrite { name, .. } => {
                foreign.insert(name.clone());
            }
            Node::MultiWrite { targets, .. } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                for (name, _) in bound {
                    foreign.insert(name);
                }
            }
            Node::Loop { index, .. } => {
                for (name, _) in index {
                    foreign.insert(name.clone());
                }
            }
            Node::Call {
                receiver,
                method,
                args: _,
                block_body,
                block_span,
                block_locals,
                span,
                ..
            } => {
                for name in block_locals {
                    foreign.insert(name.clone());
                }
                if let Some(bs) = block_span {
                    if crate::deferred_capture_writes::deferred_block(method) {
                        let mut names = HashSet::new();
                        for &id in block_body {
                            names.extend(crate::evaluator::local_read_names_in(ast, id));
                        }
                        push_held((0, 0), &names);
                    }
                    let _ = bs;
                }
                if REFLECTIVE_CALLS.contains(&method.as_str()) {
                    if let Some(r) = receiver {
                        if let Node::LocalVariableRead { name, .. } = ast.get(*r) {
                            let mut names = HashSet::new();
                            names.insert(name.clone());
                            push_held((span.0, span.0), &names);
                        }
                    }
                }
                if FRAME_ANY.contains(&method.as_str())
                    || (method == "instance_variable_set" && receiver.is_none())
                {
                    let scope = defs
                        .iter()
                        .copied()
                        .filter(|d| d.0 <= span.0 && span.1 <= d.1)
                        .min_by_key(|d| d.1 - d.0)
                        .unwrap_or(program_span);
                    held_all.push(scope);
                }
            }
            Node::Lambda { body, locals, .. } => {
                for name in locals {
                    foreign.insert(name.clone());
                }
                let mut names = HashSet::new();
                for &id in body {
                    names.extend(crate::evaluator::local_read_names_in(ast, id));
                }
                push_held((0, 0), &names);
            }
            Node::ArrayLit { elements, span } => {
                let mut names = HashSet::new();
                for &e in elements {
                    names.extend(crate::evaluator::local_read_names_in(ast, e));
                }
                push_held((span.0, span.0), &names);
            }
            Node::HashLit { elements, span, .. } => {
                let mut names = HashSet::new();
                for &e in elements {
                    names.extend(crate::evaluator::local_read_names_in(ast, e));
                }
                push_held((span.0, span.0), &names);
            }
            _ => {}
        }
    }
    (held, held_all, foreign)
}

/// `(mutation span, name) -> reach` — see [`IndexedFlow::alias_reach_memo`].
pub(crate) type AliasReachMemo =
    std::cell::RefCell<HashMap<(rigor_parse::Span, String), Rc<[String]>>>;

/// The copy links keyed by interned name — see
/// [`IndexedFlow::alias_link_index`].
#[derive(Default)]
pub(crate) struct AliasLinkIndex {
    names: Vec<String>,
    ids: HashMap<String, u32>,
    adjacent: Vec<Vec<(rigor_parse::Span, u32)>>,
}

impl AliasLinkIndex {
    fn build(links: &[(rigor_parse::Span, String, String)]) -> Self {
        let mut index = Self::default();
        for (lspan, bound, source) in links {
            let b = index.intern(bound);
            let s = index.intern(source);
            index.adjacent[b as usize].push((*lspan, s));
            if s != b {
                index.adjacent[s as usize].push((*lspan, b));
            }
        }
        index
    }

    fn intern(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.names.len() as u32;
        self.names.push(name.to_string());
        self.ids.insert(name.to_string(), id);
        self.adjacent.push(Vec::new());
        id
    }
}

/// Upstream `AliasMutationFloor.reach`: the locals a mutation through
/// `name` at `wspan` reaches over the copy links whose site may have run
/// first ([`alias_floor_reaches`]), closed over chained copies (`a = b;
/// b = c; c << x` reaches `b` and `a`). Breadth-first in link order,
/// `name` itself excluded. Each link's own site decides, independent of
/// the path that reached it, so the set is the filtered component of
/// `name`. The second value says whether `name` has a passing link of its
/// own (including a self-link `a = a`) — the back edge the stale table's
/// propagation lands on the origin through.
pub(crate) fn alias_reach(
    ast: &LoweredAst,
    indexed: &IndexedFlow,
    name: &str,
    wspan: rigor_parse::Span,
) -> (Vec<String>, bool) {
    let index = &indexed.alias_link_index;
    let Some(&origin) = index.ids.get(name) else {
        return (Vec::new(), false);
    };
    let mut seen = vec![false; index.names.len()];
    seen[origin as usize] = true;
    let mut queue = vec![origin];
    let mut origin_linked = false;
    let mut i = 0;
    while i < queue.len() {
        let cur = queue[i];
        i += 1;
        for &(lspan, other) in &index.adjacent[cur as usize] {
            if cur == origin && other == origin && !origin_linked {
                origin_linked = alias_floor_reaches(ast, indexed, lspan, wspan);
            }
            if seen[other as usize] || !alias_floor_reaches(ast, indexed, lspan, wspan) {
                continue;
            }
            seen[other as usize] = true;
            queue.push(other);
        }
    }
    let reached: Vec<String> = queue[1..]
        .iter()
        .map(|&id| index.names[id as usize].clone())
        .collect();
    let origin_linked = origin_linked || !reached.is_empty();
    (reached, origin_linked)
}

/// [`alias_reach`] through [`IndexedFlow::alias_reach_memo`].
pub(crate) fn alias_reach_memo(
    ast: &LoweredAst,
    indexed: &IndexedFlow,
    name: &str,
    wspan: rigor_parse::Span,
) -> Rc<[String]> {
    let key = (wspan, name.to_string());
    if let Some(hit) = indexed.alias_reach_memo.borrow().get(&key) {
        return Rc::clone(hit);
    }
    let reached: Rc<[String]> = alias_reach(ast, indexed, name, wspan).0.into();
    indexed
        .alias_reach_memo
        .borrow_mut()
        .insert(key, Rc::clone(&reached));
    reached
}
