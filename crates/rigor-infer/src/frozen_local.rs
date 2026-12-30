//! `Inference::FrozenLocal` (upstream #3660) — the frozen proof for a local.
//!
//! The proof reads the whole frame body, not the flow: it holds only when
//! every write of the name in the frame is a plain assignment of a frozen
//! value expression. Any other binder declines it (a parameter of the frame or
//! of a block or lambda in it, a compound or multiple assignment, a `for`,
//! `rescue` or pattern target).
//!
//! [`proof`] answers [`DEEP`] when nothing reachable from the object can
//! change (a frozen String, or a frozen container each of whose elements is
//! itself deep), [`SHALLOW`] for a frozen container holding something that
//! can, and `None` when the local is not proven frozen.

use rigor_parse::{LoweredAst, Node, NodeId};

use crate::Scope;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Grade {
    Deep,
    Shallow,
}

pub(crate) const DEEP: Grade = Grade::Deep;
pub(crate) const SHALLOW: Grade = Grade::Shallow;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Unwritten,
    Frozen(Grade),
    Declined,
}

/// `FrozenLocal.proof`: the frozen grade of the local `name` of the frame
/// `scope` runs in, or `None`.
pub(crate) fn proof(ast: &LoweredAst, scope: &Scope, name: &str) -> Option<Grade> {
    let frame = scope.match_frame()?;
    if frame.parameter_names().iter().any(|p| p == name) {
        return None;
    }
    let mut state = State::Unwritten;
    for &stmt in frame.body() {
        state = written_grade(ast, stmt, name, state);
        if state == State::Declined {
            return None;
        }
    }
    match state {
        State::Frozen(grade) => Some(grade),
        _ => None,
    }
}

fn weaker(left: State, right: Option<Grade>) -> State {
    match left {
        State::Unwritten => match right {
            Some(g) => State::Frozen(g),
            None => State::Declined,
        },
        State::Frozen(_) | State::Declined => match right {
            None => State::Declined,
            Some(g) => match (left, g) {
                (State::Frozen(DEEP), DEEP) => State::Frozen(DEEP),
                _ => State::Frozen(SHALLOW),
            },
        },
    }
}

/// `FrozenLocal.written_grade`: the weakest grade over every write of `name`
/// under `node`, starting from `grade`; `Declined` as soon as one binder is
/// not a frozen value expression. A nested method or class body is read too,
/// though its locals are its own: a same-named local there can only weaken or
/// decline the proof.
fn written_grade(ast: &LoweredAst, id: NodeId, name: &str, state: State) -> State {
    let mut state = state;
    let node = ast.get(id);
    match node {
        Node::LocalVariableWrite { name: written, value, .. } if written == name => {
            state = weaker(state, value_grade(ast, *value));
            if state == State::Declined {
                return State::Declined;
            }
        }
        Node::LocalVariableOpWrite { name: written, .. } if written == name => {
            return State::Declined;
        }
        Node::MultiWrite { targets, .. }
            if targets.bound_names().iter().any(|(b, _)| b == name) =>
        {
            return State::Declined;
        }
        Node::Loop {
            index, index_target, ..
        } => {
            let target_binds = index_target.as_ref().is_some_and(|t| {
                let mut names = Vec::new();
                t.collect_bound_names(&mut names);
                names.iter().any(|(b, _)| b == name)
            });
            if index.iter().any(|(n, _)| n == name) || target_binds {
                return State::Declined;
            }
        }
        Node::BeginRescue { clauses, .. } => {
            if clauses
                .iter()
                .any(|c| c.bound_name.as_deref() == Some(name))
            {
                return State::Declined;
            }
        }
        Node::UnmodeledWrite { names, .. } if names.iter().any(|n| n == name) => {
            return State::Declined;
        }
        Node::Call {
            block_locals,
            block_span,
            ..
        } if block_span.is_some() && block_locals.iter().any(|n| n == name) => {
            return State::Declined;
        }
        Node::Lambda { locals, .. } if locals.iter().any(|n| n == name) => {
            return State::Declined;
        }
        _ => {}
    }
    for child in child_nodes(ast, id) {
        state = written_grade(ast, child, name, state);
        if state == State::Declined {
            return State::Declined;
        }
    }
    state
}

/// All children `FrozenLocal.written_grade` walks — the evaluator's child set
/// plus the default expressions / receiver expressions / rescue exceptions it
/// leaves out.
pub(crate) fn child_nodes(ast: &LoweredAst, id: NodeId) -> Vec<NodeId> {
    let node = ast.get(id);
    let mut out = crate::evaluator::children_of(node);
    match node {
        Node::Call {
            block_param_defaults,
            ..
        } => out.extend(block_param_defaults.iter().copied()),
        Node::Definition {
            receiver_expr,
            param_defaults,
            ..
        } => {
            out.extend(receiver_expr.iter().copied());
            out.extend(param_defaults.iter().copied());
        }
        Node::Lambda { param_defaults, .. } => out.extend(param_defaults.iter().copied()),
        Node::ClassDef { superclass_expr, .. } => out.extend(superclass_expr.iter().copied()),
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                out.extend(clause.exceptions.iter().copied());
            }
        }
        _ => {}
    }
    out
}

/// `FrozenLocal.value_grade`: the grade of one value expression, or `None`
/// when it is not proven frozen.
fn value_grade(ast: &LoweredAst, id: NodeId) -> Option<Grade> {
    match ast.get(id) {
        Node::SymbolLit { .. }
        | Node::IntegerLit { .. }
        | Node::FloatLit { .. }
        | Node::RationalLit { .. }
        | Node::ImaginaryLit { .. }
        | Node::NilLit { .. }
        | Node::TrueLit { .. }
        | Node::FalseLit { .. } => Some(DEEP),
        Node::StringLit { frozen, .. } => (*frozen).then_some(DEEP),
        Node::Call { .. } => frozen_call_grade(ast, id),
        Node::If {
            then_body,
            else_body,
            ..
        } => branch_grade(ast, then_body, else_body),
        Node::Logical {
            left, right, is_and, ..
        } => {
            if *is_and {
                // `a && b` answers `b`, or `a` where it is `nil` or `false`.
                value_grade(ast, *right)
            } else {
                both_grade(ast, *left, *right)
            }
        }
        Node::BeginRescue { body, .. }
            if ast.is_paren_carrier(id) || ast.is_else_carrier(id) =>
        {
            last_grade(ast, body)
        }
        Node::Statements { body, .. } if ast.is_paren_carrier(id) => last_grade(ast, body),
        _ => None,
    }
}

/// `FrozenLocal.frozen_call_grade`: `.freeze` on a fresh literal: a String
/// (interpolated or not) is deep, an Array or Hash as deep as its elements.
fn frozen_call_grade(ast: &LoweredAst, id: NodeId) -> Option<Grade> {
    let Node::Call {
        receiver,
        method,
        args,
        has_block,
        ..
    } = ast.get(id)
    else {
        return None;
    };
    if method != "freeze" || !args.is_empty() || *has_block {
        return None;
    }
    match ast.get((*receiver)?) {
        Node::StringLit { .. } | Node::InterpolatedString { .. } => Some(DEEP),
        Node::ArrayLit { elements, .. } => Some(elements_grade(ast, elements)),
        Node::HashLit {
            elements,
            all_assoc,
            keyword: false,
            ..
        } => Some(pairs_grade(ast, elements, *all_assoc)),
        _ => None,
    }
}

fn elements_grade(ast: &LoweredAst, elements: &[NodeId]) -> Grade {
    if elements
        .iter()
        .all(|&e| value_grade(ast, e) == Some(DEEP))
    {
        DEEP
    } else {
        SHALLOW
    }
}

fn pairs_grade(ast: &LoweredAst, elements: &[NodeId], all_assoc: bool) -> Grade {
    if !all_assoc || elements.len() % 2 != 0 {
        return SHALLOW;
    }
    if elements
        .chunks(2)
        .all(|pair| pair.len() == 2 && value_grade(ast, pair[1]) == Some(DEEP))
    {
        DEEP
    } else {
        SHALLOW
    }
}

/// `FrozenLocal.branch_grade`: every arm must be frozen, and a missing arm
/// answers `nil`, which is.
fn branch_grade(ast: &LoweredAst, then_body: &[NodeId], else_body: &[NodeId]) -> Option<Grade> {
    let left = last_grade(ast, then_body);
    if else_body.is_empty() {
        return left;
    }
    let right = last_grade(ast, else_body);
    both_grade_of(left, right)
}

fn both_grade(ast: &LoweredAst, left: NodeId, right: NodeId) -> Option<Grade> {
    both_grade_of(value_grade(ast, left), value_grade(ast, right))
}

fn both_grade_of(left: Option<Grade>, right: Option<Grade>) -> Option<Grade> {
    match (left, right) {
        (Some(DEEP), Some(DEEP)) => Some(DEEP),
        (Some(_), Some(_)) => Some(SHALLOW),
        _ => None,
    }
}

/// `FrozenLocal.last_grade`: the grade of a statement list's value: its last
/// statement, or `DEEP` for an empty one.
fn last_grade(ast: &LoweredAst, body: &[NodeId]) -> Option<Grade> {
    match body.last() {
        None => Some(DEEP),
        Some(&last) => value_grade(ast, last),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_parse::{lower, parse};
    use rigor_types::Interner;

    use crate::match_rebinding::MatchFrame;

    fn proof_in(src: &str, name: &str) -> Option<Grade> {
        let ast = lower(&parse(src.as_bytes()));
        let (body, params) = if let Some((_, Node::Definition { body, param_names, .. })) =
            ast.iter().find(|(_, n)| matches!(n, Node::Definition { .. }))
        {
            (body.clone(), param_names.clone())
        } else if let Node::Program { body, .. } = ast.get(ast.root()) {
            (body.clone(), Vec::new())
        } else {
            return None;
        };
        let mut interner = Interner::new();
        let frame = MatchFrame::new_with_parameters(body, Vec::new(), params);
        let scope = Scope::new(&mut interner).with_match_frame(frame);
        proof(&ast, &scope, name)
    }

    fn assert_grade(src: &str, name: &str, expect: Option<Grade>) {
        assert_eq!(proof_in(src, name), expect, "src={src}");
    }

    #[test]
    fn frozen_local_literals_and_calls() {
        assert_grade("# frozen_string_literal: true\ns = \"lit\"\n", "s", Some(DEEP));
        assert_grade("s = \"lit\"\n", "s", None);
        assert_grade("s = +\"lit\"\n", "s", None);
        assert_grade("s = \"a#{1}\"\n", "s", None);
        assert_grade("s = String.new\n", "s", None);
        assert_grade("s = \"lit\".freeze\n", "s", Some(DEEP));
        assert_grade("s = \"a#{1}\".freeze\n", "s", Some(DEEP));
        assert_grade("s = \"lit\".dup\n", "s", None);
        assert_grade("s = 1\n", "s", Some(DEEP));
        assert_grade("s = :sym\n", "s", Some(DEEP));
        assert_grade("s = nil\n", "s", Some(DEEP));
        assert_grade("s = true\n", "s", Some(DEEP));
        assert_grade("s = false\n", "s", Some(DEEP));
        assert_grade("s = 1.5\n", "s", Some(DEEP));
        // `.freeze` on a container is as deep as its elements.
        assert_grade("s = [1, :a].freeze\n", "s", Some(DEEP));
        assert_grade("s = [\"a\"].freeze\n", "s", Some(SHALLOW));
        assert_grade("# frozen_string_literal: true\ns = [\"a\"].freeze\n", "s", Some(DEEP));
        assert_grade("s = { a: 1 }.freeze\n", "s", Some(DEEP));
        assert_grade("s = { a: \"v\" }.freeze\n", "s", Some(SHALLOW));
        assert_grade("s = [*y].freeze\n", "s", Some(SHALLOW));
    }

    #[test]
    fn frozen_local_branches_logical_and_parens() {
        assert_grade("s = if c\n  \"a\".freeze\nelse\n  \"b\".freeze\nend\n", "s", Some(DEEP));
        assert_grade("s = if c\n  \"a\".freeze\nend\n", "s", Some(DEEP));
        assert_grade("s = if c\n  \"a\".freeze\nelse\n  +\"b\"\nend\n", "s", None);
        assert_grade("s = unless c\n  1\nelse\n  :a\nend\n", "s", Some(DEEP));
        assert_grade("s = false || \"a\".freeze\n", "s", Some(DEEP));
        assert_grade("s = true || \"a\".freeze\n", "s", Some(DEEP));
        assert_grade("s = true && \"a\".freeze\n", "s", Some(DEEP));
        assert_grade("s = \"a\".freeze && +\"b\"\n", "s", None);
        assert_grade("s = (\"a\".freeze)\n", "s", Some(DEEP));
        assert_grade("s = (1; \"a\".freeze)\n", "s", Some(DEEP));
    }

    #[test]
    fn frozen_local_declines_other_binders_and_frame_parameters() {
        assert_grade("s = \"a\".freeze\ns = +\"b\"\n", "s", None);
        assert_grade("s = \"a\".freeze\ns += \"b\"\n", "s", None);
        assert_grade("s = \"a\".freeze\ns ||= \"b\"\n", "s", None);
        assert_grade("a, s = 1, \"a\".freeze\n", "s", None);
        assert_grade("s = \"a\".freeze\n[1].each { |s| s }\n", "s", None);
        assert_grade("s = \"a\".freeze\n[1].each { |y| s = +\"b\" }\n", "s", None);
        assert_grade("s = \"a\".freeze\nfor s in []\nend\n", "s", None);
        assert_grade("s = \"a\".freeze\nbegin\nrescue => s\nend\n", "s", None);
        assert_grade("def f(s)\n  s = \"a\".freeze\nend\n", "s", None);
        assert_grade(
            "def f\n  s = \"a\".freeze\n  def g\n    s = +\"b\"\n  end\nend\n",
            "s",
            None,
        );
        assert_grade("s = \"a\".freeze\ns = [1].freeze\n", "s", Some(DEEP));
        assert_grade("s = \"a\".freeze\ns = [+ \"a\"].freeze\n", "s", Some(SHALLOW));
    }

    #[test]
    fn frozen_local_without_frame_declines() {
        let ast = lower(&parse(b"s = \"lit\".freeze\n"));
        let mut interner = Interner::new();
        let scope = Scope::new(&mut interner);
        assert_eq!(proof(&ast, &scope, "s"), None);
    }
}
