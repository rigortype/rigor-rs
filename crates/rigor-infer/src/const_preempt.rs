//! rigor-rs#817 — whether an unrooted constant read's TOP-LEVEL answer is
//! the one the reference's ladder reaches.
//!
//! The port mints the bundled class object for a read (`Logger`,
//! `Digest::SHA256`) by keying the whole spelling at the root. The
//! reference (`Reflection.lexical_constant_type`) only gets there at its
//! LAST rung. Every earlier rung can answer a different constant first:
//!
//! - Step 1: `Module.nesting`, innermost first: `<entry>::<name>`.
//! - Step 2: the innermost enclosing class's project ancestors
//!   (`include Lib`, `class Foo < Base`): `<ancestor>::<name>`.
//! - Step 2.5: for a path `H::T…`, the segment walk (`walk_constant_path`).
//!   The head `H` resolves through nesting, then ancestors, then the top
//!   level (`path_head_owner`). Each later segment is looked up in the
//!   owner, then in the owner's project ancestors (`constant_in_namespace`).
//! - Step 3: the whole spelling at the top level, the bundled answer.
//!
//! [`Typer::toplevel_answer_preempted`] answers `true` when a rung above 3
//! may bind. A `true` makes the caller decline its mint (`Dynamic[top]`,
//! silent), so the predicate leans wide wherever the port cannot place an
//! answer exactly. Every ancestor world is consulted, and so is every
//! candidate head owner rather than the one the reference settles on. A
//! tail hit under any of them declines. The coverage it does keep is rung
//! 2.5 missing outright. With `module Foo; module Digest; end`,
//! `Digest::SHA256` inside `Foo` heads to `Foo::Digest`, has no `SHA256`
//! there, and falls to step 3, so the reference fires `for Digest::SHA256`.
//!
//! The class-guard resolver (`Narrowing.resolve_class_name_lexically`, used
//! by `is_a?` and `case`/`when`) has a shorter ladder: step 1 accepts only a
//! known class, and there is no step 2. It still runs the step-2.5 walk,
//! whose head consults the ancestors and whose last segment accepts only a
//! class. [`Typer::toplevel_class_guard_preempted`] is that ladder, so `when
//! Logger` under `include Lib` still narrows to the bundled `Logger` on both
//! engines.
//!
//! Not modelled (declines stay as before): an RBS-only mixin's own ancestry
//! (`mixin_ancestry_stop?`, upstream #1698). `constant_scope_names` drops
//! those entries, as the existing step-2 rung does.

use crate::source_index::ConstantScopeWorlds;
use crate::Typer;

impl Typer<'_> {
    /// Whether a rung above step 3 of the reference's ladder may answer an
    /// unrooted read of `name` (bare or `::`-qualified) at a use site whose
    /// lexical prefix is `prefix` with header `boundaries`
    /// ([`Typer::enclosing_ns_boundaries`]). `false` at the top level,
    /// where only step 3 exists. A `::`-rooted read never reaches here: it
    /// names the top level by construction.
    pub(crate) fn toplevel_answer_preempted(
        &self,
        name: &str,
        prefix: &[String],
        boundaries: &[usize],
    ) -> bool {
        self.toplevel_preempted(name, prefix, boundaries, false)
    }

    /// [`Self::toplevel_answer_preempted`] for a class-guard operand
    /// (`resolve_class_name_lexically`): step 1 accepts a known class only
    /// (`class_known_to_scope?`), and the whole-name ancestor rung does not
    /// exist. The step-2.5 walk is shared.
    pub(crate) fn toplevel_class_guard_preempted(
        &self,
        name: &str,
        prefix: &[String],
        boundaries: &[usize],
    ) -> bool {
        self.toplevel_preempted(name, prefix, boundaries, true)
    }

    fn toplevel_preempted(
        &self,
        name: &str,
        prefix: &[String],
        boundaries: &[usize],
        guard: bool,
    ) -> bool {
        if prefix.is_empty() || name.is_empty() {
            return false;
        }
        let nesting = nesting_entries(prefix, boundaries);
        // Step 1, innermost first.
        let step_one = |candidate: &str| {
            if guard {
                self.const_class_known(candidate)
            } else {
                self.const_candidate_bound(candidate)
            }
        };
        if nesting.iter().any(|entry| step_one(&format!("{entry}::{name}"))) {
            return true;
        }
        let innermost = prefix.join("::");
        let ancestors = self.const_ancestor_scopes(&innermost);
        // Step 2. The class-guard ladder has none.
        if !guard
            && ancestors
                .iter()
                .any(|a| self.const_candidate_bound(&format!("{a}::{name}")))
        {
            return true;
        }
        // Step 2.5. Only a path has one.
        let Some((head, rest)) = name.split_once("::") else {
            return false;
        };
        // The reference takes ONE head owner: the first nesting hit, else
        // the first ancestor hit in whichever order `bounded_agreed_hit`
        // settles on. The port cannot always tell which order that is, so
        // every foreign candidate owner is tried, and a tail hit under any of
        // them declines. The decline set is then a superset of the one-owner
        // walk's.
        //
        // A foreign owner is not the top-level `head`, so any hit for the next
        // segment walks somewhere other than the bundled path. A miss there
        // and in the owner's ancestors ends the walk (nil), and step 3
        // answers with the bundled class.
        let mut segments = rest.split("::");
        let next = segments.next().unwrap_or(rest);
        let next_is_last = segments.next().is_none();
        let hit = |scope: &str| {
            let candidate = format!("{scope}::{next}");
            if guard && next_is_last {
                // The guard walk's `known` is `class_known_to_scope?`: a
                // value constant there (`Lib::Digest::SHA256 = 1`) does
                // not stop it.
                self.const_class_known(&candidate)
            } else {
                self.const_candidate_bound(&candidate) || self.const_namespace_known(&candidate)
            }
        };
        self.foreign_path_head_owners(head, &nesting, &ancestors)
            .iter()
            .any(|owner| hit(owner) || self.const_ancestor_scopes(owner).iter().any(|a| hit(a)))
    }

    /// `path_head_owner`'s candidates other than the top-level `head`:
    /// every nesting entry (innermost first) and then every ancestor scope
    /// whose `<scope>::<head>` can own constants. The reference picks the
    /// first one in its settled order. Empty when the head resolves only at
    /// the top level (or nowhere): then rung 2.5 walks the bundled path
    /// itself, or nothing.
    fn foreign_path_head_owners(
        &self,
        head: &str,
        nesting: &[String],
        ancestors: &[String],
    ) -> Vec<String> {
        nesting
            .iter()
            .map(|entry| format!("{entry}::{head}"))
            .chain(ancestors.iter().map(|a| format!("{a}::{head}")))
            .filter(|candidate| self.const_namespace_known(candidate))
            .collect()
    }

    /// `constant_type_at` answers for `candidate`: a class registry or
    /// project-discovered class, an in-source value, an RBS constant, or
    /// a project `=` write (the census `WRITTEN_CANDIDATE` stop).
    fn const_candidate_bound(&self, candidate: &str) -> bool {
        self.source.project_declares_nested_constant(candidate)
            || self.source.knows_discovered_class(candidate)
            || self.source.constant_write_candidates_contains(candidate)
            || self.index.knows_qualified_class(candidate)
            || self.index.is_qualified_project_sig_class(candidate)
            || self.index.constant_type(candidate).is_some()
    }

    /// `class_known_to_scope?`: an RBS/sig class or a project-discovered
    /// class (declared, compact-synthesized or meta-new).
    fn const_class_known(&self, candidate: &str) -> bool {
        self.index.knows_qualified_class(candidate)
            || self.index.is_qualified_project_sig_class(candidate)
            || self.source.knows_discovered_class(candidate)
    }

    /// `namespace_known?`: an RBS/sig class or module, or a project
    /// namespace (`known_project_namespace?`).
    fn const_namespace_known(&self, candidate: &str) -> bool {
        self.index.knows_qualified_class(candidate)
            || self.index.is_qualified_project_sig_class(candidate)
            || self.source.known_project_namespace(candidate)
    }

    /// Every project ancestor constant scope of `class` that any of
    /// `agreed_ancestor_hit`'s worlds may consult (the chain's, its retro
    /// world's, master's). The rung picks one world. A decline-only
    /// predicate takes their union.
    fn const_ancestor_scopes(&self, class: &str) -> std::rc::Rc<Vec<String>> {
        if let Some(hit) = self.const_ancestor_scopes.borrow().get(class) {
            return hit.clone();
        }
        let mut out: Vec<String> = Vec::new();
        let mut add = |names: Vec<String>| {
            for name in names {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        };
        match self.source.constant_scope_worlds(class) {
            ConstantScopeWorlds::Settled { scopes, retro } => {
                add(scopes);
                add(retro.unwrap_or_default());
            }
            ConstantScopeWorlds::Master(scopes) => add(scopes),
        }
        add(self.source.master_constant_scopes(class));
        let out = std::rc::Rc::new(out);
        self.const_ancestor_scopes
            .borrow_mut()
            .insert(class.to_string(), out.clone());
        out
    }
}

/// `Module.nesting` from the use site's prefix and header boundaries,
/// innermost first: one entry per declaration header, so a compact
/// `class Foo::Bar` contributes `Foo::Bar` alone and never `Foo` (Ruby's
/// cref; the #682 reading the C5 gates already use). Boundaries that do not
/// describe `prefix` (a Typer without the driver's scopes) fall back to
/// every initial run, which offers extra candidates and so only declines.
fn nesting_entries(prefix: &[String], boundaries: &[usize]) -> Vec<String> {
    let lengths: Vec<usize> = if boundaries.last() == Some(&prefix.len()) {
        boundaries.iter().copied().filter(|&b| b >= 1 && b <= prefix.len()).collect()
    } else {
        (1..=prefix.len()).collect()
    };
    lengths.iter().rev().map(|&len| prefix[..len].join("::")).collect()
}
