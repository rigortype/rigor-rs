//! The ADR-0047 threaded-scope evaluator core, in shadow.
//!
//! S4 ports the reference `StatementEvaluator`'s straight-line statement
//! threading and branch joins only. No production consumer reads this module;
//! the per-node table exists so the shadow-diff harness can compare the new
//! path with the legacy envs and the pinned oracle.
//!
//! The boundary is deliberate: narrowing (S5), loops (S7), exceptions (S9),
//! blocks/defs (S12) and multi-assign/op-write/operand threading (S13) are not
//! ad-hoc approximated here. A node outside the straight-line/branch core is
//! still typed best-effort for the shadow report through the existing
//! expression typer, but its output scope carries the ADR-0038 decline bit.

use std::collections::{HashMap, HashSet};

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Interner, Scalar, Type, TypeId};

use crate::{
    Typer, exits,
    scope::{Scope, combinator_union},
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
    /// Def/class/module/lambda bodies and block entry: a scope barrier S12 owns.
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
}

impl<'a, 'i> Evaluator<'a, 'i> {
    fn defer(&mut self, node: NodeId, kind: DeferredKind) {
        self.deferred.push(DeferredStep { node, kind });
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
                (rhs, post_rhs.with_local(&name, rhs))
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => self.eval_if(node, predicate, &then_body, &else_body, is_unless, scope),
            Node::Case {
                predicate,
                branches,
                else_body,
                ..
            } => self.eval_case(node, predicate, &branches, &else_body, scope),
            Node::Logical {
                left,
                right,
                is_and,
                ..
            } => self.eval_and_or(node, left, right, is_and, scope),
            // `eval_def` / `eval_class_or_module` (:4646/:4597) leave the
            // enclosing scope unchanged. S12 owns body entry, so the body is
            // neither evaluated nor recorded here; the passthrough itself is
            // exact and therefore not a decline.
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                self.defer(node, DeferredKind::ScopeBarriers);
                let env = scope.type_env();
                let ty = self.typer.type_of(self.ast, node, &env, self.interner);
                (ty, scope.clone())
            }
            // A constant write does not thread local writes inside its value
            // in the reference (`eval_constant_write`, :1582). Its remaining
            // constant-guard/meta-class effects are non-local machinery, so
            // the scope passthrough stays exact while those steps are logged.
            Node::ConstantWrite { .. } => {
                self.defer(node, DeferredKind::NonLocalWrites);
                let env = scope.type_env();
                let ty = self.typer.type_of(self.ast, node, &env, self.interner);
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
    /// branch-join mechanics are ported; edge narrowing is an explicitly
    /// deferred S5 input, so truthy and falsey entries are the post-predicate
    /// scope in this slice.
    fn eval_if(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        then_body: &[NodeId],
        else_body: &[NodeId],
        is_unless: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let (pred_type, _post_pred, truthy_scope, falsey_scope) =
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

        self.defer(node, DeferredKind::UntypedRejoin);
        (
            result_type,
            then_scope.join_with_nil_injection(&else_scope, self.interner),
        )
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
    /// matching and narrowing are S5; their scope edges are identities here.
    /// What this slice does port is the part that moves locals: code-running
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
        self.defer(node, DeferredKind::NarrowingEdges);
        let mut falsey_scope = post_pred.clone();
        let mut results: Vec<(TypeId, Scope)> = Vec::new();
        let mut saw_pattern = false;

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
                    if !conditions.is_empty() {
                        self.defer(branch, DeferredKind::NarrowingEdges);
                    }

                    let body_entry = if predicate.is_some() {
                        if conditions
                            .iter()
                            .any(|&condition| self.when_test_runs_code(condition))
                        {
                            // `subject_when_scopes` (:2562): each test that runs
                            // code is evaluated in order, the body joins their
                            // exits, and the next clause starts from the last exit.
                            let mut after = falsey_scope.clone();
                            let mut test_exits = Vec::new();
                            for &condition in &conditions {
                                let (_, post_test) = self.evaluate(condition, &after);
                                after = post_test;
                                test_exits.push(after.clone());
                            }
                            let body_entry = self.reduce_scopes_with_nil_injection(&test_exits);
                            falsey_scope = after;
                            body_entry
                        } else {
                            // Code-free tests are not evaluated at all
                            // (`subject_when_scopes`, :2564-2566).
                            falsey_scope.clone()
                        }
                    } else {
                        // `subjectless_when_scopes` (:2696): the next clause is
                        // the running falsey edge; the body joins truthy edges.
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
        self.defer(node, DeferredKind::UntypedRejoin);
        let mut joined = self.reduce_scopes_with_nil_injection(&live);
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

    /// `eval_with_edges` (:4449). S5 owns `Narrowing.predicate_scopes`; in S4
    /// those edges are the post-scope identity. What is not narrowing — the
    /// operand-edge construction for an `&&`/`||` whose right side writes or
    /// jumps — is local-affecting evaluator behaviour and is ported here.
    fn eval_with_edges(&mut self, node: NodeId, entry: &Scope) -> (TypeId, Scope, Scope, Scope) {
        if self.and_or_right_effects(node) {
            // This path bypasses `evaluate` in the reference, which records the
            // operator explicitly before dispatching (`:4455`).
            self.table.record(node, entry);
            self.defer(node, DeferredKind::AndOrRightEffects);
            return self.and_or_with_edges(node, entry, true);
        }
        let (ty, post) = self.evaluate(node, entry);
        self.defer(node, DeferredKind::NarrowingEdges);
        (ty, post.clone(), post.clone(), post)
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
    /// truthy/falsey edge scopes as well as its ordinary post-scope. In S4 the
    /// narrowing overlay inside `ran_edge` is an identity, so the ran edge is
    /// simply the right operand's own truthy (`&&`) or falsey (`||`) edge.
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
        self.defer(node, DeferredKind::UntypedRejoin);
        let joined_scope = left_scope.join_with_nil_injection(&right_scope, self.interner);
        if !edges {
            return (
                result_type,
                joined_scope.clone(),
                joined_scope.clone(),
                joined_scope,
            );
        }

        // `ran_edge` (:4428): the narrowing overlay can only touch ivars and
        // globals. Those tables are empty in the S4 shadow seed and narrowing
        // itself is deferred, so the exact S4 ran edge is the right operand's
        // own edge. The defer record prevents this simplification going silent.
        self.defer(node, DeferredKind::NarrowingEdges);
        if is_and {
            (
                result_type,
                joined_scope,
                truthy_right,
                falsey_left.join_with_nil_injection(&falsey_right, self.interner),
            )
        } else {
            (
                result_type,
                joined_scope,
                truthy_left.join_with_nil_injection(&truthy_right, self.interner),
                falsey_right,
            )
        }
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
        let env = scope.type_env();
        let mut ty = self.typer.type_of(self.ast, node, &env, self.interner);
        // `eval_call` types a non-returning callee as Bot. The port's
        // expression typer keeps that dispatch in `exit_call_bot` rather than
        // in `type_of`; using it here is what lets a declined `raise` arm still
        // terminate, without inventing any scope effect for the call.
        if matches!(self.ast.get(node), Node::Call { .. })
            && self.typer.exit_call_bot(self.ast, node)
        {
            ty = self.interner.bottom();
        }
        let unmodeled = self.unmodeled_construct(node);
        if unmodeled {
            self.declined_interiors.insert(node);
        }
        if unmodeled {
            (ty, scope.with_declined())
        } else {
            (ty, scope.clone())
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
        let interior = if self.declined_interiors.contains(&node) && !current.declined() {
            current.with_declined()
        } else {
            current.clone()
        };
        for child in propagation_children_of(self.ast.get(node)) {
            self.propagate(child, &interior);
        }
    }
}

/// Children the ScopeIndexer-style propagation may fill. Scope barriers and
/// jump operands are excluded: their bodies are evaluated under a different
/// scope by later slices, and an unevaluated jump argument must stay
/// "unrecorded" rather than borrowing the jump's entry scope.
fn propagation_children_of(node: &Node) -> Vec<NodeId> {
    match node {
        Node::Definition { .. }
        | Node::ClassDef { .. }
        | Node::ModuleDef { .. }
        | Node::Lambda { .. }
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
fn children_of(node: &Node) -> Vec<NodeId> {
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
        // The first write is the outer one; the body's write, if present in the
        // arena, must not receive the outer scope through propagation.
        let writes: Vec<NodeId> = ast
            .iter()
            .filter_map(|(id, node)| match node {
                Node::LocalVariableWrite { name, .. } if name == "x" => Some(id),
                _ => None,
            })
            .collect();
        assert!(writes.len() >= 2, "expected inner and outer writes");
        assert!(inner_write.is_some());
        assert!(evaluation.table.get(writes[1]).is_none());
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
}
