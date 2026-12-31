//! The owned AST (`LoweredAst`), its file identity (`FileKey`), and the `lower`
//! / `lower_with_key` entry points (ADR-0012).

use std::sync::Arc;

use crate::ruby_prism::ParseResult;
use crate::LineIndex;

use super::{collect_ancestry_facts, AncestryFacts, collect_const_mutations, collect_const_writes, inline_rbs, Builder, ConstMutation, ConstName, ConstWrite, Node, NodeId, Span, StatementsKind};

/// Monotonic source of [`FileKey::Anonymous`]. One `lower()` call == one
/// pathless input, so a process-global counter gives every such lowering a
/// distinct identity — which is all a pathless caller (a test, a synthesized
/// buffer, stdin) can be given, and enough for two DIFFERENT pathless inputs
/// never to compare equal.
static NEXT_ANONYMOUS_FILE_KEY: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Per-instance identity of a [`LoweredAst`]. Fresh on every `lower_with_key`,
/// so two AST instances never share a memo key even when a freed arena's
/// address is reused (rigor-rs#424).
static NEXT_AST_UID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Stable identity of the FILE an AST was lowered from (issue #102).
///
/// Some analysis facts are per-FILE — the reference's in-source CONSTANT VALUE
/// table is rebuilt per file (`ScopeIndexer#build_in_source_constants` walks one
/// file's root), so a constant's harvested value may only be consumed at use
/// sites in the same file (`SourceIndex::literal_constant`, the C5 gate). That
/// gate needs an identity for "the same file", and the identity has to survive a
/// RE-LOWERING of the same bytes: the LSP lowers a buffer once on the diagnostics
/// worker and again on the hover path, and a per-`lower()`-call counter made
/// those two disagree (`FOO : 5` degraded to `FOO : Dynamic[top]` on a cache
/// hit). A persisted harvest would have the same problem across processes.
///
/// So the identity is the file's CANONICAL PATH wherever the caller has one, and
/// a fresh counter value only where it genuinely has none.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum FileKey {
    /// A file with a filesystem identity, keyed by its canonical path — equal
    /// across lowerings, across threads, and (once harvests are persisted)
    /// across processes. `Arc` so the key is cheap to clone into every harvested
    /// constant.
    Path(std::sync::Arc<std::path::Path>),
    /// A lowering with no filesystem identity at all. Distinct for every such
    /// lowering, so two different pathless inputs never share a key.
    Anonymous(u64),
}

impl FileKey {
    /// The key for a file on disk: its canonical path, so `./a.rb`, `a.rb` and a
    /// symlink to it are ONE file. A path that cannot be canonicalized (the file
    /// was deleted between discovery and lowering, or the caller already resolved
    /// it against a parent that no longer holds the name) is kept VERBATIM rather
    /// than degraded to an anonymous key: a verbatim path still compares equal to
    /// itself across lowerings, which is the property the gate needs, and callers
    /// that pre-canonicalize (the LSP's held table, which resolves a deleted
    /// buffer's path via its parent) get exactly the spelling they computed.
    pub fn for_path(path: &std::path::Path) -> Self {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        FileKey::Path(std::sync::Arc::from(resolved.as_path()))
    }

    /// A fresh pathless key. Never equal to any other key, including another
    /// `anonymous()`.
    pub fn anonymous() -> Self {
        FileKey::Anonymous(
            NEXT_ANONYMOUS_FILE_KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
    }
}

/// The owned AST: a flat arena of [`Node`]s plus the [`NodeId`] of the root
/// rigor-rs#656 — the constant side tables of a [`LoweredAst`], boxed so the
/// growing census set does not inflate the AST past `clippy::large_enum_variant`
/// (`enum Lowered`, rigor-cli). See [`ConstMutation`] / [`ConstWrite`].
#[derive(Clone)]
pub struct ConstTables {
    /// Upstream #540 (`fc3b8b42`): every site that MUTATES a constant-shaped
    /// receiver. See [`ConstMutation`].
    mutations: Vec<ConstMutation>,
    /// rigor-rs#656: every plain `=` constant write. See [`ConstWrite`].
    writes: Vec<ConstWrite>,
}

/// The closure-shadow side tables of a [`LoweredAst`], each sorted by arena
/// id for a binary-search read.
#[derive(Clone)]
struct ClosureTables {
    /// `(arena id, bound names)` for recovered children a wrapper's recovery
    /// walk reached by CROSSING a `BlockNode`/`LambdaNode` — `super { |o| … }`
    /// lowers its `o` reads into a `Statements` carrier with no `Node::Call` to
    /// carry `block_locals`, so the closure's bound names are recorded here
    /// instead (rigor-rs#137, upstream rigor#1245). The names still shadow the
    /// enclosing scope for every node under the recovered child. A crossed
    /// `def` / `class` / `module` / `class <<` body adds its own `locals`
    /// (rigor-rs#493).
    bindings: Vec<(u32, Vec<String>)>,
    /// `(arena id, widened names)` for recovered children a wrapper's
    /// recovery walk reached by crossing an UNENTERED closure — a `super` /
    /// forwarding-`super` block, or a lambda in a never-evaluated operand.
    /// The reference's scope walk records such a closure with every enclosing
    /// local it writes rebound to `Dynamic[top]` (`closure_scope`,
    /// rigor-rs#493).
    widened: Vec<(u32, Vec<String>)>,
}

/// `Program`. Free of the Prism parse-buffer lifetime (ADR-0012).
#[derive(Clone)]
pub struct LoweredAst {
    nodes: Vec<Node>,
    root: NodeId,
    /// Identity of the FILE this AST was lowered from — see [`FileKey`]. Stable
    /// for the AST's lifetime and preserved by `Clone` (a clone is the same
    /// file).
    file_key: FileKey,
    /// The constant side tables — upstream #540's [`ConstMutation`] census
    /// and rigor-rs#656's [`ConstWrite`] census — bundled behind ONE box so
    /// each new census does not push `enum Lowered` (rigor-cli) past
    /// `clippy::large_enum_variant` (the same pressure `CarrierSpans` and
    /// `uid` already answer to).
    const_tables: Box<ConstTables>,
    /// Upstream v0.4.6 (#2285) — every block call / `for` whose body mutates
    /// an element in place, with the locals its receiver may read. See
    /// [`LoweredAst::element_mutations`].
    element_mutations: Vec<(Span, Vec<String>)>,
    /// Upstream v0.4.7 (#2395) — the element-read mutators among
    /// `element_mutations`, sorted by span, with their read chain. See
    /// [`LoweredAst::element_read_path`].
    element_read_paths: Box<[super::element_mutation::ElementReadPath]>,
    /// Sorted start offsets of every `LocalVariableRead`, so
    /// [`LoweredAst::reads_local_within`] is a binary search, not an arena scan.
    local_read_starts: Vec<usize>,
    /// The never-evaluated/discarded extent tables — bundled behind one
    /// allocation so they do not inflate `LoweredAst` (its size feeds
    /// `enum Lowered`'s variant budget in rigor-cli). The file's [`LineIndex`]
    /// rides here too (rigor-rs#642) so it does not add a pointer on the AST.
    /// See [`CarrierSpans`].
    carrier_spans: Box<CarrierSpans>,
    /// Nodes a single-statement `(e)` parens was UNWRAPPED to. The reference
    /// reads the receiver's SYNTAX node — `(nil)` is a `ParenthesesNode`, not
    /// a `NilNode` — so a consumer that discriminates literal syntax (the
    /// `nil&.m` fold) must decline on these ids even though the inner node is
    /// a literal. Sorted for a binary-search read via
    /// [`LoweredAst::paren_unwrapped`].
    paren_unwrapped: Vec<u32>,
    /// The `(`…`)` span each [`Self::paren_unwrapped`] id replaced — a
    /// sorted `(id, start, end)` vec like the flag itself (a HashMap would
    /// push `LoweredAst` past the check-pipeline enum's clippy size cap).
    paren_spans: Box<[(u32, usize, usize)]>,
    /// The closure-shadow side tables of recovered children — see
    /// [`ClosureTables`]. Boxed: one pointer on the AST (the check-pipeline
    /// enum's clippy size cap).
    closures: Box<ClosureTables>,
    /// Upstream v0.4.1 — the ancestry facts the direct-statement harvest
    /// cannot vouch for ([`AncestryFacts`]). Boxed: one pointer on the AST.
    ancestry_facts: Box<AncestryFacts>,
    /// N9 inline-RBS decline facts (issue #1465). Boxed: one pointer on the AST.
    inline_rbs: Box<super::InlineRbsFacts>,
}

/// The span side tables for positions whose post-scope the reference never
/// lands — `StatementsKind::Inert` carriers and `Recovered::blocked`
/// extents — plus the two carrier-identity sets the alias floor's receiver
/// and value walks discriminate on. Bundled and boxed so the lists cost
/// `LoweredAst` one pointer.
#[derive(Clone, Default)]
struct CarrierSpans {
    /// Arena ids of the `BeginRescue` carriers a MULTI-STATEMENT
    /// parenthesized group lowered to, sorted for a binary-search read via
    /// [`LoweredAst::is_paren_carrier`]. A single-statement `(e)` unwraps
    /// to its inner node instead ([`LoweredAst::paren_unwrapped`]).
    paren_carrier_ids: Vec<u32>,
    /// Arena ids of the `Statements{Recovered}` carriers a `rescue`
    /// MODIFIER lowered to, sorted for a binary-search read via
    /// [`LoweredAst::is_rescue_modifier`].
    rescue_modifier_ids: Vec<u32>,
    /// `(carrier arena id, rescue_expression span)` for each rescue
    /// modifier, sorted by carrier id. The recovered carrier flattens both
    /// operands; this span is the fallback half's boundary.
    rescue_modifier_fallbacks: Vec<(u32, Span)>,
    /// Arena ids of the `BeginRescue` carriers an `else` clause lowered
    /// to, sorted for a binary-search read via
    /// [`LoweredAst::is_else_carrier`].
    else_carrier_ids: Vec<u32>,
    /// The spans of every [`StatementsKind::Inert`] carrier, for
    /// [`LoweredAst::in_inert_carrier`].
    inert: Vec<Span>,
    /// The spans of every inert carrier whose operand an iterated body's
    /// content-writeback text scan covers — a subset of `inert`
    /// (rigor-rs#312; [`LoweredAst::in_scanned_inert_carrier`]).
    scanned_inert: Vec<Span>,
    /// The spans of the inert carriers that are a `yield`
    /// ([`LoweredAst::yield_spans`]).
    yields: Vec<(Span, Vec<String>)>,
    /// Argument shapes of calls / `super` / `yield`, sorted by node id
    /// ([`LoweredAst::hand_off`]).
    hand_offs: Vec<super::HandOff>,
    /// The spans of `__FILE__` (`SourceFileNode`) leaves, which lower to
    /// `Node::Other` like the rest of the unowned long tail (rigor-rs#1311).
    source_files: Vec<Span>,
    /// The spans of recovered children the walk reached inside a position
    /// whose post-scope the reference DISCARDS or never evaluates —
    /// [`Recovered::blocked`]: a `when`/`in` condition or guard flattened by
    /// a wrapper (a rescue modifier's `case` has no `Node::Case`/`Node::When`
    /// in the arena), an unconditionally-exiting arm, a `super`/`yield`
    /// operand under a wrapper, the dead side of a fold. A local write in
    /// one binds nothing — the lowering path's sibling of `inert`
    /// (rigor-rs#357; [`LoweredAst::in_blocked_carrier`]).
    blocked: Vec<Span>,
    /// The `blocked` subset an iterated body's content-writeback TEXT scan
    /// still covers ([`Recovered::iterative`]): a local rebind there still
    /// binds nothing, but a `[]=`/mutator content mark lands (rigor-rs#312;
    /// [`LoweredAst::in_iterative_blocked_carrier`]).
    iterative_blocked: Vec<Span>,
    /// The spans of positions the reference EVALUATES but whose post-scope
    /// the join drops — a terminated `if`/`case`/`in`/rescue-clause arm, an
    /// exiting `and`/`or` right side (rigor-rs#362). Not a carrier: a write
    /// inside binds for reads inside the same region
    /// (`DeadPositions::write_reaches` answers the positional rule per
    /// read), so nothing here is excluded absolutely the way `blocked`
    /// spans are.
    ///
    /// [`DeadPositions::write_reaches`]: rigor_infer::dead::DeadPositions::write_reaches
    discarded: Vec<Span>,
    /// The spans of `break` nodes whose argument scope lands on a lexical
    /// loop's break join — `join_break_scopes` unions LOCAL bindings
    /// only, so a scope effect there (an attribute write's
    /// indexed-record drop, a slot-mutator widening) never propagates,
    /// not even to reads inside the argument (rigor-rs#363;
    /// [`LoweredAst::in_locals_only_carrier`]). This half holds the
    /// spans descended from an iterated (`while`/`until`) body, where
    /// `loop_content_writeback` text-scans the whole body and re-joins
    /// a CONTENT_MUTATORS mutator's stored arguments into the receiver
    /// binding — so a later element read declines even though the
    /// record survives (`locals_only_suppresses` keeps their drops).
    locals_only: Vec<Span>,
    /// `break` argument spans under no iterated body — a bare `for`'s
    /// `join_break_scopes` with no `loop_content_writeback` to re-join
    /// anything. Every scope effect is suppressed here, adders included
    /// (rigor-rs#363).
    bare_locals_only: Vec<Span>,
    /// `break` argument spans inside a BLOCK/LAMBDA body — the yielding
    /// call's `join_block_break_bindings` is locals-only for scope
    /// effects the way `join_break_scopes` is, and the enclosing
    /// iterated carrier is the block body itself (`iterated_bodies`
    /// already holds it), which `content_writeback_block_captures`
    /// text-scans (rigor-rs#407).
    block_break_locals_only: Vec<Span>,
    /// Every body span lowered under `Recovered::iterative` —
    /// `while`/`until` bodies and block/lambda bodies: the regions the
    /// reference's content-writeback TEXT scans cover
    /// (`loop_content_writeback`, `content_writeback_block_captures`).
    /// A scan-visible content mutation inside one lands its drop on the
    /// post-region scope even when the write's own position is
    /// never-evaluated or join-dropped — a folded `if` arm, a dead
    /// `rescue` clause — because the scan reads the body textually
    /// (rigor-rs#363 review;
    /// [`LoweredAst::iterated_body_spans`]).
    ///
    /// [`LoweredAst::iterated_body_spans`]:
    ///     crate::ast::LoweredAst::iterated_body_spans
    iterated_bodies: Vec<Span>,
    /// `(argument span, owning lexical-loop body span)` for every valued
    /// `next` under a lexical loop — [`DeadPositions::mutation_reaches`]
    /// consumes the pair (rigor-rs#363 review).
    ///
    /// [`DeadPositions::mutation_reaches`]:
    ///     rigor_infer::dead::DeadPositions::mutation_reaches
    next_args: Vec<(Span, Span)>,
    /// Spans of every bare-regexp condition (`if /re/`, Prism's
    /// `MatchLastLineNode` / `InterpolatedMatchLastLineNode`), sorted. The
    /// lowering keeps no distinct node for them, but they run a match
    /// against `$_` and so rebind the frame's match globals
    /// (`MatchRebinding::LAST_LINE_MATCHES`). See
    /// [`LoweredAst::is_match_last_line`].
    match_last_line: Vec<Span>,
    /// Line-start table for this file's source (rigor-rs#642). Lives behind
    /// the `CarrierSpans` box so it does not inflate `LoweredAst`.
    line_index: Arc<LineIndex>,
    /// Per-instance identity (rigor-rs#424). Rides the box so a `u64` does
    /// not push `enum Lowered` past `clippy::large_enum_variant`.
    uid: u64,
}

/// Hand-written so `{:?}` stays a CONTENT rendering: `file_key` is extrinsic
/// identity (a path, or a process-global counter), not content, and two
/// lowerings of the same bytes must still compare equal by `{:?}`. The LSP's
/// incremental-vs-full differential tests do exactly that comparison, and
/// including the key would make them fail on identical trees.
impl std::fmt::Debug for LoweredAst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoweredAst")
            .field("nodes", &self.nodes)
            .field("root", &self.root)
            .finish()
    }
}

impl LoweredAst {
    /// The identity of the file this AST was lowered from — see [`FileKey`]. Two
    /// ASTs compare equal here iff they name the same canonical path, or came
    /// from the same pathless `lower()` call (or a clone of it).
    pub fn file_key(&self) -> &FileKey {
        &self.file_key
    }

    /// The line-start table built during lowering (rigor-rs#642). Every offset
    /// query against this file — findings, comments, MCP, LSP, annotate,
    /// shadowed-rescue — reads this table instead of walking the source prefix.
    pub fn line_index(&self) -> &LineIndex {
        &self.carrier_spans.line_index
    }

    /// Cheap clone of the shared table (one atomic increment) for a consumer
    /// that drops the AST but still needs positions.
    pub fn share_line_index(&self) -> Arc<LineIndex> {
        Arc::clone(&self.carrier_spans.line_index)
    }

    /// Whether this file is an inline-RBS candidate and which members carry
    /// annotations (N9 decline, issue #1465).
    pub fn inline_rbs_candidate(&self) -> bool {
        self.inline_rbs.candidate()
    }

    /// Whether the `def` at `span` carries an inline annotation (or lives in a
    /// class-level annotated class/module) and its body-derived contract is
    /// declined.
    pub fn inline_rbs_declined_def(&self, span: Span) -> bool {
        self.inline_rbs.declined_def(span)
    }

    /// The `(owner, member)` pairs whose inline annotation the port declines.
    pub fn inline_rbs_declined_members(&self) -> &[(String, String)] {
        self.inline_rbs.declined_members()
    }

    /// The per-instance identity — see the field's docs. For memo tables
    /// keyed on the AST itself (reach, dead-set, type-of); never equal
    /// across two `lower` calls even at the same arena address.
    pub fn uid(&self) -> u64 {
        self.carrier_spans.uid
    }

    /// Upstream #540's mutation census for this file, in walk order. See
    /// [`ConstMutation`].
    pub fn const_mutations(&self) -> &[ConstMutation] {
        &self.const_tables.mutations
    }

    /// rigor-rs#656: every plain `=` constant write in this file — see
    /// [`ConstWrite`].
    pub fn const_writes(&self) -> &[ConstWrite] {
        &self.const_tables.writes
    }

    /// Upstream v0.4.6 (#2285 / issue #2262, `DeepErasure`): `(span of a
    /// block call or `for` node, locals its receiver / collection may
    /// evaluate to)` for each one whose body mutates an element in place
    /// (`a.each { |x| x << 2 }`, `for x in a; x[0] << 2; end`,
    /// `a.each(&:strip!)`). The flow passes widen those locals there.
    pub fn element_mutations(&self) -> &[(Span, Vec<String>)] {
        &self.element_mutations
    }

    /// Upstream v0.4.7 (#2395, `ElementReadWidening.element_read_path`):
    /// for the shape-mutator call at `span` whose receiver is an element-read
    /// chain (`a[0][1]`, `a.first`, `h.dig(:k, 0)`, blockless reads, `[]`
    /// with one argument) rooted at a local that is not block-local, that
    /// local and the chain's steps outermost-first. Every such call also
    /// has its `(span, [local])` entry in [`Self::element_mutations`].
    pub fn element_read_path(&self, span: Span) -> Option<(&str, &[super::ElementReadStep])> {
        let paths = &self.element_read_paths;
        let i = paths.partition_point(|(s, ..)| *s < span);
        paths
            .get(i)
            .filter(|(s, ..)| *s == span)
            .map(|(_, root, steps)| (root.as_str(), steps.as_slice()))
    }

    /// Whether some `LocalVariableRead` starts inside `span`. A read is a leaf,
    /// so starting inside a node's span means lying inside its subtree.
    pub fn reads_local_within(&self, (lo, hi): Span) -> bool {
        let i = self.local_read_starts.partition_point(|&s| s < lo);
        self.local_read_starts.get(i).is_some_and(|&s| s < hi)
    }

    /// Whether `span` lies inside a [`StatementsKind::Inert`] carrier (a
    /// `defined?` operand, an `END { }` / `BEGIN { }` body). A local write there
    /// does not exist for flow: the reference never evaluates it in sequence.
    pub fn in_inert_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .inert
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// Whether `span` lies inside a [`StatementsKind::Inert`] carrier that is
    /// NOT the carrier AT `span` itself — the `in`-clause
    /// [`Node::UnmodeledWrite`] marker is a sibling sharing its carrier's span
    /// exactly, and its pattern bindings are REAL writes on the reference
    /// (`case v; in [s]; end` binds `s`), so the inert drop must keep them
    /// while still dropping a marker nested in a WIDER inert carrier
    /// (`defined?(…)`, `END { }`/`BEGIN { }` body) — rigor-rs#352 review.
    ///
    /// [`Node::UnmodeledWrite`]: crate::ast::Node::UnmodeledWrite
    pub fn in_outer_inert_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .inert
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1 && *s != span)
    }

    /// Whether `span` lies inside an inert carrier that an iterated body's
    /// content-writeback TEXT SCAN covers (rigor-rs#312): `while w;
    /// super(h[:a] ||= 1); end` — the operand never evaluates (a local
    /// write there still binds nothing), but `loop_content_writeback`'s
    /// `NodeWalker` read finds the content mutation, so its `[]=`/mutator
    /// widening lands. `defined?` is never scanned — `NodeWalker` prunes
    /// the operand entirely.
    pub fn in_scanned_inert_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .scanned_inert
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// Whether `span` lies inside a recovered position whose post-scope the
    /// reference DISCARDS — [`Recovered::blocked`]: a `when`/`in` condition
    /// or guard, an unconditionally-exiting arm, a `super`/`yield`/`BEGIN`/
    /// `END` operand under a wrapper, the dead side of a fold. A local write
    /// there binds nothing: `x = (case v when (q = 1; Integer) then 1 end)
    /// rescue nil` never feeds `q` a value. This is the wrapper-flattened
    /// sibling of `unevaluated_case_clause_spans` (rigor-rs#341): the rescue
    /// modifier lowers the `case` to a `Statements{Recovered}` carrier with
    /// no `Node::When` left to span, so the blocked MARK the walk already
    /// computes is recorded instead (rigor-rs#357).
    ///
    /// [`Recovered::blocked`]: crate::ast::Recovered::blocked
    pub fn in_blocked_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .blocked
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// Whether `span` lies inside a blocked position an iterated body's
    /// content-writeback TEXT SCAN still covers (`blocked` + `iterative` —
    /// rigor-rs#312): the local rebind still binds nothing, but a
    /// `local[k] op= v`/`local.mutator` content mark lands on the reference.
    pub fn in_iterative_blocked_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .iterative_blocked
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// The spans of evaluated-but-join-dropped positions (rigor-rs#362) —
    /// `DeadPositions::write_reaches` consumes them: a write inside one
    /// reaches a read inside the same region but not the continuation.
    pub fn discarded_spans(&self) -> &[Span] {
        &self.carrier_spans.discarded
    }

    /// Whether `span` lies inside a `break` argument whose scope lands on
    /// a lexical loop's locals-only break join (`join_break_scopes`,
    /// rigor-rs#363). The mutation replay consumes it: an attribute
    /// write's indexed-record drop or a slot mutation's widening inside
    /// one applies nowhere — the narrowing table is not part of the
    /// joined locals — while any local rebind still joins as before.
    pub fn in_locals_only_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .locals_only
            .iter()
            .chain(self.carrier_spans.bare_locals_only.iter())
            .chain(self.carrier_spans.block_break_locals_only.iter())
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// Whether `span` lies inside a BLOCK/LAMBDA body's `break` argument
    /// — the `block_break_locals_only` half where the yielding call's
    /// `join_block_break_bindings` drops every scope effect, while a
    /// scan-visible mutation's drop still lands past the block's join
    /// through `content_writeback_block_captures` (rigor-rs#407).
    pub fn in_block_break_locals_only_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .block_break_locals_only
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// The `block_break_locals_only` spans — `DeadPositions` consumes
    /// them for the reach gates a block `break` argument needs
    /// (rigor-rs#407).
    pub fn block_break_locals_only_spans(&self) -> &[Span] {
        &self.carrier_spans.block_break_locals_only
    }

    /// Whether `span` lies inside a `for`-only `break` argument — the
    /// `bare_locals_only` half where `eval_for` runs no content
    /// writeback, so even a scan-visible mutation's drop stays
    /// suppressed (rigor-rs#363 review).
    pub fn in_bare_locals_only_carrier(&self, span: Span) -> bool {
        self.carrier_spans
            .bare_locals_only
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
    }

    /// The `bare_locals_only` spans — `DeadPositions` consumes them to
    /// keep an iterated body nested inside a `for` `break` argument
    /// from un-suppressing a scanned write (rigor-rs#363 review).
    pub fn bare_locals_only_spans(&self) -> &[Span] {
        &self.carrier_spans.bare_locals_only
    }

    /// The iterated `locals_only` spans — `DeadPositions` consumes them
    /// for the positional drop rule: a scanned write inside a `break`
    /// argument lands only past the join, so a read inside the argument
    /// still sees the record (`break (h[:a] ||= 9; h[:a].m)` fires
    /// `"s" | 1` in-argument, declines post-loop — rigor-rs#363 review).
    pub fn locals_only_spans(&self) -> &[Span] {
        &self.carrier_spans.locals_only
    }

    /// Whether a shape mutator's record drop at `span` lands on a
    /// locals-only break join and so applies nowhere (rigor-rs#363).
    /// The exception: a CONTENT_MUTATORS method (`[]=`/`store`/`replace`/
    /// `<<`/`push`/… plus the String-only mutators the writeback scan
    /// counts, `upcase!`/`sub!`/…) inside an iterated body —
    /// `loop_content_writeback` text-scans the whole `while`/`until`
    /// body, finds the call, and re-joins the receiver binding so the
    /// read declines anyway. The flat env cannot express "record
    /// present, read declined", so the port keeps the drop instead.
    /// `bare_locals_only` spans (a `for`'s break argument — `eval_for`
    /// runs no writeback) suppress everything.
    pub fn locals_only_suppresses(&self, span: Span, content_scanned: bool) -> bool {
        self.carrier_spans
            .bare_locals_only
            .iter()
            .any(|s| s.0 <= span.0 && span.1 <= s.1)
            || (!content_scanned && self.in_locals_only_carrier(span))
    }

    /// Every `while`/`until`/block/lambda body span — the regions the
    /// reference's content-writeback text scans cover
    /// (`loop_content_writeback`, `content_writeback_block_captures`).
    /// `DeadPositions` consumes them: a scan-visible content mutation
    /// inside one lands its drop on the post-region scope even from a
    /// never-evaluated or join-dropped position (rigor-rs#363 review).
    pub fn iterated_body_spans(&self) -> &[Span] {
        &self.carrier_spans.iterated_bodies
    }

    /// The inert carriers an iterated body's writeback TEXT SCAN covers —
    /// `DeadPositions` consumes them to positionally reach a scan-visible
    /// mutation inside one past the body's join and nowhere else
    /// (`while c; END { h[:a] = 9 }; break; end` declines post-loop but
    /// keeps the record in-body — rigor-rs#363 review).
    pub fn scanned_inert_spans(&self) -> &[Span] {
        &self.carrier_spans.scanned_inert
    }

    /// The `yield` carriers (a `Statements{Inert}` whose body is the yield's
    /// recovered operands), each with the locals it passes directly — a
    /// positional argument or a keyword's value that is a bare local read
    /// (upstream #3347, `OpaqueMutation.local_arguments`). `super` shares
    /// the carrier kind and is not listed.
    pub fn yield_spans(&self) -> &[(Span, Vec<String>)] {
        &self.carrier_spans.yields
    }

    /// The argument shape of the hand-off at `node` (a `Node::Call` or a
    /// `super`/`yield` `Statements{Inert}` carrier), when it hands anything.
    pub fn hand_off(&self, node: NodeId) -> Option<&super::HandOff> {
        self.carrier_spans
            .hand_offs
            .binary_search_by_key(&node, |h| h.node)
            .ok()
            .map(|i| &self.carrier_spans.hand_offs[i])
    }

    /// Whether `span` is exactly a bare-regexp condition's (`if /re/`,
    /// `MatchLastLineNode` / `InterpolatedMatchLastLineNode`): a match
    /// against `$_` that rebinds the frame's match globals.
    pub fn is_match_last_line(&self, span: Span) -> bool {
        self.carrier_spans.match_last_line.binary_search(&span).is_ok()
    }

    /// Whether `span` is a `__FILE__` (`SourceFileNode`) leaf.
    pub fn is_source_file(&self, span: Span) -> bool {
        self.carrier_spans.source_files.binary_search(&span).is_ok()
    }

    /// The `(argument, owning body)` span pairs of valued `next`s under
    /// a lexical loop — `DeadPositions::mutation_reaches` consumes them:
    /// the argument's marks land post-loop through the fixpoint join but
    /// never reach a use the owning body still contains
    /// (rigor-rs#363 review).
    pub fn next_arg_spans(&self) -> &[(Span, Span)] {
        &self.carrier_spans.next_args
    }

    /// The statically renderable constant name of `id` — the lowering's
    /// analogue of the reference's `static_class_name`
    /// (`inference/narrowing.rb`). `None` for every operand that helper reads
    /// as nil: a non-constant node, a dynamic base (`k::C`, `self::C`), an
    /// empty lenient render, or a constant the lowering unwrapped out of a
    /// single-statement parentheses node. `rooted` is deliberately not a
    /// staticness condition: `::C` is still a static spelling, and the
    /// caller's resolver decides what the root marker means.
    pub fn static_const(&self, id: NodeId) -> Option<ConstName> {
        let Node::ConstantRead { name, dynamic_base, self_anchored, .. } = self.get(id) else {
            return None;
        };
        (!name.is_empty()
            && !*dynamic_base
            && !*self_anchored
            && !self.paren_unwrapped(id))
        .then(|| name.clone())
    }

    /// Whether `id` is a node a `(e)` single-statement parens unwrapped to —
    /// the reference's syntax-level test (`ParenthesesNode` is not `NilNode`)
    /// a literal-discriminating consumer must honor. See
    /// [`Self::paren_unwrapped`].
    pub fn paren_unwrapped(&self, id: NodeId) -> bool {
        self.paren_unwrapped
            .binary_search(&id.0)
            .is_ok()
    }

    /// The `(`…`)` span an unwrapped id replaced, if any — the anchor the
    /// reference's `ParenthesesNode` gives a predicate diagnostic
    /// (rigor-rs#468).
    pub fn paren_span(&self, id: NodeId) -> Option<(usize, usize)> {
        self.paren_spans
            .binary_search_by_key(&id.0, |(i, _, _)| *i)
            .ok()
            .map(|i| (self.paren_spans[i].1, self.paren_spans[i].2))
    }

    /// Whether `id` is the `BeginRescue` carrier a MULTI-STATEMENT
    /// parenthesized group lowered to. `ReceiverAlias.candidates` reads a
    /// `ParenthesesNode`'s last statement; a real `begin`/`rescue` on the
    /// same carrier shape (or an `in`/`else` reused carrier) names NO
    /// local, so that walk must not unwrap the same way (rigor-rs#603).
    pub fn is_paren_carrier(&self, id: NodeId) -> bool {
        self.carrier_spans
            .paren_carrier_ids
            .binary_search(&id.0)
            .is_ok()
    }

    /// Whether `id` is the `Statements{Recovered}` carrier a `rescue`
    /// MODIFIER lowered to. Upstream `selection_branches` yields the may-be
    /// locals of `[expression, rescue_expression]` — the carrier's
    /// recovered children are exactly those two operands' contents. Other
    /// `Recovered` carriers (`super`, splats, `defined?`) name nothing
    /// (rigor-rs#603).
    pub fn is_rescue_modifier(&self, id: NodeId) -> bool {
        self.carrier_spans
            .rescue_modifier_ids
            .binary_search(&id.0)
            .is_ok()
    }

    /// The fallback span belonging to a rescue-modifier carrier itself.
    /// Unlike [`Self::in_rescue_modifier_fallback`], this is carrier-precise:
    /// nested modifiers cannot leak one another's boundary.
    pub fn rescue_modifier_fallback(&self, id: NodeId) -> Option<Span> {
        self.carrier_spans
            .rescue_modifier_fallbacks
            .iter()
            .find(|(carrier, _)| *carrier == id.0)
            .map(|(_, fallback)| *fallback)
    }

    /// Whether `span` sits inside the rescue_expression half of a `rescue`
    /// modifier. The carrier's recovered children flatten both operands, so
    /// consumers that model the fallback's separate error-info frame need
    /// this source boundary rather than the child list.
    pub fn in_rescue_modifier_fallback(&self, span: Span) -> bool {
        self.carrier_spans
            .rescue_modifier_fallbacks
            .iter()
            .any(|(_, fallback)| fallback.0 <= span.0 && span.1 <= fallback.1)
    }

    /// Whether `span` sits inside a `rescue` MODIFIER carrier
    /// ([`Self::is_rescue_modifier`]) that itself lies within `within` —
    /// either operand: the expression may raise before `span` runs, and
    /// the rescue expression runs only when it does. O(rescue modifiers).
    pub fn in_rescue_modifier_within(&self, span: Span, within: Span) -> bool {
        self.carrier_spans.rescue_modifier_ids.iter().any(|&id| {
            let s = self.nodes[id as usize].span();
            within.0 <= s.0 && s.1 <= within.1 && s.0 <= span.0 && span.1 <= s.1 && s != span
        })
    }

    /// Whether `id` is the `BeginRescue` carrier an `else` clause lowered
    /// to. `ReceiverAlias.candidates` unwraps an `ElseNode` to its
    /// statements' last statement; a real `begin`/`rescue` on the same
    /// carrier shape names NO local (rigor-rs#603).
    pub fn is_else_carrier(&self, id: NodeId) -> bool {
        self.carrier_spans
            .else_carrier_ids
            .binary_search(&id.0)
            .is_ok()
    }

    /// Upstream v0.4.1 — this file's [`AncestryFacts`]: the mixin edges,
    /// definers and visibility slots the direct-statement harvest cannot
    /// vouch for.
    pub fn ancestry_facts(&self) -> &AncestryFacts {
        &self.ancestry_facts
    }

    /// Every `(arena id, bound names)` of a recovered child lowered under a
    /// crossed `BlockNode`/`LambdaNode` — see [`ClosureTables::bindings`].
    /// Consumers needing "is `id` the root of a shadowed subtree" test these;
    /// the names apply to `id` and every node reachable below it.
    pub fn closure_bindings(&self) -> &[(u32, Vec<String>)] {
        &self.closures.bindings
    }

    /// The enclosing locals an unentered closure crossed to reach recovered
    /// child `id` writes — empty unless `id` was lowered under a `super` /
    /// forwarding-`super` block or a lambda in a never-evaluated operand that
    /// writes an enclosing local. The reference reads each such local as
    /// `Dynamic[top]` everywhere under `id` (`closure_scope`), so a flow pass
    /// descending `id` must drop these names from its env (rigor-rs#493).
    pub fn closure_widened_names(&self, id: NodeId) -> &[String] {
        let widened = &self.closures.widened;
        widened
            .binary_search_by_key(&id.0, |(k, _)| *k)
            .ok()
            .map(|i| widened[i].1.as_slice())
            .unwrap_or(&[])
    }

    /// The bound names recorded for recovered child `id` — empty unless `id`
    /// was lowered under a crossed block/lambda. A flow pass descending `id`
    /// must first drop these names from its env: the local they name inside is
    /// the closure's own, never the shadowed outer binding.
    pub fn closure_bound_names(&self, id: NodeId) -> &[String] {
        let bindings = &self.closures.bindings;
        bindings
            .binary_search_by_key(&id.0, |(k, _)| *k)
            .ok()
            .map(|i| bindings[i].1.as_slice())
            .unwrap_or(&[])
    }

    /// Resolve a handle to its owned node.
    pub fn get(&self, id: NodeId) -> &Node {
        &self.nodes[id.0 as usize]
    }

    /// The root `Program` node id.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Number of owned nodes in the arena.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the arena is empty. Never true after a successful [`lower`].
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Iterate `(NodeId, &Node)` over the arena in id order. Rules use this to
    /// walk every node in a single converged pass (ADR-0005).
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &Node)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (NodeId(i as u32), n))
    }
}

/// Lower a borrowed Prism [`ParseResult`] into the owned, `NodeId`-indexed AST
/// (ADR-0012), with NO filesystem identity — the AST gets a fresh
/// [`FileKey::anonymous`]. Use [`lower_with_key`] whenever the caller knows which
/// file the bytes came from; a pathless key cannot match a re-lowering of the
/// same file, which is what the per-file constant gate compares.
pub fn lower(result: &ParseResult<'_>) -> LoweredAst {
    lower_with_key(result, FileKey::anonymous())
}

/// Lower a borrowed Prism [`ParseResult`] under an explicit [`FileKey`]. Walks
/// the tree once; unhandled Prism nodes become [`Node::Other`] so the walk is
/// total and never panics on a novel construct (ADR-0016 never-crash posture).
pub fn lower_with_key(result: &ParseResult<'_>, file_key: FileKey) -> LoweredAst {
    let source = result.source();
    // Byte offset of every line start, so a node's 1-based line is a binary
    // search (used to precompute Hash-key lines for `flow.duplicate-hash-key`,
    // whose message embeds the first occurrence's line — the rule is source-free).
    let mut line_starts: Vec<usize> = vec![0];
    for (i, &b) in source.iter().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let mut builder = Builder {
        nodes: Vec::new(),
        source,
        line_starts,
        paren_unwrapped: Vec::new(),
        paren_spans: std::collections::HashMap::new(),
        paren_carriers: Vec::new(),
        rescue_modifier_carriers: Vec::new(),
        rescue_modifier_fallbacks: Vec::new(),
        else_carriers: Vec::new(),
        closure_bindings: Vec::new(),
        closure_widened: Vec::new(),
        recovery_joined: 0,
        recovery_blocked: 0,
        recovery_iterative: 0,
        recovery_next_sink: 0,
        recovery_suppressed: 0,
        typed_depth: 0,
        dead_operand: 0,
        closure_depth: 0,
        scanned_inert_spans: Vec::new(),
        yield_spans: Vec::new(),
        hand_offs: Vec::new(),
        blocked_spans: Vec::new(),
        discarded_spans: Vec::new(),
        blocked_iterative_spans: Vec::new(),
        lexical_loop: 0,
        unmasked_loop: 0,
        locals_only_spans: Vec::new(),
        bare_locals_only_spans: Vec::new(),
        block_break_locals_only_spans: Vec::new(),
        iterated_body_spans: Vec::new(),
        lexical_loop_bodies: Vec::new(),
        next_arg_spans: Vec::new(),
    };
    let root_prism = result.node();
    let root = builder.lower_node(&root_prism);
    let const_tables = Box::new(ConstTables {
        mutations: collect_const_mutations(&root_prism),
        writes: collect_const_writes(&root_prism),
    });
    let (element_mutations, element_read_paths) = super::element_mutation::collect(&root_prism);
    let mut ancestry_facts = Box::new(collect_ancestry_facts(&root_prism));
    ancestry_facts.required_features = super::ancestry_facts::required_vendored_features(source);
    ancestry_facts.rebind =
        super::rebind_sites::collect(&root_prism, &ancestry_facts.declared_names);
    ancestry_facts.required_segments = super::ancestry_facts::required_feature_segments(source);
    let mut local_read_starts: Vec<usize> = builder
        .nodes
        .iter()
        .filter(|n| matches!(n, Node::LocalVariableRead { .. }))
        .map(|n| n.span().0)
        .collect();
    local_read_starts.sort_unstable();
    let inert_spans: Vec<Span> = builder
        .nodes
        .iter()
        .filter_map(|n| match n {
            Node::Statements { kind: StatementsKind::Inert, span, .. } => Some(*span),
            _ => None,
        })
        .collect();
    let mut paren_carrier_ids = builder.paren_carriers;
    paren_carrier_ids.sort_unstable();
    let mut rescue_modifier_ids = builder.rescue_modifier_carriers;
    rescue_modifier_ids.sort_unstable();
    let mut rescue_modifier_fallbacks = builder.rescue_modifier_fallbacks;
    rescue_modifier_fallbacks.sort_unstable_by_key(|(id, _)| *id);
    let mut else_carrier_ids = builder.else_carriers;
    else_carrier_ids.sort_unstable();
    let inline_rbs = Box::new(inline_rbs::compute(result, source, &builder.nodes, &builder.line_starts));
    let carrier_spans = Box::new(CarrierSpans {
        paren_carrier_ids,
        rescue_modifier_ids,
        rescue_modifier_fallbacks,
        else_carrier_ids,
        inert: inert_spans,
        scanned_inert: builder.scanned_inert_spans,
        yields: builder.yield_spans,
        hand_offs: {
            let mut v = builder.hand_offs;
            v.sort_unstable_by_key(|h| h.node);
            v
        },
        source_files: collect_source_file_spans(&root_prism),
        blocked: builder.blocked_spans,
        iterative_blocked: builder.blocked_iterative_spans,
        discarded: builder.discarded_spans,
        locals_only: builder.locals_only_spans,
        bare_locals_only: builder.bare_locals_only_spans,
        block_break_locals_only: builder.block_break_locals_only_spans,
        iterated_bodies: builder.iterated_body_spans,
        next_args: builder.next_arg_spans,
        match_last_line: collect_match_last_line_spans(&root_prism),
        line_index: Arc::new(LineIndex::from_starts(builder.line_starts, source.len())),
        uid: NEXT_AST_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    });
    let mut paren_unwrapped = builder.paren_unwrapped;
    paren_unwrapped.sort_unstable();
    let mut closure_bindings: Vec<(u32, Vec<String>)> = builder
        .closure_bindings
        .into_iter()
        .map(|(id, bound)| (id.0, bound))
        .collect();
    closure_bindings.sort_unstable_by_key(|(id, _)| *id);
    let mut closure_widened: Vec<(u32, Vec<String>)> = builder
        .closure_widened
        .into_iter()
        .map(|(id, names)| (id.0, names))
        .collect();
    closure_widened.sort_unstable_by_key(|(id, _)| *id);
    LoweredAst {
        nodes: builder.nodes,
        root,
        file_key,
        const_tables,
        element_mutations,
        element_read_paths: element_read_paths.into_boxed_slice(),
        local_read_starts,
        carrier_spans,
        paren_unwrapped,
        paren_spans: {
            let mut v: Vec<(u32, usize, usize)> =
                builder.paren_spans.into_iter().map(|(id, (a, b))| (id, a, b)).collect();
            v.sort_unstable_by_key(|(id, _, _)| *id);
            v.into_boxed_slice()
        },
        closures: Box::new(ClosureTables {
            bindings: closure_bindings,
            widened: closure_widened,
        }),
        ancestry_facts,
        inline_rbs,
    }
}

/// The sorted spans of every `SourceFileNode` (`__FILE__`) in the file.
fn collect_source_file_spans(root: &crate::ruby_prism::Node<'_>) -> Vec<Span> {
    use crate::ruby_prism::{self, Visit};
    struct Walk(Vec<Span>);
    impl<'pr> Visit<'pr> for Walk {
        fn visit_source_file_node(&mut self, node: &ruby_prism::SourceFileNode<'pr>) {
            self.0.push(super::span_of(&node.location()));
            ruby_prism::visit_source_file_node(self, node);
        }
    }
    let mut walk = Walk(Vec::new());
    walk.visit(root);
    let mut spans = walk.0;
    spans.sort_unstable();
    spans.dedup();
    spans
}

/// The sorted spans of every `MatchLastLineNode` /
/// `InterpolatedMatchLastLineNode` (a bare `/re/` condition) in the file.
fn collect_match_last_line_spans(root: &crate::ruby_prism::Node<'_>) -> Vec<Span> {
    use crate::ruby_prism::{self, Visit};
    struct Walk(Vec<Span>);
    impl<'pr> Visit<'pr> for Walk {
        fn visit_match_last_line_node(&mut self, node: &ruby_prism::MatchLastLineNode<'pr>) {
            self.0.push(super::span_of(&node.location()));
            ruby_prism::visit_match_last_line_node(self, node);
        }
        fn visit_interpolated_match_last_line_node(
            &mut self,
            node: &ruby_prism::InterpolatedMatchLastLineNode<'pr>,
        ) {
            self.0.push(super::span_of(&node.location()));
            ruby_prism::visit_interpolated_match_last_line_node(self, node);
        }
    }
    let mut walk = Walk(Vec::new());
    walk.visit(root);
    walk.0.sort_unstable();
    walk.0
}
