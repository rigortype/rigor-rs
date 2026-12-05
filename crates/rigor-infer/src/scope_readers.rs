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
use std::rc::Rc;

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::{Interner, Type, TypeId};

use crate::{
    Typer,
    evaluator::{
        LOOP_CONSUMERS_SWITCH_DEFAULT, evaluate_program_without_loop_shadow_for_consumers,
    },
    narrowing::type_of_in_scope,
};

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
                always_truthy_types.insert(id, ty);
            }
            Node::Call {
                receiver: Some(receiver),
                ..
            } => {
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
    }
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
}
