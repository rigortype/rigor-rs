//! Port of `Rigor::Inference::RetrySlotWidening` at v0.5.1 (upstream #3107 /
//! #4093). The indexed-slot half of the retry widening: an indexed-slot
//! narrowing (`h[:k]`, `a[0]`) the entry holds re-enters the body joined with
//! the slot's narrowing on every scope of the retry edge, as a local's
//! binding does.
//!
//! A scope that holds no narrowing for the slot never sends it back to the
//! receiver's declared element type; a `retry` scope holds none whenever the
//! raise sources disagree on the slot, so when no retrying arm names a local
//! receiver the slot is skipped and its state is left to the raise scopes
//! absorbed on the same edge. Otherwise the slot joins `UNKNOWN_SLOT`
//! (`Dynamic[top]`), which reports nothing.
//!
//! The port keeps `INDEXED_NARROWING_SWITCH_DEFAULT = false`, so this module
//! changes no `check` diagnostic until that switch flips; its behaviour is
//! unit-tested directly on `Scope`'s indexed-narrowing table.

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::TypeId;

use crate::evaluator::children_of;
use crate::scope::{ChainReceiverKind, IndexedKey, Scope};

/// The nodes that name a local (reference `MENTION_NODES`: the local write
/// nodes plus a bare local read).
fn mentions_local(ast: &LoweredAst, node: NodeId, name: &str) -> bool {
    let hit = match ast.get(node) {
        Node::LocalVariableRead { name: n, .. }
        | Node::LocalVariableWrite { name: n, .. }
        | Node::LocalVariableOpWrite { name: n, .. } => n == name,
        Node::MultiWrite { targets, .. } => targets
            .bound_names()
            .iter()
            .any(|(n, _)| n == name),
        _ => false,
    };
    hit || children_of(ast.get(node))
        .into_iter()
        .any(|child| mentions_local(ast, child, name))
}

/// Whether a retrying arm may have moved the slot `key`: its receiver is an
/// instance variable (a call in the arm may write it), or a local some node
/// of an arm names.
fn arms_may_move(ast: &LoweredAst, arms: &[NodeId], key: &IndexedKey) -> bool {
    let Some((kind, name)) = key.receiver_kind_name() else {
        return true;
    };
    if kind != ChainReceiverKind::Local {
        return true;
    }
    arms.iter()
        .any(|&arm| mentions_local(ast, arm, name))
}

/// `scope_acc` with each slot the entry of `widening` narrows, and
/// `scope_acc` still does, widened by `post_scope`'s narrowing of the slot.
/// `arms` is `Some` for a retry scope (the retrying arm roots) and `None`
/// for a raise scope of the primary body. The closure answers the widened
/// type for `(key, pre, current, post)`, or `None` to leave the slot as it
/// is. Returns the new scope and whether any slot changed.
pub(crate) fn absorb(
    mut scope_acc: Scope,
    post_scope: &Scope,
    entry: &Scope,
    arms: Option<&[NodeId]>,
    ast: &LoweredAst,
    unknown_slot: TypeId,
    mut widened: impl FnMut(&IndexedKey, TypeId, TypeId, TypeId) -> Option<TypeId>,
) -> (Scope, bool) {
    let entry_table = entry.indexed_narrowing_entries();
    if entry_table.is_empty() {
        return (scope_acc, false);
    }
    let mut changed = false;
    for (key, pre) in entry_table {
        let Some((kind, name)) = key.receiver_kind_name() else {
            continue;
        };
        let Some(literal) = key.literal_key().cloned() else {
            continue;
        };
        let Some(current) = scope_acc.indexed_narrowing_by_key(&key) else {
            continue;
        };
        let post = match post_scope.indexed_narrowing_by_key(&key) {
            Some(post) => post,
            None => {
                if let Some(arms) = arms {
                    if !arms_may_move(ast, arms, &key) {
                        continue;
                    }
                }
                unknown_slot
            }
        };
        let Some(w) = widened(&key, pre, current, post) else {
            continue;
        };
        scope_acc = scope_acc.with_indexed_narrowing(kind, name, &literal, w);
        changed = true;
    }
    (scope_acc, changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scope;
    use rigor_parse::{lower, parse};
    use rigor_types::{Interner, Scalar};

    fn key() -> Scalar {
        Scalar::Sym("k".into())
    }

    fn scope_with_slot(interner: &mut Interner, ty: TypeId) -> Scope {
        let scope = Scope::new(interner);
        scope.with_indexed_narrowing(ChainReceiverKind::Local, "h", &key(), ty)
    }

    #[test]
    fn absorb_skips_untouched_local_receiver_when_arm_does_not_name_it() {
        let mut i = Interner::new();
        let entry_ty = i.int(0);
        let current_ty = i.int(0);
        let post_ty = i.intern(rigor_types::Type::Constant(Scalar::Str("s".into())));
        let entry = scope_with_slot(&mut i, entry_ty);
        let acc = scope_with_slot(&mut i, current_ty);
        let post = Scope::new(&mut i);
        let ast = lower(&parse(b"other += 1\n"));
        let arm = ast
            .iter()
            .find_map(|(id, n)| matches!(n, Node::LocalVariableOpWrite { .. }).then_some(id))
            .expect("op write node");
        let (out, changed) = absorb(acc, &post, &entry, Some(&[arm]), &ast, i.untyped(), |_, _, _, _| {
            Some(post_ty)
        });
        assert!(!changed);
        assert_eq!(
            out.indexed_narrowing(ChainReceiverKind::Local, "h", &key()),
            Some(current_ty)
        );
    }

    #[test]
    fn absorb_joins_unknown_slot_when_arm_names_local_receiver() {
        let mut i = Interner::new();
        let entry_ty = i.int(0);
        let current_ty = i.int(0);
        let entry = scope_with_slot(&mut i, entry_ty);
        let acc = scope_with_slot(&mut i, current_ty);
        let post = Scope::new(&mut i);
        let ast = lower(&parse(b"h = {}\nh[:k] = 1\n"));
        let arm = ast
            .iter()
            .find_map(|(id, n)| {
                matches!(n, Node::Call { method, .. } if method == "[]=").then_some(id)
            })
            .expect("call node");
        let unknown = i.untyped();
        let (out, changed) = absorb(
            acc,
            &post,
            &entry,
            Some(&[arm]),
            &ast,
            unknown,
            |_, _, _, post| Some(post),
        );
        assert!(changed);
        assert_eq!(
            out.indexed_narrowing(ChainReceiverKind::Local, "h", &key()),
            Some(unknown)
        );
    }

    #[test]
    fn absorb_uses_post_slot_when_present() {
        let mut i = Interner::new();
        let entry_ty = i.int(0);
        let current_ty = i.int(0);
        let post_ty = i.int(1);
        let entry = scope_with_slot(&mut i, entry_ty);
        let acc = scope_with_slot(&mut i, current_ty);
        let post = scope_with_slot(&mut i, post_ty);
        let ast = lower(&parse(b"x\n"));
        let (out, changed) = absorb(acc, &post, &entry, None, &ast, i.untyped(), |_, _, _, post| Some(post));
        assert!(changed);
        assert_eq!(
            out.indexed_narrowing(ChainReceiverKind::Local, "h", &key()),
            Some(post_ty)
        );
    }

    #[test]
    fn absorb_leaves_slot_when_closure_declines() {
        let mut i = Interner::new();
        let entry_ty = i.int(0);
        let current_ty = i.int(0);
        let entry = scope_with_slot(&mut i, entry_ty);
        let acc = scope_with_slot(&mut i, current_ty);
        let post = Scope::new(&mut i);
        let ast = lower(&parse(b"h[:k] += 1\n"));
        let (out, changed) = absorb(acc, &post, &entry, None, &ast, i.untyped(), |_, _, _, _| None);
        assert!(!changed);
        assert_eq!(
            out.indexed_narrowing(ChainReceiverKind::Local, "h", &key()),
            Some(current_ty)
        );
    }
}
