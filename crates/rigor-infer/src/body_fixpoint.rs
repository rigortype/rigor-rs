//! ADR-56's single capped body fixpoint, ported from
//! `reference/rigor/lib/rigor/inference/body_fixpoint.rb` (`BodyFixpoint.converge`, cap 3).
//!
//! The algorithm is deliberately independent of the loop/block evaluator that
//! evaluates one body pass. A caller supplies a machine for the three type
//! operations and the body pass; loops (S7) and closure write-back (S12) then
//! share this one implementation instead of growing parallel fixpoints.

use std::collections::HashMap;

use rigor_types::TypeId;

/// One body evaluation per iteration; ADR-55's shape (cap 3).
pub(crate) const CAP: usize = 3;

/// The operations `BodyFixpoint.converge` needs from its caller. They are all
/// behind one mutable machine because both the type operations and the body
/// evaluation may need the same type interner/evaluator state.
pub(crate) trait FixpointMachine {
    /// `Type::Combinator.union` (verbatim union, not a widening join).
    fn union(&mut self, left: TypeId, right: TypeId) -> TypeId;

    /// `Type::Combinator.widen_value_pinned`.
    fn widen_value_pinned(&mut self, ty: TypeId) -> TypeId;

    /// `Type::Combinator.untyped`, the established non-convergence floor.
    fn untyped(&mut self) -> TypeId;

    /// The reference's `BudgetTrace.hit(BLOCK_WRITEBACK_CAP)` hook. The port
    /// has no BudgetTrace consumer in the shadow evaluator yet, but keeping
    /// the hook in the shared mechanism stops a caller from silently dropping
    /// the event when that side table lands.
    fn cap_hit(&mut self) {}

    /// Evaluate the body once from the per-name current assumption. Names the
    /// body leaves unwritten in this pass are absent from the returned map.
    fn evaluate_body(
        &mut self,
        bindings: &HashMap<String, TypeId>,
    ) -> HashMap<String, TypeId>;
}

/// `BodyFixpoint.converge` (body_fixpoint.rb:36). The body may run zero
/// times, so each seed binding stays a join constituent throughout. Iteration
/// is hard-capped; on the final permitted iteration both sides are widened to
/// their value-pin bases before joining, and a still-moving name floors to
/// `Dynamic[top]` rather than widening disagreement ad hoc.
pub(crate) fn converge<M: FixpointMachine + ?Sized>(
    machine: &mut M,
    names: &[String],
    seed_bindings: &HashMap<String, TypeId>,
) -> HashMap<String, TypeId> {
    if names.is_empty() {
        return HashMap::new();
    }

    let mut assumption = seed_bindings.clone();
    for iteration in 0..CAP {
        let last_iteration = iteration == CAP - 1;
        let exit_bindings = machine.evaluate_body(&assumption);
        let mut stable = true;

        for name in names {
            let Some(exit_type) = exit_bindings.get(name).copied() else {
                continue;
            };
            let current = assumption[name];
            if last_iteration {
                let base = machine.widen_value_pinned(current);
                let widened_exit = machine.widen_value_pinned(exit_type);
                let joined = machine.union(base, widened_exit);
                if joined == base {
                    assumption.insert(name.clone(), joined);
                } else {
                    machine.cap_hit();
                    assumption.insert(name.clone(), machine.untyped());
                }
            } else {
                let joined = machine.union(current, exit_type);
                if joined == current {
                    continue;
                }
                stable = false;
                assumption.insert(name.clone(), joined);
            }
        }

        if stable {
            break;
        }
    }

    assumption
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_types::{Algebra, Interner, Scalar, Type};

    struct Machine<'a> {
        interner: &'a mut Interner,
        exits: Vec<HashMap<String, TypeId>>,
        passes: usize,
        cap_hits: usize,
    }

    impl FixpointMachine for Machine<'_> {
        fn union(&mut self, left: TypeId, right: TypeId) -> TypeId {
            Algebra::union(self.interner, &[left, right])
        }

        fn widen_value_pinned(&mut self, ty: TypeId) -> TypeId {
            // The algorithm only requires *a* widener here; exact
            // `widen_value_pinned` behaviour belongs to the caller machine.
            ty
        }

        fn untyped(&mut self) -> TypeId {
            self.interner.untyped()
        }

        fn cap_hit(&mut self) {
            self.cap_hits += 1;
        }

        fn evaluate_body(&mut self, _bindings: &HashMap<String, TypeId>) -> HashMap<String, TypeId> {
            let index = self.passes.min(self.exits.len().saturating_sub(1));
            self.passes += 1;
            self.exits.get(index).cloned().unwrap_or_default()
        }
    }

    fn constant(interner: &mut Interner, value: i64) -> TypeId {
        interner.intern(Type::Constant(Scalar::Int(value)))
    }

    #[test]
    fn converges_when_the_body_stops_moving_before_the_cap() {
        let mut interner = Interner::new();
        let one = constant(&mut interner, 1);
        let two = constant(&mut interner, 2);
        let names = vec!["x".to_string()];
        let seed = HashMap::from([("x".to_string(), one)]);
        let mut machine = Machine {
            interner: &mut interner,
            exits: vec![HashMap::from([("x".to_string(), two)])],
            passes: 0,
            cap_hits: 0,
        };

        let result = converge(&mut machine, &names, &seed);
        let x = result["x"];
        assert!(matches!(machine.interner.get(x), Type::Union(_)));
        assert_eq!(machine.cap_hits, 0);
    }

    #[test]
    fn missing_exit_binding_does_not_move_a_name() {
        let mut interner = Interner::new();
        let one = constant(&mut interner, 1);
        let names = vec!["x".to_string()];
        let seed = HashMap::from([("x".to_string(), one)]);
        let mut machine = Machine {
            interner: &mut interner,
            exits: vec![HashMap::new()],
            passes: 0,
            cap_hits: 0,
        };

        let result = converge(&mut machine, &names, &seed);
        assert_eq!(result["x"], one);
        assert_eq!(machine.passes, 1);
    }
}
