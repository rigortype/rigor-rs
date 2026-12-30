//! `StatementEvaluator#returns_counted?` and `CalleeWriteCensus::Returns` —
//! the returned-parameter arm of the ADR-127 callee floor (#3660, issue
//! #2336): the local names a def's body may return, from its tail expression
//! and explicit `return`s outside lambdas and nested defs.

use std::collections::HashSet;

use rigor_parse::{LoweredAst, Node, NodeId};

/// A def's value counts as a write of a returned parameter except for
/// `initialize`, `[]=` and setters.
pub(crate) fn returns_counted(name: &str) -> bool {
    if name == "initialize" || name == "[]=" {
        return false;
    }
    let bytes = name.as_bytes();
    let setter = bytes.len() > 1
        && bytes[bytes.len() - 1] == b'='
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes[..bytes.len() - 1]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_');
    !setter
}

/// The local names `body` may return.
pub(crate) fn returned_local_names(ast: &LoweredAst, body: &[NodeId]) -> HashSet<String> {
    let mut out = HashSet::new();
    note_tail_locals(ast, body, &mut out);
    let mut stack: Vec<NodeId> = body.to_vec();
    while let Some(id) = stack.pop() {
        let node = ast.get(id);
        if matches!(
            node,
            Node::Definition { .. }
                | Node::ClassDef { .. }
                | Node::ModuleDef { .. }
                | Node::Lambda { .. }
        ) {
            continue;
        }
        if let Node::Return { values, .. } = node {
            if values.len() == 1 {
                note_returned_locals(ast, values[0], &mut out);
            }
        }
        for child in crate::frozen_local::child_nodes(ast, id) {
            stack.push(child);
        }
    }
    out
}

fn note_tail_locals(ast: &LoweredAst, body: &[NodeId], out: &mut HashSet<String>) {
    let Some(&last) = body.last() else {
        return;
    };
    match ast.get(last) {
        Node::Return { .. } => {}
        Node::Statements { body, .. } => note_tail_locals(ast, body, out),
        Node::BeginRescue { body, .. } if ast.is_paren_carrier(last) => {
            note_tail_locals(ast, body, out)
        }
        Node::If {
            then_body,
            else_body,
            ..
        } => {
            note_tail_locals(ast, then_body, out);
            note_tail_locals(ast, else_body, out);
        }
        Node::Case {
            branches, else_body, ..
        } => {
            for &branch in branches {
                match ast.get(branch) {
                    Node::When { body, .. } | Node::BeginRescue { body, .. } => {
                        note_tail_locals(ast, body, out)
                    }
                    _ => note_returned_locals(ast, branch, out),
                }
            }
            note_tail_locals(ast, else_body, out);
        }
        Node::BeginRescue {
            main_body,
            clauses,
            ..
        } => {
            note_tail_locals(ast, main_body, out);
            for clause in clauses {
                note_tail_locals(ast, &clause.body, out);
            }
        }
        _ => note_returned_locals(ast, last, out),
    }
}

fn note_returned_locals(ast: &LoweredAst, id: NodeId, out: &mut HashSet<String>) {
    match ast.get(id) {
        Node::LocalVariableRead { name, .. } => {
            out.insert(name.clone());
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => note_returned_locals(ast, *value, out),
        Node::Logical { left, right, .. } => {
            note_returned_locals(ast, *left, out);
            note_returned_locals(ast, *right, out);
        }
        Node::Statements { body, .. } if ast.is_paren_carrier(id) => {
            note_tail_locals(ast, body, out)
        }
        Node::BeginRescue { body, .. } if ast.is_paren_carrier(id) => {
            note_tail_locals(ast, body, out)
        }
        _ => {}
    }
}
