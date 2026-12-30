//! Project constants: the C5 literal-constant harvest and its lexical, per-file lookups, the
//! stage-2 write census, and the C1 constant-shadow gate.

use std::collections::{HashMap, HashSet};

use rigor_index::CoreIndex;
use rigor_parse::{ConstElementStep, ConstWrite, ConstWriteLiteral, FileKey, LoweredAst, Node, NodeId};
use rigor_types::{Scalar, ShapeKey};

use crate::const_resolver::{
    ConstantOracle, ConstantResolver, Nesting, OracleAnswer, Query, Resolution,
};

use super::{qualify, ConstLit, HarvestedConst, HarvestedConstWrite, SourceIndex, TypedConstWrite};

pub(crate) struct ScalarWrite {
    pub(crate) file: FileKey,
    pub(crate) literal: ConstWriteLiteral,
    pub(crate) path: bool,
    pub(crate) mutation: ConstMutationInfo,
}

/// The result of consulting the two constant-write tables. `Stop` is a
/// proven write whose value this table cannot represent; it must not fall
/// through to a lower constant source and revive one arm of the union.
pub(crate) enum ScalarConstWrite<'a> {
    Miss,
    Stop,
    Value(&'a ScalarWrite),
}

struct StaticConstWrite {
    write: ConstWrite,
    file: FileKey,
}

#[derive(Default)]
struct TypedWriteGroup {
    count: usize,
    write: Option<ScalarWrite>,
}

/// Accumulate the two constant-write censuses the reference keeps distinct:
/// the per-file typed table (`#690`, keyed with the write namespace resolved)
/// and the cross-file publication census (`#644`, keyed as written). Resolution
/// happens in `finish`, after the project class/namespace tables are complete.
#[derive(Default)]
pub(super) struct ScalarWrites {
    static_writes: Vec<StaticConstWrite>,
    mutation_sets: HashMap<FileKey, ConstantMutations>,
    publication: HashMap<String, Option<ScalarWrite>>,
    vetoed_leaves: HashSet<String>,
}

impl ScalarWrites {
    pub(super) fn record(&mut self, w: &ConstWrite, file: &FileKey, mutations: &ConstantMutations) {
        if w.dynamic || w.uncertain_bare {
            // A dynamic target can reach any constant with this leaf, so it
            // retracts publication. It says nothing about the per-file table's
            // exact static writes.
            self.vetoed_leaves.insert(constant_leaf(&w.name).to_owned());
            return;
        }

        self.mutation_sets.entry(file.clone()).or_insert_with(|| mutations.clone());
        self.static_writes.push(StaticConstWrite { write: w.clone(), file: file.clone() });

        // The publication census keeps a path write AS WRITTEN even where the
        // typed table resolves its namespace through the enclosing nesting.
        let publication_name = if w.is_path { w.name.clone() } else { qualify(&w.prefix, &w.name) };
        let publishable = w.plain
            && w.literal.as_ref().is_some_and(|literal| {
                matches!(
                    literal,
                    ConstWriteLiteral::Integer(_)
                        | ConstWriteLiteral::BigInt(_)
                        | ConstWriteLiteral::Float(_)
                        | ConstWriteLiteral::Symbol(_)
                        | ConstWriteLiteral::Bool(_)
                )
            });
        match self.publication.entry(publication_name) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                entry.insert(None);
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(if publishable {
                    w.literal.clone().map(|literal| ScalarWrite {
                        file: file.clone(),
                        mutation: ConstMutationInfo::default(),
                        literal,
                        path: w.is_path,
                    })
                } else {
                    None
                });
            }
        }
    }

    pub(super) fn finish(self, index: &mut SourceIndex, core: &CoreIndex) {
        // First collect the typed-table facts. Bare writes are not values in
        // this table — #910 already owns them — but they DO contribute to the
        // same constant's union in the reference. Since this rung cannot yet
        // union a path write with the lowered-AST bare-write table, a same-file
        // bare co-write poisons the path slot in either write order. The `None`
        // is kept as a stop rather than disappearing into a lower rung.
        let mut bare_co_writes: HashSet<(String, FileKey)> = HashSet::new();
        let mut groups: HashMap<(String, FileKey), TypedWriteGroup> = HashMap::new();
        for plain in self.static_writes {
            let w = &plain.write;
            let typed_name = if w.is_path {
                resolved_path_write_name(w, index, core)
            } else {
                qualify(&w.prefix, &w.name)
            };
            index.exact_const_write_keys.insert(typed_name.clone());
            if w.is_path {
                index.exact_path_const_write_keys.insert(typed_name.clone());
            }
            if !w.is_path {
                bare_co_writes.insert((typed_name, plain.file.clone()));
                continue;
            }
            if !w.plain {
                continue;
            }

            let key = (typed_name.clone(), plain.file.clone());
            let group = groups.entry(key).or_default();
            group.count += 1;
            if group.count == 1 {
                let mutation = self
                    .mutation_sets
                    .get(&plain.file)
                    .map(|mutations| mutations.get(&typed_name))
                    .unwrap_or_default();
                group.write = w.literal.clone().map(|literal| ScalarWrite {
                    file: plain.file.clone(),
                    mutation,
                    literal,
                    path: true,
                });
            }
        }

        for ((name, file), group) in groups {
            let poisoned = group.count != 1 || bare_co_writes.contains(&(name.clone(), file.clone()));
            let slot = if poisoned { None } else { group.write };
            let leaf = constant_leaf(&name).to_owned();
            index
                .typed_const_path_writes
                .entry(leaf)
                .or_default()
                .entry(name)
                .or_default()
                .insert(file, slot);
        }

        for (name, slot) in self.publication {
            let leaf = constant_leaf(&name);
            if self.vetoed_leaves.contains(leaf) {
                continue;
            }
            if let Some(slot) = slot {
                index
                    .published_const_writes
                    .entry(leaf.to_owned())
                    .or_default()
                    .insert(name, slot);
            }
        }
    }
}

/// The typed in-source table's key for a static path write. Ruby resolves the
/// write's namespace through the nesting first (`#690`): inside `module N`,
/// `M::K = …` writes `N::M::K` when `N::M` is a namespace some source knows,
/// and the as-written top-level `M::K` otherwise. The cross-file publication
/// census deliberately keeps the as-written key; this resolved key is for the
/// per-file value table only.
fn resolved_path_write_name(w: &ConstWrite, index: &SourceIndex, core: &CoreIndex) -> String {
    if w.rooted || w.prefix.is_empty() {
        return w.name.clone();
    }
    let Some(pos) = w.name.rfind("::") else { return w.name.clone() };
    let namespace = &w.name[..pos];
    let base = &w.name[pos + 2..];
    for i in (1..=w.prefix.len()).rev() {
        let candidate = qualify(&w.prefix[..i], namespace);
        if namespace_known(&candidate, index, core) {
            return format!("{candidate}::{base}");
        }
    }
    w.name.clone()
}

/// `known_namespace?` for the write census: an exact project-discovered
/// namespace or an exact RBS class/module. In particular this must not use
/// `project_declares_constant`'s leaf fallback — a top-level project `M` does
/// not make `N::M` a namespace.
fn namespace_known(name: &str, index: &SourceIndex, core: &CoreIndex) -> bool {
    index.knows_discovered_decl(name)
        || index.knows_discovered_meta_new(name)
        || core.knows_qualified_class(name)
        || (!name.contains("::") && core.knows_class(name))
}

pub(crate) fn constant_leaf(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

impl SourceIndex {
    /// Withhold cross-file values if an unreadable or unparsed source could
    /// have contributed another write. Per-file inference stays available.
    pub fn mark_constant_census_incomplete(&mut self) {
        self.incomplete_constant_census = true;
    }

    pub(crate) fn exact_path_const_write_key_contains(&self, name: &str) -> bool {
        self.exact_path_const_write_keys.contains(name)
    }

    pub(crate) fn exact_const_write_key_contains(&self, name: &str) -> bool {
        self.exact_const_write_keys.contains(name)
    }

    pub(crate) fn has_scalar_const_write(&self, name: &str, foreign: bool) -> bool {
        if foreign && self.incomplete_constant_census {
            return false;
        }
        let leaf = constant_leaf(name);
        self.typed_const_path_writes.contains_key(leaf) || self.published_const_writes.contains_key(leaf)
    }

    /// The per-file typed path-write rung precedes foreign publication. A
    /// poisoned typed slot is [`ScalarConstWrite::Stop`], never permission to
    /// revive one lower value. Bare writes in this file still use C5/the #910
    /// typed table; foreign values are exposed only to the direct-witness
    /// caller that opts in with `foreign: true`.
    pub(crate) fn scalar_const_write(
        &self,
        qualified: &str,
        file: &FileKey,
        foreign: bool,
    ) -> ScalarConstWrite<'_> {
        let leaf = constant_leaf(qualified);
        if let Some(per_file) = self
            .typed_const_path_writes
            .get(leaf)
            .and_then(|entries| entries.get(qualified))
        {
            if let Some(slot) = per_file.get(file) {
                return match slot {
                    Some(write) => ScalarConstWrite::Value(write),
                    None => ScalarConstWrite::Stop,
                };
            }
        }

        let Some(write) = self
            .published_const_writes
            .get(leaf)
            .and_then(|entries| entries.get(qualified))
        else {
            return ScalarConstWrite::Miss;
        };
        if write.file == *file {
            // A bare publication stays out of the general same-file typer:
            // bare writes belong to the #910 typed table. A path publication
            // is visible here because the reference merges the seeded table
            // into the writing file too.
            return if write.path { ScalarConstWrite::Value(write) } else { ScalarConstWrite::Miss };
        }
        if foreign {
            ScalarConstWrite::Value(write)
        } else {
            ScalarConstWrite::Miss
        }
    }

    /// C5: the harvested fully-literal value of constant `name` VISIBLE at a use
    /// site with lexical prefix `use_prefix`, or `None`. A recorded entry applies
    /// iff its defining namespace is visible at the use site — the JOINED
    /// qualified path of the defining chain equals the join of some WHOLE
    /// initial run of `use_prefix`'s `Module.nesting` entries (Ruby lexical
    /// lookup: toplevel is visible everywhere, a nested constant only within
    /// its namespace); among visible entries the innermost (deepest path) wins.
    /// The `ConstantRead` arm consults this BEFORE the singleton gate and
    /// re-interns the value via `Typer::intern_const_lit`.
    ///
    /// The comparison runs at the joined-STRING level so one namespace unifies
    /// across its spellings (rigor-rs#906): a compact write site `class A::B`
    /// records the chain `["A::B"]` while a deep use site `module A; class B`
    /// contributes the entries `["A", "B"]` — both name the module `A::B`, and
    /// the reference's string-keyed `in_source_constants` table answers either
    /// through the other. The use site's entries stay ATOMIC — a compact
    /// `class A::B` contributes only the candidate `A::B::X`, never `A::X`
    /// (splitting the entries was the rigor-rs#878 round-1 FP, where `DIG`
    /// inside `class Float::Sub` wrongly answered `Float::DIG`) — so the WRITE
    /// side's chains join, the use side's never split.
    ///
    /// `use_file` is the [`rigor_parse::FileKey`] of the file the use site is in,
    /// and an entry only applies when it matches the file that ASSIGNED the
    /// constant. The reference's constant-value table is per-file (see the field
    /// docs); before this gate a same-namespace cross-file read folded here and
    /// was silent in the oracle.
    ///
    /// rigor-rs#910 review — the lexical winner resolves PROJECT-WIDE first,
    /// and only then does the per-file gate apply: a deeper-namespace `=`
    /// write in ANOTHER file still binds the candidate (the
    /// `constant_shadowers` stop answers `Dynamic[top]` there), so a
    /// cross-file innermost entry must DECLINE the consult, never fall
    /// through to a shallower same-file one — `X = 5` in e.rb does not
    /// answer inside `module M` when d.rb writes `M::X` (the oracle is
    /// silent on that shape).
    pub fn literal_constant(
        &self,
        name: &str,
        use_prefix: &[String],
        use_file: &FileKey,
    ) -> Option<&ConstLit> {
        // Every prefix length is a valid nesting boundary under the flat
        // reading — the historical 3-argument shape the per-file and
        // probe-suite callers hold.
        let flat: Vec<usize> = (0..=use_prefix.len()).collect();
        self.literal_constant_bounded(name, use_prefix, &flat, use_file)
    }

    /// [`Self::literal_constant`] with the use site's HEADER BOUNDARIES
    /// ([`Typer::enclosing_ns_boundaries`], 0 leading): an entry applies
    /// only when its defining namespace joins to the use site's entries
    /// cut at a boundary the site's `Module.nesting` actually holds — a
    /// constant written in `module Foo` is visible from `module Foo` and
    /// from a nested `module Foo; class Bar`, never from a COMPACT `class
    /// Foo::Bar` whose one header covers both segments (rigor-rs#666,
    /// #682's cref reading the reference's constant-value table resolves
    /// by).
    pub fn literal_constant_bounded(
        &self,
        name: &str,
        use_prefix: &[String],
        use_boundaries: &[usize],
        use_file: &FileKey,
    ) -> Option<&ConstLit> {
        let visible =
            |ns: &[String]| c5_namespace_visible_bounded(ns, use_prefix, use_boundaries);
        let entries = self.literal_constants.get(name)?;
        let depth = entries
            .iter()
            .filter(|(ns, _, _)| visible(ns))
            .map(|(ns, _, _)| c5_namespace_depth(ns))
            .max()?;
        entries
            .iter()
            .find(|(ns, file, _)| {
                file == use_file && visible(ns) && c5_namespace_depth(ns) == depth
            })
            .map(|(_, _, lit)| lit)
    }

    /// Collection-shape stage 2b's negative check: whether SOME harvested
    /// literal constant named `name` is lexically visible at `use_prefix`,
    /// **ignoring which file assigned it**.
    ///
    /// Deliberately file-AGNOSTIC, and deliberately separate from
    /// [`Self::literal_constant`]. That method types a use site, so slice A's
    /// per-file gate belongs there; this one is a DECLINE predicate whose job is
    /// to be maximally conservative, and narrowing it would be the one way slice
    /// A could make the `ENV` arm fire somewhere it previously stayed silent.
    /// (In practice `project_writes_constant` already subsumes it — that set is
    /// built from every constant write before the literal gates — but the
    /// redundancy is the point.)
    pub fn literal_constant_visible_any_file(&self, name: &str, use_prefix: &[String]) -> bool {
        self.literal_constants.get(name).is_some_and(|entries| {
            entries.iter().any(|(ns, _, _)| c5_namespace_visible(ns, use_prefix))
        })
    }

    /// rigor-rs#878 — the harvested literal for an already-QUALIFIED name
    /// (`"Base::K"`) — the ancestor-candidate half of [`Self::literal_constant`],
    /// which only resolves a bare `name` against `use_prefix`. Same per-file
    /// gate (the reference's in-source constants table is rebuilt per file).
    pub(crate) fn literal_constant_at(&self, qualified: &str, file: &FileKey) -> Option<&ConstLit> {
        self.qualified_literal_constants
            .get(qualified)
            .filter(|(_, f, _)| f == file)
            .map(|(_, _, lit)| lit)
    }

    /// rigor-rs#878 — whether a plain `=` write binds this exact QUALIFIED
    /// candidate (`"Base::K"`) — the ancestor-candidate half of the
    /// `constant_shadowers` census [`Self::constant_write_shadows`] consults.
    pub(crate) fn constant_write_candidates_contains(&self, qualified: &str) -> bool {
        self.constant_write_candidates.contains(qualified)
    }

    /// Collection-shape stage 2b: whether the project ASSIGNS a constant with
    /// this bare name anywhere (see [`Self::project_constant_write_names`]).
    pub fn project_writes_constant(&self, name: &str) -> bool {
        self.project_constant_write_names.contains(name)
    }

    /// Collection-shape stage 2e: the harvested value of a constant named by a
    /// QUALIFIED path (`::A::B::C::CONST` / `A::B::C::CONST` — both lower to one
    /// `ConstantRead` whose `name` is `"A::B::C::CONST"`, the leading `::` is not
    /// preserved). `None` for a bare name (the C5 map owns those).
    ///
    /// Resolution mirrors PR #64's precedent for qualified REFERENCES: the path
    /// is taken AS WRITTEN and tried against the use site's lexical contexts —
    /// every initial segment run of `use_prefix` (innermost first) plus the
    /// top-level reading. **Ambiguity DECLINES**: if two distinct candidate keys
    /// both name a harvested constant, we return `None` rather than guess which
    /// one Ruby's lookup would reach (a strict under-emit; the reference resolves
    /// it precisely, so this can only lose recall, never fire wrongly).
    ///
    /// A resolved key must then pass the SAME lexical-visibility filter
    /// [`Self::literal_constant`] applies to the bare spelling: the
    /// constant's DEFINING namespace has to be visible at the use site — its
    /// joined qualified path equal to the join of some WHOLE initial run of
    /// `use_prefix`. This makes stage 2e a pure SPELLING extension of the
    /// already-shipped C5 gate rather than a wider resolution reach —
    /// load-bearing, and measured: without it, a cross-namespace path (gitlab
    /// `Gitlab::GitalyClient::DiffBlob::ATTRS` read from
    /// `…::DiffBlobsStitcher`) folded here while the reference stayed silent,
    /// an oracle FP on the sweep.
    ///
    /// `use_file` applies the SAME per-file consumption gate as
    /// [`Self::literal_constant`] — a qualified path is only a SPELLING of the
    /// same harvest, so it inherits the same restriction.
    pub fn qualified_literal_constant(
        &self,
        name: &str,
        use_prefix: &[String],
        use_file: &FileKey,
    ) -> Option<&ConstLit> {
        if !name.contains("::") {
            return None;
        }
        let mut hit: Option<(&String, &HarvestedConst)> = None;
        // Candidate keys: `<prefix[..i]>::<name>` for every i (the lexical
        // nesting runs), plus `name` itself (i == 0 yields exactly that).
        for i in 0..=use_prefix.len() {
            let key = if i == 0 {
                name.to_string()
            } else {
                format!("{}::{}", use_prefix[..i].join("::"), name)
            };
            if let Some((k, v)) = self.qualified_literal_constants.get_key_value(&key) {
                match hit {
                    // The same constant reached by two spellings is not an
                    // ambiguity; two DIFFERENT keys are.
                    Some((prev, _)) if prev != k => return None,
                    Some(_) => {}
                    None => hit = Some((k, v)),
                }
            }
        }
        let (_, (ns, file, lit)) = hit?;
        (file == use_file && c5_namespace_visible(ns, use_prefix)).then_some(lit)
    }

    /// rigor-rs#910 — the same-file `=` writes of constant `name` visible
    /// at a use site with lexical prefix `use_prefix`: the typed half of the
    /// C5 consult, with [`Self::literal_constant`]'s per-file and
    /// lexical-visibility gates but neither the literal-only nor the
    /// single-assignment gate — the reference's `in_source_constants`
    /// records `type_of` for EVERY `=` write's rvalue and unions repeated
    /// writes. The winner is the innermost visible defining namespace
    /// resolved PROJECT-WIDE, like [`Self::literal_constant`] — a
    /// deeper-namespace write in another file binds the candidate even
    /// where this file's table lacks it, and only then does the per-file
    /// gate apply (a cross-file winner declines, never falls through to a
    /// shallower same-file entry — the census stop owns that shape). A
    /// `rooted` read (`::X`) consults toplevel entries only. The caller
    /// types the returned `values` and applies `mutated`.
    pub(crate) fn typed_const_write(
        &self,
        name: &str,
        use_prefix: &[String],
        use_file: &FileKey,
        rooted: bool,
    ) -> Option<&TypedConstWrite> {
        let entries = self.typed_const_writes.get(name)?;
        let depth = entries
            .iter()
            .filter(|w| !rooted || w.namespace.is_empty())
            .filter(|w| c5_namespace_visible(&w.namespace, use_prefix))
            .map(|w| c5_namespace_depth(&w.namespace))
            .max()?;
        entries.iter().find(|w| {
            w.file == *use_file
                && (!rooted || w.namespace.is_empty())
                && c5_namespace_visible(&w.namespace, use_prefix)
                && c5_namespace_depth(&w.namespace) == depth
        })
    }

    /// rigor-rs#910 — the qualified-path spelling of [`Self::typed_const_write`]
    /// (`M::X.bogus` where `module M; X = Object.new`), mirroring
    /// [`Self::qualified_literal_constant`]: the same prefix-run candidate
    /// keys, the same ambiguity decline, then the same file/visibility
    /// gates on the resolved entry. A `rooted` path read (`::M::X`)
    /// consults only the as-written key.
    pub(crate) fn qualified_typed_const_write(
        &self,
        name: &str,
        use_prefix: &[String],
        use_file: &FileKey,
        rooted: bool,
    ) -> Option<&TypedConstWrite> {
        if !name.contains("::") {
            return None;
        }
        let mut hit: Option<&String> = None;
        for i in 0..=use_prefix.len() {
            if rooted && i > 0 {
                break;
            }
            let key = if i == 0 {
                name.to_string()
            } else {
                format!("{}::{}", use_prefix[..i].join("::"), name)
            };
            if let Some((k, _)) = self.qualified_typed_const_writes.get_key_value(&key) {
                match hit {
                    // The same constant reached by two spellings is not an
                    // ambiguity; two DIFFERENT keys are.
                    Some(prev) if prev != k => return None,
                    Some(_) => {}
                    None => hit = Some(k),
                }
            }
        }
        let key = hit?;
        self.qualified_typed_const_writes
            .get(key)?
            .iter()
            .find(|w| w.file == *use_file && c5_namespace_visible(&w.namespace, use_prefix))
    }

    /// rigor-rs#910 — the ancestor-candidate half of [`Self::typed_const_write`]
    /// (`class Sub < Base; X` reaching `Base::X`), mirroring
    /// [`Self::literal_constant_at`]: an already-QUALIFIED name, the same
    /// per-file gate, no lexical filter (the caller's candidate IS the
    /// resolved spelling).
    pub(crate) fn typed_const_write_at(
        &self,
        qualified: &str,
        file: &FileKey,
    ) -> Option<&TypedConstWrite> {
        self.qualified_typed_const_writes
            .get(qualified)?
            .iter()
            .find(|w| w.file == *file)
    }

    /// C1 (constant-shadow gate): whether a BARE read of constant `name` at a use
    /// site with lexical prefix `use_prefix` (the enclosing class/module segment
    /// vector, empty at toplevel) is SHADOWED by a project definition — i.e. the
    /// project name resolves in Ruby's lexical lookup, so the core-RBS singleton
    /// must NOT be witnessed. This REPLACES the pre-C1 bare-name project-wide
    /// `!knows_class(name)` suppression with a lexically precise one, matching the
    /// reference's `lexical_constant_candidates` walk:
    ///
    ///   * a TOPLEVEL project definition shadows everywhere;
    ///   * a NESTED definition `N::name` shadows only where `N` is an initial
    ///     segment run of `use_prefix` (`N` ∈ `Module.nesting` of the use site);
    ///   * a name known as a project class but placed by the qualified walk at
    ///     neither position (def-nested / walk gap) falls back to the pre-C1
    ///     blanket suppression — ambiguity resolves to silent (never an FP).
    ///
    /// FP-safe by construction: the only behavior change vs the old gate is that a
    /// nested-only definition STOPS suppressing at use sites it is not lexically
    /// visible from — a strict relaxation whose every new firing the reference
    /// (which resolves identically-lexically) confirms.
    pub fn constant_shadowed(&self, name: &str, use_prefix: &[String]) -> bool {
        if self.toplevel_constants.contains(name) {
            return true;
        }
        match self.nested_constant_namespaces.get(name) {
            Some(namespaces) => namespaces.iter().any(|ns| {
                ns.len() <= use_prefix.len() && use_prefix[..ns.len()] == ns[..]
            }),
            // Not seen by the qualified walk at all: preserve pre-C1 behavior for
            // any project class the walk did not qualify (def-nested / walk gap).
            None => self.classes.contains_key(name),
        }
    }

    /// rigor-rs#656 — the write side of the `PredefinedConstantRefinements`
    /// shadow gate: whether ANY project `=` constant write could bind a name
    /// the lexical ladder for a read of `name` at `use_prefix` consults —
    /// the reference's `WRITTEN_CANDIDATE` stop
    /// (`Reflection.constant_type_at`), which turns the read `Dynamic[top]`
    /// even where a lower rung (the fold) would otherwise answer.
    ///
    /// The read's candidates mirror [`Self::qualified_literal_constant`]:
    /// `use_prefix[..i]::name` for every initial segment run plus `name`
    /// itself (a `rooted` read has only `name`). Project-wide and
    /// cross-file, as the reference's `constant_shadowers` census is.
    /// Deliberately blind to the write's VALUE: a literal write is folded by
    /// C5 / `qualified_literal_constant` BEFORE this gate is consulted at the
    /// same file, and the cross-file published scalar is a coverage loss the
    /// port does not model yet — declining is the safe side of both.
    pub fn constant_write_shadows(&self, name: &str, use_prefix: &[String], rooted: bool) -> bool {
        if rooted {
            return self.constant_write_candidates.contains(name);
        }
        if self.constant_write_candidates.contains(name) {
            return true;
        }
        (1..=use_prefix.len()).any(|i| {
            self.constant_write_candidates
                .contains(&qualify(&use_prefix[..i], name))
        })
    }

    /// rigor-rs#878 — whether the project declares a `class`/`module` at
    /// EXACTLY `candidate` (a qualified name like `"M::ARGV"`, or a bare
    /// leaf at top level) — the decl half of the reference's
    /// `singleton_for_name(candidate) || in_source_constants[candidate]`
    /// check that `Reflection.constant_type_at` runs per lexical
    /// candidate BEFORE `constant_for_name`. Differs from
    /// [`Self::constant_shadowed`] in precision: `constant_shadowed` asks
    /// whether a bare read's LADDER is shadowed (a decl at `M::ARGV`
    /// legitimately shadows `ARGV` read inside `module M`), while this
    /// asks whether ONE qualified name is bound — `M::ARGV` does not
    /// bind the toplevel `ARGV` candidate (measured: the oracle still
    /// fires `ARGV.bogus` → `Array[String]` after `module M; module
    /// ARGV`). `knows_discovered_decl` does the exact qualified match;
    /// the `classes` fallback only fires when the leaf was never seen
    /// by the qualified walk (`constant_shadowed`'s `None` arm — a
    /// `def`-nested or walk-gap decl, whose qualified name IS its leaf).
    pub fn project_declares_constant(&self, candidate: &str) -> bool {
        if self.knows_discovered_decl(candidate) {
            return true;
        }
        let Some(pos) = candidate.rfind("::") else {
            return self.toplevel_constants.contains(candidate)
                || (!self.nested_constant_namespaces.contains_key(candidate)
                    && self.classes.contains_key(candidate));
        };
        let (ns_part, leaf) = (&candidate[..pos], &candidate[pos + 2..]);
        match self.nested_constant_namespaces.get(leaf) {
            Some(nss) => nss.iter().any(|ns| ns.join("::") == ns_part),
            None => self.classes.contains_key(leaf),
        }
    }

    /// rigor-rs#817: [`Self::project_declares_constant`] for a NESTED
    /// candidate, with [`Self::constant_shadowed_except_toplevel_reopen`]'s
    /// carve-out on the walk-gap fallback. A leaf the qualified walk never
    /// placed falls back to `classes` (a `def`-nested decl may be anywhere),
    /// but a TOPLEVEL `class Integer` reopen is `::Integer` itself and
    /// binds no `Foo::Integer`. Without the carve-out every reopened core
    /// class read inside any namespace would decline.
    pub(crate) fn project_declares_nested_constant(&self, candidate: &str) -> bool {
        if self.knows_discovered_decl(candidate) {
            return true;
        }
        let Some(pos) = candidate.rfind("::") else {
            return self.project_declares_constant(candidate);
        };
        let (ns_part, leaf) = (&candidate[..pos], &candidate[pos + 2..]);
        match self.nested_constant_namespaces.get(leaf) {
            Some(nss) => nss.iter().any(|ns| ns.join("::") == ns_part),
            None => self.classes.contains_key(leaf) && !self.toplevel_constants.contains(leaf),
        }
    }

    /// [`Self::constant_shadowed`] with one reopen carve-out (rigor-rs#666):
    /// a TOPLEVEL `class`/`module` declaration of `name` IS `::name` — the
    /// same object the bundled RBS describes — so it does not shadow the RBS
    /// constant; `class Integer; extend W` keeps `Integer` the RBS class
    /// object and `Integer.zzz` still witnesses `for singleton(Integer)`.
    /// A NESTED declaration (`module M; class Integer; end`) still shadows a
    /// lexically-visible read, and a project class the qualified walk did not
    /// place (def-nested / walk gap) keeps the blanket suppression.
    ///
    /// A NESTED constant WRITE (`module Foo; Integer = "s"`) also shadows:
    /// the reference resolves the read as the written VALUE (its
    /// `in_source_constants`), so a literal folds in C5 before this gate and
    /// a non-literal (`Class.new`, `Struct.new`, another class) leaves the
    /// read `Dynamic[top]` — never the RBS class object. `use_boundaries`
    /// ([`Typer::enclosing_ns_boundaries`]) keeps the match header-accurate:
    /// a write in `module Foo` shadows reads in `module Foo` and in a nested
    /// `module Foo; class Bar`, but NOT in a COMPACT `class Foo::Bar`,
    /// whose single header covers both segments (`class Foo::Bar;
    /// Integer.zzz` keeps firing, #682's cref reading). A toplevel write
    /// shadows nothing: the reference keeps the RBS name there (`Integer =
    /// 3` beside a reopen still fires `for singleton(Integer)`), and a memo
    /// write (`||=`) assigns nothing when the name is defined.
    ///
    /// Used ONLY by the `ConstantRead` → `Type::Singleton` mint: a reopened
    /// name reaches the same `singleton(X)` surface check the reference's
    /// `resolve_constant_name` + `rbs_class_known?` perform, so typing it
    /// `Dynamic[top]` was the coverage loss the issue files. The other
    /// shadow-gate callers keep [`Self::constant_shadowed`]'s stricter
    /// answer — their slices mint or narrow on their own evidence.
    pub fn constant_shadowed_except_toplevel_reopen(
        &self,
        name: &str,
        use_prefix: &[String],
        use_boundaries: &[usize],
    ) -> bool {
        let declared = match self.nested_constant_namespaces.get(name) {
            Some(namespaces) => namespaces.iter().any(|ns| {
                ns.len() <= use_prefix.len() && use_prefix[..ns.len()] == ns[..]
            }),
            // A toplevel `class`/`module` decl is `::name` itself (a reopen,
            // never a shadow), so it is subtracted from the fallback: a
            // `class Integer` keeps `Integer` resolvable while a project
            // class the qualified walk missed still suppresses.
            None => {
                self.classes.contains_key(name) && !self.toplevel_constants.contains(name)
            }
        };
        declared
            || self.ancestry.constant_write_namespaces.get(name).is_some_and(|nses| {
                // The census chain is segment-split while the use site's
                // entries stay atomic (rigor-rs#878), so match the JOINED
                // paths at a header boundary — the C5 visibility rule.
                nses.iter().any(|ns| {
                    !ns.is_empty() && c5_namespace_visible_bounded(ns, use_prefix, use_boundaries)
                })
            })
    }

    /// K5 (#1185): the qualified name K1's resolver reads for `spelling` at
    /// this nesting, or `None`. The oracle is the project's own constants
    /// (literals, typed writes, write-census names, class/module decls) —
    /// not RBS — so a miss leaves the singleton / `constant_for_name` rungs
    /// to answer a core name. A `WRITTEN_CANDIDATE` is reported as a name
    /// too: the caller types it or stops, and must not fall through to a
    /// shallower rung.
    pub(crate) fn resolve_ladder_name(
        &self,
        spelling: &str,
        nesting: &Nesting,
        enclosing: Option<&str>,
        rooted: bool,
    ) -> Option<String> {
        let oracle = LadderOracle { source: self };
        let resolver = ConstantResolver::new(&oracle);
        match resolver.resolve(&Query::new(spelling, rooted, nesting, enclosing)) {
            Some(Resolution::Known(name) | Resolution::Written(name)) => Some(name),
            Some(Resolution::Stopped) | None => None,
        }
    }

    /// K5: a namespaced project hit on the ladder shadows the core singleton;
    /// a bare (top-level) hit is a reopen or a top-level write and does not.
    pub(crate) fn ladder_shadows_core(resolved: Option<&str>) -> bool {
        resolved.is_some_and(|name| name.contains("::"))
    }

    /// K5: the write-census stop over recorded nesting entries (rooted reads
    /// consult the as-written name alone).
    pub(crate) fn constant_write_shadows_ladder(
        &self,
        name: &str,
        nesting: &Nesting,
        rooted: bool,
    ) -> bool {
        if rooted {
            return self.constant_write_candidates.contains(name);
        }
        if self.constant_write_candidates.contains(name) {
            return true;
        }
        match nesting {
            Nesting::Recorded(chain) => chain.iter().any(|entry| {
                self.constant_write_candidates
                    .contains(&format!("{entry}::{name}"))
            }),
            Nesting::Lost => false,
            Nesting::Absent => false,
        }
    }

    /// Whether the project defines a constant named `name` ANYWHERE (toplevel,
    /// nested, or as a discovered class/module) — the scope-INDEPENDENT
    /// companion to [`Self::constant_shadowed`]. Used by `type_dot_new`'s
    /// stdlib-mint decline: a project-defined name colliding with a loaded-RBS
    /// short key (`Selector = Data.define(...)` vs an RBS `Selector`) keeps its
    /// project mint regardless of the caller's lexical-scope attachment
    /// (callers without `with_lexical_scopes` have an empty prefix, which would
    /// make the lexical predicate miss a nested definition). Conservative
    /// toward KEEPING the mint — the pre-existing behavior.
    pub fn constant_defined_anywhere(&self, name: &str) -> bool {
        self.toplevel_constants.contains(name)
            || self.nested_constant_namespaces.contains_key(name)
            || self.classes.contains_key(name)
    }
}

/// K5 production oracle: which qualified names the project itself binds.
/// RBS / core names stay off this seam so the singleton and
/// `constant_for_name` rungs still own them.
struct LadderOracle<'a> {
    source: &'a SourceIndex,
}

impl ConstantOracle for LadderOracle<'_> {
    fn constant(&self, candidate: &str) -> Option<OracleAnswer> {
        if self.source.qualified_literal_constants.contains_key(candidate)
            || self.source.qualified_typed_const_writes.contains_key(candidate)
            || self.source.constant_write_candidates.contains(candidate)
            || self.source.knows_discovered_decl(candidate)
        {
            return Some(OracleAnswer::Known);
        }
        // Exact toplevel class only. Do NOT use `project_declares_constant`'s
        // walk-gap `classes.contains_key(leaf)` fallback: that makes every
        // `<anything>::Bar` look declared once a toplevel `class Bar` exists,
        // so `Bar.new` inside `class Foo` resolved as `Foo::Bar`.
        if !candidate.contains("::") && self.source.toplevel_constants.contains(candidate) {
            return Some(OracleAnswer::Known);
        }
        None
    }

    fn namespace_known(&self, name: &str) -> bool {
        self.source.knows_discovered_decl(name) || self.source.knows_discovered_class(name)
    }
}

/// C5 visibility: whether a defining-namespace chain `ns` — the write site's
/// AS-WRITTEN `Module.nesting` entries — is visible at a use site whose own
/// nesting entries are `use_prefix`. The JOINED qualified path of `ns` must
/// equal the join of some WHOLE initial run of the use site's entries.
///
/// The WRITE side joins its entries (rigor-rs#906): a compact `class A::B`
/// names the same module `A::B` as `module A; class B`, so a write chain
/// `["A::B"]` is visible wherever the deep chain `["A", "B"]` is — the
/// reference's string-keyed `in_source_constants` table answers either
/// spelling through the other. The USE side stays ATOMIC: `class A::B`
/// contributes only the candidate `A::B::X`, never `A::X`, because Ruby's
/// `Module.nesting` pushes ONE entry per declaration keyword and a compact
/// spelling does not open `A`'s pool — splitting the entries was the
/// rigor-rs#878 round-1 FP, where `DIG` inside `class Float::Sub` wrongly
/// answered `Float::DIG`. Strictly WIDENING vs the entry-wise compare: every
/// chain the old filter admitted joins identically, so no visible entry
/// stops being visible and no fold is retracted.
fn c5_namespace_visible(ns: &[String], use_prefix: &[String]) -> bool {
    (0..=use_prefix.len()).any(|i| {
        ns.iter()
            .flat_map(|s| s.split("::"))
            .eq(use_prefix[..i].iter().flat_map(|s| s.split("::")))
    })
}

/// [`c5_namespace_visible`] restricted to the use site's header
/// BOUNDARIES (rigor-rs#666): the initial entry run the write's chain joins
/// to must end at a boundary [`Typer::enclosing_ns_boundaries`] reports.
/// With every prefix length as a boundary this is exactly
/// [`c5_namespace_visible`].
fn c5_namespace_visible_bounded(
    ns: &[String],
    use_prefix: &[String],
    use_boundaries: &[usize],
) -> bool {
    use_boundaries.iter().any(|&i| {
        i <= use_prefix.len()
            && ns
                .iter()
                .flat_map(|s| s.split("::"))
                .eq(use_prefix[..i].iter().flat_map(|s| s.split("::")))
    })
}

/// The lexical DEPTH of a defining-namespace chain — its joined path's
/// segment count, atomic entries expanded (`["A::B"]` is depth 2). The
/// innermost (deepest) visible entry wins a C5 consult, mirroring the
/// reference's innermost-first nesting walk; the as-written entry COUNT is no
/// measure of depth once compact spellings exist (`["A::B"]` and `["A"]` both
/// count one entry). Equal to the entry count for all-deep chains, so every
/// tie the old `ns.len()` key decided it decides the same way.
fn c5_namespace_depth(ns: &[String]) -> usize {
    ns.iter().map(|s| s.split("::").count()).sum()
}

/// C5: the static scalar key a hash-key NODE denotes, or `None` when dynamic.
/// Mirrors the Typer's `static_shape_key_of_node` (the reference's
/// `HashShape::ALLOWED_KEY_CLASSES`) so a harvested hash pins the same slots.
fn const_shape_key_of(node: &Node) -> Option<ShapeKey> {
    match node {
        Node::SymbolLit { raw, .. } => Some(ShapeKey::Sym(raw.clone())),
        Node::StringLit { broken: Some(bytes), .. } => Some(ShapeKey::BrokenStr(bytes.to_vec())),
        Node::StringLit { value, .. } => Some(ShapeKey::Str(value.clone())),
        Node::IntegerLit { value: Some(v), .. } => Some(ShapeKey::Int(*v)),
        Node::IntegerLit { digits: Some(d), .. } => Some(ShapeKey::BigInt(d.clone())),
        Node::IntegerLit { value: None, digits: None, .. } => None,
        Node::FloatLit { value, .. } => Some(ShapeKey::Float(value.to_bits())),
        Node::TrueLit { .. } => Some(ShapeKey::Bool(true)),
        Node::FalseLit { .. } => Some(ShapeKey::Bool(false)),
        Node::NilLit { .. } => Some(ShapeKey::Nil),
        _ => None,
    }
}

/// C5a: recursively collect ONE FILE's lexically-qualified `CONST = <literal>`
/// writes from `ast` under lexical `prefix`, in walk order. The first write of a
/// qualified name appends `(qualified, defining namespace, harvested value,
/// writes: 1)` to `out`; every repeat bumps that entry's `writes` (and never
/// re-harvests the value — the FIRST write wins, as before). Only
/// class/module/program BODIES are walked (a def-nested constant is out of
/// scope), mirroring the C1 override / fold discovery inclusion rule.
///
/// `seen` maps a qualified name to its position in `out` — a per-file scratch
/// map the caller owns so the recursion stays cheap.
///
/// The project-wide single-assignment gate is NOT here: [`SourceIndex::merge`]
/// sums the counts across files (Σ ≥ 2 ⇒ declined) and takes the first file's
/// value, which is exactly what one shared `first`/`multi` pair used to do.
pub(crate) fn collect_literal_constants(
    ast: &LoweredAst,
    node: NodeId,
    prefix: &[String],
    out: &mut Vec<HarvestedConstWrite>,
    seen: &mut HashMap<String, usize>,
    mutations: &ConstantMutations,
) {
    match ast.get(node) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                collect_literal_constants(ast, child, prefix, out, seen, mutations);
            }
        }
        Node::ClassDef { name, rooted, body, .. } | Node::ModuleDef { name, rooted, body, .. } => {
            if name.is_empty() {
                return;
            }
            // Atomic `Module.nesting` entries — `class Float::Sub` is ONE
            // entry, not `Float` + `Sub` (rigor-rs#878 review; see
            // [`collect_lexical_scopes`]).
            //
            // K4/K5 (#1184/#1185), behind `DECL_SITE_NESTING_CONST_SWITCH`
            // (ON with the read ladder): a `::`-rooted header RESETS the
            // harvest prefix (`Source::ConstantPath.declaration_prefix`,
            // the reference's `walk_typed_declaration?`): `K = 9` inside
            // `module Outer; class ::Rooted` files under `Rooted::K`, a
            // name the toplevel reopen's reads resolve — not the
            // `Outer::Rooted::K` the lexical peel invented (#920). The
            // body's `Module.nesting` keeps `Outer` as a live rung in the
            // K1 table (`const_resolver::nesting`); this candidate-prefix
            // walk models the write's CREF, which the reset re-anchors.
            let child_prefix = if rigor_parse::DECL_SITE_NESTING_CONST_SWITCH && *rooted {
                vec![name.clone()]
            } else {
                let mut p = prefix.to_vec();
                p.push(name.clone());
                p
            };
            for &child in body {
                collect_literal_constants(ast, child, &child_prefix, out, seen, mutations);
            }
        }
        Node::ConstantWrite { name, value, .. } => {
            let qualified = qualify(prefix, name);
            match seen.get(&qualified) {
                Some(&at) => {
                    out[at].writes += 1;
                    // rigor-rs#910 — the reference's `in_source_constants`
                    // unions every write's rvalue; the typed rung needs the
                    // RHS node of the repeat writes too.
                    out[at].values.push(*value);
                }
                None => {
                    // Issue #540: a constant this file MUTATES is harvested
                    // Dynamic-wrapped, so a read no longer folds through the
                    // literal shape. Applied at insert time rather than as a
                    // second pass over the accumulator — the census is a pure
                    // function of the same file, so the result is identical and
                    // the merge stays untouched.
                    let mutation = mutations.get(&qualified);
                    let lit = empty_seed_lit(ast, *value)
                        .unwrap_or_else(|| const_lit_of(ast, *value))
                        .map(|l| widen_if_mutated(&qualified, l, mutations));
                    seen.insert(qualified.clone(), out.len());
                    out.push(HarvestedConstWrite {
                        mutation,
                        qualified,
                        namespace: prefix.to_vec(),
                        lit,
                        values: vec![*value],
                        writes: 1,
                    });
                }
            }
        }
        // Every other node kind is transparent to the constant-write walk:
        // writes under a conditional, a block, a loop, a begin/rescue or a
        // method body are all recorded by the reference's
        // `walk_constant_writes` (`walk_constant_write_children` recurses
        // through every child). Descending only the declaration bodies above
        // left a conditional or block rebind invisible, so the port kept the
        // first write's literal (and `X.class` minted a stale singleton)
        // where the reference unions every write.
        Node::Definition { is_singleton_class: true, .. } => {
            // A bare write under `class <<` lands on the singleton's
            // unnameable constant table; the reference declines it rather
            // than filing it under the enclosing class. Keep ignoring it.
        }
        _ => {
            let mut children = Vec::new();
            super::def_attribution::def_walk_children(ast.get(node), &mut children);
            for child in children {
                collect_literal_constants(ast, child, prefix, out, seen, mutations);
            }
        }
    }
}

/// Upstream v0.4.7 (#2500, `ScopeIndexer::EmptySeed.erase`): a constant
/// seeded with an empty literal is the accumulator idiom — filled later,
/// often from another file — so the census records it without its
/// emptiness: `[]` as `Array[untyped]`, `{}` as `Hash[untyped, untyped]`,
/// `""` as `String`. `Some(None)` answers an empty seed, which is not
/// harvested and declines: a bare `Array` / `Hash` nominal would render
/// `for Array` where the reference says `for Array[Dynamic[top]]` (PR #481
/// review, a matched row with a different message). `None` is no empty
/// seed. A `.freeze`d empty literal is no seed (`EMPTY = [].freeze` keeps
/// folding).
pub(crate) fn empty_seed_lit(ast: &LoweredAst, node: NodeId) -> Option<Option<ConstLit>> {
    match ast.get(node) {
        Node::StringLit { value, .. } if value.is_empty() => Some(None),
        Node::ArrayLit { elements, .. } if elements.is_empty() => Some(None),
        Node::HashLit { elements, .. } if elements.is_empty() => Some(None),
        // `+""` and `X.dup` of a seed: neither harvests as a literal today.
        _ => None,
    }
}

/// The file's mutation census for ONE qualified constant: the whole-name
/// `census_mutated_type` flag and the element-read paths whose reached element
/// (`MutatedElementCensus.widen`) is widened. `elements` is shallowest-first,
/// recording order kept on ties — the reference's `ordered` ordering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConstMutationInfo {
    pub(crate) whole: bool,
    pub(crate) elements: Vec<Vec<ConstElementStep>>,
}

impl ConstMutationInfo {
    pub(crate) fn is_empty(&self) -> bool {
        !self.whole && self.elements.is_empty()
    }

    pub(crate) fn is_mutated(&self) -> bool {
        !self.is_empty()
    }
}

/// Upstream #540 / #3264 — the qualified constants THIS FILE mutates, whole or
/// through an element read, from the lowering's raw census
/// ([`rigor_parse::ConstMutation`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct ConstantMutations {
    map: HashMap<String, ConstMutationInfo>,
}

impl ConstantMutations {
    pub(crate) fn get(&self, qualified: &str) -> ConstMutationInfo {
        self.map.get(qualified).cloned().unwrap_or_default()
    }

    fn record_whole(&mut self, name: String) {
        self.map.entry(name).or_default().whole = true;
    }

    fn record_element(&mut self, name: String, steps: &[ConstElementStep]) {
        let info = self.map.entry(name).or_default();
        if !info.elements.iter().any(|s| s.as_slice() == steps) {
            info.elements.push(steps.to_vec());
        }
    }
}

/// Wrap a harvested constant value as the reference's
/// `widen_mutated_constants` does: whole-name mutations floor the carrier
/// (`census_mutated_type`), then each element path widens only the element it
/// reaches (`MutatedElementCensus.widen`), keeping arity and sibling slots.
pub(crate) fn widen_if_mutated(
    qualified: &str,
    lit: ConstLit,
    mutations: &ConstantMutations,
) -> ConstLit {
    let info = mutations.get(qualified);
    if info.is_empty() {
        return lit;
    }
    let mut current = lit;
    if info.whole {
        current = census_mutated_type_const_lit(&current);
    }
    for steps in &info.elements {
        if let Some(updated) = const_lit_widen(&current, steps) {
            current = updated;
        }
    }
    current
}

/// Upstream #540 (`fc3b8b42`) / #3264 (`MutatedElementCensus`) — the qualified
/// constants THIS FILE mutates, from the lowering's raw census
/// ([`rigor_parse::ConstMutation`]).
///
/// A site counts when it is an `Index{Or,And,Operator}Write` / attribute-or-index
/// writer (`method: None`) or when its method is in upstream's `SHAPE_MUTATORS`
/// ([`crate::is_shape_mutator`]) — the reference's `mutating_receiver_of`,
/// which read `ARRAY_MUTATORS` ∪ `HASH_MUTATORS` alone until pin `e59b7b89`
/// added the String and `HashLookupMutation` tables. A BARE receiver name
/// contributes EVERY lexical-resolution candidate (`A::B` + `C` yields
/// `A::B::C`, `A::C`, `C`, mirroring how the reads resolve); a `A::B` PATH
/// receiver contributes the same ladder (over-recording only widens, the safe
/// direction). A mutation through an element read is recorded under the same
/// candidates with its steps instead of as a whole-name mutation.
///
/// Same-file scope: the census is built per file, so a mutation in ANOTHER file
/// never widens this file's fold — which is also what the reference's per-file
/// `in_source_constants` table gives.
pub(crate) fn constant_mutations(ast: &LoweredAst) -> ConstantMutations {
    let mut out = ConstantMutations::default();
    for m in ast.const_mutations() {
        if let Some(method) = &m.method {
            if !crate::is_shape_mutator(method) {
                continue;
            }
        }
        if m.receiver.is_empty() {
            continue;
        }
        for keep in 0..=m.prefix.len() {
            let prefix = &m.prefix[..m.prefix.len() - keep];
            let candidate = if prefix.is_empty() {
                m.receiver.clone()
            } else {
                format!("{}::{}", prefix.join("::"), m.receiver)
            };
            match &m.element_steps {
                Some(steps) => out.record_element(candidate, steps),
                None => out.record_whole(candidate),
            }
        }
    }
    for info in out.map.values_mut() {
        info.elements.sort_by_key(|steps| steps.len());
    }
    out
}

/// `MutatedElementCensus::IMMUTABLE_CLASSES`: values whose `<<` / `[]=` / … is
/// not an in-place mutation (`Integer#<<` shifts, a `nil` element raises).
const CONST_IMMUTABLE_CLASSES: &[&str] = &[
    "Integer",
    "Float",
    "Rational",
    "Complex",
    "Symbol",
    "TrueClass",
    "FalseClass",
    "NilClass",
    "Range",
];

fn const_lit_is_string(lit: &ConstLit) -> bool {
    matches!(lit, ConstLit::Scalar(Scalar::Str(_)) | ConstLit::Scalar(Scalar::BrokenStr(_)))
}

fn const_lit_nominal(class: &str, args: Vec<ConstLit>) -> ConstLit {
    ConstLit::Nominal { class: class.to_owned(), args }
}

/// `Type::Combinator.union`: flatten nested unions and dedup, preserving the
/// first occurrence's order (the literal harvest never produces an unsorted
/// union).
fn const_lit_union(members: Vec<ConstLit>) -> ConstLit {
    let mut flat = Vec::new();
    for member in members {
        match member {
            ConstLit::Union(inner) => flat.extend(inner),
            other => flat.push(other),
        }
    }
    let mut unique = Vec::new();
    for member in flat {
        if !unique.contains(&member) {
            unique.push(member);
        }
    }
    match unique.len() {
        0 => ConstLit::Untyped,
        1 => unique.pop().unwrap(),
        _ => ConstLit::Union(unique),
    }
}

/// `Type::Combinator.widen_value_pinned` on a harvested literal: a scalar
/// value pin becomes its class nominal (`Constant[nil]` stays pinned); unions
/// widen memberwise; every other carrier is untouched.
fn const_lit_widen_value_pinned(lit: &ConstLit) -> ConstLit {
    match lit {
        ConstLit::Scalar(Scalar::Nil) => lit.clone(),
        ConstLit::Scalar(scalar) => {
            const_lit_nominal(crate::folding::scalar_class(scalar), Vec::new())
        }
        ConstLit::Union(members) => {
            const_lit_union(members.iter().map(const_lit_widen_value_pinned).collect())
        }
        _ => lit.clone(),
    }
}

/// `UnknownStoreWidening.value_pinned_collection?`.
fn const_lit_value_pinned_collection(lit: &ConstLit) -> bool {
    match lit {
        ConstLit::Union(members) => members.iter().any(const_lit_value_pinned_collection),
        ConstLit::Nominal { class, args }
            if matches!(class.as_str(), "Array" | "Hash") && !args.is_empty() =>
        {
            args.iter().any(|arg| const_lit_widen_value_pinned(arg) != *arg)
        }
        _ => false,
    }
}

/// `MutatedCarrierWidening.census_unpinned_argument`.
fn census_unpinned_argument_const_lit(lit: &ConstLit) -> ConstLit {
    match lit {
        ConstLit::Tuple(_) | ConstLit::Hash(_) => census_unpinned_carrier_const_lit(lit),
        ConstLit::Scalar(_) if const_lit_is_string(lit) => const_lit_nominal("String", Vec::new()),
        ConstLit::Nominal { .. } => census_unpinned_content_const_lit(lit),
        ConstLit::Union(members) => {
            let mapped: Vec<ConstLit> =
                members.iter().map(census_unpinned_argument_const_lit).collect();
            if mapped == *members {
                lit.clone()
            } else {
                const_lit_union(mapped)
            }
        }
        _ => lit.clone(),
    }
}

/// `MutatedCarrierWidening.census_unpinned_content`.
fn census_unpinned_content_const_lit(lit: &ConstLit) -> ConstLit {
    let ConstLit::Nominal { class, args } = lit else {
        return lit.clone();
    };
    if !matches!(class.as_str(), "Array" | "Hash") || args.is_empty() {
        return lit.clone();
    }
    let mapped: Vec<ConstLit> = args.iter().map(census_unpinned_argument_const_lit).collect();
    if mapped == *args {
        lit.clone()
    } else {
        const_lit_nominal(class, mapped)
    }
}

/// `UnknownStoreWidening.gradual_content`.
fn const_lit_gradual_content(lit: &ConstLit) -> ConstLit {
    match lit {
        ConstLit::Union(members) => {
            const_lit_union(members.iter().map(const_lit_gradual_content).collect())
        }
        ConstLit::Nominal { class, args }
            if matches!(class.as_str(), "Array" | "Hash") && !args.is_empty() =>
        {
            let mapped = args
                .iter()
                .map(|arg| const_lit_union(vec![arg.clone(), ConstLit::Untyped]))
                .collect();
            const_lit_nominal(class, mapped)
        }
        _ => lit.clone(),
    }
}

/// `MutatedCarrierWidening.census_unpinned_carrier`.
fn census_unpinned_carrier_const_lit(lit: &ConstLit) -> ConstLit {
    match lit {
        ConstLit::Hash(_) => const_lit_nominal(
            "Hash",
            vec![ConstLit::Untyped, ConstLit::Untyped],
        ),
        ConstLit::Tuple(_) => const_lit_nominal("Array", vec![ConstLit::Untyped]),
        ConstLit::Scalar(_) if const_lit_is_string(lit) => const_lit_nominal("String", Vec::new()),
        ConstLit::Nominal { .. } => {
            let pinned = const_lit_value_pinned_collection(lit);
            let unpinned = census_unpinned_content_const_lit(lit);
            if pinned {
                const_lit_gradual_content(&unpinned)
            } else {
                unpinned
            }
        }
        _ => lit.clone(),
    }
}

/// `MutatedCarrierWidening.census_mutated_type`: unpin every member carrier
/// and wrap the union in `Dynamic`.
fn census_mutated_type_const_lit(lit: &ConstLit) -> ConstLit {
    let facet = match lit {
        ConstLit::Widened(inner) => inner.as_ref(),
        other => other,
    };
    let mapped: Vec<ConstLit> = match facet {
        ConstLit::Union(members) => {
            members.iter().map(census_unpinned_carrier_const_lit).collect()
        }
        other => vec![census_unpinned_carrier_const_lit(other)],
    };
    ConstLit::Widened(Box::new(const_lit_union(mapped)))
}

/// `MutatedElementCensus.mutable?`.
fn const_lit_mutable(lit: &ConstLit) -> bool {
    match lit {
        ConstLit::Scalar(_) => const_lit_is_string(lit),
        ConstLit::Tuple(_)
        | ConstLit::Hash(_)
        | ConstLit::Widened(_)
        | ConstLit::Untyped
        | ConstLit::BareArray
        | ConstLit::BareHash => true,
        ConstLit::Nominal { class, .. } => {
            !CONST_IMMUTABLE_CLASSES.contains(&class.as_str())
        }
        ConstLit::Union(members) => members.iter().any(const_lit_mutable),
        ConstLit::Range(_) => false,
    }
}

/// `MutatedElementCensus.leaf`.
fn const_lit_leaf(lit: &ConstLit) -> Option<ConstLit> {
    if !const_lit_mutable(lit) {
        return None;
    }
    let after = census_mutated_type_const_lit(lit);
    (after != *lit).then_some(after)
}

/// `MutatedElementCensus.tuple_positions` for one step.
fn const_tuple_positions(size: usize, step: &ConstElementStep) -> Vec<usize> {
    match step {
        ConstElementStep::All
        | ConstElementStep::Sym(_)
        | ConstElementStep::Str(_)
        | ConstElementStep::BrokenStr(_) => (0..size).collect(),
        ConstElementStep::First => {
            if size == 0 {
                Vec::new()
            } else {
                vec![0]
            }
        }
        ConstElementStep::Last => {
            if size == 0 {
                Vec::new()
            } else {
                vec![size - 1]
            }
        }
        ConstElementStep::Index(index) => {
            let position = if *index < 0 { *index + size as i64 } else { *index };
            if position >= 0 && (position as usize) < size {
                vec![position as usize]
            } else {
                Vec::new()
            }
        }
        ConstElementStep::BigInt(_) => Vec::new(),
    }
}

fn const_hash_target(
    key: ShapeKey,
    members: &[(ShapeKey, ConstLit)],
    rest: &[ConstElementStep],
) -> Vec<(ShapeKey, Vec<ConstElementStep>)> {
    if members.iter().any(|(member_key, _)| *member_key == key) {
        vec![(key, rest.to_vec())]
    } else {
        Vec::new()
    }
}

/// `MutatedElementCensus.hash_shape_targets`.
fn const_hash_shape_targets(
    members: &[(ShapeKey, ConstLit)],
    steps: &[ConstElementStep],
) -> Vec<(ShapeKey, Vec<ConstElementStep>)> {
    let rest = &steps[1..];
    match &steps[0] {
        ConstElementStep::All => members
            .iter()
            .map(|(key, _)| (key.clone(), rest.to_vec()))
            .collect(),
        ConstElementStep::Sym(sym) => {
            const_hash_target(ShapeKey::Sym(sym.clone()), members, rest)
        }
        ConstElementStep::Str(s) => const_hash_target(ShapeKey::Str(s.clone()), members, rest),
        ConstElementStep::BrokenStr(bytes) => {
            const_hash_target(ShapeKey::BrokenStr(bytes.clone()), members, rest)
        }
        ConstElementStep::Index(index) => {
            const_hash_target(ShapeKey::Int(*index), members, rest)
        }
        ConstElementStep::BigInt(digits) => {
            const_hash_target(ShapeKey::BigInt(digits.clone()), members, rest)
        }
        ConstElementStep::First => {
            let reaches_value = matches!(
                rest.first(),
                Some(
                    ConstElementStep::Index(1)
                        | ConstElementStep::Index(-1)
                        | ConstElementStep::Last
                        | ConstElementStep::All
                )
            );
            if !reaches_value {
                return Vec::new();
            }
            let remaining = rest[1..].to_vec();
            members
                .iter()
                .map(|(key, _)| (key.clone(), remaining.clone()))
                .collect()
        }
        ConstElementStep::Last => Vec::new(),
    }
}

/// `MutatedElementCensus.widen` on a harvested literal. `None` is the
/// reference's `nil` — the steps reach nothing widenable (an immutable
/// element, an out-of-range index, a missing key), so the table keeps its pin.
fn const_lit_widen(lit: &ConstLit, steps: &[ConstElementStep]) -> Option<ConstLit> {
    if steps.is_empty() {
        return const_lit_leaf(lit);
    }
    let rest = &steps[1..];
    match lit {
        ConstLit::Tuple(elems) => {
            let mut out = elems.clone();
            let mut widened_any = false;
            for position in const_tuple_positions(out.len(), &steps[0]) {
                if let Some(inner) = out.get(position).and_then(|e| const_lit_widen(e, rest)) {
                    out[position] = inner;
                    widened_any = true;
                }
            }
            widened_any.then_some(ConstLit::Tuple(out))
        }
        ConstLit::Hash(members) => {
            let mut out = members.clone();
            let mut widened_any = false;
            for (key, remaining) in const_hash_shape_targets(members, steps) {
                if let Some(index) = out.iter().position(|(member_key, _)| *member_key == key) {
                    if let Some(inner) = const_lit_widen(&out[index].1, &remaining) {
                        out[index].1 = inner;
                        widened_any = true;
                    }
                }
            }
            widened_any.then_some(ConstLit::Hash(out))
        }
        ConstLit::Union(members) => {
            let mut widened_any = false;
            let rebuilt: Vec<ConstLit> = members
                .iter()
                .map(|member| match const_lit_widen(member, steps) {
                    Some(widened) => {
                        widened_any = true;
                        widened
                    }
                    None => member.clone(),
                })
                .collect();
            widened_any.then(|| const_lit_union(rebuilt))
        }
        ConstLit::Widened(inner) => {
            const_lit_widen(inner, steps).map(|inner| ConstLit::Widened(Box::new(inner)))
        }
        ConstLit::Nominal { .. } | ConstLit::BareArray | ConstLit::BareHash => {
            let updated = census_unpinned_content_const_lit(lit);
            (updated != *lit).then_some(updated)
        }
        ConstLit::Scalar(_) | ConstLit::Range(_) | ConstLit::Untyped => None,
    }
}

/// A range literal endpoint's static value (`static_range_endpoint`'s literal
/// half): `None` endpoint is static nil, and a literal Integer / Float /
/// String is its pinned scalar. Any other endpoint declines so the typed
/// in-source table types the range with endpoint classes.
fn literal_range_endpoint(ast: &LoweredAst, endpoint: Option<NodeId>) -> Option<Option<Scalar>> {
    let Some(id) = endpoint else {
        return Some(None);
    };
    let value = match ast.get(id) {
        Node::IntegerLit { value: Some(v), .. } => Scalar::Int(*v),
        Node::IntegerLit { digits: Some(d), .. } => Scalar::BigInt(d.clone()),
        Node::IntegerLit { value: None, digits: None, .. } => return None,
        Node::FloatLit { value, .. } => Scalar::Float(*value),
        Node::StringLit { value, broken, .. } => {
            Scalar::string_lit(value, broken.as_deref())
        }
        _ => return None,
    };
    Some(Some(value))
}

/// C5: harvest a `ConstLit` from a constant's RHS `node`, or `None` when the RHS
/// is not FULLY literal (declining the whole constant). Recurses into array /
/// hash elements — any non-literal element declines the entire structure (a
/// splat / dynamic key / non-literal value ⇒ `None`), so a recorded value is
/// always exactly the carrier the Typer builds for the same inline literal.
pub(crate) fn const_lit_of(ast: &LoweredAst, node: NodeId) -> Option<ConstLit> {
    match ast.get(node) {
        Node::IntegerLit { value: Some(v), .. } => Some(ConstLit::Scalar(Scalar::Int(*v))),
        Node::IntegerLit { digits: Some(d), .. } => {
            Some(ConstLit::Scalar(Scalar::BigInt(d.clone())))
        }
        Node::IntegerLit { value: None, digits: None, .. } => None,
        Node::FloatLit { value, .. } => Some(ConstLit::Scalar(Scalar::Float(*value))),
        Node::StringLit { value, broken, .. } => {
            Some(ConstLit::Scalar(Scalar::string_lit(value, broken.as_deref())))
        }
        Node::SymbolLit { raw, .. } => Some(ConstLit::Scalar(Scalar::Sym(raw.clone()))),
        Node::TrueLit { .. } => Some(ConstLit::Scalar(Scalar::Bool(true))),
        Node::FalseLit { .. } => Some(ConstLit::Scalar(Scalar::Bool(false))),
        Node::NilLit { .. } => Some(ConstLit::Scalar(Scalar::Nil)),
        Node::ArrayLit { elements, .. } => {
            let mut elems = Vec::with_capacity(elements.len());
            for &e in elements {
                // Slice B: one non-literal element no longer declines the whole
                // constant — it degrades to the projection-inert bare nominal.
                // The reference never declines here either (it types the hole
                // and keeps a Tuple), so this is a spelling of the SAME
                // constant, one precision tier lower.
                match const_lit_of(ast, e) {
                    Some(l) => elems.push(l),
                    None => return Some(ConstLit::BareArray),
                }
            }
            Some(ConstLit::Tuple(elems))
        }
        Node::HashLit { elements, all_assoc, .. } => {
            if !*all_assoc {
                // A `**` splat / non-assoc element. The reference degrades to a
                // widened `Hash[K, V]` (probes p3b/p3b2), never declines.
                return Some(ConstLit::BareHash);
            }
            let mut members: Vec<(ShapeKey, ConstLit)> = Vec::with_capacity(elements.len() / 2);
            let mut i = 0;
            while i + 1 < elements.len() {
                // A dynamic key (probe p3c) or a non-literal value (p1, the
                // lambda-hash shape) degrades the container, not the constant.
                let Some(key) = const_shape_key_of(ast.get(elements[i])) else {
                    return Some(ConstLit::BareHash);
                };
                let Some(value) = const_lit_of(ast, elements[i + 1]) else {
                    return Some(ConstLit::BareHash);
                };
                // Last-wins on a duplicate key (mirrors `hash_shape_or_hash`).
                if let Some(m) = members.iter_mut().find(|m| m.0 == key) {
                    m.1 = value;
                } else {
                    members.push((key, value));
                }
                i += 2;
            }
            Some(ConstLit::Hash(members))
        }
        Node::Range { left, right, exclude_end, .. } => {
            let left = literal_range_endpoint(ast, *left)?;
            let right = literal_range_endpoint(ast, *right)?;
            rigor_types::RangeScalar::new(left, right, *exclude_end)
                .map(ConstLit::Range)
        }
        // `.freeze` is identity on the literal (M2-GO slice 1): the ubiquitous
        // `CONST = %w[...].freeze` / `{...}.freeze` spelling (RuboCop's
        // Style/MutableConstant autocorrect) harvests as the literal underneath.
        // Zero-arg, block-free `freeze` only; recursion makes nested
        // `["a".freeze].freeze` work at any depth. The reference folds the same
        // way (probed: `A = %w[a b].freeze; A.exclude?("c")` fires there).
        Node::Call { receiver: Some(r), method, args, block_body, .. }
            if method == "freeze" && args.is_empty() && block_body.is_empty() =>
        {
            const_lit_of(ast, *r)
        }
        _ => None,
    }
}
