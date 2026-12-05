//! rigor-rs#709 — the single `ConstantRead` guard-operand resolver.
//!
//! The reference asks one syntactic question (`static_class_name`) and then
//! resolves the spelling through one of two ladders:
//!
//! - `rooted_class_predicate_name` for `is_a?` / `kind_of?` /
//!   `instance_of?`: a rooted `::C` names the top level and is read only
//!   when `class_known_to_scope?` owns `C`; an unrooted spelling uses the
//!   lexical walk;
//! - `lexical_class_name` for `===`, `case`/`when` and `in`: a rooted
//!   spelling is kept unconditionally, and an unrooted spelling uses the
//!   same lexical walk.
//!
//! The port historically re-derived the syntactic sniff and the rooted/known
//! test at every consumer. This module owns both. Its resolution is still
//! the port's strict subset, not a widening of the reference ladder: project
//! classes are not mintable nominal targets here, so the `mintable` and
//! `shadowed` bits carry exactly the information the legacy consumers need
//! to keep their existing FP-safe declines.

use rigor_parse::{LoweredAst, Node, NodeId};

use crate::Typer;

/// Which reference entry point resolves a static class operand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OperandKind {
    /// `rooted_class_predicate_name` (`is_a?` / `kind_of?` /
    /// `instance_of?`): a rooted operand nothing owns declines outright.
    Predicate,
    /// `lexical_class_name` (`===`, `case`/`when`, `in`): a rooted operand
    /// is the de-rooted top-level spelling even when nothing owns it.
    CaseEq,
}

/// The resolution of one guard operand.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum OperandResolution {
    /// A static spelling the selected entry point declines. Today this is
    /// only a rooted predicate operand neither the authoritative class
    /// surfaces nor the project's discovered-class table owns.
    Declined,
    /// No static spelling at all: a non-constant operand, a dynamic or
    /// self-anchored base, an empty lenient render, or a parenthesised
    /// operand. `parenthesized` is retained because the reference's unread
    /// `ParenthesesNode` guards nothing at all, while some dynamic operands
    /// still widen a local carrier in the legacy edge walkers. `rooted`
    /// remains visible even when the spelling is unread: the legacy
    /// predicate edge walker gave a rooted unread operand the no-scopes
    /// answer, and this neutral consolidation preserves that pre-existing
    /// quirk rather than smuggling in a behaviour fix.
    Dynamic { parenthesized: bool, rooted: bool },
    /// A static spelling resolved at the use site.
    Resolved {
        /// The qualified key the port's lexical approximation resolves to,
        /// or the spelling as written when nothing authoritative owns a
        /// nested candidate.
        class: String,
        /// Whether the legacy consumer may mint this name as a narrowing
        /// target. For an unrooted spelling this is the inverse of
        /// `shadowed`; for a rooted one it means an authoritative surface
        /// (the bundled RBS registry or project `sig/`) owns the name.
        mintable: bool,
        /// Whether a project/ancestor binding shadows the top-level answer
        /// the port would otherwise mint. Case-meet consumers still compare
        /// against the class name; Dynamic-subject mint consumers decline it.
        shadowed: bool,
    },
}

impl Typer<'_> {
    /// Resolve one class-guard operand at `use_span`. This is the single
    /// owner of the reference's three operand questions:
    ///
    /// 1. is the node a static constant spelling (`LoweredAst::static_const`)?
    /// 2. is a rooted spelling read through the predicate or case-equality
    ///    rule?
    /// 3. is the resolved top-level answer shadowed by a project or ancestor
    ///    binding?
    ///
    /// The lexical resolution itself remains [`Typer::resolve_constant_as_written`],
    /// the port's existing strict approximation. Replacing that approximation
    /// with the reference's settled owner-order walk is a behaviour-changing
    /// constant-cluster slice, not part of this consolidation.
    pub(crate) fn class_operand(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        use_span: rigor_parse::Span,
        kind: OperandKind,
    ) -> OperandResolution {
        let parenthesized = ast.paren_unwrapped(id);
        let Node::ConstantRead { rooted, .. } = ast.get(id) else {
            return OperandResolution::Dynamic { parenthesized, rooted: false };
        };
        let Some(name) = ast.static_const(id) else {
            return OperandResolution::Dynamic { parenthesized, rooted: *rooted };
        };
        let name = name.as_str();
        if *rooted {
            if kind == OperandKind::Predicate && !self.rooted_class_known(name) {
                return OperandResolution::Declined;
            }
            // `lexical_class_name` keeps a rooted spelling unwalked. Only a
            // one-segment top-level project declaration is a shadow for the
            // Dynamic-subject mint gate: `class A; class M` must not shadow
            // `::M`, and the historical qualified-key reading would shadow
            // `::Outer::Inner` where the oracle still narrows (rigor-rs#672).
            let shadowed = !name.contains("::") && self.source.knows_discovered_decl(name);
            return OperandResolution::Resolved {
                class: name.to_string(),
                mintable: self.constant_names_a_known_class(name),
                shadowed,
            };
        }

        let prefix = self.enclosing_prefix(use_span);
        let resolved = self.resolve_constant_as_written(name, prefix, false);
        // rigor-rs#817: a spelling left as written names the top level, which
        // the path walk can preempt through an ancestor head. That preempted
        // answer is a shadow for consumers that cannot mint the bundled class.
        let shadowed = self.source.constant_shadowed(name, prefix)
            || (resolved == name
                && self.toplevel_class_guard_preempted(
                    name,
                    prefix,
                    &self.enclosing_ns_boundaries(use_span),
                ));
        OperandResolution::Resolved {
            class: resolved,
            mintable: !shadowed,
            shadowed,
        }
    }

    /// `class_known_to_scope?` for a rooted operand: the bundled RBS registry
    /// or project `sig/` (`constant_names_a_known_class`) OR the project's
    /// discovered-class surface (`class`/`module` declarations and meta-new
    /// writes such as `Foo = Struct.new`).
    pub(crate) fn rooted_class_known(&self, name: &str) -> bool {
        self.constant_names_a_known_class(name) || self.source.knows_discovered_class(name)
    }
}
