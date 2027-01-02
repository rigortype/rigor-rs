//! Issue #92: `build` / `build_project`, the per-file `harvest` (parallel) and the serial `merge`
//! that replays it and runs every cross-file pass.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};

use rigor_index::CoreIndex;
use rigor_parse::{FileKey, LoweredAst, Node};

use super::{
    collect_declared_names, collect_literal_constants, collect_meta_new_writes,
    collect_override_classes, def_root_cx, qualify, DefKind,
    constant_mutations, file_orphan_defs, infer_method_returns, invert_definers, walk_defs,
    walk_fold_defs, ConstLit, DefTables, FileDefs, FoldDefs, FoldSite, FoldTail, Harvest, HarvestedClass,
    HarvestedFoldDef, SourceIndex, WrittenChain,
};

/// The last segment of a qualified project name, when the name sits below the
/// top level — the reference's `MixinConstantArguments.nested_segments`
/// (`name[(separator + 2)..]` after the last `::`).
fn record_nested_segment(segments: &mut HashSet<String>, name: &str) {
    if let Some((_, segment)) = name.rsplit_once("::") {
        if !segment.is_empty() {
            segments.insert(segment.to_string());
        }
    }
}

impl SourceIndex {
    /// Build from a lowered AST against the core (RBS) index. Collects every
    /// `ClassDef`/`ModuleDef` (source structure) and registers an instance-class
    /// id for every class we may type an instance of: each source class, and
    /// each `X.new` receiver constant whose `X` is RBS-known (so a `Pathname.new`
    /// instance carries identity even though `Pathname` is outside `CORE_CLASSES`).
    pub fn build(ast: &LoweredAst, core: &CoreIndex) -> Self {
        Self::build_project(&[ast], core)
    }

    /// [`Self::build`] with the run's `pre_eval:` registry installed before
    /// the passes run (see [`Self::merge_with_pre_eval`]).
    pub fn build_with_pre_eval(
        ast: &LoweredAst,
        core: &CoreIndex,
        pre_eval: Option<std::sync::Arc<super::PreEvalPatches>>,
    ) -> Self {
        Self::merge_with_pre_eval(&[(Self::harvest(ast, core), ast)], core, pre_eval)
    }

    /// Build a PROJECT-WIDE index from EVERY analyzed file's lowered AST. Class /
    /// module names are harvested from all `asts`, so [`knows_class`] answers
    /// project-wide — this is what lets the rules layer refuse to singleton-type a
    /// bare constant that the project itself defines elsewhere (e.g. a Rails model
    /// `Group`/`Report`), keeping cross-file constant typing false-positive-free.
    ///
    /// Constant registration is also project-wide and generalized: EVERY
    /// `Node::ConstantRead { name }` whose `name` is RBS-known (and not already a
    /// source class) gets a registry id, so `Time`/`Array`/... round-trip via
    /// [`class_id`]/[`class_name_for_id`] for singleton rendering. The original
    /// `X.new` registration is subsumed by this (its receiver is a `ConstantRead`).
    ///
    /// [`knows_class`]: SourceIndex::knows_class
    /// [`class_id`]: SourceIndex::class_id
    /// [`class_name_for_id`]: SourceIndex::class_name_for_id
    pub fn build_project(asts: &[&LoweredAst], core: &CoreIndex) -> Self {
        let files: Vec<(Harvest, &LoweredAst)> =
            asts.iter().map(|ast| (Self::harvest(ast, core), *ast)).collect();
        Self::merge(&files, core)
    }

    /// **Issue #92 — the PARALLEL half.** Everything one file contributes to a
    /// project index that is derivable from `(that file's AST, the FROZEN
    /// [`CoreIndex`])` alone: passes 1, 1b, 1c, 1d, 1e, C5a, 2 and the 4a walk.
    ///
    /// Reads no other file's state and no accumulated [`SourceIndex`] state, so
    /// it is safe to run inside the CLI's stage-1 rayon closure beside
    /// parse+lower. Nothing here decides anything: the ordered fields are
    /// REPLAYED by [`Self::merge`] in the caller's file order, and every
    /// cross-file gate (the constant single-assignment gate, the declaration-only
    /// set, tier-4b returns, the definers inversion, the interprocedural fold)
    /// runs there.
    pub fn harvest(ast: &LoweredAst, core: &CoreIndex) -> Harvest {
        let mut h = Harvest::default();

        // Pass 1: source class/module structure, in `ast.iter()` order (which IS
        // the registration ⇒ ClassId order once the merge replays it).
        for (_, node) in ast.iter() {
            match node {
                Node::ClassDef { name, superclass, methods, .. } => {
                    if name.is_empty() {
                        continue; // un-namable (dynamic constant) ⇒ skip.
                    }
                    h.source_classes.push(HarvestedClass {
                        name: name.clone(),
                        superclass: superclass.clone(),
                        methods: methods.to_vec(),
                    });
                }
                Node::ModuleDef { name, methods, .. } => {
                    if name.is_empty() {
                        continue;
                    }
                    // A module has no super.
                    h.source_classes.push(HarvestedClass {
                        name: name.clone(),
                        superclass: None,
                        methods: methods.to_vec(),
                    });
                }
                _ => {}
            }
        }

        // Pass 1b (ADR-35 slice 1): the LEXICALLY-QUALIFIED override index, by a
        // recursive walk with a nesting stack, so a nested `module Params` is
        // keyed `Outer::Params` (not the collapsed `Params`). This is what keeps
        // the override-visibility rule free of the name-collision false
        // positives. Kept entirely separate from the collapsed `classes` map —
        // no other rule is affected.
        let facts_for_includes = ast.ancestry_facts();
        collect_override_classes(
            ast,
            ast.root(),
            &[],
            &facts_for_includes.direct_mixin_includes,
            &mut h.override_classes,
        );
        h.header_nestings = crate::const_resolver::HeaderNestings::build(ast);
        h.def_node_candidates = super::literal_fold::collect_def_node_candidates(ast);

        // Upstream's refine census (rigor-rs#446): the file-wide
        // `RefineSelf` context walk — per-module rows, the `*`-charged
        // wildcard flag, and the refine-block activations the check-side
        // driver re-reads through `scan_refinements(ast)`.
        {
            let scan = super::refine_walk::scan_refinements(ast);
            h.targets_wildcard = scan.global_wildcard;
            for (owner, row) in scan.rows {
                if let Some(oc) = h
                    .override_classes
                    .iter_mut()
                    .find(|oc| oc.qualified == owner)
                {
                    oc.refines.push(row);
                }
            }
        }

        // Passes 1c + 1d (ADR-34; upstream `fb781023` / rigortype/rigor#1135 /
        // issue #141): PROJECT-WIDE toplevel method names (`toplevel_defs`,
        // for `call.unresolved-toplevel`) and per-class instance-method
        // declarations (`discovered_methods`) in ONE def-attribution walk —
        // the port of `walk_methods_and_def_nodes`. A `def`'s owner is not
        // always its lexical enclosure: inside `Recv.class_eval { def m }`
        // `m` belongs to `Recv` (it is NOT a toplevel def), inside
        // `K = Class.new { def m }` it belongs to `K`, inside an anonymous
        // factory block it stays toplevel (#319), and only an `Object` owner
        // collapses back to bare-callable. The merge still unions across
        // files so a `def` in one file resolves a call in another.
        let declared = collect_declared_names(ast);
        let mut tables = DefTables::default();
        let mut visited = HashSet::new();
        walk_defs(
            ast,
            &declared,
            &mut tables,
            &mut visited,
            ast.root(),
            &def_root_cx(),
        );
        // Orphan positions: defs lowered into the arena WITHOUT a child edge
        // `walk_defs` follows (range endpoints, def receivers, parameter
        // defaults, dynamic constant-path parents). The reference's
        // Prism-child walk reaches them; the port mirrors it span-wise.
        file_orphan_defs(ast, &declared, &visited, &mut tables);
        // rigor-rs#1310 — the instance-side Forwardable delegator names and
        // the literal `Struct.new` / `Data.define` member names the reference
        // records in `discovered_methods` alongside `attr_*` / `define_method`.
        // They join the same call-introduced tables so the merge's
        // `subtract_def_methods` still lets a plain `def` of the name win.
        {
            let facts = ast.ancestry_facts();
            for (owner, names) in facts
                .instance_forwardable
                .iter()
                .chain(facts.meta_members.iter())
            {
                if owner.is_empty() || names.is_empty() {
                    continue;
                }
                tables
                    .macro_methods
                    .entry(owner.clone())
                    .or_default()
                    .extend(names.iter().cloned());
                tables
                    .file_methods
                    .entry(owner.clone())
                    .or_default()
                    .extend(names.iter().cloned());
                if owner == "Object" {
                    tables.file_toplevel.extend(names.iter().cloned());
                }
            }
            for owner in &facts.meta_member_layouts {
                if !owner.is_empty() {
                    h.meta_member_layouts.insert(owner.clone());
                }
            }
        }
        // `apply_alias_def_nodes`: an `alias_method :new, :old` whose `old`
        // names a `def` hands the new name `old`'s def node — which the
        // merge's `subtract_def_methods` then strips cross-file. Resolving
        // against the COMPLETE per-file def table keeps it order-free.
        // `adopted` remembers each def-backed alias so Pass 4a's fold table
        // can adopt `old`'s captured tail for `new` below — the reference
        // folds an alias through the shared def node, so `T.new.cb_al` types
        // `upcase`'s return, not Dynamic (issue #187).
        let mut adopted: Vec<(String, String, String)> = Vec::new();
        for (key, new_name, old_name, at) in std::mem::take(&mut tables.pending_aliases) {
            if tables.def_names.get(&key).is_some_and(|defs| defs.contains(&old_name)) {
                tables.def_names.entry(key.clone()).or_default().insert(new_name.clone());
                // rigor-rs#185 — `settle_alias_slot`: the alias copies the def
                // its old name held AT the alias (the latest write before it),
                // so the new name's site is that def's line. An alias written
                // before any `def` of its old name copies nothing.
                let sites = tables.def_sites.entry(key.clone()).or_default();
                let copied = sites
                    .get(&old_name)
                    .and_then(|w| w.iter().filter(|(o, _)| *o < at).max_by_key(|(o, _)| *o))
                    .map(|&(_, line)| line);
                if let Some(line) = copied {
                    sites.entry(new_name.clone()).or_default().push((at, line));
                }
                tables
                    .file_methods
                    .entry(key.clone())
                    .or_default()
                    .insert(new_name.clone());
                if key == "Object" {
                    tables.file_toplevel.insert(new_name.clone());
                }
                adopted.push((key, new_name, old_name));
            }
        }
        h.toplevel_defs = std::mem::take(&mut tables.toplevel);
        h.toplevel_nil_q = tables.toplevel_nil_q;
        h.macro_methods = std::mem::take(&mut tables.macro_methods);
        h.def_names = std::mem::take(&mut tables.def_names);
        h.instance_reader_defs = std::mem::take(&mut tables.instance_reader_defs);
        // `record_def_node`'s later-wins slot: the last writer per name.
        h.def_sites = std::mem::take(&mut tables.def_sites)
            .into_iter()
            .map(|(owner, names)| {
                let lines = names
                    .into_iter()
                    .filter_map(|(name, w)| {
                        w.into_iter().max_by_key(|(o, _)| *o).map(|(_, line)| (name, line))
                    })
                    .collect();
                (owner, lines)
            })
            .collect();
        h.singleton_methods = std::mem::take(&mut tables.singleton_methods);
        h.module_function_singletons =
            std::mem::take(&mut tables.module_function_singletons);
        h.file_defs = FileDefs {
            toplevel: std::mem::take(&mut tables.file_toplevel),
            methods: std::mem::take(&mut tables.file_methods),
        };
        h.inline_rbs_declined_members = ast.inline_rbs_declined_members().to_vec();

        // rigor-rs#140: EVERY def name this file defines in any `def` form —
        // instance, `def self.x`, receiver-bearing — flattened with no
        // owner; the reference's `project_defines_anywhere?` union
        // (`block_call_timing.rb`).
        for (_, node) in ast.iter() {
            if matches!(node, Node::Definition { .. }) {
                h.defined_method_names.extend(def_names(node));
            }
        }

        // Pass 1e: the caller-side half of `MutationWidening` — which positional
        // parameter of each project method the method mutates in place. See
        // `mutated_params`.
        //
        // The candidate calls (a mutator on a bare local receiver) are
        // collected once, start-sorted, so each def reads only the calls
        // starting inside its span instead of rescanning the file
        // (rigor-rs#1103).
        let mut mutator_calls: Vec<(rigor_parse::Span, &str)> = ast
            .iter()
            .filter_map(|(_, inner)| {
                let Node::Call { receiver: Some(r), method, span: cspan, .. } = inner else {
                    return None;
                };
                if !crate::MUTATOR_METHODS.contains(&method.as_str()) {
                    return None;
                }
                let Node::LocalVariableRead { name: recv_name, .. } = ast.get(*r) else {
                    return None;
                };
                Some((*cspan, recv_name.as_str()))
            })
            .collect();
        mutator_calls.sort_unstable();
        for (_, node) in ast.iter() {
            let Node::Definition { params: Some(names), span, .. } = node else {
                continue;
            };
            if names.is_empty() {
                continue;
            }
            let lo = mutator_calls.partition_point(|(c, _)| c.0 < span.0);
            let hi = mutator_calls.partition_point(|(c, _)| c.0 <= span.1);
            for &(cspan, recv_name) in &mutator_calls[lo..hi] {
                if cspan.1 > span.1 {
                    continue; // not inside this def.
                }
                if let Some(i) = names.iter().position(|p| p == recv_name) {
                    // The def's NAME: a receiver-bearing def carries it in
                    // `receiver_def_name` / `singleton_name` instead.
                    for key in def_names(node) {
                        h.mutated_params.entry(key).or_default().insert(i);
                    }
                }
            }
        }

        // C5a: this file's lexically-qualified `CONST = <literal>` writes, in walk
        // order, with a per-file write COUNT per qualified name. The project-wide
        // single-assignment gate is the merge's job (see [`Self::merge`]); the
        // count is what lets it see an INTRA-file duplicate too.
        let mut seen_writes: HashMap<String, usize> = HashMap::new();
        // Issue #540 — the file's OWN mutation census, consulted as each write is
        // recorded (see `constant_mutations`).
        let mutations = constant_mutations(ast);
        collect_literal_constants(
            ast,
            ast.root(),
            &[],
            &mut h.constant_writes,
            &mut seen_writes,
            &mutations,
        );
        // Stage 2b: every constant this file ASSIGNS, by bare name — recorded
        // BEFORE the merge's C5 gates drop the non-literal / multiply-assigned
        // ones, because the RBS-object-constant arm must decline on those too.
        for w in &h.constant_writes {
            let bare = w.qualified.rsplit("::").next().unwrap_or(&w.qualified).to_string();
            h.constant_write_bare_names.insert(bare);
        }
        // `discovered_classes` (rigor-rs#672): every meta-new constant write,
        // at ANY position — `collect_class_decls` descends the whole tree,
        // and the or-write/path-write/`self::` shapes ride `UnmodeledWrite`.
        collect_meta_new_writes(ast, &declared, &mut h.discovered_decls, &mut h.discovered_names);

        // Pass 2: every `ConstantRead` whose `name` the FROZEN core knows, so the
        // merge can register an instance-class id for it. This lets both
        // `Pathname.new(...)` instances AND bare singleton constants (`Time`,
        // `Array`, ...) carry a registry identity that round-trips for rendering.
        //
        // ADR-0042 Slice 2: a QUALIFIED RBS-known constant read (`ERB::Util`)
        // counts too, so it carries a registry id that round-trips for
        // `Singleton` rendering. `knows_class` (short key) covers top-level and
        // the merged composite; the added `knows_qualified_class` covers a
        // namespaced name the short map lacks.
        //
        // Today's third term — `!idx.classes.contains_key(name)` — is NOT
        // reproduced, and cannot change the result: a source class was already
        // registered by Pass 1, and `register` is idempotent, so the skipped call
        // was a no-op (issue #92 §2.1, pinned by `register_is_idempotent`).
        let mut seen_names: HashSet<&str> = HashSet::new();
        for (_, node) in ast.iter() {
            if let Node::ConstantRead { name, .. } = node {
                if !name.is_empty()
                    && (core.knows_class(name) || core.knows_qualified_class(name))
                    && seen_names.insert(name.as_str())
                {
                    h.rbs_constant_names.push(name.to_string());
                }
            }
            // rigor-rs#368 — a bare `rescue => e` binds `e` to `StandardError`
            // (`rescue_exception_type`, `statement_evaluator.rb:5115`), but no
            // `ConstantRead` names it, so without this it never gets a registry
            // id and the replayed binding degrades to `Dynamic[top]`.
            if let Node::BeginRescue { clauses, .. } = node {
                for c in clauses {
                    if c.bound_name.is_some()
                        && c.exceptions.is_empty()
                        && core.knows_class("StandardError")
                        && seen_names.insert("StandardError")
                    {
                        h.rbs_constant_names.push("StandardError".to_string());
                    }
                }
            }
        }

        // Pass 4a (ADR-0038): every project instance + singleton `def` body by
        // QUALIFIED owner name (the same lexical walk, so `module Gitlab; module
        // Database` keys `Gitlab::Database` — matching a
        // `Gitlab::Database.read_only?` receiver). FILE-RELATIVE: the merge
        // stamps the slice position on to build each `FoldSite`.
        walk_fold_defs(ast, ast.root(), "", &WrittenChain::default(), &mut h.fold_defs);
        super::literal_fold::decline_superseded_singletons(ast, &mut h.fold_defs);
        // A def-backed `alias`/`alias_method` folds the TARGET's tail (the
        // reference hands the new name the same DefNode): clone `old`'s
        // captured site under `new`. The site clone is per-file — a reopen
        // disagreement between two files still declines in `fold_key_sites`.
        for (key, new_name, old_name) in &adopted {
            let adoptions: Vec<HarvestedFoldDef> = h
                .fold_defs
                .iter()
                .filter(|d| d.owner == *key && d.method == *old_name)
                .map(|d| HarvestedFoldDef {
                    owner: d.owner.clone(),
                    method: new_name.clone(),
                    kind: d.kind,
                    tail: d.tail.clone(),
                    has_explicit_return: d.has_explicit_return,
                    arity: d.arity,
                    params: d.params.clone(),
                    from_singleton_class: d.from_singleton_class,
                    inline_rbs_declined: d.inline_rbs_declined,
                })
                .collect();
            h.fold_defs.extend(adoptions);
        }

        h
    }

    /// **Issue #92 — the SERIAL half.** Fold per-file [`Harvest`]es into one
    /// project index, then run every genuinely cross-file pass over the complete
    /// state. `files` pairs each harvest with ITS OWN AST, in the caller's file
    /// order.
    ///
    /// ## The order is normative — never sort `files`
    ///
    /// Today's order is `expand_check_paths_excluding`' (each directory argument expands to
    /// its recursive `**/*.rb` in `Dir.glob` order — per-directory sorted entries,
    /// depth-first — arguments concatenated in ARGUMENT order),
    /// and it reaches diagnostics twice: `method_visibilities` is first-write-wins
    /// and `includes` is an ordered append, so `rigor check a.rb b.rb` and
    /// `rigor check b.rb a.rb` legitimately differ (issue #92 §3.2/§3.5).
    /// Normalising the order here would be a behaviour change, not a cleanup.
    ///
    /// ## Three phases, in this order
    ///
    /// * **M1 — ordered replay.** Each ordered harvest field, replayed pass by
    ///   pass across all files (pass by pass, NOT file by file: `names` is
    ///   appended by Pass 1 and Pass 2 both, so the ClassId order is the pass
    ///   order interleaved with the file order).
    /// * **M2 — barrier aggregates.** Cheap, need the complete replayed state:
    ///   the C1 constant-shadow tables, the C5b literal-constant gates, the Pass
    ///   2b tuple-element registry + declaration-only set.
    /// * **M3 — AST-consuming passes.** Pass 3 (tier-4b returns, typed against
    ///   the complete index) and Pass 4 (the definers inversion + the
    ///   interprocedural literal-tail fold, which resolves calls into OTHER
    ///   files' bodies). These are why the merge still takes the ASTs — issue #92
    ///   §5: harvest-then-evict is NOT unblocked by this decomposition.
    ///
    /// ## Why the harvest is BORROWED (`H: Borrow<Harvest>`)
    ///
    /// The merge only ever READS each harvest, so the parameter is generic over
    /// anything that lends one out: `check` passes the owned `Harvest`es its
    /// stage-1 rayon closure just produced (`H = Harvest`), while the LSP passes
    /// `&Harvest` borrowed from the per-file harvests tier 1 HOLDS across
    /// keystrokes (`Arc<Harvest>`, so a context swap stays a pointer copy). An
    /// owned-only parameter would force the LSP to re-harvest every project file
    /// on every dispatch — which is exactly the cost the held table removes. No
    /// behaviour rides on this: `H` is erased before the first read.
    pub fn merge<H: Borrow<Harvest>>(files: &[(H, &LoweredAst)], core: &CoreIndex) -> Self {
        Self::merge_with_pre_eval(files, core, None)
    }

    /// [`Self::merge`] with the run's `pre_eval:` registry installed BEFORE
    /// the passes run, so the build-time return inference (the literal-tail
    /// fold and tier-4b's `method_returns`) already declines a method a patch
    /// may replace, exactly as the query-time readers do (ADR-17: the
    /// reference's patched tier answers ahead of the project's own `def`).
    pub fn merge_with_pre_eval<H: Borrow<Harvest>>(
        files: &[(H, &LoweredAst)],
        core: &CoreIndex,
        pre_eval: Option<std::sync::Arc<super::PreEvalPatches>>,
    ) -> Self {
        let mut idx = SourceIndex::default();
        idx.set_pre_eval_patches(pre_eval);

        // === M1: ordered replay ============================================

        // Pass 1: source class/module structure, across ALL files in order.
        for (h, _) in files {
            let h = h.borrow();
            for c in &h.source_classes {
                idx.add_source(&c.name, c.superclass.clone(), &c.methods);
            }
        }

        // N9 inline-RBS decline (issue #1465): union each file's annotated
        // `(owner, member)` pairs so call dispatch and the arity/argument/nil
        // gates can decline their body-derived contract.
        for (h, _) in files {
            for (owner, method) in &h.borrow().inline_rbs_declined_members {
                idx.inline_rbs_declined_members
                    .entry(owner.clone())
                    .or_default()
                    .insert(method.clone());
            }
        }

        // Pass 1b: the lexically-qualified override index. First-write-wins on
        // superclass, last-write-wins on a visibility within one file (a
        // cross-file disagreement contests it), ordered append-with-dedup on
        // includes — so this replay is exactly today's call sequence.
        for (file, (h, _)) in files.iter().enumerate() {
            let h = h.borrow();
            idx.refinement_wildcard |= h.targets_wildcard;
            idx.header_nestings.merge_buckets_from(&h.header_nestings);
            for oc in &h.override_classes {
                idx.ingest_override_class(
                    file,
                    &oc.qualified,
                    oc.superclass.clone(),
                    &oc.methods,
                    &oc.method_visibilities,
                    &oc.visibility_remarks,
                    &oc.includes,
                    &oc.extends,
                    oc.is_module,
                    &oc.refines,
                );
            }
        }
        // Upstream v0.4.1: the ancestry facts, a union keyed by qualified
        // owner, plus how many files declare each qualified class.
        for (file, (h, ast)) in files.iter().enumerate() {
            let h = h.borrow();
            let facts = ast.ancestry_facts();
            idx.ancestry.ingest(
                file,
                facts,
                h.override_classes.iter().map(|oc| oc.qualified.as_str()),
            );
            // The SYNTHETIC modules a concern's blocks define on
            // (`class_methods do …` ⇒ `Owner::ClassMethods`, an `included
            // do; def self.x` block ⇒ `Owner::<hook>`, #2986/#3005): module
            // entries holding the blocks' instance defs, so an includer's
            // singleton chain can resolve its hook edge against them
            // exactly as the reference's `record_class_methods_block` /
            // `record_hook_block_singleton_defs` file the def nodes. No
            // visibilities ride, so the `file` index is inert here.
            for (owner, names) in &facts.concern_blocks {
                idx.ingest_override_class(
                    file,
                    owner,
                    None,
                    names,
                    &[],
                    &[],
                    &[],
                    &[],
                    true,
                    &[],
                );
            }
            // Delegator calls whose side settles to the owner's singleton
            // surface: their literal names are enumerable here, while a
            // delegation whose names the syntax hides rides the open-names
            // census instead.
            idx.nil_instance_definers.extend(facts.nil_instance_definers.iter().cloned());
            idx.nil_singleton_defs.extend(facts.nil_singleton_defs.iter().cloned());
            idx.nil_singleton_definers.extend(facts.nil_singleton_definers.iter().cloned());
            idx.self_extends.extend(facts.self_extends.iter().cloned());
            for (owners, names) in &facts.singleton_mixins {
                if owners == names && !owners.is_empty() {
                    idx.singleton_self_edges.insert(owners.join("::"));
                }
            }
            for (owner, names) in &facts.single_forwardable {
                let entry = idx
                    .singleton_methods
                    .entry(owner.clone())
                    .or_default();
                for n in names {
                    entry.insert(n.clone());
                }
            }
        }

        // Upstream v0.5.1 (#3698's review): `MixinConstantArguments.guard`
        // (`scope_indexer.rb:6822-6824`) — a bound mixin argument whose
        // reference's first segment is the last segment of any qualified name
        // the project declares (`class_sources`) or writes
        // (`constant_sources`) below the top level declines to the unnamed
        // markers on the owner's include side, now that every file is folded.
        let mut nested_segments: HashSet<String> = HashSet::new();
        for (h, ast) in files {
            let h = h.borrow();
            for name in h.discovered_names.iter().chain(&h.discovered_decls) {
                record_nested_segment(&mut nested_segments, name);
            }
            for oc in &h.override_classes {
                record_nested_segment(&mut nested_segments, &oc.qualified);
            }
            for owner in h.def_names.keys() {
                record_nested_segment(&mut nested_segments, owner);
            }
            for w in ast.const_writes() {
                if w.is_path {
                    if w.dynamic {
                        if !w.self_anchored || w.self_anchored_nested {
                            record_nested_segment(
                                &mut nested_segments,
                                &format!("*::{}", w.name),
                            );
                        }
                    } else {
                        record_nested_segment(&mut nested_segments, &w.name);
                    }
                } else if !w.uncertain_bare {
                    record_nested_segment(
                        &mut nested_segments,
                        &qualify(&w.prefix, &w.name),
                    );
                }
            }
            let facts = ast.ancestry_facts();
            for (owners, names) in &facts.receiver_mixins {
                if names
                    .iter()
                    .any(|n| n != rigor_parse::MIXIN_WILDCARD && n != rigor_parse::MIXIN_UNNAMED)
                {
                    for owner in owners {
                        record_nested_segment(&mut nested_segments, owner);
                    }
                }
            }
            for m in &facts.written_mixins {
                if !m.names.is_empty() {
                    for owner in &m.owners {
                        record_nested_segment(&mut nested_segments, owner);
                    }
                }
            }
        }
        idx.ancestry.guard_bound_mixins(&nested_segments);

        // rigor-rs#656: the plain-`=` constant-write census, joined
        // project-wide with every write's lexical-resolution candidates
        // expanded (a bare `PI =` under `module Math` binds exactly
        // `Math::PI`; a `M::K =` path write contributes each prefix-run
        // candidate of its head, like a read — an over-approximation that
        // only ever under-emits the fold it gates).
        let mut scalars = super::constants::ScalarWrites::default();
        for (_, ast) in files {
            let mutations = constant_mutations(ast);
            for w in ast.const_writes() {
                scalars.record(w, ast.file_key(), &mutations);
                if !w.plain || w.dynamic {
                    continue;
                }
                if w.is_path {
                    idx.constant_write_candidates.insert(w.name.clone());
                    if !w.rooted {
                        for j in 1..=w.prefix.len() {
                            idx.constant_write_candidates
                                .insert(qualify(&w.prefix[..j], &w.name));
                        }
                    }
                } else {
                    idx.constant_write_candidates.insert(qualify(&w.prefix, &w.name));
                }
            }
        }

        // Upstream v0.4.6 (#1817 / #2183): the rebinding-callee census,
        // joined project-wide — a slot two files (or two arms) define is one
        // the def tables cannot read, so the count is cross-file.
        {
            let mut slots: HashMap<(String, String, bool), u32> = HashMap::new();
            for (i, (_, ast)) in files.iter().enumerate() {
                let facts = &ast.ancestry_facts().rebind;
                for (owner, name, settled) in &facts.replacers {
                    idx.visibility_replacers
                        .entry((owner.clone(), name.clone()))
                        .or_default()
                        .push((i, *settled));
                }
                for (owner, name) in &facts.superseded {
                    idx.superseded_def_nodes.insert((owner.clone(), name.clone()));
                }
                for d in &facts.defs {
                    match &d.slot {
                        Some((owner, side)) if !d.escapes => {
                            *slots.entry((d.name.clone(), owner.clone(), *side)).or_default() += 1;
                        }
                        _ => {
                            idx.rebind_names.insert(d.name.clone());
                        }
                    }
                }
                idx.rebind_names.extend(facts.bodiless.iter().cloned());
                // Upstream v0.4.7 (ADR-127): the callee-floor name census.
                for d in &facts.defs {
                    if d.name == "method_missing" {
                        idx.floor_method_missing = true;
                    }
                    *idx.floor_callee_names.entry(d.name.clone()).or_default() += 1;
                }
                for name in &facts.bodiless {
                    *idx.floor_callee_names.entry(name.clone()).or_default() += 1;
                }
            }
            for ((name, _, _), count) in slots {
                if count > 1 {
                    idx.rebind_names.insert(name);
                }
            }
        }

        // Passes 1c / 1d / 1e + stage 2b's bare-name set: unions — the two
        // def-attribution halves need the COMPLETE project census before the
        // `subtract_def_methods` barrier, so the union collects both tables
        // first and subtracts once (order-free either way).
        let mut union_def_names: HashMap<String, HashSet<String>> = HashMap::new();
        let mut class_file_counts: HashMap<String, usize> = HashMap::new();
        for (i, (h, ast)) in files.iter().enumerate() {
            let h = h.borrow();
            idx.file_index.insert(ast.file_key().clone(), i);
            for (key, (count, all_reader)) in &h.instance_reader_defs {
                let entry = idx.instance_reader_defs.entry(key.clone()).or_insert((0, true));
                entry.0 += *count;
                entry.1 &= *all_reader;
            }
            for (owner, methods) in &h.macro_methods {
                for method in methods {
                    idx.macro_names.insert((owner.clone(), method.clone()));
                }
            }
            let mut seen_decl: HashSet<&str> = HashSet::new();
            for owner in &h.discovered_decls {
                if seen_decl.insert(owner.as_str()) {
                    *class_file_counts.entry(owner.clone()).or_default() += 1;
                }
            }
            idx.toplevel_defs.extend(h.toplevel_defs.iter().cloned());
            idx.toplevel_nil_q |= h.toplevel_nil_q;
            idx.meta_member_layouts.extend(h.meta_member_layouts.iter().cloned());
            idx.defined_method_names.extend(h.defined_method_names.iter().cloned());
            for (owner, methods) in &h.macro_methods {
                idx.discovered_methods
                    .entry(owner.clone())
                    .or_default()
                    .extend(methods.iter().cloned());
            }
            for (owner, methods) in &h.singleton_methods {
                idx.singleton_methods
                    .entry(owner.clone())
                    .or_default()
                    .extend(methods.iter().cloned());
            }
            for (owner, methods) in &h.module_function_singletons {
                idx.module_function_singletons
                    .entry(owner.clone())
                    .or_default()
                    .extend(methods.iter().cloned());
            }
            for (owner, defs) in &h.def_names {
                union_def_names
                    .entry(owner.clone())
                    .or_default()
                    .extend(defs.iter().cloned());
            }
            idx.file_defs.push(h.file_defs.clone());
            idx.file_def_sites.push(h.def_sites.clone());
            for (method, indices) in &h.mutated_params {
                idx.mutated_params
                    .entry(method.clone())
                    .or_default()
                    .extend(indices.iter().copied());
            }
            idx.project_constant_write_names.extend(h.constant_write_bare_names.iter().cloned());
            for name in h.discovered_names.iter().chain(&h.discovered_decls) {
                // `synthesize_namespace_prefixes` (scope_indexer.rb:13287):
                // every PROPER `::` prefix of a discovered name also names a
                // namespace — `class A::B::C` discovers `A` and `A::B`, and
                // `M::Foo = Class.new` discovers `M`. rigor-rs#424: a deep
                // `class` nest's discovered names are themselves long (a
                // D-deep nest's innermost name has D segments), so rejoining
                // every prefix of every name copies and hashes O(D³) bytes
                // of string. `discovered_classes` is a segment trie
                // ([`NameTrie`]) that names each DISTINCT prefix once and
                // never builds its string (rigor-rs#914: materializing them
                // still hashed O(D²) bytes for one D-deep `class A::…`
                // header).
                idx.discovered_classes.insert(name);
            }
            // The DECL-only half — no prefix synthesis: `class A::M` must
            // not shadow a bare `::M` operand.
            idx.discovered_decls.extend(h.discovered_decls.iter().cloned());
            idx.discovered_meta_new.extend(h.discovered_names.iter().cloned());
        }
        for (owner, count) in class_file_counts {
            if count > 1 {
                idx.multi_file_declared.insert(owner);
            }
        }
        // #904's write tables resolve namespaces against the RAW declaration
        // seed (`discovered_decls` + meta-new writes), which the loop above has
        // now completed. Finish before the downstream typing passes so they see
        // the same constant facts the early census used to install.
        scalars.finish(&mut idx, core);

        // rigor-rs#1381: `extend self` / a bare `module_function` makes the
        // module extend itself, so every instance `def` it has (any order, any
        // reopening, whatever a later `public` says) also answers on its
        // singleton surface — the reference's `fold_extends_into_singleton_tables`
        // copies the instance def-nodes onto the singleton `discovered_methods`.
        // This is what `arg_binding_permitted`'s source guard reads.
        for owner in &idx.singleton_self_edges {
            if let Some(defs) = union_def_names.get(owner) {
                idx.singleton_methods
                    .entry(owner.clone())
                    .or_default()
                    .extend(defs.iter().cloned());
            }
        }

        // `subtract_def_methods` (`finalize_def_index`): cross-file method
        // suppression is for the project's OWN accessors/aliases — NOT plain
        // `def`s, a cross-file `def` being the ADR-17 monkey-patch case the
        // check surfaces. The `Object` slice feeds `toplevel_defs` under the
        // same rule — an `Object.class_eval { attr_reader :a }` name is
        // bare-callable in EVERY file, while an `Object.class_eval { def a }`
        // name is per-file only (it lives in `file_defs.toplevel`).
        for (owner, defs) in &union_def_names {
            if let Some(methods) = idx.discovered_methods.get_mut(owner) {
                methods.retain(|m| !defs.contains(m));
            }
        }
        let object_macros: Vec<String> = idx
            .discovered_methods
            .get("Object")
            .map(|ms| ms.iter().cloned().collect())
            .unwrap_or_default();
        idx.toplevel_defs.extend(object_macros);

        // Pass 2: register the RBS-known constant reads. Runs AFTER Pass 1's
        // registrations, exactly as before — the two share the `names` vector, so
        // this is the ClassId order.
        for (h, _) in files {
            let h = h.borrow();
            for name in &h.rbs_constant_names {
                idx.register(name);
            }
        }

        // === M2: barrier aggregates ========================================

        // C1: derive the constant-shadow tables from the lexically-qualified
        // override index built above (the same class/module set Ruby's lexical
        // constant lookup sees). A decl with an EMPTY namespace chain is a
        // TOPLEVEL definition (shadows everywhere); a namespaced one
        // contributes its atomic `Module.nesting` chain under the constant's
        // last segment (shadows only where lexically visible — rigor-rs#878
        // review: `class Float::Sub` records `["Float::Sub"]`, so a decl
        // inside it shadows `Float::Sub::K` candidates only, never `Float::K`).
        for (h, _) in files {
            let h = h.borrow();
            for oc in &h.override_classes {
                let Some(name) = oc.qualified.rsplit("::").next() else {
                    continue;
                };
                if oc.decl_ns.is_empty() {
                    idx.toplevel_constants.insert(name.to_string());
                } else {
                    let entry = idx
                        .nested_constant_namespaces
                        .entry(name.to_string())
                        .or_default();
                    if !entry.contains(&oc.decl_ns) {
                        entry.push(oc.decl_ns.clone());
                    }
                }
            }
        }

        // C5b: the project-wide constant gates. A QUALIFIED name qualifies iff it
        // is assigned EXACTLY ONCE project-wide, its RHS harvested to a
        // `ConstLit` (fully literal), and its bare name does NOT also name a
        // class/module. Ambiguity (multiple writes to the same qualified name, a
        // non-literal RHS, a class-name collision) declines. The recorded value
        // is keyed by BARE name + DEFINING NAMESPACE so the use-site consults it
        // lexically — a constant only visible in its defining namespace never
        // folds at an unrelated use site (the app/models concern-constant FP).
        //
        // `lit_first` keeps the FIRST write in file-then-walk order and
        // `lit_writes` sums the per-file counts, so a duplicate ACROSS files and
        // a duplicate WITHIN one file decline identically — which is what today's
        // single shared `lit_first`/`lit_multi` pair does.
        //
        // The `file` stamp comes from the paired AST, never from the harvest —
        // see the note on `HarvestedConst`.
        let mut lit_first: HashMap<String, (Vec<String>, FileKey, Option<ConstLit>)> =
            HashMap::new();
        let mut lit_writes: HashMap<String, usize> = HashMap::new();
        for (h, ast) in files {
            let h = h.borrow();
            for w in &h.constant_writes {
                *lit_writes.entry(w.qualified.clone()).or_insert(0) += w.writes;
                lit_first
                    .entry(w.qualified.clone())
                    .or_insert_with(|| (w.namespace.clone(), ast.file_key().clone(), w.lit.clone()));
            }
        }
        for (qualified, (namespace, file, lit)) in lit_first {
            if lit_writes.get(&qualified).is_some_and(|n| *n >= 2) {
                continue;
            }
            let bare = qualified.rsplit("::").next().unwrap_or(&qualified).to_string();
            // A constant is never a class/module: a name collision (the qualified
            // name names an override class, or the bare name a source class)
            // declines — the singleton / source-class path owns that name — EXCEPT
            // where the collision is a toplevel REOPEN of an RBS name and the write
            // is NESTED: the reference resolves the write's value there (`class
            // Integer; end; module Foo; Integer = 3` folds 3 and fires `for 3`,
            // the value's read), while a toplevel write keeps the RBS reading
            // (`Integer = 3` beside a reopen still fires `for
            // singleton(Integer)`) and a PROJECT-OWN class name keeps the class
            // reading (`module A; class B; end; B = 3` stays silent on both
            // engines). rigor-rs#666.
            let nested_rbs_write =
                !namespace.is_empty() && core.knows_toplevel_class(&bare);
            if !nested_rbs_write
                && (idx.override_classes.contains_key(&qualified) || idx.classes.contains_key(&bare))
            {
                continue;
            }
            if let Some(l) = lit {
                // Stage 2e: the qualified twin, keyed by the full path so a
                // `::A::B::C::CONST` read resolves. Same entry set, same gates.
                idx.qualified_literal_constants
                    .insert(qualified, (namespace.clone(), file.clone(), l.clone()));
                idx.literal_constants.entry(bare).or_default().push((namespace, file, l));
            }
        }

        // rigor-rs#910 — the in-source RHS-typing table: every `=` write
        // keeps its RHS nodes regardless of literal-ness or repeat count
        // (the reference records `type_of` for each rvalue and unions them
        // per qualified name — a repeat write widens where C5 declines).
        // The only shared gate is the class/module-collision one: a name a
        // `class`/`module` declaration owns is answered by the decl rungs
        // before `in_source_constants` is ever consulted
        // (`constant_type_at` order), so the table drops it the same way.
        for (h, ast) in files {
            let h = h.borrow();
            for w in &h.constant_writes {
                let bare = w
                    .qualified
                    .rsplit("::")
                    .next()
                    .unwrap_or(&w.qualified)
                    .to_string();
                if idx.override_classes.contains_key(&w.qualified)
                    || idx.classes.contains_key(&bare)
                {
                    continue;
                }
                let entry = crate::source_index::TypedConstWrite {
                    qualified: w.qualified.clone(),
                    namespace: w.namespace.clone(),
                    file: ast.file_key().clone(),
                    values: w.values.clone(),
                    mutation: w.mutation.clone(),
                };
                idx.typed_const_writes
                    .entry(bare)
                    .or_default()
                    .push(entry.clone());
                idx.qualified_typed_const_writes
                    .entry(w.qualified.clone())
                    .or_default()
                    .push(entry);
            }
        }

        // Pass 2b (MultiWrite substrate Slice 2): register an id for every class
        // an RBS TUPLE return names as an element. Pass 2 above can only see
        // classes the SOURCE mentions, but a tuple element is reached THROUGH a
        // call — `Process.wait2 : [Integer, Process::Status]` names
        // `Process::Status` in no source file — so without this the element has
        // no registry identity and its `Nominal` cannot be minted (the slot would
        // silently degrade to `Dynamic[top]`).
        //
        // Declaration-driven, not name-driven: the set is whatever the loaded RBS
        // declares (see `CoreIndex::tuple_return_class_names`), so no class name
        // is special-cased here. A name that is already a source class keeps the
        // source registration (the project's own class wins, as everywhere else),
        // and an element the loaded RBS does not model is skipped — an
        // unregistered name simply leaves that slot `Dynamic[top]` (silent).
        //
        // CROSS-FILE by construction: `!name_to_id.contains_key` asks "did NO
        // analyzed file name this class?", which no per-file harvest can answer.
        for name in core.tuple_return_class_names() {
            if !idx.classes.contains_key(name)
                && (core.knows_class(name) || core.knows_qualified_class(name))
            {
                // A name the source ALREADY registered (a class it declares, or
                // a constant it reads) is not declaration-only — see
                // `is_declaration_only_class`.
                if !idx.name_to_id.contains_key(name) {
                    idx.declaration_only_classes.insert(name.to_string());
                }
                idx.register(name);
            }
        }

        // Pass 2c (issue #168): register an id for every class a PROJECT `sig/`
        // introduced — the names a `use`-mapped / `::`-anchored RBS return mints
        // (`Foo::Impl` behind `use Foo::*`), so the call dispatch can type the
        // chain off a signature-only class the analyzed source never declares.
        // Project-sig provenance already drives the witness gate
        // (`is_qualified_project_sig_class`), so these are deliberately NOT
        // added to `declaration_only_classes` (which would doubly-admit them).
        for name in core.project_sig_declared_names() {
            idx.register(name);
        }
        // And the SYNTHESIZED missing-referenced-type stubs — registered for
        // `Nominal` identity only. A stub receiver reads as `Dynamic[top]` in
        // the reference (`try_synthesized_stub_type`), so they must never join
        // `declaration_only_classes` or any witness set — identity, nothing
        // more.
        for name in core.synthesized_stub_names() {
            idx.register(name);
        }

        // Pass 2d (rigor-rs#878): register an id for every class an RBS
        // CONSTANT-DECLARED type can mint — `ENV`'s `RBS::Unnamed::ENVClass`,
        // `Gem::Requirement`, a decl's tuple/union elements. Pass 2 sees only
        // classes the SOURCE names; a decl class is reached THROUGH the
        // `constant_for_name` rung instead, so without this its `Nominal`
        // cannot be minted and `constant_type` declines it. Same filters as
        // Pass 2b: a name the source already claims keeps its source
        // registration, a name the loaded RBS does not model is skipped, and
        // a name no source file mentions is declaration-only.
        for name in core.constant_decl_class_names() {
            if !idx.classes.contains_key(name)
                && (core.knows_class(name) || core.knows_qualified_class(name))
            {
                if !idx.name_to_id.contains_key(name) {
                    idx.declaration_only_classes.insert(name.to_string());
                }
                idx.register(name);
            }
        }

        // === M3: AST-consuming passes ======================================

        let asts: Vec<&LoweredAst> = files.iter().map(|(_, ast)| *ast).collect();

        // Pass 3 (ADR-0023 tier-4b): infer per-method RETURN types. Runs AFTER the
        // source/registry maps are complete (so a Typer over `&idx` sees every
        // project class), and produces a fresh map that is then assigned — we must
        // NOT mutate `idx.method_returns` while `&idx` is immutably borrowed for
        // typing, so the inference returns a value.
        let (returns, param_bound) = infer_method_returns(&idx, core, &asts);
        idx.method_returns = returns;
        idx.param_bound_returns = param_bound;

        // Pass 4 (ADR-0038): interprocedural literal-tail return folding. Runs
        // AFTER Pass 1b (`override_classes`, the ancestry the degrade + implicit-
        // self resolution walk) and needs no `core`/typing state. Joins the
        // harvested def sites by key, inverts to a definers index, then folds each
        // method's CAPTURED tail to a scalar literal (resolving nested project
        // calls — into other files' harvests — and applying the overridable
        // degrade).
        //
        // Issue #113: the site borrows the mini-tree its harvest owns, so this
        // pass reads no AST at all. `asts` above is Pass 3's alone.
        let mut defs: FoldDefs<'_> = FoldDefs::new();
        for (file, (h, _)) in files.iter().enumerate() {
            for d in &h.borrow().fold_defs {
                defs.entry((d.owner.clone(), d.method.clone(), d.kind)).or_default().push(
                    FoldSite {
                        tail: &d.tail,
                        has_explicit_return: d.has_explicit_return,
                        arity: d.arity,
                        file,
                        from_singleton_class: d.from_singleton_class,
                        inline_rbs_declined: d.inline_rbs_declined,
                    },
                );
            }
        }
        idx.definers = invert_definers(&defs);
        // The overridable-method degrade reads the reference's whole
        // `discovered_def_nodes` / `discovered_singleton_def_nodes` tables,
        // which hold every `def` node the walk files — including a def under a
        // conditional or modifier (`def helper = 1 if $x`), which the direct
        // fold-site walk skips. Add those owners/methods as definer candidates
        // so a related conditional override still degrades the base's fold.
        for (h, _) in files {
            for (owner, method, kind) in &h.borrow().def_node_candidates {
                let owners = idx
                    .definers
                    .entry((method.clone(), *kind))
                    .or_default();
                if !owners.contains(owner) {
                    owners.push(owner.clone());
                }
            }
        }
        for (file, (h, _)) in files.iter().enumerate() {
            for d in &h.borrow().fold_defs {
                if matches!(d.tail, FoldTail::Decline) {
                    continue;
                }
                let key = (d.owner.clone(), d.method.clone(), d.kind);
                idx.fold_arities.insert(key.clone(), d.arity);
                idx.fold_value_files.insert(key, file);
            }
        }
        idx.literal_returns = idx.compute_literal_returns(core, &defs);
        idx.overridden_instance_returns = idx.compute_overridden_instance_returns();
        // rigor-rs#462: the `<toplevel>` call-site arity ranges.
        for (h, _) in files {
            for d in &h.borrow().fold_defs {
                if d.kind != DefKind::Instance {
                    continue;
                }
                if d.owner == "<toplevel>" {
                    idx.toplevel_def_arities.entry(d.method.clone()).or_default().push(d.arity);
                } else {
                    // rigor-rs#202: the explicit-receiver binding test.
                    idx.instance_def_params
                        .entry((d.owner.clone(), d.method.clone()))
                        .or_default()
                        .push(d.params.clone());
                }
            }
        }

        idx
    }
}

/// Every name a `Definition` node is callable under: its instance name, or the
/// method name of a `def self.x` / `def Recv.x` singleton. Empty for anything
/// else (a `class << X` body).
pub(crate) fn def_names(node: &Node) -> Vec<String> {
    match node {
        Node::Definition { name, singleton_name, receiver_def_name, .. } => {
            [name, singleton_name, receiver_def_name].into_iter().flatten().cloned().collect()
        }
        _ => Vec::new(),
    }
}
