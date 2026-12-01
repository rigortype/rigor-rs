//! Collection-shape receiver survival: the `coll_flow_*` walker behind
//! [`Typer::collection_shape_snapshots`], which threads a per-branch-joined
//! `TypeEnv` of `Tuple` / `HashShape` / `Nominal[Array|Hash]` carriers through
//! in-place mutators so the rules layer can witness a call on a bare-local
//! Array or Hash receiver.

use std::collections::HashMap;
use std::rc::Rc;

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{ClassId, Interner, ShapeKey, Type, TypeId};

use crate::flow_writes::writes_within;
use crate::{
    block_bound_names, collect_content_mutations, collect_flow_writes, collect_rebind_writes,
    indexed_flow_writes, rebound_within, span_hull, widen_flow_writes, TypeEnv, Typer,
    ARRAY_MUTATORS, HASH_MUTATORS,
};

/// [`CollSnap::class`] of a site [`Typer::record_coll_snap`] declines: one of
/// its passes saw no collection carrier, or its passes join to a non-carrier
/// (a union). Never
/// escapes [`Typer::collection_shape_snapshots`].
const DECLINED: &str = "";

/// One collection-shape snapshot: the class a bare-local receiver's carrier
/// dispatches on (`"Array"` / `"Hash"`), and the carrier itself at the use
/// site — a literal `Tuple` / `HashShape` seed no mutator has widened yet, or a
/// `Nominal[Array|Hash]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollSnap {
    pub class: &'static str,
    pub carrier: TypeId,
}

impl<'i> Typer<'i> {
    // -----------------------------------------------------------------------
    // Collection-shape receiver survival (spec
    // docs/notes/20260807-collection-shape-slice-spec.md, STAGE 1).
    //
    // Self-contained region: a parallel walker (`coll_flow_*`) rather than an
    // extension of `class_flow_*`, so this slice's env discipline (a threaded
    // `TypeEnv` joined per branch) stays independent of the narrowing pass's
    // fact env, and neither can regress the other.
    // -----------------------------------------------------------------------

    /// Compute the per-call-node collection-shape snapshot map: `call node id ->
    /// "Array" | "Hash"` for every call whose receiver is a bare local whose
    /// threaded binding is a collection carrier — a literal `Tuple`/`HashShape`
    /// seed, a `Nominal[Array|Hash]` minted by an in-place mutator that KEPT the
    /// nominal (`MutationWidening::widen_tuple`/`widen_hash_shape`,
    /// `reference/rigor/lib/rigor/inference/mutation_widening.rb:251,265`), or a
    /// `Nominal[Array|Hash]` an already-FP-gated tier fold produced (`missing =
    /// KEYS.filter { … }`). The rules layer's `check_collection_call` fires
    /// `call.undefined-method` from this map — and ONLY that rule (the class
    /// narrowing slice's pitfall 7: no wrong-arity / ATM wiring).
    ///
    /// ## FP-safety envelope (every decline load-bearing; §6 of the spec)
    ///
    /// - **Seeds only from literals or existing folds.** A mutator on a Dynamic
    ///   carrier never MINTS a binding (`widen_for_mutator` returns nil for a
    ///   non-shape carrier — probes m08/m13), which is also what keeps us out of
    ///   the reference's runtime-wrong `[]=`-on-a-String rows (bucket E, probe
    ///   c12).
    /// - **Per-shape mutator tables**, not their union: a Hash-only mutator on a
    ///   `Tuple` is a no-op, exactly as the reference's `case type` dispatch
    ///   (`mutation_widening.rb:209`).
    /// - **Branch join is identical-`TypeId` only** ([`join_flow_envs`]). This is
    ///   the load-bearing decline: a branch-contained mutation on a not-yet-
    ///   widened seed leaves `Tuple[] | Array[…]` after the reference's
    ///   `Scope#join` (`scope.rb:680`) and `receiver_descriptor` has NO
    ///   `Type::Union` arm (`rbs_dispatch.rb:200`), so the reference is SILENT
    ///   (probes m18/m20) — we widen to untyped and never model the union.
    ///   Straight-line widening BEFORE the construct makes both edges agree and
    ///   the site fires (m01/m19).
    /// - **Block bodies** mirror `widen_after_block` (`:144`): the block's
    ///   binding REPLACES the outer one, but only when it is a kept nominal —
    ///   any other outcome (a rebind, m15; a block-internal branch join) widens
    ///   to untyped. Descent only from statement position (the block-narrowing
    ///   position rule, docs/notes/20260807-block-narrowing-position-rule.md);
    ///   an expression-position block widens its contained writes instead.
    /// - **Unmodeled constructs decline**: `while`/`until` (the reference DOES
    ///   fire, probe m10 — deliberate coverage loss, its `break`/`next` join
    ///   edges are unprobed), `begin`/`rescue`, op-writes (m16), logicals,
    ///   safe-nav receivers, and every expression kind without an arm below
    ///   widen every write their span contains and bind nothing.
    /// - **Ivar carriers are never typed** (probe m09 fires in the reference —
    ///   bucket B's own future slice).
    ///
    /// [`join_flow_envs`]: crate::join_flow_envs
    pub fn collection_shape_snapshots(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
    ) -> HashMap<NodeId, CollSnap> {
        let mut out = HashMap::new();
        let body = match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => return out,
        };
        let mut writes = collect_flow_writes(ast);
        writes.extend(indexed_flow_writes(ast, self.source));
        // Start-sorted so `writes_within` slices it (every consumer keeps its
        // own span filter; the order is not semantic — rigor-rs#424).
        writes.sort_by_key(|(w, _)| w.0);
        let rebinds = collect_rebind_writes(ast);
        let content_mutations = collect_content_mutations(ast);
        let ctx = CollCtx {
            writes: &writes,
            rebinds: &rebinds,
            dirty: std::cell::RefCell::new(Vec::new()),
            begin_memo: std::cell::RefCell::new(HashMap::new()),
            bailed: std::cell::RefCell::new(Vec::new()),
        };
        let mut tenv = TypeEnv::new();
        self.coll_flow_scope(ast, &body, &mut tenv, &ctx, interner, &mut out, true);
        out.retain(|_, snap| snap.class != DECLINED);
        // A `begin` past its walk budget left its sites' joins incomplete
        // (`coll_flow_begin_memo`): decline every site inside one.
        let bailed = ctx.bailed.into_inner();
        if !bailed.is_empty() {
            out.retain(|&id, _| {
                let s = ast.get(id).span();
                !bailed.iter().any(|b| b.0 <= s.0 && s.1 <= b.1)
            });
        }
        // rigor-rs#972 — a receiver read inside a retrying `begin` that the
        // retry edge reaches with a write this walk saw out of order, or not
        // at all: the retry re-run (`coll_flow_begin_rescue`) replays the
        // body over the retrying arm's post-scope only, so it misses the
        // body's own later writes (`raise_scopes`), and a clause or `else`
        // is walked once over the plain entry. The reference reads the
        // join of the entry and every scope on the edge; the site declines
        // ([`crate::retry_edge`]). Sites after the `begin` keep the walk's
        // exit scope.
        let edges = crate::retry_edge::RetryEdges::build(
            self,
            ast,
            writes.iter().map(|(w, n)| (*w, n.as_str())),
            &rebinds,
            content_mutations.iter().map(|(w, n)| (*w, n.as_str())),
            |_| true,
        );
        if !edges.is_empty() {
            out.retain(|&id, _| {
                let Node::Call { receiver: Some(r), .. } = ast.get(id) else {
                    return true;
                };
                match ast.get(*r) {
                    Node::LocalVariableRead { name, span } => !edges.declines(*span, name),
                    _ => true,
                }
            });
        }
        out
    }

    /// Thread `tenv` through a scope's statements in source order.
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_scope(
        &self,
        ast: &LoweredAst,
        stmts: &[NodeId],
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        for &s in stmts {
            self.coll_flow_stmt(ast, s, tenv, ctx, interner, out, stmt_position);
        }
    }

    /// Apply one statement's effect on `tenv` and record collection-typed uses.
    ///
    /// A statement that was lowered under a CROSSED block/lambda (a recovered
    /// child carrying [`LoweredAst::closure_bound_names`] — `super { |o| … }`)
    /// is processed on a scratch env with the closure's bound names dropped:
    /// those names read the parameter, never the shadowed outer binding, and
    /// the closure's effects do not reach the enclosing scope (rigor-rs#137).
    /// The same scratch env also drops [`LoweredAst::closure_widened_names`]:
    /// the enclosing locals an unentered closure (`super { … }`) writes read
    /// `Dynamic[top]` on the reference (rigor-rs#493).
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_stmt(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        if let Some(mut shadowed) = closure_shadowed_env(ast, id, tenv) {
            return self.coll_flow_stmt_inner(
                ast,
                id,
                &mut shadowed,
                ctx,
                interner,
                out,
                stmt_position,
            );
        }
        self.coll_flow_stmt_inner(ast, id, tenv, ctx, interner, out, stmt_position)
    }

    /// The per-node half of [`Typer::coll_flow_stmt`].
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_stmt_inner(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        match ast.get(id) {
            // An inert carrier leaves the reference's scope unchanged
            // (rigor-rs#153): a write in it does not bind, but the uses in it
            // are still recorded, as before.
            Node::Statements { body, kind: StatementsKind::Inert, .. } => {
                for s in body.clone() {
                    match ast.get(s) {
                        Node::LocalVariableWrite { value, .. }
                        | Node::LocalVariableOpWrite { value, .. }
                        | Node::MultiWrite { value, .. } => {
                            let value = *value;
                            // The write's value is still under the crossed
                            // closure the child was recovered from.
                            match closure_shadowed_env(ast, s, tenv) {
                                Some(mut shadowed) => self.coll_flow_expr(
                                    ast,
                                    value,
                                    &mut shadowed,
                                    ctx,
                                    interner,
                                    out,
                                    stmt_position,
                                ),
                                None => self.coll_flow_expr(
                                    ast,
                                    value,
                                    tenv,
                                    ctx,
                                    interner,
                                    out,
                                    stmt_position,
                                ),
                            }
                        }
                        _ => self.coll_flow_stmt(ast, s, tenv, ctx, interner, out, stmt_position),
                    }
                }
            }
            Node::Statements { body, kind, span } => {
                let (body, kind, span) = (body.clone(), *kind, *span);
                self.coll_flow_scope(ast, &body, tenv, ctx, interner, out, stmt_position);
                // A recovery carrier's writes may not run, or not in this order:
                // the uses in it are recorded as before, then its writes widen.
                if kind == StatementsKind::Recovered {
                    widen_flow_writes(writes_within(ctx.writes, span).iter(), span, tenv, interner);
                }
            }
            Node::LocalVariableWrite { .. }
            | Node::MultiWrite { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::Call { .. } => {
                self.coll_flow_expr(ast, id, tenv, ctx, interner, out, stmt_position);
            }
            // `return E` evaluates its operands in the current bindings; the
            // operand is EXPRESSION position (no block/`case` effect leaks out).
            Node::Return { values, .. } => {
                let values = values.clone();
                for v in values {
                    self.coll_flow_expr(ast, v, tenv, ctx, interner, out, false);
                }
            }
            Node::If { .. } => {
                self.coll_flow_if(ast, id, tenv, ctx, interner, out, stmt_position);
            }
            Node::Case { .. } => {
                self.coll_flow_case(ast, id, tenv, ctx, interner, out, stmt_position);
            }
            Node::Definition { body, .. }
            | Node::ClassDef { body, .. }
            | Node::ModuleDef { body, .. } => {
                // Independent local scope: fresh env, no effect on the enclosing one.
                let body = body.clone();
                let mut t = TypeEnv::new();
                self.coll_flow_scope(ast, &body, &mut t, ctx, interner, out, true);
            }
            // `BeginRescue` is also the carrier an `if`'s `else` clause lowers
            // to — and every reused carrier (else/when/in/parens), like a real
            // `begin` with NO `rescue`, has an EMPTY `clauses` list: the body
            // runs whenever the construct runs, so mutations in it mint
            // carriers exactly like straight-line code (`if c; a << 1; else;
            // a << 1; end` converges on both edges and the reference fires on
            // the call that follows — rigor-rs#139; `begin; a << 1; end` and
            // `begin … ensure` fire the same way).
            //
            // A real `begin`/`rescue` is different (rigor-rs#309): the
            // reference's `eval_begin` evaluates the protected body AND each
            // rescue arm as alternative exit paths — every arm seeded from
            // the ENTRY scope, not the post-body scope — and joins them with
            // nil-injection (`reduce_scopes_with_nil_injection`), keeping only
            // the arms that fall through (`live_rescue_results`). A mutation
            // in the protected body therefore unions against the arm's
            // unmutated binding instead of landing unconditionally, and
            // `receiver_descriptor`'s missing `Type::Union` arm silences the
            // call that follows.
            Node::BeginRescue { main_body, ensure_body, clauses, .. } if clauses.is_empty() => {
                let (main_body, ensure_body) = (main_body.clone(), ensure_body.clone());
                self.coll_flow_scope(ast, &main_body, tenv, ctx, interner, out, stmt_position);
                self.coll_flow_scope(ast, &ensure_body, tenv, ctx, interner, out, stmt_position);
            }
            Node::BeginRescue { .. } => {
                self.coll_flow_begin_memo(ast, id, tenv, ctx, interner, out, stmt_position);
            }
            // `while`/`until`/`for`: unmodeled like the arm below — widen
            // every local it writes, do NOT descend — plus the exit edge
            // (upstream #1359): a predicate local the reference's exit
            // narrowing changes is widened too (`until h.is_a?(Unknown)`).
            Node::Loop { span, .. } => {
                let span = *span;
                widen_flow_writes(writes_within(ctx.writes, span).iter(), span, tenv, interner);
                self.widen_loop_exits_within(ast, span, tenv, interner);
            }
            // Unmodeled statement (ivar writes, …): widen every
            // local it writes and do NOT descend.
            other => {
                let span = other.span();
                widen_flow_writes(writes_within(ctx.writes, span).iter(), span, tenv, interner);
                self.widen_loop_exits_within(ast, span, tenv, interner);
            }
        }
    }

    /// [`Typer::coll_flow_begin_rescue`], memoised on `(begin, entry env)`
    /// (rigor-rs#973). A retry re-run replays the protected body, so a `begin`
    /// nested in it is walked once per enclosing retry path: 2^d (or k^d)
    /// walks at depth d. The walk is a pure function of the node, the entry
    /// env and `stmt_position`, so a repeated entry reuses the stored exit env
    /// and replays the stored `dirty` keys. It skips the `out` records: the
    /// earlier walk already made them, and [`Typer::record_coll_snap`] joins
    /// a set, so re-recording a carrier that is already part of a site's join
    /// changes nothing.
    ///
    /// Entries that differ still walk: a level that binds a new local per
    /// nesting doubles the distinct entries per level. Past
    /// [`BEGIN_WALK_BUDGET`] distinct entries the `begin` declines like an
    /// unmodeled statement: every local it writes (and every `rescue => e`
    /// name in it) widens, its loop-exit locals widen, and every site inside
    /// it is dropped from the snapshot at the end of the walk, because its
    /// join over the unwalked entries is unknown.
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_begin_memo(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        let (hit, walked) = {
            let memo = ctx.begin_memo.borrow();
            let seen = memo.get(&id).map_or(&[][..], Vec::as_slice);
            let hit = seen
                .iter()
                .find(|m| m.stmt_position == stmt_position && m.entry == *tenv)
                .map(|m| (m.exit.clone(), m.dirty.clone()));
            (hit, seen.len())
        };
        if let Some((exit, dirty)) = hit {
            *tenv = exit;
            ctx.dirty.borrow_mut().extend(dirty);
            return;
        }
        if walked >= BEGIN_WALK_BUDGET {
            let span = ast.get(id).span();
            ctx.bailed.borrow_mut().push(span);
            widen_flow_writes(writes_within(ctx.writes, span).iter(), span, tenv, interner);
            self.widen_loop_exits_within(ast, span, tenv, interner);
            let u = interner.untyped();
            let idx = self.reach_index(ast);
            let names: Vec<Rc<str>> = idx
                .nodes_within(ast, span)
                .filter_map(|n| match ast.get(n) {
                    Node::BeginRescue { clauses, .. } => Some(clauses),
                    _ => None,
                })
                .flat_map(|clauses| {
                    clauses.iter().filter_map(|c| c.bound_name.as_deref()).map(Rc::from)
                })
                .collect();
            for name in names {
                coll_env_insert(ctx, tenv, &name, u);
            }
            return;
        }
        let entry = tenv.clone();
        let mark = ctx.dirty.borrow().len();
        self.coll_flow_begin_rescue(ast, id, tenv, ctx, interner, out, stmt_position);
        // `dirty` is read as a set (`coll_join_changed`): dedup this walk's
        // keys so a memo replay pushes each once. Without it every nesting
        // level would push twice its child's keys, exponential in the depth
        // even with every walk a memo hit.
        let dirty: Vec<Rc<str>> = {
            let mut d = ctx.dirty.borrow_mut();
            let mut seen = std::collections::HashSet::new();
            let keys: Vec<Rc<str>> = d.drain(mark..).filter(|k| seen.insert(k.clone())).collect();
            d.extend(keys.iter().cloned());
            keys
        };
        ctx.begin_memo.borrow_mut().entry(id).or_default().push(BeginMemo {
            entry,
            stmt_position,
            exit: tenv.clone(),
            dirty,
        });
    }

    /// The `begin`/`rescue` walk of [`Typer::coll_flow_stmt_inner`] (a `begin`
    /// with at least one `rescue` clause; see the arm's comment there).
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_begin_rescue(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        let Node::BeginRescue { body, main_body, ensure_body, clauses, span, .. } = ast.get(id) else {
            unreachable!("coll_flow_begin_rescue on a non-BeginRescue node");
        };
        let (body, main_body, ensure_body, clauses, begin_span) =
            (body.clone(), main_body.clone(), ensure_body.clone(), clauses.clone(), *span);
        // The primary path: the protected body, then the `else` clause,
        // which runs only when the body completes but on the body's own
        // post-scope (`eval_begin_primary_under`). `body` is flat —
        // main + per-clause exceptions and bodies + else + ensure — so
        // the else statements are the ids nothing else claims.
        let mut covered: std::collections::HashSet<NodeId> =
            main_body.iter().copied().collect();
        covered.extend(ensure_body.iter().copied());
        for cl in &clauses {
            covered.extend(cl.exceptions.iter().copied());
            covered.extend(cl.body.iter().copied());
        }
        let else_body: Vec<NodeId> =
            body.iter().copied().filter(|s| !covered.contains(s)).collect();
        let mark = ctx.dirty.borrow().len();
        let mut exit = tenv.clone();
        self.coll_flow_scope(ast, &main_body, &mut exit, ctx, interner, out, stmt_position);
        // The protected body's own post-scope, before the `else`
        // clause: a retry arm that leaves the entry scope unchanged
        // replays `main_body` over exactly the entry the primary walk
        // started from, so its re-run IS this scope (rigor-rs#969).
        let after_main = exit.clone();
        self.coll_flow_scope(ast, &else_body, &mut exit, ctx, interner, out, stmt_position);
        for cl in &clauses {
            // Exception designators evaluate in the entry bindings and
            // the scope they return is discarded (`bind_rescue_reference`
            // keeps only the type) — a throwaway env, uses still record.
            let mut thrown = tenv.clone();
            for &exc in &cl.exceptions {
                self.coll_flow_expr(ast, exc, &mut thrown, ctx, interner, out, false);
            }
            let mut arm = tenv.clone();
            // `rescue => e` binds the exception instance in the arm —
            // the reference's `rescue_exception_type` (`bind_rescue_
            // reference`): `StandardError` for a bare `rescue`, the
            // union of the named classes otherwise, `Dynamic[top]`
            // whenever a designator does not resolve. The binding
            // replaces any collection carrier the same local held on
            // entry (so the arm can't witness `e` as the entry's
            // Array/Hash); the `for StandardError` use the reference
            // fires is outside this pass's Array/Hash envelope, a
            // coverage residual not a witness.
            if let Some(name) = &cl.bound_name {
                coll_env_insert(
                    ctx,
                    &mut arm,
                    name,
                    self.coll_rescue_exception_ty(ast, cl, interner),
                );
            }
            // `rescue => h[:k]` stores the exception through `[]=` on
            // `h` (`widen_index_target`), widening its carrier in the
            // arm's entry scope exactly as `h[:k] = e` would.
            for (name, _, _) in &cl.index_writes {
                let cls = arm
                    .get(name.as_str())
                    .and_then(|&ty| self.coll_widen_for_mutator(interner, ty, "[]="));
                if let Some(cls) = cls {
                    if let Some(ty) = self.coll_nominal(interner, cls) {
                        coll_env_insert(ctx, &mut arm, name, ty);
                    }
                }
            }
            self.coll_flow_scope(ast, &cl.body, &mut arm, ctx, interner, out, stmt_position);
            // Arms that never fall through (`live_rescue_results` —
            // `branch_terminates?`) contribute no scope to the exit
            // join; with no live arm the primary scope IS the exit
            // scope, so `begin; a << 1; rescue; return; end` keeps
            // firing.
            if Self::coll_arm_retries(ast, &cl.body) {
                // `eval_retried_begin` answers a `retry` arm with the
                // SECOND pass's protected-body scope (`eval_begin_
                // paths`) — `main_body` re-evaluated on an entry that
                // absorbed the arm's retry-edge writes (`widen_entry_
                // for_retry`). The arm's own post-scope is the closest
                // holder of those writes, so the contribution is
                // `main_body` replayed over it: `rescue; retry` keeps
                // the body's own mutation (`…; rescue; retry; end;
                // b.frobnicate` fires), while `rescue; b.unshift("s");
                // retry` carries the ARM's widening back in and joins
                // against the unmutated primary — silent, exactly as
                // the reference.
                //
                // An arm whose post-scope equals the entry scope
                // (`rescue; retry`, or a write the entry already
                // holds) replays the primary walk verbatim: same env
                // in, so the same env out, the same carriers recorded
                // (re-merging an identical carrier is a no-op) and the
                // same `dirty` keys, already pushed past every
                // enclosing mark. Re-walking it anyway doubled the
                // work per nested `begin … rescue; retry` level
                // (rigor-rs#969).
                let rerun = if arm == *tenv {
                    after_main.clone()
                } else {
                    let mut rerun = arm;
                    self.coll_flow_scope(
                        ast,
                        &main_body,
                        &mut rerun,
                        ctx,
                        interner,
                        out,
                        stmt_position,
                    );
                    rerun
                };
                exit = {
                    let changed = self.coll_join_changed(ast, ctx, begin_span, mark);
                    self.coll_join_envs_delta(&exit, &rerun, &changed, interner)
                };
            } else if !Self::coll_arm_terminates(ast, &cl.body) {
                exit = {
                    let changed = self.coll_join_changed(ast, ctx, begin_span, mark);
                    self.coll_join_envs_delta(&exit, &arm, &changed, interner)
                };
            }
        }
        // rigor-rs#987 — a local the retry edge stores through an index
        // write leaves the `begin` bound to the retry passes' join, which
        // this walk does not model (`d = ["a"]; begin; d[0] = 9; rescue;
        // retry; end; d.zork` is silent on the oracle): it widens.
        let u = interner.untyped();
        for name in crate::retry_edge::edge_index_write_locals(self, ast, id) {
            coll_env_insert(ctx, &mut exit, &name, u);
        }
        *tenv = exit;
        // `ensure` runs on the joined exit scope and its effects apply
        // unconditionally (eval_begin's `sub_eval(ensure, exit_scope)`).
        self.coll_flow_scope(ast, &ensure_body, tenv, ctx, interner, out, stmt_position);
    }

    /// Evaluate an expression: record collection-typed receiver uses, thread
    /// rebinds, apply the keep-nominal mutator widening, and widen conservatively
    /// for everything unmodeled.
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_expr(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        match ast.get(id) {
            Node::Call { receiver, method, args, block_body, block_locals, block_params, safe_nav, span, args_plain_positional, .. } => {
                let receiver = *receiver;
                let safe_nav = *safe_nav;
                let args_plain = *args_plain_positional;
                let call_span = *span;
                let bound: Vec<String> =
                    block_bound_names(block_locals, block_params).map(str::to_string).collect();
                // The receiver evaluates first (a nested `a.b` in `a.b.c`) —
                // EXPRESSION position, so no block/`case` under it establishes
                // anything.
                if let Some(r) = receiver {
                    self.coll_flow_expr(ast, r, tenv, ctx, interner, out, false);
                }
                // The bare-local receiver name, if any. Safe-nav dispatch is out
                // of the envelope on both the recording and the widening side.
                let local = match (receiver, safe_nav) {
                    (Some(r), false) => match ast.get(r) {
                        Node::LocalVariableRead { name, .. } => Some(name.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                // Record the use BEFORE any of the call's own effects — the
                // receiver read happens first (`output << 'a'` reads the seed).
                if let Some(name) = &local {
                    if let Some(&ty) = tenv.get(name.as_str()) {
                        self.record_coll_snap(out, id, ty, interner);
                    }
                }
                // The mutator's effect is decided by the PRE-call carrier
                // (`widen_for_mutator`, `mutation_widening.rb:209`).
                let widened = match local.as_ref().and_then(|name| {
                    let ty = *tenv.get(name.as_str())?;
                    self.coll_widen_for_mutator(interner, ty, method)
                        .map(|c| (name.clone(), c, ty))
                }) {
                    None => None,
                    // `Inference::MutationRejoin` (`1ad7351e`, #580, `v0.3.9`):
                    // the later store grows the carrier's value side instead of
                    // being swallowed by the already-widened nominal. Read off
                    // the PRE-call carrier, like the widening itself.
                    Some((name, cls, pre_ty)) => {
                        let added = self.coll_added_members(
                            ast, cls, method, args, args_plain, tenv, interner,
                        );
                        self.coll_grown_carrier(interner, cls, pre_ty, &added)
                            .map(|ty| (name, ty))
                    }
                };
                // Arguments are EXPRESSION position.
                for a in args {
                    self.coll_flow_expr(ast, *a, tenv, ctx, interner, out, false);
                }
                if block_body.is_empty() {
                    // Widen every write the call span contains (the receiver-side
                    // mutator entry itself, and argument-position mutations via
                    // `indexed_flow_writes`); the modeled mutator effect is
                    // re-applied below.
                    widen_flow_writes(writes_within(ctx.writes, call_span).iter(), call_span, tenv, interner);
                } else if stmt_position {
                    // The block body evaluates in a CHILD env seeded from the
                    // outer one (uses inside the block are recorded there) —
                    // minus the names the block BINDS, which read their own
                    // parameter/local, never the shadowed outer local
                    // (rigor-rs#137; the port has no block-entry typing, so the
                    // name is simply unbound inside — a decline).
                    let pre = tenv.clone();
                    let mut btenv = tenv.clone();
                    for name in &bound {
                        btenv.remove(name.as_str());
                    }
                    // rigor-rs#493 item 1 — the loop back edge. A captured
                    // local the body REBINDS reaches an earlier use on a
                    // later run: the reference's ADR-56 write-back
                    // (`write_back_block_captures`,
                    // `statement_evaluator.rb:7415`) records the block's
                    // scopes from a pass entered at the converged binding —
                    // the pre-call seed joined with every exit — so
                    // `c = [1]; 3.times { c.nope; c = [2] }` reads
                    // `[1] | [2]` at `c.nope`, a union this pass never
                    // models. Enter the body with every such name unbound
                    // (a decline); the rebind itself re-binds it for the
                    // uses after it in the same pass. Shadowed writes to a
                    // block-bound name are already out of `ctx.rebinds`
                    // (unsorted, so a scan rather than `writes_within`).
                    if let Some(body_span) = span_hull(ast, block_body) {
                        for (wspan, name) in ctx.rebinds {
                            if body_span.0 <= wspan.0 && wspan.1 <= body_span.1 {
                                btenv.remove(name.as_str());
                            }
                        }
                    }
                    self.coll_flow_scope(ast, block_body, &mut btenv, ctx, interner, out, true);
                    // … then every write the call span contains widens (a block
                    // REBIND of a captured local is visible outside and kills the
                    // carrier — probe m15) …
                    widen_flow_writes(writes_within(ctx.writes, call_span).iter(), call_span, tenv, interner);
                    // … and finally `widen_after_block` (`mutation_widening.rb:144`)
                    // re-applies the mutations. That routine is a SYNTACTIC walk
                    // of the block body against the OUTER scope, NOT a join of the
                    // block's evaluated scope: its own doc names `arr.push(x) if
                    // cond` as a case it catches, so a branch-contained mutation
                    // inside a block still widens the outer binding (which is why
                    // the gitlab jira-tracker / ddl-lock rows fire in the
                    // reference). We mirror it exactly, off the PRE-call carriers.
                    for (name, cls) in self.coll_block_mutations(ast, block_body, &pre, interner) {
                        // A `local.<mutator>` on a name the block BINDS mutates
                        // the parameter/local — the outer carrier is untouched
                        // (rigor-rs#137).
                        if bound.contains(&name) {
                            continue;
                        }
                        if !rebound_within(ctx.rebinds, call_span, &name) {
                            if let Some(ty) = self.coll_nominal(interner, cls) {
                                coll_env_insert(ctx, tenv, name.as_str(), ty);
                            }
                        }
                    }
                } else {
                    // Expression-position block: no descent (the position rule),
                    // and every contained write widens — and so does a nested
                    // loop's exit-edge local (upstream #1359).
                    widen_flow_writes(writes_within(ctx.writes, call_span).iter(), call_span, tenv, interner);
                    self.widen_loop_exits_within(ast, call_span, tenv, interner);
                }
                // Keep-nominal widening — unless something inside the call
                // REBOUND the same local (`output << (output = x)`).
                if let Some((name, ty)) = widened {
                    if !rebound_within(ctx.rebinds, call_span, &name) {
                        coll_env_insert(ctx, tenv, name.as_str(), ty);
                    }
                }
            }
            // `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` — a compound index
            // write stores through `[]=` on its receiver, so a bare-local
            // receiver's carrier widens exactly as a plain `h[k] = v` call
            // widens it (`IndexWriteWidening`, `index_write_widening.rb`,
            // upstream #560). Mirror the `Call` arm's pieces that apply:
            // children evaluate in EXPRESSION position, the PRE-write carrier
            // decides the widening, and the member growth reads the compound
            // store's `[indices…, value]` as `[]=` args — the true stored
            // value is `h[k] op v`, which erased member classes over-count
            // either way (the union's safe direction). No `call.*` dispatch
            // attaches: the reference's `eval_index_or_write` /
            // `eval_index_operator_write` widen and type the node without the
            // synthesized `[]`/`[]=` reaching the call rules (a `class C; end`
            // receiver is silent — probed at `e59b7b89`).
            Node::IndexWrite {
                receiver,
                indices,
                value,
                span,
                ..
            } => {
                let (receiver, indices, value, wspan) =
                    (*receiver, indices.clone(), *value, *span);
                if let Some(r) = receiver {
                    self.coll_flow_expr(ast, r, tenv, ctx, interner, out, false);
                }
                let local = receiver.and_then(|r| match ast.get(r) {
                    Node::LocalVariableRead { name, .. } => Some(name.clone()),
                    _ => None,
                });
                // Record the use BEFORE the write's own effects, as the `Call`
                // arm does (`output[k] += 1` reads the seed).
                if let Some(name) = &local {
                    if let Some(&ty) = tenv.get(name.as_str()) {
                        self.record_coll_snap(out, id, ty, interner);
                    }
                }
                let widened = match local.as_ref().and_then(|name| {
                    let ty = *tenv.get(name.as_str())?;
                    self.coll_widen_for_mutator(interner, ty, "[]=")
                        .map(|c| (name.clone(), c, ty))
                }) {
                    None => None,
                    Some((name, cls, pre_ty)) => {
                        let mut store_args = indices.clone();
                        store_args.push(value);
                        let added = self.coll_added_members(
                            ast, cls, "[]=", &store_args, false, tenv, interner,
                        );
                        self.coll_grown_carrier(interner, cls, pre_ty, &added)
                            .map(|ty| (name, ty))
                    }
                };
                for i in &indices {
                    self.coll_flow_expr(ast, *i, tenv, ctx, interner, out, false);
                }
                self.coll_flow_expr(ast, value, tenv, ctx, interner, out, false);
                // Every write the statement span contains widens (the index
                // write's own entry plus anything nested in the operands); the
                // modeled `[]=` effect is re-applied below.
                widen_flow_writes(writes_within(ctx.writes, wspan).iter(), wspan, tenv, interner);
                if let Some((name, ty)) = widened {
                    if !rebound_within(ctx.rebinds, wspan, &name) {
                        coll_env_insert(ctx, tenv, name.as_str(), ty);
                    }
                }
            }
            // `h.attr op= v` — a compound ATTRIBUTE write (rigor-rs#343).
            // The WRITER's carrier widening (`widen_attribute_write` →
            // `widen_receiver_aliases`) replays through the flat check env's
            // mutation entries, not this pass — the reference's
            // `widen_for_mutator` on `default=`/`default_proc=` only OPENS a
            // closed shape, so keeping `h`'s carrier here matches the
            // reference's collection reading. Receiver and RHS are operand
            // children; a local write nested inside widens by span.
            Node::AttrWrite {
                receiver,
                value,
                span,
                ..
            } => {
                let (receiver, value, wspan) = (*receiver, *value, *span);
                if let Some(r) = receiver {
                    self.coll_flow_expr(ast, r, tenv, ctx, interner, out, false);
                }
                self.coll_flow_expr(ast, value, tenv, ctx, interner, out, false);
                widen_flow_writes(writes_within(ctx.writes, wspan).iter(), wspan, tenv, interner);
            }
            // `&&`/`||` — the RHS may not execute, so its effects are unmodeled:
            // evaluate both sides on a THROWAWAY env (uses are still recorded
            // against the pre-logical bindings) and widen every contained write.
            Node::Logical { left, right, span, .. } => {
                let (left, right, lspan) = (*left, *right, *span);
                let mut scratch = tenv.clone();
                self.coll_flow_expr(ast, left, &mut scratch, ctx, interner, out, false);
                self.coll_flow_expr(ast, right, &mut scratch, ctx, interner, out, false);
                widen_flow_writes(writes_within(ctx.writes, lspan).iter(), lspan, tenv, interner);
                self.widen_loop_exits_within(ast, lspan, tenv, interner);
            }
            Node::LocalVariableWrite { name, value, .. } => {
                let (name, value) = (name.clone(), *value);
                // The RHS reads the PRE-write binding; an assignment RHS keeps
                // the statement's own position (the narrowing pass's probe p1).
                self.coll_flow_expr(ast, value, tenv, ctx, interner, out, stmt_position);
                let vty = self.type_of(ast, value, tenv, interner);
                coll_env_insert(ctx, tenv, name.as_str(), vty);
            }
            Node::MultiWrite { targets, value, .. } => {
                let (targets, value) = (targets.clone(), *value);
                self.coll_flow_expr(ast, value, tenv, ctx, interner, out, stmt_position);
                let rhs = self.type_of(ast, value, tenv, interner);
                for (name, ty) in self.bind_multi_targets(&targets, rhs, interner) {
                    coll_env_insert(ctx, tenv, name.as_str(), ty);
                }
                // An `h[k]` index target stores through `[]=` on the
                // post-binding scope — widen each receiver's carrier after the
                // bindings, as `h[k] = v` does (`eval_multi_write` →
                // `IndexWriteWidening`, rigor-rs#134).
                for (_, tspan, _) in targets.index_writes() {
                    widen_flow_writes(writes_within(ctx.writes, tspan).iter(), tspan, tenv, interner);
                }
            }
            // Op-writes (`output += [1]`) are unmodeled — the reference folds
            // `Tuple + Tuple` and keeps the literal shape (probe m16); mirroring
            // that fold is coverage, not FP-safety, so the target widens.
            Node::LocalVariableOpWrite { name, value, .. } => {
                let (name, value) = (name.clone(), *value);
                self.coll_flow_expr(ast, value, tenv, ctx, interner, out, false);
                let u = interner.untyped();
                coll_env_insert(ctx, tenv, name.as_str(), u);
            }
            Node::If { .. } => {
                self.coll_flow_if(ast, id, tenv, ctx, interner, out, false);
            }
            Node::Case { .. } => {
                self.coll_flow_case(ast, id, tenv, ctx, interner, out, stmt_position);
            }
            // Every other expression kind is unmodeled: bind nothing, and widen
            // every write its span contains (a mutation buried in an array
            // literal, an interpolation, a pattern, …).
            other => {
                let span = other.span();
                widen_flow_writes(writes_within(ctx.writes, span).iter(), span, tenv, interner);
                self.widen_loop_exits_within(ast, span, tenv, interner);
            }
        }
    }

    /// Thread one `if`/`unless`/ternary. The two edges run on clones of the
    /// pre-conditional env and are joined by IDENTICAL `TypeId` only
    /// ([`join_flow_envs`]) — the mirror of the reference's `Scope#join` union
    /// plus `receiver_descriptor`'s missing `Type::Union` arm (probes m18/m20
    /// silent, m01/m19 fire).
    ///
    /// [`join_flow_envs`]: crate::join_flow_envs
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_if(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        let Node::If { predicate, then_body, else_body, is_unless, span } = ast.get(id) else {
            return;
        };
        let (predicate, is_unless, if_span) = (*predicate, *is_unless, *span);
        let (then_body, else_body) = (then_body.clone(), else_body.clone());
        // The predicate evaluates first, in the pre-conditional bindings.
        self.coll_flow_expr(ast, predicate, tenv, ctx, interner, out, false);
        let mark = ctx.dirty.borrow().len();
        let (truthy, falsey) =
            if is_unless { (&else_body, &then_body) } else { (&then_body, &else_body) };
        let mut t = tenv.clone();
        self.coll_flow_scope(ast, truthy, &mut t, ctx, interner, out, stmt_position);
        let mut f = tenv.clone();
        self.coll_flow_scope(ast, falsey, &mut f, ctx, interner, out, stmt_position);
        *tenv = {
            let changed = self.coll_join_changed(ast, ctx, if_span, mark);
            self.coll_join_envs_delta(&t, &f, &changed, interner)
        };
    }

    /// Thread one `case`/`when`. Every clause body runs on a clone of the
    /// pre-`case` env and all of them are joined together WITH the pre-`case` env
    /// (the implicit no-match path) — so a clause-contained mutation on a
    /// not-yet-widened seed widens to untyped (m18), while a pre-widened nominal
    /// survives every arm (m19). A `case`/`in` pattern carrier is unmodeled: the
    /// whole construct's writes widen and nothing is threaded.
    #[allow(clippy::too_many_arguments)]
    fn coll_flow_case(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        tenv: &mut TypeEnv,
        ctx: &CollCtx<'_>,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, CollSnap>,
        stmt_position: bool,
    ) {
        let Node::Case { predicate, branches, else_body, span } = ast.get(id) else {
            return;
        };
        let (predicate, case_span) = (*predicate, *span);
        let (branches, else_body) = (branches.clone(), else_body.clone());
        if let Some(p) = predicate {
            self.coll_flow_expr(ast, p, tenv, ctx, interner, out, false);
        }
        let mark = ctx.dirty.borrow().len();
        // The no-match path: the pre-`case` bindings, unchanged.
        let mut acc = tenv.clone();
        for br in branches {
            let Node::When { conditions, body, .. } = ast.get(br) else {
                // `case`/`in` pattern carrier — unmodeled, no descent.
                widen_flow_writes(writes_within(ctx.writes, case_span).iter(), case_span, tenv, interner);
                self.widen_loop_exits_within(ast, case_span, tenv, interner);
                return;
            };
            let (conditions, body) = (conditions.clone(), body.clone());
            let mut t = tenv.clone();
            for &cond in &conditions {
                self.coll_flow_expr(ast, cond, &mut t, ctx, interner, out, false);
            }
            self.coll_flow_scope(ast, &body, &mut t, ctx, interner, out, stmt_position);
            acc = {
                let changed = self.coll_join_changed(ast, ctx, case_span, mark);
                self.coll_join_envs_delta(&acc, &t, &changed, interner)
            };
        }
        let mut e = tenv.clone();
        self.coll_flow_scope(ast, &else_body, &mut e, ctx, interner, out, stmt_position);
        *tenv = {
            let changed = self.coll_join_changed(ast, ctx, case_span, mark);
            self.coll_join_envs_delta(&acc, &e, &changed, interner)
        };
    }

    /// Whether a rescue arm's post-scope joins the post-`begin` flow at all —
    /// the syntactic half of the reference's `branch_terminates?`
    /// (`statement_evaluator.rb:5061`, on `branch_unconditionally_exits?`
    /// :5027): `false` (the arm stays LIVE) for an empty body, and otherwise
    /// decided by the LAST statement — `return`, `next` or `break` (bare or
    /// valued), a receiverless `raise`/`throw`/`exit`/`abort`/`fail`
    /// (`EXIT_CALL_NAMES`), a statement sequence's tail, or an `if`/`elsif`/
    /// `else` chain whose EVERY terminal exits (an all-diverging `if` types
    /// `bot` upstream, which the reference's second half catches — the chain's
    /// own `else` arm is an `ElseNode` the syntactic walk declines).
    ///
    /// What stays deliberately live: a `case`/`when`, a `retry`/`redo` (the
    /// retry's `bot` type needs `eval_retried_begin`'s widened re-entry, which
    /// this pass does not model), a nested `begin`/`rescue`, and the `Bot`-type
    /// half in general (an arm ending in a helper that always raises). Every
    /// miss lands the same way: the arm is joined where the reference dropped
    /// it — one MORE joined scope can only widen a carrier away, never mint
    /// one, so the wrong answer is always silence.
    ///
    /// An associated function rather than a method: it reads nothing but the
    /// arena, and clippy 1.88 flags a `self` only the recursion uses
    /// (`only_used_in_recursion`).
    pub(crate) fn coll_arm_terminates(ast: &LoweredAst, body: &[NodeId]) -> bool {
        let Some(&tail) = body.last() else {
            return false;
        };
        match ast.get(tail) {
            Node::Return { .. } => true,
            Node::Other { jump: Some(kind), .. }
            | Node::Statements { kind: StatementsKind::Jump(kind), .. } => {
                matches!(kind, JumpKind::Next | JumpKind::Break)
            }
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                Self::coll_arm_terminates(ast, body)
            }
            // A `ParenthesesNode` tail recurses into the wrapped body in the
            // reference — and a clause-less `BeginRescue` is exactly where
            // parens (and `begin … end` without `rescue`, whose bot-typed exit
            // value catches it upstream) lower.
            Node::BeginRescue { main_body, clauses, .. } => {
                clauses.is_empty() && Self::coll_arm_terminates(ast, main_body)
            }
            Node::If { then_body, else_body, .. } => {
                !else_body.is_empty()
                    && Self::coll_arm_terminates(ast, then_body)
                    && Self::coll_arm_terminates(ast, else_body)
            }
            // `eval_case` unions every branch's exit type with the else's, so
            // the arm dies on `Bot` exactly when every path diverges. A
            // `case/when` without `else` still types the miss path
            // `Constant[nil]` (`eval_case_else`); a `case/in` without `else`
            // drops it (`unmatched_pattern_result`, issue #1122) — the union
            // is `bot` the moment every pattern arm exits. `in` arms lower to
            // clause-less `BeginRescue` carriers, `when` arms to `Node::When`;
            // that split is how the two shapes tell apart here.
            Node::Case { branches, else_body, .. } => {
                let when_style =
                    branches.iter().any(|&b| matches!(ast.get(b), Node::When { .. }));
                let else_exits = if when_style {
                    !else_body.is_empty() && Self::coll_arm_terminates(ast, else_body)
                } else {
                    else_body.is_empty() || Self::coll_arm_terminates(ast, else_body)
                };
                else_exits
                    && !branches.is_empty()
                    && branches.iter().all(|&b| match ast.get(b) {
                        Node::When { body, .. } => Self::coll_arm_terminates(ast, body),
                        Node::BeginRescue { main_body, clauses, .. } => {
                            clauses.is_empty() && Self::coll_arm_terminates(ast, main_body)
                        }
                        _ => false,
                    })
            }
            Node::Call { receiver: None, method, .. } => {
                matches!(method.as_str(), "raise" | "throw" | "exit" | "abort" | "fail")
            }
            _ => false,
        }
    }

    /// The type a `rescue => e` binds `e` to inside the arm — the reference's
    /// `rescue_exception_type` (`bind_rescue_reference`): `StandardError` for a
    /// bare `rescue`, the union of the named exception classes' INSTANCE types
    /// otherwise, and `Dynamic[top]` for any designator that does not resolve
    /// to a class (a dynamic receiver, a missing name) — upstream that member
    /// poisons the union, so here it poisons the binding outright.
    fn coll_rescue_exception_ty(
        &self,
        ast: &LoweredAst,
        cl: &rigor_parse::RescueClause,
        interner: &mut Interner,
    ) -> TypeId {
        let nominal = |name: &str, interner: &mut Interner| {
            self.index
                .class_id(name)
                .map(|class| interner.intern(Type::Nominal { class, args: vec![] }))
        };
        if cl.exceptions.is_empty() {
            return nominal("StandardError", interner).unwrap_or_else(|| interner.untyped());
        }
        let mut members = Vec::with_capacity(cl.exceptions.len());
        for &exc in &cl.exceptions {
            let ty = match ast.get(exc) {
                // A `dynamic_base` path (`k::ArgumentError`) resolves no
                // class upstream — `rescue_exception_type` maps its
                // non-Singleton member to `Dynamic[top]` — so its lenient
                // trailing name must not certify (rigor-rs#673).
                Node::ConstantRead {
                    name,
                    dynamic_base: false,
                    ..
                } if !name.is_empty() =>
                {
                    nominal(name, interner)
                }
                _ => None,
            };
            match ty {
                Some(ty) => members.push(ty),
                None => return interner.untyped(),
            }
        }
        members.sort_unstable();
        members.dedup();
        if members.len() == 1 {
            members[0]
        } else {
            // Raw intern is safe here: every member is a `Nominal` minted
            // above (or `untyped`) — never a `Union` (rigor-rs#685 audit).
            interner.intern(Type::Union(members))
        }
    }

    /// Whether the rescue arm's tail RETRIES the `begin`. The reference's
    /// `eval_rescue_clause` answers `RetryNode` with `eval_retried_begin`,
    /// whose clause result is the SECOND pass's protected-body scope — so the
    /// arm joins approximately the primary scope, not the entry scope the
    /// caller cloned for it. The caller skips the join rather than cloning
    /// `exit` into it (joining a scope with itself is a no-op anyway).
    /// Sequence tails recurse; anything deeper (`if c; retry; end`) declines —
    /// the arm then joins as live, the silent side.
    fn coll_arm_retries(ast: &LoweredAst, body: &[NodeId]) -> bool {
        let Some(&tail) = body.last() else {
            return false;
        };
        match ast.get(tail) {
            Node::Other { jump: Some(JumpKind::Retry), .. }
            | Node::Statements { kind: StatementsKind::Jump(JumpKind::Retry), .. } => true,
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                Self::coll_arm_retries(ast, body)
            }
            _ => false,
        }
    }

    /// Record one call site's collection snapshot. A site re-evaluated by a
    /// retry re-run (the `begin`'s protected body replayed over the arm's
    /// retry-edge scope) records its carrier AGAIN — the reference's carrier
    /// at the site is the JOIN of every pass's env (`c = [1]; begin; c.nope;
    /// rescue; c = [2]; retry; end` types `c` `[1] | [2]` there). The snapshot
    /// keeps that join only while it is itself a collection carrier; a union
    /// is a surface this pass does not model, so the site DECLINES. So does a
    /// site any of whose passes saw a non-collection carrier. A first pass
    /// like that records a [`DECLINED`] tombstone (dropped at the end of the
    /// walk) rather than leaving the site absent, or a later pass's lone
    /// collection carrier would stand in for the join (rigor-rs#969 review: `c` typed
    /// `Array | [2]`, then `c = [2]; retry`, fired `for [2]` where the
    /// reference is silent). Recording is therefore idempotent — a pass that
    /// re-records the same carrier changes nothing — which is what lets a
    /// retry arm that leaves the entry scope unchanged skip its re-run.
    ///
    /// Before #969 a non-carrier pass was also joined, and `Algebra::join`
    /// absorbs into `Dynamic`: `c = x` in the arm fired `for Array` where the
    /// reference is silent.
    fn record_coll_snap(
        &self,
        out: &mut HashMap<NodeId, CollSnap>,
        id: NodeId,
        ty: TypeId,
        interner: &mut Interner,
    ) {
        if let Some(prev) = out.get(&id).copied() {
            if prev.carrier != ty {
                // Join two collection carriers (`Hash[…]` passes whose
                // type arguments differ join to one `Hash` and the reference
                // fires there too); anything else declines: a non-carrier
                // side (a `Dynamic` absorbs the join), or a join that is not
                // itself a carrier (`[1] | [2]`, `[1] | "s"`).
                let joined = if prev.class == DECLINED || self.coll_carrier(interner, ty).is_none() {
                    None
                } else {
                    let carrier = self.union_members(vec![prev.carrier, ty], interner);
                    self.coll_carrier(interner, carrier).map(|class| CollSnap { class, carrier })
                };
                out.insert(id, joined.unwrap_or(CollSnap { class: DECLINED, carrier: ty }));
            }
            return;
        }
        let class = self.coll_carrier(interner, ty).unwrap_or(DECLINED);
        out.insert(id, CollSnap { class, carrier: ty });
    }

    /// The collection class a receiver carrier projects to, or `None`. Mirrors
    /// the reference's `receiver_descriptor` (`rbs_dispatch.rb:209-212`): a
    /// `Tuple` dispatches as `Array` and a `HashShape` as `Hash`, and a kept
    /// `Nominal[Array|Hash]` (mutator-widened or tier-folded) dispatches as
    /// itself. Every other carrier — including a `Union` — declines.
    fn coll_carrier(&self, interner: &Interner, ty: TypeId) -> Option<&'static str> {
        match interner.get(ty) {
            Type::Tuple(_) => Some("Array"),
            Type::HashShape(_) => Some("Hash"),
            Type::Nominal { .. } => self.coll_nominal_carrier(interner, ty),
            _ => None,
        }
    }

    /// As [`Typer::coll_carrier`], restricted to a genuine `Nominal[Array|Hash]`
    /// (what a block body may propagate outwards).
    fn coll_nominal_carrier(&self, interner: &Interner, ty: TypeId) -> Option<&'static str> {
        let Type::Nominal { class, .. } = interner.get(ty) else {
            return None;
        };
        ["Array", "Hash"].into_iter().find(|name| self.index.class_id(name) == Some(*class))
    }

    /// The reference's `MutationWidening::widen_for_mutator`
    /// (`reference/rigor/lib/rigor/inference/mutation_widening.rb:209`) as this
    /// pass needs it: the collection class the receiver local carries AFTER the
    /// mutation, or `None` when nothing survives.
    ///
    /// - `Tuple` + an ARRAY mutator ⇒ `"Array"` (`widen_tuple:251` — the nominal
    ///   is KEPT, which is the whole slice); `HashShape` + a HASH mutator ⇒
    ///   `"Hash"` (`widen_hash_shape:265`).
    /// - An already-widened `Nominal[Array|Hash]` under a mutator of ITS OWN
    ///   table has "no precision to lose" — the reference leaves the scope
    ///   untouched, so we re-assert the same nominal (the caller widens the whole
    ///   call span first, and this is what survives it: probes m01/m03/m17, where
    ///   the SECOND and later mutations run on an already-nominal carrier).
    /// - Everything else declines: the tables are per-shape and NOT their union
    ///   (a Hash-only mutator on a Tuple is a no-op), and a non-shape carrier
    ///   never MINTS a binding (probes m08/m13, and the bucket-E `[]=`-on-a-
    ///   String rows we must not mirror).
    fn coll_widen_for_mutator(
        &self,
        interner: &Interner,
        ty: TypeId,
        method: &str,
    ) -> Option<&'static str> {
        match interner.get(ty) {
            Type::Tuple(_) if ARRAY_MUTATORS.contains(&method) => Some("Array"),
            Type::HashShape(_) if HASH_MUTATORS.contains(&method) => Some("Hash"),
            Type::Nominal { .. } => match self.coll_nominal_carrier(interner, ty)? {
                "Array" if ARRAY_MUTATORS.contains(&method) => Some("Array"),
                "Hash" if HASH_MUTATORS.contains(&method) => Some("Hash"),
                _ => None,
            },
            // A union [`Typer::coll_join_envs`] minted — every member a carrier
            // of the SAME collection class. A store widens EACH arm and the
            // union re-joins only where the arms converge (`widen_union`,
            // mutation_widening.rb:316; `MutationRejoin` grows an
            // already-widened carrier — upstream's `joinable_receiver?` had to
            // stop skipping an already-nominal receiver for exactly this
            // reason). Members need only be CARRIERS, not already-nominal: the
            // rescue-carrier join (rigor-rs#309) leaves `Nominal[Array] |
            // Tuple` on the merged binding, and a later `a.push` widens the
            // literal arm to the same nominal — the convergence probe
            // `begin; a << 1; rescue; end; a << 2; a.frobnicate` fires in the
            // reference for exactly that reason. A member that is no carrier
            // (`Nominal[Integer]`, `Dynamic`) still declines the whole call —
            // upstream would keep that member and stay a union, which
            // `receiver_descriptor` declines the same way.
            Type::Union(members) => {
                let members = members.clone();
                let mut carrier: Option<&'static str> = None;
                for m in members {
                    let c = self.coll_carrier(interner, m)?;
                    match carrier {
                        None => carrier = Some(c),
                        Some(prev) if prev == c => {}
                        Some(_) => return None,
                    }
                }
                match carrier? {
                    "Array" if ARRAY_MUTATORS.contains(&method) => Some("Array"),
                    "Hash" if HASH_MUTATORS.contains(&method) => Some("Hash"),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The reference's `walk_for_outer_mutations` (`mutation_widening.rb:153`)
    /// over one block body: every `local.<mutator>(…)` call in the body's SPAN —
    /// nested blocks included, exactly as the reference recurses — applied in
    /// source order against the carriers `pre` held at the call. Returns the
    /// final `local -> "Array"|"Hash"` widenings.
    ///
    /// This is a SYNTACTIC walk on purpose. The reference does not join the
    /// block's evaluated scope here; it rewrites the outer scope directly, so a
    /// branch-contained mutation inside a block (`arr.push(x) if cond`, named in
    /// its own doc comment) still widens the outer binding — unlike the
    /// branch-contained mutation of probes m18/m20, which lives in the METHOD
    /// body and does go through `Scope#join`.
    ///
    /// The one piece we cannot mirror is Prism's `depth` capture check
    /// (`widen_for_outer_receiver:175`): the lowered AST has no block-parameter
    /// list, so a block param SHADOWING an outer local (`xs.each { |output| … }`)
    /// widens the outer binding here where the reference leaves it alone. That is
    /// FP-neutral by construction — the widening only ever rewrites `Tuple` to
    /// `Nominal[Array]` (or `HashShape` to `Nominal[Hash]`), and both project to
    /// the SAME dispatch class (`receiver_descriptor:209`), so no use site can
    /// change its recorded class because of it.
    fn coll_block_mutations(
        &self,
        ast: &LoweredAst,
        block_body: &[NodeId],
        pre: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<(String, &'static str)> {
        let Some(body_span) = span_hull(ast, block_body) else {
            return Vec::new();
        };
        let mut carriers: HashMap<String, TypeId> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut hits: Vec<(rigor_parse::Span, String, String)> = ast
            .iter()
            .filter_map(|(_, n)| match n {
                Node::Call { receiver: Some(r), method, safe_nav: false, span, .. }
                    if body_span.0 <= span.0 && span.1 <= body_span.1 =>
                {
                    match ast.get(*r) {
                        Node::LocalVariableRead { name, .. } => {
                            Some((*span, name.clone(), method.clone()))
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect();
        hits.sort_by_key(|(s, _, _)| *s);
        for (_, name, method) in hits {
            let Some(&cur) = carriers.get(name.as_str()).or_else(|| pre.get(name.as_str())) else {
                continue;
            };
            let Some(cls) = self.coll_widen_for_mutator(interner, cur, &method) else {
                continue;
            };
            let Some(ty) = self.coll_nominal(interner, cls) else {
                continue;
            };
            if carriers.insert(name.clone(), ty).is_none() {
                order.push(name);
            }
        }
        order
            .into_iter()
            .filter_map(|name| {
                let ty = *carriers.get(&name)?;
                Some((name, self.coll_nominal_carrier(interner, ty)?))
            })
            .collect()
    }

    /// The bare `Nominal[C]` carrier for `"Array"` / `"Hash"`. Elements are NOT
    /// tracked (`args: vec![]`): undefined-method witnessing is a class-only
    /// lookup, and the reference's own widening fixes an empty seed's elements
    /// at `untyped` on the first mutation anyway (`widen_tuple`, `:251`).
    fn coll_nominal(&self, interner: &mut Interner, class_name: &str) -> Option<TypeId> {
        let class = self.index.class_id(class_name)?;
        Some(interner.intern(Type::Nominal { class, args: vec![] }))
    }

    /// The same carrier, tagged with the accumulated set of erased STORE VALUE
    /// classes — upstream's `Inference::MutationRejoin` (`1ad7351e`, #580,
    /// `v0.3.9`) as this pass needs it.
    ///
    /// Before `v0.3.9` mutation widening was a one-way door: the first content
    /// mutation replaced the literal shape with a bare nominal and every later
    /// store was invisible, so both edges of a branch carried the SAME
    /// `Nominal[Hash]` and the join kept it. The re-join grows the carrier's
    /// value side with each later store, so two edges that stored DIFFERENT
    /// value classes no longer carry the same instantiation — the reference
    /// joins them into a `Type::Union`, and `receiver_descriptor` has no union
    /// arm, so the receiver stops witnessing entirely.
    ///
    /// This pass models exactly that difference and nothing else: the member set
    /// rides in the nominal's `args`, so [`join_flow_envs`]'s identical-`TypeId`
    /// test — this slice's standing decline — does the union for us. The members
    /// themselves are never read; only their EQUALITY is. A store whose value
    /// class this pass cannot name contributes nothing, which is the same thing
    /// the reference's own `Dynamic[top]` seed does (it is in every instantiation
    /// and so never separates two of them).
    ///
    /// The member set is an APPROXIMATION of the reference's model: the
    /// reference carries REAL element types and joins them (`Tuple[1]` and
    /// `Tuple[2]` are different members; `String` and `Dynamic[String]` are too),
    /// while this pass compares ERASED class sets for equality. Two values of
    /// the same erased class therefore agree here where the reference may still
    /// separate them — a residual that can witness where the oracle is silent,
    /// and the reason a faithful port of the content-join model is its own arc.
    ///
    /// [`join_flow_envs`]: crate::join_flow_envs
    pub(crate) fn coll_nominal_with(
        &self,
        interner: &mut Interner,
        class_name: &str,
        members: &[TypeId],
    ) -> Option<TypeId> {
        let class = self.index.class_id(class_name)?;
        let args = match members.len() {
            0 => vec![],
            1 => vec![members[0]],
            // `members` comes from `coll_value_members`, which pushes Tuple
            // elements and HashShape values UNFLATTENED — a member that is
            // itself a union (`[c ? 1 : "a"]` types `1 | "a" | Dynamic[top]`
            // inside the tuple) would otherwise intern a `Union` inside a
            // `Union`, splitting the canonical TypeId two edges must agree
            // on (rigor-rs#685).
            _ => vec![rigor_types::Algebra::union(interner, members)],
        };
        Some(interner.intern(Type::Nominal { class, args }))
    }

    /// The carrier the mutator's `added` member evidence grows `pre_ty` into —
    /// `Inference::MutationRejoin` (`1ad7351e`, #580, `v0.3.9`): a later store
    /// grows the carrier's value side instead of being swallowed by the
    /// already-widened nominal. Shared by the `Call` and `IndexWrite` arms of
    /// [`Typer::coll_flow_expr`], both of which read the PRE-write carrier.
    ///
    /// Canonical order: the member set is compared only by the interned
    /// `TypeId` two branch edges end up with, so the order stores happened in
    /// must not separate them.
    fn coll_grown_carrier(
        &self,
        interner: &mut Interner,
        cls: &'static str,
        pre_ty: TypeId,
        added: &[TypeId],
    ) -> Option<TypeId> {
        let grown = |base: &[TypeId]| {
            let mut members = base.to_vec();
            for &m in added {
                if !members.contains(&m) {
                    members.push(m);
                }
            }
            members.sort_unstable();
            members
        };
        let union_arms = match interner.get(pre_ty) {
            Type::Union(arms) => Some(arms.clone()),
            _ => None,
        };
        match union_arms {
            // `widen_union` (mutation_widening.rb:316) widens EACH arm and
            // `Combinator.union` re-joins, deduping only structurally identical
            // arms — the edges converge iff every arm grows to the same set.
            // Collapsing to one merged carrier fired where the oracle kept the
            // union (probe r2), and the member sets must carry the seed's
            // literal content or distinct literal arms collapse the same way:
            // `c ? [1] : [2]` then `a.push(3)` mints `Array[1 | …]` against
            // `Array[2 | …]` in the reference, two arms `Combinator.union`
            // keeps — erased class members alone mint one `Array[Integer]`
            // and fired `frobnicate` where the oracle stays silent.
            Some(arms) => {
                let mut minted = Vec::with_capacity(arms.len());
                for arm in arms {
                    let members = grown(&self.coll_value_members(interner, arm));
                    if let Some(t) = self.coll_nominal_with(interner, cls, &members) {
                        minted.push(t);
                    }
                }
                minted.sort_unstable();
                minted.dedup();
                match minted.as_slice() {
                    [] => None,
                    [only] => Some(*only),
                    // Raw intern is safe: `minted` holds only
                    // `coll_nominal_with` results — `Nominal`s, never a
                    // `Union` (rigor-rs#685 audit).
                    _ => Some(interner.intern(Type::Union(minted))),
                }
            }
            None => {
                let members = grown(&self.coll_value_members(interner, pre_ty));
                self.coll_nominal_with(interner, cls, &members)
            }
        }
    }

    /// The member evidence a carrier's widened form holds, in canonical order
    /// — the `args` of a [`Typer::coll_nominal_with`] nominal, unwrapped, and
    /// for a literal seed the content `widen_tuple`/`widen_hash_shape` write
    /// into the bound (`mutation_widening.rb:535,555`).
    ///
    /// The literal content is load-bearing, not cosmetic: `widen_union`
    /// widens each arm memberwise and `Combinator.union` dedups on structural
    /// equality, so `c ? [1] : [2]` under `a.push(3)` must grow to
    /// `Array[1 | …] | Array[2 | …]` — two arms the union keeps — not one
    /// merged `Array[Integer]` a use site then witnesses. `Tuple` elements
    /// enter AS the pin the slot holds (`values: :keep` — only a slot-
    /// rewriting mutator erases it, a documented residual); a `HashShape`
    /// contributes each key's erased class exactly as `key_union_for`
    /// (`content_join.rb:510`) spells it — `true`/`false`/`nil` keys keep the
    /// constant carrier, `Other` names nothing — plus each pinned value.
    /// A `Nominal` contributes every arg's members (the `Hash[K, V]` two-arg
    /// form flattens to the same bag — a documented over-merge, residual
    /// direction only).
    pub(crate) fn coll_value_members(&self, interner: &mut Interner, ty: TypeId) -> Vec<TypeId> {
        let mut out: Vec<TypeId> = Vec::new();
        match interner.get(ty) {
            Type::Nominal { args, .. } => {
                for &a in args.clone().iter() {
                    match interner.get(a) {
                        Type::Union(ms) => {
                            for &m in ms.clone().iter() {
                                Self::push_unique(&mut out, m);
                            }
                        }
                        _ => Self::push_unique(&mut out, a),
                    }
                }
            }
            Type::Tuple(elems) => {
                for &e in elems.clone().iter() {
                    Self::push_unique(&mut out, e);
                }
            }
            Type::HashShape(members) => {
                for m in members.clone().iter() {
                    // `key_union_for` (`content_join.rb:510`): `true`/`false`/
                    // `nil` keys keep the constant carrier, every other
                    // literal key erases to its class nominal, and a
                    // non-literal `Other` key names nothing.
                    match &m.key {
                        ShapeKey::Bool(true) => {
                            let t = interner.true_();
                            Self::push_unique(&mut out, t);
                        }
                        ShapeKey::Bool(false) => {
                            let t = interner.false_();
                            Self::push_unique(&mut out, t);
                        }
                        ShapeKey::Nil => {
                            let t = interner.nil();
                            Self::push_unique(&mut out, t);
                        }
                        _ => {}
                    }
                    let key_class = match &m.key {
                        ShapeKey::Sym(_) => Some("Symbol"),
                        ShapeKey::Str(_) | ShapeKey::BrokenStr(_) => Some("String"),
                        ShapeKey::Int(_) => Some("Integer"),
                        ShapeKey::Float(_) => Some("Float"),
                        ShapeKey::Bool(_) | ShapeKey::Nil | ShapeKey::Other => None,
                    };
                    if let Some(class) = key_class.and_then(|n| self.index.class_id(n)) {
                        Self::push_store_member(
                            interner,
                            &mut out,
                            Type::Nominal { class, args: vec![] },
                        );
                    }
                    Self::push_unique(&mut out, m.value);
                }
            }
            // Defensive: the store path handles a `Nominal[C] | Nominal[C]`
            // union arm-by-arm before reaching here (`widen_union`), so this
            // arm only merges member sets if a union arrives some other way.
            Type::Union(members) => {
                for &m in members.clone().iter() {
                    for v in self.coll_value_members(interner, m) {
                        Self::push_unique(&mut out, v);
                    }
                }
            }
            _ => {}
        }
        out.sort_unstable();
        out
    }

    /// The erased classes one stored value contributes to the carrier's value
    /// side — the erased class of the value expression's TYPED answer, not a
    /// syntactic read of its shape (issue #128). The reference names the store
    /// by typing the argument; the syntactic classifier this replaced named
    /// strictly less, and the gap was symmetric: `h['a'] = 1.to_s` lost a row
    /// (the reference's two edges agreed where ours could not) and
    /// `h['b'] = 'y'.to_i` false-positived (our two edges agreed where the
    /// reference's did not).
    ///
    /// The env the value is typed against is the pass's OWN threaded `tenv` —
    /// the same sparse env the local-assignment arm already calls `type_of`
    /// with — never the rules layer's `ScopedEnv` (top-level only, and empty
    /// inside a `def` body, which is where mutation code lives). A sparse env
    /// is safe: an unbound local types `Dynamic[top]`, which contributes
    /// nothing — the same thing the reference's own `Dynamic[top]` seed does
    /// (it is in every instantiation and so never separates two of them).
    fn coll_store_value_classes(
        &self,
        ast: &LoweredAst,
        node: NodeId,
        tenv: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<TypeId> {
        let ty = self.stmt_value_type(ast, node, tenv, interner);
        let mut out = Vec::new();
        self.coll_erased_store_member(interner, ty, &mut out);
        out
    }

    /// Pushes the erased member classes of one typed store value onto `out`.
    ///
    /// The answer is ERASED before it becomes a member: the member set is
    /// compared by interned `TypeId` equality and never read, so a precise type
    /// (`Constant["a"]` for `'a'`) would separate two edges the reference joins.
    /// Members stay bare class nominals with no args.
    ///
    /// It is a SET rather than one class because a union value contributes every
    /// member the reference's join puts in the element set: `out << (flag ? 'a'
    /// : 1)` types `String | Integer`, both go in, and a later `String` store
    /// then adds nothing (row r15). A `Dynamic` member — `Dynamic[top]` or any
    /// faceted dynamic — names nothing: the erased class of a dynamic is
    /// `untyped`, not a class.
    fn coll_erased_store_member(&self, interner: &mut Interner, ty: TypeId, out: &mut Vec<TypeId>) {
        match interner.get(ty) {
            Type::Union(members) => {
                let members = members.clone();
                for m in members {
                    self.coll_erased_store_member(interner, m, out);
                }
            }
            // Erasing through the base (or an intersection's first member)
            // matches `erase_to_rbs_named`; the store path's own normalizer
            // (`widen_value_pinned`) would keep these wrappers whole, so this
            // is the merge-direction residual — unreachable via `type_of`
            // today since no expression types to them here.
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_erased_store_member(interner, base, out);
            }
            Type::Intersection(members) => {
                if let Some(&m) = members.first() {
                    self.coll_erased_store_member(interner, m, out);
                }
            }
            // The erased class of a nominal is itself minus the args — interned
            // straight off the `ClassId`, so a PROJECT-class nominal names too
            // (`CoreIndex::class_name_of` can only spell the nine CORE_CLASSES).
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => {
                let class = *class;
                Self::push_store_member(interner, out, Type::Nominal { class, args: vec![] });
            }
            // A class object (`Time`, `Array`) contributes its singleton
            // carrier — already erased-level, and injective, so it separates
            // exactly the edges the reference's `singleton(C)` member does.
            Type::Singleton(class) => {
                let class = *class;
                Self::push_store_member(interner, out, Type::Singleton(class));
            }
            // `Constants`, `Tuple`, `HashShape`, `IntegerRange`: the index's
            // type→class-name erasure (`"a"` -> `String`, `[1]` -> `Array`,
            // `1..3` -> `Integer`). `Dynamic`/`Top`/anything else names
            // nothing.
            _ => {
                if let Some(name) = self.index.class_name_of(interner, ty) {
                    if let Some(class) = self.index.class_id(name) {
                        Self::push_store_member(
                            interner,
                            out,
                            Type::Nominal { class, args: vec![] },
                        );
                    }
                }
            }
        }
    }

    /// Interns `member` and pushes it unless already present — member sets are
    /// sets, so two arms of a union erasing to the same class contribute once.
    fn push_store_member(interner: &mut Interner, out: &mut Vec<TypeId>, member: Type) {
        let m = interner.intern(member);
        if !out.contains(&m) {
            out.push(m);
        }
    }

    /// [`join_flow_envs`] for this pass: two carriers of the SAME collection
    /// class that differ only in the store-value members they accumulated join
    /// to a `Type::Union` of the two, which is what the reference's `Scope#join`
    /// leaves behind once `MutationRejoin` lets the edges diverge.
    ///
    /// Keeping the union rather than collapsing to untyped matters in BOTH
    /// directions. A use site sees no witness either way ([`Typer::coll_carrier`]
    /// has no union arm, exactly as `receiver_descriptor` has none). But a later
    /// STORE re-joins the union into one carrier, and mastodon's
    /// `application_helper.rb:180` needs that: a branch push makes the edges
    /// diverge, the unconditional push after it re-joins them, and the reference
    /// fires on the `compact_blank` that follows. Collapsing to untyped loses
    /// that row, because a mutator on a Dynamic carrier never mints.
    ///
    /// Every other disagreement — a shape against a nominal, two different
    /// collection classes, a non-carrier — still widens to untyped, which is this
    /// pass's standing decline (probes m18/m20).
    ///
    /// [`join_flow_envs`]: crate::join_flow_envs
    /// [`coll_join_envs`] specialized to edges seeded from the same env and
    /// descended over one span: every name that can differ between the edges
    /// is a recorded in-span write, an arm-established binding (`rescue =>
    /// e`, a `rescue => h[:k]` receiver — the collector keeps those out of
    /// `writes`), or a loop-exit widened local, so the join takes over the
    /// `a` edge env and re-joins just those names — instead of rehashing
    /// O(file locals) per `if`/`case`/rescue arm (rigor-rs#424's
    /// sequential-`if` row).
    fn coll_join_envs_delta(
        &self,
        base: &TypeEnv,
        other: &TypeEnv,
        changed: &[String],
        interner: &mut Interner,
    ) -> TypeEnv {
        #[cfg(debug_assertions)]
        let expect = self.coll_join_envs(base, other, interner);
        let mut out = base.clone();
        let u = interner.untyped();
        for name in changed {
            let (a, b) = (
                out.get(name.as_str()).copied(),
                other.get(name.as_str()).copied(),
            );
            let v = match (a, b) {
                // A write the edges never landed (an unevaluated `when`
                // condition, a dead arm) binds nothing on either — the
                // whole-env join produces no entry, so produce none.
                (None, None) => continue,
                (Some(av), Some(bv)) if av == bv => continue,
                (Some(av), Some(bv)) => {
                    self.coll_union_carrier(interner, av, bv).unwrap_or(u)
                }
                _ => u,
            };
            out.insert(Rc::from(name.as_str()), v);
        }
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            out, expect,
            "delta join diverged — an env mutation escaped the `writes` table"
        );
        out
    }

    /// The `changed` set [`coll_join_envs_delta`] re-joins: the in-`span`
    /// `writes` slice (the `widen_flow_writes` widenings, which do not go
    /// through [`coll_env_insert`]), the keys the walker inserted since
    /// `mark` was taken on [`CollCtx::dirty`] (every arm-level binding,
    /// block-bound or otherwise), and the locals a loop's exit edge widens
    /// inside `span` — `widen_loop_exit` overwrites them without going
    /// through the insert helper or a write record.
    fn coll_join_changed(
        &self,
        ast: &LoweredAst,
        ctx: &CollCtx<'_>,
        span: rigor_parse::Span,
        mark: usize,
    ) -> Vec<String> {
        let mut out: Vec<String> = writes_within(ctx.writes, span)
            .iter()
            .map(|(_, n)| n.clone())
            .collect();
        out.extend(
            ctx.dirty.borrow()[mark..]
                .iter()
                .map(|n| n.to_string()),
        );
        let idx = self.reach_index(ast);
        for id in idx.nodes_within(ast, span) {
            if let Node::Loop { .. } = ast.get(id) {
                for name in self.loop_predicate_locals(ast, id) {
                    out.push(name);
                }
            }
        }
        out
    }

    fn coll_join_envs(&self, a: &TypeEnv, b: &TypeEnv, interner: &mut Interner) -> TypeEnv {
        let u = interner.untyped();
        let mut out = TypeEnv::with_capacity(a.len());
        for (k, av) in a {
            let v = match b.get(k) {
                Some(bv) if bv == av => *av,
                Some(bv) => self.coll_union_carrier(interner, *av, *bv).unwrap_or(u),
                None => u,
            };
            out.insert(k.clone(), v);
        }
        for k in b.keys() {
            if !a.contains_key(k) {
                out.insert(k.clone(), u);
            }
        }
        out
    }

    /// The union of two collection carriers of the same class, or `None` when
    /// they are not both that. Members are flattened and sorted so the result is
    /// a function of the SET — two edges that reach the same set must intern to
    /// the same `TypeId` or the next join separates them for no reason.
    fn coll_union_carrier(
        &self,
        interner: &mut Interner,
        a: TypeId,
        b: TypeId,
    ) -> Option<TypeId> {
        let ca = self.coll_union_class(interner, a)?;
        let cb = self.coll_union_class(interner, b)?;
        if ca != cb {
            return None;
        }
        // `Algebra::union` does what this site's hand-rolled loop did —
        // flatten each side's union arms, dedup, sort, collapse — plus the
        // transitive flatten the loop lacked (rigor-rs#685).
        Some(rigor_types::Algebra::union(interner, &[a, b]))
    }

    /// The single collection class a carrier — or a union of carriers — stands
    /// for, or `None` when it is neither.
    fn coll_union_class(&self, interner: &Interner, ty: TypeId) -> Option<&'static str> {
        match interner.get(ty) {
            Type::Nominal { .. } | Type::Tuple(_) | Type::HashShape(_) => {
                self.coll_carrier(interner, ty)
            }
            Type::Union(members) => {
                let mut cls: Option<&'static str> = None;
                for &m in members {
                    let c = self.coll_union_class(interner, m)?;
                    match cls {
                        None => cls = Some(c),
                        Some(prev) if prev == c => {}
                        Some(_) => return None,
                    }
                }
                cls
            }
            _ => None,
        }
    }

    /// The argument positions of `method` that STORE a value into the receiver —
    /// the only ones `MutationRejoin` grows the value side from. Every other
    /// mutator (`delete`, `clear`, `sort!`, …) leaves the member set alone, and
    /// the reference's remaining content adders (`concat`/`insert`/`fill`/
    /// `replace`) stay out of scope for this pass. A Hash `[]=`/`store` also
    /// joins the KEY's type into the reference's K side (`join_added_pairs`) —
    /// this pass's flat member set is value-side only, a documented residual.
    fn coll_store_value_args<'a>(method: &str, args: &'a [NodeId]) -> &'a [NodeId] {
        match method {
            "[]=" | "store" => args.last().map(std::slice::from_ref).unwrap_or(&[]),
            "<<" | "push" | "append" | "unshift" | "prepend" => args,
            _ => &[],
        }
    }

    /// The erased member classes one store call adds to the carrier — for an
    /// Array carrier's `[]=`, the port of `array_added_elements`'s
    /// `index_store_form` dispatch (`content_join.rb:76`, upstream #1141): the
    /// splice forms (`a[i, n] = v`, `a[range] = v`) store the RHS's ELEMENTS,
    /// an unclassifiable index (a splat inside the brackets, a `Range |
    /// Integer` union, an untyped index) contributes BOTH readings, and a
    /// scalar index stores the value itself. The member set is a superset
    /// either way, so over-classifying toward `Either` is the safe side.
    #[allow(clippy::too_many_arguments)]
    fn coll_added_members(
        &self,
        ast: &LoweredAst,
        cls: &str,
        method: &str,
        args: &[NodeId],
        args_plain: bool,
        tenv: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<TypeId> {
        let mut added: Vec<TypeId> = Vec::new();
        if cls == "Array" && method == "[]=" {
            if let Some(&value) = args.last() {
                match self.coll_index_store_form(
                    ast,
                    &args[..args.len() - 1],
                    args_plain,
                    tenv,
                    interner,
                ) {
                    IndexStoreForm::Splice => {
                        self.coll_splice_members(ast, value, tenv, interner, &mut added);
                    }
                    IndexStoreForm::Either => {
                        for m in self.coll_store_value_classes(ast, value, tenv, interner) {
                            Self::push_unique(&mut added, m);
                        }
                        self.coll_splice_members(ast, value, tenv, interner, &mut added);
                    }
                    IndexStoreForm::Element => {
                        for m in self.coll_store_value_classes(ast, value, tenv, interner) {
                            Self::push_unique(&mut added, m);
                        }
                    }
                }
            }
        } else {
            for &a in Typer::coll_store_value_args(method, args) {
                for m in self.coll_store_value_classes(ast, a, tenv, interner) {
                    Self::push_unique(&mut added, m);
                }
            }
        }
        // `join_added_elements`/`join_added_pairs` close with `gradual_floor`:
        // a content-adder's join leaves the bound OPEN (`untyped` enters both
        // sides — the reference renders the floor as the `Dynamic[top]` member
        // of `Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]`). The floor
        // is load-bearing on the union path: a grown edge and an untouched
        // `HashShape`/`Tuple` edge can only stay distinct while their member
        // sets differ. `Dynamic[top]` itself cannot be the marker — it is
        // already the member an untyped SEED value contributes (`{p: @x}`),
        // so the gitlab `attributes[:error] = error if error` → `compact!`
        // row would erase the distinction the floor exists to keep. `top` is
        // the member no store evidence can ever mint, which is exactly the
        // separation the reference's per-side `untyped` gives it.
        if !Typer::coll_store_value_args(method, args).is_empty() {
            Self::push_unique(&mut added, interner.top());
        }
        added
    }

    /// Order-preserving membership insert for a small member set.
    fn push_unique(members: &mut Vec<TypeId>, m: TypeId) {
        if !members.contains(&m) {
            members.push(m);
        }
    }

    /// `index_store_form` (`content_join.rb:320`) over the `[]=` call's leading
    /// (index) arguments, with the reference's `arg_types` nil-membership
    /// played by `args_plain_positional`: a plain positional arg always types
    /// (to `Dynamic` at worst — "an ordinary argument counts as a provable
    /// index however untyped it is"), while a splat or keyword inside the
    /// brackets is the arg the reference cannot count — `a[i, *xs] = v` may
    /// expand to any arity, so an un-plain call reads `Either` (the superset
    /// member set: the element AND the splice's elements). One definite index
    /// reduces to the Range question the definite/could-be pair asks.
    fn coll_index_store_form(
        &self,
        ast: &LoweredAst,
        index_args: &[NodeId],
        args_plain: bool,
        tenv: &TypeEnv,
        interner: &mut Interner,
    ) -> IndexStoreForm {
        if !args_plain || index_args.is_empty() {
            return IndexStoreForm::Either;
        }
        if index_args.len() >= 2 {
            return IndexStoreForm::Splice;
        }
        let ty = self.stmt_value_type(ast, index_args[0], tenv, interner);
        let members = Self::coll_type_members(interner, ty);
        if members.iter().all(|&m| self.coll_definite_range(interner, m)) {
            return IndexStoreForm::Splice;
        }
        if members.iter().all(|&m| !self.coll_could_be_range(interner, m)) {
            return IndexStoreForm::Element;
        }
        IndexStoreForm::Either
    }

    /// `union_members` for this pass: the union's arms, or the type itself.
    fn coll_type_members(interner: &Interner, ty: TypeId) -> Vec<TypeId> {
        match interner.get(ty) {
            Type::Union(members) => members.to_vec(),
            _ => vec![ty],
        }
    }

    /// `range_index?` (`content_join.rb:442`): the index carrier is a Range —
    /// `Nominal[Range]` (what a `(0..1)` literal types to here) or a
    /// refinement / difference over one. Port `Type::IntegerRange` is a
    /// scalar-number refinement, not a Range object, and declines exactly as
    /// the reference's own `IntegerRange` does.
    pub(crate) fn coll_range_index(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Nominal { class, .. } => self.index.class_name_for_id(*class) == Some("Range"),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_range_index(interner, base)
            }
            _ => false,
        }
    }

    /// `definite_range?` (`content_join.rb:351`): the index position PROVABLY
    /// holds a Range — a Range carrier, or a core class whose complete
    /// ancestor chain includes `Range`. A gradual member is excluded before
    /// asking (it accepts in BOTH directions, and an untyped index may hold a
    /// scalar just as well), and an unresolvable chain answers `maybe`, which
    /// declines here — the `Either` reading belongs to
    /// [`Self::coll_could_be_range`].
    pub(crate) fn coll_definite_range(&self, interner: &Interner, ty: TypeId) -> bool {
        if self.coll_range_index(interner, ty) {
            return true;
        }
        match interner.get(ty) {
            Type::Dynamic(_) | Type::Top => false,
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_definite_range(interner, base)
            }
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => self
                .index
                .class_name_for_id(*class)
                .and_then(|n| self.index.ancestor_names(n))
                .is_some_and(|ns| ns.contains(&"Range")),
            _ => false,
        }
    }

    /// `could_be_range?` (`content_join.rb:374`): the index position MAY hold
    /// a Range at runtime — a definite Range carrier, a gradual member, a
    /// carrier the chains cannot resolve (unresolvable ⇒ `maybe` ⇒ `either`,
    /// the reference's own rule), or a nominal whose complete chain lacks
    /// `Object` (a module — `class MyRange < Range; include Comparable` still
    /// splices). A member provably disjoint from Range — every `Constant`
    /// scalar (the port's `Scalar` holds no Range), `Tuple`, `HashShape`, an
    /// `IntegerRange`, a `Singleton`, a nominal whose chain reaches `Object`
    /// without passing through `Range` — is an element store.
    pub(crate) fn coll_could_be_range(&self, interner: &Interner, ty: TypeId) -> bool {
        if self.coll_range_index(interner, ty) {
            return true;
        }
        match interner.get(ty) {
            Type::Intersection(members) => {
                members
                    .iter()
                    .all(|&part| self.coll_could_be_range(interner, part))
            }
            Type::Dynamic(_) | Type::Top => true,
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_could_be_range(interner, base)
            }
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => {
                match self
                    .index
                    .class_name_for_id(*class)
                    .and_then(|n| self.index.ancestor_names(n))
                {
                    // The chain cannot be resolved ⇒ `maybe` ⇒ either.
                    None => true,
                    Some(chain) => chain.contains(&"Range") || !chain.contains(&"Object"),
                }
            }
            _ => false,
        }
    }

    /// `splice_stored_elements` (`content_join.rb:411`) erased to member
    /// classes: a `Tuple` RHS contributes its own elements, a `Nominal[Array]`
    /// its type args (a bare `Array`'s untyped elements — and a definite
    /// Array-subclass RHS's — name nothing in an erased class set, so both
    /// contribute no member), and any other member contributes its own erased
    /// class. The reference also keeps a `Dynamic[top]` arm beside each
    /// non-Array member for a possible `to_ary` coercion; a gradual arm names
    /// nothing in an erased set, so it drops out here exactly as the seed's
    /// own `Dynamic[top]` does.
    fn coll_splice_members(
        &self,
        ast: &LoweredAst,
        value: NodeId,
        tenv: &TypeEnv,
        interner: &mut Interner,
        out: &mut Vec<TypeId>,
    ) {
        let ty = self.stmt_value_type(ast, value, tenv, interner);
        for m in Self::coll_type_members(interner, ty) {
            let mut base = m;
            while let Type::Refined { base: b, .. } | Type::Difference { base: b, .. } =
                interner.get(base)
            {
                base = *b;
            }
            match interner.get(base) {
                Type::Tuple(elems) => {
                    let elems = elems.clone();
                    for e in elems {
                        self.coll_erased_store_member(interner, e, out);
                    }
                }
                // `Array#[]=` splices an Array RHS directly — `to_ary` is never
                // consulted for one — so its own type args join exactly; a bare
                // `Array` left them unknown (the reference's `[untyped]` arm),
                // which names nothing in an erased member set.
                Type::Nominal { class, args }
                    if self.index.class_name_for_id(*class) == Some("Array") =>
                {
                    let args = args.clone();
                    for a in args {
                        self.coll_erased_store_member(interner, a, out);
                    }
                }
                // A definite Array SUBCLASS splices the same way, its elements
                // unknown to this seam (`accepts` ⇒ `[untyped]`) — no member.
                // An unresolvable chain is `maybe`, not `yes`, and falls to the
                // member arm like the reference's own.
                Type::Nominal { class, .. } | Type::DataInstance { class, .. }
                    if self.is_array_subclass(*class) => {}
                _ => self.coll_erased_store_member(interner, m, out),
            }
        }
    }

    /// `class` names a definite Array subclass (`accepts` => `yes` in the
    /// reference's terms): resolvable, not `Array` itself, and `Array` appears
    /// among its ancestors. An unresolvable chain is `maybe`, not `yes`.
    pub(crate) fn is_array_subclass(&self, class: ClassId) -> bool {
        self.index.class_name_for_id(class).is_some_and(|n| {
            n != "Array"
                && self
                    .index
                    .ancestor_names(n)
                    .is_some_and(|ns| ns.contains(&"Array"))
        })
    }
}

/// Which store `a[…] = v` performs on an Array carrier (`index_store_form`,
/// `content_join.rb:320`): `a[i] = v` puts `v` in as one element, the splice
/// forms (`a[i, n] = v`, `a[range] = v`) put `v`'s ELEMENTS in, and `Either`
/// is the unclassifiable middle that contributes both readings.
enum IndexStoreForm {
    Splice,
    Either,
    Element,
}

/// The per-program write tables the collection-shape walker threads (bundled to
/// keep the recursive walkers' signatures under the clippy argument limit).
struct CollCtx<'a> {
    /// [`collect_flow_writes`] + [`indexed_flow_writes`] — rebinds AND in-place
    /// mutations, the conservative widening set.
    writes: &'a [(rigor_parse::Span, String)],
    /// REBINDS only (no mutator entries) — used to veto the keep-nominal
    /// widening when the call that mutates also reassigns the same local.
    rebinds: &'a [(rigor_parse::Span, String)],
    /// Every key the walk `insert`s into any env, in insert order. A
    /// `coll_flow_*` edge env is insert-only (its writes land on
    /// [`coll_flow_stmt`]/[`coll_flow_expr`]'s `tenv`), but the write
    /// collector does not see them all — a block/lambda-bound local's
    /// write OR mutation, a `rescue => e`/`rescue => h[:k]` binding live
    /// outside `writes` — so an edge's changed set reads `dirty[mark..]`
    /// rather than a syntax enumeration (rigor-rs#424 review F1: a
    /// block-local `args << u` mutation is out of `writes` AND out of the
    /// local-write nodes).
    dirty: std::cell::RefCell<Vec<Rc<str>>>,
    /// Every walk of a `begin`/`rescue`, per node (rigor-rs#973,
    /// [`Typer::coll_flow_begin_memo`]).
    begin_memo: std::cell::RefCell<HashMap<NodeId, Vec<BeginMemo>>>,
    /// The spans of the `begin`s that ran past [`BEGIN_WALK_BUDGET`].
    bailed: std::cell::RefCell<Vec<rigor_parse::Span>>,
}

/// The distinct entry envs one `begin`/`rescue` is walked over before it
/// declines (rigor-rs#973). Only a retry re-run walks a `begin` more than
/// once: one level that binds a new local per nesting doubles the entries
/// of the level below it.
const BEGIN_WALK_BUDGET: usize = 64;

/// One memoised walk of a `begin`/`rescue`: the entry env and position it
/// ran on, the exit env it produced and the deduped `dirty` keys it pushed.
struct BeginMemo {
    entry: TypeEnv,
    stmt_position: bool,
    exit: TypeEnv,
    dirty: Vec<Rc<str>>,
}

/// `env.insert` that also records the key for [`coll_join_changed`]'s
/// `changed` set — an edge descent's env mutations are exactly these
/// inserts plus the `writes`-table widenings and the loop-exit widenings
/// [`coll_join_changed`] adds itself.
fn coll_env_insert(ctx: &CollCtx<'_>, env: &mut TypeEnv, name: &str, ty: TypeId) {
    ctx.dirty.borrow_mut().push(Rc::from(name));
    env.insert(Rc::from(name), ty);
}

/// `tenv` with the closure-shadow names of recovered child `id` dropped —
/// its crossed closures' own locals ([`LoweredAst::closure_bound_names`],
/// rigor-rs#137) and the enclosing locals an unentered closure writes
/// ([`LoweredAst::closure_widened_names`], rigor-rs#493) — or `None` when
/// `id` carries neither.
fn closure_shadowed_env(ast: &LoweredAst, id: NodeId, tenv: &TypeEnv) -> Option<TypeEnv> {
    let bound = ast.closure_bound_names(id);
    let widened = ast.closure_widened_names(id);
    if bound.is_empty() && widened.is_empty() {
        return None;
    }
    let mut shadowed = tenv.clone();
    for name in bound.iter().chain(widened) {
        shadowed.remove(name.as_str());
    }
    Some(shadowed)
}
