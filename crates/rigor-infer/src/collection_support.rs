//! Shared collection typing helpers retained by mutation-content inference.
//! The Scope reader owns collection-shape snapshots; no collection env walker
//! lives in this module.

use rigor_types::{ClassId, Interner, ShapeKey, Type, TypeId};

use crate::Typer;

impl<'i> Typer<'i> {
    pub(crate) fn coll_nominal_with(
        &self,
        interner: &mut Interner,
        class_name: &str,
        members: &[TypeId],
    ) -> Option<TypeId> {
        let class = self.index.class_id(class_name)?;
        let args = match members.len() {
            0 => vec![],
            1 => vec![members[0]],
            // `members` comes from `coll_value_members`, which pushes Tuple
            // elements and HashShape values UNFLATTENED — a member that is
            // itself a union (`[c ? 1 : "a"]` types `1 | "a" | Dynamic[top]`
            // inside the tuple) would otherwise intern a `Union` inside a
            // `Union`, splitting the canonical TypeId two edges must agree
            // on (rigor-rs#685).
            _ => vec![rigor_types::Algebra::union(interner, members)],
        };
        Some(interner.intern(Type::Nominal { class, args }))
    }

    pub(crate) fn coll_value_members(&self, interner: &mut Interner, ty: TypeId) -> Vec<TypeId> {
        let mut out: Vec<TypeId> = Vec::new();
        let untyped = interner.untyped();
        match interner.get(ty) {
            Type::Nominal { args, .. } => {
                for &a in args.clone().iter() {
                    match interner.get(a) {
                        Type::Union(ms) => {
                            for &m in ms.clone().iter() {
                                Self::push_unique(&mut out, m);
                            }
                        }
                        _ => Self::push_unique(&mut out, a),
                    }
                }
            }
            Type::Tuple(elems) => {
                for &e in elems.clone().iter() {
                    Self::push_unique(&mut out, e);
                }
            }
            Type::HashShape(members, open) => {
                let open = *open;
                if open {
                    Self::push_unique(&mut out, untyped);
                }
                for m in members.clone().iter() {
                    // `key_union_for` (`content_join.rb:510`): `true`/`false`/
                    // `nil` keys keep the constant carrier, every other
                    // literal key erases to its class nominal, and a
                    // non-literal `Other` key names nothing.
                    match &m.key {
                        ShapeKey::Bool(true) => {
                            let t = interner.true_();
                            Self::push_unique(&mut out, t);
                        }
                        ShapeKey::Bool(false) => {
                            let t = interner.false_();
                            Self::push_unique(&mut out, t);
                        }
                        ShapeKey::Nil => {
                            let t = interner.nil();
                            Self::push_unique(&mut out, t);
                        }
                        _ => {}
                    }
                    let key_class = match &m.key {
                        ShapeKey::Sym(_) => Some("Symbol"),
                        ShapeKey::Str(_) | ShapeKey::BrokenStr(_) => Some("String"),
                        ShapeKey::Int(_) | ShapeKey::BigInt(_) => Some("Integer"),
                        ShapeKey::Float(_) => Some("Float"),
                        ShapeKey::Bool(_) | ShapeKey::Nil | ShapeKey::Other => None,
                    };
                    if let Some(class) = key_class.and_then(|n| self.index.class_id(n)) {
                        Self::push_store_member(
                            interner,
                            &mut out,
                            Type::Nominal { class, args: vec![] },
                        );
                    }
                    Self::push_unique(&mut out, m.value);
                }
            }
            // Defensive: the store path handles a `Nominal[C] | Nominal[C]`
            // union arm-by-arm before reaching here (`widen_union`), so this
            // arm only merges member sets if a union arrives some other way.
            Type::Union(members) => {
                for &m in members.clone().iter() {
                    for v in self.coll_value_members(interner, m) {
                        Self::push_unique(&mut out, v);
                    }
                }
            }
            _ => {}
        }
        out.sort_unstable();
        out
    }

    fn push_store_member(interner: &mut Interner, out: &mut Vec<TypeId>, member: Type) {
        let m = interner.intern(member);
        if !out.contains(&m) {
            out.push(m);
        }
    }

    fn push_unique(members: &mut Vec<TypeId>, m: TypeId) {
        if !members.contains(&m) {
            members.push(m);
        }
    }

    fn coll_type_members(interner: &Interner, ty: TypeId) -> Vec<TypeId> {
        match interner.get(ty) {
            Type::Union(members) => members.to_vec(),
            _ => vec![ty],
        }
    }

    pub(crate) fn coll_range_index(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Nominal { class, .. } => self.index.class_name_for_id(*class) == Some("Range"),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_range_index(interner, base)
            }
            _ => false,
        }
    }

    pub(crate) fn coll_definite_range(&self, interner: &Interner, ty: TypeId) -> bool {
        if self.coll_range_index(interner, ty) {
            return true;
        }
        match interner.get(ty) {
            Type::Dynamic(_) | Type::Top => false,
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_definite_range(interner, base)
            }
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => self
                .index
                .class_name_for_id(*class)
                .and_then(|n| self.index.ancestor_names(n))
                .is_some_and(|ns| ns.contains(&"Range")),
            _ => false,
        }
    }

    pub(crate) fn coll_could_be_range(&self, interner: &Interner, ty: TypeId) -> bool {
        if self.coll_range_index(interner, ty) {
            return true;
        }
        match interner.get(ty) {
            Type::Intersection(members) => {
                members
                    .iter()
                    .all(|&part| self.coll_could_be_range(interner, part))
            }
            Type::Dynamic(_) | Type::Top => true,
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                let base = *base;
                self.coll_could_be_range(interner, base)
            }
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => {
                match self
                    .index
                    .class_name_for_id(*class)
                    .and_then(|n| self.index.ancestor_names(n))
                {
                    // The chain cannot be resolved ⇒ `maybe` ⇒ either.
                    None => true,
                    Some(chain) => chain.contains(&"Range") || !chain.contains(&"Object"),
                }
            }
            _ => false,
        }
    }

    pub(crate) fn is_array_subclass(&self, class: ClassId) -> bool {
        self.index.class_name_for_id(class).is_some_and(|n| {
            n != "Array"
                && self
                    .index
                    .ancestor_names(n)
                    .is_some_and(|ns| ns.contains(&"Array"))
        })
    }
}
