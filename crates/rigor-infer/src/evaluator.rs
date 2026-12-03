//! The ADR-0047 threaded-scope evaluator core, in shadow.
//!
//! S4 ports the reference `StatementEvaluator`'s straight-line statement
//! threading and branch joins only. No production consumer reads this module;
//! the per-node table exists so the shadow-diff harness can compare the new
//! path with the legacy envs and the pinned oracle.
//!
//! The boundary is deliberate: loops (S7), exceptions (S9), closure blocks
//! and lambdas (S12) and multi-assign/op-write/operand threading (S13) are
//! not ad-hoc approximated here. Def/class/module bodies ARE evaluated under
//! a fresh local scope because Ruby gives them independent locals; parameter
//! binding, self, closure capture and writeback remain S12. A node outside
//! the straight-line/branch core is still typed best-effort for the shadow
//! report through the existing expression typer, but its output scope carries
//! the ADR-0038 decline bit. S5's narrowing is edge-sensitive scope
//! refinement in `narrowing.rs`, never a global type replacement.

use std::collections::{HashMap, HashSet};

use rigor_parse::{Compound, JumpKind, LoweredAst, Node, NodeId, Span, StatementsKind};
use rigor_types::{Interner, Scalar, Type, TypeId};

use crate::{
    Typer, exits,
    narrowing::{
        Narrowing, PredicateEdges, has_opaque_write, type_of_in_scope, written_variables,
    },
    scope::{ChainReceiverKind, Scope, combinator_union},
    version_guard,
};

/// `NodeId → Scope` at entry, the port of the reference ScopeIndexer's
/// `on_enter` record. Propagation fills expression-interior nodes from their
/// nearest recorded ancestor; unlike the reference's identity-keyed hash, the
/// lowered arena already keys nodes by stable id.
#[derive(Clone, Debug, Default)]
pub struct ScopeTable {
    entries: HashMap<NodeId, Scope>,
}

impl ScopeTable {
    /// `StatementEvaluator`'s `on_enter` record. Last visit wins, matching
    /// ScopeIndexer's retry-pass contract; S4 itself has no re-evaluation yet.
    pub fn record(&mut self, node: NodeId, scope: &Scope) {
        self.entries.insert(node, scope.clone());
    }

    /// ScopeIndexer propagation fills only nodes the evaluator did not visit.
    fn propagate(&mut self, node: NodeId, scope: &Scope) {
        self.entries.entry(node).or_insert_with(|| scope.clone());
    }

    pub fn get(&self, node: NodeId) -> Option<&Scope> {
        self.entries.get(&node)
    }

    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &Scope)> {
        self.entries.iter().map(|(&node, scope)| (node, scope))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A reference mechanism S4 knowingly does not port yet. The evaluator must
/// not silently skip these: the shadow report aggregates them, and later slices
/// remove kinds as the corresponding machinery lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeferredKind {
    /// `evaluate`'s pre-dispatch `forget_last_line` step.
    ForgetLastLineFirst,
    /// The post-dispatch `forget_rebound_specials` regexp-global invalidation.
    ForgetReboundSpecials,
    /// `reset_ivars_past_unknown_code` around unknown code (`call`, `yield`, `super`).
    ResetIvarsPastUnknownCode,
    /// `forget_implicit_call_guards` for a compound write / `for` implicit call.
    ForgetImplicitCallGuards,
    /// `KeyPresenceGuard.invalidate_after_write` after an aliasing write.
    ForgetAliasedKeyGuards,
    /// `eval_call`'s scope effects and block entry. The value type is still the
    /// existing expression typer's best effort; the scope is declined.
    EvalCall,
    /// `Narrowing.predicate_scopes` / `case_when_scopes` (S5).
    NarrowingEdges,
    /// The special edge construction for an `&&`/`||` whose right operand has effects.
    AndOrRightEffects,
    /// `UntypedRejoin.apply` after a branch/case join.
    UntypedRejoin,
    /// `thread_operand` / `OperandWalk` for writes and jumps inside operands (S13).
    OperandThreading,
    /// `case`/`in` pattern binding and pattern narrowing.
    PatternBindings,
    /// Lambda bodies and closure block entry, plus the def/class/module body
    /// machinery S12 still owns (parameters, self, capture and writeback).
    ScopeBarriers,
    /// Constant, ivar, cvar and global write semantics beyond a plain passthrough.
    NonLocalWrites,
    /// Local-write provenance marks (`rhs_origin`, construction facts,
    /// inferred-param and optimistic-copy bookkeeping).
    WriteProvenance,
    /// `OptimisticOrigin` vetoes in `branch_certainty` / `right_operand_dead?`.
    /// S4 does not propagate optimistic marks, so it cannot decide the veto;
    /// recording the step keeps the missing judgment explicit (S11).
    OptimisticOriginVeto,
    /// Loops, real `begin`/`rescue`, multi-write and compound-write control edges.
    ControlFlowEdges,
    /// Next/break/return sink collection and join consumers.
    JumpSinks,
}

impl DeferredKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ForgetLastLineFirst => "forget_last_line_first",
            Self::ForgetReboundSpecials => "forget_rebound_specials",
            Self::ResetIvarsPastUnknownCode => "reset_ivars_past_unknown_code",
            Self::ForgetImplicitCallGuards => "forget_implicit_call_guards",
            Self::ForgetAliasedKeyGuards => "forget_aliased_key_guards",
            Self::EvalCall => "eval_call",
            Self::NarrowingEdges => "narrowing_edges",
            Self::AndOrRightEffects => "and_or_right_effects",
            Self::UntypedRejoin => "untyped_rejoin",
            Self::OperandThreading => "operand_threading",
            Self::PatternBindings => "pattern_bindings",
            Self::ScopeBarriers => "scope_barriers",
            Self::NonLocalWrites => "non_local_writes",
            Self::WriteProvenance => "write_provenance",
            Self::OptimisticOriginVeto => "optimistic_origin_veto",
            Self::ControlFlowEdges => "control_flow_edges",
            Self::JumpSinks => "jump_sinks",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeferredStep {
    pub node: NodeId,
    pub kind: DeferredKind,
}

/// One shadow evaluation of a lowered file or body.
pub struct Evaluation {
    pub ty: TypeId,
    pub exit: Scope,
    pub table: ScopeTable,
    pub deferred: Vec<DeferredStep>,
}

/// Evaluate `ast`'s root in shadow from an empty S3 scope. `typer` is the
/// existing expression typer used where the reference's default arm reads
/// `scope.type_of`; it is not a consumer of the new table.
pub fn evaluate_program(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Evaluation {
    let seed = Scope::new(interner);
    let mut evaluator = Evaluator {
        ast,
        typer,
        interner,
        table: ScopeTable::default(),
        deferred: Vec::new(),
        dead: HashSet::new(),
        declined_interiors: HashSet::new(),
        unmodeled_writes: collect_unmodeled_writes(ast),
        unmodeled_effects: HashMap::new(),
    };
    let (ty, exit) = evaluator.evaluate(ast.root(), &seed);
    evaluator.propagate(ast.root(), &seed);
    Evaluation {
        ty,
        exit,
        table: evaluator.table,
        deferred: evaluator.deferred,
    }
}

struct Evaluator<'a, 'i> {
    ast: &'a LoweredAst,
    typer: &'a Typer<'i>,
    interner: &'a mut Interner,
    table: ScopeTable,
    deferred: Vec<DeferredStep>,
    /// Roots of arms a decidable predicate proved dead. Propagation must not
    /// synthesize scopes for them: in the reference they are never evaluated
    /// or recorded (`live_branch_for_if`, :2379).
    dead: HashSet<NodeId>,
    /// Nodes whose evaluation declines or whose operand writes S13 owns. Their
    /// post-scope is already poisoned; propagation must poison their interior
    /// too, because a read after an unevaluated operand write must not inherit
    /// the pre-write entry scope as though it were exact.
    declined_interiors: HashSet<NodeId>,
    /// Floating pattern/unmodeled write markers by span. They are not
    /// structural children, so scanning the arena once up front keeps every
    /// span-containment query out of the evaluator's per-write hot path.
    unmodeled_writes: Vec<(Span, Vec<String>)>,
    /// Per-local poison an unmodeled node owns, computed once when the node is
    /// evaluated. Propagation must apply the same poison inside the node: the
    /// reference evaluates those children in order, but S6 does not, so an
    /// interior read must not inherit an apparently fresh pre-write local.
    unmodeled_effects: HashMap<NodeId, HashSet<String>>,
}

impl<'a, 'i> Evaluator<'a, 'i> {
    fn defer(&mut self, node: NodeId, kind: DeferredKind) {
        self.deferred.push(DeferredStep { node, kind });
    }

    /// `Narrowing.predicate_scopes` for one already-evaluated predicate. The
    /// analyser owns shape recognition; unsupported catalogue-exterior shapes
    /// keep the entry scope here and leave an explicit `narrowing_edges` step.
    fn predicate_edges(&mut self, node: NodeId, post: &Scope) -> PredicateEdges {
        let mut edges = {
            let mut narrowing = Narrowing::new(self.ast, self.typer, &mut *self.interner);
            narrowing.predicate_scopes(node, post)
        };
        if !edges.supported {
            self.defer(node, DeferredKind::NarrowingEdges);
            // Unsupported narrowing is not a whole-scope poison: a bare
            // implicit call such as `if c` cannot rebind or narrow `x`. It
            // poisons only locals the unsupported predicate mentions. That
            // per-local evidence is what the S6 possible-nil reader requires;
            // treating every `narrowing_edges` defer as global would make the
            // Scope table useless in exactly the control-flow rows it exists
            // to serve, while treating it as exact would reopen rows like
            // `v != nil` where the missing edge narrows nil away.
            let targets = local_names_in(self.ast, node);
            if !targets.is_empty() {
                edges.truthy = edges.truthy.with_declined_locals(targets.iter());
                edges.falsey = edges.falsey.with_declined_locals(targets.iter());
            }
        }
        edges
    }

    /// `Narrowing.case_when_scopes` through the evaluator's interner. The
    /// boolean is the shadow port's coverage bit: an unread condition family
    /// keeps the conservative scopes but remains visible as a defer.
    fn case_when_scopes(
        &mut self,
        subject: NodeId,
        conditions: &[NodeId],
        scope: &Scope,
    ) -> (Scope, Scope, bool) {
        let mut narrowing = Narrowing::new(self.ast, self.typer, &mut *self.interner);
        narrowing.case_when_scopes(subject, conditions, scope)
    }

    /// The variable key `when_test_rebinds_subject?` reads. Parentheses around
    /// a single expression are already unwrapped by lowering.
    fn case_subject_key(&self, subject: NodeId) -> Option<String> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                Some(name.clone())
            }
            Node::InstanceVariableWrite { name, .. } => Some(name.clone()),
            Node::VariableRead { name, .. } | Node::VariableWrite { name, .. }
                if (name.starts_with('@') && !name.starts_with("@@")) || name.starts_with('$') =>
            {
                Some(name.clone())
            }
            Node::ConstantRead {
                name,
                dynamic_base,
                rooted,
                ..
            } if !dynamic_base && !name.is_empty() => Some(if *rooted {
                format!("::{name}")
            } else {
                name.to_string()
            }),
            _ => None,
        }
    }

    /// The bare-local spelling of a case subject, when it is one. This is
    /// deliberately narrower than `case_subject_key`, which also names ivars,
    /// globals and constants for their own guard tables.
    fn case_subject_local_name(&self, subject: NodeId) -> Option<String> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                Some(name.clone())
            }
            _ => None,
        }
    }

    /// The binding `when_test_rebinds_subject?` compares before and after a
    /// test. Constant subjects read the constant-narrowing side table; the
    /// others read their slot.
    fn case_subject_binding(&self, subject: NodeId, scope: &Scope) -> Option<TypeId> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                scope.local(name)
            }
            Node::InstanceVariableWrite { name, .. } => scope.ivar(name),
            Node::VariableRead { name, .. } | Node::VariableWrite { name, .. }
                if name.starts_with('@') && !name.starts_with("@@") =>
            {
                scope.ivar(name)
            }
            Node::VariableRead { name, .. } | Node::VariableWrite { name, .. }
                if name.starts_with('$') =>
            {
                scope.global(name)
            }
            Node::ConstantRead {
                name,
                dynamic_base,
                rooted,
                ..
            } if !dynamic_base && !name.is_empty() => {
                let key = if *rooted {
                    format!("::{name}")
                } else {
                    name.to_string()
                };
                scope.constant_narrowing(&key)
            }
            _ => None,
        }
    }

    /// `UntypedRejoin.apply` (untyped_rejoin.rb:43): when a branch merge
    /// turned an originally untyped local into a union that still has a
    /// Dynamic member, the merge is read as the original untyped binding —
    /// unless an arm wrote the local, in which case the union is a real
    /// write union rather than merely a rejoined narrowing.
    fn untyped_rejoin(&self, joined: &Scope, entry: &Scope, arms: &[NodeId]) -> Scope {
        let mut written = HashSet::new();
        for &arm in arms {
            written.extend(written_variables(self.ast, arm));
        }
        let mut replacements = Vec::new();
        for (name, joined_ty) in joined.local_entries() {
            let Some(entry_ty) = entry.local(&name) else {
                continue;
            };
            if !self.untyped_type(entry_ty) || written.contains(&name) {
                continue;
            }
            let Type::Union(members) = self.interner.get(joined_ty) else {
                continue;
            };
            if members
                .iter()
                .any(|&member| matches!(self.interner.get(member), Type::Dynamic(_)))
            {
                replacements.push((name, entry_ty));
            }
        }
        joined.with_rejoined_locals(&replacements)
    }

    fn untyped_type(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Dynamic(facet) => *facet == self.interner.top(),
            _ => false,
        }
    }

    /// `ran_edge` (`statement_evaluator.rb:4428`): run the whole operator's
    /// narrowing analysis over the post-right scope, then overlay only ivar and
    /// global entries the operator did not itself write. Local writes are
    /// already present in the right operand edge; constants are intentionally
    /// not part of the reference overlay.
    fn ran_edge_overlay(
        &mut self,
        node: NodeId,
        is_and: bool,
        right_edge: &Scope,
        right_scope: &Scope,
    ) -> Scope {
        let edges = self.predicate_edges(node, right_scope);
        let renarrowed = if is_and { edges.truthy } else { edges.falsey };
        let written = written_variables(self.ast, node);
        if has_opaque_write(self.ast, node) {
            // The lowered tree does not name every non-local operator/multi
            // write target. Where one is present the reference's
            // `written.include?` veto cannot be answered exactly; keeping the
            // right edge unoverlaid is the safe shadow answer, and S13's
            // operand-threading defer already marks the missing precision.
            return right_edge.clone();
        }
        let mut overlaid = right_edge.clone();
        for (name, ty) in renarrowed.ivar_entries() {
            if !written.contains(&name) && overlaid.ivar(&name) != Some(ty) {
                overlaid = overlaid.with_ivar(&name, ty);
            }
        }
        for (name, ty) in renarrowed.global_entries() {
            if !written.contains(&name) && overlaid.global(&name) != Some(ty) {
                overlaid = overlaid.with_global(&name, ty);
            }
        }
        overlaid
    }

    /// `StatementEvaluator#evaluate` (statement_evaluator.rb:447). Record the
    /// entry scope before dispatch, then run the S4 subset of the handler
    /// table. The reference's immutable-evaluator allocation is representation;
    /// Rust threads the scope by value-like immutable clones instead.
    fn evaluate(&mut self, node: NodeId, scope: &Scope) -> (TypeId, Scope) {
        self.table.record(node, scope);
        self.record_evaluate_frame_steps(node, scope);
        let shaped = self.ast.get(node).clone();
        match shaped {
            Node::Program { body, .. } => self.eval_statements(&body, scope),
            Node::Statements {
                body,
                kind: StatementsKind::Sequence,
                ..
            } => self.eval_statements(&body, scope),
            Node::LocalVariableWrite { name, value, .. } => {
                self.defer(node, DeferredKind::ForgetAliasedKeyGuards);
                self.defer(node, DeferredKind::WriteProvenance);
                let (rhs, post_rhs) = self.evaluate(value, scope);
                let mut next = post_rhs.with_local(&name, rhs);
                // `with_local` intentionally drops the name's poison mark: a
                // fresh exact write can re-establish exact evidence. Keep or
                // re-add the mark only when the RHS depended on a poisoned
                // local, or when evaluation of the RHS itself introduced a
                // poisoned write/refinement of this same slot (operand
                // threading, a closure write, or an unsupported narrowing).
                let rhs_reads_poisoned = local_read_names_in(self.ast, value)
                    .iter()
                    .any(|read| post_rhs.local_declined(read));
                let mut rhs_writes = local_write_names_in(self.ast, value);
                rhs_writes.extend(self.span_unmodeled_local_write_names(value));
                let rhs_writes_name = rhs_writes.contains(&name);
                let rhs_poisoned_name = post_rhs.local_declined(&name)
                    && (!scope.local_declined(&name) || rhs_writes_name);
                if rhs_reads_poisoned || rhs_poisoned_name {
                    next = next.with_declined_local(&name);
                }
                (rhs, next)
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => {
                let (ty, post) = self.eval_if(node, predicate, &then_body, &else_body, is_unless, scope);
                let hidden = self.span_unmodeled_local_write_names(node);
                (ty, post.with_declined_locals(hidden.iter()))
            }
            Node::Case {
                predicate,
                branches,
                else_body,
                ..
            } => {
                let (ty, post) = self.eval_case(node, predicate, &branches, &else_body, scope);
                let hidden = self.span_unmodeled_local_write_names(node);
                (ty, post.with_declined_locals(hidden.iter()))
            }
            Node::Logical {
                left,
                right,
                is_and,
                ..
            } => self.eval_and_or(node, left, right, is_and, scope),
            // `eval_def` / `eval_class_or_module` (:4646/:4597) leave the
            // enclosing scope unchanged. Ruby gives each body a fresh LOCAL
            // scope, so evaluate it under one: this is deliberately only the
            // independence half of S12 (no parameter bindings, self type,
            // return-value writeback or closure capture), but it keeps the
            // per-node table honest for the many rule rows inside straight-line
            // method bodies. Blocks/lambdas still wait for S12 because they DO
            // capture outer locals.
            Node::Definition {
                body,
                singleton_operand,
                param_names,
                ..
            } => {
                self.defer(node, DeferredKind::ScopeBarriers);
                let mut post = scope.clone();
                if let Some(operand) = singleton_operand {
                    post = self.evaluate(operand, &post).1;
                }
                self.eval_fresh_body(&body, &param_names);
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, post)
            }
            Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => {
                self.defer(node, DeferredKind::ScopeBarriers);
                self.eval_fresh_body(&body, &[]);
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, scope.clone())
            }
            // A constant write does not thread local writes inside its value
            // in the reference (`eval_constant_write`, :1582). Its remaining
            // constant-guard/meta-class effects are non-local machinery, so
            // the scope passthrough stays exact while those steps are logged.
            Node::ConstantWrite { .. } => {
                self.defer(node, DeferredKind::NonLocalWrites);
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, scope.clone())
            }
            // `eval_return` / `eval_next` / `eval_break`: the control-transfer
            // value is Bot. S4 has no live sink consumer, but the sink boundary
            // is recorded instead of giving the jump an ad-hoc scope effect.
            Node::Return { .. } => {
                self.defer(node, DeferredKind::JumpSinks);
                (self.interner.bottom(), scope.clone())
            }
            Node::Other {
                jump: Some(JumpKind::Next | JumpKind::Break),
                ..
            }
            | Node::Statements {
                kind: StatementsKind::Jump(_),
                ..
            } => {
                self.defer(node, DeferredKind::JumpSinks);
                (self.interner.bottom(), scope.clone())
            }
            Node::BeginRescue { body, clauses, .. }
                if clauses.is_empty()
                    && (self.ast.is_else_carrier(node) || self.ast.is_paren_carrier(node)) =>
            {
                self.eval_statements(&body, scope)
            }
            _ => self.eval_default(node, scope),
        }
    }

    /// Record the `forget_*` frame steps S4 cannot perform yet. These are
    /// deliberately attached at the same point `evaluate` applies them in the
    /// reference, rather than being silently absent.
    fn record_evaluate_frame_steps(&mut self, node: NodeId, scope: &Scope) {
        if scope.global("$_").is_some() && !self.sequenced_for_last_line(node) {
            self.defer(node, DeferredKind::ForgetLastLineFirst);
        }
        match self.ast.get(node) {
            Node::Call { .. } => {
                self.defer(node, DeferredKind::EvalCall);
                self.defer(node, DeferredKind::ResetIvarsPastUnknownCode);
            }
            Node::LocalVariableOpWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::Loop { .. } => {
                self.defer(node, DeferredKind::ForgetImplicitCallGuards);
            }
            Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::MultiWrite { .. }
            | Node::UnmodeledWrite { .. } => {
                self.defer(node, DeferredKind::ForgetAliasedKeyGuards);
            }
            _ => {}
        }
    }

    /// `SEQUENCED_NODES` (statement_evaluator.rb:498) as the lowered arena can
    /// represent it. A sequenced node threads its parts in order, so it does
    /// not need the whole-node pre-forget.
    fn sequenced_for_last_line(&self, node: NodeId) -> bool {
        matches!(
            self.ast.get(node),
            Node::Program { .. }
                | Node::Statements {
                    kind: StatementsKind::Sequence,
                    ..
                }
                | Node::If { .. }
                | Node::Case { .. }
                | Node::When { .. }
                | Node::BeginRescue { .. }
                | Node::Loop { .. }
                | Node::Logical { .. }
                | Node::Definition { .. }
                | Node::ClassDef { .. }
                | Node::ModuleDef { .. }
                | Node::Lambda { .. }
        )
    }

    /// `eval_statements` (statement_evaluator.rb:1351): thread every child in
    /// declaration order; the value is the tail's, nil for an empty body.
    fn eval_statements(&mut self, body: &[NodeId], scope: &Scope) -> (TypeId, Scope) {
        let mut result = self.interner.nil();
        let mut current = scope.clone();
        for &stmt in body {
            let (ty, post) = self.evaluate(stmt, &current);
            result = ty;
            current = post;
        }
        (result, current)
    }

    /// `eval_branch_or_nil` (statement_evaluator.rb:9746). In the lowered
    /// arena a missing branch and an empty statement list share one shape; both
    /// produce nil under the entry scope.
    fn eval_branch_or_nil(&mut self, body: &[NodeId], scope: &Scope) -> (TypeId, Scope) {
        self.eval_statements(body, scope)
    }

    /// `eval_if` / `eval_unless` (statement_evaluator.rb:2289/:2331). The
    /// branch-join mechanics are ported, `eval_with_edges` supplies S5's
    /// truthy/falsey entries, and the post-join untyped rejoin is the small
    /// local-only correction the reference applies at the same merge.
    fn eval_if(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        then_body: &[NodeId],
        else_body: &[NodeId],
        is_unless: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let (pred_type, post_pred, truthy_scope, falsey_scope) =
            self.eval_with_edges(predicate, scope);

        let guard = version_guard::guard_truthiness(self.ast, predicate);
        let certainty = guard.or_else(|| self.typer.predicate_certainty(pred_type, self.interner));
        if guard.is_none() {
            // `branch_certainty` consults `optimistic_carrier?` before trusting
            // the type. S11 owns the marks that decide that veto.
            self.defer(node, DeferredKind::OptimisticOriginVeto);
        }
        if let Some(truthy) = certainty {
            // `live_branch_for_if` / `live_branch_for_unless`. Without S5's
            // operand-aware edge scopes the live branch starts at post_pred,
            // which is exactly the reference's non-and/or fast path.
            let live_is_then = if is_unless { !truthy } else { truthy };
            let live_body = if live_is_then { then_body } else { else_body };
            let dead_body = if live_is_then { else_body } else { then_body };
            self.dead.extend(dead_body.iter().copied());
            // `live_branch_scopes` (:2398): ordinarily the post-predicate
            // scope, but the operand-aware edge under an effect-bearing
            // `&&`/`||`. `eval_with_edges` already makes the ordinary edges
            // identical to post_pred, so selecting by polarity is exact here.
            let live_entry = if truthy { &truthy_scope } else { &falsey_scope };
            let live = self.eval_branch_or_nil(live_body, live_entry);
            // The reference reads `node.statements` here even when the live
            // arm was the absent/present else (:2302). That oddity matters to
            // the edge selection and is ported deliberately.
            if else_body.is_empty()
                && exits::branch_terminates_body(self.ast, then_body, live.0, self.interner)
            {
                let continuation = if is_unless {
                    truthy_scope
                } else {
                    falsey_scope
                };
                return (live.0, continuation);
            }
            return live;
        }

        let (then_entry, else_entry) = if is_unless {
            (&falsey_scope, &truthy_scope)
        } else {
            (&truthy_scope, &falsey_scope)
        };
        let (then_type, then_scope) = self.eval_branch_or_nil(then_body, then_entry);
        let (else_type, else_scope) = self.eval_branch_or_nil(else_body, else_entry);
        let result_type = combinator_union(self.interner, then_type, else_type);

        // Early-return narrowing, `eval_if`/:2313 and `eval_unless`/:2349.
        if else_body.is_empty()
            && exits::branch_terminates_body(self.ast, then_body, then_type, self.interner)
        {
            let continuation = if is_unless {
                truthy_scope
            } else {
                falsey_scope
            };
            return (result_type, continuation);
        }

        // Symmetric else/elsif termination. The reference passes the raw
        // subsequent node here, not a synthesized statement list.
        if !then_body.is_empty() && self.subsequent_terminates(else_body, else_type) {
            return (result_type, then_scope);
        }

        // `if_join` (:2368): the strict syntactic-only predicate can select
        // the else's exit scope even when `branch_terminates?` could not.
        if !else_body.is_empty()
            && exits::branch_certainly_exits_body(self.typer, self.ast, then_body)
        {
            return (result_type, else_scope);
        }

        let joined = then_scope.join_with_nil_injection(&else_scope, self.interner);
        let arms: Vec<NodeId> = then_body
            .iter()
            .chain(else_body.iter())
            .copied()
            .collect();
        (result_type, self.untyped_rejoin(&joined, &post_pred, &arms))
    }

    /// `branch_terminates?(node.subsequent, else_type)`: an `elsif` is the
    /// nested If node, a direct else is the reference's raw ElseNode. The
    /// lowering stores that subsequent as the single element of `else_body`.
    fn subsequent_terminates(&mut self, else_body: &[NodeId], else_type: TypeId) -> bool {
        match else_body {
            [] => false,
            [subsequent] => {
                exits::branch_terminates(self.ast, *subsequent, else_type, self.interner)
            }
            // Not a shape the current lowering produces. The raw subsequent is
            // never a multi-statement list in Prism, so do not invent one.
            _ => false,
        }
    }

    /// `eval_case` (statement_evaluator.rb:2438), for `case`/`when`. Clause
    /// matching uses S5's class/regexp/range edge machinery; pattern matching
    /// still declines. The part that moves locals is ported too: code-running
    /// `when` tests are evaluated in clause order, subjectless conditions run
    /// through the predicate-edge walker, bodies enter from the nil-injected
    /// test-exit join, and branch post-scopes use the reference's Bot filter.
    /// `case`/`in` declines rather than reconstructing pattern bindings.
    fn eval_case(
        &mut self,
        node: NodeId,
        predicate: Option<NodeId>,
        branches: &[NodeId],
        else_body: &[NodeId],
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let post_pred = if let Some(predicate) = predicate {
            self.evaluate(predicate, scope).1
        } else {
            scope.clone()
        };
        let mut falsey_scope = post_pred.clone();
        let mut results: Vec<(TypeId, Scope)> = Vec::new();
        let mut saw_pattern = false;
        // A `case` with a subject owns one extra narrowing mechanism per
        // `when` clause. The bit stays true only while every such clause is
        // covered by the S5 catalogue; unread condition families keep their
        // conservative scopes and re-add the defer marker.
        let mut subject_narrowing_complete = true;
        // `subject_when_scopes` returns its `rebound` bit to the case walker:
        // once one test may have rebound the subject, no LATER clause narrows
        // it either. This is not per-clause state.
        let mut subject_rebound = false;

        for &branch in branches {
            let shaped = self.ast.get(branch).clone();
            match shaped {
                Node::When {
                    conditions, body, ..
                } => {
                    // ADR-47 WD2's clause-entry record: the first condition is
                    // the node downstream rules read, even though S5 will own
                    // the edge that produced it.
                    if let Some(&first) = conditions.first() {
                        self.table.record(first, &falsey_scope);
                    }
                    let mut clause_covered = true;
                    let body_entry = if let Some(subject) = predicate {
                        if subject_rebound
                            || conditions
                                .iter()
                                .any(|&condition| self.when_test_runs_code(condition))
                        {
                            // `subject_when_scopes` (:2562): each test that runs
                            // code is evaluated in order, the body joins their
                            // exits, and the next clause starts from the last exit.
                            // Class narrowing is then applied over the joined
                            // body entry and the final after-test scope.
                            let mut after = falsey_scope.clone();
                            let mut test_exits = Vec::new();
                            let subject_key = self.case_subject_key(subject);
                            let mut rebound = subject_rebound;
                            for &condition in &conditions {
                                let before = after.clone();
                                let before_binding = self.case_subject_binding(subject, &before);
                                let (_, post_test) = self.evaluate(condition, &after);
                                after = post_test;
                                if let Some(key) = subject_key.as_deref() {
                                    rebound |= before_binding
                                        != self.case_subject_binding(subject, &after);
                                    rebound |= written_variables(self.ast, condition).contains(key);
                                    rebound |= has_opaque_write(self.ast, condition);
                                    // The exact `InterveningIvarReset` /
                                    // `GlobalWriterReach` / `GuardRebinding`
                                    // proofs are later call-effect machinery.
                                    // Until then any code-running test is a
                                    // conservative rebind of a non-local or
                                    // constant subject; locals cannot be
                                    // rebound through a call.
                                    rebound |= self.when_test_runs_code(condition)
                                        && ((key.starts_with('@') && !key.starts_with("@@"))
                                            || key.starts_with('$')
                                            || key.starts_with("::")
                                            || key
                                                .chars()
                                                .next()
                                                .is_some_and(|first| first.is_ascii_uppercase()));
                                }
                                test_exits.push(after.clone());
                            }
                            subject_rebound = rebound;
                            let joined_tests = self.reduce_scopes_with_nil_injection(&test_exits);
                            if rebound {
                                // A rebound subject is deliberately not
                                // re-narrowed. The precise may-write side of
                                // `when_test_rebinds_subject?` still belongs
                                // to the call-effect machinery, so keep the
                                // defer marker on every indirect-rebinding
                                // shape even though the direct-write answer is
                                // already correct. A global subject is the one
                                // slot the reference actively forgets here
                                // (`forget_called_global_subject`).
                                let (mut body_entry, mut after_test) = (joined_tests, after);
                                if subject_key.as_deref().is_some_and(|key| key.starts_with('$')) {
                                    let untyped = self.interner.untyped();
                                    if let Some(key) = subject_key.as_deref() {
                                        body_entry = body_entry.with_global(key, untyped);
                                        after_test = after_test.with_global(key, untyped);
                                    }
                                }
                                falsey_scope = after_test;
                                clause_covered = false;
                                body_entry
                            } else {
                                let (body_scope, _, body_covered) =
                                    self.case_when_scopes(subject, &conditions, &joined_tests);
                                let (_, next_falsey, falsey_covered) =
                                    self.case_when_scopes(subject, &conditions, &after);
                                falsey_scope = next_falsey;
                                clause_covered = body_covered && falsey_covered;
                                // A non-local subject can be rebindable through
                                // a call (`InterveningIvarReset`,
                                // `GlobalWriterReach`, `GuardRebinding`). S5
                                // narrows the class edges here but does not
                                // pretend that reachability proof is ported.
                                if subject_key.as_deref().is_some_and(|key| {
                                    (key.starts_with('@') && !key.starts_with("@@"))
                                        || key.starts_with('$')
                                        || key
                                            .chars()
                                            .next()
                                            .is_some_and(|first| first.is_ascii_uppercase())
                                        || key.starts_with("::")
                                }) {
                                    clause_covered = false;
                                }
                                body_scope
                            }
                        } else {
                            // Code-free tests are not evaluated at all
                            // (`subject_when_scopes`, :2564-2566); the two
                            // clause edges are exactly `case_when_scopes`.
                            let (body_scope, next_falsey, covered) =
                                self.case_when_scopes(subject, &conditions, &falsey_scope);
                            falsey_scope = next_falsey;
                            clause_covered = covered;
                            body_scope
                        }
                    } else {
                        // `subjectless_when_scopes` (:2696): the next clause is
                        // the running falsey edge; the body joins truthy edges.
                        // Each condition's own `eval_with_edges` carries its
                        // narrowing support bit, so no extra case-level defer
                        // is needed for this form.
                        let mut running_falsey = falsey_scope.clone();
                        let mut truthy_edges = Vec::new();
                        for &condition in &conditions {
                            let (_, _, truthy, falsey) =
                                self.eval_with_edges(condition, &running_falsey);
                            truthy_edges.push(truthy);
                            running_falsey = falsey;
                        }
                        falsey_scope = running_falsey.clone();
                        if truthy_edges.is_empty() {
                            running_falsey
                        } else {
                            self.reduce_scopes_with_nil_injection(&truthy_edges)
                        }
                    };
                    if predicate.is_some() && !conditions.is_empty() && !clause_covered {
                        self.defer(branch, DeferredKind::NarrowingEdges);
                        subject_narrowing_complete = false;
                    }
                    let mut body_entry = body_entry;
                    if !clause_covered {
                        if let Some(subject) = predicate {
                            if let Some(name) = self.case_subject_local_name(subject) {
                                // An unread case condition family may be exactly
                                // the edge that removes nil in the reference.
                                // Keep the subject precise only for other
                                // readers; a dependent bare-local reader must
                                // decline rather than treat the wide type as
                                // exact.
                                body_entry = body_entry.with_declined_local(&name);
                                falsey_scope = falsey_scope.with_declined_local(&name);
                            }
                        }
                    }

                    // `results << sub_eval(branch, body_scope)` records the
                    // When node itself before `eval_when_or_in` threads its body.
                    self.table.record(branch, &body_entry);
                    let result = self.eval_statements(&body, &body_entry);
                    results.push(result);
                }
                Node::BeginRescue { body, clauses, .. } if clauses.is_empty() => {
                    // The `in` carrier's first child is the pattern. Pattern
                    // binding/narrowing is not reconstructed as a local write,
                    // and the lowered tree cannot distinguish an absent from an
                    // empty `case`/`in` else, so the whole construct declines.
                    if let Some(&pattern) = body.first() {
                        self.table.record(pattern, &falsey_scope);
                    }
                    self.defer(branch, DeferredKind::PatternBindings);
                    saw_pattern = true;
                    let arm_body = body.get(1..).unwrap_or(&[]);
                    let declined_entry = falsey_scope.with_declined();
                    self.table.record(branch, &declined_entry);
                    let result = self.eval_statements(arm_body, &declined_entry);
                    results.push(result);
                }
                _ => {
                    let result = self.evaluate(branch, &falsey_scope.with_declined());
                    results.push(result);
                }
            }
        }

        let else_result = self.eval_statements(else_body, &falsey_scope);
        // `case`/`when` without else has a real no-match nil path. For a
        // pattern case with no visible else the raising no-match path is Bot;
        // because the lowering cannot separate absent from empty else there,
        // the already-declined pattern arm determines the poison either way.
        let include_no_match_path = !else_body.is_empty() || !saw_pattern;
        if include_no_match_path {
            results.push(else_result);
        }

        let mut type_acc: Option<TypeId> = None;
        for (ty, _) in &results {
            type_acc = Some(match type_acc {
                None => *ty,
                Some(acc) => combinator_union(self.interner, acc, *ty),
            });
        }
        let result_type = type_acc.unwrap_or_else(|| self.interner.nil());

        // `join_case_branch_scopes` (:2479). A When/In/Else node is not in the
        // syntactic exit predicate at the pin, so in practice this filter is
        // the type half: drop exactly the arms whose value type is Bot.
        let mut live: Vec<Scope> = results
            .iter()
            .filter(|(ty, _)| !matches!(self.interner.get(*ty), Type::Bottom))
            .map(|(_, scope)| scope.clone())
            .collect();
        if live.is_empty() {
            live = results.iter().map(|(_, scope)| scope.clone()).collect();
        }
        if predicate.is_some() && !subject_narrowing_complete {
            self.defer(node, DeferredKind::NarrowingEdges);
        }
        let mut joined = self.reduce_scopes_with_nil_injection(&live);
        // The reference passes the whole When/Else clause nodes to
        // UntypedRejoin: a write inside a code-running `when` test is an arm
        // write and suppresses rejoin exactly like a write in the body.
        let arms: Vec<NodeId> = branches
            .iter()
            .chain(else_body.iter())
            .copied()
            .collect();
        joined = self.untyped_rejoin(&joined, &post_pred, &arms);
        if saw_pattern {
            joined = joined.with_declined();
        }
        (result_type, joined)
    }

    /// `when_test_runs_code?` (:2590): an operand effect, or a call/super/yield/
    /// lambda anywhere in the test. The lowered tree represents super/yield as
    /// call-like nodes where it can; anything else is still safe because an
    /// unrecognized write is itself an operand effect.
    fn when_test_runs_code(&self, node: NodeId) -> bool {
        if self.has_operand_effect(node) {
            return true;
        }
        match self.ast.get(node) {
            Node::Call { .. } | Node::Lambda { .. } => true,
            shaped => children_of(shaped)
                .into_iter()
                .any(|child| self.when_test_runs_code(child)),
        }
    }

    /// `reduce_scopes_with_nil_injection` (:9769). Reduce order is immaterial
    /// in the reference; left-to-right keeps the construction deterministic.
    fn reduce_scopes_with_nil_injection(&mut self, scopes: &[Scope]) -> Scope {
        let Some((first, rest)) = scopes.split_first() else {
            return Scope::new(self.interner).with_declined();
        };
        rest.iter().fold(first.clone(), |acc, scope| {
            acc.join_with_nil_injection(scope, self.interner)
        })
    }

    /// `eval_and_or` (statement_evaluator.rb:4386). This is the
    /// statement/value-position entry point; it does not need the operator's
    /// predicate edges, but it still threads nested operands through
    /// `eval_with_edges` exactly as the reference does.
    fn eval_and_or(
        &mut self,
        node: NodeId,
        _left: NodeId,
        _right: NodeId,
        _is_and: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let (ty, post, _, _) = self.and_or_with_edges(node, scope, false);
        (ty, post)
    }

    /// `eval_with_edges` (:4449). The ordinary path evaluates the operand and
    /// then asks S5's shadow narrowing analyser for its truthy/falsey edge
    /// scopes. What is not narrowing — the operand-edge construction for an
    /// `&&`/`||` whose right side writes or jumps — is evaluator behaviour and
    /// stays in `and_or_with_edges`.
    fn eval_with_edges(&mut self, node: NodeId, entry: &Scope) -> (TypeId, Scope, Scope, Scope) {
        if self.and_or_right_effects(node) {
            // This path bypasses `evaluate` in the reference, which records the
            // operator explicitly before dispatching (`:4455`).
            self.table.record(node, entry);
            self.defer(node, DeferredKind::AndOrRightEffects);
            return self.and_or_with_edges(node, entry, true);
        }
        let (ty, post) = self.evaluate(node, entry);
        let edges = self.predicate_edges(node, &post);
        (ty, post, edges.truthy, edges.falsey)
    }

    /// `and_or_right_effects?` (:4459) on the lowered tree. The port's
    /// operand-effect scan is conservative (it crosses barriers); a false
    /// positive only chooses the more precise operand-edge construction, while
    /// the join semantics stay the reference's.
    fn and_or_right_effects(&self, node: NodeId) -> bool {
        let Node::Logical { left, right, .. } = self.ast.get(node) else {
            return false;
        };
        self.has_operand_effect(*right) || self.and_or_right_effects(*left)
    }

    /// `and_or_with_edges` (:4392). With `edges` true the operator returns its
    /// truthy/falsey edge scopes as well as its ordinary post-scope. The ran
    /// edge starts from the right operand's own truthy (`&&`) or falsey (`||`)
    /// edge and applies the reference's ivar/global re-narrowing overlay.
    fn and_or_with_edges(
        &mut self,
        node: NodeId,
        scope: &Scope,
        edges: bool,
    ) -> (TypeId, Scope, Scope, Scope) {
        let Node::Logical {
            left,
            right,
            is_and,
            ..
        } = self.ast.get(node).clone()
        else {
            unreachable!("and_or_with_edges called for a non-logical node")
        };
        let (left_type, left_scope, truthy_left, falsey_left) = self.eval_with_edges(left, scope);
        let right_entry = if is_and {
            truthy_left.clone()
        } else {
            falsey_left.clone()
        };
        let (right_type, right_scope, truthy_right, falsey_right) = if edges {
            self.eval_with_edges(right, &right_entry)
        } else {
            let (ty, post) = self.evaluate(right, &right_entry);
            (ty, post.clone(), post.clone(), post)
        };
        let skipped_type = if is_and {
            self.typer.narrow_falsey(left_type, self.interner)
        } else {
            self.typer.narrow_truthy(left_type, self.interner)
        };

        if exits::branch_terminates(self.ast, right, right_type, self.interner) {
            let skipped_scope = if is_and { falsey_left } else { truthy_left };
            // Only the skipped edge flows on (`a or raise`). The reference
            // re-runs the whole operator's narrowing over that scope, because
            // a truthy/falsey fact about the operator can still refine ivars
            // and globals visible after it.
            if edges {
                let narrowed = self.predicate_edges(node, &skipped_scope);
                return (skipped_type, skipped_scope, narrowed.truthy, narrowed.falsey);
            }
            return (
                skipped_type,
                skipped_scope.clone(),
                skipped_scope.clone(),
                skipped_scope,
            );
        }

        // A dead RHS is still evaluated and its scope still joins; only its
        // value is omitted (`:4407-4410`).
        let mut result_type = skipped_type;
        if !self.right_operand_dead(node, left_type, is_and) {
            result_type = combinator_union(self.interner, result_type, right_type);
        }
        let joined_scope = left_scope.join_with_nil_injection(&right_scope, self.interner);
        let joined_scope = self.untyped_rejoin(&joined_scope, &left_scope, &[right]);
        if !edges {
            return (
                result_type,
                joined_scope.clone(),
                joined_scope.clone(),
                joined_scope,
            );
        }

        // `ran_edge` (:4428): the right operand's own edge is the base; the
        // whole operator's narrowing can still overlay ivar/global facts it
        // established without writing their slots.
        if is_and {
            let truthy = self.ran_edge_overlay(node, true, &truthy_right, &right_scope);
            (
                result_type,
                joined_scope,
                truthy,
                falsey_left.join_with_nil_injection(&falsey_right, self.interner),
            )
        } else {
            let falsey = self.ran_edge_overlay(node, false, &falsey_right, &right_scope);
            (
                result_type,
                joined_scope,
                truthy_left.join_with_nil_injection(&truthy_right, self.interner),
                falsey,
            )
        }
    }

    /// Floating pattern/unmodeled write locals inside `node`'s span.
    fn span_unmodeled_local_write_names(&self, node: NodeId) -> HashSet<String> {
        let span = self.ast.get(node).span();
        let mut out = HashSet::new();
        for (write_span, names) in &self.unmodeled_writes {
            if span.0 <= write_span.0 && write_span.1 <= span.1 {
                out.extend(names.iter().cloned());
            }
        }
        out
    }

    /// Evaluate a scope-barrier body whose locals are independent of the
    /// enclosing scope (def/class/module). `dead` is propagation metadata keyed
    /// by node id, not a control-flow state: keeping the body's dead arms is
    /// exactly what stops propagation from inventing scopes inside them.
    fn eval_fresh_body(&mut self, body: &[NodeId], param_names: &[String]) {
        if body.is_empty() {
            return;
        }
        // Parameters are in scope at the body's first statement. The precise
        // binding slice (defaults, destructuring, keyword/rest forwarding and
        // self) is S12, but an absent binding is NOT nil: treating it as one
        // makes branch nil-injection invent `T | nil` on every conditional
        // parameter rebind. Dynamic is the zero-FP seed.
        let mut seed = Scope::new(self.interner);
        for name in param_names {
            seed = seed.with_local(name, self.interner.untyped());
        }
        let _ = self.eval_statements(body, &seed);
    }

    /// `right_operand_dead?` (:4473) minus the optimistic-origin veto (a side
    /// table S11 owns). Only a genuine Constant left decides, not a Nominal.
    fn right_operand_dead(&mut self, node: NodeId, left_type: TypeId, is_and: bool) -> bool {
        let Type::Constant(scalar) = self.interner.get(left_type) else {
            return false;
        };
        let truthy = !matches!(scalar, Scalar::Nil | Scalar::Bool(false));
        self.defer(node, DeferredKind::OptimisticOriginVeto);
        if is_and { !truthy } else { truthy }
    }

    /// The default arm of `evaluate` (:455): type through the existing
    /// expression typer and leave the scope unchanged when the node is pure in
    /// the S4 subset. Anything whose evaluation order or scope effects are
    /// outside this slice declines instead of guessing them.
    fn eval_default(&mut self, node: NodeId, scope: &Scope) -> (TypeId, Scope) {
        if self.may_contain_call(node) {
            self.defer(node, DeferredKind::ForgetReboundSpecials);
        }
        if self.has_operand_effect(node) {
            self.defer(node, DeferredKind::OperandThreading);
        }
        match self.ast.get(node) {
            Node::Loop { .. }
            | Node::BeginRescue { .. }
            | Node::MultiWrite { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::UnmodeledWrite { .. }
            | Node::Statements {
                kind: StatementsKind::Recovered,
                ..
            } => self.defer(node, DeferredKind::ControlFlowEdges),
            Node::Lambda { .. } => self.defer(node, DeferredKind::ScopeBarriers),
            Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::Alias { .. } => self.defer(node, DeferredKind::NonLocalWrites),
            _ => {}
        }
        let mut ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
        // `eval_call` types a non-returning callee as Bot. The port's
        // expression typer keeps that dispatch in `exit_call_bot` rather than
        // in `type_of`; using it here is what lets a declined `raise` arm still
        // terminate, without inventing any scope effect for the call.
        if matches!(self.ast.get(node), Node::Call { .. })
            && self.typer.exit_call_bot(self.ast, node)
        {
            ty = self.interner.bottom();
        }
        // `IndexedNarrowing.invalidate_chain_after_call`: any direct call
        // against a stable local/ivar root forgets every chain narrowing for
        // that root. The read that this call itself made has already been
        // typed above, which is exactly the reference's ordering.
        let mut post_scope = scope.clone();
        if let Node::Call {
            receiver: Some(receiver),
            ..
        } = self.ast.get(node)
        {
            match self.ast.get(*receiver) {
                Node::LocalVariableRead { name, .. } => {
                    post_scope = post_scope
                        .without_method_chain_narrowings_for(ChainReceiverKind::Local, name);
                }
                Node::VariableRead { name, .. }
                    if name.starts_with('@') && !name.starts_with("@@") =>
                {
                    post_scope = post_scope
                        .without_method_chain_narrowings_for(ChainReceiverKind::Ivar, name);
                }
                _ => {}
            }
        }
        // Receiver mutation is a scope effect even though the rest of
        // `eval_call` remains deferred. Reusing the legacy type lattice's
        // widening is deliberate: it is the same type operation the reference
        // applies, not a second flow env. Index writes take the `[]=` mutator
        // path (`IndexWriteWidening`). The binding cannot become nil through
        // mutation, but this widening decides whether later element reads mint
        // a nil union at all.
        if let Node::Call {
            receiver: Some(receiver),
            method,
            ..
        } = self.ast.get(node)
        {
            if let Some(name) = root_local_name(self.ast, *receiver) {
                if let Some(binding) = post_scope.local(&name) {
                    if let Some(widened) =
                        self.typer
                            .widen_mutated_binding(binding, method, &[], self.interner)
                    {
                        post_scope = rebind_preserving_decline(&post_scope, &name, widened);
                    }
                }
            }
        }
        if let Node::IndexWrite {
            receiver: Some(receiver),
            ..
        } = self.ast.get(node)
        {
            if let Some(name) = root_local_name(self.ast, *receiver) {
                if let Some(binding) = post_scope.local(&name) {
                    if let Some(widened) =
                        self.typer
                            .widen_mutated_binding(binding, "[]=", &[], self.interner)
                    {
                        post_scope = rebind_preserving_decline(&post_scope, &name, widened);
                    }
                }
            }
        }
        // Index TARGETS store through `[]=` without being `IndexWrite` nodes:
        // `s[0], z = …`, `for s[0] in xs`, and `rescue => s[0]` all mutate the
        // receiver. The lowered target trees carry exactly those stores. Applying
        // the widening here is deliberately conservative for a conditional owner
        // (a loop or rescue may not run): an over-widened carrier only declines
        // later evidence, while a missed mutation would let a stale constant
        // mint a false non-nil answer.
        let index_target_writes = match self.ast.get(node) {
            Node::MultiWrite { targets, .. } => targets.index_writes(),
            Node::Loop { index_writes, .. } => index_writes.clone(),
            Node::BeginRescue { clauses, .. } => clauses
                .iter()
                .flat_map(|clause| clause.index_writes.iter().cloned())
                .collect(),
            _ => Vec::new(),
        };
        for (name, _, _) in index_target_writes {
            if let Some(binding) = post_scope.local(&name) {
                if let Some(widened) =
                    self.typer
                        .widen_mutated_binding(binding, "[]=", &[], self.interner)
                {
                    post_scope = rebind_preserving_decline(&post_scope, &name, widened);
                }
            }
        }
        let unmodeled = self.unmodeled_construct(node);
        if unmodeled {
            self.declined_interiors.insert(node);
            // Per-local poisoning is narrower than the whole-scope decline
            // bit. A write hidden in an operand/block/control carrier can
            // rebind exactly the locals it writes; an index/attribute write
            // can invalidate evidence derived through its receiver. Nothing
            // here poisons unrelated locals.
            let mut effects = local_write_names_in(self.ast, node);
            effects.extend(self.span_unmodeled_local_write_names(node));
            effects.extend(unstable_receiver_roots_in(
                self.ast,
                node,
                &post_scope,
                self.typer,
                self.interner,
            ));
            if let Node::Loop { index, .. } = self.ast.get(node) {
                effects.extend(index.iter().map(|(name, _)| name.clone()));
            }
            if !effects.is_empty() {
                // A write hidden in an operand/call carrier still binds its
                // target. The evaluator does not know the write's value or
                // ordering here, but erasing the binding is much worse than
                // dynamic evidence: nil-injection can otherwise manufacture a
                // precise nil on the edge where the write never happened
                // (`unless (last = xs.pop)[1] …; last = nil; end`).
                for name in &effects {
                    post_scope = rebind_preserving_decline(
                        &post_scope,
                        name,
                        self.interner.untyped(),
                    );
                }
                post_scope = post_scope.with_declined_locals(effects.iter());
                self.unmodeled_effects.insert(node, effects);
            }
        }
        if unmodeled {
            (ty, post_scope.with_declined())
        } else {
            (ty, post_scope)
        }
    }

    /// Constructs outside S4's handler subset. Calls are included because
    /// `eval_call` owns real scope effects (implicit invalidations, mutation
    /// widening and block entry); using the expression type is useful for the
    /// shadow report but is not a scope model.
    fn unmodeled_construct(&self, node: NodeId) -> bool {
        match self.ast.get(node) {
            Node::Call { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::MultiWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::Loop { .. }
            | Node::BeginRescue { .. }
            | Node::Lambda { .. }
            | Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::UnmodeledWrite { .. }
            | Node::Definition { .. }
            | Node::ClassDef { .. }
            | Node::ModuleDef { .. }
            | Node::Alias { .. }
            | Node::Other { jump: None, .. } => true,
            // `StatementsKind::Inert` is never evaluated in the reference
            // either (`defined?`, BEGIN/END, super/yield operands), so a
            // scope passthrough is exact. Recovered carriers are the ones
            // whose hidden writes S13 must own.
            Node::Statements { kind, .. } => {
                !matches!(kind, StatementsKind::Sequence | StatementsKind::Inert)
            }
            _ => self.has_operand_effect(node),
        }
    }

    /// Conservative lowered-AST analogue of the write/jump half of
    /// `OperandEffects.any?`. A write or jump anywhere under an operand means
    /// the reference's `thread_operand` owns ordering; barriers are still
    /// conservatively crossed here because S4 declines either way.
    fn has_operand_effect(&self, node: NodeId) -> bool {
        match self.ast.get(node) {
            Node::LocalVariableWrite { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::MultiWrite { .. }
            | Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::UnmodeledWrite { .. }
            | Node::Return { .. }
            | Node::Other { jump: Some(_), .. }
            | Node::Statements {
                kind: StatementsKind::Jump(_),
                ..
            } => true,
            _ => children_of(self.ast.get(node))
                .into_iter()
                .any(|child| self.has_operand_effect(child)),
        }
    }

    fn may_contain_call(&self, node: NodeId) -> bool {
        matches!(self.ast.get(node), Node::Call { .. })
            || children_of(self.ast.get(node))
                .into_iter()
                .any(|child| self.may_contain_call(child))
    }

    /// ScopeIndexer.propagate's S4 subset: expression-interior nodes inherit
    /// the nearest recorded entry scope. Recorded nodes keep the evaluator's
    /// more precise edge scope. This is intentionally not a parallel evaluator:
    /// it never recomputes flow, it only fills the table.
    fn propagate(&mut self, node: NodeId, inherited: &Scope) {
        if self.dead.contains(&node) {
            return;
        }
        let current = self
            .table
            .get(node)
            .cloned()
            .unwrap_or_else(|| inherited.clone());
        self.table.propagate(node, &current);
        // The entry scope of the declined node itself is still exact: it is
        // what evaluation saw before the node ran. Its interior is different —
        // an operand write may already have rebound a local a later operand
        // reads, and S13 owns that ordering. Do not leave a confidently
        // pre-write scope on those reads (review counterexample:
        // `x = 1; arr = [(x = "s"), x]`).
        let interior = if self.declined_interiors.contains(&node) {
            let mut interior = current.with_declined();
            if let Some(effects) = self.unmodeled_effects.get(&node) {
                // Interior reads cannot use the node's pre-write bindings as
                // though they were post-write evidence. The exact ordering is
                // part of the deferred construct, so poison every owned write
                // throughout the interior rather than only at its exit.
                interior = interior.with_declined_locals(effects.iter());
            }
            interior
        } else {
            current.clone()
        };
        for child in propagation_children_of(self.ast.get(node)) {
            self.propagate(child, &interior);
        }
    }
}

/// Every local read/write name syntactically inside `node`, ignoring scope
/// barriers. This is not a flow analysis; it is the relevance envelope for an
/// unsupported narrowing. Over-inclusion only declines a reader.
fn local_names_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    let mut out = local_read_names_in(ast, node);
    out.extend(local_write_names_in(ast, node));
    out
}

fn local_read_names_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
        match ast.get(node) {
            // Def/class/module bodies do not close over outer locals. Their
            // reads cannot be narrowed by the outer predicate either.
            Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
            Node::Definition {
                singleton_operand, ..
            } => {
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, out);
                }
            }
            Node::LocalVariableRead { name, .. } => {
                out.insert(name.clone());
            }
            shaped => {
                for child in children_of(shaped) {
                    visit(ast, child, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, &mut out);
    out
}

/// Bare-local writes that can affect the scope evaluating `node`. Unlike the
/// deliberately scope-blind operand census, this relevance scan respects Ruby's
/// independent def/class/module local scopes and Prism's `block_locals`: a
/// write to a block-local `|h|` is not a rebind of an outer `h`. Writes in a
/// lambda or captured block still count — the evaluator cannot know when that
/// closure runs, so poisoning them is the safe decline.
fn local_write_names_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    fn visit(
        ast: &LoweredAst,
        node: NodeId,
        shadowed: &HashSet<String>,
        out: &mut HashSet<String>,
    ) {
        match ast.get(node) {
            Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
            Node::Definition {
                singleton_operand, ..
            } => {
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, shadowed, out);
                }
            }
            Node::LocalVariableWrite { name, value, .. }
            | Node::LocalVariableOpWrite { name, value, .. } => {
                if !shadowed.contains(name) {
                    out.insert(name.clone());
                }
                visit(ast, *value, shadowed, out);
            }
            Node::UnmodeledWrite { names, .. } => {
                out.extend(
                    names
                        .iter()
                        .filter(|name| {
                            !shadowed.contains(*name)
                                && !name.starts_with('@')
                                && !name.starts_with('$')
                        })
                        .cloned(),
                );
            }
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                out.extend(
                    bound
                        .into_iter()
                        .map(|(name, _)| name)
                        .filter(|name| !shadowed.contains(name)),
                );
                visit(ast, *value, shadowed, out);
                for &target_expr in target_exprs {
                    visit(ast, target_expr, shadowed, out);
                }
            }
            Node::Loop {
                index,
                predicate,
                body,
                ..
            } => {
                out.extend(
                    index
                        .iter()
                        .map(|(name, _)| name.clone())
                        .filter(|name| !shadowed.contains(name)),
                );
                if let Some(predicate) = predicate {
                    visit(ast, *predicate, shadowed, out);
                }
                for &child in body {
                    visit(ast, child, shadowed, out);
                }
            }
            Node::BeginRescue {
                body, clauses, ..
            } => {
                for &child in body {
                    visit(ast, child, shadowed, out);
                }
                for clause in clauses {
                    if let Some(name) = &clause.bound_name {
                        if !shadowed.contains(name) {
                            out.insert(name.clone());
                        }
                    }
                    for &child in clause.exceptions.iter().chain(&clause.body) {
                        visit(ast, child, shadowed, out);
                    }
                }
            }
            Node::Call {
                receiver,
                args,
                block_body,
                block_locals,
                ..
            } => {
                if let Some(receiver) = receiver {
                    visit(ast, *receiver, shadowed, out);
                }
                for &arg in args {
                    visit(ast, arg, shadowed, out);
                }
                if !block_body.is_empty() {
                    let mut inner = shadowed.clone();
                    inner.extend(block_locals.iter().cloned());
                    for &child in block_body {
                        visit(ast, child, &inner, out);
                    }
                }
            }
            Node::Lambda { body, locals, .. } => {
                let mut inner = shadowed.clone();
                inner.extend(locals.iter().cloned());
                for &child in body {
                    visit(ast, child, &inner, out);
                }
            }
            shaped => {
                for child in children_of(shaped) {
                    visit(ast, child, shadowed, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, &HashSet::new(), &mut out);
    out
}

/// The stable bare-local root of a receiver expression, where lowering makes
/// one visible. Parentheses are already erased for ordinary expressions; the
/// transparent one-statement carriers are the only wrapper worth looking
/// through here.
fn root_local_name(ast: &LoweredAst, node: NodeId) -> Option<String> {
    match ast.get(node) {
        Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
            Some(name.clone())
        }
        Node::BeginRescue { body, clauses, .. } if clauses.is_empty() && body.len() == 1 => {
            root_local_name(ast, body[0])
        }
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } if body.len() == 1 => root_local_name(ast, body[0]),
        _ => None,
    }
}

fn collect_unmodeled_writes(ast: &LoweredAst) -> Vec<(Span, Vec<String>)> {
    ast.iter()
        .filter_map(|(_, shaped)| match shaped {
            Node::UnmodeledWrite { span, names, .. } if !names.is_empty() => {
                Some((*span, names.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Whether a Hash/Array receiver can carry the verbatim indexed slot a
/// compound `||=` records. String is deliberately false (`[]=` splices; the
/// reference records nothing), unknown carriers are true on the zero-FP side.
fn indexed_slot_receiver_can_narrow(
    typer: &Typer<'_>,
    interner: &Interner,
    ty: TypeId,
) -> bool {
    match interner.get(ty) {
        Type::Tuple(_) | Type::HashShape(_, _) => true,
        Type::Nominal { class, .. } => matches!(
            typer.index.class_name_for_id(*class),
            Some("Array" | "Hash")
        ),
        Type::Union(members) => members
            .iter()
            .any(|&member| indexed_slot_receiver_can_narrow(typer, interner, member)),
        Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => false,
        Type::Constant(_) => false,
        _ => true,
    }
}

/// Receiver roots whose element/attribute evidence an unmodelled compound
/// write can refine. Only `||=` records the narrowing in the reference
/// (`eval_index_or_write` / attribute compound writes); plain `[]=` widens
/// and is already modelled through `widen_mutated_binding`.
fn unstable_receiver_roots_in(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &Interner,
) -> HashSet<String> {
    fn visit(
        ast: &LoweredAst,
        node: NodeId,
        scope: &Scope,
        typer: &Typer<'_>,
        interner: &Interner,
        out: &mut HashSet<String>,
    ) {
        match ast.get(node) {
            Node::IndexWrite {
                receiver: Some(receiver),
                compound: Compound::Or,
                ..
            } => {
                if let Some(name) = root_local_name(ast, *receiver) {
                    let can_narrow = scope
                        .local(&name)
                        .is_none_or(|ty| indexed_slot_receiver_can_narrow(typer, interner, ty));
                    if can_narrow {
                        out.insert(name);
                    }
                }
            }
            Node::AttrWrite {
                receiver: Some(receiver),
                compound: Compound::Or,
                ..
            } => {
                if let Some(name) = root_local_name(ast, *receiver) {
                    out.insert(name);
                }
            }
            // Def/class/module bodies cannot write outer locals, but their
            // compound writes can still be irrelevantly expensive to scan;
            // skipping them is exact for this outer-effect census. Lambdas
            // and blocks are deliberately traversed because they capture.
            Node::ClassDef { .. } | Node::ModuleDef { .. } | Node::Definition { .. } => return,
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, scope, typer, interner, out);
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, scope, typer, interner, &mut out);
    out
}

fn rebind_preserving_decline(scope: &Scope, name: &str, ty: TypeId) -> Scope {
    let poisoned = scope.local_declined(name);
    let rebound = scope.with_local(name, ty);
    if poisoned {
        rebound.with_declined_local(name)
    } else {
        rebound
    }
}

/// Children the ScopeIndexer-style propagation may fill. Closure barriers and
/// jump operands are excluded: lambda bodies are evaluated under a different
/// scope by later slices, and an unevaluated jump argument must stay
/// "unrecorded" rather than borrowing the jump's entry scope.
fn propagation_children_of(node: &Node) -> Vec<NodeId> {
    match node {
        Node::Lambda { .. }
        | Node::Return { .. }
        | Node::Statements {
            kind: StatementsKind::Inert | StatementsKind::Jump(_),
            ..
        } => Vec::new(),
        Node::Call { receiver, args, .. } => receiver.iter().chain(args.iter()).copied().collect(),
        shaped => children_of(shaped),
    }
}

/// Structural children of a lowered node, for table propagation and the
/// conservative operand scan. Evaluation order is preserved where the lowered
/// representation exposes it, but this helper is not itself a flow walker.
pub(crate) fn children_of(node: &Node) -> Vec<NodeId> {
    match node {
        Node::Program { body, .. } | Node::Statements { body, .. } => body.clone(),
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => vec![*value],
        Node::MultiWrite {
            value,
            target_exprs,
            ..
        } => std::iter::once(*value)
            .chain(target_exprs.iter().copied())
            .collect(),
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => receiver
            .iter()
            .copied()
            .chain(indices.iter().copied())
            .chain(std::iter::once(*value))
            .collect(),
        Node::AttrWrite {
            receiver, value, ..
        } => receiver
            .iter()
            .copied()
            .chain(std::iter::once(*value))
            .collect(),
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            parts.clone()
        }
        Node::Call {
            receiver,
            args,
            block_body,
            ..
        } => receiver
            .iter()
            .copied()
            .chain(args.iter().copied())
            .chain(block_body.iter().copied())
            .collect(),
        Node::Definition {
            singleton_operand,
            body,
            ..
        } => singleton_operand
            .iter()
            .copied()
            .chain(body.iter().copied())
            .collect(),
        Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => body.clone(),
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => std::iter::once(*predicate)
            .chain(then_body.iter().copied())
            .chain(else_body.iter().copied())
            .collect(),
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => predicate
            .iter()
            .copied()
            .chain(branches.iter().copied())
            .chain(else_body.iter().copied())
            .collect(),
        Node::When {
            conditions, body, ..
        } => conditions.iter().chain(body.iter()).copied().collect(),
        Node::Loop {
            predicate, body, ..
        } => predicate.iter().chain(body.iter()).copied().collect(),
        Node::BeginRescue { body, .. } | Node::Lambda { body, .. } => body.clone(),
        Node::Logical { left, right, .. } => vec![*left, *right],
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => elements.clone(),
        Node::Range { left, right, .. } => left.iter().chain(right.iter()).copied().collect(),
        Node::Return { values, .. } => values.clone(),
        Node::Alias {
            new_name, old_name, ..
        } => vec![*new_name, *old_name],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceIndex, lexical_scopes};
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    fn evaluate_source(src: &str) -> (Interner, LoweredAst, Evaluation) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let evaluation = evaluate_program(&ast, &typer, &mut interner);
        (interner, ast, evaluation)
    }

    fn evaluate_source_with_seed(
        src: &str,
        seed: impl FnOnce(&mut Interner) -> Scope,
    ) -> (Interner, LoweredAst, Evaluation) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let seed = seed(&mut interner);
        let mut evaluator = Evaluator {
            ast: &ast,
            typer: &typer,
            interner: &mut interner,
            table: ScopeTable::default(),
            deferred: Vec::new(),
            dead: HashSet::new(),
            declined_interiors: HashSet::new(),
            unmodeled_writes: collect_unmodeled_writes(&ast),
            unmodeled_effects: HashMap::new(),
        };
        let (ty, exit) = evaluator.evaluate(ast.root(), &seed);
        evaluator.propagate(ast.root(), &seed);
        let Evaluator {
            table, deferred, ..
        } = evaluator;
        (
            interner,
            ast,
            Evaluation {
                ty,
                exit,
                table,
                deferred,
            },
        )
    }

    fn type_leaves(interner: &Interner, ty: TypeId) -> Vec<Type> {
        match interner.get(ty) {
            Type::Union(members) => members
                .iter()
                .flat_map(|&member| type_leaves(interner, member))
                .collect(),
            shaped => vec![shaped.clone()],
        }
    }

    fn has_constant_int(interner: &Interner, ty: TypeId, want: i64) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Int(got)) if *got == want))
    }

    fn has_constant_str(interner: &Interner, ty: TypeId, want: &str) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Str(got)) if got == want))
    }

    fn has_nil(interner: &Interner, ty: TypeId) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Nil)))
    }

    fn local_type(evaluation: &Evaluation, name: &str) -> Option<TypeId> {
        evaluation.exit.local(name)
    }

    fn read_nodes(ast: &LoweredAst, name: &str) -> Vec<NodeId> {
        ast.iter()
            .filter_map(|(id, node)| match node {
                Node::LocalVariableRead { name: read, .. } if read == name => Some(id),
                _ => None,
            })
            .collect()
    }

    fn variable_read_nodes(ast: &LoweredAst, name: &str) -> Vec<NodeId> {
        ast.iter()
            .filter_map(|(id, node)| match node {
                Node::VariableRead { name: read, .. } if read == name => Some(id),
                _ => None,
            })
            .collect()
    }

    fn table_local_at_read(
        interner: &Interner,
        ast: &LoweredAst,
        evaluation: &Evaluation,
        name: &str,
        ordinal: usize,
    ) -> Option<TypeId> {
        let reads = read_nodes(ast, name);
        let read = *reads
            .get(ordinal)
            .unwrap_or_else(|| panic!("missing read #{ordinal} of {name}; ast={ast:#?}"));
        let scope = evaluation
            .table
            .get(read)
            .unwrap_or_else(|| panic!("read {read:?} of {name} is unrecorded"));
        let ty = scope.local(name);
        let _ = interner;
        ty
    }

    /// `eval_statements` + `eval_local_write`: a rebind replaces the local's
    /// binding, and the RHS of a chained write is evaluated from the entry scope.
    #[test]
    fn straight_line_writes_thread_and_rebind() {
        let (interner, _ast, evaluation) = evaluate_source("x = 1\nx = \"a\"\n");
        let x = local_type(&evaluation, "x").expect("x is bound");
        assert!(
            has_constant_str(&interner, x, "a"),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(!has_constant_int(&interner, x, 1));

        let (interner, _ast, evaluation) = evaluate_source("a = b = 1\n");
        for name in ["a", "b"] {
            let ty = local_type(&evaluation, name).expect(name);
            assert!(
                has_constant_int(&interner, ty, 1),
                "{name} -> {:?}",
                interner.get(ty)
            );
        }
    }

    /// `if_join` + `join_with_nil_injection`: a local written on only one arm
    /// of an undecided if joins as `T | nil`; writes on both arms do not inject nil.
    #[test]
    fn undecided_if_join_nil_injects_half_bound_locals() {
        let (interner, _ast, evaluation) = evaluate_source("if flag\n  y = 1\nend\ny\n");
        let y = local_type(&evaluation, "y").expect("y survives the join");
        assert!(
            has_constant_int(&interner, y, 1),
            "y -> {:?}",
            interner.get(y)
        );
        assert!(has_nil(&interner, y), "y -> {:?}", interner.get(y));

        let (interner, _ast, evaluation) =
            evaluate_source("if flag\n  x = 1\nelse\n  x = \"a\"\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x survives the join");
        assert!(has_constant_int(&interner, x, 1));
        assert!(has_constant_str(&interner, x, "a"));
        assert!(!has_nil(&interner, x), "x -> {:?}", interner.get(x));
    }

    /// `live_branch_for_if`: `if true` elides the dead arm completely; `if false`
    /// never evaluates or records its then arm.
    #[test]
    fn decidable_if_evaluates_only_the_live_arm() {
        let (interner, _ast, evaluation) = evaluate_source("if true\n  y = 1\nend\ny\n");
        let y = local_type(&evaluation, "y").expect("y is bound");
        assert!(has_constant_int(&interner, y, 1));
        assert!(!has_nil(&interner, y), "y -> {:?}", interner.get(y));

        let (interner, ast, evaluation) = evaluate_source("if false\n  y = 1\nend\ny\n");
        assert_eq!(local_type(&evaluation, "y"), None);
        let write = ast.iter().find_map(|(id, node)| match node {
            Node::LocalVariableWrite { name, .. } if name == "y" => Some(id),
            _ => None,
        });
        if let Some(write) = write {
            assert!(
                evaluation.table.get(write).is_none(),
                "dead write unexpectedly recorded"
            );
        }
        let _ = ast;
        let _ = interner;
    }

    /// The node/statement-list halves of `branch_terminates?`: a Bot-typed
    /// else arm is dropped, so the then arm's scope survives without nil.
    #[test]
    fn terminating_else_keeps_the_then_scope() {
        let (interner, _ast, evaluation) =
            evaluate_source("if flag\n  x = 1\nelse\n  raise\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x survives");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(!has_nil(&interner, x), "x -> {:?}", interner.get(x));
    }

    /// The operand-edge half of `eval_with_edges`: a write in the RHS of `&&`
    /// is non-nil on the operator's truthy edge but nil-injected after the join.
    #[test]
    fn and_or_right_effects_feed_the_if_edges() {
        let (interner, ast, evaluation) = evaluate_source("if flag && (n = 1)\n  n\nend\nn\n");
        let in_then = table_local_at_read(&interner, &ast, &evaluation, "n", 0).expect("n in then");
        assert!(
            has_constant_int(&interner, in_then, 1),
            "then n -> {:?}",
            interner.get(in_then)
        );
        assert!(
            !has_nil(&interner, in_then),
            "then n -> {:?}",
            interner.get(in_then)
        );

        let after = table_local_at_read(&interner, &ast, &evaluation, "n", 1).expect("n after");
        assert!(has_constant_int(&interner, after, 1));
        assert!(
            has_nil(&interner, after),
            "after n -> {:?}",
            interner.get(after)
        );
    }

    /// A provably live `&&` predicate enters the branch on the operand edge,
    /// not on the nil-injected post-operator join (`live_branch_scopes`,
    /// statement_evaluator.rb:2398).
    #[test]
    fn live_and_predicate_uses_the_operand_edge_not_the_join() {
        let (interner, ast, evaluation) = evaluate_source("if true && (n = 1)\n  n\nend\nn\n");
        let in_then = table_local_at_read(&interner, &ast, &evaluation, "n", 0).expect("n in then");
        assert!(has_constant_int(&interner, in_then, 1));
        assert!(
            !has_nil(&interner, in_then),
            "then n -> {:?}",
            interner.get(in_then)
        );
        let after = table_local_at_read(&interner, &ast, &evaluation, "n", 1).expect("n after");
        assert!(has_constant_int(&interner, after, 1));
        assert!(
            !has_nil(&interner, after),
            "after n -> {:?}",
            interner.get(after)
        );
    }

    /// `false && (y = 1)` never supplies the operator's value, but the dead
    /// RHS is still evaluated for scope and nil-injected into the join.
    #[test]
    fn dead_and_or_rhs_still_joins_scope() {
        let (interner, _ast, evaluation) = evaluate_source("false && (y = 1)\ny\n");
        let y = local_type(&evaluation, "y").expect("y is analysed in the dead RHS");
        assert!(
            has_constant_int(&interner, y, 1),
            "y -> {:?}",
            interner.get(y)
        );
        assert!(has_nil(&interner, y), "y -> {:?}", interner.get(y));
    }

    /// An `elsif` is the nested subsequent If node; its branch writes join
    /// through the same mechanics as a direct else.
    #[test]
    fn elsif_chain_joins_every_live_arm() {
        let (interner, _ast, evaluation) = evaluate_source(
            "if flag\n  x = 1\nelsif other\n  x = \"s\"\nelse\n  x = nil\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x survives the elsif chain");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(
            has_constant_str(&interner, x, "s"),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(has_nil(&interner, x), "x -> {:?}", interner.get(x));
    }

    /// `unless` swaps the truthy/falsey arm entries but uses the same join.
    #[test]
    fn unless_nil_injects_body_only_writes() {
        let (interner, _ast, evaluation) = evaluate_source("unless flag\n  u = 1\nend\nu\n");
        let u = local_type(&evaluation, "u").expect("u survives the join");
        assert!(
            has_constant_int(&interner, u, 1),
            "u -> {:?}",
            interner.get(u)
        );
        assert!(has_nil(&interner, u), "u -> {:?}", interner.get(u));
    }

    /// `subject_when_scopes`: a write inside a code-running `when` test is
    /// visible in that clause's body. Code-free tests are not evaluated.
    #[test]
    fn case_when_tests_that_run_code_bind_before_the_body() {
        let (interner, ast, evaluation) = evaluate_source("case value\nwhen (n = 1)\n  n\nend\n");
        let in_body = table_local_at_read(&interner, &ast, &evaluation, "n", 0).expect("n in body");
        assert!(
            has_constant_int(&interner, in_body, 1),
            "body n -> {:?}",
            interner.get(in_body)
        );
    }

    /// `case`/`when` branch post-scopes join with nil injection; because all
    /// three arms here bind `x`, the only nil is the else's own `nil` value.
    #[test]
    fn case_joins_branch_post_scopes() {
        let (interner, _ast, evaluation) = evaluate_source(
            "case value\nwhen 1\n  x = \"one\"\nwhen 2\n  x = 2\nelse\n  x = nil\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x survives the case join");
        assert!(
            has_constant_str(&interner, x, "one"),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(
            has_constant_int(&interner, x, 2),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(has_nil(&interner, x), "x -> {:?}", interner.get(x));
    }

    /// `eval_def` leaves the enclosing scope unchanged. S4 does not enter the
    /// body, but the passthrough is exact and must not set the decline bit.
    #[test]
    fn def_body_is_a_scope_barrier_but_not_a_decline() {
        let (interner, ast, evaluation) = evaluate_source("x = 1\ndef foo\n  x = 2\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x remains bound");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(!evaluation.exit.declined(), "def passthrough declined");
        let inner_write = ast.iter().find_map(|(id, node)| match node {
            Node::LocalVariableWrite { name, .. } if name == "x" => Some(id),
            _ => None,
        });
        // The first write is the outer one. The body's write IS evaluated,
        // but under a fresh independent local scope: at its entry no outer `x`
        // is visible. Ruby def bodies do not close over locals.
        let writes: Vec<NodeId> = ast
            .iter()
            .filter_map(|(id, node)| match node {
                Node::LocalVariableWrite { name, .. } if name == "x" => Some(id),
                _ => None,
            })
            .collect();
        assert!(writes.len() >= 2, "expected inner and outer writes");
        assert!(inner_write.is_some());
        let inner_scope = evaluation
            .table
            .get(writes[1])
            .expect("the independent def body is evaluated");
        assert!(inner_scope.local("x").is_none());
    }

    /// ADR-0038: loops are outside S4 and poison dependent evidence instead of
    /// guessing loop edges.
    #[test]
    fn unsupported_loop_sets_the_decline_bit() {
        let (_interner, _ast, evaluation) = evaluate_source("x = 1\nwhile flag\n  x = 2\nend\nx\n");
        assert!(evaluation.exit.declined());
        assert!(
            evaluation
                .deferred
                .iter()
                .any(|step| step.kind == DeferredKind::ControlFlowEdges)
                || evaluation
                    .deferred
                    .iter()
                    .any(|step| step.kind == DeferredKind::ForgetImplicitCallGuards)
        );
    }

    /// ScopeIndexer-style propagation fills an unevaluated expression interior
    /// from the nearest recorded ancestor. The read inside the array literal
    /// therefore sees the straight-line binding.
    #[test]
    fn propagation_fills_expression_interior_reads() {
        let (interner, ast, evaluation) = evaluate_source("x = 1\n[x]\n");
        let read = read_nodes(&ast, "x")[0];
        let scope = evaluation
            .table
            .get(read)
            .expect("interior read propagated");
        let x = scope.local("x").expect("x visible at the read");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
    }

    /// Reads inside an operand whose writes S13 has not threaded are marked
    /// declined. The entry scope may still hold the pre-write binding; the
    /// decline bit is what keeps that shadow row from masquerading as exact.
    #[test]
    fn operand_write_interiors_propagate_the_decline_bit() {
        let (interner, ast, evaluation) = evaluate_source("x = 1\narr = [(x = \"s\"), x]\n");
        let read = *read_nodes(&ast, "x")
            .last()
            .expect("the second operand reads x");
        let scope = evaluation.table.get(read).expect("operand read propagated");
        assert!(scope.declined(), "operand interior was not declined");
        let x = scope.local("x").expect("x visible at the operand read");
        assert!(
            has_constant_int(&interner, x, 1),
            "the shadow row exposes the pre-write binding only under the decline bit: {:?}",
            interner.get(x)
        );

        let (_interner, ast, evaluation) = evaluate_source("x = 1\nfoo((x = 2), x)\n");
        let read = *read_nodes(&ast, "x")
            .last()
            .expect("the second call operand reads x");
        let scope = evaluation
            .table
            .get(read)
            .expect("call operand read propagated");
        assert!(scope.declined(), "call operand interior was not declined");
    }

    /// S5's slot machinery is not limited to locals: a seeded ivar truthiness
    /// edge drops nil inside the arm and the narrowing side table is what a
    /// read in that arm sees.
    #[test]
    fn narrowing_refines_a_seeded_ivar_truthiness_edge() {
        let (interner, ast, evaluation) = evaluate_source_with_seed(
            "if @x\n  kept = @x\nend\n",
            |interner| {
                let nil = interner.nil();
                let string = interner.intern(Type::Constant(Scalar::Str("s".to_string())));
                let union = combinator_union(interner, string, nil);
                Scope::new(interner).with_ivar("@x", union)
            },
        );
        let read = *variable_read_nodes(&ast, "@x")
            .last()
            .expect("body reads @x");
        let scope = evaluation.table.get(read).expect("ivar read propagated");
        let ty = scope.ivar("@x").expect("@x visible in the truthy arm");
        assert!(
            has_constant_str(&interner, ty, "s"),
            "@x -> {:?}",
            interner.get(ty)
        );
        assert!(!has_nil(&interner, ty), "@x -> {:?}", interner.get(ty));
    }

    /// The same class-predicate edge applies to a seeded global. The initial
    /// type is dynamic, so reaching a nominal type at all is evidence that the
    /// guarded slot edge — not the legacy flat env — produced the row.
    #[test]
    fn narrowing_refines_a_seeded_global_class_edge() {
        let (interner, ast, evaluation) = evaluate_source_with_seed(
            "if $payload.is_a?(String)\n  kept = $payload\nend\n",
            |interner| {
                let dynamic = interner.untyped();
                Scope::new(interner).with_global("$payload", dynamic)
            },
        );
        let read = *variable_read_nodes(&ast, "$payload")
            .last()
            .expect("body reads $payload");
        let scope = evaluation.table.get(read).expect("global read propagated");
        let ty = scope
            .global("$payload")
            .expect("$payload visible in the positive arm");
        assert!(
            matches!(interner.get(ty), Type::Nominal { .. }),
            "$payload -> {:?}",
            interner.get(ty)
        );
    }
}
