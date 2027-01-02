//! The reference's `ExitedArmLocals` and `ReentrantBranches` (upstream #3118 /
//! #4091): a local an exited branch arm alone binds is hoisted by Ruby's parser
//! and reads `nil` on the surviving path.
//!
//! - [`bind_env`] / [`bind_scope`] are `ExitedArmLocals.bind`: bind each name
//!   the exited arm writes at depth 0 and the continuation does not already
//!   know, to `nil` alone when the arm certainly exits
//!   ([`crate::exits::branch_certainly_exits`]) or `arm_type | nil` when its
//!   termination is only the `Bot` half of `branch_terminates?` (a `bot`-typed
//!   helper).
//! - [`own_names`] is `own_names`: writes at depth 0 outside blocks, lambdas
//!   and frames.
//! - [`clause_body`] is `clause_body`: the statements of a `when` / `in`
//!   clause (`in`'s lowered carrier holds the pattern first).
//! - [`scan_straight_branches`] is the lexical half of `ReentrantBranches`: a
//!   branch is straight only outside every loop, retrying `begin` and
//!   `redo`-holding block/lambda of its frame; a `def` / `class` / `module` /
//!   `class <<` body resets the region. The scan is primed per file in
//!   [`crate::reach_index::ReachIndex::build`], the port's per-AST index.

use std::collections::HashSet;
use std::rc::Rc;

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Algebra, Interner, Scalar, Type, TypeId};

use crate::{Scope, Typer, TypeEnv};

/// Whether `branch` (an `if` / `unless` / `case`) sits outside every loop,
/// retrying `begin` and `redo`-holding block of its frame. An unprimed AST is
/// never straight (the reference's `NONE` answer for an unseen source).
pub(crate) fn straight(t: &Typer<'_>, ast: &LoweredAst, branch: NodeId) -> bool {
    t.reach_index(ast).straight_branches.contains(&branch)
}

/// The lexical `ReentrantBranches.scan_root` over the lowered arena.
pub(crate) fn scan_straight_branches(ast: &LoweredAst) -> HashSet<NodeId> {
    let mut out = HashSet::new();
    let root = ast.root();
    if !matches!(ast.get(root), Node::Program { .. }) {
        return out;
    }
    let mut stack: Vec<(NodeId, bool)> = vec![(root, false)];
    while let Some((id, looping)) = stack.pop() {
        let node = ast.get(id);
        let looping = region_state(ast, node, looping);
        if !looping && matches!(node, Node::If { .. } | Node::Case { .. }) {
            out.insert(id);
        }
        push_children(node, &mut |child| stack.push((child, looping)));
    }
    out
}

fn region_state(ast: &LoweredAst, node: &Node, looping: bool) -> bool {
    match node {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => false,
        Node::Loop { .. } => true,
        Node::BeginRescue { clauses, .. } if !clauses.is_empty() => {
            let retries = clauses.iter().any(|clause| {
                clause
                    .body
                    .iter()
                    .copied()
                    .chain(clause.exceptions.iter().copied())
                    .any(|child| contains_jump(ast, child, JumpKind::Retry))
            });
            retries || looping
        }
        Node::Lambda { body, .. } => {
            contains_jump_body(ast, body, JumpKind::Redo) || looping
        }
        Node::Call {
            block_span: Some(_),
            block_body,
            ..
        } => contains_jump_body(ast, block_body, JumpKind::Redo) || looping,
        _ => looping,
    }
}

fn contains_jump(ast: &LoweredAst, root: NodeId, want: JumpKind) -> bool {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let node = ast.get(id);
        if matches!(
            node,
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }
        ) {
            continue;
        }
        if is_jump(node, want) {
            return true;
        }
        push_children(node, &mut |child| stack.push(child));
    }
    false
}

fn contains_jump_body(ast: &LoweredAst, body: &[NodeId], want: JumpKind) -> bool {
    body.iter()
        .copied()
        .any(|child| contains_jump(ast, child, want))
}

fn is_jump(node: &Node, want: JumpKind) -> bool {
    match node {
        Node::Statements {
            kind: StatementsKind::Jump(kind),
            ..
        } => *kind == want,
        Node::Other {
            jump: Some(kind), ..
        } => *kind == want,
        _ => false,
    }
}

/// The names `arm` writes at depth 0, outside any nested block, lambda or
/// frame body (`ExitedArmLocals.own_names`).
pub(crate) fn own_names(ast: &LoweredAst, arm: &[NodeId]) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut stack: Vec<NodeId> = arm.to_vec();
    while let Some(id) = stack.pop() {
        let node = ast.get(id);
        match node {
            Node::Definition { .. }
            | Node::ClassDef { .. }
            | Node::ModuleDef { .. }
            | Node::Lambda { .. } => {}
            Node::Call {
                receiver,
                args,
                block_body,
                block_span,
                ..
            } => {
                if let Some(receiver) = receiver {
                    stack.push(*receiver);
                }
                stack.extend(args.iter().copied());
                if block_span.is_none() {
                    // A `&expr` block-pass is a BlockArgumentNode, which the
                    // reference's walk descends; a literal block is a Prism
                    // BlockNode, which own_names skips whole.
                    stack.extend(block_body.iter().copied());
                }
            }
            Node::LocalVariableWrite { name, value, .. }
            | Node::LocalVariableOpWrite { name, value, .. } => {
                names.insert(name.clone());
                stack.push(*value);
            }
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                for (name, _) in targets.bound_names() {
                    names.insert(name);
                }
                stack.push(*value);
                stack.extend(target_exprs.iter().copied());
            }
            Node::Loop {
                predicate,
                body,
                index,
                ..
            } => {
                for (name, _) in index {
                    names.insert(name.clone());
                }
                if let Some(predicate) = predicate {
                    stack.push(*predicate);
                }
                stack.extend(body.iter().copied());
            }
            Node::BeginRescue { body, clauses, .. } => {
                for clause in clauses {
                    if let Some(name) = &clause.bound_name {
                        names.insert(name.clone());
                    }
                }
                stack.extend(body.iter().copied());
            }
            Node::UnmodeledWrite { names: bound, ivar_write, .. } => {
                for name in bound {
                    names.insert(name.clone());
                }
                if let Some(write) = ivar_write {
                    stack.push(write.value);
                }
            }
            _ => push_children(node, &mut |child| stack.push(child)),
        }
    }
    names
}

/// The body a `case` clause's exit is read from: a `when` / `in` clause's
/// statements (`in`'s lowered carrier holds the pattern first).
pub(crate) fn clause_body<'a>(ast: &'a LoweredAst, arm: NodeId) -> &'a [NodeId] {
    match ast.get(arm) {
        Node::When { body, .. } => body.as_slice(),
        Node::BeginRescue { body, .. } => body.get(1..).unwrap_or(&[]),
        _ => &[],
    }
}

/// `ExitedArmLocals.bind` onto the flat check env: names the exited arm's
/// `exited` env bound that the continuation does not know and that the arm
/// writes at depth 0. Only a straight branch binds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_env(
    t: &Typer<'_>,
    ast: &LoweredAst,
    branch: NodeId,
    arm: &[NodeId],
    continuation: &mut TypeEnv,
    exited: &TypeEnv,
    certain: bool,
    interner: &mut Interner,
) {
    if !straight(t, ast, branch) {
        return;
    }
    let own = own_names(ast, arm);
    if own.is_empty() {
        return;
    }
    let mut names: Vec<String> = own.into_iter().collect();
    names.sort();
    let nil = interner.nil();
    for name in names {
        if continuation.contains_key(name.as_str()) {
            continue;
        }
        let Some(&ty) = exited.get(name.as_str()) else {
            continue;
        };
        let bound = if certain {
            nil
        } else {
            Algebra::join(interner, ty, nil)
        };
        continuation.insert(Rc::from(name.as_str()), bound);
    }
}

/// `ExitedArmLocals.bind` onto an evaluator [`Scope`]. Returns the rebound
/// scope and the names newly bound (for the def-body nil splice).
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_scope(
    t: &Typer<'_>,
    ast: &LoweredAst,
    branch: NodeId,
    arm: &[NodeId],
    continuation: &Scope,
    exited: &Scope,
    certain: bool,
    interner: &mut Interner,
) -> (Scope, Vec<String>) {
    if !straight(t, ast, branch) {
        return (continuation.clone(), Vec::new());
    }
    let own = own_names(ast, arm);
    if own.is_empty() {
        return (continuation.clone(), Vec::new());
    }
    let mut entries = exited.local_entries();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let nil = interner.nil();
    let mut result = continuation.clone();
    let mut bound = Vec::new();
    for (name, ty) in entries {
        if !own.contains(&name) || result.local(&name).is_some() {
            continue;
        }
        let new_ty = if certain {
            nil
        } else {
            Algebra::join(interner, ty, nil)
        };
        result = result.with_local(&name, new_ty);
        bound.push(name);
    }
    (result, bound)
}

/// Whether `ty` is `nil` or a union carrying `nil` — the shape an exited-arm
/// binding gives a hoisted local.
pub(crate) fn is_nil_or_nil_union(interner: &Interner, ty: TypeId) -> bool {
    match interner.get(ty) {
        Type::Constant(Scalar::Nil) => true,
        Type::Union(members) => members.iter().any(|&member| {
            matches!(interner.get(member), Type::Constant(Scalar::Nil))
        }),
        _ => false,
    }
}

fn push_children(node: &Node, out: &mut impl FnMut(NodeId)) {
    match node {
        Node::Program { body, .. }
        | Node::Statements { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. } => {
            for &child in body {
                out(child);
            }
        }
        Node::Definition {
            singleton_operand,
            receiver_expr,
            param_defaults,
            body,
            ..
        } => {
            for child in singleton_operand
                .iter()
                .chain(receiver_expr.iter())
                .chain(param_defaults.iter())
                .chain(body.iter())
                .copied()
            {
                out(child);
            }
        }
        Node::Lambda {
            body,
            param_defaults,
            ..
        } => {
            for child in param_defaults.iter().chain(body.iter()).copied() {
                out(child);
            }
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => out(*value),
        Node::MultiWrite {
            value,
            target_exprs,
            ..
        } => {
            out(*value);
            for &child in target_exprs {
                out(child);
            }
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            if let Some(receiver) = receiver {
                out(*receiver);
            }
            for &child in indices {
                out(child);
            }
            out(*value);
        }
        Node::AttrWrite {
            receiver, value, ..
        } => {
            if let Some(receiver) = receiver {
                out(*receiver);
            }
            out(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            for &child in parts {
                out(child);
            }
        }
        Node::Call {
            receiver,
            args,
            block_body,
            block_param_defaults,
            ..
        } => {
            if let Some(receiver) = receiver {
                out(*receiver);
            }
            for &child in args {
                out(child);
            }
            for &child in block_body {
                out(child);
            }
            for &child in block_param_defaults {
                out(child);
            }
        }
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            out(*predicate);
            for &child in then_body {
                out(child);
            }
            for &child in else_body {
                out(child);
            }
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            if let Some(predicate) = predicate {
                out(*predicate);
            }
            for &child in branches {
                out(child);
            }
            for &child in else_body {
                out(child);
            }
        }
        Node::When {
            conditions, body, ..
        } => {
            for &child in conditions {
                out(child);
            }
            for &child in body {
                out(child);
            }
        }
        Node::Loop {
            predicate, body, ..
        } => {
            if let Some(predicate) = predicate {
                out(*predicate);
            }
            for &child in body {
                out(child);
            }
        }
        Node::BeginRescue { body, .. } => {
            for &child in body {
                out(child);
            }
        }
        Node::Logical { left, right, .. } => {
            out(*left);
            out(*right);
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            for &child in elements {
                out(child);
            }
        }
        Node::Range { left, right, .. } => {
            if let Some(left) = left {
                out(*left);
            }
            if let Some(right) = right {
                out(*right);
            }
        }
        Node::Return { values, .. } => {
            for &child in values {
                out(child);
            }
        }
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => out(write.value),
        Node::Alias {
            new_name, old_name, ..
        } => {
            out(*new_name);
            out(*old_name);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceIndex;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    fn fixture(src: &str) -> (CoreIndex, SourceIndex, LoweredAst) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        (index, source, ast)
    }

    fn first_id(ast: &LoweredAst, pred: impl Fn(&Node) -> bool) -> NodeId {
        ast.iter()
            .find_map(|(id, node)| pred(node).then_some(id))
            .expect("matching node")
    }

    fn nil_member(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Constant(Scalar::Nil) => true,
            Type::Union(members) => members
                .iter()
                .any(|&m| matches!(interner.get(m), Type::Constant(Scalar::Nil))),
            _ => false,
        }
    }

    #[test]
    fn own_names_collects_depth_zero_writes_only() {
        let (_index, _source, ast) = fixture(
            "if c\n  a = 1\n  b += 2\n  d, e = 1, 2\n  [1].each { |x| f = x }\n  -> { g = 1 }\n  def h = (i = 1)\n  raise\nend\n",
        );
        let then_body = ast
            .iter()
            .find_map(|(_, node)| match node {
                Node::If { then_body, .. } => Some(then_body.clone()),
                _ => None,
            })
            .expect("if");
        let names = own_names(&ast, &then_body);
        for expected in ["a", "b", "d", "e"] {
            assert!(names.contains(expected), "missing {expected}: {names:?}");
        }
        for excluded in ["f", "g", "i", "x"] {
            assert!(!names.contains(excluded), "unexpected {excluded}: {names:?}");
        }
    }

    #[test]
    fn clause_body_returns_when_and_in_statements() {
        let (_index, _source, ast) = fixture("case k\nwhen 1 then a = 1\nend\n");
        let when_id = first_id(&ast, |n| matches!(n, Node::When { .. }));
        let when_body = clause_body(&ast, when_id);
        assert!(when_body.iter().any(|&id| {
            matches!(ast.get(id), Node::LocalVariableWrite { name, .. } if name == "a")
        }));
        let (_index, _source, ast) = fixture("case k\nin 2 then b = 2\nend\n");
        let in_id = first_id(&ast, |n| matches!(n, Node::BeginRescue { .. }));
        let in_body = clause_body(&ast, in_id);
        assert!(in_body.iter().any(|&id| {
            matches!(ast.get(id), Node::LocalVariableWrite { name, .. } if name == "b")
        }));
    }

    #[test]
    fn straight_branches_skip_reentrant_regions_and_reset_at_frames() {
        for (src, expected) in [
            ("if c\n  1\nend\n", true),
            ("case k\nwhen 1 then 1\nend\n", true),
            ("while c\n  if d\n    1\n  end\nend\n", false),
            ("[1].each do\n  if d\n    1\n  end\nend\n", true),
            ("[1].each do\n  if d\n    1\n  end\n  redo\nend\n", false),
            ("-> do\n  if d\n    1\n  end\n  redo\nend\n", false),
            (
                "begin\n  if d\n    1\n  end\nrescue\n  retry\nend\n",
                false,
            ),
            (
                "while c\n  def f\n    if d\n      1\n    end\n  end\nend\n",
                true,
            ),
            (
                "while c\n  class K\n    if d\n      1\n    end\n  end\nend\n",
                true,
            ),
        ] {
            let (_index, _source, ast) = fixture(src);
            let branch = first_id(&ast, |n| matches!(n, Node::If { .. } | Node::Case { .. }));
            let set = scan_straight_branches(&ast);
            assert_eq!(set.contains(&branch), expected, "{src:?}");
        }
    }

    #[test]
    fn top_level_if_binds_nil_or_union() {
        for (src, union) in [
            (
                "if c then y = 1; raise \"x\" else z = 2 end\ny.succ\n",
                false,
            ),
            (
                "if c then y = 1; raise \"x\" end\ny.succ\n",
                false,
            ),
            (
                "def bot = raise \"x\"\nif c then y = 1; bot end\ny.succ\n",
                true,
            ),
        ] {
            let (index, source, ast) = fixture(src);
            let typer = Typer::with_source(&index, &source);
            let mut interner = Interner::new();
            let env = typer.build_toplevel_check_env(&ast, &mut interner);
            let ty = env.get("y").copied().expect("y bound");
            assert!(nil_member(&interner, ty), "{src:?}: {ty:?}");
            assert_eq!(
                matches!(interner.get(ty), Type::Union(_)),
                union,
                "{src:?}: {:?}",
                interner_debug(&interner, ty)
            );
        }
    }

    fn interner_debug(interner: &Interner, ty: TypeId) -> String {
        format!("{:?}", interner.get(ty))
    }

    #[test]
    fn top_level_case_binds_exited_clause_locals() {
        for src in [
            "k = rand\ncase k\nwhen 1 then q = \"a\"; raise \"x\"\nwhen 2 then r = 2\nend\nq.upcase\n",
            "k = rand\ncase k\nin 1 then q = \"a\"; raise \"x\"\nin 2 then r = 2\nend\nq.upcase\n",
        ] {
            let (index, source, ast) = fixture(src);
            let typer = Typer::with_source(&index, &source);
            let mut interner = Interner::new();
            let env = typer.build_toplevel_check_env(&ast, &mut interner);
            let ty = env.get("q").copied().expect("q bound");
            assert!(
                matches!(interner.get(ty), Type::Constant(Scalar::Nil)),
                "{src:?}: {:?}",
                interner.get(ty)
            );
        }
    }

    #[test]
    fn continuation_binding_wins_and_reentrant_branch_does_not_bind() {
        for src in [
            "if c then y = 1; raise else y = \"s\" end\ny.upcase\n",
            "[1].each do\n  if c then y = 1; raise \"x\" else z = 2 end\n  y.succ\n  redo if q\nend\n",
        ] {
            let (index, source, ast) = fixture(src);
            let typer = Typer::with_source(&index, &source);
            let mut interner = Interner::new();
            let env = typer.build_toplevel_check_env(&ast, &mut interner);
            assert!(
                env.get("y").is_none_or(|&ty| !matches!(interner.get(ty), Type::Constant(Scalar::Nil))),
                "{src:?}: {:?}",
                env.get("y").map(|&ty| interner.get(ty).clone())
            );
        }
    }
}
