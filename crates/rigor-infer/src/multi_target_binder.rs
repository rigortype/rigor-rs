//! Destructuring binder for multiple assignment — a faithful port of the
//! reference's `Rigor::Inference::MultiTargetBinder`
//! (`reference/rigor/lib/rigor/inference/multi_target_binder.rb`).
//!
//! Decomposes a tuple-shaped right-hand-side type against a
//! [`MultiTargets`] tree and produces an ordered `name -> TypeId` binding list.
//! Pure: it never mutates its inputs and returns a fresh `Vec` on every call.
//! The list is ORDERED (the reference returns a `Hash` built in the same order),
//! so a duplicated target name (`a, a = xs`) resolves to the last binding when
//! the caller applies the list in order — exactly the Ruby-`Hash` semantics.
//!
//! The reference's second surface (block-parameter destructuring via
//! `BlockParameterBinder`, `|(a, b), c|`) is NOT wired here: rigor-rs does not
//! lower block parameters into the arena, so there is no `MultiTargets` to bind.
//! The statement-level local-binding surface is ported here. Deliberate
//! residuals are the reference's `Array[T]` element decomposition, its
//! optimistic-mark side channel, and its ivar/index-target result channels
//! (the parse tree and flow passes carry the index-target widening separately).
//! The ported rules are:
//!
//! | reference | here |
//! | --- | --- |
//! | `visit` | [`visit`] |
//! | `decompose` | [`decompose`] |
//! | `decompose_tuple` | [`decompose_tuple`] |
//! | `visit_union` / `join_member_bindings` | [`visit_union`] / [`join_member_bindings`] |
//! | `wraps_as_single_element?` | [`bind_with_conversion`] |
//! | `decompose_default` (opaque RHS ⇒ every slot `Dynamic[top]`) | [`decompose_default`] |
//! | `slot_type` (missing slot ⇒ `Constant[nil]`) | [`slot_type`] |
//! | `soften_optional_slot` | [`soften_optional_slot`] |
//! | `bind_target` / `bind_rest_target` | [`bind_target`] / [`bind_rest_target`] |

use rigor_parse::{MultiTarget, MultiTargets};
use rigor_types::{Algebra, Interner, Scalar, Type, TypeId};

/// Bind a multi-assignment target tree against the right-hand side's type.
/// Returns the `(name, type)` pairs in source order (reference `bind`).
#[must_use]
pub fn bind(targets: &MultiTargets, rhs_type: TypeId, interner: &mut Interner) -> Vec<(String, TypeId)> {
    bind_with_conversion(targets, rhs_type, interner, |_, _| false)
}

/// [`bind`], plus the caller's answer to Ruby's implicit-`to_ary` question
/// (`MethodDispatcher::RbsDispatch.array_conversion_free?` in the reference):
/// when the predicate proves the non-tuple carrier cannot convert, Ruby wraps
/// the scalar RHS as `[rhs]` and the decomposition binds the first slot to the
/// value and every later fixed slot to `nil`. The predicate is caller-supplied
/// because that proof needs the RBS and project-method indexes, which this pure
/// binder deliberately does not own.
pub fn bind_with_conversion(
    targets: &MultiTargets,
    rhs_type: TypeId,
    interner: &mut Interner,
    conversion_free: impl Fn(&Interner, TypeId) -> bool,
) -> Vec<(String, TypeId)> {
    bind_with_carrier_rules(targets, rhs_type, interner, conversion_free, |_, _| None)
}

/// [`bind_with_conversion`], also accepting the reference's `Array[T]`
/// decomposition. The callback supplies the element and rest-array types
/// because the caller owns the class index needed to recognize `Array`.
pub fn bind_with_carrier_rules(
    targets: &MultiTargets,
    rhs_type: TypeId,
    interner: &mut Interner,
    conversion_free: impl Fn(&Interner, TypeId) -> bool,
    array_decomposition: impl Fn(&mut Interner, TypeId) -> Option<(TypeId, TypeId)>,
) -> Vec<(String, TypeId)> {
    let mut out = Vec::new();
    visit(
        targets,
        rhs_type,
        interner,
        &conversion_free,
        &array_decomposition,
        true,
        &mut out,
    );
    // Reference `bind_marked`: a class-variable or global target carries no
    // optimistic mark, so it is always bound unsoftened, by a second walk
    // that only a multi-write naming one pays for (upstream #3122).
    if out.iter().any(|(name, _)| is_non_local_name(name)) {
        let mut unsoftened = Vec::new();
        visit(
            targets,
            rhs_type,
            interner,
            &conversion_free,
            &array_decomposition,
            false,
            &mut unsoftened,
        );
        for (name, ty) in &mut out {
            if is_non_local_name(name) {
                if let Some((_, raw)) = unsoftened.iter().find(|(n, _)| n == name) {
                    *ty = *raw;
                }
            }
        }
    }
    out
}

fn is_non_local_name(name: &str) -> bool {
    name.starts_with("@@") || name.starts_with('$')
}

/// Reference `visit`: split the RHS into per-slot types, then bind each slot.
fn visit(
    node: &MultiTargets,
    rhs_type: TypeId,
    interner: &mut Interner,
    conversion_free: &impl Fn(&Interner, TypeId) -> bool,
    array_decomposition: &impl Fn(&mut Interner, TypeId) -> Option<(TypeId, TypeId)>,
    soften: bool,
    out: &mut Vec<(String, TypeId)>,
) {
    // Reference `visit_union`: a union RHS distributes — every member walks
    // the same target tree, and each name binds the join of its per-member
    // slot types. This is what lets `x = c ? 1 : "s"; a, z = x` wrap each
    // conversion-free scalar member independently.
    if let Type::Union(members) = interner.get(rhs_type) {
        let members = members.clone();
        return visit_union(
            node,
            &members,
            interner,
            conversion_free,
            array_decomposition,
            soften,
            out,
        );
    }

    let (fronts, rest_type, backs) = decompose(
        rhs_type,
        node.lefts.len(),
        node.rights.len(),
        node.rest.is_some(),
        interner,
        conversion_free,
        array_decomposition,
        soften,
    );
    for (t, ty) in node.lefts.iter().zip(fronts) {
        bind_target(t, ty, interner, conversion_free, array_decomposition, soften, out);
    }
    if let (Some(rest), Some(ty)) = (node.rest.as_deref(), rest_type) {
        bind_rest_target(rest, ty, out);
    }
    for (t, ty) in node.rights.iter().zip(backs) {
        bind_target(t, ty, interner, conversion_free, array_decomposition, soften, out);
    }
}

/// Reference `visit_union` + `join_member_bindings`: distribute the target
/// tree over every union member and join each name's per-member bindings.
/// `Dynamic[top]` in any member is the whole answer; a bare `nil` member drops
/// out when another member binds a value, the cross-member form of
/// [`soften_optional_slot`]. The port does not carry the reference's
/// optimistic mark side-channel, but its type half is the same join.
fn visit_union(
    node: &MultiTargets,
    members: &[TypeId],
    interner: &mut Interner,
    conversion_free: &impl Fn(&Interner, TypeId) -> bool,
    array_decomposition: &impl Fn(&mut Interner, TypeId) -> Option<(TypeId, TypeId)>,
    soften: bool,
    out: &mut Vec<(String, TypeId)>,
) {
    let mut walks = Vec::with_capacity(members.len());
    for &member in members {
        let mut member_out = Vec::new();
        visit(
            node,
            member,
            interner,
            conversion_free,
            array_decomposition,
            soften,
            &mut member_out,
        );
        walks.push(member_out);
    }
    let Some(first) = walks.first() else {
        return;
    };

    // Ruby `Hash` key order: a duplicated target name keeps its FIRST
    // insertion position even though the later slot's value wins. Every member
    // walks the same tree, so the key set and order are identical across walks.
    let mut names = Vec::new();
    for (name, _) in first {
        if !names.iter().any(|n| n == name) {
            names.push(name.clone());
        }
    }
    for name in names {
        let types: Vec<TypeId> = walks
            .iter()
            .filter_map(|walk| {
                walk.iter()
                    .rev()
                    .find(|(n, _)| *n == name)
                    .map(|(_, ty)| *ty)
            })
            .collect();
        if types.len() == walks.len() {
            let joined = join_member_bindings(&types, interner, soften);
            out.push((name, joined));
        }
    }
}

/// Reference `join_member_bindings` (with `soften_slots: true`, the only mode
/// the statement-level multi-write uses today).
fn join_member_bindings(types: &[TypeId], interner: &mut Interner, soften: bool) -> TypeId {
    let untyped = interner.untyped();
    if types.contains(&untyped) {
        return untyped;
    }
    let nil = interner.nil();
    let firm: Vec<TypeId> = types.iter().copied().filter(|&ty| ty != nil).collect();
    let selected = if !soften || firm.is_empty() || firm.len() == types.len() {
        types
    } else {
        firm.as_slice()
    };
    let Some((&first, rest)) = selected.split_first() else {
        return untyped;
    };
    rest.iter().fold(first, |acc, &ty| Algebra::join(interner, acc, ty))
}

/// Reference `decompose`: tuples decompose element-wise, `Array[T]` types
/// decompose by element, conversion-free scalars wrap as `[rhs]`, and other
/// opaque carriers collapse to `Dynamic[top]` per slot.
#[allow(clippy::too_many_arguments)]
fn decompose(
    rhs_type: TypeId,
    front_count: usize,
    back_count: usize,
    rest_present: bool,
    interner: &mut Interner,
    conversion_free: &impl Fn(&Interner, TypeId) -> bool,
    array_decomposition: &impl Fn(&mut Interner, TypeId) -> Option<(TypeId, TypeId)>,
    soften: bool,
) -> (Vec<TypeId>, Option<TypeId>, Vec<TypeId>) {
    if let Type::Tuple(elements) = interner.get(rhs_type).clone() {
        return decompose_tuple(&elements, front_count, back_count, rest_present, interner, soften);
    }
    if let Some((element, array)) = array_decomposition(interner, rhs_type) {
        return decompose_array(element, array, front_count, back_count, rest_present);
    }
    // `a, b = 1` is not an opaque two-slot destructure: when the carrier
    // provably has no implicit `to_ary`, Ruby first wraps the RHS as `[1]`.
    // Keep the wrap exact — the caller's predicate is the same
    // conversion-freedom proof the reference's RBS dispatch makes.
    if conversion_free(interner, rhs_type) {
        return decompose_tuple(&[rhs_type], front_count, back_count, rest_present, interner, soften);
    }
    decompose_default(front_count, back_count, rest_present, interner)
}

/// Reference `decompose_array`: every fixed slot has the element type and a
/// named rest keeps the same `Array[T]` carrier.
fn decompose_array(
    element: TypeId,
    array: TypeId,
    front_count: usize,
    back_count: usize,
    rest_present: bool,
) -> (Vec<TypeId>, Option<TypeId>, Vec<TypeId>) {
    (
        vec![element; front_count],
        rest_present.then_some(array),
        vec![element; back_count],
    )
}

/// Reference `decompose_tuple`: front/rest/back split of a known-arity tuple.
/// `middle_end` reproduces `[elements.size - back_count, front_count].max` in
/// signed arithmetic (the Ruby expression goes negative when the tuple is
/// shorter than the trailing target count).
fn decompose_tuple(
    elements: &[TypeId],
    front_count: usize,
    back_count: usize,
    rest_present: bool,
    interner: &mut Interner,
    soften: bool,
) -> (Vec<TypeId>, Option<TypeId>, Vec<TypeId>) {
    let fronts: Vec<TypeId> =
        (0..front_count).map(|i| slot_type(elements, i, interner, soften)).collect();
    if rest_present {
        let middle_end =
            std::cmp::max(elements.len() as isize - back_count as isize, front_count as isize)
                as usize;
        // `elements[front_count...middle_end] || []` — `middle_end >= front_count`
        // always holds, so the only empty case is a start past the end.
        let middle: Vec<TypeId> = if front_count >= elements.len() {
            Vec::new()
        } else {
            elements[front_count..std::cmp::min(middle_end, elements.len())].to_vec()
        };
        let rest_type = interner.intern(Type::Tuple(middle));
        let backs: Vec<TypeId> =
            (0..back_count).map(|i| slot_type(elements, middle_end + i, interner, soften)).collect();
        (fronts, Some(rest_type), backs)
    } else {
        let backs: Vec<TypeId> =
            (0..back_count).map(|i| slot_type(elements, front_count + i, interner, soften)).collect();
        (fronts, None, backs)
    }
}

/// Reference `decompose_default`: a non-tuple RHS gives every slot (and the
/// rest slot) `Dynamic[top]` — Slice 5 phase 2 stays conservative on
/// dynamic-arity right-hand sides.
fn decompose_default(
    front_count: usize,
    back_count: usize,
    rest_present: bool,
    interner: &mut Interner,
) -> (Vec<TypeId>, Option<TypeId>, Vec<TypeId>) {
    let u = interner.untyped();
    (
        vec![u; front_count],
        if rest_present { Some(u) } else { None },
        vec![u; back_count],
    )
}

/// Reference `slot_type`: a MISSING slot is `Constant[nil]` (the runtime value
/// of an over-destructured positional); a PRESENT slot is FP-softened by
/// [`soften_optional_slot`].
fn slot_type(elements: &[TypeId], index: usize, interner: &mut Interner, soften: bool) -> TypeId {
    match elements.get(index) {
        None => interner.intern(Type::Constant(Scalar::Nil)),
        Some(&element) => {
            if soften {
                soften_optional_slot(element, interner)
            } else {
                element
            }
        }
    }
}

/// Reference `soften_optional_slot` (ADR-57 slice 3 work-item 2) — an explicit
/// FP-discipline decision, NOT an optimization, so it is ported exactly.
///
/// A destructured slot that flow typed as `X | nil` drops the `nil` and keeps
/// `X`. The canonical case upstream is haml's `parse_tag`, which returns a
/// 9-tuple whose `last_line` slot widens to `Dynamic[top]?` through a
/// loop-nested destructure; at the call site the nil-ness is guarded by a
/// CORRELATED invariant across slots that per-slot flow cannot see, so
/// manufacturing a `T?` per slot fires a spurious `possible nil receiver` on
/// working code. A BARE `nil` slot stays `nil` (there is nothing to soften) and
/// a non-optional slot keeps its precise type unchanged.
fn soften_optional_slot(element: TypeId, interner: &mut Interner) -> TypeId {
    let Type::Union(members) = interner.get(element) else {
        return element;
    };
    let members = members.clone();
    if !members.iter().any(|&m| is_nil_literal(interner, m)) {
        return element;
    }
    let non_nil: Vec<TypeId> =
        members.iter().copied().filter(|&m| !is_nil_literal(interner, m)).collect();
    // A bare `nil` slot: nothing to soften.
    let Some((&first, rest)) = non_nil.split_first() else {
        return element;
    };
    rest.iter().fold(first, |acc, &m| Algebra::join(interner, acc, m))
}

/// Reference `nil_literal?`: the `Constant[nil]` member, not `NilClass`.
fn is_nil_literal(interner: &Interner, member: TypeId) -> bool {
    matches!(interner.get(member), Type::Constant(Scalar::Nil))
}

/// Reference `bind_target`: local and instance-variable targets bind, a nested
/// multi-target recurses with the slot type as its new RHS, and other targets
/// are skipped. An index target (`h[k], x = rhs`) binds no name — its `[]=`
/// store is the `Result#index_targets` half the flow passes read via
/// [`MultiTargets::index_writes`] instead.
fn bind_target(
    target: &MultiTarget,
    ty: TypeId,
    interner: &mut Interner,
    conversion_free: &impl Fn(&Interner, TypeId) -> bool,
    array_decomposition: &impl Fn(&mut Interner, TypeId) -> Option<(TypeId, TypeId)>,
    soften: bool,
    out: &mut Vec<(String, TypeId)>,
) {
    match target {
        MultiTarget::Local { name, .. }
        | MultiTarget::Ivar { name, .. }
        | MultiTarget::ClassVariable { name, .. }
        | MultiTarget::GlobalVariable { name, .. } => {
            out.push((name.clone(), ty));
        }
        MultiTarget::Nested(inner) => {
            visit(inner, ty, interner, conversion_free, array_decomposition, soften, out);
        }
        MultiTarget::Index { .. }
        | MultiTarget::Ignored { .. }
        | MultiTarget::CallTarget { .. } => {}
    }
}

/// Reference `bind_rest_target`: a local or instance-variable target under the
/// splat binds. An anonymous `*`, an implicit rest, and other splat targets
/// are skipped; a nested multi-target is not recursed into.
fn bind_rest_target(rest: &MultiTarget, ty: TypeId, out: &mut Vec<(String, TypeId)>) {
    if let MultiTarget::Local { name, .. }
    | MultiTarget::Ivar { name, .. }
    | MultiTarget::ClassVariable { name, .. }
    | MultiTarget::GlobalVariable { name, .. } = rest
    {
        out.push((name.clone(), ty));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_parse::{LoweredAst, Node, Span};

    /// Lower `src` and return the first `MultiWrite`'s target tree.
    fn targets(src: &str) -> MultiTargets {
        let src = src.as_bytes().to_vec();
        let result = rigor_parse::parse(&src);
        let ast: LoweredAst = rigor_parse::lower(&result);
        ast.iter()
            .find_map(|(_, n)| match n {
                Node::MultiWrite { targets, .. } => Some(targets.clone()),
                _ => None,
            })
            .expect("a MultiWrite node")
    }

    fn names(b: &[(String, TypeId)]) -> Vec<&str> {
        b.iter().map(|(n, _)| n.as_str()).collect()
    }

    const NOWHERE: Span = (0, 0);

    fn local(name: &str) -> MultiTarget {
        MultiTarget::Local { name: name.to_string(), name_span: NOWHERE }
    }

    #[test]
    fn tuple_rhs_decomposes_element_wise() {
        let mut i = Interner::new();
        let (a, b) = (i.int(1), i.int(2));
        let rhs = i.intern(Type::Tuple(vec![a, b]));
        let t = targets("a, b = [1, 2]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["a", "b"]);
        assert_eq!(out[0].1, a);
        assert_eq!(out[1].1, b);
    }

    #[test]
    fn missing_slot_is_nil() {
        let mut i = Interner::new();
        let a = i.int(1);
        let rhs = i.intern(Type::Tuple(vec![a]));
        let t = targets("a, b = [1]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(out[1].1, i.nil());
    }

    #[test]
    fn non_tuple_rhs_gives_every_slot_untyped() {
        let mut i = Interner::new();
        let rhs = i.intern(Type::Nominal { class: rigor_types::ClassId(1), args: vec![] });
        let t = targets("a, b = xs\n");
        let out = bind(&t, rhs, &mut i);
        let u = i.untyped();
        assert!(out.iter().all(|(_, ty)| *ty == u));
    }

    #[test]
    fn array_carrier_binds_element_types_and_array_rest() {
        let mut i = Interner::new();
        let element = i.int(1);
        let array = i.intern(Type::Nominal {
            class: rigor_types::ClassId(1),
            args: vec![element],
        });
        let t = targets("first, *middle, last = xs\n");
        let out = bind_with_carrier_rules(
            &t,
            array,
            &mut i,
            |_, _| false,
            |_, ty| (ty == array).then_some((element, array)),
        );
        assert_eq!(names(&out), ["first", "middle", "last"]);
        assert_eq!(out[0].1, element);
        assert_eq!(out[1].1, array);
        assert_eq!(out[2].1, element);
    }

    #[test]
    fn conversion_free_scalar_rhs_wraps_as_a_single_element_tuple() {
        let mut i = Interner::new();
        let rhs = i.int(1);
        let t = targets("a, z = 1\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == rhs);
        assert_eq!(names(&out), ["a", "z"]);
        assert_eq!(out[0].1, rhs, "Ruby wraps the scalar RHS as `[rhs]`");
        assert_eq!(out[1].1, i.nil(), "the slot past the one-element wrap is nil");
    }

    #[test]
    fn conversion_free_scalar_rhs_recurses_into_nested_targets() {
        let mut i = Interner::new();
        let rhs = i.int(1);
        let t = targets("(q, w), a = 1\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == rhs);
        assert_eq!(names(&out), ["q", "w", "a"]);
        assert_eq!(out[0].1, rhs);
        assert_eq!(out[1].1, i.nil());
        assert_eq!(out[2].1, i.nil());
    }

    #[test]
    fn union_rhs_distributes_before_joining_slots() {
        let mut i = Interner::new();
        let one = i.int(1);
        let s = i.intern(Type::Constant(Scalar::Str("s".into())));
        let rhs = Algebra::join(&mut i, one, s);
        assert!(matches!(i.get(rhs), Type::Union(_)), "precondition: a union");
        let t = targets("a, z = x\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, _| true);
        assert_eq!(names(&out), ["a", "z"]);
        assert_eq!(out[0].1, rhs, "the first slot joins the two scalar members");
        assert_eq!(out[1].1, i.nil(), "both wrapped members nil-pad the second slot");
    }

    #[test]
    fn union_rhs_softens_a_bare_nil_member_against_a_valued_slot() {
        let mut i = Interner::new();
        let one = i.int(1);
        let two = i.int(2);
        let tuple = i.intern(Type::Tuple(vec![one, two]));
        let s = i.intern(Type::Constant(Scalar::Str("s".into())));
        let rhs = Algebra::join(&mut i, tuple, s);
        let t = targets("a, z = x\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == s);
        let a_want = Algebra::join(&mut i, one, s);
        assert_eq!(out[0].1, a_want);
        assert_eq!(
            out[1].1,
            two,
            "the scalar member's bare-nil pad drops out against the tuple's valued slot"
        );
    }

    #[test]
    fn union_rhs_dynamic_member_is_the_whole_answer() {
        let mut i = Interner::new();
        let one = i.int(1);
        // A nominal array member is opaque to this slice's binder (no
        // `Array[T]` element projection), so its slots are `Dynamic[top]`.
        let array = i.intern(Type::Nominal { class: rigor_types::ClassId(1), args: vec![] });
        let rhs = Algebra::join(&mut i, one, array);
        assert!(matches!(i.get(rhs), Type::Union(_)), "precondition: a union");
        let t = targets("a, z = x\n");
        // Only the scalar member is conversion-free; the nominal member keeps
        // the opaque floor. Its `Dynamic[top]` dominates every joined name.
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == one);
        let u = i.untyped();
        assert!(out.iter().all(|(_, ty)| *ty == u));
    }

    #[test]
    fn conversion_free_scalar_rhs_keeps_rest_positions() {
        let mut i = Interner::new();
        let rhs = i.int(1);
        let t = targets("a, *r, z = 1\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == rhs);
        assert_eq!(names(&out), ["a", "r", "z"]);
        assert_eq!(out[0].1, rhs);
        assert_eq!(out[1].1, i.intern(Type::Tuple(vec![])));
        assert_eq!(out[2].1, i.nil());
    }

    #[test]
    fn splat_binds_the_middle_sub_tuple() {
        let mut i = Interner::new();
        let (a, b, c, d) = (i.int(1), i.int(2), i.int(3), i.int(4));
        let rhs = i.intern(Type::Tuple(vec![a, b, c, d]));
        let t = targets("a, *m, z = [1, 2, 3, 4]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["a", "m", "z"]);
        assert_eq!(out[0].1, a);
        assert_eq!(out[1].1, i.intern(Type::Tuple(vec![b, c])));
        assert_eq!(out[2].1, d);
    }

    #[test]
    fn splat_over_a_short_tuple_is_empty_and_backs_still_resolve() {
        let mut i = Interner::new();
        let a = i.int(1);
        let rhs = i.intern(Type::Tuple(vec![a]));
        // front=1, back=1, tuple has 1 element: middle_end = max(1-1, 1) = 1.
        let t = targets("a, *m, z = [1]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(out[0].1, a);
        assert_eq!(out[1].1, i.intern(Type::Tuple(vec![])));
        assert_eq!(out[2].1, i.nil(), "the over-destructured trailing slot is nil");
    }

    #[test]
    fn nested_target_recurses() {
        let mut i = Interner::new();
        let (b, c) = (i.int(2), i.int(3));
        let inner = i.intern(Type::Tuple(vec![b, c]));
        let a = i.int(1);
        let rhs = i.intern(Type::Tuple(vec![a, inner]));
        let t = targets("a, (b, c) = [1, [2, 3]]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["a", "b", "c"]);
        assert_eq!(out[1].1, b);
        assert_eq!(out[2].1, c);
    }

    #[test]
    fn ivar_targets_bind_without_shifting_later_slots() {
        let mut i = Interner::new();
        let (a, b) = (i.int(1), i.int(2));
        let rhs = i.intern(Type::Tuple(vec![a, b]));
        // `@x` is an ivar target and binds slot 0; `b` remains on slot 1.
        let t = targets("@x, b = [1, 2]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["@x", "b"]);
        assert_eq!(out[0].1, a);
        assert_eq!(out[1].1, b);
    }

    #[test]
    fn index_target_binds_no_name_but_keeps_its_slot() {
        let mut i = Interner::new();
        let (a, b) = (i.int(1), i.int(2));
        let rhs = i.intern(Type::Tuple(vec![a, b]));
        // `h[:k], b = [1, 2]` — the `[]=` store on `h` binds no name (the
        // flow passes widen it via `index_writes`), but slot 0 stays ITS
        // slot: `b` takes element 1.
        let t = targets("h[:k], b = [1, 2]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["b"]);
        assert_eq!(out[0].1, b);
    }

    #[test]
    fn anonymous_splat_is_present_but_binds_nothing() {
        let mut i = Interner::new();
        let (a, b, c) = (i.int(1), i.int(2), i.int(3));
        let rhs = i.intern(Type::Tuple(vec![a, b, c]));
        let t = targets("a, *, z = [1, 2, 3]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["a", "z"]);
        assert_eq!(out[1].1, c, "the rest slot still consumed the middle");
    }

    #[test]
    fn optional_slot_is_softened_to_its_non_nil_part() {
        let mut i = Interner::new();
        let s = i.intern(Type::Nominal { class: rigor_types::ClassId(1), args: vec![] });
        let nil = i.nil();
        let opt = Algebra::join(&mut i, s, nil);
        assert!(matches!(i.get(opt), Type::Union(_)), "precondition: a union");
        let rhs = i.intern(Type::Tuple(vec![opt]));
        let t = targets("a, = xs\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(out[0].1, s, "the nil arm is dropped");
    }

    #[test]
    fn bare_nil_slot_stays_nil() {
        let mut i = Interner::new();
        let nil = i.nil();
        let rhs = i.intern(Type::Tuple(vec![nil]));
        let t = targets("a, b = [nil, nil]\n");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(out[0].1, nil);
    }

    #[test]
    fn duplicate_name_resolves_to_the_last_slot() {
        let mut i = Interner::new();
        let (a, b) = (i.int(1), i.int(2));
        let rhs = i.intern(Type::Tuple(vec![a, b]));
        let t = MultiTargets {
            lefts: vec![local("a"), local("a")],
            rest: None,
            rights: vec![],
            span: NOWHERE,
        };
        let out = bind(&t, rhs, &mut i);
        assert_eq!(out.last().unwrap().1, b);
    }

    #[test]
    fn cvar_and_global_targets_bind_apart_from_bound_names() {
        let mut i = Interner::new();
        let (one, two) = (i.int(1), i.int(2));
        let rhs = i.intern(Type::Tuple(vec![one, two]));
        let t = targets("@@a, $b = [1, 2]\n");
        assert!(t.bound_names().is_empty(), "non-locals stay out of collect_bound_names");
        let out = bind(&t, rhs, &mut i);
        assert_eq!(names(&out), ["@@a", "$b"]);
        assert_eq!(out[0].1, one);
        assert_eq!(out[1].1, two);
    }

    #[test]
    fn cvar_targets_are_bound_unsoftened() {
        let mut i = Interner::new();
        let one = i.int(1);
        let two = i.int(2);
        let tuple = i.intern(Type::Tuple(vec![one, two]));
        let nil = i.nil();
        let rhs = Algebra::join(&mut i, tuple, nil);
        // `@@c1, @@c2 = (c ? [1, 2] : nil)` — a non-local target keeps the nil.
        let t = targets("@@c1, @@c2 = x\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == nil);
        assert_eq!(names(&out), ["@@c1", "@@c2"]);
        fn has_nil(i: &Interner, ty: TypeId) -> bool {
            match i.get(ty) {
                Type::Union(ms) => ms.iter().any(|&m| i.get(m) == &Type::Constant(Scalar::Nil)),
                other => other == &Type::Constant(Scalar::Nil),
            }
        }
        assert!(has_nil(&i, out[0].1), "c1 keeps nil");
        assert!(has_nil(&i, out[1].1), "c2 keeps nil");
        // A local target keeps the ADR-57 softening as the control.
        let t = targets("a, b = x\n");
        let out = bind_with_conversion(&t, rhs, &mut i, |_, ty| ty == nil);
        assert_eq!(names(&out), ["a", "b"]);
        assert!(!has_nil(&i, out[0].1), "local a is softened");
        assert!(!has_nil(&i, out[1].1), "local b is softened");
    }
}
