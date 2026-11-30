//! The immutable flow scope from ADR-0047. No production reader yet.

use imbl::HashMap;
use rigor_types::{Algebra, Interner, TypeId};
use std::hash::Hash;

use crate::LocalKey;

type Bindings<K = LocalKey> = HashMap<K, TypeId>;

/// All type and node IDs in a scope belong to one file evaluation.
#[derive(Clone, Debug)]
pub(crate) struct Scope {
    interner_uid: u64,
    locals: Bindings,
    ivars: Bindings,
    cvars: Bindings,
    globals: Bindings,
}

impl Scope {
    pub(crate) fn new(types: &Interner) -> Self {
        Self {
            interner_uid: types.uid(),
            locals: Bindings::new(),
            ivars: Bindings::new(),
            cvars: Bindings::new(),
            globals: Bindings::new(),
        }
    }

    /// `Scope#join` (scope.rb:2646). Only keys on both edges survive.
    pub(crate) fn join(&self, other: &Self, types: &mut Interner) -> Self {
        assert_eq!(self.interner_uid, other.interner_uid);
        assert_eq!(self.interner_uid, types.uid());
        let mut globals = join_bindings(&self.globals, &other.globals, types);
        // scope.rb:2684: disagreement on `$_` unbinds it, unlike other globals.
        if self.globals.get("$_") != other.globals.get("$_") {
            globals.remove("$_");
        }
        Self {
            interner_uid: self.interner_uid,
            locals: join_bindings(&self.locals, &other.locals, types),
            ivars: join_bindings(&self.ivars, &other.ivars, types),
            cvars: join_bindings(&self.cvars, &other.cvars, types),
            globals,
        }
    }
}

// scope.rb:2798. Type::Combinator.union normalizes a member set; it does
// not push an existing Dynamic wrapper through the other member.
fn join_bindings<K: Clone + Eq + Hash>(
    left: &Bindings<K>,
    right: &Bindings<K>,
    types: &mut Interner,
) -> Bindings<K> {
    if left.ptr_eq(right) {
        return left.clone();
    }
    if left.is_empty() || right.is_empty() {
        return Bindings::new();
    }
    left.iter()
        .filter_map(|(key, &a)| {
            let &b = right.get(key)?;
            Some((key.clone(), union(types, a, b)))
        })
        .collect()
}

fn union(types: &mut Interner, left: TypeId, right: TypeId) -> TypeId {
    if left == right {
        return left;
    }
    let mut members = Vec::new();
    Algebra::flatten_union_members(types, &[left, right], &mut members);
    if members.contains(&types.top()) {
        return types.top();
    }
    members.retain(|&member| member != types.bottom());
    Algebra::union(types, &members)
}

#[cfg(test)]
mod tests {
    use super::*;

    // scope.rb:2646,2798: shared names union; half-bound names drop.
    #[test]
    fn joins_shared_bindings() {
        let mut types = Interner::new();
        let one = types.int(1);
        let two = types.int(2);
        let mut left = Scope::new(&types);
        left.locals.insert("x".into(), one);
        left.locals.insert("left".into(), one);
        let mut right = Scope::new(&types);
        right.locals.insert("x".into(), two);
        right.locals.insert("right".into(), two);
        let joined = left.join(&right, &mut types);
        assert_eq!(joined.locals.len(), 1);
        assert_eq!(joined.locals["x"], Algebra::union(&mut types, &[one, two]));
    }
}
