//! The [`Typer`] struct: its fields, constructors and accessors. The typing
//! passes are further `impl<'i> Typer<'i>` blocks in sibling modules; the
//! crate root's docs map them.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use rigor_index::CoreIndex;

use crate::{folding, SourceIndex};

/// A process-wide empty [`SourceIndex`], used as the default `source` for a
/// [`Typer`] built via [`Typer::new`] (callers that predate in-source typing).
/// Sharing one empty index keeps `Typer::new` allocation-free and infallible.
fn empty_source() -> &'static SourceIndex {
    static EMPTY: OnceLock<SourceIndex> = OnceLock::new();
    EMPTY.get_or_init(SourceIndex::default)
}

/// The expression typer (ADR-0023: the reference's `ExpressionTyper` /
/// `MethodDispatcher` split). Holds a borrow of the [`CoreIndex`] so it can
/// resolve a receiver's class and a method's return type — the data a CHAINED
/// call needs to type correctly (`s.downcase : String`, so the next `.lenght`
/// can be flagged).
///
/// The index is a *field*, not a per-call parameter, so the existing free
/// [`type_of`] / [`build_toplevel_env`] signatures stay source-compatible: they
/// are thin wrappers over a [`Typer`] built with an empty index. Callers that
/// want chained-call result typing construct a [`Typer`] with the real index.
///
/// [`type_of`]: crate::type_of
/// [`build_toplevel_env`]: crate::build_toplevel_env
pub struct Typer<'i> {
    pub(crate) index: &'i CoreIndex,
    /// The per-run in-source class index (ADR-0023 tier-4). Empty for a
    /// [`Typer::new`] caller; real for [`Typer::with_source`]. Lets `X.new` type
    /// to an instance of a project-defined class and a typo on it be witnessed.
    pub(crate) source: &'i SourceIndex,
    /// The optional real-Ruby folder (ADR-0008 sidecar). `None` keeps folding to
    /// the conservative Rust core (the sound subset); `Some` lets the dispatcher
    /// route a [`folding::sidecar_foldable`] call the Rust core declined to real
    /// Ruby. Must be `Sync` so one folder is shared across the file-parallel walk.
    pub(crate) folder: Option<&'i (dyn folding::RubyFolder + Sync)>,
    /// C1 (constant-shadow gate): the CURRENT FILE's lexical class/module scopes,
    /// `(span, qualified segments)`, so the `ConstantRead` arm can recover a
    /// use-site lexical prefix by span containment and consult
    /// [`SourceIndex::constant_shadowed`] precisely. Empty (`&[]`) for callers
    /// that do not set it (unit tests / pre-C1 entry points) — with no scopes
    /// every use site reads as toplevel, so only TOPLEVEL project definitions
    /// suppress, matching the conservative default.
    pub(crate) lexical_scopes: &'i [(rigor_parse::Span, Vec<String>)],
    /// The analyzed file's [`rigor_parse::FileKey`] — the per-file
    /// def-attribution overlay index (`SourceIndex::project_declares_method`
    /// / `is_toplevel_def` consult `file_defs` through it). `None` for callers
    /// that do not set it ⇒ the union-over-all-files answer.
    pub(crate) file_key: Option<&'i rigor_parse::FileKey>,
    /// rigor-rs#368: the file's provably-dead positions, memoized by `ast`
    /// identity — folding a predicate inside `dead_positions` consults
    /// `local_reach`, which itself calls `dead_positions`, so without the
    /// cache every reach query recomputes (and the mutual recursion never
    /// converges). A `RefCell` is sound here: one `Typer` serves a single
    /// file's analysis on one thread.
    pub(crate) dead_cache: RefCell<Option<(usize, std::rc::Rc<crate::dead::DeadPositions>)>>,
    /// `true` while the memoized `dead_positions` walk runs. A re-entrant
    /// call sees it and answers with [`Typer::dead_partial`] — the arms the
    /// source-order walk has already recorded — which is what breaks the
    /// `dead_positions` → `expr_truthiness` → `local_reach` →
    /// `dead_positions` cycle WITHOUT the stale pin a bare "nothing is
    /// dead" produced: `if false; q = nil; end; if q` folded `q` `nil`
    /// because the already-recorded dead `q = nil` still reached the pin.
    pub(crate) dead_in_flight: Cell<bool>,
    /// The partial [`crate::dead::DeadPositions`] accumulator while
    /// `dead_in_flight` — what a re-entrant `dead_positions` reads. An `Rc`
    /// snapshot: the re-entrant answer clones the pointer, not the set, so
    /// the mutual recursion stays O(1) per re-entry.
    pub(crate) dead_partial: RefCell<std::rc::Rc<crate::dead::DeadPositions>>,
    /// Memoized `expr_truthiness` per `(ast, predicate node)` — the fold
    /// re-enters itself through `expr_scalar` → `local_reach` →
    /// `definitely_assigns` → `expr_truthiness`, and without the memo every
    /// `if` on a read's statement path re-folds every other (the `seen` cap
    /// bounds DEPTH, not the per-predicate fanout: exponential on real
    /// files). Only CANONICAL answers live here — folds run under an
    /// EMPTY `seen` (rigor-rs#437): a non-empty `seen` fold is
    /// context-dependent (fuel AND `seen` membership) and lives in
    /// [`crate::reach_memo::ReachMemo::truthys`] instead, keyed by
    /// `(pred, seen.len())` inside the `(ast, dead)` epoch, so a
    /// fuel-starved or differently-stacked first visit never answers a
    /// later one.
    pub(crate) truthy_memo: RefCell<std::collections::HashMap<(usize, u32), Option<bool>>>,
    /// The FIRST completed `expr_truthiness` answer per `(ast, pred)` —
    /// never consulted by `expr_truthiness` itself, only by the reach
    /// memo's `folding` dependency check (an entry that saw a re-entry
    /// holds only while the predicate still answers `None`: still folding,
    /// or landed on `None`). It preserves the pre-#437 flat memo's
    /// first-completion semantics for that check.
    pub(crate) truthy_landed: RefCell<std::collections::HashMap<(usize, u32), Option<bool>>>,
    /// The predicates whose `expr_truthiness` fold is on the stack. A
    /// re-entrant fold of the same node answers `None` — the decline half,
    /// mirroring `dead_in_flight`.
    pub(crate) truthy_in_flight: RefCell<std::collections::HashSet<(usize, u32)>>,
    /// `truthy_memo` / `truthy_landed` keys folded while a `dead_positions`
    /// scan was in flight:
    /// their pins were read against the PARTIAL dead set — sound at the
    /// predicate's own scan position (the walk records arms in source order
    /// and a write can only pin a later read), but not necessarily against
    /// the settled set a post-scan caller asks about — so the scan's end
    /// evicts them and the post-scan fold recomputes. Memoizing them anyway
    /// during the scan is what keeps the
    /// `expr_truthiness` → `expr_scalar` → `local_reach` →
    /// `definitely_assigns` → `expr_truthiness` fanout polynomial on
    /// generated-parser files.
    pub(crate) truthy_provisional: RefCell<std::collections::HashSet<(usize, u32)>>,
    /// rigor-rs#422: the per-AST tables behind `local_reach` (the scope
    /// shapes, the closure index, the `when`/`in` extents, the write
    /// collector's candidates), memoized by `(ast identity, arena length)`.
    /// They read only the syntax tree, so one build serves every reach
    /// query on that AST — see [`crate::reach_index::ReachIndex`].
    pub(crate) reach_index: RefCell<crate::reach_index::ReachIndexCache>,
    /// rigor-rs#546: the def-local env's mutation / closure-write marks,
    /// memoized by `(ast identity, arena length)` like `reach_index` — see
    /// [`crate::def_local_marks`].
    pub(crate) def_marks: crate::def_local_marks::DefMarksCache,
    /// The `def` span sig-gen is typing the return of (rigor-rs#546), when
    /// any: a Dynamic local narrowed by a type test and read in two decisions
    /// of that `def` may be constant-folded by the reference
    /// ([`crate::def_local_marks::DefLocalMarks::narrowing_hot`]).
    pub def_scope: Cell<Option<rigor_parse::Span>>,
    /// `true` while a [`Typer::loop_continuation`] fixpoint pass replays the
    /// loop body (rigor-rs#437): the pass must model `if` decisions itself
    /// (a decided predicate replays its live arm; an undecided one joins)
    /// rather than going through `replay_opaque`'s blanket decline, whose
    /// `Dynamic` exits would always force the untrusted structural verdict.
    pub(crate) loop_pass: Cell<bool>,
    /// rigor-rs#422: the `local_reach` memo — entries keyed by the read and
    /// `seen.len()`, guarded by the `seen` membership answers they depend
    /// on, valid for one `(AST, dead-set object)` pair (see
    /// `reach_memo.rs`).
    pub(crate) reach_memo: RefCell<crate::reach_memo::ReachMemo>,
    /// The dependency frames of the `local_reach` computations in progress,
    /// with a barrier per `expr_truthiness` fold in progress. Every `seen`
    /// membership test on the reach path records itself here through
    /// [`Typer::seen_contains`].
    pub(crate) reach_frames: RefCell<crate::reach_memo::MemoFrames>,
    /// Memoized [`crate::flow_writes::stale_local_names`] — computed once per
    /// file on the first nilable fold that reads a local (rigor-rs#499).
    pub(crate) stale_locals: RefCell<Option<std::rc::Rc<crate::flow_writes::StaleLocals>>>,
    /// Memoized [`crate::flow_writes::sigilled_flow_writes`] — the
    /// top-level-scope sigilled writes the check binder's stale-binding widen
    /// reads once per statement (rigor-rs#891), keyed by AST identity like
    /// `dead_cache` (one Typer, one file, one thread — the `RefCell` is
    /// sound).
    pub(crate) sigilled_writes: RefCell<Option<(usize, SigilledWrites)>>,
    /// Memoized S8/S10 consumer evaluations, keyed by AST identity. The
    /// check env, scope readers and the transitional narrowing/collection
    /// consumers must read ONE evaluator walk; evaluating the same threaded
    /// scope machine once per pass would multiply the file cost.
    pub(crate) consumer_evaluations:
        RefCell<std::collections::HashMap<usize, std::rc::Rc<crate::evaluator::Evaluation>>>,
    /// Direct operand values supplied by the Scope evaluator while typing a
    /// parent expression after its operands have been evaluated in order.
    pub(crate) operand_type_overrides:
        RefCell<Option<std::collections::HashMap<rigor_parse::NodeId, rigor_types::TypeId>>>,
    /// Whether each protected `begin` body may set its frame's `$_`
    /// (rigor-rs#1012). A long rescue body can ask at every diagnostic site;
    /// scan its protected body only once per AST, and only if `$_` is bound.
    pub(crate) last_line_scans: RefCell<Option<(u64, LastLineScans)>>,
    /// rigor-rs#658: the [`crate::flow_eval::PathMarks`] path-predicate
    /// tables `apply_mutation_effects` / `apply_slot_mutation` /
    /// `stored_slot_writes` consult — a tiny LRU keyed by `(ast identity,
    /// replay root)`. One entry is ONE DFS from the root; a `v.push(1)` × N
    /// chain asks the three `path_*` predicates once per contained mutation
    /// from each receiver-prefix root, and without the shared table every
    /// answer re-walked the shared path prefix (the chain went cubic).
    /// Bounded: each table is O(root subtree).
    pub(crate) path_marks: RefCell<Vec<PathMarksEntry>>,
    /// Memoized `ClauseWidening` write/mention censuses, keyed by the exact
    /// statement-id slice one `begin` body or rescue clause evaluates. The
    /// type-level arm walk asks the same census once per tracked local, and
    /// nested begins otherwise repay the whole subtree walk once per name
    /// (rigor-rs#965 review).
    pub(crate) clause_census: RefCell<std::collections::HashMap<(usize, Vec<rigor_parse::NodeId>), ClauseCensus>>,
    /// Memoized [`crate::lexical_scopes`] for a Typer built WITHOUT the
    /// driver's per-file scopes, keyed by the AST's address — one Typer
    /// types every file in `infer_method_returns`, so the memo must not
    /// outlive the AST it was computed from (rigor-rs#450).
    pub(crate) own_lexical_scopes: RefCell<Option<(usize, LexicalScopes)>>,
    /// rigor-rs#1383: whether the current AST contains a `using` or `refine`
    /// call, keyed by AST address like `own_lexical_scopes`. `refined_class_object_method`
    /// is called on every class-object call and otherwise scans the whole
    /// AST; a file without refinements can answer `false` at once.
    pub(crate) file_refinement_memo: RefCell<Option<(usize, bool)>>,
    /// K5 (#1185): memoized [`crate::const_resolver::HeaderNestings`] for the
    /// AST this Typer is typing, keyed by address like
    /// [`Self::own_lexical_scopes`]. ConstantRead recovers the recorded
    /// `Module.nesting` from it.
    pub(crate) own_header_nestings: RefCell<Option<(usize, HeaderNestingsMemo)>>,
    /// rigor-rs#817: memoized project ancestor constant scopes per class
    /// name, every world `agreed_ancestor_hit` may consult, unioned
    /// (`Typer::const_ancestor_scopes`). The source index is fixed for the
    /// Typer's lifetime, so the memo never goes stale.
    pub(crate) const_ancestor_scopes:
        RefCell<std::collections::HashMap<String, std::rc::Rc<Vec<String>>>>,
    /// rigor-rs#910: non-zero while an in-source constant rvalue is being
    /// typed. The reference types each `=` write's rvalue under a scope
    /// whose `in_source_constants` does not yet hold the file's table —
    /// the accumulator is installed only after the walk — so a constant
    /// read inside an rvalue never sees ANOTHER write's typed value
    /// (`B = Object.new; A = B` is silent in the oracle even though `B`
    /// precedes `A`). The typed consult declines while this is set, which
    /// also makes the `A = B; B = A` cycle terminate without a seen-set.
    /// `type_of`'s call memo is bypassed under the flag too, so a
    /// post-settle answer (with the typed rung) can never leak into an
    /// rvalue scope that lacks it.
    pub(crate) const_rvalue_typing: Cell<u32>,
    /// `true` while the threaded flow Scope is the env authority. That
    /// scope widens a directly mutated constant carrier at the mutation
    /// site and replaces it wholesale at a rebind, so a `Constant` local
    /// binding it carries is fresh evidence; the flat file-wide
    /// `stale_local` census would still see the earlier mutation syntactically.
    /// The env-sensitive type memo keys this bit separately from flat-env
    /// answers.
    pub(crate) scope_flow_exact: Cell<bool>,
    /// `true` while the call currently being typed resolved to an
    /// `%a{implicitly-returns-nil}` overload (the optimistic side channel).
    pub(crate) optimistic_call_flag: Cell<bool>,
    /// Node-level optimistic marks recorded for calls typed through this
    /// typer, keyed by `(AST identity, call node id)`.
    pub(crate) optimistic_calls:
        RefCell<std::collections::HashMap<(usize, rigor_parse::NodeId), crate::optimistic_origin::OptimisticCause>>,
    /// Memoized top-level `MatchFrame` for the flat check-env floor's
    /// `FrozenLocal.proof` (the reference's file frame). Keyed by AST uid.
    pub(crate) proof_frame:
        RefCell<Option<(usize, std::rc::Rc<crate::match_rebinding::MatchFrame>)>>,
    /// Memoized statement `yield` carrier spans (`flow_writes::statement_yield_spans`),
    /// keyed by AST uid — read by the `OpaqueMutation.yielded` floor.
    pub(crate) statement_yields:
        RefCell<Option<(usize, std::rc::Rc<std::collections::HashSet<rigor_parse::Span>>)>>,
    /// `DeferredCaptureWrites.LAST_WRITES` (upstream #3884, rigor-rs#422):
    /// the latest write end offset per local in a frame body, memoized per
    /// `(AST uid, first body statement, body length)`. The body's first
    /// `NodeId` is unique to its parent frame, so the key is O(1) and no
    /// per-closure body clone is made.
    pub(crate) deferred_capture_last_writes: RefCell<DeferredCaptureLastWrites>,
    /// The enclosing frame nodes (`Program`, `Definition`, `ClassDef`,
    /// `ModuleDef`) of an AST, built once per file so the legacy
    /// `closure_entry` path finds its frame body in O(frames), not O(nodes)
    /// per closure.
    pub(crate) deferred_frame_owners: RefCell<Option<DeferredFrameOwnersMemo>>,
}

type LexicalScopes = std::rc::Rc<Vec<(rigor_parse::Span, Vec<String>)>>;
type HeaderNestingsMemo = std::rc::Rc<crate::const_resolver::HeaderNestings>;
type LastLineScans = std::collections::HashMap<rigor_parse::NodeId, bool>;

/// One memoized `ClauseWidening` census: per-name write counts plus the
/// read/write mention set (see `flow_eval.rs`).
pub(crate) type ClauseCensus = std::rc::Rc<(
    std::collections::HashMap<String, usize>,
    std::collections::HashSet<String>,
)>;

/// The memoized [`crate::flow_writes::sigilled_flow_writes`] table (see
/// [`Typer::sigilled_writes`]).
type SigilledWrites = std::rc::Rc<Vec<(rigor_parse::Span, String)>>;

/// `DeferredCaptureWrites.LAST_WRITES` memo table (see
/// [`Typer::deferred_capture_last_writes`]).
type DeferredCaptureLastWrites = std::collections::HashMap<
    (usize, Option<rigor_parse::NodeId>, usize),
    std::rc::Rc<std::collections::HashMap<String, usize>>,
>;

/// The frame owners of one AST, keyed by AST uid (see
/// [`Typer::deferred_frame_owners`]).
type DeferredFrameOwnersMemo =
    (usize, std::rc::Rc<Vec<(rigor_parse::Span, rigor_parse::NodeId)>>);

/// One [`Typer::path_marks`] LRU entry: `(AST identity, replay root)` ->
/// the shared `path_*` answers one DFS recorded for that root
/// (rigor-rs#658).
type PathMarksEntry = (
    (usize, rigor_parse::NodeId),
    std::rc::Rc<crate::flow_eval::PathMarks>,
);

/// A shared empty lexical-scope slice — the default `lexical_scopes` for a
/// [`Typer`] built without the C1 per-file scopes.
const EMPTY_LEXICAL_SCOPES: &[(rigor_parse::Span, Vec<String>)] = &[];

impl<'i> Typer<'i> {
    /// Build a typer over a borrowed core index, with an EMPTY source index
    /// (no in-source typing). Kept for callers that predate tier-4.
    pub fn new(index: &'i CoreIndex) -> Self {
        Self::with_source_and_folder(index, empty_source(), None)
    }

    /// Build a typer over a borrowed core index AND a per-run [`SourceIndex`],
    /// enabling `X.new` instance typing and in-source method resolution.
    pub fn with_source(index: &'i CoreIndex, source: &'i SourceIndex) -> Self {
        Self::with_source_and_folder(index, source, None)
    }

    /// As [`Typer::with_source`], plus the ADR-0008 real-Ruby folder for
    /// sidecar-routed constant folds. `None` is byte-identical to
    /// [`Typer::with_source`] (the sound subset).
    pub fn with_source_and_folder(
        index: &'i CoreIndex,
        source: &'i SourceIndex,
        folder: Option<&'i (dyn folding::RubyFolder + Sync)>,
    ) -> Self {
        Typer { index, source, folder, lexical_scopes: EMPTY_LEXICAL_SCOPES, file_key: None, dead_cache: RefCell::new(None), dead_in_flight: Cell::new(false), dead_partial: RefCell::new(std::rc::Rc::new(crate::dead::DeadPositions::default())), truthy_memo: RefCell::new(std::collections::HashMap::new()), truthy_landed: RefCell::new(std::collections::HashMap::new()), truthy_in_flight: RefCell::new(std::collections::HashSet::new()), truthy_provisional: RefCell::new(std::collections::HashSet::new()), reach_index: RefCell::new(None), def_marks: RefCell::new(None), def_scope: Cell::new(None), loop_pass: Cell::new(false), reach_memo: RefCell::new(crate::reach_memo::ReachMemo::default()), reach_frames: RefCell::new(crate::reach_memo::MemoFrames::default()), stale_locals: RefCell::new(None), sigilled_writes: RefCell::new(None), consumer_evaluations: RefCell::new(std::collections::HashMap::new()), operand_type_overrides: RefCell::new(None), last_line_scans: RefCell::new(None), own_lexical_scopes: RefCell::new(None), file_refinement_memo: RefCell::new(None), own_header_nestings: RefCell::new(None), const_ancestor_scopes: RefCell::new(std::collections::HashMap::new()), path_marks: RefCell::new(Vec::new()), clause_census: RefCell::new(std::collections::HashMap::new()), const_rvalue_typing: Cell::new(0), scope_flow_exact: Cell::new(false), optimistic_call_flag: Cell::new(false), optimistic_calls: RefCell::new(std::collections::HashMap::new()), proof_frame: RefCell::new(None), statement_yields: RefCell::new(None), deferred_capture_last_writes: RefCell::new(std::collections::HashMap::new()), deferred_frame_owners: RefCell::new(None) }
    }

    /// C1: attach the CURRENT FILE's lexical class/module scopes (from
    /// [`source_index::lexical_scopes`]) so the `ConstantRead` arm resolves a
    /// use-site lexical prefix. A consuming builder — the analyze pass computes
    /// the scopes once per file and threads them here.
    ///
    /// [`source_index::lexical_scopes`]: crate::source_index::lexical_scopes
    pub fn with_lexical_scopes(
        mut self,
        scopes: &'i [(rigor_parse::Span, Vec<String>)],
    ) -> Self {
        self.lexical_scopes = scopes;
        self
    }

    /// Attach the analyzed file's [`rigor_parse::FileKey`] so the
    /// source-index def queries resolve its per-file overlay.
    pub fn with_file_key(mut self, key: &'i rigor_parse::FileKey) -> Self {
        self.file_key = Some(key);
        self
    }

    /// The analyzed file's [`rigor_parse::FileKey`], `None` when unset.
    pub fn file_key(&self) -> Option<&rigor_parse::FileKey> {
        self.file_key
    }

    /// Mark that the call currently being typed resolved to an
    /// `%a{implicitly-returns-nil}` overload.
    pub(crate) fn note_optimistic_call(&self) {
        self.optimistic_call_flag.set(true);
    }

    /// The optimistic cause recorded for a call node, if any.
    pub(crate) fn optimistic_call_cause(
        &self,
        ast: &rigor_parse::LoweredAst,
        node: rigor_parse::NodeId,
    ) -> Option<crate::optimistic_origin::OptimisticCause> {
        self.optimistic_calls
            .borrow()
            .get(&(ast.uid() as usize, node))
            .copied()
    }

    /// Whether `name` is a local whose pinned literal the fold can no longer
    /// trust — a content mutation (`local.<mutator>`, `local[k] =`, a
    /// pattern/index-target store) or a second rebind lands on it anywhere
    /// in the file (rigor-rs#499). Computed once per file via
    /// [`crate::flow_writes::stale_local_names`].
    pub(crate) fn stale_local(&self, ast: &rigor_parse::LoweredAst, name: &str) -> bool {
        self.stale_table(ast).stale(name)
    }

    /// [`Self::stale_local`] ignoring mutation marks AT `except` — the read
    /// a write statement performs on its own receiver precedes that write's
    /// mutation (rigor-rs#499's `s[9] ||= nil` current read).
    pub(crate) fn stale_local_except(
        &self,
        ast: &rigor_parse::LoweredAst,
        name: &str,
        except: rigor_parse::Span,
    ) -> bool {
        self.stale_table(ast).stale_except(name, except)
    }

    fn stale_table(&self, ast: &rigor_parse::LoweredAst) -> std::rc::Rc<crate::flow_writes::StaleLocals> {
        let mut guard = self.stale_locals.borrow_mut();
        guard
            .get_or_insert_with(|| {
                std::rc::Rc::new(crate::flow_writes::stale_local_names(ast))
            })
            .clone()
    }

    /// The file's top-level-scope sigilled writes ([`crate::flow_writes::sigilled_flow_writes`]),
    /// memoized by AST identity — the check binder's stale-binding widen
    /// reads it once per statement (rigor-rs#891).
    pub(crate) fn sigilled_writes(
        &self,
        ast: &rigor_parse::LoweredAst,
    ) -> SigilledWrites {
        let key = ast.uid() as usize;
        if let Some((cached_key, cached)) = &*self.sigilled_writes.borrow() {
            if *cached_key == key {
                return cached.clone();
            }
        }
        let table = std::rc::Rc::new(crate::flow_writes::sigilled_flow_writes(ast));
        *self.sigilled_writes.borrow_mut() = Some((key, table.clone()));
        table
    }

    /// The memoized S8/S10 evaluator walk production consumers share. The
    /// interner is append-only, so the stored `TypeId`s remain valid as later
    /// typing mints more types.
    pub(crate) fn consumer_evaluation(
        &self,
        ast: &rigor_parse::LoweredAst,
        interner: &mut rigor_types::Interner,
    ) -> std::rc::Rc<crate::evaluator::Evaluation> {
        let key = ast.uid() as usize;
        if let Some(evaluation) = self.consumer_evaluations.borrow().get(&key) {
            return evaluation.clone();
        }
        let evaluation = std::rc::Rc::new(crate::evaluator::evaluate_program_for_consumers(
            ast, self, interner,
        ));
        self.consumer_evaluations
            .borrow_mut()
            .insert(key, evaluation.clone());
        evaluation
    }

    /// [`Self::enclosing_prefix`], falling back to scopes computed from `ast`
    /// (once per AST) when none are attached — the build-time, sig-gen and
    /// annotate Typers, and the analyze entry points the rules tests use.
    pub(crate) fn enclosing_prefix_in(
        &self,
        ast: &rigor_parse::LoweredAst,
        span: rigor_parse::Span,
    ) -> Vec<String> {
        if !self.lexical_scopes.is_empty() {
            return self.enclosing_prefix(span).to_vec();
        }
        let key = ast.uid() as usize;
        let scopes = {
            let mut memo = self.own_lexical_scopes.borrow_mut();
            match &*memo {
                Some((k, scopes)) if *k == key => scopes.clone(),
                _ => {
                    let scopes = std::rc::Rc::new(crate::lexical_scopes(ast));
                    *memo = Some((key, scopes.clone()));
                    scopes
                }
            }
        };
        scopes
            .iter()
            .filter(|(sc, _)| sc.0 <= span.0 && span.1 <= sc.1)
            .min_by_key(|(sc, _)| sc.1 - sc.0)
            .map(|(_, p)| p.clone())
            .unwrap_or_default()
    }

    /// K5: the recorded `Module.nesting` and enclosing class path at `span`.
    /// No site (file top level) is a recorded empty chain — Ruby's top-level
    /// body — not the peel fallback.
    pub(crate) fn constant_read_context(
        &self,
        ast: &rigor_parse::LoweredAst,
        span: rigor_parse::Span,
    ) -> (crate::const_resolver::Nesting, Option<String>) {
        let table = self.header_nestings(ast);
        match table.innermost_site(ast.file_key(), span) {
            Some(site) => (site.body.clone(), Some(site.name.clone())),
            None => (crate::const_resolver::Nesting::Recorded(Vec::new()), None),
        }
    }

    fn header_nestings(
        &self,
        ast: &rigor_parse::LoweredAst,
    ) -> HeaderNestingsMemo {
        let key = ast.uid() as usize;
        let mut memo = self.own_header_nestings.borrow_mut();
        match &*memo {
            Some((k, table)) if *k == key => table.clone(),
            _ => {
                let table = std::rc::Rc::new(crate::const_resolver::HeaderNestings::build(ast));
                *memo = Some((key, table.clone()));
                table
            }
        }
    }

    /// C1: the use-site lexical prefix (enclosing class/module qualified segments)
    /// for a node at `span` — the INNERMOST enclosing scope by span containment,
    /// or an empty slice at toplevel / when no scopes are attached.
    pub fn enclosing_prefix(&self, span: rigor_parse::Span) -> &[String] {
        let mut best: Option<&(rigor_parse::Span, Vec<String>)> = None;
        for sc in self.lexical_scopes {
            if sc.0 .0 <= span.0 && span.1 <= sc.0 .1 {
                // Contained: keep the innermost (narrowest span).
                match best {
                    None => best = Some(sc),
                    Some(b) if (sc.0 .1 - sc.0 .0) < (b.0 .1 - b.0 .0) => best = Some(sc),
                    _ => {}
                }
            }
        }
        best.map(|b| b.1.as_slice()).unwrap_or(&[])
    }

    /// The NS BOUNDARIES of the use site at `span`: the cumulative
    /// [`Self::enclosing_prefix`] entry counts of every enclosing
    /// declaration header, outermost first — `[0, 1, 2]` inside `module
    /// Foo; class Bar`, but `[0, 1]` inside a COMPACT `class Foo::Bar`
    /// (whose one atomic entry spans both segments, so a
    /// constant written in `module Foo` is NOT in its `Module.nesting`
    /// lookup — the reference's cref, #682's reading). A
    /// [`SourceIndex`] shadow gate matches a write's namespace against
    /// these, not against the flattened prefix (rigor-rs#666).
    pub fn enclosing_ns_boundaries(&self, span: rigor_parse::Span) -> Vec<usize> {
        let mut chain: Vec<&(rigor_parse::Span, Vec<String>)> = self
            .lexical_scopes
            .iter()
            .filter(|(sc, _)| sc.0 <= span.0 && span.1 <= sc.1)
            .collect();
        // Narrow→wide, so the reverse walk is outermost→innermost.
        chain.sort_by_key(|(sc, _)| sc.1 - sc.0);
        // The leading 0 is the implicit toplevel boundary: a toplevel
        // constant is visible at every use site.
        let mut out = vec![0usize];
        out.extend(chain.iter().rev().map(|(_, segs)| segs.len()));
        out
    }

    /// The borrowed source index (for the rules layer's method-resolution gate).
    pub fn source(&self) -> &SourceIndex {
        self.source
    }

    /// The borrowed core index.
    pub fn core(&self) -> &CoreIndex {
        self.index
    }
}
