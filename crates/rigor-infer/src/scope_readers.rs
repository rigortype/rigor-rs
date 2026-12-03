//! Production readers of the ADR-0047 Scope table (S6).
//!
//! This module is intentionally small: it evaluates the file once, then
//! derives only the evidence shapes `flow.always-truthy-condition` and
//! `call.possible-nil-receiver` already consume. It is not a second flow
//! analysis. In particular, it never reads the legacy flow/nilable envs.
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

use std::collections::HashMap;

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::{Interner, Type, TypeId};

use crate::{Typer, evaluator::evaluate_program, narrowing::type_of_in_scope};

/// Compile-time owner of the S6 switch. Unlike the dark S2b exit-evaluator
/// switch, this one is default-on: the legacy walkers remain in the tree for
/// comparison and bisection, but production readers must not consult them
/// while this is `true`.
pub const SCOPE_READERS_SWITCH_DEFAULT: bool = true;

/// The two snapshot tables production rules consume. Both are keyed exactly
/// like their legacy predecessors: always-truthy by the `if`/`unless` node,
/// possible-nil by the callsite node.
pub struct ScopeReadings {
    pub always_truthy_types: HashMap<NodeId, TypeId>,
    pub nil_receiver_arms: HashMap<NodeId, &'static str>,
}

/// Evaluate `ast` once and read the S4/S5 scope table for the two switched
/// rules.
pub fn scope_readings(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> ScopeReadings {
    let evaluation = evaluate_program(ast, typer, interner);
    let mut always_truthy_types = HashMap::new();
    let mut nil_receiver_arms = HashMap::new();

    for (id, node) in ast.iter() {
        match node {
            Node::If { predicate, .. } => {
                if lexically_in_iterated_or_deferred(ast, *predicate) {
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
                always_truthy_types.insert(id, ty);
            }
            Node::Call {
                receiver: Some(receiver),
                ..
            } => {
                let Node::LocalVariableRead { name, .. } = ast.get(*receiver) else {
                    continue;
                };
                let Some(scope) = evaluation
                    .table
                    .get(id)
                    .or_else(|| evaluation.table.get(*receiver))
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
                let Some(class_name) = typer.index.class_name_of(interner, non_nil) else {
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
    }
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
    ) {
        return false;
    }
    match ast.get(transparent_single(ast, predicate)) {
        Node::LocalVariableRead { name, .. } => !scope.local_declined(name),
        shaped => scope_independent_immutable(ast, shaped),
    }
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

/// The same syntactic exclusion the legacy always-truthy walker applied:
/// predicates inside a loop body or a block/lambda body are not read as
/// straight-line scope facts. This is a reachability envelope only, not flow
/// evidence; copying it here keeps the rule's ownership of the gate explicit.
fn lexically_in_iterated_or_deferred(ast: &LoweredAst, id: NodeId) -> bool {
    let (start, _) = ast.get(id).span();
    ast.iterated_body_spans()
        .iter()
        .any(|&(s, e)| s < start && start < e)
        || ast.iter().any(|(_, n)| match n {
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
    fn unsupported_narrowing_poisons_only_the_relevant_local() {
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
}
