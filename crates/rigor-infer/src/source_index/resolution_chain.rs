//! Upstream v0.4.1 (ADR-119 / ADR-24 amended; rigortype/rigor#1578, #1594,
//! #1605, #1606, #1623, #1631) — Ruby's ancestor order for a project class,
//! and the conservative half of `DefinerResolution`: the one question "which
//! project definer does Ruby call for `name`?", answered only where the
//! reference's answer is `Known`, and declined (`None`) everywhere else.
//!
//! The reference builds a `ResolutionChain` (CRuby's `include_modules_at`
//! insertion rule replayed over the discovery tables) and reads the first
//! definer off it, declining (`UNKNOWN`) where:
//!
//! * a node on the chain carries an unpositioned mixin edge (a conditional,
//!   block, hook, receiver-form or unrecordable edge) that per-name
//!   `Relevance` cannot discharge, or is declared in several files with
//!   several edges ([`AncestryIndex`] holds the port's census of those);
//! * the replay met a FORK (a module reaching the chain by a second route —
//!   the reference settles one include-side fork through a retro world; the
//!   port declines on every fork, which only declines more);
//! * an external ancestor ahead of the definer may answer first (one RBS does
//!   not know, or knows and declares the name in);
//! * the definer rests on a `possible` def or a contested visibility (the
//!   reference then asks the next candidate, and two candidates with
//!   different owners never agree);
//! * the chain was cut at [`CHAIN_LIMIT`] project entries.
//!
//! Every gap between this and the reference is on the declining side: a fork
//! the reference settles, a named mark whose closure holds a node the port
//! cannot classify, or an entry the port's `known_user` reads as external.

use std::collections::{HashMap, HashSet};

use rigor_index::CoreIndex;
use rigor_parse::{
    AncestryFacts, EnvelopeMark, HookExtendKind, MIXIN_UNNAMED, MIXIN_WILDCARD, MixinSide, OpenNamesMark,
    Visibility,
};

/// `?` ([`MIXIN_UNNAMED`]) rides beside `*` ([`MIXIN_WILDCARD`]) in every list
/// the census writes — `UNNAMED_LIST` is `["*", "?"]` — so a name-reader that
/// treated `?` as a resolvable name would answer wrongly wherever the
/// reference's `includes_of` / `discovered_extends` hold no such name. Every
/// marker check reads both.
fn mixin_marker(n: &str) -> bool {
    n == MIXIN_WILDCARD || n == MIXIN_UNNAMED
}

use super::{DefKind, SourceIndex, OVERRIDE_ANCESTOR_WALK_LIMIT};

/// `ResolutionChain::LIMIT` — the project entries a chain may hold.
const CHAIN_LIMIT: usize = 100;

/// The method-independent half of `object_mixin_may_define` (rigor-rs#464):
/// `Object`'s mixin closure collected once per index instead of re-walked per
/// diagnostic. Every member below is a SET the per-edge walks of the removed
/// `mixin_edge_may_define` would have unioned over — the per-method questions
/// (`records_name`, `macro_named`, `external_may_define`) are asked per call.
#[derive(Default)]
pub(crate) struct ObjectMixins {
    /// A walk's per-owner `seen` passed [`CHAIN_LIMIT`]: uncertainty — every
    /// method may be defined, unconditionally.
    cut: bool,
    /// Some reached module carries a hook-dirty edge. Answers a bare call
    /// only. A wildcard include mark is ORDER-only here (reference
    /// `MixinAccumulator`: the module SET is unknown only when `?` rides with
    /// it, and `ObjectMixins` reads the recorded entries rather than either
    /// mark), so it does not taint this union.
    tainted: bool,
    /// `known_user("Object")` — `Object`'s own `records_name` is asked per
    /// method.
    object_records: bool,
    /// The reachable `known_user` project modules, deduped across seeds.
    modules: Vec<String>,
    module_set: HashSet<String>,
    /// Edges resolving to nothing or to a non-`known_user` project module:
    /// `(from, raw, declared)`. Each asks `macro_named` on `declared` and
    /// the RBS surface of `(from, raw)` per method; with no RBS answer, only
    /// a wholly undeclared edge is opaque. A body-less project module is
    /// declared and therefore known NOT to define the method
    /// (`ObjectMixins.declared?`, rigor-rs#665).
    opaque: Vec<(String, String, Option<String>)>,
    opaque_set: HashSet<(String, String)>,
}

/// The merged per-owner ancestry facts ([`AncestryFacts`] across files).
#[derive(Default)]
pub(crate) struct AncestryIndex {
    pub(crate) include_listed: HashMap<String, Vec<String>>,
    extend_listed: HashMap<String, Vec<String>>,
    pub(crate) possible: HashSet<(String, String)>,
    contested: HashSet<(String, String)>,
    dirty: HashSet<String>,
    /// Owners recording hook evidence beyond `dirty`
    /// ([`AncestryFacts::hook_owners`]).
    hook_owners: HashSet<String>,
    /// Owners with a receiverless instance hook `def`
    /// ([`AncestryFacts::instance_hook_def_owners`]).
    instance_hook_def_owners: HashSet<String>,
    /// Owners with a receiverless instance `def method_missing`
    /// ([`AncestryFacts::instance_method_missing_owners`]).
    instance_method_missing_owners: HashSet<String>,
    /// Per owner, its direct mixin statements in order: `(prepend?, group)`.
    groups: HashMap<String, Vec<(bool, Vec<String>)>>,
    /// Upstream v0.5.1 (#3698, `MixinAccumulator::BOUND` side): per owner,
    /// the first segments of the constant references a bound mixin argument
    /// was rewritten to ([`AncestryFacts::bound_mixins`]). The cross-file
    /// guard (`guard_bound_mixins`) declines an owner's include side when
    /// the project declares a nested name with one of these last segments.
    bound_roots: HashMap<String, Vec<String>>,
    /// Per owner, EVERY recorded instance mixin edge in write order —
    /// [`AncestryFacts::written_mixins`]'s fold: positioned statements,
    /// unpositioned named edges and receiver-form edges interleaved, the
    /// `MixinAccumulator` list `discovered_includes` freezes. `(prepend?,
    /// names)`.
    pub(crate) written: HashMap<String, Vec<(bool, Vec<String>)>>,
    decl_files: HashMap<String, usize>,
    def_owners: HashSet<String>,
    /// Owners with at least one receiverless instance `def`
    /// ([`AncestryFacts::instance_def_owners`]) — the extends fold's
    /// `def_nodes` source.
    instance_def_owners: HashSet<String>,
    /// Upstream v0.4.2 (#1706): every file's top-level `include` names
    /// ([`AncestryFacts::toplevel_includes`]), project-wide, deduplicated.
    toplevel_includes: Vec<String>,
    /// Upstream v0.4.2 (#1701): the gated vendored features some analysed
    /// file requires ([`AncestryFacts::required_features`]).
    required_features: HashSet<String>,
    /// Upstream v0.4.6 (#2264): the first segment of every feature some
    /// analysed file requires ([`AncestryFacts::required_segments`]).
    required_segments: HashSet<String>,
    /// Upstream v0.4.6 (#2269): per owner candidate, its singleton-side
    /// mixins ([`AncestryFacts::singleton_mixins`]), the wildcard included.
    singleton_listed: HashMap<String, Vec<String>>,
    /// Upstream v0.4.6 (#2094): `(owner, name)` macro-named slots
    /// ([`AncestryFacts::macro_names`]).
    pub(crate) macro_names: HashSet<(String, String)>,
    /// Upstream v0.4.5 (#2086): per owner candidate, its receiver-form
    /// instance mixins ([`AncestryFacts::receiver_mixins`]).
    receiver_listed: HashMap<String, Vec<String>>,
    /// Upstream v0.4.8 (#2991): owners defining an `extend`-triggered hook
    /// ([`AncestryFacts::extend_hook_owners`]) — `extend_reshapes_instance?`'s
    /// `defines_any?` half.
    extend_hook_owners: HashSet<String>,
    /// rigor-rs#666 — per bare name, the namespaces a non-memo constant
    /// WRITE of it sits in ([`AncestryFacts::shadow_writes`]), deduplicated:
    /// a nested write makes the read resolve the written value (the
    /// reference's `in_source_constants` reading), never the RBS class
    /// object.
    pub(crate) constant_write_namespaces: HashMap<String, Vec<Vec<String>>>,
    /// rigor-rs#666 — per module owner, the modules its `included` /
    /// `prepended` hook extends the INCLUDER with ([`AncestryFacts::
    /// hook_extends`], the reference's `include_hook_edges`), the
    /// WILDCARD (an extend the census cannot place) included, each entry
    /// carrying the hook that runs it.
    pub(crate) hook_extends: HashMap<String, Vec<(HookExtendKind, String)>>,
    /// rigor-rs#813 — `(owner, mark)` open-names envelope facts
    /// ([`AncestryFacts::open_names`]).
    open_names: HashSet<(String, OpenNamesMark)>,
    /// rigor-rs#976 — `(owner, method)` instance parameter envelopes a
    /// possible contribution contested. A later certain `def` does not
    /// clear the row (`contest_envelope` only adds).
    contested_envelopes: HashSet<(String, String)>,
    /// Per owner, the singleton-side `extend`/`module_function` calls in
    /// write order, each call's names as one group (the reference's
    /// `discovered_extends` search order: later statements first, one call's
    /// arguments in call order).
    singleton_groups: HashMap<String, Vec<Vec<String>>>,
    /// Per owner, the singleton-side prepend calls in write order.
    singleton_prepend_groups: HashMap<String, Vec<Vec<String>>>,
    /// Owners with at least one macro-named call (`macro_names`'s keys), for
    /// the O(1) `known_user` arm.
    macro_owners: HashSet<String>,
    /// `(owner, method)` singleton defs the harvest did not record (a
    /// conditional or block-written `def self.x`).
    pub(crate) possible_singletons: HashSet<(String, String)>,
    /// Per `(owner, method)`, the files holding a possible singleton def.
    possible_singleton_files: HashMap<(String, String), HashSet<usize>>,
    /// `(synthetic owner, method)` non-public `class_methods` block defs.
    concern_block_nonpublic: HashSet<(String, String)>,
    /// `(owner, method)` foreign singleton definers (`def C.x` outside C's
    /// body, `C.define_singleton_method(:x)`).
    pub(crate) object_singleton_definers: HashSet<(String, String)>,
    /// Upstream v0.5.1 (#3732/#3769/#3771/#3895/#3567): the per-owner envelope
    /// marks, with `<hook-reach>` and `<value-used>` as reserved owners.
    pub(crate) envelopes: HashMap<String, HashSet<EnvelopeMark>>,
}

/// The `entry::head` probe `eval_constant_receiver_prefix` makes of the
/// file's declared names: `candidate` minus the receiver path's `tail`
/// segments — `NS::A::B` for `A::B.include(M)` probes `NS::A`.
fn head_probe(candidate: &str, tail: usize) -> &str {
    let mut s = candidate;
    for _ in 0..tail {
        s = s.rsplit_once("::").map(|(p, _)| p).unwrap_or(s);
    }
    s
}

impl AncestryIndex {
    pub(crate) fn ingest<'a>(
        &mut self,
        file: usize,
        facts: &AncestryFacts,
        declared: impl Iterator<Item = &'a str>,
    ) {
        for u in &facts.unpositioned {
            let table = match u.side {
                MixinSide::Include => &mut self.include_listed,
                MixinSide::Extend => &mut self.extend_listed,
            };
            for o in &u.owners {
                let list = table.entry(o.clone()).or_default();
                for n in &u.names {
                    if !list.contains(n) {
                        list.push(n.clone());
                    }
                }
            }
        }
        self.open_names.extend(facts.open_names.iter().cloned());
        self.contested_envelopes
            .extend(facts.contested_envelopes.iter().cloned());
        self.possible.extend(facts.possible_methods.iter().cloned());
        self.contested.extend(facts.contested_visibilities.iter().cloned());
        self.dirty.extend(facts.dirty_owners.iter().cloned());
        self.hook_owners.extend(facts.hook_owners.iter().cloned());
        self.instance_hook_def_owners.extend(facts.instance_hook_def_owners.iter().cloned());
        self.instance_method_missing_owners
            .extend(facts.instance_method_missing_owners.iter().cloned());
        self.extend_hook_owners.extend(facts.extend_hook_owners.iter().cloned());
        self.def_owners.extend(facts.def_owners.iter().cloned());
        self.instance_def_owners.extend(facts.instance_def_owners.iter().cloned());
        self.required_features.extend(facts.required_features.iter().cloned());
        self.required_segments.extend(facts.required_segments.iter().cloned());
        self.macro_names.extend(facts.macro_names.iter().cloned());
        for (owner, _) in &facts.macro_names {
            self.macro_owners.insert(owner.clone());
        }
        for (owners, names) in &facts.singleton_mixins {
            for o in owners {
                let list = self.singleton_listed.entry(o.clone()).or_default();
                for n in names {
                    if !list.contains(n) {
                        list.push(n.clone());
                    }
                }
                self.singleton_groups
                    .entry(o.clone())
                    .or_default()
                    .push(names.clone());
            }
        }
        for (owners, names) in &facts.singleton_prepends {
            for o in owners {
                self.singleton_prepend_groups
                    .entry(o.clone())
                    .or_default()
                    .push(names.clone());
            }
        }
        for (owner, mark) in &facts.envelopes {
            self.envelopes
                .entry(owner.clone())
                .or_default()
                .insert(mark.clone());
        }
        for (owner, mark) in &facts.open_names {
            let env = match mark {
                OpenNamesMark::Open => EnvelopeMark::OpenNames,
                OpenNamesMark::Instance => EnvelopeMark::OpenInstanceNames,
                OpenNamesMark::Singleton => EnvelopeMark::OpenSingletonNames,
            };
            self.envelopes.entry(owner.clone()).or_default().insert(env);
        }
        for (owner, method) in &facts.possible_singletons {
            self.possible_singletons
                .insert((owner.clone(), method.clone()));
            self.possible_singleton_files
                .entry((owner.clone(), method.clone()))
                .or_default()
                .insert(file);
        }
        self.concern_block_nonpublic
            .extend(facts.concern_block_nonpublic.iter().cloned());
        self.object_singleton_definers
            .extend(facts.object_singleton_definers.iter().cloned());
        for raw in &facts.toplevel_includes {
            if !self.toplevel_includes.contains(raw) {
                self.toplevel_includes.push(raw.clone());
            }
        }
        for (ns, bare) in &facts.shadow_writes {
            let list = self.constant_write_namespaces.entry(bare.clone()).or_default();
            if !list.contains(ns) {
                list.push(ns.clone());
            }
        }
        for (owner, hook, targets) in &facts.hook_extends {
            let list = self.hook_extends.entry(owner.clone()).or_default();
            for t in targets {
                let entry = (*hook, t.clone());
                if !list.contains(&entry) {
                    list.push(entry);
                }
            }
        }
        for (owners, names) in &facts.receiver_mixins {
            for o in owners {
                let list = self.receiver_listed.entry(o.clone()).or_default();
                for n in names {
                    if !list.contains(n) {
                        list.push(n.clone());
                    }
                }
            }
        }
        for (owner, prepend, names) in &facts.direct_mixins {
            self.groups.entry(owner.clone()).or_default().push((*prepend, names.clone()));
        }
        for (owners, roots) in &facts.bound_mixins {
            for owner in owners {
                let list = self.bound_roots.entry(owner.clone()).or_default();
                for root in roots {
                    if !list.contains(root) {
                        list.push(root.clone());
                    }
                }
            }
        }
        for m in &facts.written_mixins {
            if m.receiver_form {
                // `eval_constant_receiver_prefix`: the receiver resolves to
                // the first decl-level nesting candidate whose `entry::head`
                // probe hits the FILE's declared names
                // ([`AncestryFacts::declared_names`]), else the bare
                // spelling.
                let bare = m.owners.last().expect("receiver candidates");
                let tail = bare.split("::").count() - 1;
                let resolved = m
                    .owners
                    .iter()
                    .find(|o| facts.declared_names.contains(head_probe(o, tail)))
                    .unwrap_or(bare)
                    .clone();
                self.written
                    .entry(resolved)
                    .or_default()
                    .push((m.prepend, m.names.clone()));
            } else {
                for o in &m.owners {
                    self.written
                        .entry(o.clone())
                        .or_default()
                        .push((m.prepend, m.names.clone()));
                }
            }
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for q in declared {
            if seen.insert(q) {
                *self.decl_files.entry(q.to_string()).or_insert(0) += 1;
            }
        }
    }

    /// Upstream v0.5.1 (#3698's review) — `MixinConstantArguments.guard`
    /// (`scope_indexer.rb:6822-6824`): an owner whose bound mixin argument
    /// names a first segment the project declares nested anywhere below the
    /// top level lists the unnamed markers on its include side, declining the
    /// rewrite (Ruby's lookup may read that nested declaration instead).
    pub(crate) fn guard_bound_mixins(&mut self, nested_segments: &HashSet<String>) {
        let mut tainted: Vec<String> = self
            .bound_roots
            .iter()
            .filter(|(_, roots)| roots.iter().any(|root| nested_segments.contains(root)))
            .map(|(owner, _)| owner.clone())
            .collect();
        tainted.sort();
        for owner in tainted {
            let list = self.include_listed.entry(owner).or_default();
            for marker in [MIXIN_WILDCARD, MIXIN_UNNAMED] {
                if !list.iter().any(|n| n == marker) {
                    list.push(marker.to_string());
                }
            }
        }
    }

    fn wildcard_include(&self, owner: &str) -> bool {
        self.include_listed
            .get(owner)
            .is_some_and(|l| l.iter().any(|n| n == MIXIN_WILDCARD))
    }
}

/// One ancestor on a chain: a project class/module, or an ancestor the
/// project does not declare (its spelling and the node that wrote it, for
/// lexical resolution against RBS).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChainEntry {
    Project(String),
    External { raw: String, from: String },
}

/// The answer of one module's instance closure for a method name.
enum InstanceDefiner {
    Found(String),
    Absent,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarkKind {
    Order,
    ClassMixed,
}

/// A node whose mixin order is not a fact: its listed names (or the wildcard)
/// and whether the multi-file rule fired.
struct Mark {
    node: String,
    listed: Vec<String>,
    multi_file: bool,
    kind: MarkKind,
}

pub(crate) struct Chain {
    /// The world in which every insertion was made (Ruby's order when the
    /// statements ran with the forked module's other route LATER).
    pub(crate) entries: Vec<ChainEntry>,
    /// With exactly one include-side fork, the RETRO world: the same chain
    /// with the forked insertion skipped (the other route ran first, so Ruby
    /// skipped the `include`). A reader stands only where both agree.
    retro: Option<Vec<ChainEntry>>,
    marks: Vec<Mark>,
}

/// One entry of a class object's singleton chain: a project class/module on
/// either the singleton side (`def self.x` / `class << self`) or the instance
/// side (an extended module expanded through its instance chain), or an
/// external ancestor the project does not declare.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SingletonEntry {
    Project { name: String, side: SingletonSide },
    External { raw: String, from: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingletonSide {
    Singleton,
    Instance,
}

/// Why a singleton chain's order or set is not a fact, matching the reference
/// `ResolutionChain::Mark` kinds the singleton typing read consults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingletonMarkKind {
    /// An unpositioned `extend` edge (`:extend`).
    Extend,
    /// An unpositioned include-side edge absorbed from an expanded module's
    /// instance chain (`:include`).
    Include,
    /// The class's own `extend`s and hook-extended modules have no known order
    /// (`:hook_order`).
    HookOrderOwn,
    /// Several hook-extended modules have no known order (`:hook_order`).
    HookOrderUnordered,
    /// A module the class includes may extend it through a hook with a module
    /// no table names (`:include_hook`).
    IncludeHook,
}

#[derive(Clone, Debug)]
struct SingletonMark {
    node: String,
    kind: SingletonMarkKind,
    listed: Vec<String>,
    multi_file: bool,
}

impl SingletonMark {
    /// The reference `order_marks` set: every mark kind except the hook marks.
    fn is_order_mark(&self) -> bool {
        matches!(self.kind, SingletonMarkKind::Extend | SingletonMarkKind::Include)
    }
}

pub(crate) struct SingletonChain {
    entries: Vec<SingletonEntry>,
    marks: Vec<SingletonMark>,
    level_starts: Vec<usize>,
    level_classes: Vec<String>,
}

/// The definer a singleton chain read found: `owner` is the chain entry's
/// name (what the reference's `compute_singleton_def_with_owner` passes to its
/// checks), `key_owner` is the module whose literal-fold table holds the body
/// (a copy the extends fold placed on a class object points at its module).
struct SingletonFound {
    owner: String,
    key_owner: String,
    kind: DefKind,
    contested: bool,
}

/// A chain entry and whether the one forked `include` inserted it.
type Tagged = (ChainEntry, bool);

struct Builder<'a> {
    idx: &'a SourceIndex,
    nodes: Vec<String>,
    stack: Vec<String>,
    failed: bool,
    forks: usize,
    /// The chain's flavor: `false` is the methods walks' `:methods` (project
    /// entries are `known_user` classes); `true` is the constant ladder's
    /// `:constants` (project entries are the namespaces
    /// [`SourceIndex::resolve_constant_scope`] resolves — the reference's
    /// `known_project_namespace?`).
    constants: bool,
}

impl Builder<'_> {
    fn project_count(entries: &[Tagged]) -> usize {
        entries.iter().filter(|(e, _)| matches!(e, ChainEntry::Project(_))).count()
    }

    /// The chain of the project class/module `name`: its prepend region, the
    /// class, its includes (latest statement nearest), then its superclass's
    /// chain. A cycle, a cut, a prepend fork or a second fork sets `failed`;
    /// ONE include-side skip — the last entry of the inserted sub-chain is
    /// already on the chain (#1570) — is inserted tagged, so the retro world
    /// can drop it.
    fn lin(&mut self, name: &str) -> Vec<Tagged> {
        if self.failed || self.stack.iter().any(|s| s == name) {
            self.failed = true;
            return Vec::new();
        }
        if !self.nodes.iter().any(|n| n == name) {
            self.nodes.push(name.to_string());
        }
        let Some(entry) = self.idx.override_classes.get(name) else {
            return vec![(ChainEntry::Project(name.to_string()), false)];
        };
        self.stack.push(name.to_string());
        let mut entries = vec![(ChainEntry::Project(name.to_string()), false)];
        if let Some(sup) = &entry.superclass {
            let sub = self.sub_lin(name, sup);
            entries.extend(sub);
        }
        // Each statement's group in statement order, its arguments LAST-FIRST
        // (Ruby's `include`/`prepend` with several modules appends them in
        // reverse, so `include B, A` is `[C, B, A]`). A repeated prepend is a
        // no-op (the first statement wins); a repeated include keeps its
        // first position, as the flat `includes` list always did.
        let groups: Vec<(bool, Vec<String>)> =
            self.idx.ancestry.groups.get(name).cloned().unwrap_or_default();
        let mut prepends: Vec<String> = Vec::new();
        let mut includes: Vec<String> = Vec::new();
        for (prepend, names) in &groups {
            for raw in names.iter().rev() {
                let list = if *prepend { &mut prepends } else { &mut includes };
                if !list.contains(raw) {
                    list.push(raw.clone());
                }
            }
        }
        includes.retain(|raw| !prepends.contains(raw));
        // Every edge the harvest holds must come from a statement the census
        // saw; anything else has no known order.
        if entry
            .includes
            .iter()
            .any(|raw| !prepends.contains(raw) && !includes.contains(raw))
        {
            self.failed = true;
        }
        let mut origin = 0usize;
        for raw in &prepends {
            let sub = self.sub_lin(name, raw);
            // A direct prepend of a module is always inserted, even where the
            // superclass's chain carries it (`[W, C, B, W]`): only the module
            // already in this class's prepend region, or another entry of its
            // own chain the chain already carries, is a fork.
            let module = if self.constants {
                self.idx
                    .resolve_constant_scope(name, raw)
                    .map(ChainEntry::Project)
            } else {
                self.idx
                    .resolve_override_ancestor(name, raw)
                    .map(ChainEntry::Project)
            };
            let in_region = module
                .as_ref()
                .is_some_and(|m| entries[..origin].iter().any(|(x, _)| x == m));
            let others: Vec<Tagged> =
                sub.iter().filter(|(e, _)| Some(e) != module.as_ref()).cloned().collect();
            if in_region || Self::forks(&entries, &others) {
                self.failed = true;
            }
            origin += sub.len();
            entries.splice(0..0, sub);
        }
        for raw in &includes {
            let mut sub = self.sub_lin(name, raw);
            if Self::forks(&entries, &sub) {
                // The one fork the reference's `include_all` settles: an
                // include-side skip on the LAST entry of the sub-chain being
                // inserted, its earlier occurrence sitting AT OR AFTER the
                // class itself — `found >= origin && index == sub.size - 1`
                // (#1570). A duplicate inside the prepend region
                // (`found < origin`) is a fork the retro world cannot
                // repeat: the chain settles to master.
                let last = sub.len() - 1;
                let present: Vec<(usize, usize)> = sub
                    .iter()
                    .enumerate()
                    .filter_map(|(i, (e, _))| {
                        if matches!(e, ChainEntry::Project(_)) {
                            entries.iter().position(|(x, _)| x == e).map(|p| (i, p))
                        } else {
                            None
                        }
                    })
                    .collect();
                if self.forks == 0
                    && present.len() == 1
                    && present[0].0 == last
                    && present[0].1 >= origin
                    && !sub.iter().any(|(_, t)| *t)
                {
                    self.forks = 1;
                    sub[last].1 = true;
                } else {
                    self.failed = true;
                }
            }
            entries.splice(origin + 1..origin + 1, sub);
        }
        if Self::project_count(&entries) > CHAIN_LIMIT {
            self.failed = true;
        }
        self.stack.pop();
        entries
    }

    fn forks(entries: &[Tagged], sub: &[Tagged]) -> bool {
        sub.iter().any(|(e, _)| {
            matches!(e, ChainEntry::Project(_)) && entries.iter().any(|(x, _)| x == e)
        })
    }

    fn sub_lin(&mut self, owner: &str, raw: &str) -> Vec<Tagged> {
        let resolved = if self.constants {
            self.idx.resolve_constant_scope(owner, raw)
        } else {
            self.idx
                .resolve_override_ancestor(owner, raw)
                .filter(|p| self.idx.known_user(p))
        };
        match resolved {
            Some(p) => self.lin(&p),
            None => vec![(
                ChainEntry::External {
                    raw: raw.strip_prefix("::").unwrap_or(raw).to_string(),
                    from: owner.to_string(),
                },
                false,
            )],
        }
    }
}

impl SourceIndex {
    /// The reference's `known_user_class?` under the `:methods` flavor, as far
    /// as the port's tables show it: a project entry that records a
    /// superclass, a method, a visibility, a mixin edge (direct or not) or a
    /// `def` of either kind. Anything else (an empty or constants-only module)
    /// is an EXTERNAL entry on a chain.
    pub(crate) fn known_user(&self, name: &str) -> bool {
        self.override_classes.get(name).is_some_and(|e| {
            e.superclass.is_some()
                || !e.methods.is_empty()
                || !e.includes.is_empty()
                || !e.method_visibilities.is_empty()
                || self.ancestry.def_owners.contains(name)
                || self.ancestry.include_listed.contains_key(name)
        }) || self
            .discovered_methods
            .get(name)
            .is_some_and(|m| !m.is_empty())
            || self.ancestry.macro_owners.contains(name)
            || self.extends_project_instance_def(name)
    }

    /// The reference's extends fold (`fold_extends_into_singleton_tables`):
    /// an `extend` of a project module that has an instance `def` copies that
    /// name onto the extender's singleton `discovered_methods`, so
    /// `known_user_class?` accepts the extender. An `extend` of an empty
    /// module (no instance `def`) adds nothing and stays unknown.
    fn extends_project_instance_def(&self, name: &str) -> bool {
        let check = |raw: &str| {
            if mixin_marker(raw) {
                return false;
            }
            let Some(m) = self.resolve_override_ancestor(name, raw) else {
                return false;
            };
            self.ancestry.instance_def_owners.contains(&m)
        };
        if let Some(groups) = self.ancestry.singleton_groups.get(name) {
            if groups.iter().flatten().any(|raw| check(raw)) {
                return true;
            }
        }
        self.override_classes
            .get(name)
            .is_some_and(|e| e.extends.iter().any(|raw| check(raw)))
    }

    /// The instance-side chain of the project class `class`, or `None` where
    /// the port cannot vouch for Ruby's order (a fork, a cycle, a cut).
    pub(crate) fn instance_chain(&self, class: &str) -> Option<Chain> {
        self.instance_chain_with_core(class, None)
    }

    /// [`Self::instance_chain`] with the run's `CoreIndex`, so the synthetic
    /// `:class_mixed` mark can ask the RBS environment whether a listed name
    /// is a module (#3732). Without one, only project module marks list.
    pub(crate) fn instance_chain_with_core(
        &self,
        class: &str,
        core: Option<&CoreIndex>,
    ) -> Option<Chain> {
        if !self.override_classes.contains_key(class) {
            return None;
        }
        let mut b = Builder {
            idx: self,
            nodes: Vec::new(),
            stack: Vec::new(),
            failed: false,
            forks: 0,
            constants: false,
        };
        let tagged = b.lin(class);
        if b.failed {
            return None;
        }
        let retro = (b.forks == 1).then(|| {
            tagged.iter().filter(|(_, t)| !t).map(|(e, _)| e.clone()).collect()
        });
        let entries = tagged.into_iter().map(|(e, _)| e).collect();
        let mut marks: Vec<Mark> = b
            .nodes
            .iter()
            .filter_map(|node| self.mark_of(node))
            .collect();
        if let Some(listed) = self.class_mixed_instance_mark(core, class) {
            marks.push(Mark {
                node: String::new(),
                listed,
                multi_file: false,
                kind: MarkKind::ClassMixed,
            });
        }
        Some(Chain { entries, retro, marks })
    }

    /// `ResolutionChain::Builder#mark` — the mark a node carries on its
    /// instance side: the names `include`/`prepend` wrote (the `["*", "?"]`
    /// markers among them), plus [`SourceIndex::extend_hook_taint`]. Neither
    /// marker counts toward the `multi_file` edge count (the reference's
    /// `!multi_file` reads `includes_of` — names — against `*`).
    fn mark_of(&self, node: &str) -> Option<Mark> {
        let mut listed = self.ancestry.include_listed.get(node).cloned().unwrap_or_default();
        let mut taint = self.extend_hook_taint(node);
        let edges = self.override_classes.get(node).map_or(0, |e| e.includes.len())
            + listed
                .iter()
                .filter(|n| *n != MIXIN_WILDCARD && *n != MIXIN_UNNAMED)
                .count();
        let multi_file =
            edges >= 2 && self.ancestry.decl_files.get(node).copied().unwrap_or(0) >= 2;
        if listed.is_empty() && taint.is_empty() && !multi_file {
            return None;
        }
        listed.append(&mut taint);
        Some(Mark { node: node.to_string(), listed, multi_file, kind: MarkKind::Order })
    }

    /// Upstream v0.4.8 (#2991/#3006, `DiscoveryIndex#extend_hook_taint` +
    /// `extend_reshapes_instance?`): a module `name` extends whose hook may
    /// mix modules into the extender's instance side — its mark also lists
    /// `["*", "?"]` when such a module's own include side names a module the
    /// walk cannot name, `["*"]` when it only taints order, nothing when no
    /// extended module reshapes.
    fn extend_hook_taint(&self, name: &str) -> Vec<String> {
        let mut found = false;
        for raw in self.singleton_raws(name) {
            let Some(resolved) = self.resolve_override_ancestor(name, &raw) else {
                continue;
            };
            if !self.extend_reshapes_instance(&resolved) {
                continue;
            }
            if self
                .ancestry
                .include_listed
                .get(&resolved)
                .is_some_and(|l| l.iter().any(|n| n == MIXIN_UNNAMED))
            {
                return vec![MIXIN_WILDCARD.to_string(), MIXIN_UNNAMED.to_string()];
            }
            found = true;
        }
        if found { vec![MIXIN_WILDCARD.to_string()] } else { Vec::new() }
    }

    /// `extend_reshapes_instance?` — a `*` on the module's own include side
    /// plus a hook `extend` runs on the extended module (`extended` /
    /// `extend_object` on its singleton, `included` / `append_features` /
    /// `prepended` / `prepend_features` / `inherited` on its instances — the
    /// census's [`AncestryFacts::extend_hook_owners`]).
    fn extend_reshapes_instance(&self, resolved: &str) -> bool {
        self.ancestry.wildcard_include(resolved)
            && self.ancestry.extend_hook_owners.contains(resolved)
    }

    /// Upstream v0.4.8 (#2991/#3006, `ResolutionChain#unnamed_mixin?` +
    /// `DiscoveryIndex.unnamed_mixin_on_chain?`): whether a class on
    /// `class_name`'s instance-side chain lists a mixin no name spells — a
    /// computed or unrecorded `include` (`include(*MODS)`, `include m`,
    /// `include M, h`, a computed `send` that may be a mixin, a hook's
    /// `base.include M`) opens the class: the unnamed module may define any
    /// name, so a `def`-side reader declines. The marks are the ones the
    /// chain build reaches — a chain the port cannot settle keeps the marks
    /// it gathered, as the reference's own build does.
    pub fn unnamed_mixin_on_chain(&self, class_name: &str) -> bool {
        self.chain_marks(class_name)
            .iter()
            .any(|m| m.listed.iter().any(|n| n == MIXIN_UNNAMED))
    }

    /// The reference's `known_user_class?` under the `:methods` flavor,
    /// without the port's broader `include_listed` arm: the strict set of
    /// project entries a `ResolutionChain` expands. A class whose only
    /// project fact is an unnamed mixin (`include(*MODS)`, `extend(*MODS)`)
    /// is an EXTERNAL entry on its own; its marks are read only when a
    /// reader asks its chain directly (`unnamed_mixin_on_chain?`'s external
    /// recursion), not when it is reached as an ancestor.
    fn strict_known_user(&self, name: &str) -> bool {
        self.override_classes.get(name).is_some_and(|e| {
            e.superclass.is_some()
                || !e.methods.is_empty()
                || !e.includes.is_empty()
                || !e.method_visibilities.is_empty()
                || self.ancestry.def_owners.contains(name)
        })
    }

    /// The instance-side open-names marks (`Open` or `Instance`) on `owner`.
    fn instance_open_marked(&self, owner: &str) -> bool {
        self.ancestry
            .open_names
            .contains(&(owner.to_string(), OpenNamesMark::Open))
            || self
                .ancestry
                .open_names
                .contains(&(owner.to_string(), OpenNamesMark::Instance))
    }

    /// `Scope#ancestor_name_candidates`: the lexical candidates `raw` names
    /// from `owner`, most-qualified first, then the bare spelling; a rooted
    /// spelling stands alone.
    pub(crate) fn lexical_candidates(&self, owner: &str, raw: &str) -> Vec<String> {
        if let Some(rooted) = raw.strip_prefix("::") {
            return vec![rooted.to_string()];
        }
        let segments: Vec<&str> = owner.split("::").collect();
        let mut out: Vec<String> = (1..segments.len())
            .rev()
            .map(|i| format!("{}::{}", segments[..i].join("::"), raw))
            .collect();
        out.push(raw.to_string());
        out
    }

    /// Resolve a written ancestor `raw` from `owner` to a project class the
    /// reference's `:methods` chain expands (`project?`), respecting a
    /// rooted `::` spelling.
    fn resolve_strict(&self, owner: &str, raw: &str) -> Option<String> {
        let resolved = if let Some(rooted) = raw.strip_prefix("::") {
            self.override_classes
                .contains_key(rooted)
                .then(|| rooted.to_string())
        } else {
            self.resolve_override_ancestor(owner, raw)
        }?;
        self.strict_known_user(&resolved).then_some(resolved)
    }

    /// Upstream v0.4.8 (#2968, `DiscoveryIndex.open_names_on_chain?`):
    /// whether a class on `class_name`'s instance-side chain carries the
    /// open-names mark a computed definer or a splatted `Struct.new(*F)` /
    /// `attr_accessor(*N)` writes: no name is provably missing there, so a
    /// toplevel `def` never binds ahead of it. A pure SILENCER.
    pub fn instance_open_names_on_chain(&self, class_name: &str) -> bool {
        let mut queue: Vec<String> = vec![class_name.to_string()];
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(current) = queue.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if seen.len() > CHAIN_LIMIT * 4 {
                return true;
            }
            if self.instance_open_marked(&current) {
                return true;
            }
            let mut raws: Vec<String> = self
                .instance_mixin_edges(&current)
                .into_iter()
                .map(|(_, raw)| raw)
                .collect();
            if let Some(entry) = self.override_classes.get(&current) {
                if let Some(sup) = &entry.superclass {
                    raws.push(sup.clone());
                }
            }
            for raw in raws {
                if mixin_marker(&raw) {
                    continue;
                }
                let candidates = self.lexical_candidates(&current, &raw);
                if candidates.iter().any(|c| self.instance_open_marked(c)) {
                    return true;
                }
                if let Some(q) = self.resolve_strict(&current, &raw) {
                    queue.push(q);
                }
            }
        }
        false
    }

    /// The instance-chain UNNAMED marks of a project entry reached through a
    /// singleton chain's `extend` expansion: its own include side and the
    /// `extend_hook_taint` mark.
    fn instance_chain_unnamed_mark(&self, node: &str) -> bool {
        self.ancestry
            .include_listed
            .get(node)
            .is_some_and(|l| l.iter().any(|n| n == MIXIN_UNNAMED))
            || self
                .extend_hook_taint(node)
                .iter()
                .any(|n| n == MIXIN_UNNAMED)
    }

    /// Upstream v0.4.8 (#2994, `ExpressionTyper#singleton_self_answers?`'s
    /// `ResolutionChain.for(..., :singleton, :methods).unnamed_mixin?`):
    /// whether a class object on `class_name`'s singleton chain mixes in a
    /// module no table names — `extend(*MODS)`, `class << self;
    /// prepend(*MODS)`, a class whose instance side has `include(*MODS)` (its
    /// `included` hook may extend it), or a strict project module its
    /// `extend` draws in whose instance chain carries an unnamed mixin. A
    /// pure SILENCER.
    pub fn singleton_unnamed_mixin_on_chain(&self, class_name: &str) -> bool {
        let mut singleton: Vec<String> = vec![class_name.to_string()];
        let mut instance: Vec<String> = Vec::new();
        let mut seen_singleton: HashSet<String> = HashSet::new();
        let mut seen_instance: HashSet<String> = HashSet::new();
        loop {
            if let Some(node) = singleton.pop() {
                if !seen_singleton.insert(node.clone()) {
                    continue;
                }
                if seen_singleton.len() + seen_instance.len() > CHAIN_LIMIT * 4 {
                    return true;
                }
                if self
                    .ancestry
                    .extend_listed
                    .get(&node)
                    .is_some_and(|l| l.iter().any(|n| n == MIXIN_UNNAMED))
                    || self.unnamed_instance_mixin(&node)
                    || self
                        .singleton_hook_targets(&node)
                        .iter()
                        .any(|(_, raw)| mixin_marker(raw))
                {
                    return true;
                }
                if let Some(entry) = self.override_classes.get(&node) {
                    if let Some(sup) = &entry.superclass {
                        if let Some(q) = self.resolve_strict(&node, sup) {
                            singleton.push(q);
                        }
                    }
                }
                for raw in self.singleton_raws(&node) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(q) = self.resolve_strict(&node, &raw) {
                        instance.push(q);
                    }
                }
                for (mixin, raw) in self.singleton_hook_targets(&node) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(q) = self.resolve_strict(&mixin, &raw) {
                        instance.push(q);
                    }
                }
            } else if let Some(node) = instance.pop() {
                if !seen_instance.insert(node.clone()) {
                    continue;
                }
                if seen_singleton.len() + seen_instance.len() > CHAIN_LIMIT * 4 {
                    return true;
                }
                if self.instance_chain_unnamed_mark(&node) {
                    return true;
                }
                let mut raws: Vec<String> = self
                    .instance_mixin_edges(&node)
                    .into_iter()
                    .map(|(_, raw)| raw)
                    .collect();
                if let Some(entry) = self.override_classes.get(&node) {
                    if let Some(sup) = &entry.superclass {
                        raws.push(sup.clone());
                    }
                }
                for raw in raws {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(q) = self.resolve_strict(&node, &raw) {
                        instance.push(q);
                    }
                }
            } else {
                break;
            }
        }
        false
    }

    /// `ResolutionChain::Builder#marks` over `class`'s chain — collected even
    /// for a chain the build cannot settle (`unnamed_mixin?` reads them).
    fn chain_marks(&self, class: &str) -> Vec<Mark> {
        if !self.override_classes.contains_key(class) {
            // A class with no project declaration still carries the marks its
            // receiver-form edges wrote (`X.include(*M)` on a sig-only class).
            return self.mark_of(class).into_iter().collect();
        }
        let mut b = Builder {
            idx: self,
            nodes: Vec::new(),
            stack: Vec::new(),
            failed: false,
            forks: 0,
            constants: false,
        };
        let _ = b.lin(class);
        b.nodes.iter().filter_map(|n| self.mark_of(n)).collect()
    }

    /// rigor-rs#905 — the instance-side chain under the `:constants` flavor
    /// ([`Builder::constants`]), paired with whether the chain carries an
    /// ORDER mark, or `None` where the port cannot vouch for Ruby's order.
    /// Unlike [`Self::instance_chain`] the ROOT need not be a `known_user`
    /// class: `constant_for_name`'s step 2 builds it for the innermost
    /// lexical scope of a constant read, which the project may hold only as
    /// a `module` whose own edges all resolve elsewhere (or not at all —
    /// [`Builder::lin`] on an undiscovered name contributes the name alone,
    /// which [`Self::constant_scope_names`] drops as `class` itself).
    fn constant_chain(&self, class: &str) -> Option<(Chain, bool)> {
        let mut b = Builder {
            idx: self,
            nodes: Vec::new(),
            stack: Vec::new(),
            failed: false,
            forks: 0,
            constants: true,
        };
        let tagged = b.lin(class);
        if b.failed {
            return None;
        }
        let retro = (b.forks == 1).then(|| {
            tagged.iter().filter(|(_, t)| !t).map(|(e, _)| e.clone()).collect()
        });
        let entries = tagged.into_iter().map(|(e, _)| e).collect();
        // `order_marks` — the marks a constants reader settles on. Only the
        // include-kind marks count: the `extend_hook` taint [`Self::mark_of`]
        // also folds in is a HOOK_MARK_KIND the reference's `order_marks`
        // rejects, and reading it as unsettled would settle a chain the
        // reference stands to master's different order.
        let order_marked = b.nodes.iter().any(|n| self.constant_order_mark(n));
        Some((Chain { entries, retro, marks: Vec::new() }, order_marked))
    }

    /// `ResolutionChain`'s `:include`-kind order mark on `node`
    /// (`mark_unsettled`): an unpositioned include-side mixin edge (a
    /// conditional-, method-, block- or hook-written `include`, or one no
    /// table records, `"*"`/`"?"` among the listed), or a mixin edge set of
    /// two or more on a class declared in several files, whose order across
    /// the files is load order. The `extend_hook` mark kind is deliberately
    /// NOT here — `order_marks` excludes it, so a hook-tainted node still
    /// settles its constants chain.
    fn constant_order_mark(&self, node: &str) -> bool {
        self.ancestry
            .include_listed
            .get(node)
            .is_some_and(|l| !l.is_empty())
            || (self
                .override_classes
                .get(node)
                .map_or(0, |e| e.includes.len())
                >= 2
                && self.ancestry.decl_files.get(node).copied().unwrap_or(0) >= 2)
    }

    /// `constant_scopes_of`: the chain's project entries in Ruby's order,
    /// each once, without `class` itself (the step-1 rungs cover it). An
    /// external entry — a mixin the project does not declare — yields no
    /// name here: the reference's `external_constant_owner` RBS arm
    /// (`include AcLibraryRb` putting `AcLibraryRb::Segtree` on the walk,
    /// upstream #1698) is a residual, and its `project_written_candidate?`
    /// stop lands for free since a written-only spelling resolves to no
    /// project entry and contributes nothing either way.
    fn constant_scope_names(entries: &[ChainEntry], class: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for entry in entries {
            let ChainEntry::Project(name) = entry else {
                continue;
            };
            if name != class && !out.contains(name) {
                out.push(name.clone());
            }
        }
        out
    }

    /// rigor-rs#905 — the worlds `constant_for_name`'s ancestor rung
    /// consults, `agreed_ancestor_hit`'s shape: the CHAIN's scope order
    /// where the port can vouch for it (no order mark — an unpositioned
    /// mixin edge, a multi-file edge set — and no failed fork/cycle/cut),
    /// plus the retro world's scopes when the chain's one include-side
    /// skip needs settling; [`ConstantScopeWorlds::Master`] —
    /// `MasterOrder.breadth_first`'s order — everywhere else, exactly as
    /// `chain.settle` answers `:master` there.
    pub(crate) fn constant_scope_worlds(&self, class: &str) -> ConstantScopeWorlds {
        match self.constant_chain(class) {
            Some((chain, order_marked)) if !order_marked => {
                ConstantScopeWorlds::Settled {
                    scopes: Self::constant_scope_names(&chain.entries, class),
                    retro: chain
                        .retro
                        .map(|entries| Self::constant_scope_names(&entries, class)),
                }
            }
            _ => ConstantScopeWorlds::Master(self.master_constant_scopes(class)),
        }
    }

    /// `MasterOrder.breadth_first` under `:constants`: every resolved
    /// project ancestor of `class`, nearer first — each class's mixin
    /// spellings (WRITTEN order) and superclass queued ahead of the
    /// expanded node's own edges. The order `agreed_ancestor_hit` falls
    /// back to when the chain cannot settle — and the pre-rigor-rs#905
    /// walk's one order.
    pub(crate) fn master_constant_scopes(&self, class: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = [class.to_string()].into_iter().collect();
        let mut queue: std::collections::VecDeque<String> =
            self.constant_direct_edges(class).into_iter().collect();
        while let Some(current) = queue.pop_front() {
            if !seen.insert(current.clone()) {
                continue;
            }
            out.push(current.clone());
            if out.len() > CHAIN_LIMIT {
                break;
            }
            queue.extend(self.constant_direct_edges(&current));
        }
        out
    }

    /// `MasterOrder.direct_edges` under `:constants`: the class's
    /// `discovered_includes` — the mixin spellings in ancestor
    /// (nearest-first) order, prepends ahead of includes — then its
    /// superclass, each resolved to the project namespace it names.
    fn constant_direct_edges(&self, class: &str) -> Vec<String> {
        let mut raws = self.constant_mixin_edges(class);
        let entry = self.override_classes.get(class);
        // `discovered_includes` also carries edges [`Self::constant_mixin_edges`]
        // cannot order — ones the statement census did not see (an `include`
        // attributed from outside the body). They ride last, in written
        // order: the master walk is what a class with such an edge settles
        // to anyway, and a name Ruby may place nearer still answers, just
        // later — the declining side.
        if let Some(entry) = entry {
            for raw in &entry.includes {
                if !raws.contains(raw) {
                    raws.push(raw.clone());
                }
            }
            if let Some(sup) = &entry.superclass {
                raws.push(sup.clone());
            }
        }
        raws.into_iter()
            .filter_map(|raw| self.resolve_constant_scope(class, &raw))
            .collect()
    }

    /// `DiscoveryIndex#discovered_includes`'s order for `class` (upstream
    /// #1173): `freeze_mixin_lists` answers `prepends ++ includes`, uniq'd
    /// (first occurrence wins), and each bucket keeps every edge
    /// `write_mixin_targets` recorded — a DIRECT statement, a conditional
    /// or `def`- or block-written `include`, and the receiver form
    /// `C.include(M)` alike — in search order: each edge's argument group
    /// unshifts as one unit (`include A, B` searches `A` first), a repeated
    /// include target keeps its first position, and a re-`prepend` is kept
    /// (the `uniq` takes its earlier position). This is ANCESTOR
    /// (nearest-first) order, not written order: `include N; include M`
    /// lists `[M, N]`.
    ///
    /// A name appearing in both kinds (`include M; prepend M`) is a body
    /// the tables cannot represent and is tainted — the chain carrying it
    /// is marked and settles to master, so the list below never orders
    /// such a node.
    fn constant_mixin_edges(&self, class: &str) -> Vec<String> {
        let mut prepends: Vec<String> = Vec::new();
        let mut includes: Vec<String> = Vec::new();
        for (prepend, names) in self.ancestry.written.get(class).into_iter().flatten() {
            if *prepend {
                // `write_mixin_targets`: a prepend statement's group
                // unshifts whole, repeats kept.
                prepends.splice(0..0, names.iter().cloned());
            } else {
                // A repeated include target keeps its first position —
                // only names the bucket does not already carry unshift.
                let fresh: Vec<String> = names
                    .iter()
                    .filter(|n| !includes.contains(*n))
                    .cloned()
                    .collect();
                includes.splice(0..0, fresh);
            }
        }
        let mut out: Vec<String> = Vec::new();
        for name in prepends.into_iter().chain(includes) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    /// `project?` for the `:constants` flavor: `discovered_classes` covers
    /// the declared, synthesized and meta-new names; a written mixin edge
    /// self-declares its owner (`discovered_includes.key?` —
    /// `mixin_names_for` projects `prepends ++ includes`, so a
    /// prepend-only owner keys the table too), and a recorded superclass
    /// makes its holder a namespace (`discovered_superclasses.key?`).
    pub(crate) fn known_project_namespace(&self, name: &str) -> bool {
        self.knows_discovered_class(name)
            || self.ancestry.written.contains_key(name)
            || self.discovered_superclass(name).is_some()
    }

    /// rigor-rs#905 — the `:constants` flavor's `Resolver#resolve_one`: the
    /// first lexical candidate of `raw` written from `owner` that the
    /// project knows as a namespace — `known_project_namespace?`. A
    /// `::`-rooted spelling is anchored at the top level, as
    /// `ancestor_name_candidates` anchors it.
    ///
    /// Candidates the project only WRITES are skipped — the reference's
    /// resolver asks `project?` alone and is blind to constant writes — so
    /// a `class Base` + `Base = 1` pair resolves `Base` to the DECLARED
    /// class and `class Sub < Base; K` reads `Base::K` (the declared name
    /// wins over the write, rigor-rs#905's `Base = 1` edge). A spelling
    /// with no declared candidate resolves to no project entry: whether a
    /// written constant binds it or nobody does, `constant_scopes_of`
    /// contributes no name for it under the port.
    fn resolve_constant_scope(&self, owner: &str, raw: &str) -> Option<String> {
        if let Some(rooted) = raw.strip_prefix("::") {
            return self
                .known_project_namespace(rooted)
                .then(|| rooted.to_string());
        }
        let segments: Vec<&str> = owner.split("::").collect();
        for i in (0..segments.len()).rev() {
            let candidate = if i == 0 {
                raw.to_string()
            } else {
                format!("{}::{}", segments[..i].join("::"), raw)
            };
            if self.known_project_namespace(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// `Relevance.discharged?` — a mark does not move the first definer of
    /// `method` when the closure of every module it names cannot answer it.
    fn discharged(&self, core: &CoreIndex, mark: &Mark, method: &str) -> bool {
        if mark.listed.iter().any(|n| n == MIXIN_WILDCARD) {
            return false;
        }
        if !mark.listed.iter().all(|raw| self.closure_clean(core, &mark.node, raw, method)) {
            return false;
        }
        if mark.multi_file {
            let mut edges: Vec<String> = self
                .override_classes
                .get(&mark.node)
                .map(|e| e.includes.clone())
                .unwrap_or_default();
            edges.extend(mark.listed.iter().cloned());
            let dirty = edges
                .iter()
                .filter(|raw| !self.closure_clean(core, &mark.node, raw, method))
                .count();
            if dirty > 1 {
                return false;
            }
        }
        true
    }

    fn mark_discharged(
        &self,
        core: &CoreIndex,
        mark: &Mark,
        method: &str,
        definer: Option<&str>,
    ) -> bool {
        if mark.kind == MarkKind::ClassMixed {
            self.class_mixed_discharged(core, &mark.listed, method)
                || self.class_mixed_same_definer(core, &mark.listed, method, definer)
        } else {
            self.discharged(core, mark, method)
        }
    }

    fn closure_clean(&self, core: &CoreIndex, node: &str, raw: &str, method: &str) -> bool {
        match self.resolve_override_ancestor(node, raw) {
            Some(p) if self.known_user(&p) => {
                let Some(chain) = self.instance_chain(&p) else {
                    return false;
                };
                chain.entries.iter().all(|e| match e {
                    ChainEntry::External { raw, from } => external_lacks(core, from, raw, method),
                    ChainEntry::Project(q) => {
                        !self.ancestry.wildcard_include(q)
                            && !self.ancestry.dirty.contains(q)
                            && !self.records_name(q, method)
                    }
                })
            }
            _ => external_lacks(core, node, raw, method),
        }
    }

    /// The `Object` entry's half of the reference's
    /// `ObjectMixins.source_defines?` (`object_mixins.rb:172`):
    /// `discovered_method?(…, :instance) || user_def_for` — the INSTANCE side
    /// only. [`Self::records_name`] also counts `Object`'s singleton defs,
    /// so a `def Object.x` / `Object.instance_eval { def x }` silenced the
    /// bare `x` the reference fires on once any `class Object` (or, under
    /// K4's rooted reset, a nested `class ::Object`) made `Object` a known
    /// user class (rigor-rs#1184). `possible` / contested slots stay counted:
    /// uncertainty keeps the safe (silent) side.
    fn object_source_defines(&self, method: &str) -> bool {
        let q = "Object";
        let key = (q.to_string(), method.to_string());
        self.override_classes.get(q).is_some_and(|e| {
            e.methods.contains(method) || e.method_visibilities.contains_key(method)
        }) || self.ancestry.possible.contains(&key)
            || self.contested_slot(q, method)
            || self.owner_defines(q, method, DefKind::Instance)
            || self.discovered_methods.get(q).is_some_and(|m| m.contains(method))
    }

    /// Whether the project entry `q` records `method` in any table.
    fn records_name(&self, q: &str, method: &str) -> bool {
        let key = (q.to_string(), method.to_string());
        self.override_classes.get(q).is_some_and(|e| {
            e.methods.contains(method) || e.method_visibilities.contains_key(method)
        }) || self.ancestry.possible.contains(&key)
            || self.contested_slot(q, method)
            || self.owner_defines(q, method, DefKind::Instance)
            || self.owner_defines(q, method, DefKind::Singleton)
            || self.discovered_methods.get(q).is_some_and(|m| m.contains(method))
    }

    /// Whether `owner`'s `method` rests on a fact the port cannot vouch for:
    /// a `possible` def, a contested parameter envelope, a contested
    /// visibility slot, or — when the reader consults visibility — a def-node
    /// slot a non-`def` definer superseded (`supersede_def_nodes`) or a name
    /// a `define_method` / `alias` left replaced without a later certain
    /// visibility write (`replaced_visibility_mark`, upstream #2013).
    ///
    /// The envelope arm is unconditional, matching `DefinerResolution.possible?`:
    /// a possible `class_eval` `define_method` contests the envelope, and a
    /// later certain `def` does not clear it (rigor-rs#976).
    fn uncertain_definer(&self, owner: &str, method: &str, reads_visibility: bool) -> bool {
        let key = (owner.to_string(), method.to_string());
        if self.ancestry.possible.contains(&key)
            || self.ancestry.contested_envelopes.contains(&key)
            || self.contested_slot(owner, method)
        {
            return true;
        }
        let seg = owner.rsplit("::").next().unwrap_or(owner);
        if self.def_node_superseded(owner, method) {
            return true;
        }
        reads_visibility && self.visibility_replaced(seg, method)
    }

    /// Whether `owner`'s `method` slot is contested, by name or by the
    /// wildcard a `private(*names)` call writes (v0.4.4 `contest_class`).
    fn contested_slot(&self, owner: &str, method: &str) -> bool {
        let contested = |name: &str| {
            self.ancestry.contested.contains(&(owner.to_string(), name.to_string()))
        };
        contested(method) || contested(MIXIN_WILDCARD)
    }

    /// Upstream v0.4.1 (#1594, ADR-119 C2-b1): whether a call of `method` on
    /// an instance of the project class `name` (the collapsed name the
    /// typer's registry holds) may be typed from that class's OWN `def`:
    /// every qualified class the name can denote that defines `method` must
    /// read itself as the `Known` definer on its Ruby-order chain. A class the
    /// override index does not hold says nothing (the caller's own gates
    /// stand).
    pub fn own_def_typing_settled(&self, core: &CoreIndex, name: &str, method: &str) -> bool {
        let suffix = format!("::{name}");
        self.override_classes
            .keys()
            .filter(|k| *k == name || k.ends_with(&suffix))
            .filter(|k| self.owner_defines(k, method, DefKind::Instance))
            .all(|k| {
                self.settled_definer(core, k, method, false, false, |n| {
                    self.owner_defines(n, method, DefKind::Instance)
                })
                .is_some_and(|d| d == *k)
            })
    }

    /// The `Known` owner `DefinerResolution` reads for `method` on the
    /// instance side of the project class `class`, or `None` (`UNKNOWN` /
    /// `ABSENT`, or a case the port cannot prove). `skip_self` reads from the
    /// entry after the class (the override lints' `from:`); otherwise from
    /// the chain's head (the typing read). `defines` is the reader's own
    /// definer predicate.
    /// `reads_visibility` (rigor-rs#492): the reader's answer comes from the
    /// reference's def-node / visibility slot, so the supersede and
    /// replaced-mark declines join the `possible?` ones.
    pub(crate) fn settled_definer(
        &self,
        core: &CoreIndex,
        class: &str,
        method: &str,
        skip_self: bool,
        reads_visibility: bool,
        defines: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let chain = self.instance_chain_with_core(class, Some(core))?;
        // `settle_marked`: a marked chain stands only with no fork and every
        // mark discharged for the name (#3732). The port's `retro` is the one
        // include-side fork it can build; a chain with marks never narrows.
        if !chain.marks.is_empty() && chain.retro.is_some() {
            return None;
        }
        let answer = first_definer(
            self,
            core,
            &chain.entries,
            class,
            method,
            skip_self,
            reads_visibility,
            &defines,
        )?;
        if !chain
            .marks
            .iter()
            .all(|m| self.mark_discharged(core, m, method, Some(&answer)))
        {
            return None;
        }
        match &chain.retro {
            None => Some(answer),
            Some(retro) => {
                let other = first_definer(
                    self,
                    core,
                    retro,
                    class,
                    method,
                    skip_self,
                    reads_visibility,
                    &defines,
                )?;
                (other == answer).then_some(answer)
            }
        }
    }
}

/// The first definer of `method` on one world of a chain, read from the
/// class's own entry (`skip_self`: the entry after it), or `None` where a
/// definer Ruby may not reach could answer first.
#[allow(clippy::too_many_arguments)] // the env context is one logical read
fn first_definer(
    idx: &SourceIndex,
    core: &CoreIndex,
    entries: &[ChainEntry],
    class: &str,
    method: &str,
    skip_self: bool,
    reads_visibility: bool,
    defines: &impl Fn(&str) -> bool,
) -> Option<String> {
    let start = if skip_self {
        entries
            .iter()
            .position(|e| matches!(e, ChainEntry::Project(n) if n == class))?
            + 1
    } else {
        0
    };
    for e in &entries[start..] {
        match e {
            ChainEntry::External { raw, from } => {
                if !external_lacks(core, from, raw, method) {
                    return None;
                }
            }
            ChainEntry::Project(n) => {
                if idx.uncertain_definer(n, method, reads_visibility) {
                    return None;
                }
                if defines(n) {
                    return Some(n.clone());
                }
            }
        }
    }
    None
}

/// Upstream v0.4.2 (#1706) — the RBS half of an external mixin entry's
/// answer for `raw` written from `from`. The spelling resolves against
/// `from`'s lexical nesting, most qualified first; the first candidate the
/// bundled RBS declares answers by its method table (a bare call also
/// reaches a module's singleton function, `include Math; sqrt(2)`). `None`
/// means no candidate's surface is enumerable there. The caller decides
/// whether `None` is opaque: a project-declared body-less module is not
/// (`ObjectMixins.declared?`, rigor-rs#665).
fn external_rbs_answer(core: &CoreIndex, from: &str, raw: &str, method: &str, explicit: bool) -> Option<bool> {
    let raw = raw.strip_prefix("::").unwrap_or(raw);
    let segments: Vec<&str> = from.split("::").collect();
    for i in (0..segments.len()).rev() {
        let cand = if i == 0 {
            raw.to_string()
        } else {
            format!("{}::{}", segments[..i].join("::"), raw)
        };
        let known = if core.knows_qualified_class(&cand) {
            Some(core.qualified_class_has_method(&cand, method))
        } else if !cand.contains("::") && core.knows_toplevel_class(&cand) {
            Some(core.class_has_method(&cand, method))
        } else {
            None
        };
        if let Some(has) = known {
            // `class_has_singleton_method` also answers `Class`/`Module`
            // methods the reference's own-declaration test excludes: a
            // superset, so it only declines more.
            return Some(has || (!explicit && core.class_has_singleton_method(&cand, method)));
        }
    }
    None
}

/// `external_may_define` — an entry no candidate declares is OPAQUE, which
/// answers a bare call and not a call with a receiver (the reference's
/// `EXPLICIT_RECEIVER_SKIP`).
fn external_may_define(core: &CoreIndex, from: &str, raw: &str, method: &str, explicit: bool) -> bool {
    external_rbs_answer(core, from, raw, method, explicit).unwrap_or(!explicit)
}

impl SourceIndex {
    /// Upstream v0.4.2 (#1701, `Environment::RequiredFeatures`): whether some
    /// analysed file requires the gated vendored `feature` (`"prime"`), which
    /// the reference answers by loading that gem's signatures.
    pub fn requires_vendored_feature(&self, feature: &str) -> bool {
        self.ancestry.required_features.contains(feature)
    }

    /// A gated vendored feature the project CONFIG names — `libraries:
    /// [prime]` activates exactly like a source `require "prime"`
    /// (`RequiredFeatures.tokens(features, configured_libraries)`,
    /// rigor-rs#463).
    pub fn add_required_feature(&mut self, feature: &str) {
        self.ancestry.required_features.insert(feature.to_string());
    }

    /// Upstream v0.4.6 (#2264 / issue #2174, `RbsLoader#ruby_library_reopen?`)
    /// — whether `class_name`'s every RBS declaration is the project's own,
    /// its first `::` segment is the root of a library Ruby ships, and some
    /// analysed file requires a feature that loads that root. Such a project
    /// declaration reopens a library class and lists only the methods the
    /// project added, so the reference treats the class's surface as open.
    /// It does NOT ask whether the library's own signatures loaded: a
    /// project-only `Digest::MakerZzz` declines beside `require "digest"`
    /// while `Digest::SHA256` (bundled RBS) keeps firing.
    ///
    /// "Every declaration is the project's own" is read as "introduced by
    /// project `sig/` ingestion" (`is_qualified_project_sig_class`), which also
    /// counts an rbs-collection-only class: a superset, so it only declines
    /// more.
    pub fn ruby_library_reopen(&self, core: &CoreIndex, class_name: &str) -> bool {
        let name = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.ancestry.required_segments.is_empty() || !core.is_qualified_project_sig_class(name) {
            return false;
        }
        let root = name.split("::").next().unwrap_or(name);
        super::ruby_library_roots::segments_of(root)
            .is_some_and(|segs| segs.iter().any(|s| self.ancestry.required_segments.contains(*s)))
    }

    /// Upstream v0.4.2 (#1706 / issue #1697; `Inference::ObjectMixins.may_define?`)
    /// — whether a module the project mixes into `Object` may define `method`:
    /// a top-level `include M` in any analysed file (`main.include`, i.e.
    /// `Object.include`), or an `include M` in a project `class Object`, or
    /// `Object`'s own project definitions. `explicit` is the receiver form
    /// (`call.undefined-method`): it counts only a declared definition, while a
    /// bare top-level call (`call.unresolved-toplevel`) is also answered by an
    /// unresolvable module, whose surface cannot be enumerated.
    ///
    /// A pure SILENCER, conservative on every uncertainty: a project module the
    /// port cannot chain, a hook-dirty entry, and a private or singleton-only
    /// RBS declaration all answer `true` where the reference may not, which
    /// only declines more.
    ///
    /// The mixin closure itself is method-independent, so it is collected ONCE
    /// per index ([`Self::collect_object_mixins`], memoised in
    /// `object_mixins`) and each call only asks the per-method questions of the
    /// collected sets — the same union the per-edge walks of
    /// `mixin_edge_may_define` produced (rigor-rs#464).
    pub fn object_mixin_may_define(&self, core: &CoreIndex, method: &str, explicit: bool) -> bool {
        let m = self.object_mixins.get_or_init(|| self.collect_object_mixins());
        if m.cut
            || (!explicit && m.tainted)
            || (m.object_records && self.object_source_defines(method))
        {
            return true;
        }
        m.modules
            .iter()
            .any(|q| self.records_name(q, method) || self.macro_named(q, method))
            || m.opaque.iter().any(|(from, raw, declared)| {
                declared.as_deref().is_some_and(|q| self.macro_named(q, method))
                    || external_rbs_answer(core, from, raw, method, explicit)
                        .unwrap_or(!explicit && declared.is_none())
            })
    }

    /// The one-time half of [`Self::object_mixin_may_define`]: `Object`'s
    /// mixin side walked as the reference's two instance chains — the
    /// `answer_on_chain` calls `Inference::ObjectMixins` makes on its
    /// `EDGE_OWNERS`, one `ResolutionChain` rooted at the
    /// `<toplevel-include>` pseudo-owner (every file's top-level `include`s
    /// file under it) and one at `Object` (`include M` in `class Object`
    /// plus its listed edges). Each owner's edges therefore share ONE
    /// [`CHAIN_LIMIT`] budget, and the chain's root entry counts toward it —
    /// the reference counts every project entry, its root included
    /// (rigor-rs#637).
    fn collect_object_mixins(&self) -> ObjectMixins {
        let mut m = ObjectMixins::default();
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        let mut raws: Vec<String> = Vec::new();
        for r in &self.ancestry.toplevel_includes {
            if !raws.contains(r) {
                raws.push(r.clone());
            }
        }
        if !raws.is_empty() {
            groups.push((String::new(), std::mem::take(&mut raws)));
        }
        if let Some(obj) = self.override_classes.get("Object") {
            for r in &obj.includes {
                if !raws.contains(r) {
                    raws.push(r.clone());
                }
            }
            m.object_records = self.known_user("Object");
        }
        if let Some(listed) = self.ancestry.include_listed.get("Object") {
            for r in listed.iter().filter(|r| !mixin_marker(r)) {
                if !raws.contains(r) {
                    raws.push(r.clone());
                }
            }
        }
        // `discovered_includes`: the receiver form (`Object.include(M)`)
        // records the same edge as an in-body `include M`, only unpositioned
        // (rigor-rs#665). The unpositioned table's `*` is an ORDER mark, not
        // another module, so the edge list comes from `written_mixins`.
        if let Some(written) = self.ancestry.written.get("Object") {
            for (_, names) in written {
                for r in names {
                    if !raws.contains(r) {
                        raws.push(r.clone());
                    }
                }
            }
        }
        if !raws.is_empty() {
            groups.push(("Object".to_string(), raws));
        }
        for (owner, raws) in groups {
            if m.cut {
                break;
            }
            self.collect_owner_edges(&owner, raws, &mut m);
        }
        m
    }

    /// One owner chain's closure walk for [`Self::collect_object_mixins`].
    /// `seen` starts holding `owner` — the chain's root entry counts against
    /// [`CHAIN_LIMIT`] exactly as `ResolutionChain`'s `cut_position` counts it
    /// (`""` stands in for the `<toplevel-include>` pseudo-entry, which names
    /// no module the walk can reach). Every method-dependent question is
    /// deferred: a hook-dirty module sets `tainted`, a known-user module
    /// joins `modules`, and an edge resolving to nothing or to a
    /// non-`known_user` project module joins `opaque`
    /// (which keeps the `(from, raw)` pair — the per-method
    /// `external_may_define` needs the writer's lexical scope).
    fn collect_owner_edges(&self, owner: &str, raws: Vec<String>, m: &mut ObjectMixins) {
        // The question is a union over the modules' ancestry, not "which
        // definer does Ruby call", so the closure is walked directly: an order
        // the port cannot vouch for (a fork, a multi-file mark) does not matter
        // here, and declining on it silenced every receiver in a project whose
        // included module merely had one (concurrent-ruby's `Concurrent`).
        let mut queue: Vec<(String, String)> =
            raws.into_iter().map(|r| (owner.to_string(), r)).collect();
        let mut seen: HashSet<String> = [owner.to_string()].into_iter().collect();
        while let Some((from, raw)) = queue.pop() {
            if mixin_marker(&raw) {
                // `*` / `?` are unpositioned-table marks, not modules Ruby
                // mixes in. `ObjectMixins` reads the recorded entries, so an
                // unrecorded `include m` / `include(*MODS)` does not answer
                // this union (oracle-probed on rigor-rs#665).
                continue;
            }
            match self.resolve_override_ancestor(&from, &raw) {
                Some(q) if self.known_user(&q) => {
                    if !seen.insert(q.clone()) {
                        continue;
                    }
                    // `ResolutionChain::LIMIT`: a cut chain is uncertainty —
                    // the answer is `true` for every method, so collecting
                    // can stop.
                    if seen.len() > CHAIN_LIMIT {
                        m.cut = true;
                        return;
                    }
                    // A wildcard edge (an include the walk cannot name) or a
                    // hook may hide a definer; only a bare call counts that,
                    // as the reference's chain lists neither as an entry and
                    // a receiver call skips every unknown module (an
                    // `include('x')` matcher in a spec's `module Concurrent`
                    // body would otherwise silence the whole project).
                    if self.ancestry.dirty.contains(&q) {
                        m.tainted = true;
                    }
                    if m.module_set.insert(q.clone()) {
                        m.modules.push(q.clone());
                    }
                    for e in self.object_mixin_edges(&q) {
                        queue.push((q.clone(), e));
                    }
                }
                // A declared module's class-body macro may name it (#2094) —
                // the `Some` half — and any raw spelling may be an ancestor
                // RBS knows (`external_may_define`). Both are per-method
                // questions; the edge itself is method-independent.
                other => {
                    if m.opaque_set.insert((from.clone(), raw.clone())) {
                        m.opaque.push((from, raw, other));
                    }
                }
            }
        }
    }

    /// The mixin edges `mixin_edge_may_define` enqueued for `q`: its direct
    /// `include`s, its listed (unpositioned) edges and its statement groups.
    fn object_mixin_edges(&self, q: &str) -> Vec<String> {
        let mut edges: Vec<String> = self
            .override_classes
            .get(q)
            .map(|e| e.includes.clone())
            .unwrap_or_default();
        if let Some(listed) = self.ancestry.include_listed.get(q) {
            edges.extend(listed.iter().filter(|r| !mixin_marker(r)).cloned());
        }
        for (_, names) in self.ancestry.groups.get(q).into_iter().flatten() {
            edges.extend(names.iter().cloned());
        }
        if let Some(written) = self.ancestry.written.get(q) {
            for (_, names) in written {
                edges.extend(names.iter().cloned());
            }
        }
        edges
    }
}

fn external_lacks(core: &CoreIndex, from: &str, raw: &str, method: &str) -> bool {
    let segments: Vec<&str> = from.split("::").collect();
    for i in (0..segments.len()).rev() {
        let cand = if i == 0 {
            raw.to_string()
        } else {
            format!("{}::{}", segments[..i].join("::"), raw)
        };
        if core.knows_qualified_class(&cand) {
            return !core.qualified_class_has_method(&cand, method);
        }
        if !cand.contains("::") && core.knows_toplevel_class(&cand) {
            return !core.class_has_method(&cand, method);
        }
    }
    false
}

/// rigor-rs#905 — the ancestor-scope worlds [`SourceIndex::constant_scope_worlds`]
/// hands `constant_for_name`'s step 2: the chain's order where the port
/// can vouch for it, its retro world when the chain's one settle-able
/// fork needs the comparison, or the master (breadth-first) order.
pub(crate) enum ConstantScopeWorlds {
    /// `agreed_ancestor_hit`'s chain world plus its retro world when the
    /// build tagged one include-side skip (`Some` ⇒ the caller must
    /// compare the first answering OWNER across the two before the
    /// chain's answer may stand).
    Settled { scopes: Vec<String>, retro: Option<Vec<String>> },
    /// `MasterOrder.breadth_first` — the fallback `chain.settle` answers
    /// for an order mark, a multi-fork or a chain the build cannot place.
    Master(Vec<String>),
}

/// `RbsReceiverSurface::MISSING_HOOK`.
const MISSING_HOOK: &str = "method_missing";
/// `RbsReceiverSurface::OBJECT_ROOTS` — the roots where only a module that
/// defines the name answers (#1697's reading), never an open-surface one.
const OBJECT_ROOTS: &[&str] = &["Object", "Kernel", "BasicObject"];
/// The instance roots every class object is an instance of (the reference's
/// `singleton_ancestors_for` tail).
const CLASS_OBJECT_INSTANCE_ROOTS: &[&str] = &["Class", "Module", "Object", "Kernel", "BasicObject"];
/// `SingletonHookDecline::CONCERN`.
const CONCERN: &str = "ActiveSupport::Concern";
/// `Relevance::HOOKS` — every singleton hook Ruby calls while a module enters
/// another's ancestry, the names `SingletonHookDecline.records_hook?` tests.
const RELEVANCE_HOOKS: &[&str] = &[
    "included",
    "extended",
    "prepended",
    "inherited",
    "append_features",
    "extend_object",
    "prepend_features",
];
/// The reference's `OPENING_HOOKS` — the hooks whose presence on a class
/// leaves its singleton surface open for `open_project_singleton?`.
const OPENING_HOOKS: &[&str] = &[
    "inherited",
    "included",
    "extended",
    "prepended",
    "method_missing",
    "respond_to_missing?",
];
/// The reference's `CLOSED_ROOTS` — the two superclass names the
/// open-surface chain treats as closed.
const CLOSED_ROOTS: &[&str] = &["Object", "BasicObject"];

/// The RBS ancestors of `class_name`, the class itself first; an incomplete
/// chain reads as the class alone, as the reference's empty answer does.
fn rbs_ancestors(core: &CoreIndex, class_name: &str) -> Vec<String> {
    let mut names: Vec<String> = core
        .ancestor_names(class_name)
        .map(|v| v.into_iter().map(str::to_string).collect())
        .unwrap_or_default();
    if !names.iter().any(|n| n == class_name) {
        names.insert(0, class_name.to_string());
    }
    // rigor-rs#288: `ancestor_names` is a SHORT-key walk and answers `None`
    // for a namespaced class (`Digest::SHA256`), which left only the class
    // itself here — so `Object.include(M)` or `Digest::Class.include(M)`
    // never reached a namespaced receiver's may-answer check. Add the
    // qualified chain. Extra names only add may-answer evidence, so every
    // reader of this list can only decline more.
    if class_name.contains("::") {
        for a in core.qualified_ancestor_names(class_name) {
            if !names.iter().any(|n| n == a) {
                names.push(a.to_string());
            }
        }
    }
    names
}

/// Whether `cand` is a class or module the loaded RBS declares — bundled or
/// project `sig/` (`Rigor::Reflection.rbs_class_known?`).
fn rbs_known_candidate(core: &CoreIndex, cand: &str) -> bool {
    core.knows_qualified_class(cand) || (!cand.contains("::") && core.knows_toplevel_class(cand))
}

/// Whether some lexical candidate of `raw` (written from `from`) is a class or
/// module the loaded RBS declares.
fn rbs_knows_candidate(core: &CoreIndex, from: &str, raw: &str) -> bool {
    let raw = raw.strip_prefix("::").unwrap_or(raw);
    let segments: Vec<&str> = from.split("::").collect();
    (0..segments.len()).rev().any(|i| {
        let cand = if i == 0 {
            raw.to_string()
        } else {
            format!("{}::{}", segments[..i].join("::"), raw)
        };
        rbs_known_candidate(core, &cand)
    })
}

impl SourceIndex {
    /// The reference's `project_defines?` for the instance side, read from
    /// every table the port holds, across files: a `def` (recorded or
    /// `possible`), a visibility slot, or a discovered method.
    fn instance_records(&self, q: &str, method: &str) -> bool {
        let key = (q.to_string(), method.to_string());
        self.override_classes.get(q).is_some_and(|e| {
            e.methods.contains(method) || e.method_visibilities.contains_key(method)
        }) || self.ancestry.possible.contains(&key)
            || self.owner_defines(q, method, DefKind::Instance)
            || self.project_declares_method(None, q, method)
    }

    /// Whether the project defines `method` on `class_name`'s instance chain
    /// (`ProjectMethodOwnership.defines?`, #3807).
    pub fn project_defines_instance_on_chain(&self, class_name: &str, method: &str) -> bool {
        self.instance_closure_records(class_name, method)
    }

    /// #3807 — whether the one `def` every instance of `class_name` runs for
    /// `method` is a parameterless single-instance-variable-read def, by the
    /// project-wide census (`ChainReadStability.project_reader?` /
    /// `SelfCallIvarWrites.sole_def`): one def row across the project, no
    /// macro of the name, one declaring file, and no subclass defining it.
    pub fn project_reader_sole_def(&self, class_name: &str, method: &str) -> bool {
        if self.multi_file_declared.contains(class_name)
            || self.def_node_superseded(class_name, method)
            || self.macro_names.contains(&(class_name.to_string(), method.to_string()))
        {
            return false;
        }
        matches!(
            self.instance_reader_defs
                .get(&(class_name.to_string(), method.to_string())),
            Some((1, true))
        )
    }

    /// Whether a project subclass of `class_name` may define `method`
    /// (`RefinedDispatch::OwnMethod.each_subclass`, #3807).
    pub fn project_subclass_defines(&self, class_name: &str, method: &str) -> bool {
        self.project_subclass_may_define(class_name, method)
    }

    /// Whether `class_name` is a plain project class: declared in source, with
    /// no written superclass, include/prepend or extend (the conservative
    /// gate for `ChainReadStability.project_reader?`).
    pub fn project_class_is_plain(&self, class_name: &str) -> bool {
        self.override_classes.get(class_name).is_some_and(|entry| {
            entry.superclass.is_none() && entry.includes.is_empty() && entry.extends.is_empty()
        })
    }

    /// Whether any `refine` block of the project defines `method` (or a
    /// wildcard row) (`ChainReadStability.refined?`, #3807).
    pub fn refinement_defines(&self, method: &str) -> bool {
        if self.refinement_wildcard {
            return true;
        }
        self.override_classes.values().any(|entry| {
            entry
                .refines
                .iter()
                .any(|row| row.names_wildcard || row.names.iter().any(|name| name == method))
        })
    }

    /// Whether `q` or a project ancestor on its instance chain records
    /// `method`. An extended module answers on the singleton chain with its
    /// whole instance closure (`extend self; include Q`, `extend M` where
    /// `M` includes `Q`), not only its own defs — the reference's singleton
    /// `ResolutionChain` expands the module as an instance entry. Exhaustion
    /// reads `true`, the safe side for a pure silencer.
    fn instance_closure_records(&self, q: &str, method: &str) -> bool {
        let mut queue: Vec<String> = vec![q.to_string()];
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(current) = queue.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if seen.len() > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return true;
            }
            if self.instance_records(&current, method) {
                return true;
            }
            for (from, raw) in self.instance_mixin_edges(&current) {
                if mixin_marker(&raw) {
                    continue;
                }
                if let Some(next) = self.resolve_override_ancestor(&from, &raw) {
                    queue.push(next);
                }
            }
            if let Some(sup) = self.project_superclass(&current) {
                queue.push(sup);
            }
        }
        false
    }

    /// The instance-side existence read of `GenuineSend.project_definer`:
    /// whether a project `def` (including a prepended/included module's or a
    /// project superclass's, and a receiver-form mixin edge) defines
    /// `method` on `q`'s instance chain. Reads `owner_defines` (the def-node
    /// table) rather than `discovered_methods`, so a `define_method`/`attr_*`
    /// macro does not count as a project `send` body. Exhaustion answers
    /// `true` (the safe side: `own_send_type` declines back to master's path).
    pub(crate) fn project_instance_definer_exists(&self, q: &str, method: &str) -> bool {
        let mut queue: Vec<String> = vec![q.to_string()];
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(current) = queue.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if seen.len() > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return true;
            }
            if self.owner_defines(&current, method, DefKind::Instance) {
                return true;
            }
            for (from, raw) in self.instance_mixin_edges(&current) {
                if mixin_marker(&raw) {
                    continue;
                }
                if let Some(next) = self.resolve_override_ancestor(&from, &raw) {
                    queue.push(next);
                }
            }
            if let Some(sup) = self.project_superclass(&current) {
                queue.push(sup);
            }
        }
        false
    }

    /// The singleton-side existence read of `GenuineSend.project_definer`:
    /// whether a project `def` defines `method` on `q`'s class object — its
    /// own singleton `def`, the instance defs of modules its singleton side
    /// extends / hook-extends / prepends, or the written superclass's
    /// singleton, recursively. Uses the def-node table (`owner_defines`), so
    /// a macro does not count; exhaustion answers `true`.
    pub(crate) fn project_singleton_definer_exists(&self, q: &str, method: &str) -> bool {
        let mut queue: Vec<(String, bool)> = vec![(q.to_string(), true)];
        let mut seen: HashSet<(String, bool)> = HashSet::new();
        while let Some((current, singleton_level)) = queue.pop() {
            if !seen.insert((current.clone(), singleton_level)) {
                continue;
            }
            if seen.len() > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return true;
            }
            if singleton_level {
                if self.owner_defines(&current, method, DefKind::Singleton) {
                    return true;
                }
                for raw in self.ordered_singleton_prepends(&current) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(next) = self.resolve_override_ancestor(&current, &raw) {
                        queue.push((next, false));
                    }
                }
                for raw in self.singleton_raws(&current) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(next) = self.resolve_override_ancestor(&current, &raw) {
                        queue.push((next, false));
                    }
                }
                for (mixin, raw) in self.singleton_hook_targets(&current) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(next) = self.resolve_override_ancestor(&mixin, &raw) {
                        queue.push((next, false));
                    }
                }
                if let Some(sup) = self.project_superclass(&current) {
                    queue.push((sup, true));
                }
            } else {
                if self.owner_defines(&current, method, DefKind::Instance) {
                    return true;
                }
                for (from, raw) in self.instance_mixin_edges(&current) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(next) = self.resolve_override_ancestor(&from, &raw) {
                        queue.push((next, false));
                    }
                }
                if let Some(sup) = self.project_superclass(&current) {
                    queue.push((sup, false));
                }
            }
        }
        false
    }

    /// The first project owner on `q`'s instance chain that defines
    /// `method`, for singleton-chain literal folding. `Unknown` where the
    /// chain cannot settle (fork, cycle, cut) or the two fork worlds disagree
    /// on the owner; the caller declines rather than guessing an order.
    fn instance_chain_definer(&self, q: &str, method: &str) -> InstanceDefiner {
        let Some(chain) = self.instance_chain(q) else {
            return InstanceDefiner::Unknown;
        };
        let first = |entries: &[ChainEntry]| {
            entries.iter().find_map(|entry| match entry {
                ChainEntry::Project(owner)
                    if self.owner_defines(owner, method, DefKind::Instance) =>
                {
                    Some(owner.clone())
                }
                _ => None,
            })
        };
        let master = first(&chain.entries);
        match (&chain.retro, master) {
            (None, Some(owner)) => InstanceDefiner::Found(owner),
            (None, None) => InstanceDefiner::Absent,
            (Some(retro), Some(owner)) => match first(retro) {
                Some(other) if other == owner => InstanceDefiner::Found(owner),
                _ => InstanceDefiner::Unknown,
            },
            (Some(retro), None) => {
                if first(retro).is_some() {
                    InstanceDefiner::Unknown
                } else {
                    InstanceDefiner::Absent
                }
            }
        }
    }

    /// The `(owner, kind)` an implicit-self call inside a singleton `self`
    /// resolves `method` against — the reference's
    /// `singleton_def_through_ancestors` (`scope.rb:2179`): the class's own
    /// singleton table first, then the INSTANCE surface of every module its
    /// singleton side extends / hook-extends (through that module's whole
    /// instance closure), then the written superclass's singleton, in that
    /// order. A level with more than one answering module has no order the
    /// port can vouch for, so the walk declines (`None`) instead of guessing;
    /// `module_function`'s bare toggle is the self-edge.
    pub(crate) fn resolve_singleton_definer(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
    ) -> Option<(String, DefKind)> {
        // A project `sig/` singleton declaration answers ahead of the body
        // fold (the reference's RbsDispatch tier); a signature the reference
        // cannot build falls through to the body, as the instance arm does.
        if core.is_qualified_project_sig_class(qual)
            && core.project_sig_chain_ok(qual)
            && core.class_has_singleton_method(qual, method)
        {
            return None;
        }
        if self.class_mixed_singleton_open(core, qual, method) {
            return None;
        }
        let chain = self.singleton_chain(qual)?;
        let order_marked = chain.marks.iter().any(SingletonMark::is_order_mark);
        let found = if order_marked {
            self.first_singleton_def_chain(&chain, method, true)?
        } else {
            self.first_singleton_def_chain(&chain, method, false)?
        };
        if found.contested {
            return None;
        }
        // The reference's `compute_singleton_def_with_owner` withholding
        // checks, ported together.
        if self.singleton_external_ahead_withhold(core, &chain, method, &found.owner) {
            return None;
        }
        if self.dynamic_singleton_definer_ahead(&chain, qual, method, &found.owner) {
            return None;
        }
        if self.singleton_hook_order_split(&chain, qual, method) {
            return None;
        }
        if self.singleton_mixin_split(&chain, method, &found.owner) {
            return None;
        }
        if self.unseen_definer_split(core, &chain, qual, method, &found) {
            return None;
        }
        // `try_singleton_method_inference`'s `degrade_if_overridable` with
        // `:singleton`: a related subclass/class object redefining the name
        // makes the adopted literal unsound.
        let mut closures = super::AncestorClosures::new();
        if self.overridden_in_project(&found.owner, method, DefKind::Singleton, &mut closures) {
            return None;
        }
        Some((found.key_owner, found.kind))
    }

    /// The reference `discovered_extends` search order: later `extend`
    /// statements sit nearer, one statement's arguments keep call order.
    fn ordered_singleton_extends(&self, q: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(groups) = self.ancestry.singleton_groups.get(q) {
            for group in groups {
                let mut next: Vec<String> = group
                    .iter()
                    .filter(|n| !mixin_marker(n))
                    .cloned()
                    .collect();
                next.extend(out);
                out = next;
            }
        } else if let Some(entry) = self.override_classes.get(q) {
            out.extend(entry.extends.iter().filter(|n| !mixin_marker(n)).cloned());
        }
        let mut dedup = Vec::new();
        for n in out {
            if !dedup.contains(&n) {
                dedup.push(n);
            }
        }
        dedup
    }

    fn ordered_singleton_prepends(&self, q: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(groups) = self.ancestry.singleton_prepend_groups.get(q) {
            for group in groups {
                let mut next: Vec<String> = group
                    .iter()
                    .filter(|n| !mixin_marker(n))
                    .cloned()
                    .collect();
                next.extend(out);
                out = next;
            }
        }
        let mut dedup = Vec::new();
        for n in out {
            if !dedup.contains(&n) {
                dedup.push(n);
            }
        }
        dedup
    }

    fn fold_defines_instance(&self, owner: &str, method: &str) -> bool {
        self.definers
            .get(&(method.to_string(), DefKind::Instance))
            .is_some_and(|owners| owners.iter().any(|o| o == owner))
    }

    fn fold_defines_singleton(&self, owner: &str, method: &str) -> bool {
        self.definers
            .get(&(method.to_string(), DefKind::Singleton))
            .is_some_and(|owners| owners.iter().any(|o| o == owner))
    }

    /// Any instance-side definer of the name (a `def`, alias, `attr_*`,
    /// `define_method`, macro-named call, or a possible/conditional def).
    fn instance_defines_name(&self, owner: &str, method: &str) -> bool {
        self.fold_defines_instance(owner, method)
            || self
                .discovered_methods
                .get(owner)
                .is_some_and(|m| m.contains(method))
            || self.override_classes.get(owner).is_some_and(|e| {
                e.methods.contains(method) || e.method_visibilities.contains_key(method)
            })
            || self
                .ancestry
                .macro_names
                .contains(&(owner.to_string(), method.to_string()))
            || self
                .ancestry
                .possible
                .contains(&(owner.to_string(), method.to_string()))
    }

    /// Any singleton-side definer of the name (a `def`, or a macro that writes
    /// the singleton slot).
    fn singleton_defines_name(&self, owner: &str, method: &str) -> bool {
        self.fold_defines_singleton(owner, method)
            || self
                .singleton_methods
                .get(owner)
                .is_some_and(|m| m.contains(method))
            || self
                .ancestry
                .possible_singletons
                .contains(&(owner.to_string(), method.to_string()))
    }

    fn singleton_slot_uncertain(&self, owner: &str, method: &str) -> bool {
        let key = (owner.to_string(), method.to_string());
        let possible = if self.ancestry.possible_singletons.contains(&key) {
            match self.fold_value_files.get(&(
                owner.to_string(),
                method.to_string(),
                DefKind::Singleton,
            )) {
                Some(&site_file) => self
                    .ancestry
                    .possible_singleton_files
                    .get(&key)
                    .is_some_and(|files| files.iter().any(|&f| f <= site_file)),
                None => true,
            }
        } else {
            false
        };
        possible
            || self.contested_slot(owner, method)
            || self.def_node_superseded(owner, method)
    }

    /// The module whose instance `def` the extends fold copies onto
    /// `class`'s singleton table for `method`, in nearest-first order, plus
    /// whether that copy is contested (an unpositioned/wildcard edge, or a
    /// possible/contested source slot).
    fn singleton_copy_source(&self, class: &str, method: &str) -> Option<(String, bool)> {
        let listed = self.ancestry.extend_listed.get(class);
        let wildcard = listed.is_some_and(|l| {
            l.iter().any(|n| n == MIXIN_WILDCARD || n == MIXIN_UNNAMED)
        });
        for raw in self.ordered_singleton_extends(class) {
            let Some(m) = self.resolve_override_ancestor(class, &raw) else {
                continue;
            };
            if !self.known_user(&m) || !self.fold_defines_instance(&m, method) {
                continue;
            }
            let edge_listed = wildcard
                || listed.is_some_and(|l| {
                    l.iter().any(|n| {
                        n == &raw
                            || n == &m
                            || raw.trim_start_matches("::") == n
                            || m.ends_with(&format!("::{n}"))
                    })
                });
            let source_contested = self
                .ancestry
                .possible
                .contains(&(m.clone(), method.to_string()))
                || self.contested_slot(&m, method)
                || self.def_node_superseded(&m, method);
            return Some((m, edge_listed || source_contested));
        }
        None
    }

    /// The definer a single chain entry holds for `method`: a class object's
    /// own singleton `def` (or an extends-fold copy on its singleton table),
    /// or an instance entry's own `def`.
    fn singleton_entry_definer(
        &self,
        name: &str,
        side: SingletonSide,
        method: &str,
    ) -> Option<(String, DefKind, bool)> {
        match side {
            SingletonSide::Singleton => {
                if self.fold_defines_singleton(name, method) {
                    return Some((
                        name.to_string(),
                        DefKind::Singleton,
                        self.singleton_slot_uncertain(name, method),
                    ));
                }
                if let Some((src, contested)) = self.singleton_copy_source(name, method) {
                    return Some((
                        src,
                        DefKind::Instance,
                        contested || self.singleton_slot_uncertain(name, method),
                    ));
                }
                None
            }
            SingletonSide::Instance => {
                if self.fold_defines_instance(name, method) {
                    let contested = self
                        .ancestry
                        .possible
                        .contains(&(name.to_string(), method.to_string()))
                        || self.contested_slot(name, method)
                        || self.def_node_superseded(name, method);
                    return Some((name.to_string(), DefKind::Instance, contested));
                }
                None
            }
        }
    }

    fn first_singleton_def_chain(
        &self,
        chain: &SingletonChain,
        method: &str,
        side_only_singleton: bool,
    ) -> Option<SingletonFound> {
        for entry in &chain.entries {
            let SingletonEntry::Project { name, side } = entry else {
                continue;
            };
            if side_only_singleton && *side != SingletonSide::Singleton {
                continue;
            }
            if let Some((key_owner, kind, contested)) =
                self.singleton_entry_definer(name, *side, method)
            {
                return Some(SingletonFound {
                    owner: name.clone(),
                    key_owner,
                    kind,
                    contested,
                });
            }
        }
        None
    }

    /// Build the class object's singleton chain: its singleton entry, its
    /// extends (direct then hook-extended, each expanded through the module's
    /// instance chain), then the written superclass's singleton chain. `None`
    /// where the port cannot settle an order (a cycle, a failed module chain).
    fn singleton_chain(&self, class: &str) -> Option<std::sync::Arc<SingletonChain>> {
        self.cached_singleton_chain(class, false)
    }

    fn cached_singleton_chain(
        &self,
        class: &str,
        hooks_first: bool,
    ) -> Option<std::sync::Arc<SingletonChain>> {
        let cache = self
            .singleton_chains
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()));
        let key = (class.to_string(), hooks_first);
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return hit.clone();
            }
        }
        let built = self
            .build_singleton_chain(class, &mut Vec::new(), hooks_first)
            .map(std::sync::Arc::new);
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(key).or_insert_with(|| built.clone()).clone()
    }

    fn build_singleton_chain(
        &self,
        class: &str,
        stack: &mut Vec<String>,
        hooks_first: bool,
    ) -> Option<SingletonChain> {
        if stack.iter().any(|s| s == class) || stack.len() > CHAIN_LIMIT {
            return None;
        }
        stack.push(class.to_string());
        let mut entries: Vec<SingletonEntry> = Vec::new();
        let mut marks: Vec<SingletonMark> = Vec::new();
        let mut level_starts: Vec<usize> = Vec::new();
        let mut level_classes: Vec<String> = Vec::new();

        let prepends = self.ordered_singleton_prepends(class);
        for raw in &prepends {
            let resolved = self
                .resolve_override_ancestor(class, raw)
                .filter(|p| self.known_user(p));
            if let Some(p) = resolved {
                let sub = self.instance_chain(&p)?;
                for entry in &sub.entries {
                    entries.push(match entry {
                        ChainEntry::Project(n) => SingletonEntry::Project {
                            name: n.clone(),
                            side: SingletonSide::Instance,
                        },
                        ChainEntry::External { raw, from } => SingletonEntry::External {
                            raw: raw.clone(),
                            from: from.clone(),
                        },
                    });
                }
                for mark in &sub.marks {
                    marks.push(SingletonMark {
                        node: mark.node.clone(),
                        kind: SingletonMarkKind::Include,
                        listed: mark.listed.clone(),
                        multi_file: mark.multi_file,
                    });
                }
            } else {
                entries.push(SingletonEntry::External {
                    raw: raw.strip_prefix("::").unwrap_or(raw).to_string(),
                    from: class.to_string(),
                });
            }
        }
        let class_start = entries.len();
        entries.push(SingletonEntry::Project {
            name: class.to_string(),
            side: SingletonSide::Singleton,
        });
        level_starts.push(class_start);
        level_classes.push(class.to_string());

        let own: Vec<String> = self
            .ordered_singleton_extends(class)
            .into_iter()
            .filter(|raw| !prepends.contains(raw))
            .collect();
        let hook_pairs = self.singleton_hook_targets(class);
        let hook_open = hook_pairs
            .iter()
            .any(|(_, raw)| mixin_marker(raw));
        let mut hook_named: Vec<(String, String)> = Vec::new();
        for (mixin, raw) in &hook_pairs {
            if mixin_marker(raw) {
                continue;
            }
            hook_named.push((mixin.clone(), raw.clone()));
        }

        let extend_listed = self
            .ancestry
            .extend_listed
            .get(class)
            .cloned()
            .unwrap_or_default();
        let multi_file = own.len() >= 2
            && self.ancestry.decl_files.get(class).copied().unwrap_or(0) >= 2;
        if !extend_listed.is_empty() || multi_file {
            marks.push(SingletonMark {
                node: class.to_string(),
                kind: SingletonMarkKind::Extend,
                listed: extend_listed,
                multi_file,
            });
        }
        if hook_open || self.unnamed_instance_mixin(class) {
            marks.push(SingletonMark {
                node: class.to_string(),
                kind: SingletonMarkKind::IncludeHook,
                listed: vec![MIXIN_WILDCARD.to_string(), MIXIN_UNNAMED.to_string()],
                multi_file: false,
            });
        }
        if !own.is_empty() && !hook_named.is_empty() {
            marks.push(SingletonMark {
                node: class.to_string(),
                kind: SingletonMarkKind::HookOrderOwn,
                listed: Vec::new(),
                multi_file: false,
            });
        }
        if self.hook_plan_unordered(class) {
            marks.push(SingletonMark {
                node: class.to_string(),
                kind: SingletonMarkKind::HookOrderUnordered,
                listed: Vec::new(),
                multi_file: false,
            });
        }

        let own_extends: Vec<(String, String)> = own
            .iter()
            .map(|raw| (class.to_string(), raw.clone()))
            .collect();
        let hook_extends: Vec<(String, String)> = hook_named;
        let all_extends: Vec<(String, String)> = if hooks_first {
            hook_extends.into_iter().chain(own_extends).collect()
        } else {
            own_extends.into_iter().chain(hook_extends).collect()
        };
        for (from, raw) in all_extends {
            let resolved = self.resolve_override_ancestor(&from, &raw);
            let project = resolved.filter(|p| self.known_user(p));
            if let Some(p) = project {
                let sub = self.instance_chain(&p)?;
                for entry in &sub.entries {
                    entries.push(match entry {
                        ChainEntry::Project(n) => SingletonEntry::Project {
                            name: n.clone(),
                            side: SingletonSide::Instance,
                        },
                        ChainEntry::External { raw, from } => SingletonEntry::External {
                            raw: raw.clone(),
                            from: from.clone(),
                        },
                    });
                }
                for mark in &sub.marks {
                    marks.push(SingletonMark {
                        node: mark.node.clone(),
                        kind: SingletonMarkKind::Include,
                        listed: mark.listed.clone(),
                        multi_file: mark.multi_file,
                    });
                }
            } else {
                entries.push(SingletonEntry::External {
                    raw: raw.strip_prefix("::").unwrap_or(&raw).to_string(),
                    from: from.clone(),
                });
            }
        }

        if let Some(entry) = self.override_classes.get(class) {
            if let Some(raw_sup) = &entry.superclass {
                let resolved = self
                    .resolve_override_ancestor(class, raw_sup)
                    .filter(|p| self.known_user(p));
                if let Some(sup) = resolved {
                    let sub = self.build_singleton_chain(&sup, stack, hooks_first)?;
                    let offset = entries.len();
                    for start in sub.level_starts {
                        level_starts.push(offset + start);
                    }
                    level_classes.extend(sub.level_classes);
                    entries.extend(sub.entries);
                    marks.extend(sub.marks);
                } else {
                    entries.push(SingletonEntry::External {
                        raw: raw_sup.strip_prefix("::").unwrap_or(raw_sup).to_string(),
                        from: class.to_string(),
                    });
                }
            }
        }
        stack.pop();
        Some(SingletonChain {
            entries,
            marks,
            level_starts,
            level_classes,
        })
    }

    /// `SingletonExternalAhead.withhold?`: an external entry ahead of the
    /// later of the first writer and the owner may answer first.
    fn singleton_external_ahead_withhold(
        &self,
        core: &CoreIndex,
        chain: &SingletonChain,
        method: &str,
        owner: &str,
    ) -> bool {
        let definer = chain.entries.iter().position(|e| match e {
            SingletonEntry::Project { name, side } => match side {
                SingletonSide::Singleton => {
                    self.fold_defines_singleton(name, method)
                        || self
                            .singleton_copy_source(name, method)
                            .is_some_and(|(src, _)| src == *name)
                }
                SingletonSide::Instance => self.fold_defines_instance(name, method),
            },
            SingletonEntry::External { .. } => false,
        });
        let Some(definer) = definer else {
            return true;
        };
        let owner_index = chain.entries.iter().position(|e| {
            matches!(e, SingletonEntry::Project { name, .. } if name == owner)
        });
        let Some(owner_index) = owner_index else {
            return true;
        };
        let stop = definer.max(owner_index);
        chain.entries[..stop.min(chain.entries.len())]
            .iter()
            .any(|e| match e {
                SingletonEntry::External { raw, from } => {
                    !external_lacks(core, from, raw, method)
                }
                SingletonEntry::Project { .. } => false,
            })
    }

    /// `dynamic_singleton_definer_ahead?`: an entry ahead of the owner may
    /// answer the name without a `def` (a macro/alias/`define_method`, an
    /// `extended` hook, a hook-open node), or an `inherited` hook on the chain
    /// runs when the receiver's class is created.
    fn dynamic_singleton_definer_ahead(
        &self,
        chain: &SingletonChain,
        class_name: &str,
        method: &str,
        owner: &str,
    ) -> bool {
        if class_name != owner && self.inherited_hook_on_chain(chain, class_name) {
            return true;
        }
        let hook_open = |name: &str| {
            chain
                .marks
                .iter()
                .any(|m| m.kind == SingletonMarkKind::IncludeHook && m.node == name)
        };
        for entry in &chain.entries {
            let SingletonEntry::Project { name, side } = entry else {
                continue;
            };
            if name == owner {
                return false;
            }
            let defines_without_def = match side {
                SingletonSide::Instance => {
                    self.instance_defines_name(name, method)
                        || self.singleton_defines_name(name, "extended")
                }
                SingletonSide::Singleton => {
                    self.singleton_defines_name(name, method)
                        || self
                            .ancestry
                            .open_names
                            .contains(&(name.clone(), OpenNamesMark::Singleton))
                        || self
                            .ancestry
                            .open_names
                            .contains(&(name.clone(), OpenNamesMark::Open))
                }
            };
            if defines_without_def {
                return true;
            }
            if *side == SingletonSide::Singleton && hook_open(name) {
                return true;
            }
        }
        false
    }

    fn inherited_hook_on_chain(&self, chain: &SingletonChain, receiver_name: &str) -> bool {
        chain.entries.iter().any(|entry| {
            let SingletonEntry::Project { name, side } = entry else {
                return false;
            };
            if name == receiver_name {
                return false;
            }
            match side {
                SingletonSide::Singleton => {
                    self.fold_defines_singleton(name, "inherited")
                        || self.ancestry.possible_singletons.contains(&(
                            name.clone(),
                            "inherited".to_string(),
                        ))
                }
                SingletonSide::Instance => {
                    self.fold_defines_instance(name, "inherited")
                        || self.override_classes.get(name).is_some_and(|e| {
                            e.methods.contains("inherited")
                                || e.method_visibilities.contains_key("inherited")
                        })
                        || self
                            .discovered_methods
                            .get(name)
                            .is_some_and(|m| m.contains("inherited"))
                        || self.ancestry.possible.contains(&(
                            name.clone(),
                            "inherited".to_string(),
                        ))
                }
            }
        })
    }

    /// The reference `positioned_singleton_definer`: the first project entry
    /// that defines the name, reading class objects alone with `copies: true`
    /// (a fold copy is reported as its module).
    fn positioned_singleton_definer(
        &self,
        chain: &SingletonChain,
        method: &str,
        copies: bool,
    ) -> Option<String> {
        for entry in &chain.entries {
            let SingletonEntry::Project { name, side } = entry else {
                continue;
            };
            if copies && *side != SingletonSide::Singleton {
                continue;
            }
            match side {
                SingletonSide::Singleton => {
                    if self.fold_defines_singleton(name, method) {
                        return Some(name.clone());
                    }
                    if let Some((src, _)) = self.singleton_copy_source(name, method) {
                        if copies {
                            return Some(src);
                        }
                        if src == *name {
                            return Some(name.clone());
                        }
                    }
                }
                SingletonSide::Instance => {
                    if !copies && self.fold_defines_instance(name, method) {
                        return Some(name.clone());
                    }
                }
            }
        }
        None
    }

    /// Whether the reference's `hook_extensions` plan for `class_name` is
    /// unordered: one hook names more than one module, an include edge is
    /// unpositioned, or a multi-file class has two or more hook targets.
    fn hook_plan_unordered(&self, class_name: &str) -> bool {
        let listed = self.ancestry.include_listed.get(class_name);
        let mut total_targets = 0usize;
        for (from, raw) in self.ordered_instance_mixin_edges(class_name) {
            if mixin_marker(&raw) {
                continue;
            }
            let Some(m) = self.resolve_override_ancestor(&from, &raw) else {
                continue;
            };
            let (included, prepended) = self.hook_edge_kinds(class_name, &raw);
            let unpositioned = listed.is_some_and(|l| {
                l.iter().any(|n| {
                    n == &raw || n == MIXIN_WILDCARD || n == MIXIN_UNNAMED
                })
            });
            let mut modules = 0usize;
            let mut has_targets = false;
            if let Some(targets) = self.ancestry.hook_extends.get(&m) {
                for (kind, t) in targets {
                    let applies = match kind {
                        HookExtendKind::Included => included,
                        HookExtendKind::Prepended => prepended,
                        HookExtendKind::ConstGet => true,
                    };
                    if !applies {
                        continue;
                    }
                    if *kind == HookExtendKind::ConstGet {
                        if self.const_get_target(&m, t).is_some() {
                            has_targets = true;
                            total_targets += 1;
                        }
                        continue;
                    }
                    has_targets = true;
                    total_targets += 1;
                    if t != "<included>" && t != "<prepended>" {
                        modules += 1;
                    }
                }
            }
            if has_targets && (modules > 1 || unpositioned) {
                return true;
            }
        }
        total_targets >= 2
            && self
                .ancestry
                .decl_files
                .get(class_name)
                .copied()
                .unwrap_or(0)
                >= 2
    }

    /// `singleton_hook_order_split?`: the class's own `extend`s and its
    /// hook-extended modules have no known order; withhold when the two
    /// orders answer differently.
    fn singleton_hook_order_split(
        &self,
        chain: &SingletonChain,
        class_name: &str,
        method: &str,
    ) -> bool {
        let has_own = chain
            .marks
            .iter()
            .any(|m| m.kind == SingletonMarkKind::HookOrderOwn);
        let has_unordered = chain
            .marks
            .iter()
            .any(|m| m.kind == SingletonMarkKind::HookOrderUnordered);
        if !has_own && !has_unordered {
            return false;
        }
        let answer = self.positioned_singleton_definer(chain, method, false);
        if has_unordered {
            let copies = self.positioned_singleton_definer(chain, method, true);
            return answer != copies;
        }
        let Some(alt) = self.cached_singleton_chain(class_name, true) else {
            return true;
        };
        let other = self.positioned_singleton_definer(&alt, method, false);
        answer != other
    }

    /// `singleton_mixin_split?`'s unnamed-extend half: a class with
    /// `extend(*MODS)` (the `:extend` mark listing UNNAMED) may have a module
    /// no table names ahead of a definer behind the class object.
    fn singleton_mixin_split(
        &self,
        chain: &SingletonChain,
        method: &str,
        _owner: &str,
    ) -> bool {
        let answer = self.positioned_singleton_definer(chain, method, false);
        for mark in &chain.marks {
            if mark.kind != SingletonMarkKind::Extend
                || !mark.listed.iter().any(|n| n == MIXIN_UNNAMED)
            {
                continue;
            }
            let own_index = chain.entries.iter().position(|e| {
                matches!(
                    e,
                    SingletonEntry::Project { name, side: SingletonSide::Singleton } if name == &mark.node
                )
            });
            let answered_ahead = own_index.is_some_and(|idx| {
                let stop = (idx + 1).min(chain.entries.len());
                chain.entries[..stop].iter().any(|e| {
                    matches!(e, SingletonEntry::Project { name, .. } if Some(name) == answer.as_ref())
                })
            });
            if !answered_ahead {
                return true;
            }
        }
        false
    }

    /// `unseen_definer_split?`: a hidden hook definer, a hook-block rival on
    /// the owner's level, or a foreign `def C.x` behind a fold copy.
    fn unseen_definer_split(
        &self,
        _core: &CoreIndex,
        chain: &SingletonChain,
        class_name: &str,
        method: &str,
        found: &SingletonFound,
    ) -> bool {
        let owner = &found.owner;
        if self.hidden_hook_definer(chain, class_name, method, owner) {
            return true;
        }
        if self.hook_block_rival(chain, method, owner) {
            return true;
        }
        found.key_owner != found.owner
            && self
                .ancestry
                .object_singleton_definers
                .contains(&(found.owner.clone(), method.to_string()))
    }

    fn hidden_hook_definer(
        &self,
        chain: &SingletonChain,
        class_name: &str,
        method: &str,
        owner: &str,
    ) -> bool {
        let nonpublic = self
            .ancestry
            .concern_block_nonpublic
            .contains(&(owner.to_string(), method.to_string()))
            || matches!(
                self.method_visibility(owner, method),
                Some(Visibility::Private | Visibility::Protected)
            );
        if !nonpublic {
            return false;
        }
        let on_instance_chain = chain.entries.iter().any(|e| {
            matches!(
                e,
                SingletonEntry::Project { name, side: SingletonSide::Instance } if name == owner
            )
        });
        if !on_instance_chain {
            return false;
        }
        let extends = self.singleton_extends_of_raw(class_name);
        extends.iter().all(|raw| {
            let written = raw.strip_prefix("::").unwrap_or(raw);
            owner != written && !owner.ends_with(&format!("::{written}"))
        })
    }

    fn singleton_extends_of_raw(&self, class_name: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut current = Some(class_name.to_string());
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(c) = current {
            if !seen.insert(c.clone()) || seen.len() > CHAIN_LIMIT {
                break;
            }
            if let Some(listed) = self.ancestry.singleton_listed.get(&c) {
                for n in listed.iter().filter(|n| !mixin_marker(n)) {
                    if !out.contains(n) {
                        out.push(n.clone());
                    }
                }
            }
            if let Some(entry) = self.override_classes.get(&c) {
                for n in &entry.extends {
                    if !out.contains(n) {
                        out.push(n.clone());
                    }
                }
            }
            current = self.project_superclass(&c);
        }
        out
    }

    fn hook_block_rival(&self, chain: &SingletonChain, method: &str, owner: &str) -> bool {
        let Some(index) = chain.entries.iter().position(|e| {
            matches!(
                e,
                SingletonEntry::Project { name, side: SingletonSide::Singleton } if name == owner
            )
        }) else {
            return false;
        };
        let Some(level) = chain.level_starts.iter().rposition(|&s| s <= index) else {
            return false;
        };
        let start = chain.level_starts[level];
        let end = chain
            .level_starts
            .get(level + 1)
            .copied()
            .unwrap_or(chain.entries.len());
        chain.entries[start..end.min(chain.entries.len())]
            .iter()
            .any(|e| match e {
                SingletonEntry::Project { name, side: SingletonSide::Instance }
                    if name.ends_with("::<included>") || name.ends_with("::<prepended>") =>
                {
                    self.fold_defines_instance(name, method)
                }
                _ => false,
            })
    }

    /// Every instance mixin edge of `q` the port holds, as `(from, raw)`:
    /// direct statements, listed (unpositioned) edges and receiver-form ones.
    fn instance_mixin_edges(&self, q: &str) -> Vec<(String, String)> {
        let mut edges: Vec<(String, String)> = Vec::new();
        if let Some(e) = self.override_classes.get(q) {
            edges.extend(e.includes.iter().map(|r| (q.to_string(), r.clone())));
        }
        if let Some(listed) = self.ancestry.include_listed.get(q) {
            edges.extend(listed.iter().map(|r| (q.to_string(), r.clone())));
        }
        for (_, names) in self.ancestry.groups.get(q).into_iter().flatten() {
            edges.extend(names.iter().map(|r| (q.to_string(), r.clone())));
        }
        if let Some(listed) = self.ancestry.receiver_listed.get(q) {
            edges.extend(listed.iter().map(|r| (q.to_string(), r.clone())));
        }
        edges
    }

    /// `q`'s direct instance mixin spellings in the reference's
    /// `discovered_includes` search order: prepends ahead of includes, later
    /// statements nearer, one statement's arguments in call order.
    fn ordered_instance_mixin_edges(&self, q: &str) -> Vec<(String, String)> {
        let mut prepends: Vec<String> = Vec::new();
        let mut includes: Vec<String> = Vec::new();
        if let Some(groups) = self.ancestry.groups.get(q) {
            for (prepend, names) in groups {
                if *prepend {
                    let mut fresh: Vec<String> = Vec::new();
                    for n in names {
                        if !prepends.contains(n) && !fresh.contains(n) {
                            fresh.push(n.clone());
                        }
                    }
                    fresh.extend(prepends);
                    prepends = fresh;
                } else {
                    let fresh: Vec<String> = names
                        .iter()
                        .filter(|n| !includes.contains(*n))
                        .cloned()
                        .collect();
                    let mut next = fresh;
                    next.extend(includes);
                    includes = next;
                }
            }
        }
        let mut out: Vec<(String, String)> = Vec::new();
        for raw in prepends.into_iter().chain(includes) {
            if !out.iter().any(|(_, r)| r == &raw) {
                out.push((q.to_string(), raw));
            }
        }
        if out.is_empty() {
            return self.instance_mixin_edges(q);
        }
        out
    }

    /// Whether one of `q`'s direct `extend`s has an INSTANCE hook `def`:
    /// the reference's extends fold copies those into the extender's
    /// singleton `discovered_methods` (`fold_extends_into_singleton_tables`),
    /// so `records_hook?` sees them on `q`'s singleton side without a
    /// singleton `def` of `q`'s own (rigor-rs#1294).
    fn extends_instance_hook(&self, q: &str) -> bool {
        self.singleton_raws(q)
            .iter()
            .filter(|raw| !mixin_marker(raw))
            .filter_map(|raw| self.resolve_override_ancestor(q, raw))
            .any(|p| {
                self.ancestry.instance_hook_def_owners.contains(&p)
                    || RELEVANCE_HOOKS
                        .iter()
                        .any(|hook| self.owner_defines(&p, hook, DefKind::Instance))
            })
    }

    /// Whether one of `q`'s direct `extend`s has an INSTANCE
    /// `def method_missing`: the same extends fold feeds `singleton_hook?`.
    fn extends_instance_method_missing(&self, q: &str) -> bool {
        self.singleton_raws(q)
            .iter()
            .filter(|raw| !mixin_marker(raw))
            .filter_map(|raw| self.resolve_override_ancestor(q, raw))
            .any(|p| {
                self.ancestry.instance_method_missing_owners.contains(&p)
                    || self.owner_defines(&p, MISSING_HOOK, DefKind::Instance)
            })
    }

    /// `SingletonHookDecline.entry_hook_capable?` for a project module: it
    /// records a hook on either side (or a `method_missing`), lists the
    /// wildcard on either side, or extends `ActiveSupport::Concern`.
    fn hook_capable(&self, q: &str) -> bool {
        self.ancestry.dirty.contains(q)
            || self.ancestry.hook_owners.contains(q)
            || self.ancestry.wildcard_include(q)
            || self
                .ancestry
                .extend_listed
                .get(q)
                .is_some_and(|l| l.iter().any(|n| n == MIXIN_WILDCARD))
            || self.override_classes.get(q).is_some_and(|e| {
                e.extends.iter().any(|x| x.strip_prefix("::").unwrap_or(x) == CONCERN)
            })
            || RELEVANCE_HOOKS
                .iter()
                .any(|hook| self.owner_defines(q, hook, DefKind::Instance))
            || self.extends_instance_hook(q)
    }

    /// `chain_answers?` over the mixin closure of the RBS ancestor `a` (its
    /// own wildcard taint is no entry of the reference's chain): a project
    /// module that defines `method` or a `method_missing`, an open-surface
    /// module when `open`, or an external RBS declares `method` on (or, when
    /// `open`, one RBS does not know). `hook_only` is `hook_on_chain?`: only
    /// a project `method_missing` answers. The closure is walked as a union,
    /// so an order the port cannot vouch for does not matter.
    fn mixin_closure_may_answer(
        &self,
        core: &CoreIndex,
        a: &str,
        method: &str,
        open: bool,
        hook_only: bool,
    ) -> bool {
        let mut queue: Vec<(String, String)> = self
            .instance_mixin_edges(a)
            .into_iter()
            .filter(|(_, raw)| !mixin_marker(raw))
            .collect();
        // `chain_answers?`'s `ResolutionChain` root is a project entry itself,
        // so the walk's [`CHAIN_LIMIT`] budget starts one entry spent
        // (rigor-rs#637).
        let mut seen: HashSet<String> = [a.to_string()].into_iter().collect();
        while let Some((from, raw)) = queue.pop() {
            if mixin_marker(&raw) {
                if open && !hook_only {
                    return true;
                }
                continue;
            }
            match self.resolve_override_ancestor(&from, &raw) {
                Some(q) if self.known_user(&q) => {
                    if !seen.insert(q.clone()) {
                        continue;
                    }
                    if seen.len() > CHAIN_LIMIT {
                        return true;
                    }
                    if self.instance_records(&q, MISSING_HOOK) {
                        return true;
                    }
                    if !hook_only {
                        let rbs_known = core.knows_qualified_class(&q)
                            || (!q.contains("::") && core.knows_toplevel_class(&q));
                        let answers = if rbs_known {
                            // ADR-17: a cross-file `def` on an RBS-declared
                            // module stays the monkey-patch report.
                            self.discovered_methods.get(&q).is_some_and(|m| m.contains(method))
                                || core.qualified_class_has_method(&q, method)
                        } else {
                            self.instance_records(&q, method)
                                || self.macro_named(&q, method)
                                || (open && (self.hook_capable(&q) || self.open_extend(core, &q)))
                        };
                        if answers {
                            return true;
                        }
                    }
                    queue.extend(self.instance_mixin_edges(&q));
                }
                // A module the project declares with nothing in it answers
                // only through RBS.
                Some(q) => {
                    if !hook_only
                        && (((core.knows_qualified_class(&q) || core.knows_toplevel_class(&q))
                            && core.qualified_class_has_method(&q, method))
                            // #2094: `external_may_answer?`'s `macro_names?` /
                            // `open_extend?` arms for a declared candidate.
                            || self.macro_named(&q, method)
                            || (open && self.open_extend(core, &q)))
                    {
                        return true;
                    }
                }
                None => {
                    if !hook_only
                        && self.external_may_answer(core, &from, &raw, method, open)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Upstream v0.4.6 (#2094, `ObjectMixins.macro_named?`).
    fn macro_named(&self, q: &str, method: &str) -> bool {
        self.ancestry.macro_names.contains(&(q.to_string(), method.to_string()))
    }

    /// Every singleton-side mixin spelling of `q` the port holds: the
    /// singleton table (wildcard included), the listed `extend`s and the
    /// harvested class-body `extend`s.
    fn singleton_raws(&self, q: &str) -> Vec<String> {
        let mut out: Vec<String> = self.ancestry.singleton_listed.get(q).cloned().unwrap_or_default();
        let listed = self.ancestry.extend_listed.get(q).into_iter().flatten();
        let harvested = self.override_classes.get(q).into_iter().flat_map(|e| e.extends.iter());
        for raw in listed.chain(harvested) {
            if !mixin_marker(raw) && !out.contains(raw) {
                out.push(raw.clone());
            }
        }
        out
    }

    /// `chain.truncated?` of `q`'s singleton chain: its extended modules and
    /// their include closures hold more than [`CHAIN_LIMIT`] project modules.
    fn singleton_truncated(&self, core: &CoreIndex, q: &str) -> bool {
        let mut queue: Vec<(String, String)> = self
            .singleton_raws(q)
            .into_iter()
            .filter(|r| !mixin_marker(r))
            .map(|r| (q.to_string(), r))
            .collect();
        // `q`'s singleton chain counts its root entry — the singleton class
        // object — toward [`CHAIN_LIMIT`] (rigor-rs#637). The root is NOT
        // pre-seeded into `seen`: entries intern PER SIDE, so a self-extend
        // (`extend Comparable`, `Integer.extend(Integer)`) inserts
        // `instance_lin(q)`'s head — a SECOND, instance-side entry of `q` —
        // and the walk must descend `q`'s instance closure from it. Seeding
        // by name made the self-extend edge hit the dedup and the walk could
        // never truncate at all (rigor-rs#667). The `+ 1` below is the
        // root's own entry; every reached name counts once, `q` included.
        let mut seen: HashSet<String> = HashSet::new();
        while let Some((from, raw)) = queue.pop() {
            if mixin_marker(&raw) {
                continue;
            }
            // The reference's resolver answers an RBS-known constant too
            // (`each_mixin_chain` yields `instance_lin(name)`): a mixin the
            // project never declares still contributes its own entry plus
            // its receiver-form includes — `Integer.extend(Integer)`'s
            // self-edge resolves to Integer itself.
            let m = match self.resolve_override_ancestor(&from, &raw) {
                Some(m) => m,
                None => {
                    let name = raw.strip_prefix("::").unwrap_or(&raw);
                    let rbs_known = core.knows_qualified_class(name)
                        || (!name.contains("::") && core.knows_toplevel_class(name));
                    if rbs_known {
                        name.to_string()
                    } else {
                        continue;
                    }
                }
            };
            if !seen.insert(m.clone()) {
                continue;
            }
            if seen.len() + 1 > CHAIN_LIMIT {
                return true;
            }
            queue.extend(self.instance_mixin_edges(&m));
        }
        false
    }

    /// The reference's `unnamed_instance_mixin?` (resolution_chain.rb's
    /// `:include_hook` mark, issue #2994): whether a module no table names
    /// may sit on `q`'s instance side and so run its `included` /
    /// `prepended` hook with `q` as `base`, extending the class object with
    /// anything. Two arms: `q`'s own instance side lists the UNNAMED marker
    /// (an include argument that names no module — `include(*MODS)`,
    /// `include helper`, `include nil`; a WILDCARD alone is order-only and
    /// opens nothing), or a module `q` includes (resolved) does — "a hook's
    /// `base.include(*MODS)`; that module's own `include(*MODS)` is read so
    /// too". `discovered_includes`' names are the port's
    /// [`SourceIndex::instance_mixin_edges`] minus the markers. (rigor-rs#666)
    fn unnamed_instance_mixin(&self, q: &str) -> bool {
        if self
            .ancestry
            .include_listed
            .get(q)
            .is_some_and(|l| l.iter().any(|r| *r == MIXIN_UNNAMED))
        {
            return true;
        }
        self.instance_mixin_edges(q)
            .into_iter()
            .filter(|(_, raw)| !mixin_marker(raw))
            .filter_map(|(from, raw)| self.resolve_override_ancestor(&from, &raw))
            .any(|m| {
                self.ancestry
                    .include_listed
                    .get(&m)
                    .is_some_and(|l| l.iter().any(|r| *r == MIXIN_UNNAMED))
            })
    }

    /// `SingletonHookDecline.entry_hook_capable?` for an entry written `raw`
    /// from `from`: a declared project module by [`Self::hook_capable`], an
    /// undeclared one when no candidate is a class RBS knows.
    fn entry_hook_capable(&self, core: &CoreIndex, from: &str, raw: &str) -> bool {
        match self.resolve_override_ancestor(from, raw) {
            Some(q) => self.hook_capable(&q),
            None => !rbs_knows_candidate(core, from, raw),
        }
    }

    /// Upstream v0.4.6 (#2094, `RbsReceiverSurface.open_extend?`) — `owner`
    /// extends a module whose surface is open (hook-capable, or one neither
    /// RBS nor the project declares), or its singleton chain was cut. The
    /// singleton chain's level 0 starts with `owner`'s own singleton entry,
    /// then the instance chains of the modules it extends (their own
    /// include/prepend closure), plus the modules its instance mixins' hooks
    /// extend it with; every one of those entries is tested
    /// (`entry_hook_capable?`), not only the direct `extend` spellings
    /// (rigor-rs#1294).
    fn open_extend(&self, core: &CoreIndex, owner: &str) -> bool {
        if self.singleton_truncated(core, owner) || self.hook_capable(owner) {
            return true;
        }
        let mut queue: Vec<(String, String)> = self
            .singleton_raws(owner)
            .into_iter()
            .filter(|r| !mixin_marker(r))
            .map(|raw| (owner.to_string(), raw))
            .collect();
        for (m, raw) in self.singleton_hook_targets(owner) {
            if !mixin_marker(&raw) {
                queue.push((m, raw));
            }
        }
        let mut seen: HashSet<String> = [owner.to_string()].into_iter().collect();
        while let Some((from, raw)) = queue.pop() {
            if self.entry_hook_capable(core, &from, &raw) {
                return true;
            }
            let Some(q) = self.resolve_override_ancestor(&from, &raw) else {
                continue;
            };
            if !self.known_user(&q) || !seen.insert(q.clone()) {
                continue;
            }
            if seen.len() > CHAIN_LIMIT {
                return true;
            }
            for (from2, raw2) in self.instance_mixin_edges(&q) {
                if !mixin_marker(&raw2) {
                    queue.push((from2, raw2));
                }
            }
            if let Some(sup) = self.project_superclass(&q) {
                if seen.insert(sup.clone()) {
                    queue.push((q.clone(), sup));
                }
            }
        }
        false
    }

    /// Whether a lexical candidate is still a project entry on the
    /// reference's `ResolutionChain` (`known_user_class?`): a known user (a
    /// superclass, method, visibility or include row), a `def` node, a
    /// discovered/macro method key, or an include edge under it.
    fn candidate_project_entry(&self, cand: &str) -> bool {
        self.known_user(cand)
            || self.ancestry.def_owners.contains(cand)
            || self.discovered_methods.contains_key(cand)
            || self.ancestry.include_listed.contains_key(cand)
    }

    /// `external_may_answer?` for an entry written `raw` from `from`: an
    /// external no project class resolves to still answers through any
    /// candidate's RBS method table, macro-named slot, or open surface
    /// (`open_extend?`: a project module's hook evidence, a concern, or an
    /// extended module closure — a module declared only in project `sig/`
    /// keeps its `def Q.included` hook evidence here). A candidate that is
    /// still a project entry (`candidate_project_entry`: a project-`sig/`-only
    /// module with its own `def`s or a `define_method`) is read like the
    /// project-entry branch — RBS-known answers only from the discovered/core
    /// method tables, otherwise from its instance records, macros and open
    /// hook — but without `chain_answers?`'s `method_missing` check or a walk
    /// of the entry's own include edges. Only an external no candidate
    /// declares is opaque under `open`. Shared by the instance and singleton
    /// mixin walks.
    fn external_may_answer(&self, core: &CoreIndex, from: &str, raw: &str, method: &str, open: bool) -> bool {
        if external_may_define(core, from, raw, method, true) {
            return true;
        }
        let candidates = self.lexical_candidates(from, raw);
        let answers = |c: &str| {
            if self.candidate_project_entry(c) {
                if rbs_known_candidate(core, c) {
                    self.discovered_methods.get(c).is_some_and(|m| m.contains(method))
                        || core.qualified_class_has_method(c, method)
                } else {
                    self.instance_records(c, method)
                        || self.macro_named(c, method)
                        || (open && (self.hook_capable(c) || self.open_extend(core, c)))
                }
            } else {
                self.macro_named(c, method) || (open && self.open_extend(core, c))
            }
        };
        if candidates.iter().any(|c| answers(c)) {
            return true;
        }
        open
            && !candidates
                .iter()
                .any(|c| self.discovered_classes.contains(c) || rbs_known_candidate(core, c))
    }

    /// Upstream v0.4.6 (#2269 / #2094, `RbsReceiverSurface.singleton_mixin_may_answer?`)
    /// — whether a singleton-side mixin of the class object `class_name` or
    /// of an RBS superclass may answer `method`: the side carries a wildcard
    /// (an unrecordable spelling, e.g. `IO.singleton_class.send(:define_method,
    /// …)`, which silences `File.zzz`) outside `Object` / `Kernel` /
    /// `BasicObject`, its chain was cut, or an extended module defines the
    /// name, macro-names it, or is open, or a module of its include/prepend
    /// closure (level 0 of the reference's singleton chain) may answer.
    /// A pure SILENCER.
    pub fn core_singleton_mixin_may_answer(&self, core: &CoreIndex, class_name: &str, method: &str) -> bool {
        rbs_ancestors(core, class_name)
            .iter()
            .filter(|a| a.as_str() == class_name || !core.is_module(a))
            .any(|n| {
                let open = !OBJECT_ROOTS.contains(&n.as_str());
                let raws = self.singleton_raws(n);
                // The reference's `:include_hook` mark (`singleton_mixins` →
                // `unnamed_instance_mixin?`, #2994): a mixin no name spells on
                // the class's own instance side (`include(*MODS)`,
                // `include helper`, `include nil`) — or on an included module's
                // — may run its `included` hook on the class and extend the
                // class object with anything, so the singleton surface opens.
                // The mark carries UNNAMED_LIST, so `wildcard_mixin?` answers
                // on it under the same `open_mixins` gate.
                if self.singleton_truncated(core, n)
                    || (open
                        && (raws.iter().any(|r| mixin_marker(r))
                            || self.unnamed_instance_mixin(n)))
                {
                    return true;
                }
                raws.iter().filter(|r| !mixin_marker(r)).any(|raw| {
                    self.singleton_raw_answers(core, n, raw, method, open)
                })
                    // The reference's `include_hook_edges` (#2975/#1592/
                    // #3005): the modules the hooks of `n`'s instance
                    // mixins extend it with — a hook's `base.extend(X)`,
                    // a concern's `Owner::ClassMethods`, an
                    // `included do; def self.x` block's `Owner::<hook>`
                    // — answer as an extended module does, resolved
                    // against the MIXIN's nesting; the WILDCARD is the
                    // open hook (an extend the census could not place),
                    // which silences every name under the same `open`
                    // gate.
                    || self.singleton_hook_targets(n).into_iter().any(|(m, raw)| {
                        (open && mixin_marker(&raw))
                            || (!mixin_marker(&raw)
                                && self.singleton_raw_answers(core, &m, &raw, method, open))
                    })
            })
    }

    /// Whether `q` or a module in its instance include/prepend closure lists
    /// the wildcard/unnamed mixin mark — the marks the reference's singleton
    /// chain absorbs from the extended module's instance chain
    /// (`chain.wildcard_mixin?`, rigor-rs#1294).
    fn instance_closure_wildcard(&self, q: &str) -> bool {
        let mut queue: Vec<(String, String)> = self.instance_mixin_edges(q);
        let mut seen: HashSet<String> = [q.to_string()].into_iter().collect();
        if self.ancestry.wildcard_include(q) || self.unnamed_instance_mixin(q) {
            return true;
        }
        while let Some((from, raw)) = queue.pop() {
            if mixin_marker(&raw) {
                return true;
            }
            let Some(p) = self.resolve_override_ancestor(&from, &raw) else {
                continue;
            };
            if !seen.insert(p.clone()) {
                continue;
            }
            if seen.len() > CHAIN_LIMIT {
                return true;
            }
            if self.ancestry.wildcard_include(&p) || self.unnamed_instance_mixin(&p) {
                return true;
            }
            queue.extend(self.instance_mixin_edges(&p));
        }
        false
    }

    /// One singleton-side mixin entry (the class's own `extend` raw or a
    /// hook-extended module): [`Self::core_singleton_mixin_may_answer`]'s
    /// per-raw arm, extracted so the hook edges reuse it with the MIXIN as
    /// the resolution base — the level-0 closure read, the `known_user`
    /// instance-surface read, and the external fallback for a spelling
    /// that resolves to nothing.
    fn singleton_raw_answers(
        &self,
        core: &CoreIndex,
        from: &str,
        raw: &str,
        method: &str,
        open: bool,
    ) -> bool {
        // v0.4.6 review: level 0 of the reference's singleton
        // chain holds the extended module's own include/prepend
        // closure too (`module Ext; include Inner`), read as the
        // instance-side closure is. A union, so a superset.
        if let Some(q) = self.resolve_override_ancestor(from, raw) {
            // The reference's singleton chain draws the extended module's
            // instance chain, so a wildcard/unnamed include anywhere in that
            // closure makes `chain.wildcard_mixin?` true and opens the
            // singleton surface under `open_mixins` (rigor-rs#1294).
            if open && self.instance_closure_wildcard(&q) {
                return true;
            }
            if q != from && self.mixin_closure_may_answer(core, &q, method, open, false) {
                return true;
            }
        }
        match self.resolve_override_ancestor(from, raw) {
            Some(q) if self.known_user(&q) => {
                if q == from {
                    return false;
                }
                let rbs_known = core.knows_qualified_class(&q)
                    || (!q.contains("::") && core.knows_toplevel_class(&q));
                if rbs_known {
                    self.discovered_methods.get(&q).is_some_and(|m| m.contains(method))
                        || core.qualified_class_has_method(&q, method)
                } else {
                    self.instance_records(&q, method)
                        || self.macro_named(&q, method)
                        || (open && (self.hook_capable(&q) || self.open_extend(core, &q)))
                }
            }
            _ => self.external_may_answer(core, from, raw, method, open),
        }
    }

    /// The reference's `include_hook_edges` (resolution_chain.rb, #2975):
    /// `(mixin, target)` for each module the hooks of `class_name`'s
    /// RESOLVED instance mixins extend it with, as written — an
    /// `included`/`prepended` hook's `base.extend(X)`, a concern's
    /// `ClassMethods` (its `append_features` const_get), an
    /// `included do; def self.x` block's `<included>` segment. A mixin the
    /// census cannot name never reaches a hook edge (its own unknown-mixin
    /// silence covers the row).
    fn singleton_hook_targets(&self, class_name: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen_mixins: HashSet<String> = HashSet::new();
        for (from, raw) in self.ordered_instance_mixin_edges(class_name) {
            if mixin_marker(&raw) {
                continue;
            }
            let Some(m) = self.resolve_override_ancestor(&from, &raw) else {
                continue;
            };
            let (included, prepended) = self.hook_edge_kinds(class_name, &raw);
            self.collect_hook_targets_recursive(
                &m,
                included,
                prepended,
                &mut out,
                &mut seen_mixins,
            );
        }
        out
    }

    fn collect_hook_targets_recursive(
        &self,
        mixin: &str,
        included: bool,
        prepended: bool,
        out: &mut Vec<(String, String)>,
        seen: &mut HashSet<String>,
    ) {
        if !seen.insert(mixin.to_string()) {
            return;
        }
        self.collect_hook_targets(mixin, included, prepended, out);
        if self.is_concern(mixin) {
            for (_, dep_raw) in self.ordered_instance_mixin_edges(mixin) {
                if mixin_marker(&dep_raw) {
                    continue;
                }
                let Some(dep) = self.resolve_override_ancestor(mixin, &dep_raw) else {
                    continue;
                };
                if self.is_concern(&dep) {
                    self.collect_hook_targets_recursive(
                        &dep, included, prepended, out, seen,
                    );
                }
            }
        }
    }

    fn is_concern(&self, q: &str) -> bool {
        self.override_classes.get(q).is_some_and(|e| {
            e.extends
                .iter()
                .any(|x| x.strip_prefix("::").unwrap_or(x) == CONCERN)
        })
    }

    /// `const_get_target(mixin, raw)` for an ActiveSupport::Concern's
    /// `ClassMethods`: a project module on `mixin`'s instance chain (or
    /// `mixin` itself) spelling `Owner::Raw`, else a project top-level `Raw`
    /// — never a lexical namespace of the mixin (`A::M` does not reach
    /// `A::ClassMethods`).
    fn const_get_target(&self, mixin: &str, raw: &str) -> Option<String> {
        let mut owners: Vec<String> = vec![mixin.to_string()];
        if let Some(chain) = self.instance_chain(mixin) {
            for entry in &chain.entries {
                if let ChainEntry::Project(name) = entry {
                    if !owners.contains(name) {
                        owners.push(name.clone());
                    }
                }
            }
        }
        for owner in owners {
            let candidate = format!("{owner}::{raw}");
            if self.known_user(&candidate) {
                return Some(candidate);
            }
        }
        self.known_user(raw).then(|| raw.to_string())
    }

    fn collect_hook_targets(
        &self,
        mixin: &str,
        included: bool,
        prepended: bool,
        out: &mut Vec<(String, String)>,
    ) {
        let Some(targets) = self.ancestry.hook_extends.get(mixin) else {
            return;
        };
        let mut blocks: Vec<(String, String)> = Vec::new();
        let mut named: Vec<(String, String)> = Vec::new();
        let mut const_get: Vec<(String, String)> = Vec::new();
        for (kind, t) in targets {
            let applies = match kind {
                HookExtendKind::Included => included,
                HookExtendKind::Prepended => prepended,
                HookExtendKind::ConstGet => true,
            };
            if !applies {
                continue;
            }
            if *kind == HookExtendKind::ConstGet {
                if let Some(found) = self.const_get_target(mixin, t) {
                    let raw = if found.starts_with("::") {
                        found
                    } else {
                        format!("::{found}")
                    };
                    const_get.push((mixin.to_string(), raw));
                }
                continue;
            }
            // The reference's `hook_target_pair`: a constant written in the
            // mixin's body looks up `Mixin::Raw` first (the mixin is the
            // innermost cref), then falls back to the spelling; `<included>`
            // hook blocks resolve the same way to `Mixin::<included>`.
            let own = (!t.starts_with("::")).then(|| format!("{mixin}::{t}"));
            let resolved = own
                .filter(|own| self.known_user(own))
                .unwrap_or_else(|| t.clone());
            let pair = (mixin.to_string(), resolved);
            if t == "<included>" || t == "<prepended>" {
                blocks.push(pair);
            } else {
                named.push(pair);
            }
        }
        // The reference's `hook_targets` puts hook-block modules first, then
        // named modules, then the concern's `ClassMethods` const_get.
        out.extend(blocks);
        out.extend(named);
        out.extend(const_get);
    }

    /// The hooks an instance-side edge of `owner` to `raw` runs: `included`
    /// for an `include`, `prepended` for a `prepend`, read from the census's
    /// written mixin edges (the reference's `discovered_includes` /
    /// `discovered_prepends`). Falls back to the direct `includes` list when
    /// the census recorded no named edge.
    ///
    /// The reference's `each_hooked_mixin` runs `:included` only when
    /// `includes.count(raw) > prepends.count(raw)`. Prepended names also sit
    /// in `discovered_includes` (a set, uniq'd per file and across the fold)
    /// while `discovered_prepends` keeps every prepend statement, so any
    /// prepend edge naming `raw` makes the count test false: a module both
    /// included and prepended runs only `:prepended` (#1283).
    fn hook_edge_kinds(&self, owner: &str, raw: &str) -> (bool, bool) {
        let mut included = false;
        let mut prepended = false;
        for (prepend, names) in self.ancestry.written.get(owner).into_iter().flatten() {
            if names.iter().any(|n| n == raw) {
                if *prepend {
                    prepended = true;
                } else {
                    included = true;
                }
            }
        }
        if prepended {
            return (false, true);
        }
        if !included
            && self
                .override_classes
                .get(owner)
                .is_some_and(|e| e.includes.iter().any(|r| r == raw))
        {
            included = true;
        }
        (included, false)
    }

    /// Upstream v0.4.5 (#2086 / issue #1722, `RbsReceiverSurface.ancestor_may_answer?`)
    /// — whether the project may answer `method` on an instance of the RBS
    /// class `class_name` through one of its RBS ancestors: a `method_missing`
    /// on the ancestor, or a project mixin of it (`Integer.include(Ext)`
    /// wherever written, `module Comparable; include Ext`). A pure SILENCER.
    ///
    /// Upstream #2792 (`RbsReceiverSurface.rbs_missing_hook?`): a
    /// `method_missing` the RBS itself declares on the class or an ancestor
    /// answers too — `Nokogiri::XML::Builder`, `Delegator` — except the
    /// universal one on `Object` / `Kernel` / `BasicObject`, which raises
    /// `NoMethodError` and opens nothing.
    pub fn core_ancestor_may_answer(&self, core: &CoreIndex, class_name: &str, method: &str) -> bool {
        rbs_ancestors(core, class_name).iter().any(|a| {
            self.instance_records(a, MISSING_HOOK)
                || (!OBJECT_ROOTS.contains(&a.as_str()) && core.instance_declared_own(a, MISSING_HOOK))
                || self.mixin_closure_may_answer(core, a, method, !OBJECT_ROOTS.contains(&a.as_str()), false)
        })
    }

    /// rigor-rs#288: `ancestry_declares_method?` asked of the RBS ancestors
    /// of an RBS class — whether the project's OWN declaration of `method`
    /// on one of them (`module Kernel; def spni`, `module Comparable; def
    /// spni`, `module Digest; class Base; def spni`) reaches an instance of
    /// `class_name`. The reference's `ResolutionChain` holds those
    /// ancestors as entries and finds the def; the port's
    /// `project_declares_method_through_ancestors` walks PROJECT ancestry
    /// only, so a bundled receiver never reached it. `file` keeps
    /// [`Self::project_declares_method`]'s per-file contract: a cross-file
    /// `def` on an RBS-declared ancestor stays the ADR-17 monkey-patch
    /// report (probed: it fires on both engines). The class itself is the
    /// caller's own `project_declares_method` question and is skipped. A
    /// pure SILENCER.
    pub fn rbs_ancestor_declares_method(
        &self,
        core: &CoreIndex,
        file: Option<&rigor_parse::FileKey>,
        class_name: &str,
        method: &str,
    ) -> bool {
        rbs_ancestors(core, class_name)
            .iter()
            .filter(|a| a.as_str() != class_name)
            .any(|a| self.project_declares_method(file, a, method))
    }

    /// Whether `owner` carries either mark the singleton-side open-names
    /// reader accepts: the sideless Forwardable mark or the singleton twin.
    fn singleton_open_marked(&self, owner: &str) -> bool {
        self.ancestry.open_names.contains(&(owner.to_string(), OpenNamesMark::Open))
            || self
                .ancestry
                .open_names
                .contains(&(owner.to_string(), OpenNamesMark::Singleton))
    }

    /// rigor-rs#813 — `open_names_through_ancestors?(scope, class_name,
    /// :singleton)`: whether a class on `class_name`'s singleton chain
    /// carries a sideless or singleton open-names mark. The walk is a union,
    /// not a first-definer read, so mixin order cannot change the answer:
    /// the class and its written singleton superclasses are singleton
    /// levels; each extended or hook-extended module is expanded through its
    /// INSTANCE chain (the entries a singleton chain draws for `extend M`).
    /// As in the reference, the mark kind is the QUERY's side, not the
    /// entry's expansion side — a module's `define_singleton_method(computed)`
    /// mark therefore silences `C.typo` when `C` extends that module, while
    /// its instance-side `define_method(computed)` mark does not.
    ///
    /// This deliberately does not append the RBS superclass chain: the
    /// reference's source `ResolutionChain` follows only superclasses the
    /// project wrote. Probes at the pin: a computed
    /// `define_singleton_method` in reopened `Numeric` does not silence
    /// `Integer.zzz`, while one on `Integer` or on a module in its project
    /// extend closure does. Exhaustion reads open, the safe side for a pure
    /// silencer.
    pub fn singleton_open_names_through_ancestors(&self, class_name: &str) -> bool {
        // `(name, singleton_level)`: singleton levels follow the written
        // superclass as singleton levels; modules reached through an extend
        // expand as instance chains (`false`). The pair is the reference's
        // per-side entry identity for both reachability and the walk budget.
        let mut queue = vec![(class_name.to_string(), true)];
        let mut seen: HashSet<(String, bool)> = HashSet::new();
        while let Some((name, singleton_level)) = queue.pop() {
            if !seen.insert((name.clone(), singleton_level)) {
                continue;
            }
            if seen.len() > CHAIN_LIMIT {
                return true;
            }
            if self.singleton_open_marked(&name) {
                return true;
            }
            if singleton_level {
                for raw in self.singleton_raws(&name) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(q) = self.resolve_override_ancestor(&name, &raw) {
                        queue.push((q, false));
                    }
                }
                for (mixin, raw) in self.singleton_hook_targets(&name) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(q) = self.resolve_override_ancestor(&mixin, &raw) {
                        queue.push((q, false));
                    }
                }
                if let Some(sup) = self.project_superclass(&name) {
                    queue.push((sup, true));
                }
            } else {
                for (from, raw) in self.instance_mixin_edges(&name) {
                    if mixin_marker(&raw) {
                        continue;
                    }
                    if let Some(q) = self.resolve_override_ancestor(&from, &raw) {
                        queue.push((q, false));
                    }
                }
                if let Some(sup) = self.project_superclass(&name) {
                    queue.push((sup, false));
                }
            }
        }
        false
    }

    /// `source_declared_method?` + `ancestry_declares_method?` for the
    /// `:singleton` kind (`discovered_method_through_ancestors?` on the
    /// singleton ResolutionChain, external entries skipped): whether a
    /// project `def` may declare `method` on `class_name`'s class object —
    /// its own `def self.x` / `def C.x` / `class << …` leaves, the INSTANCE
    /// defs of the modules its singleton side `extend`s (`kind_for`), then
    /// the written superclass's singleton, recursively. Walk exhaustion
    /// answers `true`, `chain.truncated?`'s suppression: "not declared" is
    /// unproven, so the may-answer side wins. (rigor-rs#666)
    ///
    /// The own-entry read is SINGLETON-kind-precise: an INSTANCE `def` on
    /// the class (`class Integer; def q`) must NOT silence `Integer.q` — the
    /// reference fires `for singleton(Integer)` there. `singleton_methods`
    /// (the `record_def_method` existence table) covers every def-bearing
    /// position, `definers` the fold-side `def self.x` / `class <<` sites.
    pub fn singleton_def_may_be_declared(&self, class_name: &str, method: &str) -> bool {
        let mut current = class_name.to_string();
        let mut seen: HashSet<String> = HashSet::new();
        while seen.insert(current.clone()) {
            if seen.len() > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return true;
            }
            if self
                .singleton_methods
                .get(&current)
                .is_some_and(|m| m.contains(method))
                || self.owner_defines(&current, method, DefKind::Singleton)
            {
                return true;
            }
            // A module on the singleton chain answers with its INSTANCE defs
            // (the reference's `kind_for(:singleton) == :instance`), read with
            // `core_singleton_mixin_may_answer`'s `instance_records` surface
            // so an `attr_*` / `define_method` / `possible` def counts too.
            // The SELF-edge counts (`Math.extend(Math)`, `extend self`): the
            // reference's `discovered_method_through_ancestors?` chain holds
            // the extended module as an entry even when it is the receiver
            // itself, and that entry answers with its instance defs — no
            // `entry.name != name` exclusion exists on the declared side
            // (that guard is `extends_answer?`'s, the MAY-ANSWER arm).
            let mixin_defines = self
                .singleton_raws(&current)
                .iter()
                .filter(|r| !mixin_marker(r))
                .filter_map(|raw| self.resolve_override_ancestor(&current, raw))
                .any(|q| self.instance_closure_records(&q, method));
            if mixin_defines {
                return true;
            }
            // The hook-extended modules of `current`'s instance side answer
            // with their INSTANCE defs too (the reference's singleton chain
            // holds the hook's modules as entries, `include_hook_edges`,
            // #2975): a resolved target — a hook's `base.extend(CM)`, a
            // concern's `ClassMethods`, an `included do` block's `<hook>`
            // — is a project module like any other; an unresolved one stays
            // the may-answer side's external.
            let hook_defines = self
                .singleton_hook_targets(&current)
                .into_iter()
                .filter(|(_, raw)| !mixin_marker(raw))
                .filter_map(|(m, raw)| self.resolve_override_ancestor(&m, &raw))
                .any(|q| self.instance_closure_records(&q, method));
            if hook_defines {
                return true;
            }
            match self.project_superclass(&current) {
                Some(sup) => current = sup,
                None => return false,
            }
        }
        false
    }

    /// `unknown_mixin_includer?`'s singleton half (the `includes.any?` line,
    /// read BEFORE the `kind == :singleton` early-return): an
    /// `include`/`prepend` operand on `class_name`'s instance side — every
    /// spelling the census holds, direct body statements, conditional ones,
    /// receiver-form ones — that names a module NO side declares opens the
    /// class object's surface too (`class Integer; include NonexistentMod`
    /// and a conditional `if x; include Foo; end` keep `Integer.zzz`
    /// silent). The markers are excluded: the reference reads
    /// `discovered_includes`, which no taint enters, and the UNNAMED taint
    /// reaches the singleton side through
    /// [`SourceIndex::core_singleton_mixin_may_answer`]'s
    /// [`SourceIndex::unnamed_instance_mixin`] arm instead. (rigor-rs#666)
    pub fn singleton_unknown_mixin(&self, core: &CoreIndex, class_name: &str) -> bool {
        self.instance_mixin_edges(class_name)
            .into_iter()
            .filter(|(_, raw)| !mixin_marker(raw))
            .any(|(from, raw)| !self.known_mixin(core, &from, &raw))
    }

    /// `known_mixin?`: the constant `raw` written on `from`'s instance edge
    /// resolves to a project class or module (lexically, `discovered_classes`
    /// included) or to an RBS class — the reference's
    /// `ancestor_name_candidates` walk answered the same way.
    fn known_mixin(&self, core: &CoreIndex, from: &str, raw: &str) -> bool {
        if self.resolve_override_ancestor(from, raw).is_some() {
            return true;
        }
        let raw = raw.strip_prefix("::").unwrap_or(raw);
        let segments: Vec<&str> = from.split("::").collect();
        (0..segments.len()).rev().any(|i| {
            let cand = if i == 0 {
                raw.to_string()
            } else {
                format!("{}::{}", segments[..i].join("::"), raw)
            };
            self.discovered_classes.contains(&cand)
                || core.knows_qualified_class(&cand)
                || (!cand.contains("::") && core.knows_toplevel_class(&cand))
        })
    }

    /// Upstream v0.4.5 (#2086, `RbsReceiverSurface.singleton_hook?`) — whether
    /// the class object `class_name` may reach a project `method_missing`: a
    /// `def self.method_missing` on the class or an RBS ancestor, or an
    /// instance `method_missing` on `Class`, `Module`, `Object`, `Kernel` or
    /// `BasicObject` (or a project module mixed into one). A superset: every
    /// RBS ancestor's singleton side is read, modules included.
    pub fn core_singleton_hook(&self, core: &CoreIndex, class_name: &str) -> bool {
        rbs_ancestors(core, class_name)
            .iter()
            .any(|a| {
                self.owner_defines(a, MISSING_HOOK, DefKind::Singleton)
                    || self.extends_instance_method_missing(a)
            })
            || CLASS_OBJECT_INSTANCE_ROOTS.iter().any(|r| {
                self.instance_records(r, MISSING_HOOK)
                    || self.mixin_closure_may_answer(core, r, MISSING_HOOK, false, true)
            })
    }

    /// upstream #2438 — `open_source_class?` (the source half of
    /// `open_project_singleton?`): whether `name`'s singleton surface may
    /// hold methods its declarations do not show. A class is OPEN when,
    /// for itself or a project class up its superclass chain:
    ///   * no `class`/`module` body exists inside `paths:` at all — a
    ///     `sig/`-only name, a synthesized namespace prefix (`class Foo::Bar`
    ///     names `Foo` without a body — [`Self::knows_discovered_decl`]
    ///     answers `false`), or a meta-new write the chain cannot model a
    ///     superclass for (`Foo = Struct.new(...)` — the reference's
    ///     `chain.opaque_tail?`), or
    ///   * a `def` records an `inherited`, `included`, `extended`,
    ///     `prepended`, `method_missing` or `respond_to_missing?` hook on
    ///     either method side (`OPENING_HOOKS`), or
    ///   * an `extend` adds a singleton-side mixin entry (`singleton_raws`
    ///     — any spelling, the wildcard markers included), or
    ///   * a written superclass reaches no project class — an external
    ///     superclass edge; `Object`/`BasicObject` (`CLOSED_ROOTS`) are the
    ///     closed roots the chain ends on, or
    ///   * the member-less project declaration's own written superclass —
    ///     consulted when the source chain wrote none (`open_tail?`) —
    ///     names no project class.
    ///
    /// An instance-side `include`/`prepend` never opens it (they add
    /// instance methods only), and a chain walk past [`CHAIN_LIMIT`] reads
    /// open, mirroring `truncated?`.
    ///
    /// Reached only for project-sig classes whose receiver still minted
    /// `Type::Singleton` — today a source `class`/`module` decl shadows
    /// `singleton_for_name` (the mint reads `Instance`/`Dynamic`), so the
    /// deeper arms sit dormant until that divergence closes; the
    /// `knows_discovered_*` half carries the live verdicts.
    pub fn open_source_class(&self, name: &str, index: &CoreIndex) -> bool {
        if !self.knows_discovered_class(name) || !self.knows_discovered_decl(name) {
            return true;
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut last: Option<String> = None;
        let mut current = Some(name.to_string());
        while let Some(c) = current {
            if !seen.insert(c.clone()) {
                break;
            }
            if seen.len() > CHAIN_LIMIT {
                return true;
            }
            for hook in OPENING_HOOKS {
                if self.project_declares_method(None, &c, hook)
                    || self.owner_defines(&c, hook, DefKind::Instance)
                    || self.owner_defines(&c, hook, DefKind::Singleton)
                {
                    return true;
                }
            }
            if !self.singleton_raws(&c).is_empty() {
                return true;
            }
            last = Some(c.clone());
            current = match self.override_classes.get(&c).and_then(|e| e.superclass.as_ref()) {
                Some(raw) => {
                    let stripped = raw.strip_prefix("::").unwrap_or(raw);
                    if CLOSED_ROOTS.contains(&stripped) {
                        None
                    } else {
                        match self.resolve_override_ancestor(&c, raw) {
                            Some(q) => Some(q),
                            // The written superclass reaches no project
                            // class — an external superclass edge leaves
                            // the singleton surface open.
                            None => return true,
                        }
                    }
                }
                None => None,
            };
        }
        // `open_tail?` — the member-less project declaration's own written
        // superclass of the LAST chain class, consulted when the source
        // wrote none: not a project class means the class's singleton side
        // keeps answering through whatever that name resolves to at
        // runtime.
        if let Some(last) = last {
            if let Some(sup) = index.memberless_project_superclass(&last) {
                let stripped = sup.strip_prefix("::").unwrap_or(sup);
                if !CLOSED_ROOTS.contains(&stripped) && !self.knows_discovered_class(stripped) {
                    return true;
                }
            }
        }
        false
    }

    /// #3887 `BotProposalGuard#overridden?`: whether the analysed project
    /// overrides `class_name#method` on `singleton`'s side in the
    /// project-definition census (including `define_method`/`attr_*`/aliases,
    /// prepended modules and a subclass's extended modules). Built once per
    /// run from the project's instance and singleton ancestor chains.
    pub fn bot_guard_overridden(&self, class_name: &str, method: &str, singleton: bool) -> bool {
        self.bot_guard_census().contains(&(class_name.to_string(), method.to_string(), singleton))
    }

    fn bot_guard_census(&self) -> &HashSet<(String, String, bool)> {
        self.bot_guard_overridden.get_or_init(|| self.compute_bot_guard_census())
    }

    fn compute_bot_guard_census(&self) -> HashSet<(String, String, bool)> {
        let mut out: HashSet<(String, String, bool)> = HashSet::new();
        let mut classes: std::collections::BTreeSet<&str> =
            self.override_classes.keys().map(String::as_str).collect();
        for owner in self.discovered_methods.keys().chain(self.singleton_methods.keys()) {
            classes.insert(owner.as_str());
        }
        for fd in &self.file_defs {
            for owner in fd.methods.keys() {
                classes.insert(owner.as_str());
            }
        }
        for class in classes {
            if let Some(chain) = self.instance_chain(class) {
                let mut seen: HashSet<String> = HashSet::new();
                for entry in chain.entries {
                    let ChainEntry::Project(owner) = entry else { continue };
                    for name in self.bot_guard_instance_names(&owner) {
                        if !seen.insert(name.clone()) {
                            out.insert((owner.clone(), name, false));
                        }
                    }
                }
            }
            if let Some(chain) = self.singleton_chain(class) {
                let mut seen: HashSet<String> = HashSet::new();
                for entry in &chain.entries {
                    let SingletonEntry::Project { name: owner, side } = entry else { continue };
                    let singleton = matches!(side, SingletonSide::Singleton);
                    let names = if singleton {
                        self.bot_guard_singleton_names(owner)
                    } else {
                        self.bot_guard_instance_names(owner)
                    };
                    for name in names {
                        if !seen.insert(name.clone()) {
                            out.insert((owner.clone(), name, singleton));
                        }
                    }
                }
            }
        }
        out
    }

    fn bot_guard_instance_names(&self, owner: &str) -> Vec<String> {
        let mut names: HashSet<String> = HashSet::new();
        if let Some(entry) = self.override_classes.get(owner) {
            names.extend(entry.methods.iter().cloned());
            names.extend(entry.method_visibilities.keys().cloned());
        }
        if let Some(methods) = self.discovered_methods.get(owner) {
            names.extend(methods.iter().cloned());
        }
        for fd in &self.file_defs {
            if let Some(methods) = fd.methods.get(owner) {
                names.extend(methods.iter().cloned());
            }
        }
        names.into_iter().collect()
    }

    fn bot_guard_singleton_names(&self, owner: &str) -> Vec<String> {
        let mut names: HashSet<String> = HashSet::new();
        if let Some(methods) = self.singleton_methods.get(owner) {
            names.extend(methods.iter().cloned());
        }
        if let Some(methods) = self.module_function_singletons.get(owner) {
            names.extend(methods.iter().cloned());
        }
        // A bare `module_function` / `extend self` folds the module's own
        // instance `def` nodes onto its singleton table. Upstream
        // `BotProposalGuard#singleton_method_names` rejects a singleton def
        // node equal to an extended module's instance def node, and excludes
        // the copied name from the definer table; only a genuine singleton
        // definition survives. Without this, the self-edge copy shadows the
        // module's own instance row and wrongly marks every `module_function`
        // row overridden.
        if self.singleton_self_edges.contains(owner) {
            let instance_names: HashSet<String> =
                self.bot_guard_instance_names(owner).into_iter().collect();
            names.retain(|name| {
                if !instance_names.contains(name) {
                    return true;
                }
                self.definers
                    .get(&(name.clone(), DefKind::Singleton))
                    .is_some_and(|owners| owners.iter().any(|o| o == owner))
            });
        }
        names.into_iter().collect()
    }

    /// Upstream v0.4.5 (#2086, `RbsReceiverSurface.subclass_may_define?`) —
    /// whether a project subclass of `class_name`, at any depth, defines
    /// `method` (through its own ancestry) or a `method_missing`. A parent is
    /// read as written and resolved the way the class header resolves it:
    /// the first project class the spelling can denote, else the top-level
    /// name.
    pub fn project_subclass_may_define(&self, class_name: &str, method: &str) -> bool {
        let mut children: HashMap<String, Vec<&str>> = HashMap::new();
        for (child, entry) in &self.override_classes {
            let Some(raw) = entry.superclass.as_deref() else { continue };
            let raw = raw.strip_prefix("::").unwrap_or(raw);
            let segments: Vec<&str> = child.split("::").collect();
            let parent = (0..segments.len())
                .rev()
                .map(|i| {
                    if i == 0 {
                        raw.to_string()
                    } else {
                        format!("{}::{}", segments[..i].join("::"), raw)
                    }
                })
                .find(|c| self.known_user(c))
                .unwrap_or_else(|| raw.to_string());
            children.entry(parent).or_default().push(child.as_str());
        }
        let mut queue: Vec<&str> = children.get(class_name).cloned().unwrap_or_default();
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some(sub) = queue.pop() {
            if !seen.insert(sub) {
                continue;
            }
            if self.instance_records(sub, method)
                || self.instance_records(sub, MISSING_HOOK)
                || self.project_declares_method_through_ancestors(None, sub, method)
            {
                return true;
            }
            queue.extend(children.get(sub).into_iter().flatten().copied());
        }
        false
    }
}
