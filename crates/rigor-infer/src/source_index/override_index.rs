//! ADR-35 slice 1: the lexically-qualified override index (Pass 1b, its merge replay and MRO
//! ancestor walks), and the per-file lexical scopes that mirror it.

use std::collections::HashSet;

use rigor_parse::{LoweredAst, Node, NodeId, Visibility};

use super::{HarvestedOverrideClass, OverrideClass, SourceIndex, OVERRIDE_ANCESTOR_WALK_LIMIT};

impl SourceIndex {
    /// The IMMEDIATE class/module children the analysed SOURCE declares under
    /// the namespace `parent_fqn`, as `(leaf name, is_module)` — the project-side
    /// twin of [`CoreIndex::namespace_children`], which answers the same question
    /// over the RBS qualified registry.
    ///
    /// Contract, mirrored on that method deliberately so the LSP's `Foo::`
    /// completion can union the two without reconciling two shapes:
    ///
    /// * **Immediate children only** — a grandchild (`Foo::Bar::Baz` under
    ///   `Foo`) is skipped, exactly as the RBS side skips it and as the
    ///   reference's `enumerate_constant_children` does.
    /// * **`is_module` is the DECLARED kind** (`module Foo` ⇒ `true`), taken
    ///   first-write-wins from the first declaration the merge replayed.
    /// * **Deterministic, name-sorted order** — a `BTreeMap` collect, the same
    ///   ordering the RBS path already produces.
    ///
    /// Read-only and read by NOBODY else: it enumerates the ADR-35 lexically
    /// qualified override registry, which is the only project-wide table keyed
    /// by FULLY-QUALIFIED name (the collapsed `classes` map cannot answer a
    /// namespace question — `Foo::Bar` and `Baz::Bar` share the key `Bar`).
    ///
    /// [`CoreIndex::namespace_children`]: rigor_index::CoreIndex::namespace_children
    pub fn namespace_children(&self, parent_fqn: &str) -> Vec<(&str, bool)> {
        let prefix = format!("{parent_fqn}::");
        let mut set: std::collections::BTreeMap<&str, bool> = std::collections::BTreeMap::new();
        for (qual, entry) in &self.override_classes {
            let Some(leaf) = qual.strip_prefix(prefix.as_str()) else {
                continue;
            };
            if leaf.is_empty() || leaf.contains("::") {
                continue;
            }
            set.insert(leaf, entry.is_module);
        }
        set.into_iter().collect()
    }

    /// ADR-35 slice 1: the discovered instance-method VISIBILITY of `method` on
    /// the QUALIFIED project class `class` (its OWN table only — not inherited).
    /// `None` when `class` is not in the override index or does not record
    /// `method`.
    pub fn method_visibility(&self, class: &str, method: &str) -> Option<Visibility> {
        let entry = self.override_classes.get(class)?;
        entry.method_visibilities.get(method)?;
        // Issue #473: one answer only when every file that writes the slot
        // ends on the same value.
        let mut values = entry.file_visibilities.get(method)?.iter().map(|&(_, v)| v);
        let first = values.next()?;
        values.all(|v| v == first).then_some(first)
    }

    /// ADR-35 slice 1: the NEAREST project ancestor of the QUALIFIED class
    /// `class` that DEFINES the instance method `method`, paired with that
    /// ancestor's discovered visibility for `method` (`None` when the ancestor
    /// defines the method but its visibility is UNKNOWN — e.g. `private def` /
    /// dynamic form).
    ///
    /// MRO-ordered breadth-first walk over the LEXICALLY-QUALIFIED override index:
    /// included / prepended modules FIRST, then the superclass (Ruby's MRO
    /// ordering). Each ancestor name is resolved against the subclass's lexical
    /// nesting (the reference's `resolve_override_ancestor_name`) and dropped if
    /// it names no PROJECT class (RBS / third-party ancestors are NOT walked —
    /// slice-1 carve-out). Cycle-guarded and capped at
    /// [`OVERRIDE_ANCESTOR_WALK_LIMIT`] visited nodes (returns `None` past the cap
    /// — a missed witness, never an FP).
    ///
    /// An ancestor DEFINES `method` when it appears in that ancestor's own
    /// `methods` set OR its `method_visibilities` table; the walk STOPS at the
    /// first such ancestor.
    ///
    /// ## The zero-FP keystones (do NOT weaken)
    ///
    /// 1. **Lexical qualification.** The index is keyed by FULL qualified name, so
    ///    a nested `module Params` in `IssuableFinder` is `IssuableFinder::Params`
    ///    — it never merges with `Groups::Params`. Collapsing them invented
    ///    phantom ancestors / methods (the gitlab-foss FP cluster).
    /// 2. **Never synthesize Public.** The returned visibility is the ancestor's
    ///    RECORDED entry or `None`. The caller must treat `None` as "cannot prove
    ///    a reduction" and STAY SILENT — never fabricate `Public` from a missing
    ///    entry (the reference's Mastodon 160 → 35 cluster).
    pub fn nearest_ancestor_defining(
        &self,
        class: &str,
        method: &str,
    ) -> Option<(String, Option<Visibility>)> {
        let mut queue: Vec<String> = self.override_ancestor_names(class);
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(class.to_string());
        let mut visited = 0usize;

        while !queue.is_empty() {
            let current = queue.remove(0);
            if !seen.insert(current.clone()) {
                continue;
            }
            visited += 1;
            if visited > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return None; // cap exceeded ⇒ decline (never an FP).
            }
            if let Some(entry) = self.override_classes.get(&current) {
                let defines = entry.methods.contains(method)
                    || entry.method_visibilities.contains_key(method);
                if defines {
                    // Stop at the nearest defining ancestor; its visibility may be
                    // None (unknown) — the caller treats unknown as "cannot prove".
                    return Some((current.clone(), self.method_visibility(&current, method)));
                }
                // Not defined here ⇒ enqueue this ancestor's own ancestors.
                for next in self.override_ancestor_names(&current) {
                    queue.push(next);
                }
            }
        }
        None
    }

    /// Upstream v0.4.1 (rigortype/rigor#1578, #1606, #1623, #1631): the
    /// override lints' parent read — the nearest project ancestor AFTER
    /// `class` on its Ruby-order chain that defines `method`, with its
    /// recorded visibility (`None` = unknown, never synthesized), read only
    /// where `DefinerResolution` would answer `Known`: no unpositioned or
    /// multi-file mixin it cannot discharge, no fork, no external ahead of
    /// the parent that may define the name, no `possible` def or contested
    /// visibility on the way. Every other case is `None` (silent).
    pub fn override_parent(
        &self,
        core: &rigor_index::CoreIndex,
        class: &str,
        method: &str,
    ) -> Option<(String, Option<Visibility>)> {
        // The override answer reads the def-node / visibility slots
        // (`reads_visibility`), so supersede and replaced-mark contests
        // decline too (rigor-rs#492 / upstream #2013 `possible?`).
        let owner = self.settled_definer(core, class, method, true, true, |n| {
            self.override_classes.get(n).is_some_and(|e| {
                e.methods.contains(method) || e.method_visibilities.contains_key(method)
            })
        })?;
        let vis = self.method_visibility(&owner, method);
        Some((owner, vis))
    }

    /// The direct PROJECT ancestors of the QUALIFIED `class`, resolved + ordered:
    /// each `include` / `prepend` (in source order) FIRST, then the `superclass`
    /// — Ruby's MRO ordering. Names that resolve to no project class (RBS /
    /// third-party) are dropped (slice-1 carve-out).
    pub(crate) fn override_ancestor_names(&self, class: &str) -> Vec<String> {
        let Some(entry) = self.override_classes.get(class) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for inc in &entry.includes {
            if let Some(resolved) = self.resolve_override_ancestor(class, inc) {
                names.push(resolved);
            }
        }
        if let Some(sup) = &entry.superclass {
            if let Some(resolved) = self.resolve_override_ancestor(class, sup) {
                names.push(resolved);
            }
        }
        names
    }

    /// The WRITTEN ancestor names of `class` — `include`s/`prepend`s in
    /// source order, then the written `superclass` — UNRESOLVED (the raw
    /// spelling, `::`-prefix stripped). Unlike [`Self::override_ancestor_names`]
    /// nothing is dropped: a name with no project class is kept so the caller
    /// can ask it of the RBS surface — `rbs_ancestor_answers?`'s half of
    /// `self_type_answers?` (rigor-rs#368) needs `class C < StandardError` to
    /// see `StandardError`.
    pub(crate) fn written_ancestor_names(&self, class: &str) -> Vec<String> {
        let Some(entry) = self.override_classes.get(class) else {
            return Vec::new();
        };
        entry
            .includes
            .iter()
            .cloned()
            .chain(entry.superclass.iter().cloned())
            .map(|n| n.strip_prefix("::").unwrap_or(&n).to_string())
            .collect()
    }

    /// The WRITTEN `superclass` of `class` resolved to a project class, or
    /// `None` — the `mixins: false` ancestor edge the reference's
    /// `singleton_def_through_ancestors` follows: a subclass inherits its
    /// parent's class methods through the superclass link alone.
    pub(crate) fn project_superclass(&self, class: &str) -> Option<String> {
        let entry = self.override_classes.get(class)?;
        let sup = entry.superclass.as_ref()?;
        self.resolve_override_ancestor(class, sup)
    }

    /// [`Self::project_superclass`], falling back to the as-written name of a
    /// superclass the project does not declare (a `sig/`-only class).
    pub(crate) fn superclass_or_written(&self, class: &str) -> Option<String> {
        self.project_superclass(class).or_else(|| {
            let written = self.override_classes.get(class)?.superclass.as_deref()?;
            Some(written.trim_start_matches("::").to_string())
        })
    }

    /// The project classes `class`'s body `extend`s, resolved like an
    /// ancestor name — the reference's ScopeIndexer folds each into the
    /// extender's OWN singleton surface, so `extend M` makes `M`'s INSTANCE
    /// methods callable on `C` the class object.
    pub(crate) fn extended_names(&self, class: &str) -> Vec<String> {
        let Some(entry) = self.override_classes.get(class) else {
            return Vec::new();
        };
        entry
            .extends
            .iter()
            .filter_map(|raw| self.resolve_override_ancestor(class, raw))
            .collect()
    }

    /// Resolve an as-written ancestor name against the subclass's lexical
    /// nesting, returning the QUALIFIED project class name it names, or `None` if
    /// it names no project class. Mirrors the reference's
    /// `resolve_override_ancestor_name`: try `<prefix>::<raw>` for each enclosing
    /// scope of the subclass, longest-prefix first, falling back to the bare name.
    /// A leading `::` on the raw name is stripped (a top-level absolute path).
    /// Upstream v0.4.2 (ADR-121 WD7): whether the constant `raw`, read in the
    /// lexical scope `prefix`, names a class or module the PROJECT declares
    /// (the reference's `project_module?`; Ruby's lexical lookup, longest
    /// prefix first). A `false` reads as "a module whose refinements nothing
    /// here can read", the declining side.
    pub fn declares_constant_at(&self, prefix: &[String], raw: &str) -> bool {
        self.resolve_declared_constant_at(prefix, raw).is_some()
    }

    /// The QUALIFIED name of the project class or module the constant `raw`
    /// names when read in the lexical scope `prefix` (longest prefix first),
    /// or `None` when the project declares none — the lookup
    /// [`Self::declares_constant_at`] answers.
    pub fn resolve_declared_constant_at(&self, prefix: &[String], raw: &str) -> Option<String> {
        if let Some(rooted) = raw.strip_prefix("::") {
            return self.override_classes.contains_key(rooted).then(|| rooted.to_string());
        }
        (0..=prefix.len()).rev().find_map(|i| {
            let candidate = if i == 0 {
                raw.to_string()
            } else {
                format!("{}::{}", prefix[..i].join("::"), raw)
            };
            self.override_classes.contains_key(&candidate).then_some(candidate)
        })
    }

    /// Upstream v0.4.3 (#1836): the `refine(T) { def … }` rows of the project
    /// module `module` (qualified). Empty for a name the project does not
    /// declare or that refines nothing.
    pub fn refinements_of(&self, module: &str) -> &[super::Refinement] {
        self.override_classes
            .get(module)
            .map(|e| e.refines.as_slice())
            .unwrap_or(&[])
    }

    /// Whether the project's FIRST declaration of `qualified` was a `module`
    /// (`None` when the project declares no such class or module).
    pub fn project_declares_module(&self, qualified: &str) -> Option<bool> {
        self.override_classes.get(qualified).map(|e| e.is_module)
    }

    pub(crate) fn resolve_override_ancestor(&self, subclass: &str, raw: &str) -> Option<String> {
        // `ancestor_name_candidates`: a ROOTED ancestor spelling is anchored
        // at the top level and has no candidate list.
        if let Some(rooted) = raw.strip_prefix("::") {
            return self.override_classes.contains_key(rooted).then(|| rooted.to_string());
        }
        // The recorded declaration-site crefs (`discovered_header_nestings`)
        // answer a compact `class P::Foo` from the top level with no `P`
        // rung — the peel below would otherwise resolve `< Foo` to the
        // subclass `P::Foo` itself.
        let resolve_chain = |chain: &[String]| -> Option<String> {
            chain
                .iter()
                .map(|entry| format!("{entry}::{raw}"))
                .chain(std::iter::once(raw.to_string()))
                .find(|candidate| self.override_classes.contains_key(candidate))
        };
        if let Some(bucket) = self.header_nestings.bucket(subclass) {
            if let Some(entries) = bucket.entries_for(Some(raw)) {
                let resolved: Vec<String> = entries
                    .chains()
                    .iter()
                    .filter_map(|chain| resolve_chain(chain))
                    .collect();
                let mut unique = resolved.clone();
                unique.sort();
                unique.dedup();
                if unique.len() > 1 {
                    return None;
                }
                if let Some(answer) = unique.into_iter().next() {
                    return Some(answer);
                }
                return None;
            }
        }
        let segments: Vec<&str> = subclass.split("::").collect();
        // `peeled_header_nesting`: every proper prefix of the qualified
        // name, innermost first, then the bare spelling.
        for i in (1..segments.len()).rev() {
            let candidate = format!("{}::{}", segments[..i].join("::"), raw);
            if self.override_classes.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        self.override_classes.contains_key(raw).then(|| raw.to_string())
    }

    /// Fold one (re)definition of a QUALIFIED override class into the index.
    // too_many_arguments: the folded surface (methods, visibilities,
    // ancestors, kind) is one record's fields — a bundle struct would just
    // rename the argument list.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ingest_override_class(
        &mut self,
        file: usize,
        qualified: &str,
        superclass: Option<String>,
        methods: &[String],
        method_visibilities: &[(String, Visibility)],
        visibility_remarks: &[(String, Visibility)],
        includes: &[String],
        extends: &[String],
        is_module: bool,
        refines: &[super::Refinement],
    ) {
        // `or_insert_with` (not `or_default`) so `is_module` is FIRST-WRITE-WINS
        // like `superclass`: a reopen never re-decides the kind.
        let entry = self
            .override_classes
            .entry(qualified.to_string())
            .or_insert_with(|| OverrideClass { is_module, ..OverrideClass::default() });
        if entry.superclass.is_none() {
            entry.superclass = superclass;
        }
        for m in methods {
            entry.methods.insert(m.clone());
        }
        // Issue #473: the body's re-marks of names it does not record come
        // first (each precedes any write the body makes to that name), then
        // its own table. Within one file the later write wins; a re-mark only
        // re-marks, it never makes the class a definer.
        let mut write = |m: &String, vis: Visibility, defines: bool| {
            let per_file = entry.file_visibilities.entry(m.clone()).or_default();
            match per_file.iter_mut().find(|(f, _)| *f == file) {
                Some(slot) => slot.1 = vis,
                None => per_file.push((file, vis)),
            }
            // A re-mark of an ALIAS-ADOPTED name (`private :m` after
            // `alias_method :m, :z`) also writes the slot — the name is a
            // definer (rigor-rs#458).
            if defines || entry.method_visibilities.contains_key(m) || entry.methods.contains(m) {
                entry.method_visibilities.insert(m.clone(), vis);
            }
        };
        for (m, vis) in visibility_remarks {
            write(m, *vis, false);
        }
        for (m, vis) in method_visibilities {
            write(m, *vis, true);
        }
        for inc in includes {
            if !entry.includes.contains(inc) {
                entry.includes.push(inc.clone());
            }
        }
        for ext in extends {
            if !entry.extends.contains(ext) {
                entry.extends.push(ext.clone());
            }
        }
        entry.refines.extend(refines.iter().cloned());
    }
}

/// The visibility table the override lint reads a PARENT from: the body's own
/// table with the slots the reference writes `private` for a `module_function`
/// call applied (upstream v0.4.5 #2055, `ModuleFunctionState.
/// instance_visibility`). The overriding side keeps the plain table (the
/// reference skips a module function's own def there, #1569).
fn parent_visibilities(
    table: &[(String, Visibility)],
    module_function: &[(String, Visibility)],
) -> Vec<(String, Visibility)> {
    let mut out = table.to_vec();
    for (name, vis) in module_function {
        match out.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = *vis,
            None => out.push((name.clone(), *vis)),
        }
    }
    out
}

/// ADR-35 slice 1: recursively collect the LEXICALLY-QUALIFIED override classes
/// from `ast`, starting at `node` under the lexical `prefix` (the enclosing
/// class/module name segments). A `ClassDef`/`ModuleDef` appends a
/// [`HarvestedOverrideClass`] keyed by `prefix + name`, then recurses into its
/// body with the extended prefix so a nested class/module is fully qualified.
/// Other nodes recurse over their direct children only enough to reach nested
/// class/module bodies (handled via the explicit body lists below).
///
/// Reads ONE file and accumulates nothing: the first-write-wins semantics for
/// visibilities + superclass and the ordered append-with-dedup for includes are
/// the MERGE's ([`SourceIndex::ingest_override_class`]), replaying `out` in file
/// order. That is why `out` must stay in walk order.
pub(crate) fn collect_override_classes(
    ast: &LoweredAst,
    node: NodeId,
    prefix: &[String],
    direct_includes: &[((usize, usize), Vec<String>)],
    out: &mut Vec<HarvestedOverrideClass>,
) {
    walk_override_classes(ast, node, prefix, prefix, direct_includes, out);
}

/// [`collect_override_classes`]' walk. `prefix` is the DECLARATION-site
/// prefix (K4, #1184: a `::`-rooted header resets it, so the row's
/// `qualified` key and every nested row's key follow
/// `Source::ConstantPath.declaration_prefix`); `lex_prefix` is master's
/// lexical peel, which never resets. K5 (#1185) keys `decl_ns` by the
/// reset `prefix` (not `lex_prefix`): it feeds `nested_constant_namespaces`
/// / `toplevel_constants`, and the ConstantRead ladder walks `[Rooted,
/// Outer]` so `class String` inside `module Outer; class ::Rooted` shadows
/// as `Rooted::String`. The peel still cannot spell that pair — K6 keeps
/// [`collect_lexical_scopes`] on it.
fn walk_override_classes(
    ast: &LoweredAst,
    node: NodeId,
    prefix: &[String],
    lex_prefix: &[String],
    direct_includes: &[((usize, usize), Vec<String>)],
    out: &mut Vec<HarvestedOverrideClass>,
) {
    match ast.get(node) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                walk_override_classes(ast, child, prefix, lex_prefix, direct_includes, out);
            }
        }
        Node::ClassDef {
            name,
            rooted,
            superclass_path,
            methods,
            method_visibilities,
            module_function_visibilities,
            visibility_remarks,
            includes,
            body,
            ..
        } => {
            if name.is_empty() {
                return;
            }
            // K4 (#1184), switch ON: a `::`-rooted header RESETS the walk's
            // prefix (`Source::ConstantPath.declaration_prefix`, the
            // reference's `decl_body_context`): the override row and the
            // body's recursion key under the re-anchored name), so `class C; class ::Y; include M` files `M` on the
            // TOPLEVEL `Y` Ruby reopens — not on `C::Y`, where it merged
            // with the lexically nested declaration and fired a subclass
            // the mixin never reached (#968). K5 keys `decl_ns` by `base`.
            let base: &[String] = if rigor_parse::DECL_SITE_NESTING_SWITCH && *rooted {
                &[]
            } else {
                prefix
            };
            let qualified = qualify(base, name);
            let mut methods = methods.to_vec();
            methods.extend(alias_adopted_methods(ast, body, &methods));
            let decl_span = ast.get(node).span();
            let expanded_includes: Vec<String> = direct_includes
                .iter()
                .find(|(span, _)| *span == decl_span)
                .map(|(_, names)| names.clone())
                .unwrap_or_else(|| includes.to_vec());
            out.push(HarvestedOverrideClass {
                qualified: qualified.clone(),
                decl_ns: decl_namespace(base, name),
                superclass: superclass_path.clone(),
                methods,
                method_visibilities: parent_visibilities(method_visibilities, module_function_visibilities),
                visibility_remarks: visibility_remarks.to_vec(),
                includes: expanded_includes,
                extends: collect_body_extends(ast, body),
                is_module: false,
                refines: Vec::new(),
            });
            // rigor-rs#878 review: `Module.nesting` entries are AS-WRITTEN
            // scope names — `class Float::Sub` contributes `Float::Sub`,
            // not `Float` + `Sub` (see [`collect_lexical_scopes`]).
            let child_prefix = {
                let mut p = base.to_vec();
                p.push(name.clone());
                p
            };
            let child_lex = {
                let mut p = lex_prefix.to_vec();
                p.push(name.clone());
                p
            };
            for &child in body {
                walk_override_classes(ast, child, &child_prefix, &child_lex, direct_includes, out);
            }
        }
        Node::ModuleDef {
            name,
            rooted,
            methods,
            method_visibilities,
            module_function_visibilities,
            visibility_remarks,
            includes,
            body,
            ..
        } => {
            if name.is_empty() {
                return;
            }
            // K4 (#1184): the rooted reset above, for the module arm.
            let base: &[String] = if rigor_parse::DECL_SITE_NESTING_SWITCH && *rooted {
                &[]
            } else {
                prefix
            };
            let qualified = qualify(base, name);
            let mut methods = methods.to_vec();
            methods.extend(alias_adopted_methods(ast, body, &methods));
            let decl_span = ast.get(node).span();
            let expanded_includes: Vec<String> = direct_includes
                .iter()
                .find(|(span, _)| *span == decl_span)
                .map(|(_, names)| names.clone())
                .unwrap_or_else(|| includes.to_vec());
            out.push(HarvestedOverrideClass {
                qualified: qualified.clone(),
                decl_ns: decl_namespace(base, name),
                superclass: None,
                methods,
                method_visibilities: parent_visibilities(method_visibilities, module_function_visibilities),
                visibility_remarks: visibility_remarks.to_vec(),
                includes: expanded_includes,
                extends: collect_body_extends(ast, body),
                is_module: true,
                // Refined by [`super::refine_walk::scan_refinements`],
                // attached in `harvest` once every entry is collected.
                refines: Vec::new(),
            });
            // rigor-rs#878 review: `Module.nesting` entries are AS-WRITTEN
            // scope names — `class Float::Sub` contributes `Float::Sub`,
            // not `Float` + `Sub` (see [`collect_lexical_scopes`]).
            let child_prefix = {
                let mut p = base.to_vec();
                p.push(name.clone());
                p
            };
            let child_lex = {
                let mut p = lex_prefix.to_vec();
                p.push(name.clone());
                p
            };
            for &child in body {
                walk_override_classes(ast, child, &child_prefix, &child_lex, direct_includes, out);
            }
        }
        // Any other node: a nested class/module only appears as a DIRECT body
        // statement of a class/module/program (mirroring the reference's
        // `record_def_visibility`/qualification, which only qualifies through
        // class/module bodies). We deliberately do NOT descend into method
        // bodies / control flow — a def-nested class is out of slice-1 scope.
        _ => {}
    }
}

/// `alias`/`alias_method` names adopted by the override definer table
/// (rigor-rs#458): the NEW name joins `methods` when the OLD name is defined
/// earlier in the same body — a `def` above it, or a name an earlier alias
/// already adopted (a chained `alias n m`). A dangling or forward-targeted
/// alias names nothing: `alias m z` alone — or before `def z` — does not
/// make `M` `m`'s definer, matching the oracle's `overrides B#m` on it.
fn alias_adopted_methods(
    ast: &LoweredAst,
    body: &[NodeId],
    methods: &[String],
) -> Vec<String> {
    // Walk statements in SOURCE order with a running defined set: an alias
    // whose target has not yet been defined names nothing (`alias m z`
    // before `def z` still fires `overrides B#m` on the oracle), while a
    // chained `alias n m` adopts through an `m` adopted above it.
    let mut defined: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for &child in body {
        // A `def` counts in source order — directly (`def z`), or as the
        // ARGUMENT of a visibility call (`private def z` lowers to a Call
        // carrying the Definition node, rigor-rs#458 review).
        let def_name_of = |n: &Node| match n {
            Node::Definition {
                name: Some(name),
                receiver_def_name: None,
                singleton_name: None,
                ..
            } => Some(name.clone()),
            _ => None,
        };
        let mut mark_defined = |name: Option<String>| {
            if let Some(name) = name {
                if !defined.contains(&name) {
                    defined.push(name);
                }
            }
        };
        mark_defined(def_name_of(ast.get(child)));
        if let Node::Call { args, .. } = ast.get(child) {
            let arg_defs: Vec<String> = args
                .iter()
                .filter_map(|a| def_name_of(ast.get(*a)))
                .collect();
            for name in arg_defs {
                mark_defined(Some(name));
            }
        }
        let (new, old) = match ast.get(child) {
            Node::Alias {
                new_name, old_name, ..
            } => (
                super::def_attribution::literal_method_name(ast, *new_name),
                super::def_attribution::literal_method_name(ast, *old_name),
            ),
            Node::Call {
                receiver: None,
                method,
                args,
                ..
            } if method == "alias_method" && args.len() == 2 => (
                super::def_attribution::literal_method_name(ast, args[0]),
                super::def_attribution::literal_method_name(ast, args[1]),
            ),
            _ => continue,
        };
        if let (Some(new), Some(old)) = (new, old) {
            let defined_here = defined.contains(&old) || out.contains(&old);
            if defined_here && !methods.contains(&new) && !out.contains(&new) {
                out.push(new.clone());
            }
        }
    }
    out
}

/// The CONSTANT names a class/module body's direct `extend <Const>` calls
/// take — the `extend` half of the singleton ancestor surface the reference's
/// ScopeIndexer folds into the extender's own singleton entries. Same
/// direct-statement discipline as the parser's `include`/`prepend` capture.
/// The `refine` table rows (`refine(T) { … }`) are harvested by
/// [`super::refine_walk::scan_refinements`], which also walks the
/// `def`-context placements this old direct-statement scan could not see
/// (rigor-rs#446).
fn collect_body_extends(ast: &LoweredAst, body: &[NodeId]) -> Vec<String> {
    let mut out = Vec::new();
    for &child in body {
        let Node::Call {
            receiver: None,
            method,
            args,
            ..
        } = ast.get(child)
        else {
            continue;
        };
        if method != "extend" {
            continue;
        }
        for &arg in args {
            if let Node::ConstantRead { name, .. } = ast.get(arg) {
                if !name.is_empty() {
                    out.push(name.strip_prefix("::").unwrap_or(name).to_string());
                }
            }
        }
    }
    out
}

/// ADR-35 slice 1: join a lexical `prefix` and a (possibly already-namespaced)
/// declaration `name` into a fully-qualified name. A `name` that is itself a
/// path (`Foo::Bar` declared inside `Outer`) qualifies to `Outer::Foo::Bar`,
/// matching Ruby's lexical constant resolution for the declaration head.
pub(crate) fn qualify(prefix: &[String], name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{}::{}", prefix.join("::"), name)
    }
}

/// Split a qualified name into its segment vector (`"A::B" -> ["A", "B"]`), used
/// as the child lexical prefix when recursing into a class/module body.
pub(crate) fn split_qualified(qualified: &str) -> Vec<String> {
    qualified.split("::").map(|s| s.to_string()).collect()
}

/// rigor-rs#878 review — the declaration namespace a `nested_constant_namespaces`
/// entry records: the enclosing lexical chain (atomic `Module.nesting`
/// entries) plus the declaration name's LEADING `::` segments. For
/// `module M; class A` → `["M"]`; for `class A::B` at top level →
/// `["A"]`; for `class K` inside `class Float::Sub` → `["Float::Sub"]` —
/// the chain `["Float::Sub"]` vs the `["Float", "Sub"]` a
/// `split("::")` on the qualified string would give, which wrongly
/// answers `Float::K`-family candidates Ruby never consults.
pub(crate) fn decl_namespace(prefix: &[String], name: &str) -> Vec<String> {
    let mut ns = prefix.to_vec();
    let segs = split_qualified(name);
    ns.extend_from_slice(&segs[..segs.len().saturating_sub(1)]);
    ns
}

/// C1: the per-file lexical class/module SCOPES — each `(span, qualified segment
/// vector)` — so a `ConstantRead`'s use-site lexical prefix can be recovered by
/// span containment (the innermost enclosing scope). Mirrors the qualification
/// walk of [`collect_override_classes`]; computed once per analyzed
/// file and threaded into the [`Typer`] so its `ConstantRead` arm can consult
/// [`SourceIndex::constant_shadowed`] with the correct lexical prefix.
///
/// [`Typer`]: crate::Typer
pub fn lexical_scopes(ast: &LoweredAst) -> Vec<(rigor_parse::Span, Vec<String>)> {
    let mut out = Vec::new();
    collect_lexical_scopes(ast, ast.root(), &[], &mut out);
    out
}

/// The span of every METHOD body in the file (`def x` / `def self.x`), excluding
/// `class << X` bodies (which are class scopes, not method scopes).
///
/// A Ruby method body is an independent LOCAL scope: it never sees the enclosing
/// file's locals. Prism already encodes that for a bare name — `s` inside a `def`
/// lowers to a CALL, not a `LocalVariableRead`, when the def does not bind `s` —
/// so the only reads that survive into a body are its own parameters and writes.
/// The flat top-level env is keyed by NAME alone, though, so a parameter that
/// happens to share a name with a top-level local (`s = 'a'` at file scope,
/// `def go(s)` below it) used to read the top-level local's TYPE. That is what
/// produced the `wrong-arity`/`undefined-method` FPs on rigor-survey
/// `Ruby/data_structures/hash_table/anagram_checker.rb`.
///
/// Callers use these spans to withhold the top-level env from a use site inside
/// a method body. Span-containment (not a structural walk) is orphan-proof — the
/// same discipline as [`lexical_scopes`] and the dead-assignment collector.
pub fn method_body_spans(ast: &LoweredAst) -> Vec<rigor_parse::Span> {
    ast.iter()
        .filter_map(|(_, n)| match n {
            Node::Definition { is_singleton_class: false, span, .. } => Some(*span),
            _ => None,
        })
        .collect()
}

fn collect_lexical_scopes(
    ast: &LoweredAst,
    node: NodeId,
    prefix: &[String],
    out: &mut Vec<(rigor_parse::Span, Vec<String>)>,
) {
    match ast.get(node) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                collect_lexical_scopes(ast, child, prefix, out);
            }
        }
        Node::ClassDef { name, body, span, .. } | Node::ModuleDef { name, body, span, .. } => {
            if name.is_empty() {
                return; // un-namable (dynamic constant / `class << self`) ⇒ skip.
            }
            // rigor-rs#878 review: a scope contributes ONE `Module.nesting`
            // entry — its AS-WRITTEN name, `::`-segments included. Splitting
            // `class Float::Sub` into `["Float", "Sub"]` invented a `Float`
            // nesting level Ruby never consults (`Float::DIG` answered for
            // `DIG` inside `class Float::Sub`, an oracle-silent FP). The
            // qualified name is unchanged: `qualify(&["Float::Sub"], x)` ==
            // `qualify(&["Float", "Sub"], x)`.
            //
            // K4/K5 (#1184/#1185): this walk stays the peel — it is the K6
            // (guard / Const.m) candidate chain. ConstantRead uses the K1
            // nesting table (`[Rooted, Outer]` for `module Outer; class
            // ::Rooted`) behind `LEXICAL_CONST_READ_SWITCH`. Resetting this
            // prefix to `["Rooted"]` would drop the `Outer` rung.
            let mut segs = prefix.to_vec();
            segs.push(name.clone());
            out.push((*span, segs.clone()));
            for &child in body {
                collect_lexical_scopes(ast, child, &segs, out);
            }
        }
        _ => {}
    }
}
