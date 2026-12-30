//! The shape-mutator name tables, aliased from the generated
//! [`crate::object_effects_tables`] (the reference's
//! `Rigor::Effects::ObjectEffects` projections of `object_effects.yml`).
//!
//! They live in `rigor-parse` — not `rigor-infer` — because the
//! `OperandEffects.any?` gate (`ast::operand_effects`, rigor-rs#361) asks
//! "is this call a shape mutator on an outliving receiver?" at LOWERING
//! time, and `rigor-parse` cannot depend on `rigor-infer`.

pub use crate::object_effects_tables::{
    ARRAY_MUTATORS, CONTENT_ADDERS, HASH_LOOKUP_MUTATORS, HASH_SHAPE_MUTATORS as HASH_MUTATORS,
    SHAPE_MUTATORS, STRING_EMPTY_PRESERVING as STRING_MUTATOR_EMPTY_PRESERVING, STRING_MUTATORS,
};

/// Upstream's `MutationWidening::SHAPE_MUTATORS`:
/// `ARRAY_MUTATORS | HASH_MUTATORS | HashLookupMutation::MUTATORS |
/// StringMutation::MUTATORS` — "could an in-place call on this name change its
/// binding?". The constant-mutation census (`scope_indexer.rb`
/// `mutating_receiver_of`) reads it since pin `e59b7b89`; before that it read
/// the Array and Hash tables alone, so `FOO = "ab"; FOO.upcase!` kept folding
/// `FOO == "ab"` on both sides.
pub fn is_shape_mutator(method: &str) -> bool {
    SHAPE_MUTATORS.contains(&method)
}

/// `StatementEvaluator::CONTENT_MUTATORS` (`statement_evaluator.rb`): the
/// call names a content-writeback TEXT SCAN counts —
/// `CONTENT_ADDERS | (StringMutation::MUTATORS - ARRAY_MUTATORS -
/// HASH_MUTATORS)`. A name an Array or Hash table also lists stays with
/// those tables' adders — the scan cannot see the receiver's class, and
/// the Array join reads a non-adder's arguments as appended elements
/// (`slice!(0)`'s index), so a String-only mutator on a Hash receiver
/// (`h.upcase!`) still counts: the join rebinds the local on empty
/// evidence and the element lookup declines (rigor-rs#363 review).
pub fn is_content_mutator(method: &str) -> bool {
    CONTENT_ADDERS.contains(&method)
        || (STRING_MUTATORS.contains(&method)
            && !ARRAY_MUTATORS.contains(&method)
            && !HASH_MUTATORS.contains(&method))
}
