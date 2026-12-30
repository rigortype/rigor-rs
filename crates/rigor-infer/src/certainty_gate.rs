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

use rigor_parse::{LoweredAst, Node, NodeId, OpWriteKind};
use rigor_types::{Interner, TypeId};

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
