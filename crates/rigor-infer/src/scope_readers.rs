//! Production readers of the ADR-0047 Scope table.
//!
//! This module evaluates the file once, then derives the evidence snapshots
//! consumed by flow and call rules. It is not a second flow analysis and no
//! class-narrowing or collection-shape environment is threaded beside Scope.
//!
//! The two readers use different trust rules:
//!
//! - always-truthy ordinarily fires only from a non-declined scope. A
//!   value-pinned constant can be falsified by object mutation or other call
//!   effects, so the whole-scope ADR-0038 bit is the right bar. The narrow
//!   exception is mutation-proof evidence: immutable scalar constants held in
//!   unpoisoned bare locals, or constructed entirely at the predicate.
//! - possible-nil reads a bare local. Ruby method calls cannot rebind that
//!   local, so the whole-scope bit would decline almost every useful row
//!   (`eval_call` is deliberately still deferred). The evaluator instead
//!   tracks per-local poison for writes/refinements it cannot model; this
//!   reader requires the receiver local itself to be unpoisoned.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::{Interner, Type, TypeId};

use crate::{
    scope::{ChainReceiverKind, ConstructionFact},
    Typer,
    evaluator::{
        LOOP_CONSUMERS_SWITCH_DEFAULT, evaluate_program_without_loop_shadow_for_consumers,
    },
    narrowing::{stable_chain_address, type_of_in_scope},
};

/// Compile-time owner of the earlier flow-reader switch. It remains default-on
/// while the nilable and always-truthy legacy walkers are retained for
/// comparison; class-narrowing and collection-shape readers always use Scope.
pub const SCOPE_READERS_SWITCH_DEFAULT: bool = true;

/// The Scope-derived snapshots production rules consume.
pub struct ScopeReadings {
    pub always_truthy_types: HashMap<NodeId, TypeId>,
    pub nil_receiver_arms: HashMap<NodeId, &'static str>,
    pub class_narrowing: ClassNarrowing,
    pub collection_shapes: HashMap<NodeId, CollSnap>,
}

#[derive(Clone, Debug, Default)]
pub struct ClassNarrowing {
    pub calls: HashMap<NodeId, String>,
    pub dead: HashSet<NodeId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollSnap {
    pub class: &'static str,
    pub carrier: TypeId,
}

/// Evaluate `ast` once and read the S4/S5 scope table for the two switched
/// rules.
pub fn scope_readings(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> ScopeReadings {
    let flow = typer.build_toplevel_check_flow(ast, interner);
    scope_readings_with_flow(ast, typer, interner, &flow)
}

/// [`scope_readings`] with the caller's already-built check flow.
pub fn scope_readings_with_flow(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    flow: &crate::CheckFlow,
) -> ScopeReadings {
    let evaluation = if LOOP_CONSUMERS_SWITCH_DEFAULT {
        typer.consumer_evaluation(ast, interner)
    } else {
        Rc::new(evaluate_program_without_loop_shadow_for_consumers(ast, typer, interner))
    };
    // ADR-0047 S8 — the nil receiver stays on the pre-S7 evaluation for
    // now: the loop machine types content mutation inside a loop faithfully
    // (an `"abc" | String` carrier union, oracle-exact for the carrier), and
    // the element reads downstream of it decline to `Dynamic` where the
    // pre-S7 over-widening accidentally produced the reference's nil-union.
    // That precision is S11a's union `[]` dispatch joined with S11c's
    // content join — until those land, flipping this reader is a coverage
    // regression on the `for s[0] in …` family (probed against the oracle;
    // see the string_index tests). The reader keeps the dark evaluation's
    // evidence, which is exactly what master produced.
    let nil_evaluation = if LOOP_CONSUMERS_SWITCH_DEFAULT {
        Some(Rc::new(evaluate_program_without_loop_shadow_for_consumers(ast, typer, interner)))
    } else {
        None
    };
    let mut always_truthy_types = HashMap::new();
    let mut nil_receiver_arms = HashMap::new();
    let mut class_narrowing = ClassNarrowing::default();
    let mut collection_shapes = HashMap::new();
    let class_scopes = class_scope_bodies(ast);
    let reach_index = typer.reach_index(ast);
    let mut coarse_locals_by_scope = HashMap::new();
    let position = position_allowed_nodes(ast);
    let parents = node_parents(ast);
    let closure_spans = ClosureShadowSpans {
        floors: crate::flow_writes::argument_floor_writes(ast, typer.source()),
        widened: ast
            .iter()
            .filter_map(|(id, _)| {
                let widened = ast.closure_widened_names(id);
                (!widened.is_empty()).then(|| (ast.get(id).span(), widened.to_vec()))
            })
            .collect(),
        bound: ast
            .iter()
            .filter_map(|(id, _)| {
                let bound = ast.closure_bound_names(id);
                (!bound.is_empty()).then(|| (ast.get(id).span(), bound.to_vec()))
            })
            .collect(),
    };
    let dead_arm_scopes: Vec<(rigor_parse::Span, crate::Scope)> = {
        let mut out = Vec::new();
        let mut narrowing = crate::narrowing::Narrowing::new(ast, typer, interner);
        for &root in evaluation.dead.iter() {
            let Some(&parent) = parents.get(&root) else {
                continue;
            };
            let Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } = ast.get(parent)
            else {
                continue;
            };
            let in_then = then_body.contains(&root);
            if !in_then && !else_body.contains(&root) {
                continue;
            }
            let Some(entry) = evaluation
                .table
                .get(parent)
                .or_else(|| ancestor_scope(&evaluation.table, &parents, parent))
                .cloned()
            else {
                continue;
            };
            let edges = narrowing.predicate_scopes(*predicate, &entry);
            let arm_scope = match (is_unless, in_then) {
                (true, true) => &edges.falsey,
                (true, false) => &edges.truthy,
                (false, true) => &edges.truthy,
                (false, false) => &edges.falsey,
            };
            out.push((ast.get(root).span(), arm_scope.clone()));
        }
        out
    };
    let expression_if_spans: Vec<rigor_parse::Span> = ast
        .iter()
        .filter_map(|(id, node)| match node {
            Node::If {
                span,
                then_body,
                else_body,
                ..
            } if !position.get(&id).is_some_and(|&(_, stmt)| stmt)
                || then_body.iter().any(|&b| contains_redo(ast, b))
                || else_body.iter().any(|&b| contains_redo(ast, b)) =>
            {
                Some(*span)
            }
            _ => None,
        })
        .collect();

    for (id, node) in ast.iter() {
        match node {
            Node::If { predicate, .. } => {
                // The reference never reports always-truthy inside a loop
                // body either (probed: `x = 1; while c; if x; end; end` and
                // the loop-invariant `d` twin are both silent on the oracle),
                // so the iterated-body exclusion stays unconditional under
                // the switch. What the loop machine changes is the scope at
                // positions inside or after the loop, not this reachability
                // envelope.
                if lexically_in_iterated(ast, *predicate)
                    || lexically_in_deferred_closure(ast, *predicate)
                {
                    continue;
                }
                let Some(scope) = evaluation.table.get(id) else {
                    continue;
                };
                let ty = type_of_in_scope(ast, typer, *predicate, scope, interner);
                // A constant is the strongest evidence in the whole system:
                // any unmodelled call/mutation edge can falsify a mutable
                // value. Declined scopes therefore remain silent in general.
                // The two exceptions are evidence mutation cannot invalidate:
                // a self-contained immutable literal/write, and a bare local
                // whose constant is an immutable scalar. Ruby calls cannot
                // rebind that local; the evaluator's per-local poison covers
                // the constructs that can.
                if scope.declined()
                    && !trust_constant_in_declined_scope(ast, *predicate, scope, ty, interner)
                {
                    continue;
                }
                // Issue #313 / #3988: a predicate whose constancy rests on an
                // optimistic carrier is a bet, not proof. The reporting reader
                // declines on every doubt (`:any_doubt`).
                if crate::certainty_gate::doubtful(
                    ast,
                    *predicate,
                    scope,
                    crate::certainty_gate::DeclinesOn::AnyDoubt,
                    typer,
                    interner,
                ) {
                    continue;
                }
                always_truthy_types.insert(id, ty);
            }
            Node::Call {
                receiver: Some(receiver),
                safe_nav,
                span,
                ..
            } => {
                let call_span = ast.get(id).span();
                let dead_arm_scope = dead_arm_scopes
                    .iter()
                    .find(|(span, _)| span.0 <= call_span.0 && call_span.1 <= span.1)
                    .map(|(_, scope)| scope);
                let position_ok = position
                    .get(&id)
                    .is_none_or(|&(allowed, _)| allowed);
                let scope = if let Some(scope) = dead_arm_scope {
                    Some(scope)
                } else {
                    evaluation
                        .table
                        .get(id)
                        .or_else(|| ancestor_scope(&evaluation.table, &parents, id))
                };
                if let Some(scope) = scope {
                    let legacy_receiver = legacy_receiver_kind(ast, *receiver, scope, &position);
                    if let Some(receiver_type) = receiver_scope_type(ast, *receiver, scope) {
                        if position_ok && legacy_receiver {
                            let local_dead = matches!(
                                ast.get(*receiver),
                                Node::LocalVariableRead { name, .. }
                                    if scope.has_local_bot_guard(name)
                                        || scope.class_guard_widened(name)
                            );
                            let chain_dead = matches!(ast.get(*receiver), Node::Call { .. })
                                && matches!(
                                    interner.get(receiver_type),
                                    Type::Bottom | Type::Dynamic(_) | Type::Top
                                )
                                && chain_guard_present(ast, *receiver, scope);
                            if local_dead || chain_dead {
                                class_narrowing.dead.insert(id);
                            }
                        }

                        if !*safe_nav && !exception_scope_owns(flow, ast, *receiver, *span) {
                            let class_guard_usable = match ast.get(*receiver) {
                                Node::LocalVariableRead { name, .. } => {
                                    let scope_body =
                                        class_scope_for_site(&class_scopes, ast.get(id).span());
                                    !class_guard_only_used_in_logical(ast, id, scope, name)
                                        && class_guard_origins_in_scope(ast, id, scope, name)
                                        && scope
                                            .class_narrowing_origins(name)
                                            .is_some_and(|origins| {
                                                origins.iter().all(|origin| {
                                                    position
                                                        .get(origin)
                                                        .is_none_or(|&(allowed, _)| allowed)
                                                })
                                            })
                                        && position
                                            .get(&id)
                                            .is_none_or(|&(allowed, _)| allowed)
                                        && scope.class_narrowing_origins(name).is_some_and(|origins| {
                                            let site_span = ast.get(id).span();
                                            origins.iter().all(|origin| {
                                                let origin_span = ast.get(*origin).span();
                                                !expression_if_spans.iter().any(|if_span| {
                                                    if_span.0 <= origin_span.0
                                                        && origin_span.1 <= if_span.1
                                                        && !(if_span.0 <= site_span.0
                                                            && site_span.1 <= if_span.1)
                                                })
                                            })
                                        })
                                        && scope_body.is_some_and(|scope_body| {
                                            let coarse = coarse_locals_by_scope
                                                .entry(scope_body.span)
                                                .or_insert_with(|| {
                                                    crate::class_narrowing::coarse_locals(
                                                        ast,
                                                        &scope_body.body,
                                                        &reach_index,
                                                    )
                                                });
                                            !coarse.contains(name)
                                        })
                                }
                                _ => true,
                            };
                            if class_guard_usable {
                                if let Some(class_name) = narrowed_class_name(
                                    ast,
                                    *receiver,
                                    scope,
                                    &position,
                                ) {
                                    class_narrowing.calls.insert(id, class_name);
                                }
                            }
                            if position_ok {
                                if let Some((class, carrier)) = collection_carrier(
                                    ast,
                                    *receiver,
                                    scope,
                                    receiver_type,
                                    typer,
                                    interner,
                                    &closure_spans,
                                ) {
                                    collection_shapes.insert(id, CollSnap { class, carrier });
                                }
                            }
                        }
                    }
                }
                let Node::LocalVariableRead { name, .. } = ast.get(*receiver) else {
                    continue;
                };
                let nil_table = nil_evaluation.as_ref().unwrap_or(&evaluation);
                let Some(scope) = nil_table
                    .table
                    .get(id)
                    .or_else(|| nil_table.table.get(*receiver))
                else {
                    continue;
                };
                if scope.local_declined(name) {
                    continue;
                }
                let ty = type_of_in_scope(ast, typer, *receiver, scope, interner);
                let Some(non_nil) = typer.non_nil_fragment(ty, interner) else {
                    continue;
                };
                let Some(class_name) = uniform_class_name_of(typer.index, interner, non_nil) else {
                    continue;
                };
                nil_receiver_arms.insert(id, class_name);
            }
            _ => {}
        }
    }

    ScopeReadings {
        always_truthy_types,
        nil_receiver_arms,
        class_narrowing,
        collection_shapes,
    }
}

impl Typer<'_> {
    pub fn class_narrowing_pass(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
    ) -> ClassNarrowing {
        let flow = self.build_toplevel_check_flow(ast, interner);
        self.class_narrowing_pass_with_flow(ast, interner, &flow)
    }

    pub fn class_narrowing_pass_with_flow(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        flow: &crate::CheckFlow,
    ) -> ClassNarrowing {
        scope_readings_with_flow(ast, self, interner, flow).class_narrowing
    }

    pub fn class_narrowing_snapshots(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
    ) -> HashMap<NodeId, String> {
        self.class_narrowing_pass(ast, interner).calls
    }

    pub fn collection_shape_snapshots(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
    ) -> HashMap<NodeId, CollSnap> {
        let flow = self.build_toplevel_check_flow(ast, interner);
        self.collection_shape_snapshots_with_flow(ast, interner, &flow)
    }

    pub fn collection_shape_snapshots_with_flow(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        flow: &crate::CheckFlow,
    ) -> HashMap<NodeId, CollSnap> {
        scope_readings_with_flow(ast, self, interner, flow).collection_shapes
    }
}

fn local_class_guard_widened(
    receiver: NodeId,
    ast: &LoweredAst,
    scope: &crate::Scope,
) -> bool {
    match ast.get(receiver) {
        Node::LocalVariableRead { name, .. } => scope.class_guard_widened(name),
        _ => false,
    }
}

fn class_guard_only_used_in_logical(
    ast: &LoweredAst,
    site: NodeId,
    scope: &crate::Scope,
    name: &str,
) -> bool {
    let Some(origins) = scope.class_narrowing_origins(name) else {
        return false;
    };
    if origins.is_empty() {
        return false;
    }
    let site = ast.get(site).span();
    origins.iter().all(|&origin| {
        let origin = ast.get(origin).span();
        ast.iter().any(|(_, node)| {
            let Node::Logical { span, .. } = node else {
                return false;
            };
            span.0 <= origin.0
                && origin.1 <= span.1
                && span.0 <= site.0
                && site.1 <= span.1
        })
    })
}

fn class_guard_origins_in_scope(
    ast: &LoweredAst,
    site: NodeId,
    scope: &crate::Scope,
    name: &str,
) -> bool {
    let site_span = ast.get(site).span();
    let closure = ast
        .iter()
        .filter_map(|(_, node)| match node {
            Node::Call {
                block_span: Some(span),
                ..
            }
            | Node::Lambda { span, .. }
                if span.0 <= site_span.0 && site_span.1 <= span.1 =>
            {
                Some(*span)
            }
            _ => None,
        })
        .min_by_key(|span| span.1 - span.0);
    let Some(closure) = closure else {
        return true;
    };
    let Some(origins) = scope.class_narrowing_origins(name) else {
        return false;
    };
    !origins.is_empty()
        && origins.iter().all(|&origin| {
            let span = ast.get(origin).span();
            closure.0 <= span.0 && span.1 <= closure.1
        })
}

struct ClassScopeBody {
    span: (usize, usize),
    body: Vec<NodeId>,
}

fn class_scope_bodies(ast: &LoweredAst) -> Vec<ClassScopeBody> {
    let mut scopes = Vec::new();
    for (id, node) in ast.iter() {
        let body = match node {
            Node::Program { body, .. }
            | Node::Definition { body, .. }
            | Node::ClassDef { body, .. }
            | Node::ModuleDef { body, .. } => body,
            _ => continue,
        };
        let Some(start) = body.iter().map(|&child| ast.get(child).span().0).min() else {
            continue;
        };
        let end = body
            .iter()
            .map(|&child| ast.get(child).span().1)
            .max()
            .unwrap_or(start);
        if matches!(node, Node::Program { .. }) || ast.get(id).span().0 <= start && end <= ast.get(id).span().1 {
            scopes.push(ClassScopeBody {
                span: (start, end),
                body: body.clone(),
            });
        }
    }
    scopes
}

fn class_scope_for_site(
    scopes: &[ClassScopeBody],
    site: rigor_parse::Span,
) -> Option<&ClassScopeBody> {
    scopes
        .iter()
        .filter(|scope| scope.span.0 <= site.0 && site.1 <= scope.span.1)
        .min_by_key(|scope| scope.span.1 - scope.span.0)
}

fn receiver_scope_type(
    ast: &LoweredAst,
    receiver: NodeId,
    scope: &crate::Scope,
) -> Option<TypeId> {
    match ast.get(receiver) {
        Node::LocalVariableRead { name, .. } => scope.local(name),
        Node::Call { .. } => {
            let (kind, root, method) = stable_chain_address(ast, receiver)?;
            scope.method_chain_narrowing(kind, &root, &method)
        }
        _ => None,
    }
}

fn narrowed_class_name(
    ast: &LoweredAst,
    receiver: NodeId,
    scope: &crate::Scope,
    position: &HashMap<NodeId, (bool, bool)>,
) -> Option<String> {
    if let Node::LocalVariableRead { name, .. } = ast.get(receiver) {
        return scope.class_narrowing(name).map(str::to_string);
    }
    if let Node::Call {
        receiver: Some(root),
        method,
        args,
        block_body,
        block_span,
        safe_nav,
        ..
    } = ast.get(receiver)
    {
        if *safe_nav || !args.is_empty() || block_span.is_some() || !block_body.is_empty() {
            return None;
        }
        let Node::LocalVariableRead { name, .. } = ast.get(*root) else {
            return None;
        };
        if ast.paren_unwrapped(*root) {
            return None;
        }
        if let Some(origin) = scope.chain_class_origin(ChainReceiverKind::Local, name, method) {
            if !position.get(&origin).is_none_or(|&(allowed, _)| allowed) {
                return None;
            }
        }
        if let Some(class) = scope.chain_class_narrowing(ChainReceiverKind::Local, name, method) {
            return Some(class.to_string());
        }
        return None;
    }
    None
}

fn chain_guard_present(ast: &LoweredAst, receiver: NodeId, scope: &crate::Scope) -> bool {
    let Node::Call {
        receiver: Some(root),
        method,
        ..
    } = ast.get(receiver)
    else {
        return false;
    };
    let Node::LocalVariableRead { name, .. } = ast.get(*root) else {
        return false;
    };
    scope
        .chain_class_guard(ChainReceiverKind::Local, name, method)
        .is_some()
}

fn legacy_receiver_kind(
    ast: &LoweredAst,
    receiver: NodeId,
    scope: &crate::Scope,
    position: &HashMap<NodeId, (bool, bool)>,
) -> bool {
    match ast.get(receiver) {
        Node::LocalVariableRead { .. } => true,
        Node::Call {
            receiver: Some(root),
            method,
            args,
            block_body,
            block_span,
            safe_nav,
            ..
        } => {
            if *safe_nav
                || !args.is_empty()
                || block_span.is_some()
                || !block_body.is_empty()
                || ast.paren_unwrapped(*root)
            {
                return false;
            }
            let Node::LocalVariableRead { name, .. } = ast.get(*root) else {
                return false;
            };
            if let Some(origin) = scope.chain_class_guard(ChainReceiverKind::Local, name, method) {
                position
                    .get(&origin)
                    .is_none_or(|&(allowed, _)| allowed)
            } else {
                false
            }
        }
        _ => false,
    }
}

struct ClosureShadowSpans {
    /// Callee-mutation argument floors `(call span, name)` — the legacy
    /// collection walker widens these after the call, so a later use is no
    /// longer a collection carrier.
    floors: Vec<(rigor_parse::Span, String)>,
    widened: Vec<(rigor_parse::Span, Vec<String>)>,
    bound: Vec<(rigor_parse::Span, Vec<String>)>,
}

fn collection_carrier(
    ast: &LoweredAst,
    receiver: NodeId,
    scope: &crate::Scope,
    carrier: TypeId,
    typer: &Typer<'_>,
    interner: &Interner,
    closure_spans: &ClosureShadowSpans,
) -> Option<(&'static str, TypeId)> {
    let Node::LocalVariableRead { name, .. } = ast.get(receiver) else {
        return None;
    };
    if scope.local_declined(name) {
        return None;
    }
    let site_span = ast.get(receiver).span();
    if closure_spans
        .floors
        .iter()
        .any(|(span, floored)| floored == name && span.1 <= site_span.0)
    {
        return None;
    }
    if closure_spans.widened.iter().any(|(span, names)| {
        span.0 <= site_span.0
            && site_span.1 <= span.1
            && names.iter().any(|widened| widened == name)
    }) {
        return None;
    }
    if closure_spans.bound.iter().any(|(span, names)| {
        span.0 <= site_span.0
            && site_span.1 <= span.1
            && names.iter().any(|bound| bound == name)
    }) {
        return None;
    }
    let class = scope.collection_class(name)?;
    match interner.get(carrier) {
        Type::Tuple(_) if class == "Array" => Some(("Array", carrier)),
        Type::HashShape(_, _) if class == "Hash" => Some(("Hash", carrier)),
        Type::Nominal { class: class_id, .. } => {
            let nominal = typer.index.class_name_for_id(*class_id)?;
            (nominal == class).then_some((class, carrier))
        }
        Type::Dynamic(_) | Type::Top
            if scope.construction_fact(name, ConstructionFact::Grown) =>
        {
            Some((class, carrier))
        }
        _ => None,
    }
}

fn node_parents(ast: &LoweredAst) -> HashMap<NodeId, NodeId> {
    let mut parents = HashMap::new();
    for (id, node) in ast.iter() {
        for child in crate::evaluator::children_of(node) {
            parents.entry(child).or_insert(id);
        }
    }
    parents
}

fn ancestor_scope<'a>(
    table: &'a crate::evaluator::ScopeTable,
    parents: &HashMap<NodeId, NodeId>,
    mut node: NodeId,
) -> Option<&'a crate::Scope> {
    while let Some(&parent) = parents.get(&node) {
        if let Some(scope) = table.get(parent) {
            return Some(scope);
        }
        node = parent;
    }
    None
}

fn contains_redo(ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        Node::Statements {
            kind: rigor_parse::StatementsKind::Jump(rigor_parse::JumpKind::Redo),
            ..
        } => true,
        Node::Other {
            jump: Some(rigor_parse::JumpKind::Redo),
            ..
        } => true,
        shaped => crate::evaluator::children_of(shaped)
            .into_iter()
            .any(|child| contains_redo(ast, child)),
    }
}

/// Nodes where the legacy class-narrowing walker would descend a block body
/// or a `case` clause. `false` for a loop body (never descended) and for a
/// block/case in expression position (receiver, argument, `return` operand,
/// literal element).
fn position_allowed_nodes(ast: &LoweredAst) -> HashMap<NodeId, (bool, bool)> {
    let mut out = HashMap::new();
    let mut stack: Vec<(NodeId, bool, bool)> = vec![(ast.root(), true, true)];
    while let Some((id, allowed, stmt_pos)) = stack.pop() {
        out.insert(id, (allowed, stmt_pos));
        let push = |stack: &mut Vec<(NodeId, bool, bool)>,
                    child: NodeId,
                    allowed: bool,
                    stmt: bool| {
            stack.push((child, allowed, stmt));
        };
        match ast.get(id) {
            Node::Program { body, .. } => {
                for &child in body {
                    push(&mut stack, child, allowed, true);
                }
            }
            Node::Definition {
                singleton_operand,
                body,
                ..
            } => {
                if let Some(op) = singleton_operand {
                    push(&mut stack, *op, allowed, false);
                }
                for &child in body {
                    push(&mut stack, child, allowed, true);
                }
            }
            Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => {
                for &child in body {
                    push(&mut stack, child, allowed, true);
                }
            }
            Node::Statements { body, .. } => {
                for &child in body {
                    push(&mut stack, child, allowed, stmt_pos);
                }
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                ..
            } => {
                push(&mut stack, *predicate, allowed, false);
                for &child in then_body.iter().chain(else_body.iter()) {
                    push(&mut stack, child, allowed, stmt_pos);
                }
            }
            Node::Case {
                predicate,
                branches,
                else_body,
                ..
            } => {
                let child_allowed = allowed && stmt_pos;
                if let Some(p) = predicate {
                    push(&mut stack, *p, child_allowed, false);
                }
                for &branch in branches {
                    push(&mut stack, branch, child_allowed, false);
                }
                for &child in else_body {
                    push(&mut stack, child, child_allowed, false);
                }
            }
            Node::When {
                conditions, body, ..
            } => {
                for &child in conditions {
                    push(&mut stack, child, allowed, false);
                }
                for &child in body {
                    push(&mut stack, child, allowed, stmt_pos);
                }
            }
            Node::Loop { predicate, body, .. } => {
                if let Some(p) = predicate {
                    push(&mut stack, *p, allowed, false);
                }
                for &child in body {
                    push(&mut stack, child, false, false);
                }
            }
            Node::Call {
                receiver,
                args,
                block_body,
                ..
            } => {
                if let Some(r) = receiver {
                    push(&mut stack, *r, allowed, false);
                }
                for &arg in args {
                    push(&mut stack, arg, allowed, false);
                }
                let body_allowed = allowed && stmt_pos;
                for &child in block_body {
                    push(&mut stack, child, body_allowed, true);
                }
            }
            Node::Lambda { body, .. } => {
                for &child in body {
                    push(&mut stack, child, false, false);
                }
            }
            Node::LocalVariableWrite { value, .. }
            | Node::LocalVariableOpWrite { value, .. } => {
                let child_stmt = stmt_pos && !matches!(ast.get(*value), Node::If { .. });
                push(&mut stack, *value, allowed, child_stmt);
            }
            Node::VariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. }
            | Node::ConstantWrite { value, .. } => {
                push(&mut stack, *value, false, false);
            }
            Node::MultiWrite {
                value,
                target_exprs,
                ..
            } => {
                let child_stmt = stmt_pos && !matches!(ast.get(*value), Node::If { .. });
                push(&mut stack, *value, allowed, child_stmt);
                for &expr in target_exprs {
                    push(&mut stack, expr, allowed, false);
                }
            }
            Node::Return { values, .. } => {
                for &value in values {
                    push(&mut stack, value, allowed, false);
                }
            }
            Node::BeginRescue { body, .. } => {
                for &child in body {
                    push(&mut stack, child, allowed, stmt_pos);
                }
            }
            shaped => {
                for child in crate::evaluator::children_of(shaped) {
                    push(&mut stack, child, allowed, false);
                }
            }
        }
    }
    out
}

fn exception_scope_owns(
    flow: &crate::CheckFlow,
    ast: &LoweredAst,
    receiver: NodeId,
    span: rigor_parse::Span,
) -> bool {
    let Node::LocalVariableRead { name, .. } = ast.get(receiver) else {
        return false;
    };
    flow.exception_carries(name) && flow.exception_scope_at(span).is_some()
}

/// The dispatch class of a type whose union members all erase to one core
/// class. This is intentionally local to the possible-nil reader: the rule
/// needs `String | nil`'s non-nil arm even when that arm is spelled
/// `Constant[String] | Nominal[String]`, while undefined-method must not
/// treat an arbitrary same-erasure union as one dispatch owner.
fn uniform_class_name_of(
    index: &rigor_index::CoreIndex,
    interner: &Interner,
    ty: TypeId,
) -> Option<&'static str> {
    if let Some(class) = index.class_name_of(interner, ty) {
        return Some(class);
    }
    let Type::Union(members) = interner.get(ty) else {
        return None;
    };
    let mut members = members.iter();
    let first = uniform_class_name_of(index, interner, *members.next()?)?;
    members
        .all(|&member| uniform_class_name_of(index, interner, member) == Some(first))
        .then_some(first)
}

fn trust_constant_in_declined_scope(
    ast: &LoweredAst,
    predicate: NodeId,
    scope: &crate::Scope,
    ty: TypeId,
    interner: &Interner,
) -> bool {
    let Type::Constant(scalar) = interner.get(ty) else {
        return false;
    };
    if !matches!(
        scalar,
        rigor_types::Scalar::Int(_)
            | rigor_types::Scalar::BigInt(_)
            | rigor_types::Scalar::Float(_)
            | rigor_types::Scalar::Sym(_)
            | rigor_types::Scalar::Bool(_)
            | rigor_types::Scalar::Nil
            | rigor_types::Scalar::Regexp(_)
            | rigor_types::Scalar::Opaque(_)
    ) {
        return false;
    }
    let predicate = transparent_single(ast, predicate);
    match ast.get(predicate) {
        Node::LocalVariableRead { name, .. } => !scope.local_declined(name),
        shaped => {
            scope_independent_immutable(ast, shaped)
                || immutable_local_inputs_exact(ast, predicate, scope, interner)
        }
    }
}

/// Whether every bare local read in this predicate carries an immutable scalar
/// constant the evaluator still trusts. A method call cannot mutate `1`,
/// `nil`, `false` or a symbol in place, and Ruby methods cannot rebind the
/// caller's local. When those inputs are exact, a folded immutable result is
/// exact even though an unrelated call set the whole-scope decline bit. The
/// per-local poison remains the guard for writes the evaluator cannot model.
fn immutable_local_inputs_exact(
    ast: &LoweredAst,
    predicate: NodeId,
    scope: &crate::Scope,
    interner: &Interner,
) -> bool {
    let reads = local_read_names_in_expression(ast, predicate);
    !reads.is_empty()
        && reads.iter().all(|name| {
            if scope.local_declined(name) {
                return false;
            }
            scope.local(name).is_some_and(|ty| {
                matches!(
                    interner.get(ty),
                    Type::Constant(
                        rigor_types::Scalar::Int(_)
                            | rigor_types::Scalar::BigInt(_)
                            | rigor_types::Scalar::Float(_)
                            | rigor_types::Scalar::Sym(_)
                            | rigor_types::Scalar::Bool(_)
                            | rigor_types::Scalar::Nil
                            | rigor_types::Scalar::Regexp(_)
                            | rigor_types::Scalar::Opaque(_)
                    )
                )
            })
        })
}

fn local_read_names_in_expression(ast: &LoweredAst, node: NodeId) -> Vec<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut Vec<String>) {
        match ast.get(node) {
            // Def/class/module bodies have independent locals. Lambda/block
            // bodies are conservative reads: over-inclusion only declines the
            // immutable exception.
            Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
            Node::Definition {
                singleton_operand, ..
            } => {
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, out);
                }
            }
            Node::LocalVariableRead { name, .. } => out.push(name.clone()),
            shaped => {
                for child in crate::evaluator::children_of(shaped) {
                    visit(ast, child, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    visit(ast, node, &mut out);
    out.sort();
    out.dedup();
    out
}

fn transparent_single(ast: &LoweredAst, node: NodeId) -> NodeId {
    match ast.get(node) {
        Node::BeginRescue { body, clauses, .. } if clauses.is_empty() && body.len() == 1 => {
            transparent_single(ast, body[0])
        }
        Node::Statements {
            body,
            kind: rigor_parse::StatementsKind::Sequence,
            ..
        } if body.len() == 1 => transparent_single(ast, body[0]),
        _ => node,
    }
}

/// A predicate whose constant is constructed entirely at this node and whose
/// object Ruby cannot mutate in place. Strings, arrays and hashes are
/// deliberately absent. Writes type as their RHS, so `if x = 1` is covered
/// here even though the write is a scope effect.
fn scope_independent_immutable(ast: &LoweredAst, node: &Node) -> bool {
    match node {
        Node::IntegerLit { .. }
        | Node::FloatLit { .. }
        | Node::SymbolLit { .. }
        | Node::NilLit { .. }
        | Node::TrueLit { .. }
        | Node::FalseLit { .. } => true,
        Node::LocalVariableWrite { value, .. } => {
            scope_independent_immutable(ast, ast.get(*value))
        }
        Node::BeginRescue { body, clauses, .. } if clauses.is_empty() && body.len() == 1 => {
            scope_independent_immutable(ast, ast.get(body[0]))
        }
        Node::Statements {
            body,
            kind: rigor_parse::StatementsKind::Sequence,
            ..
        } if body.len() == 1 => scope_independent_immutable(ast, ast.get(body[0])),
        _ => false,
    }
}

/// The syntactic exclusion the legacy always-truthy walker applied to loop
/// bodies. Probing the oracle shows the reference itself never fires
/// always-truthy inside a loop body, so this reachability envelope is
/// reference behaviour, not a port limitation, and stays under the S8 switch.
fn lexically_in_iterated(ast: &LoweredAst, id: NodeId) -> bool {
    let (start, _) = ast.get(id).span();
    ast.iterated_body_spans()
        .iter()
        .any(|&(s, e)| s < start && start < e)
}

/// The syntactic exclusion the legacy always-truthy walker applied to
/// block/lambda bodies: closure scope is S12 machinery the evaluator still
/// defers, so these predicates are not read as straight-line scope facts.
/// This is a reachability envelope only, not flow evidence; copying it here
/// keeps the rule's ownership of the gate explicit.
fn lexically_in_deferred_closure(ast: &LoweredAst, id: NodeId) -> bool {
    let (start, _) = ast.get(id).span();
    ast.iter().any(|(_, n)| match n {
        Node::Call {
            block_span: Some((s, e)),
            ..
        } => *s < start && start < *e,
        Node::Lambda { span: (s, e), .. } => *s < start && start < *e,
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceIndex, lexical_scopes};
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};
    use rigor_types::{Scalar, Type};

    fn readings(source: &str) -> (Interner, rigor_parse::LoweredAst, ScopeReadings) {
        let ast = lower(&parse(source.as_bytes()));
        let index = CoreIndex::new();
        let source_index = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source_index).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let readings = scope_readings(&ast, &typer, &mut interner);
        (interner, ast, readings)
    }

    fn has_nil_union(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Constant(Scalar::Nil) => true,
            Type::Union(members) => members
                .iter()
                .any(|&member| matches!(interner.get(member), Type::Constant(Scalar::Nil))),
            _ => false,
        }
    }

    #[test]
    fn class_and_collection_readers_decline_coarse_logical_carriers() {
        let (_, _, readings) = readings(
            "class C\n  def config\n    c = mk\n    raise ArgumentError unless c.is_a?(Hash)\n    @config = c.frobnicate_zzz\n  end\n  def mk\n    unknown_zzz || {}\n  end\nend\n",
        );
        assert!(
            readings.class_narrowing.calls.is_empty(),
            "unexpected class snapshots: {:?}",
            readings.class_narrowing.calls
        );
        assert!(
            readings.collection_shapes.is_empty(),
            "unexpected collection snapshots: {:?}",
            readings.collection_shapes
        );
    }

    #[test]
    fn class_reader_keeps_a_narrowing_after_an_expression_guard() {
        let ast = lower(&parse(
            b"def f(value)\n  if value.is_a?(Hash) && value.foo\n    value.frobnicate_zzz\n  end\nend\n",
        ));
        let index = CoreIndex::new();
        let source_index = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source_index).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let site = ast
            .iter()
            .find_map(|(id, node)| match node {
                Node::Call { method, .. } if method == "frobnicate_zzz" => Some(id),
                _ => None,
            })
            .unwrap();
        let evaluation = typer.consumer_evaluation(&ast, &mut interner);
        let scope = evaluation.table.get(site).unwrap();
        assert_eq!(scope.class_narrowing("value"), Some("Hash"));
        assert!(scope.local_declined("value"));
        assert!(
            !class_guard_only_used_in_logical(&ast, site, scope, "value"),
            "logical-expression filter rejected the body use"
        );
        let class_scopes = class_scope_bodies(&ast);
        let body = class_scope_for_site(&class_scopes, ast.get(site).span()).unwrap();
        assert!(
            !crate::class_narrowing::coarse_locals(
                &ast,
                &body.body,
                &typer.reach_index(&ast),
            )
            .contains("value")
        );
        let readings = scope_readings(&ast, &typer, &mut interner);
        assert_eq!(
            readings.class_narrowing.calls.get(&site).map(String::as_str),
            Some("Hash"),
            "class snapshots: {:?}",
            readings.class_narrowing.calls
        );
    }

    #[test]
    fn safe_navigation_mints_a_possible_nil_reading_despite_call_defers() {
        let src = "x = c ? 1 : nil\ny = x&.to_s\ny.upcase\n";
        let (interner, ast, readings) = readings(src);
        let call = ast
            .iter()
            .find(|(_, node)| matches!(node, Node::Call { method, .. } if method == "upcase"))
            .map(|(id, _)| id)
            .expect("upcase call");
        assert_eq!(readings.nil_receiver_arms.get(&call), Some(&"String"));
        let _ = interner;
    }

    #[test]
    fn equality_narrowing_is_supported_now() {
        // `!=` against a singleton literal is in the ported catalogue, so
        // the guard narrows instead of poisoning: the guarded call reads
        // `x` as exactly `1` (the oracle agrees — it reports the
        // undefined-method there), and `y` reads nil-able through the
        // safe-navigation assignment exactly as the oracle's
        // possible-nil-receiver does.
        let src = "x = c ? 1 : nil\nif x != nil\n  x.upcase\nend\ny = x&.to_s\ny.upcase\n";
        let (_interner, ast, readings) = readings(src);
        let mut upcase_calls = ast
            .iter()
            .filter(|(_, node)| matches!(node, Node::Call { method, .. } if method == "upcase"));
        let guarded = upcase_calls
            .next()
            .map(|(id, _)| id)
            .expect("guarded upcase");
        let unguarded = upcase_calls
            .next()
            .map(|(id, _)| id)
            .expect("safe-nav upcase");
        assert!(!readings.nil_receiver_arms.contains_key(&guarded));
        assert!(readings.nil_receiver_arms.contains_key(&unguarded));
    }

    #[test]
    fn unsupported_narrowing_poisons_only_the_relevant_local() {
        // `respond_to?` is outside the ported catalogue, so the guard still
        // poisons `x` exactly as `!=` did before equality narrowing landed.
        let src = "x = c ? 1 : nil\nif x.respond_to?(:upcase)\n  x.upcase\nend\ny = x&.to_s\ny.upcase\n";
        let (_interner, ast, readings) = readings(src);
        let mut upcase_calls = ast
            .iter()
            .filter(|(_, node)| matches!(node, Node::Call { method, .. } if method == "upcase"));
        let guarded = upcase_calls
            .next()
            .map(|(id, _)| id)
            .expect("guarded upcase");
        let unguarded = upcase_calls
            .next()
            .map(|(id, _)| id)
            .expect("safe-nav upcase");
        assert!(!readings.nil_receiver_arms.contains_key(&guarded));
        // The poison is per-local but flow-wide for x: y inherits it through
        // the safe-navigation assignment, so this row declines as well.
        assert!(!readings.nil_receiver_arms.contains_key(&unguarded));
    }

    #[test]
    fn immutable_predicates_survive_an_unrelated_scope_decline() {
        let src = "while c\nend\nif (1)\nend\ncb = nil\nif cb\n  noop\nend\nif cb\nend\n";
        let (interner, ast, readings) = readings(src);
        let ifs: Vec<NodeId> = ast
            .iter()
            .filter_map(|(id, node)| matches!(node, Node::If { .. }).then_some(id))
            .collect();
        assert_eq!(ifs.len(), 3);
        assert!(readings.always_truthy_types.contains_key(&ifs[0]));
        assert!(readings.always_truthy_types.contains_key(&ifs[2]));
        let ty = readings.always_truthy_types[&ifs[2]];
        assert!(matches!(interner.get(ty), Type::Constant(Scalar::Nil)));
    }

    #[test]
    fn conditional_parameter_rebind_does_not_invent_nil() {
        let src = "def f(nodes)\n  nodes = [nodes] unless nodes.kind_of? Array\n  nodes.inject(0)\nend\n";
        let (_interner, ast, readings) = readings(src);
        let inject = ast
            .iter()
            .find(|(_, node)| matches!(node, Node::Call { method, .. } if method == "inject"))
            .map(|(id, _)| id)
            .expect("inject call");
        assert!(!readings.nil_receiver_arms.contains_key(&inject));
    }

    #[test]
    fn hidden_predicate_write_does_not_fold_to_nil() {
        let src = "def f(xs)\n  unless (last = xs.pop)[1].equal?(self)\n    last = nil\n  end\n  if last\n    noop\n  end\nend\n";
        let (interner, ast, readings) = readings(src);
        let final_if = ast
            .iter()
            .filter_map(|(id, node)| matches!(node, Node::If { .. }).then_some(id))
            .last()
            .expect("final if");
        assert!(
            !readings
                .always_truthy_types
                .get(&final_if)
                .is_some_and(|ty| matches!(interner.get(*ty), Type::Constant(_)))
        );
    }

    #[test]
    fn writes_inside_an_unmodeled_begin_poison_its_interior() {
        let src = "def f\n  succeeded = false\n  begin\n    succeeded = true\n  ensure\n    if !succeeded\n      noop\n    end\n  end\nend\n";
        let (interner, ast, readings) = readings(src);
        let inner_if = ast
            .iter()
            .filter_map(|(id, node)| matches!(node, Node::If { .. }).then_some(id))
            .last()
            .expect("inner if");
        assert!(
            !readings
                .always_truthy_types
                .get(&inner_if)
                .is_some_and(|ty| matches!(interner.get(*ty), Type::Constant(_)))
        );
    }

    #[test]
    fn rescue_bound_names_are_writes_for_interior_poison() {
        let src = "def f\n  error = nil\n  begin\n    raise\n  rescue Exception => error\n  end\n  if error\n    noop\n  end\nend\n";
        let (interner, ast, readings) = readings(src);
        let final_if = ast
            .iter()
            .filter_map(|(id, node)| matches!(node, Node::If { .. }).then_some(id))
            .last()
            .expect("final if");
        assert!(
            !readings
                .always_truthy_types
                .get(&final_if)
                .is_some_and(|ty| matches!(interner.get(*ty), Type::Constant(_)))
        );
    }

    #[test]
    fn straight_line_method_bodies_are_recorded() {
        let src = "def fetch\n  s = String.new\n  x = s.byteslice(0, 2)\n  x.upcase\nend\n";
        let (_interner, ast, readings) = readings(src);
        let call = ast
            .iter()
            .find(|(_, node)| matches!(node, Node::Call { method, .. } if method == "upcase"))
            .map(|(id, _)| id)
            .expect("upcase call");
        assert_eq!(readings.nil_receiver_arms.get(&call), Some(&"String"));
    }

    #[test]
    fn always_truthy_drops_a_doubtful_predicate_and_keeps_a_proven_one() {
        // `Array(1).first` carries the `%a{implicitly-returns-nil}` mark, so
        // the reporting reader must not report the predicate as proof.
        let doubtful = "xs = Array(1)\nv = xs.first\nif v\n  noop\nend\n";
        let (_interner, ast, doubtful_readings) = readings(doubtful);
        let if_id = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::If { .. }).then_some(id))
            .expect("if");
        assert!(!doubtful_readings.always_truthy_types.contains_key(&if_id));

        let proven = "x = 1\nif x\n  noop\nend\n";
        let (_interner, ast, proven_readings) = readings(proven);
        let if_id = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::If { .. }).then_some(id))
            .expect("if");
        assert!(proven_readings.always_truthy_types.contains_key(&if_id));
    }
}
