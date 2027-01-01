//! Per-run **SourceIndex** (ADR-0023 tier-4 in-source typing): the class
//! structure harvested from the lowered AST so `X.new` can be typed as an
//! instance of a project-defined class, and a typo'd method on that instance can
//! be witnessed absent — but ONLY when the receiver's entire superclass chain is
//! known (the zero-false-positive keystone).
//!
//! ## What it holds
//!
//! For every [`Node::ClassDef`]/[`Node::ModuleDef`] in the AST it records the
//! class's **own** instance methods (a reopened class unions methods across its
//! definitions) and its written **superclass** name. Separately it acts as a
//! per-run **instance-class registry**: a name<->[`ClassId`] bijection in a high
//! id range that carries the identity of any class we type an instance of — both
//! source classes and RBS-known classes outside the tiny core nominal surface
//! (e.g. `Pathname`). The registry is needed because `Type::Nominal` only carries
//! a `ClassId`, and the core `CoreIndex` only round-trips ids for `CORE_CLASSES`.
//!
//! ## Class identity carried through the type system
//!
//! A typed instance flows as `Type::Nominal { class: ClassId }` where the
//! `ClassId` is allocated by THIS index in a high range (`>= SOURCE_CLASS_BASE`)
//! that never collides with the core-class ids (which live in `0..CORE_CLASSES`).
//! The index owns the name for that id, so a chained call's receiver resolves
//! back to its class name and the rules layer can decide method existence.
//!
//! ## The conservative gate (do NOT weaken)
//!
//! Method existence over a SOURCE class consults the union of: the class's own
//! methods, the methods of each source superclass up the chain, AND — when the
//! chain reaches an RBS-known class — that class's RBS ancestor chain. Absence is
//! witnessed (the undefined-method rule may fire) ONLY when the receiver's ENTIRE
//! chain is known: every source superclass resolves to a known source/RBS class,
//! terminating in a fully-loaded RBS root (Object/BasicObject). If ANY ancestor
//! is unknown (e.g. `class User < ApplicationRecord` where ApplicationRecord is
//! neither in source nor RBS — the Rails/ActiveRecord metaprogramming case), the
//! chain is INCOMPLETE ⇒ assume present ⇒ stay silent. This is what keeps real
//! Rails models false-positive-free. For an RBS-only instance class (e.g.
//! `Pathname`) existence defers entirely to RBS's own conservative gate.
//!
//! [`ClassId`]: rigor_types::ClassId
//! [`Node::ClassDef`]: rigor_parse::Node::ClassDef
//! [`Node::ModuleDef`]: rigor_parse::Node::ModuleDef

mod method_returns;
mod registry;
mod constants;
mod literal_fold;
mod def_attribution;
mod override_index;
mod refinement_reach;
mod cruby_definers;
mod refine_walk;
mod resolution_chain;
mod class_mixed;
mod ruby_library_roots;
mod pre_eval;
pub(crate) use resolution_chain::{AncestryIndex, ConstantScopeWorlds};
mod harvest;

use std::collections::{HashMap, HashSet};

use rigor_parse::{FileKey, NodeId, Visibility};
use rigor_types::{RangeScalar, Scalar, ShapeKey};
pub(crate) use method_returns::*;
pub(crate) use constants::*;
pub(crate) use literal_fold::*;
pub(crate) use def_attribution::*;
pub use override_index::{lexical_scopes, method_body_spans};
pub use refine_walk::scan_refinements;
#[doc(hidden)]
pub use refine_walk::RefineScan;
#[doc(hidden)]
pub use refinement_reach::UsingExpansion;
pub use pre_eval::{main_self_at, patch_call_for, PatchCall, PreEvalPatches};
pub(crate) use override_index::*;

/// C5 (const-literal harvest): an owned, interner-INDEPENDENT representation of a
/// fully-literal constant RHS, so a `CONST = <literal>` value can be recorded
/// project-wide once and re-interned against each analyzed file's own
/// [`Interner`] at the `ConstantRead` use site (interners are per-file). Mirrors
/// exactly the carriers the Typer builds for the same inline literal so the
/// resulting diagnostic renders identically — a scalar → `Constant`, an array →
/// `Tuple`, a static-keyed hash → `HashShape`, a static range →
/// `Constant<Range>`.
///
/// [`Interner`]: rigor_types::Interner
#[derive(Clone, Debug, PartialEq)]
pub enum ConstLit {
    /// A value-pinned scalar (`42`, `"hi"`, `:sym`, `1.5`, `true`, `nil`).
    Scalar(Scalar),
    /// A per-position array shape (`[:a, :b]`) — every element fully literal.
    Tuple(Vec<ConstLit>),
    /// A per-key hash shape (`{ t: 10 }`) — every key a static scalar, every
    /// value fully literal, last-wins on a duplicate key (mirroring the Typer).
    Hash(Vec<(ShapeKey, ConstLit)>),
    /// A static range literal (`1..1024`, `"a".."z"`, `1..`). Types to
    /// `Constant<Range>` exactly as the reference's `type_of_range` does; a
    /// dynamic or unbuildable range is not harvested here (the typed
    /// in-source table types it as `Nominal[Range, [T]]`).
    Range(RangeScalar),
    /// Slice B: a container LITERAL whose elements are not all literal — a
    /// lambda value, a `ConstantRead`, a splat, a dynamic key, an interpolated
    /// string, a call. Types to a BARE `Nominal[Array]` / `Nominal[Hash]` with
    /// `args: []`, **never with element types**.
    ///
    /// Two facts make this the FP-safe carrier, both probed
    /// (`docs/notes/20260808-partial-constant-harvest-probes.md`):
    ///
    /// * The reference never declines such a constant — it types the hole
    ///   (`->(_){…}` as `Proc`) and keeps a full `HashShape`/`Tuple`. So it
    ///   dispatches at the direct receiver, and the undefined-method lookup is
    ///   class-only: `Nominal[Hash]` and `HashShape{c: Proc}` both resolve
    ///   against `Hash`. Same witnessing set, different rendering.
    /// * A bare nominal is projection-INERT in rigor-rs:
    ///   `fold_tuple_projection` / `fold_hash_shape_projection` match
    ///   `Type::Tuple` / `Type::HashShape` only, and an argument-less generic
    ///   resolves nothing in the RBS tier. Every `[]`/`fetch`/`keys`/`values`/
    ///   block-param projection goes silent while the reference fires — the
    ///   divergence is strictly UNDER-emission.
    ///
    /// Element typing is deliberately out of scope: probe z2 shows the
    /// reference leaves even a harvested-constant element `Dynamic[top]`, so an
    /// element-typed harvest would out-precise the oracle at exactly the
    /// projection sites it declines — an FP generator.
    BareArray,
    /// The `Hash` twin of [`ConstLit::BareArray`].
    BareHash,
    /// A bare or parameterized nominal carrier (`String`, `Array[Dynamic[top]]`)
    /// produced by mutation widening (`census_unpinned_carrier` /
    /// `census_mutated_type`). `args` are the carrier's type arguments.
    Nominal { class: String, args: Vec<ConstLit> },
    /// `Dynamic[top]` (`untyped`) — the gradual arm a widened literal carrier
    /// takes as its type argument.
    Untyped,
    /// A normalized union of literal carriers (`arg | Dynamic[top]`), produced
    /// by the mutation widen's union arms.
    Union(Vec<ConstLit>),
    /// Upstream #540 (`fc3b8b42`) — a `Type::Dynamic(inner)` wrapper around a
    /// literal carrier.
    ///
    /// `LN_SUPPORTED = [true]` with a sibling method writing `LN_SUPPORTED[0] =
    /// false` is only as good as the file's own mutations: reads must not fold
    /// through a shape the program has already outgrown. The reference wraps
    /// such an accumulator entry in `Type::Combinator.dynamic(...)`; the port
    /// carries the wrapper on the harvested VALUE and `Typer::intern_const_lit`
    /// turns it into `Type::Dynamic(inner)`. The wrapper can be nested (a
    /// per-element widen wraps only the reached element, and a whole-name widen
    /// floors a tuple to `Dynamic[Array[untyped]]`) and is never applied twice
    /// to the same carrier (`changed` returns nil when equal).
    Widened(Box<ConstLit>),
}

/// The first [`ClassId`] handed out by the per-run registry. Chosen well above
/// the fixed core-class id space (`CORE_CLASSES`, currently 9 entries) so a
/// registered instance's nominal id can never be mistaken for a core class by
/// `CoreIndex::class_name_for_id`. A million-id gap is ample headroom.
///
/// [`ClassId`]: rigor_types::ClassId
pub const SOURCE_CLASS_BASE: u32 = 1_000_000;

/// ADR-35 slice 1: the visited-node cap on the override-visibility ancestor
/// walk ([`SourceIndex::nearest_ancestor_defining`]). Matches the reference's
/// `OVERRIDE_ANCESTOR_WALK_LIMIT`. Past it the walk declines (a missed witness,
/// never a false positive) rather than risk a runaway on a pathological graph.
pub const OVERRIDE_ANCESTOR_WALK_LIMIT: usize = 100;

/// The method KIND an interprocedural literal-tail fold is keyed on: an ordinary
/// instance `def` vs a singleton `def self.x` (`module_function` / `class << self`
/// out of scope). The two live in SEPARATE tables — a `Foo.read_only?` singleton
/// call never resolves an instance `read_only?` and vice versa (reference
/// `discovered_def_nodes` vs `discovered_singleton_def_nodes`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DefKind {
    Instance,
    Singleton,
}

/// One (re)definition site of a method whose interprocedural literal-tail return
/// we may fold: the CAPTURED tail expression ([`FoldTail`]) and whether the body
/// contains any explicit `return` (a decline gate — we read only the tail).
/// Collected per `(qualified owner, method, kind)` so reopens are joined (all
/// sites must agree on the folded literal, else decline).
///
/// **Issue #113 — this used to carry `ast_idx: usize`, a POSITION IN THE MERGED
/// SLICE.** That made a [`Harvest`] meaningful only for the exact
/// `&[(Harvest, &LoweredAst)]` the merge was handed — the last member of the
/// identity-hazard family #102/#103 retired. The site now borrows the mini-tree
/// the harvest already owns, so the fold needs no `&[&LoweredAst]` at all and a
/// harvest is self-contained for Pass 4b.
#[derive(Clone, Copy)]
pub(crate) struct FoldSite<'a> {
    tail: &'a FoldTail,
    has_explicit_return: bool,
    arity: (usize, usize),
    /// Index of the declaring file in the merge's `files` slice.
    file: usize,
    from_singleton_class: bool,
    /// N9 inline-RBS decline (issue #1465): this site carries an inline
    /// annotation (or lives in a class-level annotated class), so its
    /// body-derived return is declined and it still wins the def slot.
    inline_rbs_declined: bool,
}

/// The merged def table Pass 4b folds: `(qualified owner, method, kind) -> every
/// (re)definition site`, borrowing each site's mini-tree from its [`Harvest`].
type FoldDefs<'a> = HashMap<(String, String, DefKind), Vec<FoldSite<'a>>>;

/// Per-class structure harvested from source: own instance methods + superclass.
#[derive(Default, Clone)]
struct SourceClass {
    /// Instance method names defined directly in the class body, unioned across
    /// every (re)definition of the class.
    methods: HashSet<String>,
    /// The written superclass name (last path component), if any. `None` means
    /// no `< X` clause was written ⇒ the implicit super is `Object` (a fully
    /// loaded RBS root), so a no-super source class HAS a complete chain.
    superclass: Option<String>,
}

/// ADR-35 slice 1: per-class override data keyed by FULLY LEXICALLY-QUALIFIED
/// name (`IssuableFinder::Params`, not the collapsed `Params` the bare
/// [`SourceClass`] map uses). Lexical qualification is the zero-FP keystone for
/// `def.override-visibility-reduced`: distinct namespaced classes/modules that
/// share a last component (`Groups::Params`, `Integrations::Params`,
/// `IssuableFinder::Params`) must NOT merge into one ancestor — collapsing them
/// invented phantom overrides (the gitlab-foss FP cluster). The ancestor walk
/// resolves `include` / `superclass` names against the subclass's lexical
/// nesting and matches ONLY a precisely-qualified project class.
#[derive(Default, Clone)]
struct OverrideClass {
    /// Fully-qualified superclass NAME as WRITTEN (`< Foo::Bar` keeps `Foo::Bar`;
    /// `< Bar` keeps `Bar`), resolved against lexical nesting at walk time.
    superclass: Option<String>,
    /// `include` / `prepend` names as WRITTEN, in source order.
    includes: Vec<String>,
    /// `extend` names as WRITTEN, in source order — the reference folds each
    /// into the class's OWN singleton surface, so they join the singleton
    /// ancestor walk (never the instance one).
    extends: Vec<String>,
    /// The discovered instance-method VISIBILITY table: the slots a `def`
    /// wrote (a re-mark alone never makes a definer), holding the last value
    /// written. Read a visibility through [`SourceIndex::method_visibility`],
    /// which answers from `file_visibilities`.
    method_visibilities: HashMap<String, Visibility>,
    /// Per slot, each file's own final value, in merge order. The reference
    /// keeps ONE table per file, where a later reopening's write wins (issue
    /// #473: `class B; def foo; end; end` then `class B; private def foo;
    /// end; end` reads `private`). Two files that disagree leave the answer
    /// to load order and to the file being checked (probed at v0.4.7: either
    /// order can fire or stay silent), so the port reads the slot as unknown.
    file_visibilities: HashMap<String, Vec<(usize, Visibility)>>,
    /// Instance-method names defined directly (any visibility) — the existence
    /// set the walk stops on. Mirrors `SourceClass::methods` but lexically keyed.
    methods: HashSet<String>,
    /// Whether the FIRST declaration of this qualified name was a `module`.
    /// First-write-wins like `superclass` (Ruby raises on a class/module
    /// mismatch, so a reopen can never legally disagree). Read ONLY by
    /// [`SourceIndex::namespace_children`] — the completion-side kind icon —
    /// never by a rule, a predicate, or the typer.
    is_module: bool,
    /// The `refine(T) { def … }` blocks of every declaration, appended across
    /// reopenings. Read only by [`SourceIndex::refined_names_in_effect`]'s
    /// silencer (no positive inference reads it).
    refines: Vec<Refinement>,
}

/// The memoised singleton-chain table: `(root class/module, hooks_first)` to
/// its lazily built chain. See the `singleton_chains` field.
type SingletonChainCache = std::sync::OnceLock<
    std::sync::Mutex<
        std::collections::HashMap<
            (String, bool),
            Option<std::sync::Arc<resolution_chain::SingletonChain>>,
        >,
    >,
>;

/// One harvested constant value: `(defining namespace segments, the
/// [`FileKey`] of the ASSIGNING file, the value)`. The file key is slice A's
/// per-file consumption gate; see [`SourceIndex::literal_constant`].
///
/// **The middle field is a PATH-derived key (issue #102), not a counter.** It
/// used to be `LoweredAst::file_id`, an in-memory process-global counter — which
/// made "the same file" mean "the same `lower()` call", so a RE-lowering of the
/// same bytes mis-gated: the LSP's hover lowered the buffer afresh against a
/// cached index built from the worker's lowering and the fold declined
/// (`FOO : 5` → `FOO : Dynamic[top]`), and a persisted harvest would have had to
/// re-stamp the field or silently answer at the wrong file (#92 §5). A
/// [`FileKey::Path`] is stable across lowerings, threads and processes, so
/// neither hazard survives. It is still stamped at MERGE time from the paired
/// `&LoweredAst` rather than carried inside a [`Harvest`] — the harvest stays a
/// pure function of `(AST, CoreIndex)` — but a future persisted harvest may now
/// carry the key verbatim.
type HarvestedConst = (Vec<String>, FileKey, ConstLit);

/// One source class/module (re)definition, harvested from a single file's AST in
/// `ast.iter()` order. Replayed through [`SourceIndex::add_source`] at merge, so
/// the slice order IS the first-`Some`-wins superclass order and the registration
/// (⇒ [`ClassId`]) order.
///
/// [`ClassId`]: rigor_types::ClassId
struct HarvestedClass {
    name: String,
    superclass: Option<String>,
    methods: Vec<String>,
}

/// One lexically-qualified override-class (re)definition, harvested from a single
/// file's AST in `collect_override_classes` walk order. Replayed through
/// [`SourceIndex::ingest_override_class`] at merge: the slice order IS the
/// first-write-wins visibility order and the `includes` append order, and BOTH
/// reach diagnostics (issue #92 §3.2) — the merge must never sort it.
pub(crate) struct HarvestedOverrideClass {
    qualified: String,
    /// The declaration's OWN namespace as a `Module.nesting` chain — the
    /// enclosing scopes' as-written names plus this declaration name's
    /// leading segments (empty for a top-level `class A`). Used by the
    /// C1 `nested_constant_namespaces` table instead of re-splitting
    /// `qualified`: `class Float::Sub; class K` gives `K` the namespace
    // `["Float::Sub"]`, which `split("::")` on the qualified name
    /// cannot distinguish from `module Float; class Sub; class K` —
    /// the two nest differently in Ruby (rigor-rs#878 review).
    decl_ns: Vec<String>,
    superclass: Option<String>,
    methods: Vec<String>,
    method_visibilities: Vec<(String, Visibility)>,
    /// The body's re-marks of names it does not record
    /// (`ClassDef::visibility_remarks`), applied before `method_visibilities`.
    visibility_remarks: Vec<(String, Visibility)>,
    includes: Vec<String>,
    /// `extend`-ed module names as WRITTEN — see [`OverrideClass::extends`].
    extends: Vec<String>,
    /// Whether the declaration was a `module` (vs a `class`). Recorded ONLY so
    /// [`SourceIndex::namespace_children`] can render the same class-vs-module
    /// kind [`CoreIndex::namespace_children`] does for the RBS surface; no rule
    /// and no typing path reads it, so it cannot move a diagnostic.
    ///
    /// [`CoreIndex::namespace_children`]: rigor_index::CoreIndex::namespace_children
    is_module: bool,
    /// The module body's `refine(T) { def … }` blocks — see
    /// [`OverrideClass::refines`].
    refines: Vec<Refinement>,
}

/// One `refine(T) { … }` block of a project module (upstream #1836's
/// refinement-table rows, kind-less): the target constant as WRITTEN (`None`
/// for a target that is not a plain constant — the reference's
/// class-wildcard row, which reaches every receiver — e.g.
/// `refine(C.singleton_class)`, or a `refine` in a `def M.x` /
/// `define_singleton_method` context where the census charges the module
/// but cannot name the target, upstream's targets-wildcard row) and every
/// method name the walk can prove the block defines. `names_wildcard`
/// marks a row whose names the census could not read (a non-`def`
/// statement it does not classify, or the whole `*` row of a deferred
/// `refine`): the owner counts as refining every name its target reaches
/// (rigor-rs#446).
#[derive(Clone, Debug, Default)]
pub struct Refinement {
    pub target: Option<String>,
    pub names: Vec<String>,
    pub names_wildcard: bool,
}

/// One QUALIFIED constant name written by a single file, in walk order, with the
/// value of that file's FIRST write and how many times THAT FILE writes the name.
///
/// The count (not a bool) is what makes the per-file harvest reproduce C5's
/// project-wide single-assignment gate exactly: today's `lit_multi` is tripped by
/// a second write anywhere — including a second write inside the SAME file — so
/// the merge declines iff Σ counts ≥ 2.
pub(crate) struct HarvestedConstWrite {
    qualified: String,
    namespace: Vec<String>,
    /// The harvested value of this file's FIRST write (`None` ⇒ not fully
    /// literal). A repeat write never re-harvests, exactly as before.
    lit: Option<ConstLit>,
    /// rigor-rs#910: the RHS node of EVERY `=` write of this qualified name
    /// in this file, in walk order — the reference's `in_source_constants`
    /// accumulator unions `type_of` over each rvalue, so the typed rung
    /// needs all of them where the literal harvest took only the first.
    values: Vec<NodeId>,
    /// rigor-rs#910: this file's mutation census
    /// ([`constant_mutations`]) for the qualified constant — the
    /// `widen_mutated_constants` whole-name floor and element paths the typed
    /// rung applies to the unioned answer (`X = Object.new; X << 1` is silent
    /// in the oracle; `S[0] << "b"` widens only element 0).
    mutation: ConstMutationInfo,
    writes: usize,
}

/// rigor-rs#910 — one file's `=` writes of a qualified constant name, kept
/// for the in-source RHS-typing rung: the RHS node of every write (the
/// reference unions `body_scope.type_of` over each), the write's defining
/// namespace chain (the consult is lexical, like C5's), the assigning
/// [`FileKey`] (the reference's `in_source_constants` table is rebuilt per
/// file), and the file's own mutation census (whole-name and per-element).
#[derive(Clone)]
pub(crate) struct TypedConstWrite {
    pub qualified: String,
    pub namespace: Vec<String>,
    pub file: FileKey,
    pub values: Vec<NodeId>,
    pub mutation: ConstMutationInfo,
}

/// One project `def` site whose interprocedural literal-tail return may fold,
/// harvested from a single file in walk order.
///
/// **Issue #113: `tail` is an OWNED mini-tree, not a `NodeId` into this file's
/// AST.** It carries exactly what the pre-capture `fold_expr` could have reached
/// from this def's tail and nothing else, so the merge's Pass 4b needs no AST and
/// no slice position (see [`FoldTail`] and [`FoldSite`]).
pub(crate) struct HarvestedFoldDef {
    owner: String,
    method: String,
    kind: DefKind,
    tail: FoldTail,
    has_explicit_return: bool,
    /// Accepted positional-arg count range `[min, max]` (`usize::MAX` =
    /// unbounded — rest/kwrest) from `param_shape`. A bare call binds the
    /// toplevel def only inside it (`format("%d", 2)` vs `def format(x)`
    /// stays on `Kernel#format`, rigor-rs#462).
    arity: (usize, usize),
    /// The site's parameter list, for rigor-rs#202's explicit-receiver
    /// binding test ([`crate::dead::call_binds_param_shape`]).
    params: rigor_parse::ParamShape,
    /// Whether the site was written inside a `class << ...` body (the
    /// reference files those as possible/contested rather than a plain
    /// same-file redefinition).
    from_singleton_class: bool,
    /// N9 inline-RBS decline (issue #1465): the `def` carries an inline
    /// annotation (or lives in a class-level annotated class), so this site
    /// must poison its key instead of disappearing from the fold table.
    inline_rbs_declined: bool,
}

/// One file's slice of the def-attribution tables — the reference's per-file
/// `file_methods` overlay plus the `Object`-owner names a bare call resolves.
/// [`SourceIndex`] keeps these index-aligned with the merge's `files` order
/// and the rules pass the analyzed file's position in.
#[derive(Clone, Debug, Default)]
pub struct FileDefs {
    /// Instance-kind method names this file's own defs and macros bind on
    /// `Object` — the per-file half of `call.unresolved-toplevel`'s
    /// `Object`-reopen suppression. (`source_declared_method?` reads
    /// `Object` through the per-file overlay too, so `Object.class_eval
    /// { def m }` resolves `m` ONLY in the file that declares it.)
    pub toplevel: HashSet<String>,
    /// Qualified owner -> instance-kind method names this file declares
    /// (defs AND call-introduced) — the reference's per-file
    /// `file_methods` deep-merged over the def-stripped cross-file seed.
    pub methods: HashMap<String, HashSet<String>>,
}

/// **Issue #92** — ONE FILE's contribution to a project [`SourceIndex`], computed
/// from that file's AST and the FROZEN [`CoreIndex`] alone. A harvest never reads
/// another file's state, so [`SourceIndex::harvest`] is embarrassingly parallel
/// (the CLI runs it inside stage 1's rayon closure, beside parse+lower); the
/// cross-file joins all live in the serial, deterministic
/// [`SourceIndex::merge`].
///
/// ```text
/// build_project(asts, core) ≡ merge(asts.map(|a| (harvest(a, core), a)), core)
/// ```
///
/// bit-identical, which the `probes_s92` equivalence tests pin field by field.
///
/// The fields split by MERGE DISCIPLINE, and the split is load-bearing:
///
/// * **Pure unions** (`toplevel_defs`, `discovered_methods`, `mutated_params`,
///   `constant_write_bare_names`) — commutative + idempotent, mergeable in any
///   order.
/// * **Ordered replay** (`source_classes`, `override_classes`,
///   `rbs_constant_names`, `constant_writes`, `fold_defs`) — first-write-wins /
///   append semantics that REACH DIAGNOSTICS. The merge replays them in the
///   caller's file order (`expand_check_paths_excluding`: each argument's recursive
///   expansion in `Dir.glob` order, arguments concatenated in argument order) and **must
///   never sort**: `rigor check a.rb b.rb` and `rigor check b.rb a.rb` are
///   legitimately different runs today (issue #92 §3.2/§3.5).
///
/// Nothing derived from OTHER files is in here — the literal-constant gates, the
/// declaration-only set, the tier-4b returns, the definers inversion and the
/// interprocedural fold are all computed by the merge.
///
/// [`CoreIndex`]: rigor_index::CoreIndex
#[derive(Default)]
pub struct Harvest {
    // --- pure unions (order-free) ------------------------------------------
    /// Pass 1c: this file's toplevel `def` names ⇒ `toplevel_defs`.
    toplevel_defs: HashSet<String>,
    toplevel_nil_q: bool,
    /// Pass 1d, cross-file half: CALL-INTRODUCED instance-method names per
    /// qualified owner (`define_method`/`attr_*`/module-attr/`alias_method`)
    /// ⇒ `discovered_methods` after the merge's `subtract_def_methods`.
    macro_methods: HashMap<String, HashSet<String>>,
    /// rigor-rs#1325 — qualified owners whose `Struct.new` / `Data.define`
    /// factory declares a closed literal member layout (the reference's
    /// `struct_member_layouts` / `data_member_layouts` tables). Read by
    /// `rbs_instance_answer_for` to decline the `Object` fallback on an
    /// explicit receiver of a member carrier.
    meta_member_layouts: HashSet<String>,
    /// Pass 1d, subtraction set: instance-kind names carrying a `def` node
    /// (incl. `alias`-of-def names) ⇒ the names the merge removes from the
    /// cross-file `discovered_methods` (`subtract_def_methods`: a cross-file
    /// `def` is the ADR-17 monkey-patch case the check surfaces).
    def_names: HashMap<String, HashSet<String>>,
    /// Pass 1d, ADR-17 provenance (rigor-rs#185): owner → instance-kind
    /// name → the 1-based line of the `def` holding this file's slot (the
    /// last writer; a def-backed alias names the `def` it copied) ⇒
    /// index-aligned [`SourceIndex::file_def_sites`].
    def_sites: HashMap<String, HashMap<String, usize>>,
    /// Pass 1d, per-file half: this file's own instance-kind existence
    /// overlay (defs AND macros) plus its `Object`-owner slice — replays
    /// index-aligned into [`SourceIndex::file_defs`].
    file_defs: FileDefs,
    /// Pass 1d, SINGLETON-kind existence table: `def self.x`, `def C.x`,
    /// `class <<` / `instance_eval` defs, and the singleton-side
    /// call-introduced names ⇒ [`SourceIndex::singleton_methods`]
    /// (rigor-rs#666).
    singleton_methods: HashMap<String, HashSet<String>>,
    /// Pass 1d: named `module_function :m` copies ⇒
    /// [`SourceIndex::module_function_singletons`]. The reference writes
    /// these only to its singleton def-node table, not `discovered_methods`.
    module_function_singletons: HashMap<String, HashSet<String>>,
    /// Pass 1d: EVERY method name this file defines in any `def` form —
    /// instance, `def self.x`, and receiver-bearing `def obj.x` — flattened
    /// with no owner. ⇒ `defined_method_names`.
    defined_method_names: HashSet<String>,
    /// #3807 — `(owner, method) -> (instance def count, every def is a
    /// parameterless one-statement ivar reader)`.
    instance_reader_defs: HashMap<(String, String), (usize, bool)>,
    /// Pass 1e: method name -> mutated positional param indices ⇒ per-key union.
    mutated_params: HashMap<String, HashSet<usize>>,
    /// Stage 2b: the BARE name of every constant this file writes ⇒
    /// `project_constant_write_names` (today's set is the bare names of every
    /// qualified write key, i.e. exactly this union).
    constant_write_bare_names: HashSet<String>,
    /// N9 inline-RBS decline (issue #1465): `(owner, member)` pairs whose
    /// source member carries an inline annotation (or lives in a class-level
    /// annotated class/module), so its body-derived contract is declined.
    inline_rbs_declined_members: Vec<(String, String)>,

    // --- ordered replay ----------------------------------------------------
    /// Pass 1, in `ast.iter()` order.
    source_classes: Vec<HarvestedClass>,
    /// Pass 1b, in lexical walk order.
    override_classes: Vec<HarvestedOverrideClass>,
    /// Pass 2: every `ConstantRead` name the FROZEN core knows, in first-
    /// occurrence order, deduplicated (`register` is idempotent — see
    /// [`SourceIndex::register`] — so dropping repeats cannot move an id).
    ///
    /// Pre-filtering against `core` here is legal because the `CoreIndex` is
    /// frozen before any harvest runs (ADR-0028), and today's extra
    /// `!classes.contains_key(name)` term is a no-op: Pass 1 has already
    /// registered every source class by the time Pass 2 runs (issue #92 §2.1).
    rbs_constant_names: Vec<String>,
    /// C5a, in walk order — one entry per distinct qualified name.
    constant_writes: Vec<HarvestedConstWrite>,
    /// `collect_class_decls` (scope_indexer.rb:12850): qualified name of
    /// every nameable class/module declaration and every constant write
    /// whose rvalue is a meta-new factory (`Foo = Struct.new` ⇒ `"Foo"`),
    /// at ANY position — `def`s, blocks, modifiers — including the
    /// `Foo ||= …`/path/`self::` write shapes the lowering drops
    /// (rigor-rs#672).
    discovered_names: Vec<String>,
    /// The `class`/`module` DECLARATION half of [`Self::discovered_names`]
    /// — NO meta-new writes and no `synthesize_namespace_prefixes`
    /// expansion. `resolved_static_constant`'s rooted arm declines a `::C`
    /// operand only when the project literally DECLARES `C` (a
    /// `Foo = Struct.new` write is not a shadow, and `class A::M` must not
    /// shadow a bare `::M`); `knows_class`'s leaf key was both over- and
    /// under-inclusive there (rigor-rs#672 round 6).
    discovered_decls: Vec<String>,
    /// Pass 4a, in walk order.
    fold_defs: Vec<HarvestedFoldDef>,
    /// Every `def` node the reference's `discovered_def_nodes` /
    /// `discovered_singleton_def_nodes` files (`(owner, method, kind)`),
    /// including indirect/conditional defs the direct fold walk skips — the
    /// overridable-method degrade's definer candidates.
    def_node_candidates: Vec<(String, String, DefKind)>,
    /// rigor-rs#446 — the file holds a `refine` in a context the census
    /// could not charge to a module (`refine_walk::scan_refinements`'s
    /// `global_wildcard`) ⇒ [`SourceIndex::refinement_wildcard`].
    targets_wildcard: bool,
    /// The file's declaration-site header nestings
    /// (`const_resolver::HeaderNestings`): the cref each ancestor spelling a
    /// class's site wrote resolves in, used by `resolve_override_ancestor`
    /// (reference `ancestor_name_candidates` / `discovered_header_nestings`).
    header_nestings: crate::const_resolver::HeaderNestings,
}

/// The per-run source-class index + instance-class registry. Built once per file.
#[derive(Default)]
pub struct SourceIndex {
    /// `class name -> source structure` (only for in-source class/module defs).
    classes: HashMap<String, SourceClass>,
    /// Dense list of registered class names in id order; the slice index +
    /// [`SOURCE_CLASS_BASE`] IS the class's [`ClassId`] (reversible). Holds both
    /// source classes and registered RBS-only instance classes.
    ///
    /// [`ClassId`]: rigor_types::ClassId
    names: Vec<String>,
    /// Fast name -> registry position lookup.
    name_to_id: HashMap<String, u32>,
    /// MultiWrite substrate Slice 2: names registered ONLY because an RBS TUPLE
    /// return names them as an element (Pass 2b) — i.e. classes the analyzed
    /// SOURCE never mentions and no source file declares, reachable only THROUGH
    /// a declaration (`Process::Status` via `Process.wait2`). Read by the rules'
    /// qualified-witness gate; see [`Self::is_declaration_only_class`] for why
    /// the distinction is load-bearing.
    declaration_only_classes: HashSet<String>,
    /// ADR-0023 tier-4b: `(class NAME, method NAME) -> inferred CORE class NAME`
    /// (e.g. `("User", "full_name") -> "String"`). Populated in a Pass 3 of
    /// [`build_project`] for direct instance methods whose RETURN (tail)
    /// expression types — under an EMPTY env — to a concrete core/RBS class.
    /// Keyed by NAME (cross-file safe); the value is a core class NAME re-interned
    /// at the call site via [`CoreIndex::class_id`]. A method that fails ANY gate
    /// has NO entry ⇒ the call types Dynamic (silent).
    ///
    /// [`CoreIndex::class_id`]: rigor_index::CoreIndex::class_id
    method_returns: HashMap<(String, String), String>,
    /// ADR-0023 tier-4b call-site PARAMETER BINDING: `(class NAME, method NAME)
    /// -> ParamBoundReturn`. This is the param-DEPENDENT companion to
    /// `method_returns` (which is param-INDEPENDENT). A method qualifies when its
    /// tail is a bare positional-param read, or a no-arg core-method CHAIN whose
    /// root receiver is a bare positional-param read (`def up(x); x.upcase; end`).
    /// The descriptor defers the param's type to the call site: it records WHICH
    /// positional param the chain roots at, and the chain of no-arg core methods
    /// to apply. The call site binds the ARGUMENT's type and re-derives the core
    /// return (see [`SourceIndex::param_bound_return`] + the tier-4b call hook).
    /// Kept SEPARATE from `method_returns`: the param-independent map always wins
    /// when present (it needs no args), and a method may have at most one of the
    /// two (a tail is either param-rooted or not). Same cross-file NAME keying and
    /// the same reopen-disagreement decline apply.
    param_bound_returns: HashMap<(String, String), ParamBoundReturn>,
    /// Per-file declaration header nestings merged project-wide
    /// (reference `discovered_header_nestings`): the cref each class's
    /// ancestor spelling was written in.
    header_nestings: crate::const_resolver::HeaderNestings,
    /// ADR-35 slice 1: the lexically-qualified override index for
    /// `def.override-visibility-reduced` (see [`OverrideClass`]). Keyed by FULL
    /// qualified name to avoid the last-component name-collision merge.
    override_classes: HashMap<String, OverrideClass>,
    /// Upstream v0.4.1 (ADR-119): the merged ancestry facts the
    /// direct-statement harvest cannot vouch for — see [`AncestryIndex`].
    ancestry: AncestryIndex,
    /// Upstream v0.5.1 (#3831): the `:class_mixed` view memo, keyed on the
    /// `CoreIndex` identity (its RBS module surface decides listability).
    class_mixed_view: std::sync::OnceLock<
        std::sync::Mutex<HashMap<usize, std::sync::Arc<class_mixed::ClassMixedView>>>,
    >,
    /// Per-owner `every_name?` memo for the class-mixed mark.
    class_mixed_every: std::sync::OnceLock<std::sync::Mutex<HashMap<String, bool>>>,
    /// #3887 `BotProposalGuard#overridden?` census: `(owner, method,
    /// singleton)` pairs another project definition shadows in some class's
    /// instance or singleton ancestor chain, computed lazily once per run.
    bot_guard_overridden: std::sync::OnceLock<HashSet<(String, String, bool)>>,
    /// PROJECT-WIDE toplevel method names, for `call.unresolved-toplevel` (ref
    /// ADR-34). A name is here iff SOME analyzed file declares it OUTSIDE any
    /// class/module — a toplevel `def foo` (Object private method), or an
    /// in-source reopen of `Object`/`Kernel`/`BasicObject`. The reference resolves
    /// a toplevel call against toplevel defs PROJECT-WIDE in a directory run (a
    /// `def` in file A satisfies a call in file B that `require`s it), so the rule
    /// suppresses on this cross-file set — matching the reference's project-mode
    /// resolution and staying zero-FP on the multi-file corpus.
    /// A project-wide receiver-less toplevel `def nil?` (rigor-rs#1237).
    pub(crate) toplevel_nil_q: bool,
    /// The `nil?` redefiners of [`rigor_parse::AncestryFacts`], unioned over
    /// the files.
    pub(crate) nil_instance_definers: HashSet<String>,
    pub(crate) nil_singleton_defs: HashSet<String>,
    pub(crate) nil_singleton_definers: HashSet<String>,
    pub(crate) self_extends: HashSet<String>,
    /// Owners with a precise reference self-extend edge — a bare
    /// `module_function` / `extend self` reached by the reference's
    /// `walk_class_extends` reading (rigor-rs#1381). Unlike [`Self::self_extends`],
    /// this excludes a call inside an ordinary block / lambda / receiverless
    /// `tap`, so the source-definition guard sees the same singleton methods
    /// the reference's `discovered_methods` extends fold does.
    pub(crate) singleton_self_edges: HashSet<String>,
    toplevel_defs: HashSet<String>,
    /// ADR-0038 interprocedural literal-tail fold: `(qualified owner, method,
    /// kind) -> folded scalar literal`. Populated in Pass 4 of [`build_project`]
    /// for a project method whose whole return provably joins to ONE scalar
    /// `Constant` (`Gitlab::Database.read_only? -> false`, `read_write? =
    /// !read_only? -> true`). The value already has the overridable-method
    /// degrade applied (a `Constant` here is never re-opened by a related
    /// subclass/includer override), so a hit types a `Type::Constant` directly.
    /// A method that fails any fold gate has NO entry ⇒ the call stays Dynamic
    /// (silent). Keyed by NAME (cross-file safe). SEPARATE from `method_returns`
    /// (which widens to Nominal and drops the value pin).
    literal_returns: HashMap<(String, String, DefKind), Scalar>,
    /// The `(owner, method, kind)` -> accepted positional arity range of the
    /// site that supplied the folded value. A literal fold adopts a call only
    /// where that site can bind its arguments (the reference's
    /// `bind_params_from_call_types` declines a missing required argument).
    fold_arities: HashMap<(String, String, DefKind), (usize, usize)>,
    /// The file index of the non-declining site that supplied each folded
    /// value (used to judge later-file possible singleton redefinitions).
    fold_value_files: HashMap<(String, String, DefKind), usize>,
    /// rigor-rs#202: the tier-4b `(class, method)` keys (`method_returns` and
    /// `param_bound_returns`) a RELATED project class or module overrides
    /// (`overridden_in_project`). The reference's `try_user_method_inference`
    /// degrades a value-pinned body return of such a method to `Dynamic[top]`
    /// (`degrade_if_overridable`). The port's tier-4b tables cannot tell a
    /// pinned return from a nominal one (`[1]`, `"x".upcase` and a param-bound
    /// literal argument all pin on the reference), so an explicit-receiver
    /// call declines for every key in this set.
    overridden_instance_returns: HashSet<(String, String)>,
    /// rigor-rs#202: `(qualified owner, method) -> the parameter list of
    /// each instance `def` site` of a class or module. An explicit-receiver
    /// call whose arguments one site cannot bind does not type through the
    /// body on the reference (`bind_params_from_call_types` answers nil),
    /// so tier 4b declines it.
    instance_def_params: HashMap<(String, String), Vec<rigor_parse::ParamShape>>,
    /// #3807 — cross-file instance def count + all-are-bare-ivar-readers flag.
    instance_reader_defs: HashMap<(String, String), (usize, bool)>,
    /// #3807 — project owners declared in more than one file (the reference's
    /// `discovered_class_sources[owner].size > 1` rejection).
    multi_file_declared: HashSet<String>,
    /// #3807 — `(owner, method)` pairs any file introduces as a macro
    /// (`define_method`/`attr_*`/alias/...), which makes the def bucket opaque.
    macro_names: HashSet<(String, String)>,
    /// Positional-arg ranges the `<toplevel>` fold defs of each method name
    /// accept — populated only for the toplevel-owner rows (rigor-rs#462).
    toplevel_def_arities: HashMap<String, Vec<(usize, usize)>>,
    /// ADR-0038 interprocedural literal-tail fold: the inverted `(method, kind)
    /// -> [qualified owners that define it]` index over the project's own `def`
    /// bodies. Drives the overridable-method degrade gate (a value-pinned base
    /// return is unsound to adopt when a RELATED subclass/includer redefines the
    /// method) and the implicit-self ancestor resolution. Mirrors the reference's
    /// `method_definers_index`.
    definers: HashMap<(String, DefKind), Vec<String>>,
    /// C1 (constant-shadow gate): constant names the project defines AT TOPLEVEL
    /// (their fully-qualified name has no `::`). A bare read of such a name is
    /// shadowed by the project definition EVERYWHERE (Ruby: a toplevel constant is
    /// always reachable), so the singleton gate stays suppressed — preserving the
    /// pre-C1 blanket behavior for Rails models (`Group`/`Report`).
    toplevel_constants: HashSet<String>,
    /// C5 (const-literal harvest): `bare CONST NAME -> [(defining namespace,
    /// fully-literal value)]`, for a constant assigned EXACTLY ONCE at its
    /// QUALIFIED name, whose RHS is fully literal, and whose name does NOT also
    /// name a class/module. Consulted by the `ConstantRead` arm BEFORE the
    /// singleton gate — but LEXICALLY, exactly like the C1 shadow gate: the value
    /// applies only at a use site the defining namespace is visible from (Ruby's
    /// lexical constant lookup). This is load-bearing: a concern's
    /// `DAYS_TO_EXPIRE = 7` in `module Expirable` must NOT fold in an including
    /// `class Key` where it is not lexically visible (the reference resolves it
    /// lexically too, so folding it there manufactures an `Integer#days` FP).
    /// PER-FILE consumption (slice A, 2026-08-08): each entry also carries the
    /// [`rigor_parse::FileKey`] of the file that ASSIGNED the constant, and
    /// [`Self::literal_constant`] only answers a use site in that same file.
    /// The reference's in-source constant-VALUE table is rebuilt per
    /// file (`ScopeIndexer#build_in_source_constants` walks one file's root and
    /// nothing cross-file feeds it), so a cross-file fold is an emission the
    /// oracle never makes — probed: a fully-literal `TOPL = [1, 2].freeze` in
    /// `a.rb` read from `b.rb` is reference-silent even with a
    /// `require_relative`, while rigor-rs fired. The HARVEST stays project-wide
    /// (the single-assignment gate must still see every file).
    literal_constants: HashMap<String, Vec<HarvestedConst>>,
    /// rigor-rs#910 — the in-source RHS-typing table, keyed by BARE name
    /// like `literal_constants` but WITHOUT the literal-only and
    /// single-assignment gates: the reference's `in_source_constants`
    /// records `type_of` for EVERY `=` write's rvalue and unions repeated
    /// writes (`X = Object.new; X = "s"` ⇒ `"s" | Object`). Entries still
    /// carry the assigning file (the reference's table is per-file — a
    /// cross-file read declines) and the defining namespace (the consult
    /// is lexical, innermost wins), and the merge still drops a name a
    /// class/module declaration owns (the decl rungs sit above
    /// `in_source_constants` in `constant_type_at`). Backs
    /// [`Self::typed_const_write`].
    typed_const_writes: HashMap<String, Vec<TypedConstWrite>>,
    /// The qualified-name twin of [`Self::typed_const_writes`] for the
    /// `A::B::C` path-read and ancestor-candidate consults — mirrors
    /// `qualified_literal_constants`. Backs
    /// [`Self::qualified_typed_const_write`] and
    /// [`Self::typed_const_write_at`].
    qualified_typed_const_writes: HashMap<String, Vec<TypedConstWrite>>,
    /// Collection-shape stage 2e: the SAME harvested values as
    /// `literal_constants`, keyed instead by the constant's FULLY-QUALIFIED name
    /// (`"Gitlab::Ci::Reports::CodequalityReports::SEVERITY_PRIORITIES"`).
    /// Entries pass exactly the same gates (single project-wide assignment,
    /// fully-literal RHS, no class/module name collision), so the two maps
    /// always carry the same constants — this one just answers a
    /// `::A::B::C::CONST` path read, which arrives as one `ConstantRead` whose
    /// `name` is the whole path and therefore misses the bare-name map.
    /// Backs [`Self::qualified_literal_constant`].
    qualified_literal_constants: HashMap<String, HarvestedConst>,
    /// #904: exact same-file literal candidates for static constant-path
    /// writes. Keyed by last segment first so unrelated reads skip the extra
    /// lookup, then by resolved qualified write name and assigning file. A
    /// `None` slot is a proven write whose value this table cannot represent
    /// (a repeat, a non-literal, or a same-file bare co-write); it is a stop,
    /// not absence.
    typed_const_path_writes:
        HashMap<String, HashMap<String, HashMap<FileKey, Option<constants::ScalarWrite>>>>,
    /// #644: cross-file scalar publications, keyed by last segment and then
    /// by the AS-WRITTEN qualified name. Kept separate from the typed table:
    /// the reference keys those two censuses differently and a file collision
    /// must never choose a winner in HashMap iteration order.
    published_const_writes: HashMap<String, HashMap<String, constants::ScalarWrite>>,
    /// Static constant-PATH-write keys after the same namespace resolution
    /// the typed table uses. Unlike `constant_write_candidates` — deliberately
    /// a lexical over-approximation for the shadow gate — this is the exact
    /// path-binding set the scalar rung may stop on. Bare writes stay with
    /// the #910/C5 tables, so they are deliberately absent here.
    exact_path_const_write_keys: HashSet<String>,
    /// Exact keys of every static constant write, path and bare. The scalar
    /// walk uses a bare hit only as a SOFT stop — the #910/C5 tables own the
    /// answer — so an ancestor or top-level publication cannot leapfrog a
    /// same-file bare write while the scalar rung is walking candidates.
    exact_const_write_keys: HashSet<String>,
    incomplete_constant_census: bool,
    /// Collection-shape stage 2b: the BARE name of every `CONST = …` write the
    /// project makes in a class/module/program body — INCLUDING the ones C5
    /// declines to harvest (non-literal RHS, multiply assigned). The C1 shadow
    /// tables are built from class/module DEFINITIONS only, so they do not see a
    /// plain constant assignment; the RBS-object-constant arm needs to, because
    /// `ENV = Object.new` in the project makes the core `ENV: ENVClass`
    /// declaration the wrong surface entirely (probed: the reference resolves
    /// the project value and reports a different diagnostic; typing it as
    /// `ENVClass` produced an oracle FP).
    ///
    /// Scope-INDEPENDENT on purpose: the RBS object constants are 18 well-known
    /// globals, and a project that names one anywhere is reason enough to
    /// decline. Backs [`Self::project_writes_constant`].
    project_constant_write_names: HashSet<String>,
    /// rigor-rs#656: every QUALIFIED name a plain `=` constant write could
    /// bind — the union of each write's lexical-resolution candidates (see
    /// [`rigor_parse::ConstWrite`]). Project-wide and cross-file, like the
    /// reference's `constant_shadowers` census: a `Math::PI =` in ANY file
    /// (or a `PI =` under `module Math`, or a `M::Math::PI =` path write
    /// anywhere its head resolves) stops the `Math::PI` fold at every read
    /// site whose ladder reaches the name. Backs
    /// [`Self::constant_write_shadows`].
    constant_write_candidates: HashSet<String>,
    /// rigor-rs#672: the reference's `discovered_classes` —
    /// `collect_class_decls`'s accumulator: every nameable `class`/`module`
    /// declaration (`class A; class M` ⇒ `"A::M"`) AND every meta-new
    /// constant write (`Foo = Struct.new` ⇒ `"Foo"`), keyed qualified, at
    /// ANY position (the reference descends `def`s, blocks, modifiers) and
    /// covering the `||=`/path/`self::` write shapes the lowering cannot
    /// model. `class_known_to_scope?` consults it for `is_a?(::Foo)`-family
    /// operands — which may NOT match a nested decl (`"M::Foo"`) for a
    /// top-level `::Foo` operand. Every proper `::` prefix rides too
    /// (`synthesize_namespace_prefixes`), so it is a prefix-closed
    /// [`rigor_parse::NameTrie`] rather than a string set (rigor-rs#914).
    discovered_classes: rigor_parse::NameTrie,
    /// The `class`/`module` DECLARATION names [`Self::discovered_classes`]
    /// also contains — WITHOUT meta-new writes or prefix synthesis. Backs
    /// `resolved_static_constant`'s rooted shadow-decline
    /// (rigor-rs#672 round 6).
    discovered_decls: HashSet<String>,
    /// The meta-new constant-write half of the reference's raw
    /// `collect_class_decls` seed (`Foo = Class.new` / `Struct.new` / …),
    /// without `synthesize_namespace_prefixes`. Kept separate from
    /// `discovered_decls`, whose existing consumers deliberately want class
    /// and module declarations only.
    discovered_meta_new: HashSet<String>,
    /// C1 (constant-shadow gate): for a constant the project defines NESTED, the
    /// containing-namespace segment vectors keyed by the constant's last segment
    /// (`module Gitlab; module Database; module Partitioning; module Time` keys
    /// `"Time" -> [["Gitlab","Database","Partitioning"]]`). A bare read of `Time`
    /// is shadowed ONLY at a use site whose lexical prefix has one of these
    /// namespaces as an initial segment run — Ruby's `Module.nesting` lexical
    /// lookup, matching the reference's `lexical_constant_candidates`. Elsewhere
    /// the read RELAXES so the core-RBS singleton is witnessed (the C1 fix).
    nested_constant_namespaces: HashMap<String, Vec<Vec<String>>>,
    /// PROJECT-WIDE `qualified class/module name -> instance-method names the
    /// project itself declares on it`, harvested from EVERY receiver-less `def`
    /// lexically inside the body — including one nested in a block or a
    /// conditional (`rake_extension("ext") { def ext; end }`, `if
    /// defined?(X); def call; end; else; def call; end; end`).
    ///
    /// This is the port of the reference's `Scope#discovered_method?` gate, which
    /// `undefined_method_diagnostic` consults BEFORE it reaches the RBS surface:
    /// a project reopening of a CORE class contributes methods RBS cannot know
    /// about, and witnessing their absence against RBS alone is a false positive
    /// (rigor-survey `rake-13.4.2/lib/rake/ext/string.rb` — `class String` gains
    /// `#ext` / `#pathmap_explode` and both were reported undefined).
    ///
    /// Deliberately SEPARATE from `classes[..].methods` (direct children only,
    /// which mirrors the reference's `direct_method_names` and feeds the source
    /// chain walk and tier-4b harvest): this map is a pure SILENCER — it is only
    /// ever read to suppress, never to witness absence — so widening it to nested
    /// defs cannot manufacture a diagnostic.
    ///
    /// Two layers, mirroring the reference (`finalize_def_index` +
    /// `seed_discovered_methods`): this map holds the CROSS-FILE seed —
    /// call-introduced names minus every name a project `def` declares
    /// (`subtract_def_methods`: a cross-file `def` is the ADR-17
    /// monkey-patch case the check surfaces) — while [`Self::file_defs`]
    /// carries each file's own overlay (defs and macros), which
    /// [`Self::project_declares_method`] consults for the analyzed file.
    /// Singleton-kind names (`def self.x`, `class <<`, `instance_eval` defs)
    /// are filed NEITHER place (the reference stamps them `:singleton`; the
    /// port's consumers only ever ask `:instance`) — they live in
    /// [`Self::singleton_methods`] instead.
    discovered_methods: HashMap<String, HashSet<String>>,
    /// rigor-rs#1325 — qualified owners with a closed literal `Struct.new` /
    /// `Data.define` member layout (`class Foo < Struct.new(:a)`,
    /// `Foo = Data.define(:a)`). On the reference those classes' instances are
    /// member carriers (`StructInstance` / `DataInstance`), which
    /// `try_user_class_fallback` does not route through `Object`, so an
    /// explicit receiver of one has no `Object` RBS fallback.
    meta_member_layouts: HashSet<String>,
    /// The `:singleton`-kind existence table the instance tables deliberately
    /// keep out (the reference's `record_def_method` stamps these names and
    /// `discovered_method?(kind: :singleton)` reads them): `def self.x`, a
    /// `def` inside `class <<`/`instance_eval`, a `def C.x` receiver form,
    /// and the singleton-side call-introduced names (`define_method`,
    /// `attr_*`, `alias_method`, `define_singleton_method`). Merged
    /// CROSS-FILE — a `def self.q` in a sibling file still answers `Foo.q`
    /// on the oracle. Read by
    /// [`Self::singleton_def_may_be_declared`] (rigor-rs#666).
    pub(crate) singleton_methods: HashMap<String, HashSet<String>>,
    /// Named `module_function :m` copies the reference's
    /// `record_module_function_names` writes to `discovered_singleton_def_nodes`
    /// alone (not `discovered_methods`). A project `sig/`-declared class's
    /// sidecar owns such a method (`project_sidecar_owns_method?`), while a
    /// core class keeps firing (rigor-rs#186).
    pub(crate) module_function_singletons: HashMap<String, HashSet<String>>,
    /// The per-file def-attribution overlay, index-aligned with the `files`
    /// order [`Self::merge`] receives (and `asts` order for
    /// [`Self::build_project`]). The rules pass the analyzed file's position
    /// as `file` into [`Self::is_toplevel_def`] /
    /// [`Self::project_declares_method`].
    file_defs: Vec<FileDefs>,
    /// rigor-rs#185 — each file's instance-def lines (see `Harvest::def_sites`),
    /// index-aligned with [`Self::file_defs`]. Folded into
    /// [`Self::def_sources`] by [`Self::resolve_def_sources`].
    file_def_sites: Vec<HashMap<String, HashMap<String, usize>>>,
    /// rigor-rs#185 — the reference's `discovered_def_sources`: owner →
    /// instance method → the FIRST-seen `"path:line"` over the discovery
    /// walk's file order (`merge_discovered_defs`'s `||=`). Empty until the
    /// driver supplies that order and spelling ([`Self::resolve_def_sources`]);
    /// an index built without it (the port's LSP, single-file builds) names
    /// no site. The reference's LSP DOES seed this table
    /// (`ProjectContext#discovery_seed_for` via `ProjectSeedTables`, upstream
    /// #2147), so the port's LSP lacking the suffix is a parity gap.
    def_sources: HashMap<String, HashMap<String, String>>,
    /// Analyzed file [`rigor_parse::FileKey`] → its index in
    /// [`Self::file_defs`], built alongside the vector in [`Self::merge`].
    file_index: HashMap<FileKey, usize>,
    /// PROJECT-WIDE `method name -> the POSITIONAL PARAMETER INDICES its body
    /// mutates in place`. A parameter is "mutated" when the body calls a
    /// [`crate::MUTATOR_METHODS`] method on a bare read of it (`def fill(a); a <<
    /// 1; end` records `fill -> {0}`).
    ///
    /// The caller-side half of `MutationWidening`: the reference widens a
    /// value-pinned local passed as an ARGUMENT to a method that mutates the
    /// matching parameter, and only then. Probed against the oracle: `def
    /// m(x, a); a << 1; end` widens `m(5, xs)` but NOT `m(xs, 5)`; a mutator on
    /// a DIFFERENT local inside the callee widens nothing; an unresolved callee
    /// widens nothing. Without it, `xs = []; fill xs; if xs.length == 1` folded
    /// to a constant and fired `flow.always-truthy-condition` (rigor-survey
    /// `rspec-core-3.13.6/lib/rspec/core/world.rb:179`, where
    /// `announce_inclusion_filter` shovels into the array it is handed).
    ///
    /// Keyed by NAME alone, cross-file, with no owner resolution: widening only
    /// FORGETS a fact, so over-widening costs coverage and can never add a
    /// diagnostic. Only defs whose parameter list is plain-positional
    /// (`MethodBody::params`) contribute — a splat/kwarg signature has no stable
    /// index-to-name map, so it records nothing.
    mutated_params: HashMap<String, HashSet<usize>>,
    /// rigor-rs#140: every method name the project defines ANYWHERE, in any
    /// `def` form (instance, `def self.x`, `def obj.x`), flattened with no
    /// owner — the port of the reference's `project_defines_anywhere?`
    /// (block_call_timing.rb), which reads the union of the discovered-method
    /// tables on BOTH sides. Deliberately coarse, exactly like the reference:
    /// a `class C; def self.raise` shadows nothing at the `raise` call site,
    /// yet still disables the non-returning-call proof — resolving the site's
    /// `self` ancestry buys nothing for names this rare. Read only to DECLINE
    /// (keep the pre-proof answer), never to witness.
    defined_method_names: HashSet<String>,
    /// Upstream v0.4.6 (#1817 / #2183 / #2184) — every method name some
    /// project definition may run a block under another `self` through: the
    /// reference's `RebindingBlockCallees.project_may_rebind?`, read BY NAME
    /// across every owner and side. A name is here when a `def` of it hands
    /// its block on (`escapes?`), when a `def` of it sits where the def
    /// tables cannot hold it, when two `def`s share one slot (sibling files,
    /// `if` arms), or when a bodiless macro defines it. Read only to DECLINE
    /// `call.unresolved-toplevel`.
    rebind_names: HashSet<String>,
    /// Upstream v0.4.6 (#2237 / issue #2013) — `(owner's last constant
    /// segment, method)` → every `(file index, settled)` replacer
    /// (`define_method` / `alias_method` / `alias`) of that instance method.
    /// See [`Self::visibility_replaced`].
    visibility_replacers: HashMap<(String, String), Vec<(usize, bool)>>,
    /// rigor-rs#492 (upstream #2013, `supersede_def_nodes` /
    /// `contested_def_nodes`) — `(owner's last constant segment, method)`
    /// whose def-node slot a non-`def` definer superseded after an earlier
    /// `def` of the name in the same file (`attr_*`, `define_method`,
    /// `alias_method`, `alias`, a Forwardable delegator). Read only to
    /// DECLINE — the reference gives the name an override-parent answer
    /// its def-node walk cannot produce.
    superseded_def_nodes: HashSet<(String, String)>,
    /// Upstream v0.4.7 (ADR-127, #2515 and follow-ups) — every method name
    /// the project gives a body in any form: a `def` of any kind, a literal
    /// `define_method` / `alias_method` / `alias` / `attr_*` / delegation
    /// macro (the #2183 census's `defs` + `bodiless`). A mutable local
    /// passed to a call of one of these names is floored after the call
    /// (see `flow_writes::argument_floor_writes`), counted per definition
    /// site (a count of one is a name only one body answers). Read only to
    /// WIDEN, or to keep a unique read-only top-level callee firing.
    floor_callee_names: HashMap<String, u32>,
    /// Upstream v0.4.7 (#2521) — some project `def` is named
    /// `method_missing`, so a call no def answers may still run a body
    /// against its arguments. Read only to WIDEN.
    floor_method_missing: bool,
    /// rigor-rs#446 — a `refine` sat in a context the census could not
    /// charge to a module (`def` instance bodies, `define_method` blocks,
    /// `def <other>.x`, lambdas, non-keeps-self blocks): the reference
    /// records `{*:{*:[*]}}`, which makes EVERY module in an in-effect
    /// list opaque — so every `using`/`refined` region in the project
    /// declines every refinement-declined rule inside it. See
    /// [`Self::refinement_global_wildcard`].
    refinement_wildcard: bool,
    /// The project config lists `pre_eval:` files. The port does not load
    /// them, so a definition there (#2183: a block callee that may rebind)
    /// is invisible; read only to DECLINE. See [`Self::pre_eval_declared`].
    pre_eval_declared: bool,
    /// ADR-17 — the resolved `pre_eval:` registry ([`PreEvalPatches`]),
    /// `None` when no configured file patches anything. Read only to
    /// DECLINE, except that a patch Ruby refuses on an explicit receiver
    /// answers nothing. See [`Self::pre_eval_may_answer`].
    pre_eval_patches: Option<std::sync::Arc<PreEvalPatches>>,
    /// rigor-rs#464 — the lazily collected `Object` mixin closure
    /// [`Self::object_mixin_may_define`] reads. RUNTIME CACHE, not index
    /// state: the closure's inputs are frozen once the merge finishes, so the
    /// first call computes it and every later diagnostic reuses it (before
    /// this, each `undefined-method` / `unresolved-toplevel` diagnostic
    /// re-walked the whole closure). Deliberately absent from the s92
    /// fingerprint — it holds no harvest content, only a derived view of
    /// fields the fingerprint already covers.
    object_mixins: std::sync::OnceLock<resolution_chain::ObjectMixins>,
    /// Memoised singleton chains keyed by the root class/module name and
    /// whether hooks come first (the reference memoises `ResolutionChain` the
    /// same way; both orders are cached so the hook-order split does not
    /// rebuild the chain per call, rigor-rs#1318 finding 3). A pure function
    /// of the frozen discovery tables; built lazily and never mutated after.
    singleton_chains: SingletonChainCache,
    /// N9 inline-RBS decline (issue #1465): owner class/module name -> the
    /// member names whose inline annotation is declared-but-unread.
    inline_rbs_declined_members: HashMap<String, HashSet<String>>,
}

/// ADR-0023 tier-4b call-site param-binding descriptor (see
/// [`SourceIndex::param_bound_returns`]). The method's tail is the
/// `chain.len() == 0` bare read of positional param `param_index`, or that param
/// read followed by the no-arg core-method `chain` (`x.upcase.strip` ->
/// `param_index = <x>, chain = ["upcase", "strip"]`). The call site types the
/// ARGUMENT at `param_index`, then walks the chain through the core return table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamBoundReturn {
    /// The positional index of the param the tail's root receiver reads.
    pub param_index: usize,
    /// No-arg core methods applied to the param, in source order (possibly empty
    /// for a bare passthrough `def full(x); x; end`).
    pub chain: Vec<String>,
}

#[cfg(test)]
mod tests;

// ===========================================================================
// EQUIVALENCE HARNESS — issue #92 (SourceIndex harvest/merge decomposition).
//
// Promoted from the throwaway probe module the pass inventory
// (`docs/notes/20260825-s92-buildproject-pass-inventory.md`) was written from.
// It renders a per-FIELD fingerprint of a built `SourceIndex` — all 17 fields —
// so two build paths, or two file orders, can be compared field by field.
//
// It carries three things now:
//
//   * `build_project_legacy` — the PRE-#92 body, verbatim, with its own copies
//     of the three walkers. It is the oracle: `merge(harvests)` must fingerprint
//     identically to it on every corpus below. Nothing but the tests calls it.
//   * the five MINIMAL coupling/order examples from the probe, pinned as
//     assertions (they are the cases a wrong merge order or a missing barrier
//     would break, and the real-corpus sweep cannot contain them).
//   * the original probes, kept because each one documents a live channel.
//
// `docs/notes/20260825-s92-harvest-merge-impl.md` is the impl write-up.
// ===========================================================================
#[cfg(test)]
mod probes_s92;

// ===========================================================================
// EQUIVALENCE HARNESS — issue #94 (per-candidate ancestor closure).
//
// Pass 4b's overridable degrade gate used to run one ancestor BFS per
// `(candidate, owner)` PAIR (`related_to_owner`); it now runs one per CANDIDATE
// and answers each pair from the resulting closure. That is a pure performance
// change, so the whole of its correctness is one claim:
//
//     related_to_owner(c, o)  ==  ancestor_closure(c).contains(o)      ∀ c, o
//
// The pre-#94 walk is kept verbatim under `#[cfg(test)]` (the #92
// `build_project_legacy` pattern) and IS the oracle here. The four tests grade
// the claim on (1) the probe corpora's override-graph shapes, (2) randomized
// synthetic hierarchies (reopens, includes, cycles, lexical nesting), and
// (3, 4) both halves of the `OVERRIDE_ANCESTOR_WALK_LIMIT` boundary — the node
// that overflows the cap, and the queue abandoned behind it. No real corpus
// reaches the cap at all (0 hits in 12 runs,
// `docs/notes/20260825-s94-pass4b-cost-probe.md` §2), so those two synthetic
// tests are its ONLY coverage — and the fan-out one is what catches a change in
// BFS order, which below the cap is invisible.
//
// `docs/notes/20260825-s94-ancestor-closure-impl.md` is the impl write-up.
// ===========================================================================
#[cfg(test)]
mod probes_s94;
