//! Issue #1519 (upstream #3734) — `SplatArity.tuple_expansion`: a splat of
//! an array-literal operand is spelled out before overload selection.
//! `[3, 1].first(*[1])` reads as `first(1)` and answers `Array[1 | 3]`;
//! a splat of a local, a call, or an array literal whose element may be a
//! `Hash` keeps the open joined answer (`Dynamic[top]`).

use super::*;
use rigor_parse::{lower, parse, Node};

/// The rendered type of the LAST receiver-bearing call in `src`.
fn last_call_ty(src: &[u8]) -> String {
    let ast = lower(&parse(src));
    let index = CoreIndex::new();
    let source = SourceIndex::build(&ast, &index);
    let typer = Typer::with_source(&index, &source);
    let mut i = Interner::new();
    let env = TypeEnv::new();
    let call_id = ast
        .iter()
        .filter_map(|(id, n)| matches!(n, Node::Call { receiver: Some(_), .. }).then_some(id))
        .last()
        .unwrap();
    let ty = typer.type_of(&ast, call_id, &env, &mut i);
    rigor_types::describe(&i, ty)
}

#[test]
fn splat_of_array_literal_expands_in_overload_selection() {
    // The spelled-out call is the reference's equivalent positional call.
    assert_eq!(
        last_call_ty(b"[3, 1].first(*[1])\n"),
        last_call_ty(b"[3, 1].first(1)\n")
    );
    assert_eq!(
        last_call_ty(b"[3, 1].first(*([1]))\n"),
        last_call_ty(b"[3, 1].first(1)\n")
    );
    assert_eq!(
        last_call_ty(b"[3, 1].last(*[1])\n"),
        last_call_ty(b"[3, 1].last(1)\n")
    );
    assert_eq!(
        last_call_ty(b"[3, 1].fetch(*[0])\n"),
        last_call_ty(b"[3, 1].fetch(0)\n")
    );
    // No arity match: the no-match fallback reads the first block-free
    // overload (`Array#first: () -> E`), which answers the element union.
    assert_eq!(
        last_call_ty(b"[3, 1].first(*[1, 2])\n"),
        "Constant[1] | Constant[3]"
    );
    assert_eq!(
        last_call_ty(b"[3, 1].first(*[])\n"),
        "Constant[1] | Constant[3]"
    );
}

#[test]
fn splat_of_array_literal_declines_without_a_known_tuple() {
    // A splat of a local / call, an array literal holding a Hash (which could
    // be passed as keywords), and double parentheses (the reference
    // `tuple_operand` unwraps one `ParenthesesNode` only) all decline.
    for src in [
        &b"xs = [1]\n[3, 1].first(*xs)\n"[..],
        &b"[3, 1].first(*[1].map {})\n"[..],
        &b"h = { a: 1 }\n[3, 1].first(*[h])\n"[..],
        &b"[3, 1].first(*(([1])))\n"[..],
        &b"[3, 1].first(*(1))\n"[..],
    ] {
        assert_eq!(last_call_ty(src), "Dynamic[top]", "{:?}", String::from_utf8_lossy(src));
    }
    // The method-level type variable stays unbound under a splat, so
    // `fetch(index, default)` keeps a `Dynamic` member and stays silent.
    assert_eq!(last_call_ty(b"[3, 1].fetch(*[0, 9])\n"), "Dynamic[top]");
}

/// Issue #1519 review F1: a splat key on a `HashShape` receiver keeps the
/// reference ShapeDispatch `hash_lookup` computed-key answer (every value
/// plus nil) instead of letting the spelled-out literal key reach RBS
/// dispatch and bind `V` — so `{a: 1}[*[:b]]` is nil-bearing and silent, not
/// `1`.
#[test]
fn splat_key_on_hash_shape_keeps_the_nil_bearing_shape_answer() {
    for src in [
        &b"{a: 1}[*[:a]]\n"[..],
        &b"{a: 1}[*[:b]]\n"[..],
        &b"{a: 1}[*[\"a\"]]\n"[..],
        &b"{a: 1, b: 2}[*[:b]]\n"[..],
    ] {
        let ty = last_call_ty(src);
        assert!(
            ty.contains("Constant[1]") && ty.contains("nil"),
            "{:?} -> {ty}",
            String::from_utf8_lossy(src)
        );
    }
    // `fetch` still spells out and reaches RBS dispatch, matching the oracle.
    assert_eq!(
        last_call_ty(b"{a: 1}.fetch(*[:b])\n"),
        "Constant[1]"
    );
}

#[test]
fn parser_exposes_the_array_literal_splat_operand() {
    let ast = lower(&parse(b"[3, 1].first(*[1])\n"));
    let operands: Vec<Vec<(usize, bool)>> = ast
        .iter()
        .filter_map(|(_, node)| match node {
            Node::Call { method, splat_operands, .. } if method == "first" => Some(
                splat_operands
                    .iter()
                    .map(|&(index, operand)| {
                        (index, matches!(ast.get(operand), Node::ArrayLit { .. }))
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(operands, vec![vec![(0, true)]]);

    let ast = lower(&parse(b"xs = [1]\n[3, 1].first(*xs)\n"));
    let first_call = ast
        .iter()
        .find_map(|(id, node)| match node {
            Node::Call { method, .. } if method == "first" => Some(id),
            _ => None,
        })
        .unwrap();
    let Node::Call { splat_operands, .. } = ast.get(first_call) else {
        unreachable!()
    };
    assert!(splat_operands.is_empty());
}
