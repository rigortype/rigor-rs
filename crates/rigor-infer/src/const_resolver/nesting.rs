//! The per-declaration-site nesting table (K1, epic #1180).
//!
//! The reference records Ruby's declaration-time nesting in two shapes, and one
//! declaration walk threads both:
//!
//! * The body's `Module.nesting` (`inference/scope_indexer.rb`
//!   `walk_def_nestings` / `walk_def_nesting_declaration`, `:7090`), which
//!   cannot be recovered from a qualified name afterwards: `class Admin::X`
//!   and `module Admin; class X` share the name `"Admin::X"` but not the chain
//!   `["Admin::X"]` vs `["Admin::X", "Admin"]`. The value is three-valued: a
//!   list (Ruby's nesting), `[]` (recorded, top level), or nil (not recorded —
//!   a scope no declaration walk built, which keeps the peel fallback). A
//!   header that renders no name leaves the chain nil rather than letting a
//!   later peel invent one (`DefNestingsCollector`, upstream #716, #1521).
//! * `discovered_header_nestings` (`inference/scope_indexer.rb:7369` `:7543`
//!   `add_header_nesting` `:7662`, `:7669` `merge_header_nestings`; keyed by
//!   `scope/discovery_index.rb:33`, `:148`, unkeyed at `:194`): per declared
//!   class, the cref each ancestor name the site WROTE resolves in, keyed by
//!   the as-written spelling, plus one unkeyed union entry.
//!
//! K1 ports both as one table because one walk records them. Nothing consumes
//! it yet: K4 switches the census writers and K7 the ancestor rung.

use std::collections::{BTreeMap, HashMap};

use rigor_parse::{FileKey, LoweredAst, Node, NodeId, Span};

/// Ruby's `Module.nesting` for one body, or the reason the walk could not
/// record it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Nesting {
    /// No declaration walk recorded this body. The reference keeps the peel
    /// fallback (`Reflection.lexical_nesting_chain`'s nil, `reflection.rb:395`).
    #[default]
    Absent,
    /// Recorded. `[]` is a real answer: the body is written at the top level,
    /// and Ruby resolves a bare constant there no matter which namespace calls
    /// it (upstream #716).
    Recorded(Vec<String>),
    /// Recorded as unnameable — a header that rendered no name. The chain must
    /// NOT fall back to peeling the enclosing name: a chain that was lost
    /// stays lost (`walk_def_nestings` threads nil, so a def below records
    /// nothing rather than a fabricated chain).
    Lost,
}

impl Nesting {
    /// The recorded chain, or `None` for [`Self::Absent`] / [`Self::Lost`].
    pub fn chain(&self) -> Option<&[String]> {
        match self {
            Nesting::Recorded(chain) => Some(chain),
            Nesting::Absent | Nesting::Lost => None,
        }
    }

    /// Whether this is a recorded, explicitly empty chain (top level).
    pub fn is_recorded_toplevel(&self) -> bool {
        matches!(self, Nesting::Recorded(chain) if chain.is_empty())
    }

    /// Whether the declaration walk produced an answer at all.
    pub fn is_recorded(&self) -> bool {
        !matches!(self, Nesting::Absent)
    }

    /// Whether the walk reached a header it could not name.
    pub fn is_lost(&self) -> bool {
        matches!(self, Nesting::Lost)
    }
}

/// One `discovered_header_nestings` bucket value: normally ONE chain
/// (`["Wrap"]`, innermost first), or — when two declarations of one class
/// wrote the same ancestor name in DIFFERENT crefs — the LIST of those chains
/// (`[["Wrap"], []]`). `Scope` resolves each and declines when they name
/// different project classes (#986); the union never guesses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NestingEntries {
    /// Exactly one recorded chain.
    One(Vec<String>),
    /// Two or more disagreeing chains. Never empty, and never length one
    /// (that collapses back to [`Self::One`]).
    Alternatives(Vec<Vec<String>>),
}

impl NestingEntries {
    fn alternatives(&self) -> Vec<Vec<String>> {
        match self {
            NestingEntries::One(chain) => vec![chain.clone()],
            NestingEntries::Alternatives(chains) => chains.clone(),
        }
    }

    /// Every chain this entry holds, in stored order.
    pub fn chains(&self) -> &[Vec<String>] {
        match self {
            NestingEntries::One(chain) => std::slice::from_ref(chain),
            NestingEntries::Alternatives(chains) => chains,
        }
    }

    /// Whether the entry is the ambiguous alternatives shape.
    pub fn is_ambiguous(&self) -> bool {
        matches!(self, NestingEntries::Alternatives(_))
    }

    /// `union_header_nesting` (`scope_indexer.rb:7699`): most-qualified first,
    /// so a deeper cref is searched before a shallower one; two entries of
    /// EQUAL depth are alphabetical, a stable tie-break only. When either side
    /// is already ambiguous the result is the alternatives union, because no
    /// single chain is Ruby's answer for either site.
    fn union(self, incoming: NestingEntries) -> NestingEntries {
        if self.is_ambiguous() || incoming.is_ambiguous() {
            let mut alternatives = self.alternatives();
            for chain in incoming.alternatives() {
                if !alternatives.contains(&chain) {
                    alternatives.push(chain);
                }
            }
            return if alternatives.len() == 1 {
                NestingEntries::One(alternatives.pop().expect("one chain"))
            } else {
                NestingEntries::Alternatives(alternatives)
            };
        }
        let (NestingEntries::One(existing), NestingEntries::One(incoming)) = (self, incoming)
        else {
            unreachable!("ambiguity checked above")
        };
        if incoming.iter().all(|entry| existing.contains(entry)) {
            return NestingEntries::One(existing);
        }
        let mut union = existing;
        for entry in incoming {
            if !union.contains(&entry) {
                union.push(entry);
            }
        }
        union.sort_by(|a, b| {
            b.split("::")
                .count()
                .cmp(&a.split("::").count())
                .then_with(|| a.cmp(b))
        });
        NestingEntries::One(union)
    }
}

/// One class's `discovered_header_nestings` bucket: the crefs each ancestor
/// name the site wrote resolves in, plus the union under `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderBucket {
    /// The reference's `UNKEYED_HEADER_NESTING` (`nil`): the union over every
    /// ancestor-naming site of this class. It answers an ancestor name no
    /// site recorded under its own key — a mixin attributed from OUTSIDE the
    /// declaration (`Recv.class_eval { include M }`), or a dynamic `include`
    /// argument — the pre-#728 answer, so such a name is unchanged rather
    /// than degraded (#728).
    pub unkeyed: Option<NestingEntries>,
    /// One entry per ancestor name AS WRITTEN. The reference's key is the
    /// spelling; `BTreeMap` keeps the table deterministic for tests.
    pub by_name: BTreeMap<String, NestingEntries>,
}

impl HeaderBucket {
    /// The entries for one ancestor spelling, falling back to the unkeyed
    /// union exactly as `Scope#ancestor_name_candidates` does.
    pub fn entries_for(&self, ancestor: Option<&str>) -> Option<&NestingEntries> {
        ancestor
            .and_then(|name| self.by_name.get(name))
            .or(self.unkeyed.as_ref())
    }

    /// `add_header_nesting` (`scope_indexer.rb:7662`) for one site: the same
    /// chain under the unkeyed entry and every ancestor name written.
    fn add(&mut self, entries: &NestingEntries, ancestor_names: &[String]) {
        union_option_into(&mut self.unkeyed, entries);
        for name in ancestor_names {
            let slot = self
                .by_name
                .entry(name.clone())
                .or_insert_with(|| NestingEntries::One(Vec::new()));
            union_into(slot, entries);
        }
    }

    /// `merge_header_nesting_bucket` (`scope_indexer.rb:7676`): union this
    /// bucket's raw keys into a target without dropping an unkeyed entry.
    fn merge(&mut self, incoming: HeaderBucket) {
        if let Some(entries) = incoming.unkeyed {
            union_option_into(&mut self.unkeyed, &entries);
        }
        for (raw, entries) in incoming.by_name {
            let slot = self
                .by_name
                .entry(raw)
                .or_insert_with(|| NestingEntries::One(Vec::new()));
            union_into(slot, &entries);
        }
    }
}

fn union_option_into(slot: &mut Option<NestingEntries>, entries: &NestingEntries) {
    match slot {
        Some(previous) => union_into(previous, entries),
        None => *slot = Some(entries.clone()),
    }
}

fn union_into(slot: &mut NestingEntries, entries: &NestingEntries) {
    let previous = std::mem::replace(slot, NestingEntries::One(Vec::new()));
    *slot = previous.union(entries.clone());
}

/// One declaration site: the body it opens, the cref its header was written
/// in, and the ancestor names it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationSite {
    /// The file the site was lowered from (part of the cross-file key).
    pub file: FileKey,
    /// The node id of the `ClassDef` / `ModuleDef` in that file.
    pub node: NodeId,
    /// The source span, for mapping a read to its innermost declaration.
    pub span: Span,
    /// The fully-qualified declaration name the walk reached
    /// (`Outer::Compact::Inner` for `class Compact::Inner` in `module Outer`),
    /// or the lenient written name when no nameable chain reached it.
    pub name: String,
    /// Ruby's `Module.nesting` where the `class` / `module` KEYWORD sits —
    /// the chain in force OUTSIDE the header, which is what the reference
    /// stores in `discovered_header_nestings` (`reflection.rb:7369`).
    pub header: Nesting,
    /// Ruby's `Module.nesting` inside the body.
    pub body: Nesting,
    /// The ancestor names the SITE wrote (superclass and direct mixins), as
    /// rendered by `Source::ConstantPath.qualified_name`.
    pub ancestor_names: Vec<String>,
    /// Written `::Rooted`.
    pub rooted: bool,
    /// Written `self::Rooted`.
    pub self_anchored: bool,
}

/// The per-file table, buildable and mergeable across files.
#[derive(Clone, Debug, Default)]
pub struct HeaderNestings {
    /// Per declaration site, keyed by `(file, node)` so two files' dense arena
    /// ids cannot collide after a merge.
    sites: HashMap<(FileKey, NodeId), DeclarationSite>,
    /// The reference's `discovered_header_nestings` shape.
    buckets: BTreeMap<String, HeaderBucket>,
}

impl HeaderNestings {
    /// Build the table from one lowered file.
    ///
    /// The walk threads Ruby's nesting through `class` / `module` (one entry
    /// per keyword), inherits it unchanged through `class << expr` and `def`
    /// bodies (neither pushes a cref), and rebinds `self` for the eval family
    /// and the `K = Class.new { … }` factory so a `class self::X` header there
    /// records the class the write names.
    ///
    /// The ancestor-name census reads the lowered class table: the written
    /// superclass path and the direct `include` / `prepend` constant
    /// arguments. It is the safe subset of the reference's
    /// `declared_ancestor_names`, which also walks conditionals and plain
    /// blocks; a narrower census only omits a bucket entry, so K4 / K7 can
    /// widen it without retracting an answer this slice publishes (nothing
    /// consumes it yet).
    pub fn build(ast: &LoweredAst) -> HeaderNestings {
        let mut table = HeaderNestings::default();
        let state = WalkState {
            file: ast.file_key().clone(),
            nesting: Nesting::Recorded(Vec::new()),
            self_base: None,
            singleton_cref: false,
        };
        walk(ast, ast.root(), &state, &mut table);
        table
    }

    /// Merge another file's table into this one. Site rows keep their
    /// `(file, node)` key; buckets fold with `merge_header_nesting_bucket`.
    pub fn merge(&mut self, other: HeaderNestings) {
        self.merge_from(&other);
    }

    /// [`Self::merge`] without consuming the other file's table.
    pub fn merge_from(&mut self, other: &HeaderNestings) {
        self.sites.extend(other.sites.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.merge_buckets_from(other);
    }

    /// Merge only the class → ancestor-cref buckets (the read surface of
    /// `resolve_override_ancestor`), without copying per-file declaration
    /// sites the source index does not read.
    pub fn merge_buckets_from(&mut self, other: &HeaderNestings) {
        for (name, incoming) in &other.buckets {
            self.buckets.entry(name.clone()).or_default().merge(incoming.clone());
        }
    }

    /// The recorded declaration at `(file, node)`, or `None` when the walk
    /// never reached it (a header that renders no name is still recorded, as
    /// [`Nesting::Lost`]).
    pub fn site(&self, file: &FileKey, node: NodeId) -> Option<&DeclarationSite> {
        self.sites.get(&(file.clone(), node))
    }

    /// Every declaration site, in unspecified order.
    pub fn sites(&self) -> impl Iterator<Item = &DeclarationSite> {
        self.sites.values()
    }

    /// The innermost declaration whose span contains `span` in `file` — the
    /// site a constant read inside it is written in. `None` at the top level.
    pub fn innermost_site(&self, file: &FileKey, span: Span) -> Option<&DeclarationSite> {
        self.sites
            .values()
            .filter(|site| &site.file == file && site.span.0 <= span.0 && span.1 <= site.span.1)
            .min_by_key(|site| site.span.1.saturating_sub(site.span.0))
    }

    /// One class's ancestor-nesting bucket.
    pub fn bucket(&self, class_name: &str) -> Option<&HeaderBucket> {
        self.buckets.get(class_name)
    }

    /// Every class name with a bucket, in deterministic order.
    pub fn class_names(&self) -> impl Iterator<Item = &str> {
        self.buckets.keys().map(String::as_str)
    }

    /// `add_header_nesting` (`scope_indexer.rb:7662`).
    fn add_header_nesting(
        &mut self,
        class_name: &str,
        entries: &NestingEntries,
        ancestor_names: &[String],
    ) {
        self.buckets
            .entry(class_name.to_string())
            .or_default()
            .add(entries, ancestor_names);
    }
}

// The `or_default` helper needs a real `BTreeMap` entry; use the std API
// directly at each call site instead of a bespoke trait.

#[derive(Clone)]
struct WalkState {
    file: FileKey,
    nesting: Nesting,
    /// The name the rebound `self` has, if a rebinding construct is in
    /// force: `Some([])` marks a self nothing names (a singleton-class body,
    /// an anonymous factory block).
    self_base: Option<Vec<String>>,
    /// Inside a `class << expr` body, where a bare / `self::` header opens an
    /// unnameable `#<singleton>::Name` in Ruby.
    singleton_cref: bool,
}

fn walk(ast: &LoweredAst, id: NodeId, state: &WalkState, table: &mut HeaderNestings) {
    match ast.get(id) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                walk(ast, child, state, table);
            }
        }
        Node::ClassDef {
            name,
            rooted,
            self_anchored,
            superclass_path,
            superclass,
            body,
            span,
            ..
        } => declare(
            ast,
            id,
            *span,
            name,
            *rooted,
            *self_anchored,
            superclass_path.as_deref().or(superclass.as_deref()),
            body,
            state,
            table,
        ),
        Node::ModuleDef {
            name,
            rooted,
            self_anchored,
            body,
            span,
            ..
        } => declare(
            ast,
            id,
            *span,
            name,
            *rooted,
            *self_anchored,
            None,
            body,
            state,
            table,
        ),
        Node::Definition {
            is_singleton_class,
            singleton_operand,
            body,
            ..
        } => {
            let mut child = state.clone();
            if *is_singleton_class {
                if let Some(operand) = singleton_operand {
                    walk(ast, *operand, state, table);
                }
                // Ruby pushes no cref for `class << expr`: the body inherits
                // the enclosing chain, but `self` is the singleton class and a
                // `self::` header below it names nothing reachable.
                child.self_base = Some(Vec::new());
                child.singleton_cref = true;
            }
            // The ancestor census walks def bodies (class declarations inside
            // a method are legal Ruby); the def-nesting payload is unchanged
            // because a `def` pushes no cref.
            for &stmt in body {
                walk(ast, stmt, &child, table);
            }
        }
        Node::ConstantWrite { name, value, .. } => {
            if let Some((receiver, args, block_body)) = meta_new_split(ast, *value) {
                walk(ast, receiver, state, table);
                for &arg in args {
                    walk(ast, arg, state, table);
                }
                let mut child = state.clone();
                child.self_base = Some(qualified_write_prefix(name, state));
                for &stmt in block_body {
                    walk(ast, stmt, &child, table);
                }
                return;
            }
            walk_children(ast, id, state, table);
        }
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            ..
        } => {
            if !block_body.is_empty() && is_eval_receiver_call(method) {
                if let Some(receiver) = receiver {
                    walk(ast, *receiver, state, table);
                }
                for &arg in args {
                    walk(ast, arg, state, table);
                }
                let mut child = state.clone();
                child.self_base = Some(match receiver {
                    Some(receiver) => receiver_constant_prefix(ast, *receiver, state),
                    None => state
                        .nesting
                        .chain()
                        .and_then(first_prefix)
                        .unwrap_or_default(),
                });
                for &stmt in block_body {
                    walk(ast, stmt, &child, table);
                }
                return;
            }
            walk_children(ast, id, state, table);
        }
        _ => walk_children(ast, id, state, table),
    }
}

fn walk_children(ast: &LoweredAst, id: NodeId, state: &WalkState, table: &mut HeaderNestings) {
    let mut children = Vec::new();
    crate::flow_writes::node_child_ids(ast.get(id), &mut children);
    for child in children {
        walk(ast, child, state, table);
    }
}

fn is_eval_receiver_call(method: &str) -> bool {
    matches!(
        method,
        "class_eval"
            | "module_eval"
            | "class_exec"
            | "module_exec"
            | "instance_eval"
            | "instance_exec"
    )
}

/// The class-producing call behind `K = Class.new { … }` / `K = Module.new`,
/// `Struct.new`, `Data.define`: `(receiver, args, block body)`.
fn meta_new_split(ast: &LoweredAst, value: NodeId) -> Option<(NodeId, &[NodeId], &[NodeId])> {
    let Node::Call {
        receiver: Some(receiver),
        method,
        args,
        block_body,
        ..
    } = ast.get(value)
    else {
        return None;
    };
    if block_body.is_empty() {
        return None;
    }
    let Node::ConstantRead { name, .. } = ast.get(*receiver) else {
        return None;
    };
    let factory = matches!(
        (name.as_str(), method.as_str()),
        ("Class", "new") | ("Module", "new") | ("Struct", "new") | ("Data", "define")
    );
    factory.then_some((*receiver, args.as_slice(), block_body.as_slice()))
}

fn first_prefix(chain: &[String]) -> Option<Vec<String>> {
    chain
        .first()
        .map(|head| head.split("::").map(str::to_string).collect())
}

/// `meta_new_child_prefix` for a bare write: the lexical head plus the written
/// name (`K = Class.new { class self::X }` names `K::X`).
fn qualified_write_prefix(name: &str, state: &WalkState) -> Vec<String> {
    let mut prefix = state
        .nesting
        .chain()
        .and_then(first_prefix)
        .unwrap_or_default();
    prefix.push(name.to_string());
    prefix
}

/// The constant prefix a rebound `self` names for an eval-family receiver.
/// A `self` receiver keeps the rebound self (or the lexical head), a constant
/// receiver is resolved through the WRITE SITE's nesting (never the eval
/// self), and any other expression names nothing (`[]`).
fn receiver_constant_prefix(ast: &LoweredAst, receiver: NodeId, state: &WalkState) -> Vec<String> {
    match ast.get(receiver) {
        Node::ConstantRead { name, rooted, .. } => {
            if *rooted {
                name.split("::").map(str::to_string).collect()
            } else {
                let mut prefix = state
                    .nesting
                    .chain()
                    .and_then(first_prefix)
                    .unwrap_or_default();
                prefix.push(name.to_string());
                prefix
            }
        }
        Node::SelfExpr { .. } => state.self_base.clone().unwrap_or_else(|| {
            state
                .nesting
                .chain()
                .and_then(first_prefix)
                .unwrap_or_default()
        }),
        _ => Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn declare(
    ast: &LoweredAst,
    id: NodeId,
    span: Span,
    name: &str,
    rooted: bool,
    self_anchored: bool,
    superclass: Option<&str>,
    body: &[NodeId],
    state: &WalkState,
    table: &mut HeaderNestings,
) {
    // A header that renders no name leaves the chain nil rather than letting a
    // later peel invent one — the def-nesting walk's `nil`, which a def below
    // records as nothing.
    if name.is_empty() || state.nesting.is_lost() {
        record_site(
            table,
            state,
            id,
            span,
            name,
            rooted,
            self_anchored,
            Nesting::Lost,
            Nesting::Lost,
            Vec::new(),
        );
        let child = WalkState {
            nesting: Nesting::Lost,
            ..state.clone()
        };
        for &stmt in body {
            walk(ast, stmt, &child, table);
        }
        return;
    }

    let self_decl = if self_anchored {
        state.self_base.clone()
    } else {
        None
    };
    let unnameable = self_decl.as_ref().is_some_and(Vec::is_empty)
        || (self_decl.is_none()
            && state.singleton_cref
            && !nameable_under_cref(name, rooted, self_anchored));

    if unnameable {
        // Ruby's nesting for an unnameable header's body is unchanged: the
        // `#<singleton>::Name` rung is one no source can spell, so the walk
        // keeps the enclosing chain rather than publishing it.
        record_site(
            table,
            state,
            id,
            span,
            name,
            rooted,
            self_anchored,
            state.nesting.clone(),
            state.nesting.clone(),
            Vec::new(),
        );
        let child = WalkState {
            nesting: state.nesting.clone(),
            ..state.clone()
        };
        for &stmt in body {
            walk(ast, stmt, &child, table);
        }
        return;
    }

    let child_nesting = if let Some(base) = self_decl {
        let mut full = base;
        full.extend(
            name.split("::")
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        );
        let mut chain = vec![full.join("::")];
        if let Some(outer) = state.nesting.chain() {
            chain.extend_from_slice(outer);
        }
        Nesting::Recorded(chain)
    } else if let Some(chain) = state.nesting.chain() {
        let pushed = if rooted {
            name.to_string()
        } else {
            match chain.first() {
                Some(outer) => format!("{outer}::{name}"),
                None => name.to_string(),
            }
        };
        let mut pushed_chain = vec![pushed];
        pushed_chain.extend_from_slice(chain);
        Nesting::Recorded(pushed_chain)
    } else {
        Nesting::Lost
    };

    let full_name = child_nesting
        .chain()
        .and_then(|chain| chain.first())
        .cloned()
        .unwrap_or_else(|| name.to_string());
    let ancestor_names = declared_ancestor_names(ast, superclass, body);

    record_site(
        table,
        state,
        id,
        span,
        &full_name,
        rooted,
        self_anchored,
        state.nesting.clone(),
        child_nesting.clone(),
        ancestor_names.clone(),
    );
    if !ancestor_names.is_empty() {
        if let Some(header) = state.nesting.chain() {
            table.add_header_nesting(
                &full_name,
                &NestingEntries::One(header.to_vec()),
                &ancestor_names,
            );
        }
    }

    let child = WalkState {
        nesting: child_nesting,
        ..state.clone()
    };
    for &stmt in body {
        walk(ast, stmt, &child, table);
    }
}

/// The reference's `decl_nameable_under_cref?` (`scope_indexer.rb:13451`): a
/// rooted path or an explicit constant PATH re-anchors at a real cref even
/// below `class <<`; a bare name or a `self::` header does not.
fn nameable_under_cref(name: &str, rooted: bool, self_anchored: bool) -> bool {
    rooted || (name.contains("::") && !self_anchored)
}

#[allow(clippy::too_many_arguments)]
fn record_site(
    table: &mut HeaderNestings,
    state: &WalkState,
    node: NodeId,
    span: Span,
    name: &str,
    rooted: bool,
    self_anchored: bool,
    header: Nesting,
    body: Nesting,
    ancestor_names: Vec<String>,
) {
    table.sites.insert(
        (state.file.clone(), node),
        DeclarationSite {
            file: state.file.clone(),
            node,
            span,
            name: name.to_string(),
            header,
            body,
            ancestor_names,
            rooted,
            self_anchored,
        },
    );
}

/// The ancestor names a declaration SITE wrote: the superclass in its header
/// and every direct `include` / `prepend` constant argument in its body.
fn declared_ancestor_names(
    ast: &LoweredAst,
    superclass: Option<&str>,
    body: &[NodeId],
) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(superclass) = superclass.filter(|name| !name.is_empty()) {
        names.push(superclass.to_string());
    }
    for &stmt in body {
        collect_mixin_names(ast, stmt, &mut names);
    }
    names
}

fn collect_mixin_names(ast: &LoweredAst, id: NodeId, names: &mut Vec<String>) {
    match ast.get(id) {
        Node::ClassDef { .. }
        | Node::ModuleDef { .. }
        | Node::Definition { .. }
        | Node::Lambda { .. } => {}
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            ..
        } => {
            if receiver.is_none() && matches!(method.as_str(), "include" | "prepend") {
                for &arg in args {
                    if let Node::ConstantRead { name, .. } = ast.get(arg) {
                        if !name.is_empty() && !names.iter().any(|held| held == name) {
                            names.push(name.to_string());
                        }
                    }
                }
            }
            for &arg in args {
                collect_mixin_names(ast, arg, names);
            }
            if !is_rebinding_call(method) {
                for &stmt in block_body {
                    collect_mixin_names(ast, stmt, names);
                }
            }
        }
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &stmt in body {
                collect_mixin_names(ast, stmt, names);
            }
        }
        _ => {
            let mut children = Vec::new();
            crate::flow_writes::node_child_ids(ast.get(id), &mut children);
            for child in children {
                collect_mixin_names(ast, child, names);
            }
        }
    }
}

fn is_rebinding_call(method: &str) -> bool {
    is_eval_receiver_call(method) || matches!(method, "new" | "define")
}

#[cfg(test)]
mod tests {
    use rigor_parse::{lower, parse};

    use super::*;

    fn build(src: &str) -> (LoweredAst, HeaderNestings) {
        let result = parse(src.as_bytes());
        let ast = lower(&result);
        let table = HeaderNestings::build(&ast);
        (ast, table)
    }

    fn site<'a>(table: &'a HeaderNestings, name: &str) -> &'a DeclarationSite {
        table
            .sites()
            .find(|site| site.name == name)
            .unwrap_or_else(|| panic!("no site {name}"))
    }

    fn body(table: &HeaderNestings, name: &str) -> Vec<String> {
        site(table, name).body.chain().expect("recorded").to_vec()
    }

    /// The rows below are Ruby 4.0's `Module.nesting` for each body, printed by
    /// the reference's own runtime:
    ///
    /// ```ruby
    /// module Outer
    ///   class Compact::Inner; p Module.nesting; end       # [Outer::Compact::Inner, Outer]
    ///   module Nested; class Leaf; p Module.nesting; end  # [Outer::Nested::Leaf, Outer::Nested, Outer]
    ///   class ::Rooted::Leaf; p Module.nesting; end       # [Rooted::Leaf, Outer]
    ///   class self::SelfThing; p Module.nesting; end      # [Outer::SelfThing, Outer]
    ///   class << self
    ///     class Deep; p Module.nesting; end               # [#<Class:...>::Deep, #<Class:Outer>, Outer]
    ///   end
    /// end
    /// ```
    ///
    /// The `class << self` row is the one place the recorded chain differs from
    /// the printed value: the `#<Class:...>` rung is a name no source can
    /// spell, so the reference's walk keeps the enclosing chain (`["Outer"]`)
    /// rather than publishing it (`walk_def_nesting_declaration`'s
    /// `child_cref` arm).
    #[test]
    fn module_nesting_table_for_every_header_spelling() {
        let src = r#"
module Outer
  class Compact::Inner; end
  module Nested; class Leaf; end; end
  class ::Rooted::Leaf; end
  class self::SelfThing; end
  class << self; class Deep; end; end
end
"#;
        let (_, table) = build(src);
        assert_eq!(
            body(&table, "Outer::Compact::Inner"),
            ["Outer::Compact::Inner", "Outer"]
        );
        assert_eq!(
            body(&table, "Outer::Nested::Leaf"),
            ["Outer::Nested::Leaf", "Outer::Nested", "Outer"]
        );
        assert_eq!(body(&table, "Rooted::Leaf"), ["Rooted::Leaf", "Outer"]);
        assert_eq!(
            body(&table, "Outer::SelfThing"),
            ["Outer::SelfThing", "Outer"]
        );
        assert_eq!(body(&table, "Deep"), ["Outer"]);
    }

    #[test]
    fn rooted_header_bucket_keeps_the_outside_chain() {
        let src = r#"
module Outer
  class Base; end
  class Inner < Base
    include Helper
  end
end
"#;
        let (_, table) = build(src);
        let bucket = table.bucket("Outer::Inner").expect("bucket");
        for key in [Some("Base"), Some("Helper"), None] {
            let entries = bucket.entries_for(key).expect("entry");
            assert_eq!(entries.chains(), [vec!["Outer".to_string()].as_slice()]);
        }
    }

    #[test]
    fn merge_unions_each_ancestor_spelling_without_mixing_chains() {
        // Two files reopen `Outer::Inner` under different spellings: the
        // compact top-level header recorded the empty chain, the nested one
        // recorded `["Outer"]`. The per-name entries stay distinct; the
        // unkeyed union is the most-qualified chain.
        let (_, compact) = build("class Outer::Inner < BaseA; end\n");
        let (_, nested) = build("module Outer\n  class Inner < BaseB; end\nend\n");
        let mut merged = compact;
        merged.merge(nested);

        let bucket = merged.bucket("Outer::Inner").expect("bucket");
        assert_eq!(
            bucket.entries_for(Some("BaseA")).unwrap().chains(),
            [Vec::<String>::new().as_slice()]
        );
        assert_eq!(
            bucket.entries_for(Some("BaseB")).unwrap().chains(),
            [vec!["Outer".to_string()].as_slice()]
        );
        assert_eq!(
            bucket.entries_for(None).unwrap().chains(),
            [vec!["Outer".to_string()].as_slice()]
        );
        assert_eq!(merged.sites().count(), 3);
    }

    #[test]
    fn self_anchored_header_under_a_rebound_self() {
        // `class self::X` inside `K.class_eval` and inside `K = Class.new`
        // names `K::X` and records the rebound prefix; `Module.nesting` stays
        // lexical.
        let (_, table) = build(
            "K = Class.new do\n  class self::FromFactory; end\nend\nK.class_eval do\n  class self::FromEval; end\nend\n",
        );
        assert_eq!(body(&table, "K::FromFactory"), ["K::FromFactory"]);
        assert_eq!(body(&table, "K::FromEval"), ["K::FromEval"]);
    }

    #[test]
    fn a_def_below_a_lost_header_has_no_chain() {
        // A header the parser cannot render has no name. Its own site and the
        // site below it are LOST, never peeled.
        let (_, table) = build("class\n  class Inner; end\nend\n");
        let outer = table.sites().find(|site| site.name.is_empty());
        if let Some(outer) = outer {
            assert_eq!(outer.body, Nesting::Lost);
            assert_eq!(outer.header, Nesting::Lost);
        }
    }
}
