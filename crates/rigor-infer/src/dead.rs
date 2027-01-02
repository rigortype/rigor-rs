//! Provably-dead positions (rigor-rs#368): the spans whose writes the
//! reference never lets bind for a later read, and whose predicate subjects
//! read as `Bot`.
//!
//! Two mechanisms, both from `statement_evaluator.rb`:
//!
//! - **Folded `if`/`unless` arms** — `live_branch_for_if`/`_for_unless`
//!   (`:5005`/`:5012`) discard a branch once `branch_certainty` proves the
//!   predicate. The discarded arm is never evaluated at all: `propagate`
//!   fills every node inside it with the arm's *entry* scope — the predicate's
//!   edge scope — so its own writes are invisible even to reads inside the
//!   arm (`q = nil; if q; s = "y"; s.w; end` is silent on the oracle) and they
//!   never join the continuation (`x = 1; if false; x = "s"; end; x.w` fires
//!   `for 1`). A bare-local predicate subject narrows to `Bot` on the dead
//!   edge (`q = nil; if q; q.w; end` is silent on the oracle); the
//!   narrowing-call shapes (`q == "x"`, `q.is_a?(C)`, `!q`, `a && b`) narrow
//!   the same way or decline — flooring every subject local to `Bot` is
//!   always at or below the reference's edge scope.
//! - **Terminating `rescue` arms** — `collect_rescue_chain_results` joins
//!   only `live_rescues`: an arm `branch_terminates?` drops from the
//!   post-`begin` scope, yet its writes still bind for reads INSIDE the arm
//!   and — probed — inside `ensure` (`begin 1 rescue x = 2; x.w; raise end`
//!   fires `w for 2` on the oracle; the same write leaks into `ensure`).
//!   `branch_unconditionally_exits?` (`:5027`) is `return`, an argument-less
//!   `next`/`break`, an implicit-self `raise`/`throw`/`exit`/`abort`/`fail`
//!   call, a sequence whose tail exits, or an `if`/`unless` whose arms both
//!   exit — plus the literal-tail fold making `raise if helper` exit when
//!   `def helper = true`.
//!
//! The discipline is strict-subset: `dead` only ever withholds a write or a
//! binding, and the certainty tests fold SYNTAX (`expr_scalar`-level pins and
//! literal tails), not env-typed carriers, so a position is only marked dead
//! when the oracle proves it.

use std::collections::HashSet;

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, Span, StatementsKind};

use rigor_types::Scalar;

use crate::block_call::NON_RETURNING_KERNEL_CALLS;
use crate::def_local_marks::is_ivar;
use crate::source_index::DefKind;
use crate::Typer;

/// `outer` contains `inner` — half-open byte spans, equal spans count.
fn contains(outer: Span, inner: Span) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

/// The implicit-self calls `branch_unconditionally_exits?` counts as exits
/// (`EXIT_CALLS`, `statement_evaluator.rb:5025`).
const EXIT_CALLS: &[&str] = &["raise", "throw", "exit", "abort", "fail"];

/// The `scope.self_type` shape a call site's `self` takes — the input
/// `self_type_answers?` (`expression_typer.rb:1541`) dispatches on for the
/// toplevel-`def` bind veto.
#[derive(Clone, Debug)]
pub(crate) enum CallSelf {
    /// `self` is an instance of the qualified class — a `def` body that is
    /// not singleton-side (`self_type_for_method_body` → `Nominal[path]`).
    Instance(String),
    /// `self` is the class object — `def self.x`, any `def` under a
    /// `class <<` frame, a `def <recv>.x` naming the enclosing class, and
    /// every class/module/`class <<` BODY statement
    /// (`self_type_for_class_body` → `Singleton[path]`).
    Singleton(String),
    /// `self_type` is nil — file top level, a `def`/`class <<` whose
    /// class-context path is empty, and `def <receiver>.x` forms the
    /// oracle keeps no modelled `self` for. Nothing vetoes the toplevel
    /// bind there.
    Unmodelled,
}

/// One `rescue` clause of a real `begin`/`rescue`: whether the arm falls
/// through to the post-`begin` join, and the spans that bound "after the
/// begin" and "inside the ensure body".
#[derive(Debug, Clone)]
struct RescueArm {
    /// The clause's own extent (header + body) — clipped at the next
    /// clause's `rescue` keyword / the `else` / `ensure` / `end` boundary,
    /// since Prism's `RescueNode#location` runs to the LAST clause's end.
    span: Span,
    /// The owning `begin`'s protected-body hull — `None` for an empty body.
    /// The reference evaluates every clause from the `begin`'s ENTRY scope
    /// (`collect_rescue_chain_results`,
    /// `statement_evaluator.rb`), so a write in `main` never reaches a read
    /// inside an arm (rigor-rs#386 — `begin q=1 rescue Float(q).w end` is
    /// oracle-silent). A `retry` does not reopen this either:
    /// `widen_entry_for_retry` carries only names the entry already binds.
    main: Option<Span>,
    /// The arm contributes to the continuation only when it falls through —
    /// `false` once `branch_terminates?` drops it from `live_rescues`.
    live: bool,
    /// The owning `begin` node's END byte offset — `use.0 >= end` reads the
    /// post-`begin` scope.
    end: usize,
    /// The ensure body's hull when the `begin` has one — the reference joins
    /// exit scopes *through* ensure, so a live arm's writes reach it.
    ensure: Option<Span>,
}

/// How one local under a folded-dead predicate narrows on the arm's edge —
/// the scope `propagate` fills the arm with (`flow_eval.rs` applies it). The
/// boolean is the polarity the sub-expression holds at on that edge: the arm
/// would have run on the OPPOSITE of the predicate's folded truthiness, and
/// `!` flips it descending.
#[derive(Clone, Debug)]
pub(crate) enum DeadOp {
    /// Bare-local operand — keep the env value's members consistent with the
    /// edge: the truthy edge strips `nil`|`false`, the falsey keeps ONLY
    /// them. `a = "x"; b = nil; if a && b` reads `a` `"x"` and `b` `Bot` on
    /// the oracle — both pinned on `&&`'s truthy edge — while `a || b`'s
    /// truthy edge narrows neither (which one held is ambiguous).
    Bare(bool),
    /// `==`/`!=`/`eql?`/`equal?`/`===` operand — keep iff `scalar == peer`'s
    /// pin matches `eq` (the `==` family collects `eq: polarity`, `!=`
    /// flips). A peer that does not pin declines — keeps the env value.
    Cmp { peer: NodeId, eq: bool },
    /// `q.nil?` receiver — keep iff `scalar is Nil` matches the polarity.
    NilQ(bool),
    /// `q.is_a?(C)`/`kind_of?`/`instance_of?` receiver — keep iff the
    /// carrier's class bears `class` (`instance_of?` exact) matching `holds`.
    Isa {
        class: String,
        exact: bool,
        holds: bool,
    },
}

/// The file's provably-dead positions.
#[derive(Debug, Default, Clone)]
pub(crate) struct DeadPositions {
    /// `(dead arm hull, subjects)` — each subject is a local under the
    /// folded predicate paired with the edge narrowing the arm's polarity
    /// gives it ([`DeadOp`]). Per folded `if`/`unless` arm the reference
    /// never evaluates.
    folded: Vec<(Span, Vec<(String, DeadOp)>)>,
    /// One entry per `rescue` clause of every real `begin`/`rescue`.
    rescue: Vec<RescueArm>,
    /// Every `loop`/`while`/`until`/`for` span — a back-edge carrier: a
    /// write it contains reaches a read it contains on a LATER pass even
    /// when the same-pass scope ordering would drop it.
    loops: Vec<Span>,
    /// The project-aware re-judgment of the lowering's join-dropped spans
    /// (`LoweredAst::discarded_spans`): `None` keeps the lowering's own list
    /// without copying it; `Some` is the filtered list. Unlike `folded`, the
    /// region RUNS — its writes reach reads inside it and die with it at the
    /// join.
    dropped_override: Option<Vec<Span>>,
    /// Whether the lowering's carrier spans are in view. `false` only on the
    /// empty accumulator a re-entrant fold reads before the scan's first
    /// publish: every carrier table reads as empty there.
    carriers: bool,
    /// The spans of the compound attribute writes (`Node::AttrWrite`,
    /// `h.default ||= 0`) inside a `locals_only` argument. At v0.4.7 only
    /// these keep their drop off the post-join scope; a mutator CALL there
    /// (`break h.merge!(…)`, `h.clear`) reaches it like a scanned one
    /// (`flow_writes::break_join_suppresses`).
    locals_only_attr_writes: Vec<Span>,
}

impl DeadPositions {
    /// The evaluated-but-join-dropped spans (rigor-rs#362): a terminated
    /// `if`/`case`/`in`/rescue-clause arm or an exiting `and`/`or` right
    /// side.
    fn dropped<'a>(&'a self, ast: &'a LoweredAst) -> &'a [Span] {
        if !self.carriers {
            return &[];
        }
        self.dropped_override
            .as_deref()
            .unwrap_or_else(|| ast.discarded_spans())
    }

    /// Whether a write at `write` can bind for a read at `use_` — the
    /// reference's live-branch / live-rescue drop (rigor-rs#368).
    ///
    /// A folded-arm write reaches nothing at all (the arm is never
    /// evaluated). A rescue-arm write reaches a read inside its own arm
    /// unconditionally, and a read after the `begin` or inside `ensure` only
    /// when the arm falls through (`live`); reads elsewhere — a sibling arm,
    /// the `else` clause — keep the write, as the reference evaluates them
    /// from the arm's entry scope.
    pub(crate) fn write_reaches(&self, ast: &LoweredAst, write: Span, use_: Span) -> bool {
        if self.folded.iter().any(|(d, _)| contains(*d, write)) {
            return false;
        }
        // rigor-rs#362 — a write in an evaluated-but-join-dropped position
        // reaches reads inside its own region (the arm evaluates —
        // `if c; h.default ||= 0; h[:a].f; return; end` sees the widening
        // in-arm) but nothing outside it: the join drops the arm's scope,
        // so the continuation keeps the prior narrowing. "Inside" must
        // START before the region's end — a zero-width continuation probe
        // at (end, end) would otherwise count as in-region and let the
        // dead arm's writes reach the post-scope (`c && (w; return)`,
        // where the dropped RHS ends at the statement's own end).
        if self
            .dropped(ast)
            .iter()
            .any(|&d| contains(d, write) && !(d.0 <= use_.0 && use_.0 < d.1))
        {
            return false;
        }
        // A write in a `begin`'s protected body never reaches a read inside
        // one of that begin's `rescue` clauses — the clause evaluates from
        // the entry scope, so it binds nothing there (`begin q=1 rescue
        // Float(q).w end`, rigor-rs#386); a `retry` carries only
        // entry-bound names (`widen_entry_for_retry`), which arrive via
        // their own pre-`begin` writes anyway. Two refinements:
        //   - The use must START inside the clause: the last clause's
        //     clipped span ends at the `begin`'s own end, so a zero-width
        //     probe at (end, end) — the post-`begin` continuation site
        //     flow_eval queries — would otherwise count as "inside the
        //     clause" and suppress the main hull's mutations from widening
        //     the post-`begin` state.
        //   - A loop back-edge reopens the boundary: when a `loop`/`while`/
        //     `until`/`for` holds BOTH the write and the clause read, the
        //     write lands in the NEXT pass's entry scope (`while c; begin
        //     q=1 rescue q.f end; end` — `q` is `nil | 1` there and
        //     declines, rigor-rs#386 review).
        if self.rescue.iter().any(|a| {
            a.span.0 <= use_.0
                && use_.0 < a.span.1
                && a.main.is_some_and(|m| contains(m, write))
                && !self
                    .loops
                    .iter()
                    .any(|&l| contains(l, write) && contains(l, use_))
        }) {
            return false;
        }
        // A `for`'s `break` argument is `bare_locals_only` — `eval_for`
        // runs no writeback and joins the argument's discarded scope for
        // locals only, so a write inside it lands on the post-loop join
        // (`for i in [1]; break (h = {}); end; h.frob` reads `1 | {}`
        // on the oracle) and on the argument's own evaluated scope, but
        // NEVER on a read the owning `for` body still contains
        // (`h[:a].inbody` after `break (h = {})` keeps the `"s" | 1`
        // record — rigor-rs#411). "Owning" is the SMALLEST loop carrier
        // holding the write: a read later in an OUTER loop's body
        // (`while c; for i; break (h = {}); end; h.f; end`) does see the
        // landed scope. A `while`/`until` `break` argument's rebind
        // still reaches in-body reads — its fixpoint replays it.
        let bare: &[Span] = if self.carriers { ast.bare_locals_only_spans() } else { &[] };
        if bare.iter().any(|&b| contains(b, write))
            // The argument's own evaluated scope is exempt, not ANY
            // bare span — a sibling `break` argument reads the body's
            // env, not this argument's discarded one.
            && !bare.iter().any(|&b| contains(b, write) && contains(b, use_))
            && self
                .loops
                .iter()
                .filter(|&&l| contains(l, write))
                .min_by_key(|l| l.1 - l.0)
                // The use must START inside the owning loop: a zero-width
                // continuation probe at (end, end) sits at the `for`'s
                // own end, where the argument's landed scope DOES apply
                // (the post-loop join carries it).
                .is_some_and(|&l| l.0 <= use_.0 && use_.0 < l.1)
        {
            return false;
        }
        // A rebind inside a BLOCK/LAMBDA body's `break` argument joins
        // `join_block_break_bindings` — locals-only, so it lands on the
        // post-call scope (and nowhere inside the block body that holds
        // the argument, not even inside the argument's own tail — the
        // reference reads the pre-`break` env there: `each { break
        // (h = {}; h.m) }` fires `m` for the OLD `h`, rigor-rs#407).
        // The owning carrier is the SMALLEST iterated body holding the
        // write — the block body itself; a read later in an OUTER
        // loop's body still sees the landed scope.
        if self.carriers
            && ast.block_break_locals_only_spans().iter().any(|&b| contains(b, write))
            && ast
                .iterated_body_spans()
                .iter()
                .filter(|&&b| contains(b, write))
                .min_by_key(|b| b.1 - b.0)
                .is_some_and(|&b| b.0 <= use_.0 && use_.0 < b.1)
        {
            return false;
        }
        if let Some(arm) = self.rescue.iter().find(|a| contains(a.span, write)) {
            // "Inside the arm" must start BEFORE its clipped end: the last
            // clause's span runs to the `begin`'s own `end`, so a zero-width
            // post-`begin` probe at (end, end) would otherwise count as
            // in-arm and let a dead arm's write reach the continuation
            // (`x = 1; begin 2 rescue x = "s" raise end; x.w` fires
            // `for 1` on the oracle — the arm never lands, rigor-rs#362).
            return (use_.0 < arm.span.1 && contains(arm.span, use_))
                || (arm.live
                    && (use_.0 >= arm.end || arm.ensure.is_some_and(|e| contains(e, use_))));
        }
        true
    }

    /// `write_reaches` for a content-writeback-SCANNED mutation (a
    /// `CONTENT_MUTATORS` call or an index-write form on a bare local —
    /// `content_mutation_target`): the write's own position may never
    /// land — a folded arm, a join-dropped `break`-terminated clause —
    /// but an enclosing iterated body's textual scan applies its drop
    /// to the post-body scope anyway (`while c; begin; raise; rescue;
    /// break h[:a] = 9; end; end` drops `h[:a]` on the oracle —
    /// rigor-rs#363 review). A read inside the same body evaluates
    /// normally and keeps the prior record, so the exemption only holds
    /// for a `use_` the body does not contain.
    pub(crate) fn mutation_reaches(
        &self,
        ast: &LoweredAst,
        write: Span,
        use_: Span,
        scanned: bool,
    ) -> bool {
        if !self.carriers {
            return self.write_reaches(ast, write, use_);
        }
        let iterated = ast.iterated_body_spans();
        // A write inside a `locals_only` `break` argument lands on the
        // argument's discarded scope — for a SCANNED method the
        // writeback rebind carries the drop to the post-join scope, but
        // ONLY there: every use the iterated body still contains — a
        // read inside the argument itself, inside a SIBLING `break`
        // argument, a later in-body or `ensure` read — keeps the record
        // (`while c; break (h[:a] = 9; h[:a].m); break (h[:a] = 8;
        // h[:a].n); end` fires `m` and `n` on the oracle, declines
        // post-loop — rigor-rs#363 review). A non-scanned write's drop
        // lands nowhere at all.
        // A mutation inside a BLOCK/LAMBDA body's `break` argument:
        // `join_block_break_bindings` drops every scope effect — the
        // widening lands NOWHERE (`each { break h.merge!(…) }` keeps
        // `h[:a]`'s record on the oracle — rigor-rs#407) — except a
        // scan-visible mutation, whose drop `content_writeback_block_
        // captures` still applies past the SMALLEST iterated body
        // holding the write (the block body: `each { break h[:a] = 9 }`
        // declines post-call). A nested iterated body inside the
        // argument does not widen the reach — the owning block body
        // bound is the minimum, so a `for` inside the argument keeps
        // the suppression.
        if ast.block_break_locals_only_spans().iter().any(|&b| contains(b, write)) {
            return scanned
                && iterated
                    .iter()
                    .filter(|&&b| contains(b, write))
                    .min_by_key(|b| b.1 - b.0)
                    .is_some_and(|&b| !(b.0 <= use_.0 && use_.0 < b.1));
        }
        if ast.locals_only_spans().iter().any(|&l| contains(l, write)) {
            return (scanned || !self.locals_only_attr_writes.contains(&write))
                && iterated.iter().any(|&b| contains(b, write) && !contains(b, use_));
        }
        // A valued `next` argument joins the iteration fixpoint — its
        // marks DO land on the post-loop scope (`next h[:a] = 9`
        // declines post-loop) — but a use the owning body still
        // contains evaluates pre-join and keeps the record
        // (`while c; next (h[:a] = 9; h[:a].m); end` fires in-argument;
        // `h[:a].before; next h[:a] = 9` fires — rigor-rs#363 review).
        if ast
            .next_arg_spans()
            .iter()
            .any(|&(a, b)| contains(a, write) && contains(b, use_))
        {
            return false;
        }
        // A scanned-inert operand (`END { }`/`BEGIN { }`/`super(…)`/
        // `yield(…)` inside an iterated body) never evaluates — the mark
        // reaches a use ONLY through the writeback text scan, i.e. past
        // the body's join: `while c; END { h[:a] = 9 }; break; end`
        // declines post-loop while `END { h[:a] = 9; h[:a].m }` keeps
        // the record inside the operand (rigor-rs#363 review).
        if ast.scanned_inert_spans().iter().any(|&s| contains(s, write)) {
            return scanned
                && iterated.iter().any(|&b| contains(b, write) && !contains(b, use_));
        }
        self.write_reaches(ast, write, use_)
            || (scanned
                && !ast.bare_locals_only_spans().iter().any(|&s| contains(s, write))
                && iterated.iter().any(|&b| contains(b, write) && !contains(b, use_)))
    }

    /// Whether `span` lies inside an iterated body's writeback-scan
    /// region — for the keep-the-mark question the folded-arm retain asks
    /// before any use site is known.
    pub(crate) fn inside_iterated(&self, ast: &LoweredAst, span: Span) -> bool {
        self.carriers && ast.iterated_body_spans().iter().any(|&b| contains(b, span))
    }

    /// Whether `span` sits inside a folded-dead arm — for questions with no
    /// use site (`definitely_assigns`, the `entry_descend` arm walk).
    pub(crate) fn covers(&self, span: Span) -> bool {
        self.folded.iter().any(|(d, _)| contains(*d, span))
    }

    /// Whether `hull` IS one of the folded-dead arm hulls — `entry_descend`
    /// compares the arm it is about to walk against the recorded set.
    pub(crate) fn arm_dead(&self, hull: Option<Span>) -> bool {
        hull.is_some_and(|h| self.folded.iter().any(|(d, _)| *d == h))
    }

    /// Whether any folded-dead arm exists — `check_env_at`'s boundary pass
    /// only records when one could matter.
    pub(crate) fn has_folded(&self) -> bool {
        !self.folded.is_empty()
    }

    /// Replace the rescue-liveness half with the evaluator's
    /// `live_rescues` answers. The walker still owns the folded/dead-span
    /// tables; S10 only moves the exception-control-flow judgment across.
    /// Keys are original clause spans, while `RescueArm::span` is clipped at
    /// the next clause/else/ensure boundary, so the clause start is the
    /// stable join key.
    pub(crate) fn with_evaluator_rescue_live(
        &self,
        live: &std::collections::HashMap<Span, bool>,
    ) -> Self {
        let mut out = self.clone();
        for arm in &mut out.rescue {
            if let Some((_, is_live)) = live.iter().find(|(span, _)| span.0 == arm.span.0) {
                arm.live = *is_live;
            }
        }
        out
    }

    /// Whether any real `rescue` clause exists — its sites need the
    /// boundary replay (the arm's own bindings and `=> e`), not the flat
    /// env (`rescue => e; e.w` fires `w for StandardError` on the oracle).
    pub(crate) fn has_rescue(&self) -> bool {
        !self.rescue.is_empty()
    }

    /// Whether `site` sits inside a `rescue` clause's own span — where the
    /// boundary replay (not the flat env) carries the arm's bindings.
    pub(crate) fn in_rescue(&self, site: Span) -> bool {
        self.rescue.iter().any(|a| contains(a.span, site))
    }

    /// The predicate-subject locals a site inside a folded-dead arm narrows
    /// — the reference's `propagate` fill of the dead edge's scope, as
    /// `(name, op)` pairs [`flow_eval`][crate::flow_eval] applies against
    /// the arm's env.
    pub(crate) fn subjects_at(&self, site: Span) -> Option<&[(String, DeadOp)]> {
        self.folded
            .iter()
            .find(|(d, _)| contains(*d, site))
            .map(|(_, subjects)| subjects.as_slice())
    }
}

/// The hull covering a statement list's spans, or `None` for an empty arm.
pub(crate) fn body_hull(ast: &LoweredAst, body: &[NodeId]) -> Option<Span> {
    let lo = body.iter().map(|&s| ast.get(s).span().0).min()?;
    let hi = body.iter().map(|&s| ast.get(s).span().1).max()?;
    Some((lo, hi))
}

impl<'i> Typer<'i> {
    /// The lowering's join-dropped arms ([`LoweredAst::discarded_spans`])
    /// re-judged against the project. The parse-time judge reads a
    /// receiverless `raise`/`fail`/`exit`/`abort`/`throw` as an exit
    /// wherever it sits, but the reference reads it SYNTACTICALLY only at
    /// an arm's own tail (`branch_unconditionally_exits?`); elsewhere — an
    /// `else` arm, a `case` arm, a nested `if`'s arms, a write's value —
    /// the arm terminates only when it types `bot`, and a project toplevel
    /// `def raise; end` types the call `nil` (rigor-rs#966: `def raise;
    /// end; begin …; rescue; x = "e"; if c; raise; else; raise; end; end`
    /// keeps the clause live on the oracle). An arm the project-aware
    /// judges ([`crate::class_narrowing::branch_terminates`] and its value
    /// twin) find live is no longer dropped — its writes reach the join,
    /// the decline side. Without a project toplevel `def` of an exit name
    /// nothing changes, so the walk is skipped.
    fn typed_discarded_spans(&self, ast: &LoweredAst) -> Option<Vec<Span>> {
        use crate::class_narrowing::{branch_terminates, value_branch_terminates};
        let spans = ast.discarded_spans();
        if spans.is_empty() || !EXIT_CALLS.iter().any(|m| self.source.is_project_toplevel_def(m)) {
            return None;
        }
        let body_span = |body: &[NodeId]| match (body.first(), body.last()) {
            (Some(&f), Some(&l)) => Some((ast.get(f).span().0, ast.get(l).span().1)),
            _ => None,
        };
        let mut live: Vec<Span> = Vec::new();
        let mut judge = |span: Option<Span>, exits: &dyn Fn() -> bool| {
            if let Some(sp) = span {
                if spans.contains(&sp) && !exits() {
                    live.push(sp);
                }
            }
        };
        // F1 S2b: each arm's syntactic half comes from `exits`, on the
        // subject shape the reference caller hands `branch_terminates?`
        // (statement list, raw subsequent, arm node, operand node); the
        // project-aware legacy type walk stays the `Bot` half. With the
        // switch off, the legacy syntactic walks answer instead.
        let switch = crate::exits::switch_on();
        let value = |body: &[NodeId]| value_branch_terminates(self, ast, body);
        let body_exits = |body: &[NodeId]| {
            if switch {
                crate::exits::body_terminates_with(ast, body, || value(body))
            } else {
                branch_terminates(self, ast, body)
            }
        };
        let node_exits = |node: NodeId, legacy_syntactic: bool| {
            if switch {
                crate::exits::node_terminates_with(ast, node, || value(&[node]))
            } else if legacy_syntactic {
                branch_terminates(self, ast, &[node])
            } else {
                value(&[node])
            }
        };
        for (_, n) in ast.iter() {
            match n {
                Node::If { then_body, else_body, .. } => {
                    judge(body_span(then_body), &|| body_exits(then_body));
                    judge(body_span(else_body), &|| {
                        if switch {
                            crate::exits::subsequent_terminates_with(ast, else_body, || {
                                value(else_body)
                            })
                        } else {
                            value(else_body)
                        }
                    });
                }
                Node::BeginRescue { clauses, .. } => {
                    for c in clauses {
                        let exits = !c.body.is_empty() && body_exits(&c.body);
                        judge(body_span(&c.body), &|| exits);
                        for &e in &c.exceptions {
                            judge(Some(ast.get(e).span()), &|| exits);
                        }
                    }
                }
                Node::Case { branches, else_body, .. } => {
                    for &b in branches {
                        judge(Some(ast.get(b).span()), &|| node_exits(b, false));
                    }
                    // The raw `ElseNode` is never a syntactic exit.
                    judge(body_span(else_body), &|| value(else_body));
                }
                Node::Logical { right, .. } => {
                    judge(Some(ast.get(*right).span()), &|| node_exits(*right, true));
                }
                _ => {}
            }
        }
        let out: Vec<Span> = spans.iter().copied().filter(|sp| !live.contains(sp)).collect();
        (out.as_slice() != spans).then_some(out)
    }

    /// Compute the file's [`DeadPositions`], memoized on the [`Typer`] per
    /// `ast` identity. `seen` is the shared `expr_scalar` recursion cap.
    ///
    /// Folding a predicate consults `local_reach`, which itself needs the
    /// dead set — a `dead_positions` → `expr_truthiness` → `local_reach` →
    /// `dead_positions` cycle that would otherwise not converge (the `seen`
    /// cap bounds DEPTH but not the per-predicate branching of the recompute).
    /// A re-entrant call therefore answers with the empty set — "nothing is
    /// dead" is the conservative half, so the walk only ever folds an arm
    /// when the predicate's own reach query cannot recurse back into it.
    pub(crate) fn dead_positions(
        &self,
        ast: &LoweredAst,
        seen: &mut Vec<String>,
    ) -> std::rc::Rc<DeadPositions> {
        let key = ast.uid() as usize;
        if let Some((cached_key, cached)) = &*self.dead_cache.borrow() {
            if *cached_key == key {
                return cached.clone();
            }
        }
        if self.dead_in_flight.replace(true) {
            // A re-entrant fold sees the arms ALREADY recorded — the walk is
            // source-ordered, so a dead arm whose write can pin a later
            // predicate is in the accumulator by then. Answering empty
            // instead let the dead write reach the pin anyway (`if false;
            // q = nil; end; if q` folded `q` `nil` and killed the LIVE `then`
            // arm — `if q; s = 1; end; Float(s).w` stayed silent while the
            // oracle fires `w` for `Float`). `Rc` clone — O(1) per re-entry.
            return self.dead_partial.borrow().clone();
        }
        let mut dead = DeadPositions {
            dropped_override: self.typed_discarded_spans(ast),
            carriers: true,
            ..Default::default()
        };
        let locals_only = ast.locals_only_spans();
        if !locals_only.is_empty() {
            dead.locals_only_attr_writes = ast
                .iter()
                .filter_map(|(_, n)| match n {
                    Node::AttrWrite { span, .. }
                        if locals_only.iter().any(|&l| contains(l, *span)) =>
                    {
                        Some(*span)
                    }
                    _ => None,
                })
                .collect();
        }
        *self.dead_partial.borrow_mut() = std::rc::Rc::new(DeadPositions::default());
        // rigor-rs#437 fold-order audit (RIGOR_REACH_MEMO_AUDIT): record the
        // truthiness each `if`'s own scan visit answered, then refold every
        // predicate fresh at scan end and panic on a mismatch — a visit that
        // reused a fuel-starved or wrong-context first fold is caught here.
        // Meaningful only for a scan entered with an empty `seen` (a nested
        // scan's visits legitimately read its own stack context).
        // rigor-rs#437 fold-order audit (RIGOR_REACH_MEMO_AUDIT): record the
        // truthiness each `if`'s own scan visit answered AND the partial
        // dead set it answered under, then refold every predicate fresh at
        // scan end against THAT SAME partial set — a visit that reused a
        // fuel-starved or wrong-context first fold is caught. The partial
        // set is recorded per visit because the settled answer CAN differ
        // legitimately across a loop back-edge (`if s` before `if d`'s dead
        // `s = nil` arm records): that is the scan's inherent source-order
        // limit, not a memo bug — flagging it would flake the audit on real
        // corpora.
        // Meaningful only for a scan entered with an empty `seen` (a nested
        // scan's visits legitimately read its own stack context).
        let fold_audit = crate::reach_memo::audit_mode() && seen.is_empty();
        let mut scanned_preds: Vec<(NodeId, Option<bool>, std::rc::Rc<DeadPositions>)> =
            Vec::new();
        // Publish the accumulator to re-entrant callers only where a recursion
        // point follows AND it changed — the publish clones the recorded arms,
        // so doing it per node is O(nodes x arms) on generated-parser files;
        // per recursion point it stays proportional to the fold's own work.
        let mut dirty = false;
        let publish = |dead: &DeadPositions, dirty: &mut bool| {
            if *dirty {
                *self.dead_partial.borrow_mut() = std::rc::Rc::new(dead.clone());
                *dirty = false;
            }
        };
        for (_, n) in ast.iter() {
            match n {
                Node::If {
                    predicate,
                    then_body,
                    else_body,
                    is_unless,
                    ..
                } => {
                    publish(&dead, &mut dirty);
                    // rigor-rs#909 — `branch_certainty` answers the version
                    // guard FIRST (`statement_evaluator.rb:2408`): the scan
                    // marks the arm the reference never evaluates, so its
                    // writes/mutations never reach a use (the flow folds and
                    // the span filter consult the same verdict).
                    let folded_truthy = crate::version_guard::guard_truthiness(ast, *predicate)
                        .or_else(|| self.expr_truthiness(ast, *predicate, seen));
                    if fold_audit {
                        scanned_preds.push((
                            *predicate,
                            folded_truthy,
                            self.dead_partial.borrow().clone(),
                        ));
                    }
                    let Some(truthy) = folded_truthy else {
                        continue;
                    };
                    // `if` runs `then` on truthy; `unless` swaps the arms — the
                    // OTHER arm is dead.
                    let dead_body = if truthy != *is_unless {
                        else_body
                    } else {
                        then_body
                    };
                    if let Some(hull) = body_hull(ast, dead_body) {
                        // The dead arm would have run on the OPPOSITE of the
                        // folded truthiness — `if`'s dead `then` is the
                        // truthy edge's scope.
                        let mut subjects = Vec::new();
                        Self::predicate_edge_locals(ast, *predicate, !truthy, &mut subjects);
                        dead.folded.push((hull, subjects));
                        dirty = true;
                    }
                }
                Node::BeginRescue {
                    body,
                    main_body,
                    clauses,
                    ensure_body,
                    span,
                    ..
                } if !clauses.is_empty() => {
                    let ensure = body_hull(ast, ensure_body);
                    // The protected body reaches NO clause's reads — the
                    // clauses evaluate from the entry scope, and a `retry`
                    // does NOT change that: `widen_entry_for_retry` carries
                    // only names the ENTRY already binds (a body-only write
                    // "reads as Dynamic[top] on the first entry" — the edge
                    // refuses it), so `begin q=1 rescue Float(q).w end` is
                    // oracle-silent even when the clause retries
                    // (rigor-rs#386).
                    let main = body_hull(ast, main_body);
                    // Prism's `RescueNode#location` covers the whole clause
                    // TAIL — clause 1 of two ends at the LAST clause's `end`
                    // — so clip each arm's span to its own extent: the next
                    // clause's `rescue` keyword, else the first `else` or
                    // `ensure` statement, else the `begin`'s own end. Without
                    // the clip a write in a LATER clause `find`s an earlier
                    // clause here and is judged by the earlier arm's `live`.
                    // The flat `body` layout is `main | per-clause
                    // (exceptions then body) | else | ensure`, so the `else`
                    // statements are the span between the clause ids and the
                    // ensure ids.
                    let clause_ids: usize = clauses
                        .iter()
                        .map(|c| c.exceptions.len() + c.body.len())
                        .sum();
                    let else_start = body
                        .get(main_body.len() + clause_ids..body.len() - ensure_body.len())
                        .and_then(|ids| ids.first())
                        .map(|&id| ast.get(id).span().0);
                    for (i, c) in clauses.iter().enumerate() {
                        publish(&dead, &mut dirty);
                        let own_end = clauses
                            .get(i + 1)
                            .map(|n| n.span.0)
                            .or(else_start)
                            .or_else(|| ensure.map(|e| e.0))
                            .unwrap_or(span.1);
                        dead.rescue.push(RescueArm {
                            span: (c.span.0, own_end),
                            main,
                            live: !self.rescue_clause_exits(ast, &c.body, seen),
                            end: span.1,
                            ensure,
                        });
                        dirty = true;
                    }
                }
                Node::Loop { span, .. } => dead.loops.push(*span),
                _ => {}
            }
        }
        if fold_audit {
            for (pred, used, partial) in scanned_preds {
                // Refold against the partial set the visit ran under, with
                // the pred itself marked in-flight — exactly the scan
                // visit's context, so a self-referential reach sees the
                // same re-entry `None`. The panic then catches only folds
                // whose answer depends on WHO computed them, not on how
                // far the scan had walked.
                *self.dead_partial.borrow_mut() = partial;
                let pkey = (ast.uid() as usize, pred.0);
                self.truthy_in_flight.borrow_mut().insert(pkey);
                // rigor-rs#909 — refold the scan's COMPOSITE (guard half
                // first, then the contextual fold) so a guard predicate's
                // context-free answer keeps passing the audit.
                let fresh = crate::version_guard::guard_truthiness(ast, pred)
                    .or_else(|| self.expr_truthiness_fold(ast, pred, &mut Vec::new()));
                self.truthy_in_flight.borrow_mut().remove(&pkey);
                assert_eq!(
                    fresh, used,
                    "rigor-rs#437 fold-order audit: predicate {pred:?} scan visit folded \
                     {used:?} but a fresh refold under the same partial dead set gives \
                     {fresh:?} in {:?}",
                    ast.file_key(),
                );
            }
        }
        self.dead_in_flight.set(false);
        // Evict the scan-time truthiness answers: they read the PARTIAL dead
        // set, so post-scan callers refold against the settled one.
        for key in self.truthy_provisional.borrow_mut().drain() {
            self.truthy_memo.borrow_mut().remove(&key);
            self.truthy_landed.borrow_mut().remove(&key);
        }
        let dead = std::rc::Rc::new(dead);
        *self.dead_cache.borrow_mut() = Some((key, dead.clone()));
        dead
    }

    /// The three-valued truthiness a predicate PROVES without an env — the
    /// syntax-only half of `branch_certainty` (`statement_evaluator.rb:5048`
    /// → `Narrowing.predicate_certainty`, `narrowing.rb:134`). `Some(true)` =
    /// always truthy, `Some(false)` = always falsey, `None` = live on both
    /// edges (the answer for `Bot` and every unfolded carrier).
    ///
    /// Two memos, by the `seen` the fold runs under (rigor-rs#437):
    ///
    /// - **Canonical** (`truthy_memo`): a fold under an EMPTY `seen` — full
    ///   fuel, no membership bias. It is what the `dead_positions` scan's
    ///   own `if` visits and every post-scan top-level caller must see: the
    ///   reference has no backward walk, so a predicate's truthiness is a
    ///   property of its position, not of whichever walk first visited it.
    /// - **Contextual** (`ReachMemo::truthys`, reached for `seen` non-empty):
    ///   a nested fold's answer depends on the stack it ran under — the
    ///   fuel caps and the `seen` membership tests — so it lives in the
    ///   same `(ast, dead)`-epoch, `(pred, seen.len())`-keyed,
    ///   dependency-recorded table as `expr_scalar`, where a hit must
    ///   reproduce a recompute in THIS context. Without it a fold first
    ///   visited deep inside another predicate's walk ran out of fuel,
    ///   memoized `None`, and answered the scan's own later visit (the
    ///   `if d then y = 2 else t = nil end` dead arm that stayed live).
    ///
    /// The fold re-enters through `expr_scalar` → `local_reach` →
    /// `definitely_assigns` → `expr_truthiness`, so without the memo every
    /// `if` on a read's path re-folds every other (the `seen` fuel bounds
    /// DEPTH, not the per-predicate fanout — exponential on real files).
    /// Re-entry to a predicate already folding answers `None`, the
    /// decline side.
    pub(crate) fn expr_truthiness(
        &self,
        ast: &LoweredAst,
        pred: NodeId,
        seen: &mut Vec<String>,
    ) -> Option<bool> {
        let key = (ast.uid() as usize, pred.0);
        // An empty `seen` is context-free only when NOTHING is folding: a
        // call that arrives while other predicates fold (a `&mut Vec::new()`
        // caller inside a reach, e.g. `loop_edges`) can answer differently
        // than a true top-level visit — an ancestor's re-entry `None` would
        // land in the flat memo permanently (design-review of #437). Those
        // calls route to the contextual table, whose dependency record
        // validates the context a hit reproduces.
        let canonical =
            seen.is_empty() && self.truthy_in_flight.borrow().is_empty();
        if canonical {
            if let Some(hit) = self.truthy_memo.borrow().get(&key) {
                return *hit;
            }
        }
        if !self.truthy_in_flight.borrow_mut().insert(key) {
            // The answer holds only while this fold runs: a reach
            // computation that sees it is reused only until then
            // (rigor-rs#422).
            self.note_truthy_reentry(key);
            return None;
        }
        let mut provisional = false;
        let out = if canonical {
            // A canonical fold that runs to completion is memoized, so the
            // reach computations around it depend only on its answer
            // (rigor-rs#422).
            let out =
                self.behind_truthy_barrier(|| self.expr_truthiness_fold(ast, pred, seen));
            self.truthy_memo.borrow_mut().insert(key, out);
            provisional = true;
            out
        } else {
            self.expr_truthy_memo(ast, pred, seen)
        };
        self.truthy_in_flight.borrow_mut().remove(&key);
        // The FIRST completed answer feeds the reach memo's `folding`
        // dependency check (`landed`) — the pre-#437 flat memo's
        // first-completion semantics, kept for entries that saw a re-entry.
        let mut landed = self.truthy_landed.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(e) = landed.entry(key) {
            e.insert(out);
            provisional = true;
        }
        drop(landed);
        // A fold run inside `dead_positions` read the PARTIAL dead set —
        // cache it for the scan's own reuse, but stamp it provisional so the
        // scan's end evicts it and post-scan callers refold against the
        // settled set. Without the in-scan memo the re-entrant fanout is
        // exponential (mail's generated parsers: 1 s to >60 s per file).
        if provisional && self.dead_in_flight.get() {
            self.truthy_provisional.borrow_mut().insert(key);
        }
        out
    }

    /// The actual predicate fold behind [`Typer::expr_truthiness`]'s memo.
    /// `pub(crate)` for [`Typer::expr_truthy_memo`] and the fold-order audit.
    pub(crate) fn expr_truthiness_fold(
        &self,
        ast: &LoweredAst,
        pred: NodeId,
        seen: &mut Vec<String>,
    ) -> Option<bool> {
        let scalar = match ast.get(pred) {
            // A bare-local write's value decides the predicate (`if (q = nil)`).
            Node::LocalVariableWrite { value, .. } => {
                return self.expr_truthiness(ast, *value, seen);
            }
            // `a && b` / `a || b` — `Node::Logical`; the short-circuit folds:
            // `&&` is falsey when either side folds falsey (`u && false` is
            // falsey whatever `u` is — a falsey `u` is itself falsey) and
            // truthy only when both do; `||` mirrors — truthy on either
            // (`u || true` folds truthy), falsey only when both are. An
            // unresolved side keeps the value unknown otherwise (`u && nil`
            // is `u | nil`, not falsey).
            Node::Logical {
                left,
                right,
                is_and,
                ..
            } => {
                let (l, r) = (
                    self.expr_truthiness(ast, *left, seen),
                    self.expr_truthiness(ast, *right, seen),
                );
                return if *is_and {
                    match (l, r) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), rr) => rr,
                        (None, _) => None,
                    }
                } else {
                    match (l, r) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), rr) => rr,
                        (None, _) => None,
                    }
                };
            }
            // An implicit-self no-arg call folds through the interprocedural
            // literal tail (`def helper = true; … raise if helper`) — the same
            // fold `flow_predicate_type` reaches inside a class, extended to a
            // same-file top-level `def` the project table does not key.
            Node::Call {
                receiver: None,
                method,
                args,
                block_body,
                span,
                args_literal_empty_double_splat_tail,
                args_unknown_correspondence,
                ..
            } if block_body.is_empty() => {
                let (qual, kind) = match self.call_self(ast, *span) {
                    CallSelf::Singleton(q) => (q, DefKind::Singleton),
                    CallSelf::Instance(q) => (q, DefKind::Instance),
                    // An unmodelled `self` resolves only the toplevel def —
                    // no class table lookup.
                    CallSelf::Unmodelled => (String::new(), DefKind::Instance),
                };
                let arg_count = crate::source_index::positional_arg_count(
                    *args_literal_empty_double_splat_tail,
                    *args_unknown_correspondence,
                    args.len(),
                );
                if let Some(answer) = self.source.implicit_self_answer_for(
                    self.index,
                    &qual,
                    kind,
                    method,
                    arg_count,
                    false,
                ) {
                    return match answer {
                        crate::source_index::ImplicitSelfAnswer::Literal(scalar) => {
                            Some(!matches!(scalar, Scalar::Nil | Scalar::Bool(false)))
                        }
                        crate::source_index::ImplicitSelfAnswer::Rbs(ret) => match ret {
                            rigor_index::RbsConcreteReturn::Class(name) => Some(!matches!(
                                name.strip_prefix("::").unwrap_or(name),
                                "NilClass" | "FalseClass"
                            )),
                            rigor_index::RbsConcreteReturn::Literal(s) => {
                                Some(!matches!(s, Scalar::Nil | Scalar::Bool(false)))
                            }
                            rigor_index::RbsConcreteReturn::Bool => None,
                            rigor_index::RbsConcreteReturn::Truthy
                            | rigor_index::RbsConcreteReturn::TruthyWithFailedClass => Some(true),
                            rigor_index::RbsConcreteReturn::Falsey
                            | rigor_index::RbsConcreteReturn::FalseyWithFailedClass => Some(false),
                            rigor_index::RbsConcreteReturn::Optimistic(_) => None,
                        },
                    };
                }
                self.file_def_literal(ast, method, *span, seen)
            }
            // A `Const.m` no-arg call folds through the singleton literal-tail
            // table the call-dispatch tier-4c walk records (`def self.off? =
            // !on?` makes `C.off?` fold falsey) — the same answer
            // `flow.always-truthy-condition` already gives for the spelling
            // (rigor-rs#386). Anything unresolved keeps `expr_scalar`'s
            // answer.
            Node::Call {
                receiver: Some(recv),
                method,
                args,
                block_body,
                span,
                args_literal_empty_double_splat_tail,
                args_unknown_correspondence,
                ..
            } if args.is_empty() && block_body.is_empty() => match ast.get(*recv) {
                Node::ConstantRead { name, .. } => self
                    .source
                    .const_singleton_literal_for_call(
                        name,
                        method,
                        crate::source_index::positional_arg_count(
                            *args_literal_empty_double_splat_tail,
                            *args_unknown_correspondence,
                            args.len(),
                        ),
                    )
                    .or_else(|| self.expr_scalar(ast, pred, seen)),
                // `self.class.m` inside a `def` — `self.class` is the
                // enclosing class object itself, so `self.class.off?`
                // folds like `C.off?` (`self_type_for_method_body`).
                // A singleton-side `self` IS the class, so `self.class`
                // is `Class` — decline there.
                Node::Call {
                    receiver: Some(r2),
                    method: m2,
                    args: a2,
                    block_body: b2,
                    ..
                } if m2 == "class"
                    && a2.is_empty()
                    && b2.is_empty()
                    && matches!(ast.get(*r2), Node::SelfExpr { .. }) =>
                {
                    match self.call_self(ast, *span) {
                        CallSelf::Instance(q) => self
                            .source
                            .const_singleton_literal_for_call(&q, method, Some(0)),
                        CallSelf::Singleton(_) | CallSelf::Unmodelled => None,
                    }
                    .or_else(|| self.expr_scalar(ast, pred, seen))
                }
                _ => self.expr_scalar(ast, pred, seen),
            },
            _ => self.expr_scalar(ast, pred, seen),
        };
        scalar.map(|s| !matches!(s, Scalar::Nil | Scalar::Bool(false)))
    }

    /// The folded literal a same-file TOP-LEVEL `def name = <literal tail>`
    /// returns — the `expr_scalar` half of `implicit_self_literal` for the
    /// `definer`-keyed table misses (a `def` at file scope, or an
    /// empty-source `Typer` in tests). Definitions nested inside a class,
    /// module or another def are not toplevel.
    ///
    /// The oracle binds this surface UNCONDITIONALLY —
    /// `try_local_def_dispatch` → `infer_top_level_user_method` never
    /// consults `degrade_if_overridable`, so a same-named `def` in some
    /// unrelated class does NOT drop the fold (`def helper = true; module M;
    /// def helper = false; end; … if helper` still folds truthy on the
    /// oracle). The only gate is `self_type_answers?` (`expression_typer.rb:
    /// 1541`, issue #618): the toplevel `def` is a private `Object` method —
    /// the LAST link of every MRO — so it binds only where the call's own
    /// `self` does not answer `name` first. At file top level `self_type` is
    /// nil and nothing vetoes.
    pub(crate) fn file_def_literal(
        &self,
        ast: &LoweredAst,
        name: &str,
        site: Span,
        seen: &mut Vec<String>,
    ) -> Option<Scalar> {
        // The LAST same-named `def` wins a call (Ruby re-definition), so a
        // shadowing second `def` never lets the first one's literal fold.
        // A receiver-bearing `def Foo.bar` / `def obj.x` files under
        // `<toplevel>` exactly like a bare `def` (`file_def`'s empty-owner
        // arm); `def self.x` does not (the reference's `def_singleton?`
        // skip). [`ReachIndex`] has already applied the name, receiver,
        // singleton and file-scope filters in arena order; the explicit
        // return filter stays here, exactly as the scan did. Indexing by
        // name is what keeps a file of thousands of small methods off the
        // O(calls × nodes) path (rigor-rs#980).
        //
        // [`ReachIndex`]: crate::reach_index::ReachIndex
        let &id = self
            .reach_index(ast)
            .file_literal_def_candidates(name)
            .last()?;
        let Node::Definition {
            has_explicit_return,
            body,
            span,
            ..
        } = ast.get(id)
        else {
            return None;
        };
        // N9 inline-RBS decline (issue #1465): an annotated winning def is
        // declared-but-unread; decline instead of falling back to an earlier
        // same-named def.
        if ast.inline_rbs_declined_def(*span) {
            return None;
        }
        // `has_explicit_return`: the reference unions explicit returns with the
        // tail, so a `return` anywhere in the body (a block-nested one included
        // — it exits the method) drops the fold (`def helper(x); return false
        // if x; true; end` stays silent on the oracle).
        if *has_explicit_return {
            return None;
        }
        let tail = body.last().copied()?;
        // Only pay for the singleton-chain veto when this file actually has a
        // candidate to fold — most implicit-self calls have none.
        if self.self_answers(ast, site, name) {
            return None;
        }
        self.expr_scalar(ast, tail, seen)
    }

    /// `self_type_answers?` (`expression_typer.rb:1541`) — whether the call
    /// site's own `self` answers `name`, in which case a same-named toplevel
    /// `def` never binds there. `false` at file top level, where
    /// `self_type` is nil.
    pub(crate) fn self_answers(&self, ast: &LoweredAst, site: Span, name: &str) -> bool {
        match self.call_self(ast, site) {
            CallSelf::Singleton(qual) => {
                !qual.is_empty() && self.singleton_answers(&qual, name)
            }
            CallSelf::Instance(qual) => {
                !qual.is_empty() && self.instance_answers(&qual, name)
            }
            // `def <receiver>.x` — the oracle does not model `self` there,
            // so nothing vetoes (`def Foo.m; … if helper` binds the toplevel
            // `def helper` even when `Foo.self.helper` exists — probed).
            CallSelf::Unmodelled => false,
        }
    }

    /// Whether `site` sits inside a literal BLOCK (`{ … }` / `do … end`) or
    /// `->` lambda body — the whole block node, parameters included. The
    /// cross-file toplevel-def fold declines there: a block-local self keeps
    /// the Kernel binding on the reference (rigor-rs#462, probed).
    pub(crate) fn inside_block(&self, ast: &LoweredAst, site: Span) -> bool {
        // The same containment test, pre-indexed: one scan per implicit-self
        // zero-arg call otherwise turns a file of many small methods into
        // O(calls × nodes) (rigor-rs#980).
        self.reach_index(ast).inside_block_span(site)
    }

    /// The `self` a call at `site` dispatches on — the `scope.self_type`
    /// shape `self_type_answers?` reads. Rebuilt from the containing
    /// `def` / `class` / `module` / `class <<` nodes exactly as the
    /// reference builds `@class_context`: `class`/`module` push a plain
    /// frame and a `def` pushes none; `class << self` re-marks the
    /// innermost frame singleton, `class << Const` re-marks it when it
    /// names the innermost frame and REPLACES the whole stack otherwise,
    /// and `class << <other>` leaves the context unchanged
    /// (`singleton_context_for`, `statement_evaluator.rb:4856`).
    ///
    /// A syntax-only answer, memoized per site by the [`ReachIndex`]
    /// (rigor-rs#422: the scan ran per call on the kill path).
    ///
    /// [`ReachIndex`]: crate::reach_index::ReachIndex
    pub(crate) fn call_self(&self, ast: &LoweredAst, site: Span) -> CallSelf {
        self.reach_index(ast).call_self(self, ast, site)
    }

    /// [`Typer::call_self`]'s scan.
    ///
    /// A site inside a `Class.new` / `Module.new` / `Struct.new` /
    /// `Data.define` block body dispatches on that block's class
    /// (`enter_call_block` / `enter_meta_class_body`), not the enclosing
    /// class. The block is a class frame; class / module / `class <<`
    /// nodes inside it still apply on top. Receiver and arguments sit
    /// outside the indexed span and keep the enclosing `self`.
    pub(crate) fn call_self_uncached(&self, ast: &LoweredAst, site: Span) -> CallSelf {
        let index = self.reach_index(ast);
        let meta = index.meta_new_body(site);
        let chain: Vec<&Node> = if let Some(ids) = index.scope_chain(site) {
            // The parent table yields innermost-to-outermost, the same order
            // the legacy scan's stable width sort produced. This is the hot
            // path on files with thousands of sibling methods (rigor-rs#980):
            // a binary search plus one parent walk, not one arena scan per
            // call site.
            ids.into_iter().map(|id| ast.get(id)).collect()
        } else {
            // Exact duplicate scope spans make the old arena-order tie
            // visible. They are degenerate, but keep the original scan there
            // rather than letting the index guess a different order.
            let mut scanned: Vec<&Node> = Vec::new();
            for (_, n) in ast.iter() {
                let span = match n {
                    Node::Definition { span, .. }
                    | Node::ClassDef { span, .. }
                    | Node::ModuleDef { span, .. } => *span,
                    _ => continue,
                };
                if contains(span, site) {
                    scanned.push(n);
                }
            }
            scanned.sort_by_key(|n| {
                let s = n.span();
                s.1 - s.0
            });
            scanned
        };

        // The class-context frames, outermost-first — each `(frame name,
        // singleton-marked)`; a frame name keeps its written `A::B` path,
        // so `path` joins the same way `current_class_path` does.
        //
        // A meta-new block replaces the class context (`enter_meta_class_body`
        // pushes a fresh frame). Frames opened outside the block are dropped;
        // the block itself is `(owner, singleton=false)`.
        let mut frames: Vec<(String, bool)> = Vec::new();
        let meta_body = meta.map(|(span, _)| span);
        let mut meta_pushed = meta.is_none();
        for n in chain.iter().rev() {
            if let Some(body) = meta_body {
                if !contains(body, n.span()) {
                    continue;
                }
                if !meta_pushed {
                    if let Some((_, owner)) = meta {
                        frames.push((owner.to_string(), false));
                    }
                    meta_pushed = true;
                }
            }
            match n {
                Node::ClassDef { name, rooted, .. } | Node::ModuleDef { name, rooted, .. }
                    if !name.is_empty() =>
                {
                    // `class ::Foo` resets the lexical prefix (rigor-rs#1237).
                    if *rooted {
                        frames.clear();
                    }
                    frames.push((name.trim_start_matches("::").to_string(), false));
                }
                Node::Definition {
                    is_singleton_class: true,
                    singleton_operand,
                    ..
                } => match singleton_operand.map(|op| ast.get(op)) {
                    // `class << self` re-tags the innermost enclosing frame.
                    Some(Node::SelfExpr { .. }) => {
                        if let Some((_, s)) = frames.last_mut() {
                            *s = true;
                        }
                    }
                    Some(Node::ConstantRead { name, .. }) => {
                        if frames.last().is_some_and(|(n, _)| n == name) {
                            if let Some((_, s)) = frames.last_mut() {
                                *s = true;
                            }
                        } else {
                            frames.clear();
                            frames.push((name.to_string(), true));
                        }
                    }
                    // `class << <other>` — the context is unchanged.
                    _ => {}
                },
                _ => {}
            }
        }
        if !meta_pushed {
            if let Some((_, owner)) = meta {
                frames.push((owner.to_string(), false));
            }
        }
        let path = frames
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join("::");
        let inner_singleton = frames.last().is_some_and(|(_, s)| *s);

        // A node outside the meta-new body is the enclosing scope, not
        // the block's own `def` / class. A statement in the block that is
        // not inside one is the class body: singleton-side of the new class.
        let inner = if let Some(body) = meta_body {
            chain.iter().find(|n| contains(body, n.span())).copied()
        } else {
            chain.first().copied()
        };
        let Some(inner) = inner else {
            if let Some((_, owner)) = meta {
                if !owner.is_empty() {
                    return CallSelf::Singleton(owner.to_string());
                }
            }
            // File top level — `self_type` is nil.
            return CallSelf::Unmodelled;
        };
        match inner {
            // A `def` body — `self_type_for_method_body` + `singleton_def?`:
            // `def self.x`, ANY def under a `class <<` frame, and a
            // const-receiver `def C.x` naming the enclosing class
            // (`def_receiver_targets_lexical_self?`) are singleton-side;
            // every other `def`'s `self` is the instance. An empty path is
            // the reference's `nil` — no modelled `self` at all.
            Node::Definition {
                is_singleton_class: false,
                singleton_name,
                receiver_def_name,
                def_receiver_path,
                ..
            } => {
                if path.is_empty() {
                    return CallSelf::Unmodelled;
                }
                if singleton_name.is_some() || inner_singleton {
                    return CallSelf::Singleton(path);
                }
                if receiver_def_name.is_some() {
                    if let Some(rp) = def_receiver_path {
                        let segs: Vec<&str> = rp.split("::").collect();
                        if !segs.is_empty()
                            && segs.len() <= frames.len()
                            && frames[frames.len() - segs.len()..]
                                .iter()
                                .map(|(n, _)| n.as_str())
                                .eq(segs.iter().copied())
                        {
                            return CallSelf::Singleton(path);
                        }
                    }
                }
                // A symbol member shadows `Object` only on the instance
                // (`Struct.new(:inspect) { def go; self.inspect }` is not
                // `Object#inspect`). The class object — the block body and
                // `def self.` — still answers that method. A non-empty unknown
                // qual declines the Object fallback without looking like
                // file-top-level `self` (`Unmodelled`), so `Class.new` (no
                // members) still answers `to_s`.
                if index.struct_member_shadows_object(site) {
                    CallSelf::Instance("#<struct-member>".to_string())
                } else {
                    CallSelf::Instance(path)
                }
            }
            // A class / module / `class <<` BODY statement — `self` is the
            // class object itself (`self_type_for_class_body` →
            // `Singleton[path]`).
            _ if path.is_empty() => CallSelf::Unmodelled,
            _ => CallSelf::Singleton(path),
        }
    }

    /// The instance side of `self_type_answers?` (`instance_self_answers?`):
    /// a method the project declares on `qual` or a project ancestor —
    /// `def`, `attr_*`, `alias`, `define_method` — or a member an
    /// RBS-declared ancestor carries ahead of `Object` in the MRO.
    fn instance_answers(&self, qual: &str, name: &str) -> bool {
        self.source
            .project_declares_method_through_ancestors(self.file_key(), qual, name)
            || self.rbs_ancestor_answers(qual, name)
            // Issue #2968 / #2994 — a class on the chain whose methods or
            // mixins no table names (`attr_accessor(*N)`, `Struct.new(*F)`,
            // `include(*MODS)`) may answer `name` ahead of the toplevel `def`.
            || self.source.instance_open_names_on_chain(qual)
            || self.source.unnamed_mixin_on_chain(qual)
    }

    /// `rbs_ancestor_answers?` — whether an RBS surface the enclosing class
    /// inherits (its own when the name reopens a bundled class, else a
    /// written ancestor's) declares `name`. A declaration owned by `Object`,
    /// `Kernel` or `BasicObject` sits at-or-after the toplevel `def`'s own
    /// rung and does NOT veto (`instance_self_answers?`'s `::Object`
    /// cut-off). The walk uses the WRITTEN ancestor names —
    /// `override_ancestor_names` drops non-project ancestors, which is
    /// exactly the surface being asked here.
    pub(crate) fn rbs_ancestor_answers(&self, qual: &str, name: &str) -> bool {
        let mut queue: Vec<String> = vec![qual.to_string()];
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut visited = 0usize;
        while let Some(current) = queue.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            visited += 1;
            if visited > crate::source_index::OVERRIDE_ANCESTOR_WALK_LIMIT {
                return false;
            }
            if self.index.knows_toplevel_class(&current)
                || self.index.knows_qualified_class(&current)
            {
                // `declaring_ancestor` resolves the method's OWNER over the
                // whole RBS chain from `current`, so nothing under it needs
                // the queue — only a declaration before `Object` vetoes.
                if self
                    .index
                    .declaring_ancestor(&current, name)
                    .is_some_and(|owner| {
                        !matches!(owner, "Object" | "Kernel" | "BasicObject")
                    })
                {
                    return true;
                }
                continue;
            }
            // A project class: keep walking its written ancestors (the
            // project's own members were the
            // `project_declares_method_through_ancestors` arm's question).
            queue.extend(self.source.written_ancestor_names(&current));
        }
        false
    }

    /// `singleton_self_answers?` — whether `qual`'s class object answers
    /// `name` through the reference's singleton discovery chain: its own
    /// singleton defs and macros, the INSTANCE surface of its `extend`ed /
    /// hook-extended modules (and their include/prepend closure), and the
    /// written superclass chain; plus the RBS arm, which is own-class only
    /// (`rbs_declared_on_class?` on the `:singleton` definition), and the
    /// unnamed-mixin arm (issue #2994).
    fn singleton_answers(&self, qual: &str, name: &str) -> bool {
        self.source.singleton_def_may_be_declared(qual, name)
            || self.index.singleton_declared_own(qual, name)
            || self.source.singleton_unnamed_mixin_on_chain(qual)
    }

    /// The locals a folded-dead predicate narrows on the ARM's edge —
    /// `polarity` is the edge the arm runs on (the opposite of the folded
    /// truthiness, `!`-flipped descending) — each as a `(name, op)` pair
    /// whose [`DeadOp`] `flow_eval` applies against the arm's env.
    ///
    /// The collection mirrors the reference's edge narrowing rather than
    /// flooring every subject to `Bot`: a bare operand narrows by the
    /// edge's truthiness (`a = "x"; b = nil; if a && b` — the dead `then` is
    /// `&&`'s truthy edge — reads `a` `"x"`, `b` `Bot`; `a || b`'s TRUTHY
    /// edge is ambiguous — either operand may have held — so neither
    /// narrows, and `a = nil; b = nil; if a || b; a.w` fires `w for nil` on
    /// the oracle). `!x` swaps the polarity; `==`-family, `nil?` and
    /// `is_a?` operands narrow against the pinned peer / `nil` / the named
    /// class. `respond_to?` and every other call narrow nothing — the
    /// oracle keeps the carrier (`q = "x"; …; if q.respond_to?(:upcase) ||
    /// r; else; q.w` fires `w for "x"`).
    ///
    /// First-op-wins: a name collects only its FIRST `DeadOp` (the
    /// dead-arm callers' contract — `a && b` narrows `a` once).
    pub(crate) fn predicate_edge_locals(
        ast: &LoweredAst,
        pred: NodeId,
        polarity: bool,
        out: &mut Vec<(String, DeadOp)>,
    ) {
        Self::predicate_edge_locals_impl(ast, pred, polarity, out, true)
    }

    /// The every-op variant for the loop-entry edge (rigor-rs#681,
    /// review round 2): the reference's `predicate_scopes` narrows each
    /// subject LEFT-TO-RIGHT through every conjunct — a second `is_a?`
    /// on the same local narrows the FIRST narrowing's result, so
    /// `y.is_a?(Integer) && y.is_a?(Unresolved)` ends `untyped`, not
    /// `Integer`. The caller folds the ops over the binding in order.
    pub(crate) fn predicate_edge_locals_ordered(
        ast: &LoweredAst,
        pred: NodeId,
        polarity: bool,
        out: &mut Vec<(String, DeadOp)>,
    ) {
        Self::predicate_edge_locals_impl(ast, pred, polarity, out, false)
    }

    fn predicate_edge_locals_impl(
        ast: &LoweredAst,
        pred: NodeId,
        polarity: bool,
        out: &mut Vec<(String, DeadOp)>,
        dedup: bool,
    ) {
        let push = |out: &mut Vec<(String, DeadOp)>, name: &str, op: DeadOp| {
            if !dedup || !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), op));
            }
        };
        match ast.get(pred) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                push(out, name, DeadOp::Bare(polarity));
            }
            // `a && b` pins BOTH operands on the truthy edge; on the falsey
            // edge either may have failed, so neither narrows. `a || b`
            // mirrors — both narrow on the falsey edge only.
            Node::Logical { left, right, is_and, .. } if *is_and == polarity => {
                Self::predicate_edge_locals_impl(ast, *left, polarity, out, dedup);
                Self::predicate_edge_locals_impl(ast, *right, polarity, out, dedup);
            }
            Node::Call {
                receiver,
                method,
                args,
                block_body,
                safe_nav,
                ..
            // `x&.nil?` narrows like `x.nil?` upstream —
            // `analyse_nil_predicate` has no `safe_navigation?` decline, so
            // the truthy edge binds `x` to nil and the falsey edge to its
            // non-nil fragment (a nil carrier Bots the falsey arm —
            // rigor-rs#820). Every OTHER method on a `&.` call keeps the
            // historical skip.
            } if block_body.is_empty()
                && (!*safe_nav || (method == "nil?" && args.is_empty())) => match method.as_str() {
                "!" if args.is_empty() => {
                    if let Some(r) = receiver {
                        Self::predicate_edge_locals_impl(ast, *r, !polarity, out, dedup);
                    }
                }
                "==" | "!=" | "===" if args.len() == 1 => {
                    // `q == p` holds on the `polarity` edge: the local keeps
                    // iff `local == peer` matches the expected equality.
                    // `eql?`/`equal?` are NOT in the reference's predicate
                    // catalogue (`simple_dispatch_name?`,
                    // narrowing.rb:1469) — they narrow no subject on either
                    // edge, so minting `Cmp` for them dropped members the
                    // oracle keeps (rigor-rs#681 review: `while y.eql?(1)`).
                    let eq = if method == "!=" { !polarity } else { polarity };
                    // `C === local` is a class check ON the local —
                    // `Integer === y` narrows `y` exactly like
                    // `y.is_a?(Integer)` (rigor-rs#681). The reference's
                    // `analyse_case_equality_receiver` resolves the constant
                    // NAME lexically (`lexical_class_name` falls back to the
                    // bare spelling) and hands it to `narrow_class`, so the
                    // `Isa` is minted for ANY static constant receiver — an
                    // undeclared or project-only class answers `untyped` on
                    // the positive edge, not Bot (`declines_bot?`), which
                    // `dead_subject_type` owns. `local === C` keeps the
                    // `Cmp` operand — `1 === Integer` is `==` equality, not
                    // a class test.
                    if method == "===" {
                        if let Some(r) = receiver {
                            // `(C) === local` reads no class either —
                            // `static_class_name` answers nil for the
                            // `ParenthesesNode` itself (rigor-rs#820).
                            if let Node::ConstantRead {
                                name: class,
                                dynamic_base: false,
                                ..
                            } = ast.get(*r)
                                && !ast.paren_unwrapped(*r)
                            {
                                // `(x)` on the operand side is a
                                // `ParenthesesNode`, not a
                                // `LocalVariableReadNode` — unread
                                // upstream (rigor-rs#820); a paren'd
                                // WRITE still reads (issue #1223).
                                if let Node::LocalVariableRead { name, .. } =
                                    ast.get(args[0])
                                    && !ast.paren_unwrapped(args[0])
                                {
                                    push(out, name, DeadOp::Isa {
                                        class: class.to_string(),
                                        exact: false,
                                        holds: eq,
                                    });
                                    return;
                                }
                                if let Node::LocalVariableWrite { name, .. } = ast.get(args[0])
                                {
                                    push(out, name, DeadOp::Isa {
                                        class: class.to_string(),
                                        exact: false,
                                        holds: eq,
                                    });
                                    return;
                                }
                            }
                        }
                    }
                    if let Some(r) = receiver {
                        Self::predicate_cmp_local(ast, *r, args[0], eq, out, dedup);
                    }
                    if let Some(r) = receiver {
                        Self::predicate_cmp_local(ast, args[0], *r, eq, out, dedup);
                    }
                }
                "nil?" if args.is_empty() => {
                    if let Some(r) = receiver {
                        // A parenthesised receiver is unread upstream —
                        // `analyse_nil_predicate`'s `receiver_slot` answers
                        // nil for the `ParenthesesNode` itself — except a
                        // paren'd WRITE, which `write_receiver_as_read`
                        // still reads (issue #1223, rigor-rs#820).
                        let name = match ast.get(*r) {
                            Node::LocalVariableRead { name, .. }
                                if !ast.paren_unwrapped(*r) => Some(name),
                            Node::LocalVariableWrite { name, .. } => Some(name),
                            _ => None,
                        };
                        if let Some(name) = name {
                            push(out, name, DeadOp::NilQ(polarity));
                        }
                    }
                }
                "is_a?" | "kind_of?" | "instance_of?" if args.len() == 1 => {
                    if let Some(r) = receiver {
                        let name = match ast.get(*r) {
                            Node::LocalVariableRead { name, .. }
                                if !ast.paren_unwrapped(*r) => Some(name),
                            Node::LocalVariableWrite { name, .. } => Some(name),
                            _ => None,
                        };
                        if let Some(name) = name {
                            let op = match ast.get(args[0]) {
                                // `(C)` is not a class operand upstream —
                                // `static_class_name` reads the
                                // `ParenthesesNode` and answers nil
                                // (rigor-rs#820).
                                Node::ConstantRead {
                                    name: class,
                                    dynamic_base: false,
                                    ..
                                } if !ast.paren_unwrapped(args[0]) => DeadOp::Isa {
                                    class: class.to_string(),
                                    exact: method == "instance_of?",
                                    holds: polarity,
                                },
                                // A non-constant class operand — including a
                                // dynamic-base path (`k::String`, rigor-rs#670)
                                // — the reference declines to narrow; the
                                // local keeps its env value (omit the subject).
                                _ => return,
                            };
                            push(out, name, op);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Collect `id` as a `==`-family comparison operand against `peer`,
    /// when `id` is a bare local. A parenthesised peer is unread:
    /// `equality_local_literal`'s `static_literal_type` answers nil for the
    /// `ParenthesesNode` itself (`x == (nil)` narrows nothing upstream,
    /// rigor-rs#820).
    fn predicate_cmp_local(
        ast: &LoweredAst,
        id: NodeId,
        peer: NodeId,
        eq: bool,
        out: &mut Vec<(String, DeadOp)>,
        dedup: bool,
    ) {
        if ast.paren_unwrapped(peer) {
            return;
        }
        // `(x)` is not a `LocalVariableReadNode` — the local position is
        // unread upstream too (rigor-rs#820); a paren'd WRITE reads
        // (issue #1223).
        let name = match ast.get(id) {
            Node::LocalVariableRead { name, .. } if !ast.paren_unwrapped(id) => name,
            Node::LocalVariableWrite { name, .. } => name,
            _ => return,
        };
        if !dedup || !out.iter().any(|(n, _)| n == name) {
            out.push((name.clone(), DeadOp::Cmp { peer, eq }));
        }
    }

    /// Whether a `retry` re-entering the `begin` that owns `clause_span`
    /// sits inside the clause — `retry` retries the NEAREST enclosing
    /// `begin`, so one under a nested `begin`/`def`/`class`/`module` (or a
    /// nested `class <<`) belongs to that inner frame and does not count.
    /// When a clause carries one, the arm re-runs on the next pass: its own
    /// writes reach earlier reads, exactly the carrier a loop is.
    pub(crate) fn clause_retries(&self, ast: &LoweredAst, clause_span: Span) -> bool {
        // The scans below need only nodes inside the clause. Restricting
        // them through the reach index keeps one rescue clause per method
        // from paying two whole-file scans (rigor-rs#980).
        let index = self.reach_index(ast);
        let nested: Vec<Span> = index
            .nodes_within(ast, clause_span)
            .filter_map(|id| match ast.get(id) {
                // Only a REAL `begin` frame bounds `retry`. The builder also
                // reuses `BeginRescue` as the carrier for an `if`'s else body,
                // a `case/in` arm, and multi-statement parens — each an empty
                // shell (`clauses`/`ensure_body` empty) that a `retry` passes
                // straight through to the enclosing `begin` (`rescue; if c;
                // else; retry; end; end` retries the OUTER begin —
                // `logger/log_device.rb`'s `retry_limit -= 1` shape). A bare
                // `begin … end` with no rescue/ensure is misread as a shell,
                // but that only widens the outer clause — losing a diagnostic,
                // never inventing one.
                Node::BeginRescue {
                    span,
                    clauses,
                    ensure_body,
                    ..
                } if !clauses.is_empty() || !ensure_body.is_empty() => Some(*span),
                Node::Definition { span, .. }
                | Node::ClassDef { span, .. }
                | Node::ModuleDef { span, .. } => Some(*span),
                _ => None,
            })
            .collect();
        index.nodes_within(ast, clause_span).any(|id| {
            let span = match ast.get(id) {
                Node::Statements {
                    kind: StatementsKind::Jump(JumpKind::Retry),
                    span,
                    ..
                }
                | Node::Other {
                    jump: Some(JumpKind::Retry),
                    span,
                } => *span,
                _ => return false,
            };
            !nested.iter().any(|&s| contains(s, span))
        })
    }

    /// `branch_terminates?` for an arm body — the sequence's LAST statement
    /// exits (`branch_unconditionally_exits?`, `statement_evaluator.rb:5027`).
    /// The reference's other half — a `Bot`-typed non-exit arm — is
    /// represented where the port can see it: a folded `if`/`unless` tail
    /// whose live arm exits (`raise if helper`) and a write/call whose value
    /// position exits (`q = raise`, `f(raise)`). Anything else stays live —
    /// keeping a dead arm's writes only ever loses diagnostics, it never
    /// invents one.
    pub(crate) fn arm_exits(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        seen: &mut Vec<String>,
    ) -> bool {
        self.arm_exits_at(ast, body, seen, true)
    }

    /// `branch_terminates?` for a rescue clause's statement list (F1 S2b):
    /// [`crate::exits`]'s syntactic half on the clause body, with this
    /// walker's own type walk ([`Self::value_arm_exits`]) as the `Bot` half.
    /// It must stay dead's walk, not `class_narrowing`'s: that one types a
    /// tail `retry` `Bot`, and the port deliberately keeps a `retry` clause
    /// live here (fixture 183(14)) until the retry slices (S9/S10). With the
    /// switch off this is exactly [`Self::arm_exits`].
    pub(crate) fn rescue_clause_exits(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        seen: &mut Vec<String>,
    ) -> bool {
        if crate::exits::switch_on() {
            crate::exits::body_terminates_with(ast, body, || self.value_arm_exits(ast, body, seen))
        } else {
            self.arm_exits(ast, body, seen)
        }
    }

    /// [`Self::arm_exits`] for an arm the reference hands
    /// `branch_terminates?` as a node `branch_unconditionally_exits?` has no
    /// case for — an `if`'s `ElseNode`/elsif `subsequent`, a `case` arm —
    /// so only the arm's TYPE decides (rigor-rs#966): a receiverless
    /// `raise` a project toplevel `def raise; end` answers types `nil`
    /// there and the arm stays live.
    pub(crate) fn value_arm_exits(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        seen: &mut Vec<String>,
    ) -> bool {
        self.arm_exits_at(ast, body, seen, false)
    }

    fn arm_exits_at(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        seen: &mut Vec<String>,
        syntactic: bool,
    ) -> bool {
        body.last().is_some_and(|&l| self.stmt_exits_at(ast, l, seen, syntactic))
    }

    /// `branch_unconditionally_exits?` (`statement_evaluator.rb:5027`): `return`,
    /// an argument-less `next`/`break`, an implicit-self `raise`/`throw`/`exit`/
    /// `abort`/`fail` call, a sequence whose last statement exits, an
    /// `if`/`unless` whose live arm exits (folded predicate) or whose BOTH
    /// arms exit, and — the `branch_terminates?`/`Bot` half the port can see —
    /// a write or call whose evaluated value exits.
    ///
    /// The receiverless exit-name arm is `branch_unconditionally_exits?`'s
    /// SYNTACTIC test, which the reference applies only where it is handed
    /// the node itself: an arm's statement list and its tail, a `(…)` body
    /// (`syntactic`). Everywhere else — a write's value, a call operand, a
    /// nested `if`'s arms, a `begin` body — only the `Bot` half speaks, and
    /// a receiverless `raise` is `bot` there only when no project toplevel
    /// `def raise` binds the call ([`Self::kernel_call_terminates`],
    /// [`Self::def_exits`]; rigor-rs#966: `def raise; end; … rescue; x =
    /// "e"; @q = raise` keeps the arm live on the oracle while `…; x = "e";
    /// raise` still exits).
    pub(crate) fn stmt_exits(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        seen: &mut Vec<String>,
    ) -> bool {
        self.stmt_exits_at(ast, id, seen, true)
    }

    fn stmt_exits_at(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        seen: &mut Vec<String>,
        syntactic: bool,
    ) -> bool {
        match ast.get(id) {
            Node::Return { .. } => true,
            // An argument-less `next`/`break`/`redo`/`retry` jumps out — prism
            // lowers the bare keywords to `Other { jump: Some(..) }`; the
            // value-bearing forms ride `StatementsKind::Jump` carriers whose
            // writes stay reachable, so the carrier itself is not an exit here.
            Node::Other {
                jump: Some(JumpKind::Next | JumpKind::Break),
                ..
            } => true,
            Node::Call {
                receiver: None,
                method,
                ..
            } if syntactic && EXIT_CALLS.contains(&method.as_str()) => true,
            // `next x` / `break x` still exit — the value is the jump's
            // payload, not a fall-through (`NextNode`/`BreakNode` count
            // unconditionally on the oracle). `redo`/`retry` re-enter, so
            // their carriers are not exits.
            Node::Statements {
                kind: StatementsKind::Jump(JumpKind::Next | JumpKind::Break),
                ..
            } => true,
            Node::Statements { body, kind, .. } => {
                // Only a straight-line sequence's tail exits; `Recovered` /
                // `Inert` / `Jump` carriers do not run their tail in order.
                matches!(kind, StatementsKind::Sequence)
                    && self.arm_exits_at(ast, body, seen, syntactic)
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => match self.expr_truthiness(ast, *predicate, seen) {
                // The fold keeps only the live arm — `raise if helper` exits
                // when `helper` folds truthy.
                Some(truthy) => {
                    let live = if truthy != *is_unless {
                        then_body
                    } else {
                        else_body
                    };
                    self.value_arm_exits(ast, live, seen)
                }
                None => {
                    self.value_arm_exits(ast, then_body, seen)
                        && self.value_arm_exits(ast, else_body, seen)
                }
            },
            // A clause-less `begin` is a parenthesised / else-only carrier
            // (`main_body == body`) or a real `begin … ensure … end` — the
            // flat `body`'s tail is then the ENSURE's last statement, but
            // `ensure` contributes no value path, so the begin exits iff
            // its protected body does (rigor-rs#956).
            // Only a `(…)` body keeps the syntactic test
            // (`ParenthesesNode`); an `else` carrier or a real `begin` is
            // typed (rigor-rs#966).
            Node::BeginRescue { clauses, main_body, .. } if clauses.is_empty() => {
                let syntactic = syntactic && ast.is_paren_carrier(id);
                self.arm_exits_at(ast, main_body, seen, syntactic)
            }
            // A write whose value position exits types the write `Bot`
            // (`x = raise`). A call, however, terminates only when the
            // call itself types `Bot` — never because one of its evaluated
            // operands exits. The oracle types `foo(raise)` as `foo`'s
            // return, not `bot` (rigor-rs#965).
            Node::LocalVariableWrite { value, .. } => {
                self.stmt_exits_at(ast, *value, seen, false)
            }
            // The other plain writes (`@q = raise`, `$q`/`@@q`/`Q = raise`,
            // `q, r = raise` — rigor-rs#956) take the STRICT value test: a
            // call value counts only when the call itself types `bot`, not
            // when an operand exits (`rescue; x = "e"; @q = foo(raise)`
            // keeps the arm live on the oracle, `for "a" | "e"`).
            // Operator/logical writes stay excluded — `x += raise` and
            // `x ||= raise` keep the arm live on the oracle.
            Node::InstanceVariableWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::ConstantWrite { value, .. }
            | Node::MultiWrite { value, .. } => self.write_value_bot(ast, *value, seen, false),
            // An attribute write's type is its assigned VALUE's
            // (`h[:k] = raise`, `o.attr = raise`), so that value — the
            // call's last argument — decides. Other argument positions do
            // not (`h[raise] = 1` stays live), and neither does the
            // explicit `h.[]=(k, raise)` spelling Prism does not mark as
            // an attribute write (rigor-rs#964).
            Node::Call {
                args,
                safe_nav,
                attribute_write,
                ..
            } if *attribute_write && !*safe_nav => {
                args.last().is_some_and(|&v| self.stmt_exits_at(ast, v, seen, false))
            }
            // `branch_terminates?`'s OTHER half — a `Bot`-typed call
            // terminates too (`statement_evaluator.rb:4997`): the
            // Kernel-spelled non-returners (`Kernel.raise`, `exit!`,
            // `::Kernel.abort`), an implicit-self call a same-file
            // toplevel `def` answers with a provably-bot body
            // (`begin 1 rescue q = 1; die end`, rigor-rs#386), the
            // `bot`-returning Kernel functions
            // [`Self::kernel_sig_bot`] holds (`exec`, `sleep`,
            // `loop`), and a resolvable constant receiver's
            // all-`bot` member ([`Self::const_receiver_call_bot`]
            // — `Process.exit`, rigor-rs#1011).
            Node::Call { .. } => self.exit_call_bot_seen(ast, id, seen),
            _ => false,
        }
    }

    /// `branch_terminates?`'s Bot half for a Kernel non-returning call
    /// (`raise`, `fail`, `throw`, `exit`, `exit!`, `abort`): does the
    /// reference's dispatch type the call `bot`? Its answer is Kernel's RBS
    /// `bot` return unless a project TOPLEVEL `def` of the name binds at the
    /// site, so block-call timing's coarse `project_defines_anywhere` veto
    /// ([`Self::call_declares_bot`]) does not apply here (rigor-rs#398,
    /// probed with `type-of` and `check`):
    ///
    /// - `Kernel.` / `::Kernel.` always reaches Kernel's own singleton:
    ///   `Kernel.raise` is `bot` beside `class C; def raise`, a toplevel
    ///   `def raise`, or a reopened `module Kernel; def self.raise`.
    /// - an implicit-self call is `bot` beside a `def` on an unrelated class,
    ///   on a reopened `Object`/`Kernel`, or on the caller's own class
    ///   (`class C; def exit!; end; def m; exit!` — Kernel's RBS declaration
    ///   outranks the own body). Only a project toplevel `def` (same file or
    ///   cross-file, block-nested call sites included) takes the call off
    ///   Kernel, and then only where the site's `self` does not answer the
    ///   name itself ([`Self::self_answers`]). That bound call is the
    ///   caller's [`Self::def_exits`] question, not this one.
    pub(crate) fn kernel_call_terminates(&self, ast: &LoweredAst, id: NodeId) -> bool {
        let Node::Call {
            receiver,
            method,
            span,
            ..
        } = ast.get(id)
        else {
            return false;
        };
        if !NON_RETURNING_KERNEL_CALLS.contains(&method.as_str())
            || !self.kernel_spelled_receiver(ast, *receiver)
        {
            return false;
        }
        receiver.is_some() || !self.toplevel_def_binds(ast, *span, method)
    }

    /// The `Bot` half for a call in a value position (rigor-rs#966,
    /// rigor-rs#1011): Kernel's `bot` unless a project toplevel `def` binds
    /// the call ([`Self::kernel_call_terminates`]), the bound def's own
    /// `bot` body ([`Self::def_exits`] — `def raise; Kernel.raise; end`
    /// keeps the call `bot`, and `def_exits` is name-agnostic, so `def die;
    /// raise; end` answers for ANY receiverless name), the other
    /// `bot`-returning Kernel functions [`Self::kernel_sig_bot`] covers
    /// (`exec`, `sleep` off its arity-1 overload, `loop` with a
    /// StopIteration-free block), and a resolvable constant receiver's
    /// all-`bot` member ([`Self::const_receiver_call_bot`] —
    /// `Process.exit`/`Kernel.exit`, which `kernel_call_terminates` also
    /// answers but for the `Kernel` spelling alone). For the walks with no
    /// `seen` stack of their own (`class_narrowing`'s exit tests).
    pub(crate) fn exit_call_bot(&self, ast: &LoweredAst, id: NodeId) -> bool {
        self.exit_call_bot_seen(ast, id, &mut Vec::new())
    }

    /// [`Self::exit_call_bot`] threading a `def_exits` recursion budget —
    /// the walks that already carry one (`stmt_exits_at`, `stmt_bot`,
    /// `write_value_bot`).
    fn exit_call_bot_seen(&self, ast: &LoweredAst, id: NodeId, seen: &mut Vec<String>) -> bool {
        let Node::Call { receiver, method, span, block_span, .. } = ast.get(id) else {
            return false;
        };
        // A literal block carrying a block-level `break` joins the break's
        // value into the call's type — `<call> { break }` types `nil`, not
        // `bot`, whatever the call resolves to (`Kernel.exit { break }`,
        // `loop { break }`, `exec("ls") { break }`, `Process.exit { break }`,
        // `die { break }` all keep the arm live on the oracle). Receiverless
        // `raise`/`throw`/`exit`/`abort`/`fail` never reach this from a
        // SYNTACTIC position — `stmt_exits_at`'s `EXIT_CALLS` arm (and
        // `stmt_terminates`'s `syntactic` half) answers them first, matching
        // `branch_unconditionally_exits?`, which does not look at the block.
        if block_span.is_some_and(|bs| self.block_level_break(ast, bs)) {
            return false;
        }
        // `def_exits` first: without a same-file toplevel def it is an
        // index miss, while `self_answers` walks the call's containers.
        self.kernel_call_terminates(ast, id)
            || (receiver.is_none()
                && self.def_exits(ast, id, seen)
                && !self.self_answers(ast, *span, method))
            || self.kernel_sig_bot(ast, id)
            || self.const_receiver_call_bot(ast, id)
    }

    /// `branch_terminates?`'s Bot half for the Kernel functions
    /// [`Self::kernel_call_terminates`]'s name table does not hold
    /// (rigor-rs#1011):
    ///
    /// - `exec` — every overload returns `bot` (`Kernel#exec`).
    /// - `sleep` — `bot` off the arity-1 `(_Timeout) -> Integer` overload:
    ///   `sleep` and `sleep(1, 2)` type `bot`, `sleep(1)` types `Integer`.
    ///   The arg itself does not select (`sleep("x")` answers `Integer`
    ///   too); a literal `nil` picks the `?nil` overload back to `bot`.
    /// - `loop` — `() { () -> void } -> bot` when the literal block can
    ///   provably not end the call: `loop_may_complete?` (rigor#1107),
    ///   ported as [`stop_iteration_free`] over the body. A `&expr` pass
    ///   has no body to prove (`loop(&e)` → `Dynamic`), a declared
    ///   parameter CLAUSE declines even when empty (`loop { || }` —
    ///   `block.parameters` may carry a raising default), and a
    ///   block-level `break` joins its value into the call's type
    ///   upstream in [`Self::exit_call_bot_seen`]. `next`/`redo`/`return`
    ///   keep `bot` (`loop { return }` is `bot` — it escapes the method,
    ///   not the call).
    ///
    /// The dispatch gate is [`Self::toplevel_def_binds`]'s: an explicit
    /// `Kernel.`/`::Kernel.` always reaches Kernel's singleton; an
    /// implicit-self call binds a project TOPLEVEL `def` instead (probed:
    /// `def loop; nil; end` + `loop {}` types `nil` — the def's own
    /// return), while a `def` on an unrelated or own class does not veto
    /// (same rows as `def exit!`).
    fn kernel_sig_bot(&self, ast: &LoweredAst, id: NodeId) -> bool {
        let Node::Call {
            receiver,
            method,
            args,
            block_body,
            block_span,
            block_param_clause,
            args_plain_positional,
            span,
            ..
        } = ast.get(id)
        else {
            return false;
        };
        if !self.kernel_spelled_receiver(ast, *receiver) {
            return false;
        }
        let kernel_reached =
            receiver.is_some() || !self.toplevel_def_binds(ast, *span, method);
        match method.as_str() {
            "exec" => kernel_reached,
            "sleep" => {
                kernel_reached
                    && *args_plain_positional
                    && match args.as_slice() {
                        [] | [_, _, ..] => true,
                        // `sleep(nil)` re-picks the `(?nil) -> bot` overload.
                        [arg] => matches!(ast.get(*arg), Node::NilLit { .. }),
                    }
            }
            "loop" => {
                kernel_reached
                    && block_span.is_some()
                    && !*block_param_clause
                    && block_body
                        .iter()
                        .all(|&b| stop_iteration_free(ast, b))
            }
            _ => false,
        }
    }

    /// `branch_terminates?`'s Bot half for a `<Const>.m` call (rigor-rs#1011):
    /// on the oracle `Process.exit`, `String.exit`, `Object.exit` — any
    /// resolvable constant that does not declare `exit` itself — resolve
    /// the method on the class object's singleton surface, where
    /// `Kernel#exit`/`Kernel#exec` wait through `Object`. [`CoreData::
    /// singleton_member_bot_definer`] walks that surface; `Kernel#loop`
    /// (`String.loop {}` is `bot` — the StopIteration veto is the
    /// KERNEL-SPELLED spellings' alone, `String.loop { foo }` stays `bot`)
    /// and `Kernel#sleep` ride their own rules.
    ///
    /// Every miss declines to the arm-live side: a dynamic base
    /// (`x::Kernel.exit`), a `::`-qualified path (unported), a shadowed or
    /// project-only constant (`Foo.exit` types `Dynamic` even beside
    /// `class Foo; end` — a project class is not on the RBS surface, and a
    /// project `def self.exit` on `module Bar` binds `Bar.exit` to `nil`),
    /// and a member the surface does not declare (`String.die` →
    /// `Dynamic`).
    fn const_receiver_call_bot(&self, ast: &LoweredAst, id: NodeId) -> bool {
        let Node::Call {
            receiver: Some(r),
            method,
            args,
            block_body,
            block_span,
            args_plain_positional,
            ..
        } = ast.get(id)
        else {
            return false;
        };
        let Node::ConstantRead { name, dynamic_base, span, .. } = ast.get(*r) else {
            return false;
        };
        // The `Kernel` spellings themselves stay with
        // [`Self::kernel_call_terminates`] / [`Self::kernel_sig_bot`], which
        // carry the receiver vetoes (`Kernel.loop { break }` declines
        // through the StopIteration whitelist this arm would bypass).
        if *dynamic_base || name.is_empty() || name.contains("::") || name.as_str() == "Kernel" {
            return false;
        }
        let prefix = self.enclosing_prefix_in(ast, *span);
        if !self.index.knows_toplevel_class(name)
            || self.source.constant_shadowed(name, &prefix)
            || self.toplevel_answer_preempted(name, &prefix, &self.enclosing_ns_boundaries(*span))
        {
            return false;
        }
        let Some((definer, all_bot)) = self.index.singleton_member_bot_definer(name, method)
        else {
            return false;
        };
        all_bot
            || (definer == "Kernel"
                && method == "loop"
                && (block_span.is_some() || !block_body.is_empty()))
            || (definer == "Kernel"
                && method == "sleep"
                && *args_plain_positional
                && match args.as_slice() {
                    [] | [_, _, ..] => true,
                    [arg] => matches!(ast.get(*arg), Node::NilLit { .. }),
                })
    }



    /// Whether an implicit-self `method` call at `site` binds a project
    /// TOPLEVEL `def` on the reference: the project's `<toplevel>` table
    /// holds the name and the site's own `self` does not answer it first.
    /// An `Object` reopen (`class Object; def exit!`, `Object.class_eval do
    /// def exit!`) is not one — `exit!` stays `bot` beside either — so the
    /// file-scope [`crate::reach_index::ReachIndex::toplevel_def`] scan,
    /// which counts a block-nested `def`, is not consulted. An empty index
    /// answers `false`: the arm terminates, the decline side.
    fn toplevel_def_binds(&self, ast: &LoweredAst, site: Span, method: &str) -> bool {
        self.source.is_project_toplevel_def(method) && !self.self_answers(ast, site, method)
    }

    /// Whether an implicit-self `method` call types `bot` on the oracle
    /// because a same-file TOP-LEVEL `def method; …` has a provably-bot body
    /// (`def die; raise; end` — ADR-24's `bot` def-return inference feeding
    /// `branch_terminates?`). Same-file toplevel defs only: a `def` nested
    /// in a class/module binds inside that owner, not `Object`, so it
    /// cannot answer this call; a cross-file def's body is not in this AST.
    /// Every miss declines — the arm stays live, which only ever loses a
    /// diagnostic.
    ///
    /// The call must also BIND the def's parameters, or the reference
    /// never re-types its body: `bind_params_from_call_types` returns nil
    /// on an arity mismatch and `try_local_def_dispatch` answers
    /// `Dynamic[Top]`, so `def die; raise; end` does not make `die(1)`
    /// `bot` (rigor-rs#966). [`call_binds_def_params`] is a strict subset
    /// of that binder.
    fn def_exits(&self, ast: &LoweredAst, call: NodeId, seen: &mut Vec<String>) -> bool {
        let Node::Call { method, .. } = ast.get(call) else {
            return false;
        };
        let key = format!("bot-def:{method}");
        if self.seen_contains(seen, &key) || seen.len() >= 6 {
            return false;
        }
        seen.push(key);
        // `name` stays `Some` only for a bare `def x` — `def self.x` /
        // `def obj.x` / `class <<` are excluded by construction — and the
        // container-span check drops defs nested in a class/module/def,
        // exactly `toplevel_def_in_file`'s rule. A redefinition REPLACES the
        // binding — `def die; raise; end` then `def die; nil; end` answers
        // `nil`, so only the LAST toplevel def of the name decides
        // (`def_method` overwrites the same key). The index holds that def
        // per name (rigor-rs#422).
        let last = self.reach_index(ast).last_toplevel_def(method);
        let exits = last.is_some_and(|id| {
            if ast.inline_rbs_declined_def(ast.get(id).span()) {
                return false;
            }
            match ast.get(id) {
            Node::Definition { body, params, .. } => {
                if !call_binds_def_params(ast, call, id) {
                    return false;
                }
                if self.arm_bot(ast, body, seen) {
                    return true;
                }
                // The reference types `bot` as a VALUE type through a def
                // body. A tail that reads the parameter — directly or through
                // a plain write — therefore keeps `g(raise)` bot when the
                // `raise` argument feeds that parameter (`def g(a) = a`),
                // while a tail that merely CALLS on it does not (`a + 1`,
                // `a.upcase` stay dynamic). Seed exactly the positional
                // parameters whose arguments are bot and replay the body's
                // straight-line writes; anything not provably bot stays a
                // value, so a miss only keeps the rescue arm live.
                let Node::Call { args, args_plain_positional: true, .. } = ast.get(call) else {
                    return false;
                };
                let Some(params) = params else {
                    return false;
                };
                if params.len() != args.len() {
                    return false;
                }
                let mut bot_locals: HashSet<String> = params
                    .iter()
                    .zip(args.iter())
                    .filter(|&(_, &arg)| self.stmt_bot(ast, arg, seen))
                    .map(|(name, _)| name.clone())
                    .collect();
                !bot_locals.is_empty() && self.sequence_bot_tracked(ast, body, &mut bot_locals, seen)
            }
            _ => false,
            }
        });
        seen.pop();
        exits
    }

    /// [`Self::arm_exits`] for a `def` BODY — the tail statement types `bot`
    /// rather than merely leaving the scope: `return`/`break`/`next` still
    /// produce a normal method return, so they do NOT count here
    /// (`def m; return; end` returns `nil`; `def die; raise; end` is `bot`).
    fn arm_bot(&self, ast: &LoweredAst, body: &[NodeId], seen: &mut Vec<String>) -> bool {
        body.last().is_some_and(|&l| self.stmt_bot(ast, l, seen))
    }

    /// [`Self::arm_bot`] with the direct dataflow of `bot` through local
    /// writes tracked. `bot_locals` holds exactly the locals proven to carry
    /// `bot`; every other local is a value in the reference's type lattice
    /// (`Dynamic` included), so no third state is needed. Prefix statements
    /// update that set; the tail answers with it.
    fn sequence_bot_tracked(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        bot_locals: &mut HashSet<String>,
        seen: &mut Vec<String>,
    ) -> bool {
        let Some((&last, prefix)) = body.split_last() else {
            return false;
        };
        for &stmt in prefix {
            if !self.update_bot_bindings(ast, stmt, bot_locals, seen) {
                return false;
            }
        }
        self.stmt_bot_tracked(ast, last, bot_locals, seen)
    }

    /// The straight-line part of [`Self::sequence_bot_tracked`]'s write
    /// replay. A write whose value is bot makes its targets bot; any other
    /// write clears them — but ONLY a write the replay models exactly.
    /// Kill-by-default: ANY write a prefix statement may make that the
    /// replay cannot model exactly CLEARS its locals — a conditional arm
    /// (`a = 1 if c`), a loop or block body (`[1].each { a = 1 }`), an
    /// op-write (`a += 1`, `a ||= 1`), an operand write (`puts(a = 1)`) or a
    /// pattern bind may all overwrite the parameter's bot with a live value,
    /// so keeping the local bot over-proves the tail and drops a rescue arm
    /// the oracle keeps live (`def g(a); a = 1 if rand > 0; a; end` fed
    /// `g(raise)` reads `"a" | "e"` there, not `"a"`). A prefix `return`
    /// diverts the method value away from the tail entirely, so it declines
    /// the proof — the answer is `false` when the proof is declined.
    fn update_bot_bindings(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        bot_locals: &mut HashSet<String>,
        seen: &mut Vec<String>,
    ) -> bool {
        match ast.get(id) {
            Node::Return { .. } => false,
            Node::LocalVariableWrite { name, value, .. } => {
                // Writes nested in the value (`z = (a = 1)`) are operand
                // writes the exact binding does not model — clear every
                // local they may write before the target's binding lands.
                let nested = local_writes_in(ast, *value);
                let bot = self.stmt_bot_tracked(ast, *value, bot_locals, seen);
                for n in &nested {
                    if n != name {
                        bot_locals.remove(n);
                    }
                }
                if bot {
                    bot_locals.insert(name.clone());
                } else {
                    bot_locals.remove(name);
                }
                true
            }
            Node::MultiWrite { targets, value, .. } => {
                // Destructuring is not a plain value copy: even when the RHS
                // types bot the target slots do not inherit that proof
                // (rigor-rs#1070: `b, = a; b` keeps the rescue arm live on
                // the oracle). Treat the write as an overwriting non-bot.
                let nested = local_writes_in(ast, *value);
                for n in &nested {
                    bot_locals.remove(n);
                }
                for (name, _) in targets.bound_names() {
                    bot_locals.remove(&name);
                }
                true
            }
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                for &stmt in body {
                    if !self.update_bot_bindings(ast, stmt, bot_locals, seen) {
                        return false;
                    }
                }
                true
            }
            Node::BeginRescue { clauses, main_body, .. } if clauses.is_empty() => {
                for &stmt in main_body {
                    if !self.update_bot_bindings(ast, stmt, bot_locals, seen) {
                        return false;
                    }
                }
                true
            }
            // Every other statement shape — a conditional, a loop, a call
            // with a block or operand writes, a pattern bind — is not
            // modeled exactly: clear every local it may write.
            _ => {
                for name in local_writes_in(ast, id) {
                    bot_locals.remove(&name);
                }
                true
            }
        }
    }

    /// [`Self::stmt_bot`] under the local-write proof of
    /// [`Self::sequence_bot_tracked`]. The only added leaf is a local read;
    /// the carriers mirror `stmt_bot` so `return a`, `(a)`, a folded `if`
    /// and a write of `a` keep the reference's value-type propagation.
    fn stmt_bot_tracked(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        bot_locals: &HashSet<String>,
        seen: &mut Vec<String>,
    ) -> bool {
        match ast.get(id) {
            Node::LocalVariableRead { name, .. } => bot_locals.contains(name),
            Node::Return { values, .. } => match values.as_slice() {
                [v] => self.stmt_bot_tracked(ast, *v, bot_locals, seen),
                _ => false,
            },
            Node::Other { .. } => false,
            Node::Statements {
                kind: StatementsKind::Jump(JumpKind::Next | JumpKind::Break),
                body,
                ..
            } => {
                let mut locals = bot_locals.clone();
                self.sequence_bot_tracked(ast, body, &mut locals, seen)
            }
            Node::Statements { body, kind, .. } => {
                if !matches!(kind, StatementsKind::Sequence) {
                    return false;
                }
                let mut locals = bot_locals.clone();
                self.sequence_bot_tracked(ast, body, &mut locals, seen)
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => {
                let arm_bot = |arm: &[NodeId], seen: &mut Vec<String>| {
                    let mut locals = bot_locals.clone();
                    self.sequence_bot_tracked(ast, arm, &mut locals, seen)
                };
                match self.expr_truthiness(ast, *predicate, seen) {
                    Some(truthy) => {
                        let live = if truthy != *is_unless { then_body } else { else_body };
                        arm_bot(live, seen)
                    }
                    None => arm_bot(then_body, seen) && arm_bot(else_body, seen),
                }
            }
            Node::BeginRescue { clauses, main_body, .. } if clauses.is_empty() => {
                let mut locals = bot_locals.clone();
                self.sequence_bot_tracked(ast, main_body, &mut locals, seen)
            }
            Node::LocalVariableWrite { value, .. } => {
                self.stmt_bot_tracked(ast, *value, bot_locals, seen)
            }
            Node::InstanceVariableWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::ConstantWrite { value, .. }
            | Node::MultiWrite { value, .. } => {
                self.stmt_bot_tracked(ast, *value, bot_locals, seen)
            }
            // A tracked `a || 1` / `a && 1` is NOT bot merely because the
            // left local is: the oracle keeps the rescue arm live on a tail
            // `a || 1`, so the proof requires BOTH operands bot — the
            // decline side.
            Node::Logical { left, right, .. } => {
                self.stmt_bot_tracked(ast, *left, bot_locals, seen)
                    && self.stmt_bot_tracked(ast, *right, bot_locals, seen)
            }
            Node::Call {
                args,
                safe_nav,
                attribute_write,
                ..
            } if *attribute_write && !*safe_nav => {
                args.last().is_some_and(|&v| self.stmt_bot_tracked(ast, v, bot_locals, seen))
            }
            // A tuple element read propagates the element's bot (`[a][0]`),
            // while the tuple itself stays a value. Keep the proof to a
            // literal non-negative index inside the literal's extent.
            Node::Call {
                receiver: Some(receiver),
                method,
                args,
                safe_nav: false,
                ..
            } if method == "[]" => {
                let element = match ast.get(*receiver) {
                    Node::ArrayLit { elements, .. } if args.len() == 1 => {
                        match ast.get(args[0]) {
                            Node::IntegerLit { value: Some(index), .. } if *index >= 0 => {
                                elements.get(*index as usize).copied()
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                element.is_some_and(|element| {
                    self.stmt_bot_tracked(ast, element, bot_locals, seen)
                }) || self.exit_call_bot_seen(ast, id, seen)
            }
            Node::Call { .. } => self.exit_call_bot_seen(ast, id, seen),
            _ => false,
        }
    }

    /// Whether a non-local plain write's VALUE types `bot` (rigor-rs#956):
    /// a call value counts only through its own `bot` type — a
    /// receiverless `EXIT_CALLS` name, a Kernel-spelled non-returner
    /// ([`Self::kernel_call_terminates`]), or a same-file toplevel `def`
    /// with a provably-bot body ([`Self::def_exits`]) — never through an
    /// exiting receiver or argument: `@q = foo(raise)`, `@q =
    /// raise.to_s` and `@q = Foo.new(raise)` all keep a rescue arm live
    /// on the oracle. Every other value shape defers to
    /// [`Self::stmt_bot`] (`bot`, a `def` body) or [`Self::stmt_exits`].
    fn write_value_bot(
        &self,
        ast: &LoweredAst,
        value: NodeId,
        seen: &mut Vec<String>,
        bot: bool,
    ) -> bool {
        match ast.get(value) {
            Node::Call { .. } => self.exit_call_bot_seen(ast, value, seen),
            _ if bot => self.stmt_bot(ast, value, seen),
            _ => self.stmt_exits_at(ast, value, seen, false),
        }
    }

    pub(crate) fn stmt_bot(&self, ast: &LoweredAst, id: NodeId, seen: &mut Vec<String>) -> bool {
        match ast.get(id) {
            // `return e` yields `e`'s value — `return raise` produces none.
            Node::Return { values, .. } => match values.as_slice() {
                [v] => self.stmt_bot(ast, *v, seen),
                _ => false,
            },
            // The bare jumps yield the implicit `nil`/`e` — a value, not bot.
            Node::Other { .. } => false,
            // `next e` / `break e` yield `e` — bot iff `e` itself is.
            Node::Statements {
                kind: StatementsKind::Jump(JumpKind::Next | JumpKind::Break),
                body,
                ..
            } => self.arm_bot(ast, body, seen),
            Node::Statements { body, kind, .. } => {
                matches!(kind, StatementsKind::Sequence) && self.arm_bot(ast, body, seen)
            }
            // A receiverless `raise`/`exit`/… is the generic call arm's
            // question below: `bot` unless a project toplevel `def` binds
            // it (`def raise; end` makes `def die; raise; end` return
            // `nil` — rigor-rs#966).
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => match self.expr_truthiness(ast, *predicate, seen) {
                Some(truthy) => {
                    let live = if truthy != *is_unless {
                        then_body
                    } else {
                        else_body
                    };
                    self.arm_bot(ast, live, seen)
                }
                None => {
                    self.arm_bot(ast, then_body, seen) && self.arm_bot(ast, else_body, seen)
                }
            },
            // A clause-less `begin` is a parenthesised carrier
            // (`main_body == body`) or a real `begin … ensure … end` —
            // `ensure` contributes no value, so the begin is `bot` iff its
            // protected body is (rigor-rs#956).
            Node::BeginRescue { clauses, main_body, .. } if clauses.is_empty() => {
                self.arm_bot(ast, main_body, seen)
            }
            Node::LocalVariableWrite { value, .. } => self.stmt_bot(ast, *value, seen),
            // The other plain writes are `bot` iff their value is (`def
            // die; @q = raise; end` — rigor-rs#956), under the strict call
            // test [`Self::write_value_bot`] uses; operator/logical writes
            // are not (a `||=`/`&&=` read edge or an `op=` dispatch still
            // completes).
            Node::InstanceVariableWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::ConstantWrite { value, .. }
            | Node::MultiWrite { value, .. } => self.write_value_bot(ast, *value, seen, true),
            Node::Logical { left, .. } => self.stmt_bot(ast, *left, seen),
            Node::Call {
                args,
                safe_nav,
                attribute_write,
                ..
            } if *attribute_write && !*safe_nav => {
                args.last().is_some_and(|&v| self.stmt_bot(ast, v, seen))
            }
            // As in [`Self::stmt_exits_at`], an exiting receiver or
            // argument does not make the enclosing call `bot`: the oracle
            // types `foo(raise)` as `foo`'s return (rigor-rs#965).
            Node::Call { .. } => self.exit_call_bot_seen(ast, id, seen),
            _ => false,
        }
    }
}

/// Whether the call `call` binds the parameters of the toplevel `def` `def`
/// on the reference (`bind_params_from_call_types`,
/// `expression_typer.rb:5159`) — a strict subset, every unsure shape
/// declining (rigor-rs#966). The def takes no post positionals
/// (`bindable_param_shape?` declines posts outright), and the positional
/// count fits its required, optional and rest slots; a `(...)` slot is a
/// positional rest (`forwarding_params?`). Keyword parameters bind leniently
/// — a missing one, required or not, binds `Dynamic` (probed) — but a def
/// that takes keywords (`**rest` and `...` included) pops a trailing
/// `HashShape`-typed argument as the keyword hash before counting.
///
/// The call passes plain positionals, optionally followed by a bare keyword
/// hash of static-keyed pairs (`Node::Call`'s `args_static_kwhash_tail`),
/// which always types a `HashShape` and so is popped exactly when the def
/// takes keywords (rigor-rs#979). A splat, a `**h`, a dynamic key or `...`
/// changes the correspondence and declines. For a plain trailing positional
/// the pop depends on its type: a literal that can never type a `HashShape`
/// ([`never_hash_shape`]) is never popped; any other must fit with and
/// without the pop. A block or `&blk` never enters `arguments()`, so it does
/// not count.
fn call_binds_def_params(ast: &LoweredAst, call: NodeId, def: NodeId) -> bool {
    let (
        Node::Call {
            args,
            args_plain_positional,
            args_static_kwhash_tail,
            ..
        },
        Node::Definition { param_shape: p, .. },
    ) = (ast.get(call), ast.get(def))
    else {
        return false;
    };
    if p.posts != 0 {
        return false;
    }
    let argc = args.len();
    if *args_static_kwhash_tail {
        return shape_fits(p, if takes_keywords(p) { argc - 1 } else { argc });
    }
    if !*args_plain_positional {
        return false;
    }
    plain_args_fit(ast, args, p)
}

/// `bind_positional_params`'s count test: `n` positionals fill the
/// required slots and fit the optional ones, or a rest (`...` included)
/// takes the overflow.
fn shape_fits(p: &rigor_parse::ParamShape, n: usize) -> bool {
    p.required <= n && (p.has_rest || p.forwarding || n <= p.required + p.optional)
}

/// The reference's `takes_keywords?` (`**rest` and `...` included).
fn takes_keywords(p: &rigor_parse::ParamShape) -> bool {
    !p.keywords.is_empty() || p.has_kwrest
}

/// Plain positional `args` against `p`: a keyword-taking def pops a
/// trailing `HashShape`-typed argument. A trailing literal that never types
/// one ([`never_hash_shape`]) is never popped; any other must fit both with
/// and without the pop.
fn plain_args_fit(ast: &LoweredAst, args: &[NodeId], p: &rigor_parse::ParamShape) -> bool {
    let argc = args.len();
    match args.last() {
        Some(&last) if takes_keywords(p) && !never_hash_shape(ast, last) => {
            shape_fits(p, argc) && shape_fits(p, argc - 1)
        }
        _ => shape_fits(p, argc),
    }
}

/// rigor-rs#202: whether an explicit-receiver call with `args` binds the
/// project `def` parameters `p` on the reference
/// (`positional_correspondence` then `bind_params_from_call_types` /
/// `bind_params_without_correspondence`), a strict subset. Plain
/// positionals take [`call_binds_def_params`]'s test. A non-plain list
/// whose last argument lowers to a hash literal may end in a bare keyword
/// hash (counted as one `HashShape` positional, popped by a keyword-taking
/// def) or a `**{}` the reference drops, so it must fit both with and
/// without that slot. A static-keyed bare keyword hash
/// (`args_static_kwhash_tail`) always types a `HashShape`, so it is popped
/// exactly when the def takes keywords. Any other non-plain list holds a
/// `*splat` or `...`. The reference then binds with the positional
/// correspondence unknown, and that never declines. A def with post
/// positionals always declines (`bindable_param_shape?`).
pub(crate) fn explicit_call_binds_params(
    ast: &LoweredAst,
    args: &[NodeId],
    args_plain_positional: bool,
    args_static_kwhash_tail: bool,
    p: &rigor_parse::ParamShape,
) -> bool {
    if p.posts != 0 {
        return false;
    }
    if args_static_kwhash_tail {
        let argc = args.len();
        return shape_fits(p, if takes_keywords(p) { argc - 1 } else { argc });
    }
    if args_plain_positional {
        return plain_args_fit(ast, args, p);
    }
    match args.last() {
        Some(&last) if matches!(ast.get(last), Node::HashLit { .. }) => {
            shape_fits(p, args.len()) && shape_fits(p, args.len() - 1)
        }
        _ => true,
    }
}

/// Whether the argument `arg` is a literal the reference never types as a
/// `HashShape` — a scalar, string, symbol, array, regexp or range literal or a `->`
/// lambda — so
/// `bind_params_from_call_types` keeps it positional (rigor-rs#979). A hash
/// literal, a local, a call and every other shape may type one, and answer
/// `false`.
fn never_hash_shape(ast: &LoweredAst, arg: NodeId) -> bool {
    matches!(
        ast.get(arg),
        Node::IntegerLit { .. }
            | Node::FloatLit { .. }
            | Node::RationalLit { .. }
            | Node::ImaginaryLit { .. }
            | Node::StringLit { .. }
            | Node::InterpolatedString { .. }
            | Node::SymbolLit { .. }
            | Node::InterpolatedSymbol { .. }
            | Node::RegexpLit { .. }
            | Node::NilLit { .. }
            | Node::TrueLit { .. }
            | Node::FalseLit { .. }
            | Node::ArrayLit { .. }
            | Node::Range { .. }
            | Node::Lambda { .. }
    )
}

/// `BlockCallTiming::STOP_ITERATION_FREE_NODES` on the lowered arena —
/// the shapes a `loop` body may consist of while provably unable to
/// raise `StopIteration` (`may_raise_stop_iteration?`): a call,
/// `yield`, `super`, interpolation, a splat, a constant read
/// (`const_missing`), a `rescue`, a loop/`def`/class/lambda, a
/// gvar/cvar access, or any unlisted shape all decline. Whitelisted
/// carriers descend their children — a `break e.next` declines through
/// the `e.next` call.
fn stop_iteration_free(ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        Node::Statements { body, kind, .. } => match kind {
            StatementsKind::Sequence => body.iter().all(|&b| stop_iteration_free(ast, b)),
            // `BreakNode`/`NextNode`/`RedoNode` whitelist the jump;
            // `retry` re-runs a `begin` (`RetryNode` is not one) and
            // the recovery carriers flatten their children out of
            // shape.
            StatementsKind::Jump(JumpKind::Break | JumpKind::Next | JumpKind::Redo) => {
                body.iter().all(|&b| stop_iteration_free(ast, b))
            }
            _ => false,
        },
        Node::Other { jump, .. } => {
            matches!(jump, Some(JumpKind::Break | JumpKind::Next | JumpKind::Redo))
        }
        Node::Return { values, .. } => values.iter().all(|&v| stop_iteration_free(ast, v)),
        // `ParenthesesNode` — a clause-less `begin` is a real
        // `begin…end` or an `else`/carrier (`BeginNode` is not
        // whitelisted), so only the paren carrier descends.
        Node::BeginRescue { main_body, clauses, .. } => {
            clauses.is_empty()
                && ast.is_paren_carrier(id)
                && main_body.iter().all(|&b| stop_iteration_free(ast, b))
        }
        Node::IntegerLit { .. }
        | Node::FloatLit { .. }
        | Node::RationalLit { .. }
        | Node::ImaginaryLit { .. }
        | Node::StringLit { .. }
        | Node::SymbolLit { .. }
        | Node::NilLit { .. }
        | Node::TrueLit { .. }
        | Node::FalseLit { .. }
        | Node::SelfExpr { .. }
        | Node::LocalVariableRead { .. } => true,
        // `InstanceVariableReadNode` lowers to `VariableRead` — ivar
        // sigils only (`@@c` / `$g` are not whitelisted).
        Node::VariableRead { name, .. } => is_ivar(name),
        Node::LocalVariableWrite { value, .. } | Node::InstanceVariableWrite { value, .. } => {
            stop_iteration_free(ast, *value)
        }
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            stop_iteration_free(ast, *predicate)
                && then_body.iter().all(|&b| stop_iteration_free(ast, b))
                && else_body.iter().all(|&b| stop_iteration_free(ast, b))
        }
        Node::Logical { left, right, .. } => {
            stop_iteration_free(ast, *left) && stop_iteration_free(ast, *right)
        }
        Node::ArrayLit { elements, .. } => {
            elements.iter().all(|&e| stop_iteration_free(ast, e))
        }
        _ => false,
    }
}

impl<'i> Typer<'i> {
    /// rigor-rs#482 — the arm hulls the reference elides but the port's
    /// syntax fold keeps live: an `if`/`unless`/ternary whose predicate the
    /// flow snapshot ([`Typer::always_truthy_snapshots`]) types as a
    /// `Type::Constant` while [`Typer::dead_positions`] records no folded arm
    /// for it (`h = {format: "text"}; if h[:format] == "json"`, `a = [1]; if
    /// a.empty?`).
    ///
    /// The reference never evaluates such an arm (`live_branch_for_if` on
    /// `branch_certainty`): its nodes read the predicate's edge scope, so the
    /// arm's own writes are invisible even to reads inside it and the
    /// predicate's subjects may narrow. The port evaluates it as live, so a
    /// row inside it can fire where the reference is silent (`z = nil;
    /// z.upcase`, `k = 1; puts if k == 2`). The rules layer declines every row
    /// inside these hulls — a decline only, so the port's liveness (and with
    /// it every row outside the arm) is unchanged (#442).
    ///
    /// A snapshot is a strict under-approximation of the reference's folder,
    /// so over-matching here only withholds rows the reference may also
    /// emit (a coverage loss, never a false positive).
    pub fn typed_only_dead_arms(
        &self,
        ast: &LoweredAst,
        snapshots: &std::collections::HashMap<NodeId, rigor_types::TypeId>,
        interner: &rigor_types::Interner,
    ) -> Vec<Span> {
        if snapshots.is_empty() {
            return Vec::new();
        }
        let dead = self.dead_positions(ast, &mut Vec::new());
        let mut out = Vec::new();
        for (id, n) in ast.iter() {
            let Node::If { then_body, else_body, is_unless, .. } = n else {
                continue;
            };
            let Some(&ty) = snapshots.get(&id) else { continue };
            let truthy = match interner.get(ty) {
                rigor_types::Type::Constant(Scalar::Nil | Scalar::Bool(false)) => false,
                rigor_types::Type::Constant(_) => true,
                _ => continue,
            };
            let dead_body = if truthy != *is_unless { else_body } else { then_body };
            let Some(hull) = body_hull(ast, dead_body) else { continue };
            if !dead.arm_dead(Some(hull)) {
                out.push(hull);
            }
        }
        out
    }
}

/// Every local name a node may WRITE, structurally — the kill-by-default
/// census [`DeadPositions::update_bot_bindings`] clears. Write forms: a
/// plain or operator local write, a masgn target, a pattern-binding
/// `UnmodeledWrite` (named captures included), a `for` index, a `rescue
/// => e` reference. The walk descends every child position — operands,
/// block bodies, control-flow arms, `Range` bounds (which
/// `node_child_ids` deliberately leaves unlinked for its other consumers)
/// — because any of them may run and overwrite the local; nested
/// `def`/`class`/`module` bodies are another scope and skipped. A missing
/// write here over-proves `bot` (unsound), so the walk errs toward
/// counting a shape rather than missing it.
fn local_writes_in(ast: &LoweredAst, root: NodeId) -> HashSet<String> {
    let mut out = HashSet::new();
    let root_span = ast.get(root).span();
    // Pattern binds and regexp named captures lower as floating
    // `UnmodeledWrite` markers rather than structural children. Scan them by
    // span as well as walking the arena; over-clearing is the sound side of
    // this bot proof.
    for (_, node) in ast.iter() {
        if let Node::UnmodeledWrite { names, span, .. } = node {
            if root_span.0 <= span.0 && span.1 <= root_span.1 {
                out.extend(names.iter().cloned());
            }
        }
    }
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let node = ast.get(id);
        match node {
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => continue,
            Node::LocalVariableWrite { name, .. } | Node::LocalVariableOpWrite { name, .. } => {
                out.insert(name.clone());
            }
            Node::MultiWrite { targets, .. } => {
                for (name, _) in targets.bound_names() {
                    out.insert(name);
                }
            }
            Node::UnmodeledWrite { names, .. } => {
                out.extend(names.iter().cloned());
            }
            Node::Loop { index, .. } => {
                for (name, _) in index {
                    out.insert(name.clone());
                }
            }
            Node::BeginRescue { clauses, .. } => {
                for clause in clauses {
                    if let Some(name) = &clause.bound_name {
                        out.insert(name.clone());
                    }
                }
            }
            _ => {}
        }
        crate::flow_writes::node_child_ids(node, &mut stack);
        // `Range` bounds are linked in the arena but deliberately absent
        // from `node_child_ids` (its shadow-scope consumer keeps them
        // declined); a write in one still runs.
        if let Node::Range { left, right, .. } = node {
            stack.extend(left.iter().copied());
            stack.extend(right.iter().copied());
        }
    }
    out
}
