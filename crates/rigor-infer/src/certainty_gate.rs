//! Port of `Rigor::Inference::CertaintyGate` at the v0.5.1 shape
//! (`reference/rigor/lib/rigor/inference/certainty_gate.rb`): the one gate a
//! certainty reader asks, with a required `declines_on` choice.
//!
//! - `Carrier` (`:carrier`): a typing reader declines where the value may be
//!   the carrier itself (precise or copied); `DERIVED` keeps the type's
//!   verdict until miss agreement.
//! - `AnyDoubt` (`:any_doubt`): a reporting reader declines on every doubt.
//!
//! There is no default for `declines_on`; an unknown spelling is an error.

use rigor_parse::{LoweredAst, Node, NodeId, OpWriteKind, StatementsKind};
use rigor_types::{Interner, Type, TypeId};

use crate::{
    optimistic_origin::{self, OptimisticCause},
    Scope, Typer,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeclinesOn {
    Carrier,
    AnyDoubt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UnknownDeclinesOn;

impl DeclinesOn {
    /// Parse the reference symbol spelling. Unknown names are an error, as the
    /// Ruby gate's `else raise ArgumentError` arm.
    pub(crate) fn parse(name: &str) -> Result<Self, UnknownDeclinesOn> {
        match name {
            "carrier" => Ok(Self::Carrier),
            "any_doubt" => Ok(Self::AnyDoubt),
            _ => Err(UnknownDeclinesOn),
        }
    }
}

/// `CertaintyGate.truthiness`: the truthiness `ty` proves for `node` under
/// `scope`, or `None` when the type proves none or a doubt stops the reader.
pub(crate) fn truthiness(
    ast: &LoweredAst,
    node: NodeId,
    ty: TypeId,
    scope: &Scope,
    declines_on: DeclinesOn,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Option<bool> {
    let verdict = typer.predicate_certainty(ty, interner);
    verdict.filter(|_| !doubtful(ast, node, scope, declines_on, typer, interner))
}

/// `CertaintyGate.doubtful?`: whether a doubt on `node` stops a verdict read
/// off its type.
pub(crate) fn doubtful(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    declines_on: DeclinesOn,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> bool {
    match declines_on {
        DeclinesOn::Carrier => {
            optimistic_origin::typing_cause(ast, node, scope, typer, interner).is_some()
        }
        DeclinesOn::AnyDoubt => {
            optimistic_origin::resolve(ast, node, scope, typer, interner).is_some()
        }
    }
}

/// `CertaintyGate.old_value_proven?`: whether the old value of an `||=` /
/// `&&=` carries no doubt, so its type may decide which operand the write
/// answers. Only a local or instance variable has a mark table.
pub(crate) fn old_value_proven(
    ast: &LoweredAst,
    write: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> bool {
    match ast.get(write) {
        Node::LocalVariableOpWrite { name, op, .. } => match op {
            OpWriteKind::Or => scope.optimistic_local(name).is_none(),
            OpWriteKind::And => {
                !doubtful(ast, write, scope, DeclinesOn::AnyDoubt, typer, interner)
            }
            OpWriteKind::Operator(_) => false,
        },
        Node::UnmodeledWrite {
            ivar_write: Some(w),
            ..
        } if w.name.starts_with('@') && !w.name.starts_with("@@") => match w.op {
            OpWriteKind::Or => scope.optimistic_ivar(&w.name).is_none(),
            OpWriteKind::And => {
                !doubtful(ast, write, scope, DeclinesOn::AnyDoubt, typer, interner)
            }
            OpWriteKind::Operator(_) => false,
        },
        _ => false,
    }
}

/// Which operand of a dead-operand `&&` / `||` supplies the value
/// (`StatementEvaluator#operand_side_by_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeadOperandSide {
    Left,
    Right,
}

/// `StatementEvaluator#operand_side_by_type`: the operand the LEFT type alone
/// proves supplies the value, or `None` when both may.
pub(crate) fn operand_side_by_type(
    is_and: bool,
    left_type: TypeId,
    typer: &Typer<'_>,
    interner: &Interner,
) -> Option<DeadOperandSide> {
    if is_and {
        if crate::narrowing::narrow_falsey_is_bottom(Some(typer), interner, left_type) {
            return Some(DeadOperandSide::Right);
        }
        if crate::narrowing::narrow_truthy_is_bottom(Some(typer), interner, left_type) {
            return Some(DeadOperandSide::Left);
        }
        None
    } else if crate::narrowing::narrow_falsey_is_bottom(Some(typer), interner, left_type) {
        Some(DeadOperandSide::Left)
    } else {
        None
    }
}

/// Whether the outermost call's method is a setter spelling
/// (`StatementEvaluator#setter_call_name?`).
pub(crate) fn setter_call_name(name: &str) -> bool {
    name.ends_with('=') && !matches!(name, "==" | "===" | "=~" | "!=" | "<=" | ">=")
}

/// `StatementEvaluator#unwrap_value_node`: through parentheses and statement
/// sequences to the value-producing node.
pub(crate) fn unwrap_value_node(ast: &LoweredAst, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    loop {
        match ast.get(current) {
            Node::Statements {
                body,
                kind: StatementsKind::Sequence,
                ..
            } => {
                let &last = body.last()?;
                current = last;
            }
            Node::BeginRescue { body, .. } if ast.is_paren_carrier(current) => {
                let &last = body.last()?;
                current = last;
            }
            _ => return Some(current),
        }
    }
}

/// `StatementEvaluator#container_or_write_node?`: a container literal or a
/// write node (all Prism `*WriteNode` spellings).
pub(crate) fn container_or_write_node(ast: &LoweredAst, node: NodeId) -> bool {
    matches!(
        ast.get(node),
        Node::ArrayLit { .. }
            | Node::HashLit { .. }
            | Node::LocalVariableWrite { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::VariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::MultiWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::UnmodeledWrite { .. }
    )
}

/// `StatementEvaluator#bare_variable_read?`: whether the operand is a bare
/// variable read, through the transparent spellings the reference follows.
pub(crate) fn bare_variable_read(ast: &LoweredAst, node: NodeId) -> bool {
    if ast.is_rescue_modifier(node) {
        return match ast.get(node) {
            Node::Statements { body, .. } => {
                body.iter().any(|&s| bare_variable_read(ast, s))
            }
            _ => false,
        };
    }
    if ast.is_paren_carrier(node) || ast.is_else_carrier(node) {
        return match ast.get(node) {
            Node::BeginRescue { body, .. } => {
                body.last().is_some_and(|&s| bare_variable_read(ast, s))
            }
            _ => false,
        };
    }
    match ast.get(node) {
        Node::Statements { body, .. } => {
            body.last().is_some_and(|&s| bare_variable_read(ast, s))
        }
        Node::BeginRescue {
            main_body,
            body,
            clauses,
            ensure_body,
            has_else,
            ..
        } => {
            if main_body.last().is_some_and(|&s| bare_variable_read(ast, s)) {
                return true;
            }
            if clauses
                .iter()
                .any(|c| c.body.last().is_some_and(|&s| bare_variable_read(ast, s)))
            {
                return true;
            }
            if *has_else {
                let clause_ids: usize = clauses
                    .iter()
                    .map(|c| c.exceptions.len() + c.body.len())
                    .sum();
                let start = main_body.len() + clause_ids;
                let end = body.len().saturating_sub(ensure_body.len());
                if start <= end && end <= body.len() {
                    if let Some(&last) = body[start..end].last() {
                        if bare_variable_read(ast, last) {
                            return true;
                        }
                    }
                } else if body.last().is_some_and(|&s| bare_variable_read(ast, s)) {
                    return true;
                }
            }
            false
        }
        Node::If {
            then_body,
            else_body,
            ..
        } => {
            then_body.last().is_some_and(|&s| bare_variable_read(ast, s))
                || else_body.last().is_some_and(|&s| bare_variable_read(ast, s))
        }
        Node::Case {
            branches,
            else_body,
            ..
        } => {
            branches.iter().any(|&branch| match ast.get(branch) {
                Node::When { body, .. } | Node::BeginRescue { body, .. } => {
                    body.last().is_some_and(|&s| bare_variable_read(ast, s))
                }
                _ => false,
            }) || else_body.last().is_some_and(|&s| bare_variable_read(ast, s))
        }
        Node::LocalVariableRead { .. }
        | Node::VariableRead { .. }
        | Node::ConstantRead { .. } => true,
        _ => false,
    }
}

/// The receiver's single class for the declaration check
/// (`StatementEvaluator#receiver_class_name`): `(class name, singleton side)`.
pub(crate) fn receiver_class_and_side(
    typer: &Typer<'_>,
    interner: &Interner,
    ty: TypeId,
) -> Option<(String, bool)> {
    let class_name = |class: rigor_types::ClassId| -> Option<String> {
        typer
            .index
            .class_name_for_id(class)
            .or_else(|| typer.source.class_name_for_id(class))
            .map(str::to_string)
    };
    match interner.get(ty) {
        Type::Singleton(class) => Some((class_name(*class)?, true)),
        Type::Constant(scalar) => Some((crate::folding::scalar_class(scalar).to_string(), false)),
        Type::Nominal { class, .. } => Some((class_name(*class)?, false)),
        Type::Refined { base, .. } | Type::Difference { base, .. } => {
            receiver_class_and_side(typer, interner, *base)
        }
        Type::Union(members) => {
            let mut name: Option<String> = None;
            for &member in members {
                let Type::Nominal { class, .. } = interner.get(member) else {
                    return None;
                };
                let n = class_name(*class)?;
                match &name {
                    None => name = Some(n),
                    Some(existing) if *existing == n => {}
                    Some(_) => return None,
                }
            }
            name.map(|n| (n, false))
        }
        _ => None,
    }
}

/// Whether the RBS (core/stdlib/gem/project `sig/`) instance or singleton
/// definition for `class_name` declares `method`
/// (`StatementEvaluator#outermost_call_declared?`).
pub(crate) fn declared_call_on(
    typer: &Typer<'_>,
    class_name: &str,
    singleton: bool,
    method: &str,
) -> bool {
    let index = typer.index;
    let known = if class_name.contains("::") {
        index.knows_qualified_class(class_name)
    } else {
        index.knows_class(class_name)
    };
    if !known {
        return false;
    }
    if singleton {
        if index.singleton_receiver_failed(class_name) {
            return false;
        }
        index.class_has_singleton_method(class_name, method)
    } else {
        if !index.instance_definition_buildable(class_name) {
            return false;
        }
        if class_name.contains("::") {
            index.qualified_class_has_method(class_name, method)
        } else {
            index.class_has_method(class_name, method)
        }
    }
}

/// Conservative `OptimisticOrigin.nil_answers?` for the proof-carrying call
/// chain: `true` when nil may answer `name` on an explicit receiver, `false`
/// only when the RBS surface and every project/refinement answer prove it
/// cannot. Every uncertain outcome keeps `true` (declines the proof), so the
/// conservative side is the reference's too.
pub(crate) fn nil_answers_for_proof(typer: &Typer<'_>, name: &str) -> bool {
    let core = typer.index;
    let source = typer.source;
    if !core.knows_class("NilClass")
        || !core.instance_definition_buildable("NilClass")
        || source.class_has_method(core, "NilClass", name)
    {
        return true;
    }
    if source.call_may_mutate_arguments("method_missing") {
        return true;
    }
    const NIL_ANCESTORS: [&str; 4] = ["NilClass", "Object", "Kernel", "BasicObject"];
    for owner in NIL_ANCESTORS {
        if source.project_declares_method(typer.file_key(), owner, name)
            || source.project_declares_method(typer.file_key(), owner, "method_missing")
            || source.project_declares_method_through_ancestors(
                typer.file_key(),
                owner,
                "method_missing",
            )
            || source.pre_eval_defines_on(&[owner], name, false)
            || source.pre_eval_defines_on(&[owner], "method_missing", false)
        {
            return true;
        }
    }
    if source.object_mixin_may_define(core, name, true)
        || source.object_mixin_may_define(core, "method_missing", true)
    {
        return true;
    }
    if source.refinement_global_wildcard()
        || !source.refining_modules(core, "NilClass", name, false).is_empty()
    {
        return true;
    }
    false
}

/// `OptimisticCause` is re-exported for gate unit tests.
pub(crate) fn cause_of_typing(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Option<OptimisticCause> {
    optimistic_origin::typing_cause(ast, node, scope, typer, interner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};
    use rigor_types::{Interner, Type};

    fn lower_src(src: &str) -> LoweredAst {
        lower(&parse(src.as_bytes()))
    }

    #[test]
    fn declines_on_has_no_default_and_rejects_unknown() {
        assert_eq!(DeclinesOn::parse("carrier"), Ok(DeclinesOn::Carrier));
        assert_eq!(DeclinesOn::parse("any_doubt"), Ok(DeclinesOn::AnyDoubt));
        assert!(DeclinesOn::parse("nothing").is_err());
        assert!(DeclinesOn::parse("").is_err());
    }

    #[test]
    fn truthiness_and_doubt_follow_the_carrier_any_doubt_split() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let ty = interner.int(1);
        let ast = lower_src("v = 1\nv\n");
        let node = ast
            .iter()
            .filter_map(|(id, n)| matches!(n, Node::LocalVariableRead { .. }).then_some(id))
            .last()
            .unwrap();
        let base = Scope::new(&interner).with_local("v", ty);
        let marked = |cause: Option<OptimisticCause>, interner: &mut Interner| {
            base.with_optimistic_local("v", cause, Some(interner.nil()))
        };
        let cases = [
            (None, Some(true), Some(true)),
            (Some(OptimisticCause::ImplicitlyReturnsNil), None, None),
            (Some(OptimisticCause::PluginNilFree), None, None),
            (Some(OptimisticCause::Copied), None, None),
            (Some(OptimisticCause::Derived), Some(true), None),
        ];
        for (cause, carrier, any_doubt) in cases {
            let scope = marked(cause, &mut interner);
            assert_eq!(
                truthiness(&ast, node, ty, &scope, DeclinesOn::Carrier, &typer, &mut interner),
                carrier,
                "carrier cause {cause:?}"
            );
            assert_eq!(
                truthiness(&ast, node, ty, &scope, DeclinesOn::AnyDoubt, &typer, &mut interner),
                any_doubt,
                "any_doubt cause {cause:?}"
            );
            assert_eq!(
                doubtful(&ast, node, &scope, DeclinesOn::Carrier, &typer, &mut interner),
                carrier.is_none(),
                "doubtful carrier {cause:?}"
            );
            assert_eq!(
                doubtful(&ast, node, &scope, DeclinesOn::AnyDoubt, &typer, &mut interner),
                any_doubt.is_none(),
                "doubtful any_doubt {cause:?}"
            );
        }
        // A type that proves nothing answers nil.
        let dynamic = interner.untyped();
        assert_eq!(
            truthiness(&ast, node, dynamic, &base, DeclinesOn::Carrier, &typer, &mut interner),
            None
        );
        assert!(matches!(interner.get(ty), Type::Constant(_)));
    }

    #[test]
    fn old_value_proven_reads_only_local_and_ivar_marks() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let ty = interner.int(1);
        let base = Scope::new(&interner)
            .with_local("v", ty)
            .with_ivar("@v", ty)
            .with_local("m", ty)
            .with_optimistic_local("m", Some(OptimisticCause::Derived), None);
        let marked = base
            .with_optimistic_local("v", Some(OptimisticCause::Derived), None)
            .with_optimistic_ivar("@v", Some(OptimisticCause::Derived), None);
        let cases: &[(&str, bool, bool)] = &[
            ("v ||= 1", true, false),
            ("v &&= 1", true, false),
            ("@v ||= 1", true, false),
            ("@v &&= 1", true, false),
            ("v ||= m", true, false),
            ("@@v ||= 1", false, false),
            ("$v &&= 1", false, false),
            ("V ||= 1", false, false),
        ];
        for &(source, unmarked, with_marks) in cases {
            let ast = lower_src(source);
            let write = match ast.get(ast.root()) {
                Node::Program { body, .. } => body[0],
                _ => panic!("program root"),
            };
            assert_eq!(
                old_value_proven(&ast, write, &base, &typer, &mut interner),
                unmarked,
                "{source} unmarked"
            );
            assert_eq!(
                old_value_proven(&ast, write, &marked, &typer, &mut interner),
                with_marks,
                "{source} marked"
            );
        }
    }
}
