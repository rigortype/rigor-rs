//! Legacy exit helpers retained for the dark S2b path, plus Scope-reader gates.

use std::collections::HashSet;

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, StatementsKind};

use crate::{
    Typer,
    class_operand::{OperandKind, OperandResolution},
    reach_index::ReachIndex,
};

impl<'i> Typer<'i> {
    /// The statically-known name of a `ConstantRead`/`ConstantPath` node (both
    /// lower to `ConstantRead`), resolved lexically at `use_span`'s prefix —
    /// or `None` when the node is not a static constant (`dynamic_base`, the
    /// reference's `qualified_name_or_nil` answering nil — rigor-rs#670) OR a
    /// project declaration shadows the name ([`SourceIndex::constant_shadowed`]
    /// — decline entirely; this slice never narrows to a project nominal).
    ///
    /// S2 (2026-08-08): the name is additionally resolved to a QUALIFIED KEY
    /// here, at MINT time, because this is where the use site's lexical
    /// `enclosing_prefix` is available — the class-narrowing fact then carries
    /// a resolved key rather than the verbatim source spelling. Three spellings
    /// of the same class must reach the same key (probes p3a–p3d): a relative
    /// `HTTP` inside `module URI`, a qualified `URI::HTTP`, and an absolute
    /// `::URI::HTTP` all render `for URI::HTTP` on the reference.
    ///
    /// [`SourceIndex::constant_shadowed`]: crate::SourceIndex::constant_shadowed
    pub(crate) fn resolved_static_constant(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        use_span: rigor_parse::Span,
    ) -> Option<String> {
        // rigor-rs#709: the static/dynamic/rooted sniff and the lexical
        // shadow walk live in `class_operand`; this consumer keeps only its
        // own FP-safe mint gate (a project/ancestor shadow never narrows a
        // Dynamic subject to a project nominal).
        match self.class_operand(ast, id, use_span, OperandKind::CaseEq) {
            OperandResolution::Resolved { class, shadowed: false, .. } => Some(class),
            _ => None,
        }
    }

    /// [`Typer::resolved_static_constant`] for the `is_a?`/`instance_of?` arm,
    /// which needs the SHADOWED case as a fact rather than as a decline:
    /// `(resolved qualified key, mintable)`. `mintable` is `false` exactly when
    /// the project declares the name in a lexically visible scope — the same
    /// predicate `resolved_static_constant` declines on — so the guard can
    /// collapse a precise carrier without ever narrowing TO a project nominal.
    pub(crate) fn guard_constant(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        use_span: rigor_parse::Span,
    ) -> Option<(String, bool)> {
        // rigor-rs#709: `class_operand` owns the static spelling, rooted
        // known-class gate and lexical shadow walk. This adapter keeps the
        // legacy `(class, mintable)` shape used by the narrowing facts.
        match self.class_operand(ast, id, use_span, OperandKind::Predicate) {
            OperandResolution::Resolved { class, mintable, .. } => Some((class, mintable)),
            OperandResolution::Declined | OperandResolution::Dynamic { .. } => None,
        }
    }

    /// Resolve a guard constant's SOURCE SPELLING to the qualified key it names,
    /// by Ruby's (and RBS's) own rule: an ABSOLUTE reference (`::File::Stat`)
    /// drops its root marker and is looked up as written; a relative one is
    /// tried against each enclosing lexical scope innermost-outward, then at the
    /// root. The first scope that KNOWS the name wins — deterministic, so there
    /// is no residual ambiguity to decline on (the reference resolves the same
    /// way, probes q9/q9b).
    ///
    /// A name nothing knows is returned as written (minus the root marker): the
    /// witness gate declines it anyway (probes p2/p2b are reference-silent), and
    /// leaving it verbatim keeps `guard_meet_precise` seeing exactly what it saw
    /// before this slice.
    pub(crate) fn resolve_constant_as_written(
        &self,
        name: &str,
        prefix: &[String],
        rooted: bool,
    ) -> String {
        // `rooted` is `Node::ConstantRead`'s flag — the lowering renders `::C`
        // UNROOTED, so the `starts_with` sniff the old code relied on was dead
        // and a rooted operand walked the lexical ladder (rigor-rs#672).
        if !rooted {
            for depth in (1..=prefix.len()).rev() {
                let cand = format!("{}::{name}", prefix[..depth].join("::"));
                if self.constant_names_a_known_class(&cand) {
                    return cand;
                }
            }
        }
        name.to_string()
    }

    /// Whether `qname` names a class/module some AUTHORITATIVE surface knows —
    /// the bundled RBS qualified registry or the project's own `sig/`. In-source
    /// declarations are deliberately NOT consulted: the reference is silent on
    /// them for the ADR-0033 provenance reason (probes p4a/p4b/p5), so resolving
    /// to one could only ever change which name a declined witness carries.
    pub(crate) fn constant_names_a_known_class(&self, qname: &str) -> bool {
        self.index.knows_qualified_class(qname) || self.index.is_qualified_project_sig_class(qname)
    }
}

/// Whether a branch body's final statement EXITS the surrounding control flow
/// — a `return`, an argument-less `next`/`break`, or a receiverless `raise` (a
/// conservative approximation of the reference's
/// `branch_unconditionally_exits?`, `statement_evaluator.rb:2836`; missing a
/// termination only loses narrowing, never adds one). Descends the pure
/// statement carriers
/// (`Statements`, and a `BeginRescue` with no rescue clauses and no ensure —
/// the lowered `else`-clause / parenthesized-group shape; a real
/// `begin`/`rescue` declines, its tail `return` may be skipped by a raise
/// before it).
///
/// `body` must be an arm the reference hands `branch_terminates?` as a
/// STATEMENTS node — an `if`/`unless` body (`node.statements`) — so the
/// syntactic test applies to its tail. An `else`/elsif arm or a `case` arm
/// takes [`value_branch_terminates`] instead.
pub(crate) fn branch_terminates(t: &Typer<'_>, ast: &LoweredAst, body: &[NodeId]) -> bool {
    arm_terminates(t, ast, body, true)
}

/// [`branch_terminates`] for an arm `branch_unconditionally_exits?` has no
/// case for — an `if`'s `ElseNode` or elsif `subsequent`, a `case`'s
/// `WhenNode`/`InNode`/`ElseNode` (`join_case_branch_scopes`) — so only the
/// arm's TYPE decides: a receiverless `raise` that a project toplevel `def
/// raise; end` answers types `nil` and keeps the arm live (rigor-rs#966).
pub(crate) fn value_branch_terminates(t: &Typer<'_>, ast: &LoweredAst, body: &[NodeId]) -> bool {
    arm_terminates(t, ast, body, false)
}

fn arm_terminates(t: &Typer<'_>, ast: &LoweredAst, body: &[NodeId], syntactic: bool) -> bool {
    match body.last() {
        Some(&last) => stmt_terminates(t, ast, last, syntactic),
        None => false,
    }
}

/// `syntactic` is set while the walk stands where the reference's
/// `branch_unconditionally_exits?` itself recurses — the arm's statement
/// list and a `(…)` body. Everywhere else only the `Bot` half speaks.
pub(crate) fn stmt_terminates(t: &Typer<'_>, ast: &LoweredAst, id: NodeId, syntactic: bool) -> bool {
    match ast.get(id) {
        Node::Return { .. } => true,
        // An argument-less `next`/`break` (`Node::Other`'s `jump` tag). The
        // reference accepts them unconditionally — no in-block gate, no
        // loop-body special case — and the probe matrix reproduces that:
        // `next`/`break` in a block (`p1`/`p2`/`p3`), in a `while`/`until` body
        // (`p5`/`p5b`/`p5c`), in a `lambda`/`define_method`/`loop`/`times`
        // block (`q15`/`q16`/`r2`/`q18`) all narrow past the guard, and the
        // loop-carried rebind AFTER the use (`p6`, `r11` — the shape 3b-1
        // declined loop BODIES over) still fires there. We reach a strict
        // subset of that: a `while`/`until` BODY is never descended
        // (`Node::Loop`), a fact never escapes the block (`join_cenv` keeps
        // only `Bot` — probes `p9`/`p9b`/`p13`/`q10`/`r13`, all
        // reference-silent), and a rebind BEFORE the use kills it (`q17`).
        Node::Other { jump: Some(_), .. } => true,
        // A VALUED `next e` / `break e` exits the branch exactly like the
        // argument-less forms — `branch_unconditionally_exits?` does not look
        // at `NextNode`/`BreakNode`'s arguments. `retry` is not in that
        // syntactic set — it re-enters the `begin` rather than leaving it —
        // but its VALUE type is `bot` (`type_of_jump`), so the
        // `branch_terminates?` type half still drops an arm ending in one.
        Node::Statements { kind: StatementsKind::Jump(kind), .. } => {
            matches!(kind, JumpKind::Next | JumpKind::Break | JumpKind::Retry)
        }

        // `EXIT_CALL_NAMES` (`raise throw exit abort fail`,
        // statement_evaluator.rb:9666) in a syntactic position, else the
        // type half: Kernel's signature returns `bot` unless a project
        // toplevel `def` of the name binds the call (`def raise; end` types
        // it `nil` — rigor-rs#966), which [`Typer::exit_call_bot`]
        // answers. `exit!` is absent from the syntactic set — its type
        // speaks through the general call arm below.
        Node::Call { receiver: None, method, .. }
            if matches!(method.as_str(), "raise" | "throw" | "exit" | "abort" | "fail") =>
        {
            syntactic || t.exit_call_bot(ast, id)
        }
        // A clause-less `BeginRescue` is a reused carrier (a parenthesised
        // group, an `else` clause, a `case`/`in` arm — `main_body == body`
        // there) OR a real `begin … end`, which can carry ONLY an `ensure`
        // beside it (a bare `else` without `rescue` is a syntax error). For
        // the real begin the flat `body`'s tail is the ENSURE's last
        // statement, but `ensure` contributes no value path — the begin
        // exits iff its PROTECTED body does: `begin; raise; ensure; nil;
        // end` terminates on the oracle while `begin; 1; ensure; raise;
        // end` does not (rigor-rs#956).
        Node::BeginRescue { main_body, clauses, .. }
            if clauses.is_empty() =>
        {
            arm_terminates(t, ast, main_body, syntactic && ast.is_paren_carrier(id))
        }
        // `branch_terminates?`'s Bot half for the plain-write family: a
        // write's type IS its value's, so a write terminates exactly when
        // the value does (`x = raise`, `@q = raise`, `@@q = raise`, `$q =
        // raise`, `Q = raise`, `q, r = raise`, `x = begin; raise; ensure;
        // nil; end` — all `bot` on the oracle). OPERATOR/logical writes
        // are excluded: `x += raise`, `x ||= raise`, `x &&= raise` all keep
        // the arm live on the oracle (the `||=`/`&&=` read edge completes
        // and the dispatched op types non-bot).
        Node::LocalVariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::ConstantWrite { value, .. }
        | Node::MultiWrite { value, .. } => stmt_terminates(t, ast, *value, false),
        // The write-call spelling of the same rule, keyed on Prism's
        // `attribute_write?` like the oracle's `attribute_write_value`
        // (expression_typer.rb:2026): `h[:k] = raise` and `o.attr = raise`
        // (and the explicit `o.attr=(raise)`) type `bot` on the oracle
        // because the assigned VALUE — the call's LAST argument — does.
        // Other argument positions do not count (`h[raise] = 1` keeps the
        // arm live, like `foo(raise)`), the explicit `h.[]=(k, raise)`
        // spelling is NOT an attribute write (`CallNode::is_attribute_write`
        // is false — the oracle types it by the `[]=` dispatch and keeps the
        // arm live; rigor-rs#964), and neither is a safe-nav setter —
        // `o&.attr = raise` skips the store on a `nil` receiver (the oracle
        // still terminates it when the receiver proves non-nil; until the
        // walk can prove that, the decline side — rigor-rs#964). A splat
        // RHS (`o.attr = *a`) needs no explicit check: the splat lowers to
        // a recovery carrier that never terminates, matching the oracle's
        // `return result if rhs.is_a?(SplatNode)`.
        Node::Call {
            args,
            safe_nav,
            attribute_write,
            ..
        } if *attribute_write && !*safe_nav => {
            args.last().is_some_and(|&v| stmt_terminates(t, ast, v, false))
        }
        // `branch_terminates?`'s Bot half for every other call shape
        // (rigor-rs#1011 — placed AFTER the attribute-write arm so a
        // setter's `=` name never reaches it): `exit!` and any other
        // receiverless name a same-file toplevel `def` answers with a
        // `bot` body (`def die; raise; end` — `def_exits` is
        // name-agnostic), the `bot`-returning Kernel functions
        // (`exec`, `sleep` off its arity-1 overload, `loop` with a
        // StopIteration-free block — `rescue; x = "t"; loop do nil end`),
        // and a resolvable constant receiver's all-`bot` member
        // (`Kernel.raise`, `::Kernel.exit`, `Process.exit`).
        Node::Call { .. } => t.exit_call_bot(ast, id),
        // `branch_unconditionally_exits?` recurses into `if`/`unless` only
        // when BOTH arms exit — an `if` with no else falls through on the
        // falsey edge, so it never qualifies
        // (statement_evaluator.rb:9688). Without this arm a folded
        // arm's effects still landed where the reference drops the whole
        // scope (`if true; x = "s"; if c; raise; else; raise; end; end`
        // answered `for "a"` on the oracle — rigor-rs#942 review).
        Node::If { predicate, then_body, else_body, is_unless, .. } => {
            // `branch_terminates?`'s Bot half folds a decided predicate:
            // `live_branch_for_if` evaluates ONE arm, so the if's type is
            // the live arm's alone — `raise if helper` types `bot` when
            // `helper` folds truthy and the arm exits even with no else
            // (rigor-rs#965; `dead.rs`'s `stmt_exits_at` twin). An empty
            // live arm — the implicit `nil` edge of `if false; raise; end`
            // — never exits.
            match crate::version_guard::guard_truthiness(ast, *predicate)
                .or_else(|| t.expr_truthiness(ast, *predicate, &mut Vec::new()))
            {
                Some(truthy) => {
                    let live = if truthy != *is_unless { then_body } else { else_body };
                    value_branch_terminates(t, ast, live)
                }
                None => {
                    !else_body.is_empty()
                        && value_branch_terminates(t, ast, then_body)
                        && value_branch_terminates(t, ast, else_body)
                }
            }
        }
        // `branch_terminates?`'s Bot half, approximated syntactically: a
        // `case`/`case…in` whose every arm exits types `Bot`. The else
        // clause must be present for a `case`/`when` (a missing else falls
        // through to `nil`); a `case`/`in` — whose branches lower to
        // `BeginRescue` carriers — cannot fall through at all (a non-match
        // raises `NoMatchingPatternError`), so every branch body exiting
        // already types `Bot`. The else body must exit whenever present.
        Node::Case { branches, else_body, .. } => {
            let all_in_branches = !branches.is_empty()
                && branches
                    .iter()
                    .all(|&b| matches!(ast.get(b), Node::BeginRescue { .. }));
            let falls_through = else_body.is_empty() && !all_in_branches;
            !falls_through
                && (else_body.is_empty() || value_branch_terminates(t, ast, else_body))
                && branches.iter().all(|&b| stmt_terminates(t, ast, b, false))
        }
        // A `when` clause's exit is its body's — its conditions only pick
        // WHICH body runs, they cannot complete the branch themselves.
        Node::When { body, .. } => value_branch_terminates(t, ast, body),
        // A `begin … rescue … end` exits only when every live VALUE path
        // exits: every rescue clause, plus the normally-completing path —
        // which is the protected body's own statements with no `else`,
        // but the ELSE's statements when one is present (`else` replaces
        // the body's value, so `begin; nil; rescue; raise; else; raise;
        // end` is `bot` on the oracle even though `nil` never exits).
        // The else joins unconditionally: `else; nil` — even unreachable
        // behind an exiting body — keeps the begin non-`bot` and the arm
        // live, and an empty `else; end` still contributes `nil`
        // (rigor-rs#952). `ensure` runs on either path and contributes no
        // value, so it does not count toward exiting.
        Node::BeginRescue { main_body, body, clauses, ensure_body, has_else, .. }
            if !clauses.is_empty() =>
        {
            // The else statements ride the flat `body` after every
            // clause's exceptions+body and before `ensure_body`
            // (ast/builder/control.rs); a real `begin` admits an `else`
            // only beside a `rescue`, and `has_else` counts an empty one
            // — whose missing statements leave an empty slice, a `nil`
            // path `branch_terminates` declines.
            let normal_path_exits = if *has_else {
                let else_start = main_body.len()
                    + clauses
                        .iter()
                        .map(|c| c.exceptions.len() + c.body.len())
                        .sum::<usize>();
                let else_end = body.len().saturating_sub(ensure_body.len());
                value_branch_terminates(t, ast, body.get(else_start..else_end).unwrap_or(&[]))
            } else {
                value_branch_terminates(t, ast, main_body)
            };
            normal_path_exits
                && clauses
                    .iter()
                    .all(|c| value_branch_terminates(t, ast, &c.body))
        }
        // A recovery carrier's children are flattened out of expression
        // structure (`raise X rescue nil` recovers the `raise` call), so only a
        // real sequence ends where its last child does.
        Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
            arm_terminates(t, ast, body, syntactic)
        }
        _ => false,
    }
}

/// Whether a branch body leaves through a `next`/`break` jump on every
/// terminal path — the jump-only subset of [`branch_terminates`]
/// (rigor-rs#1044). Inside a jump-loop body such an arm's scope is NOT
/// dead: the reference's `break`/`next` sinks carry it into
/// `join_break_scopes` / the iteration-exit join (`loop_iteration`), so
/// the loop overlay's arm walk must JOIN the arm where
/// [`branch_terminates`] / [`value_branch_terminates`] /
/// [`branch_certainly_exits`] drop it. The errors cost asymmetrically the
/// other way than here — a false negative only keeps today's drop (a
/// coverage loss), a false positive would join a write the reference
/// drops — so the walk recognises only the shapes whose termination is
/// EXCLUSIVELY a jump: a `next`/`break` statement (argument-less or
/// valued) at the arm's tail, inside the pure statement carriers, or an
/// `if`/`unless` whose BOTH arms jump-exit. `redo`/`retry` never qualify
/// (a `redo` re-enters the iteration, a `retry` the `begin` — neither
/// scope reaches the loop's exit joins), and neither do `return`/`raise`
/// nor the `case`/`begin`-`rescue` recursions [`stmt_terminates`] knows.
pub(crate) fn branch_jump_exits(ast: &LoweredAst, body: &[NodeId]) -> bool {
    match body.last() {
        Some(&last) => stmt_jump_exits(ast, last),
        None => false,
    }
}

fn stmt_jump_exits(ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        // `Node::Other`'s `jump` tag is only ever `Some` for an
        // argument-less `next`/`break` (ast/builder/jumps.rs).
        Node::Other { jump: Some(_), .. } => true,
        Node::Statements { kind: StatementsKind::Jump(kind), .. } => {
            matches!(kind, JumpKind::Next | JumpKind::Break)
        }
        // The pure statement carriers — an `else` clause, a parenthesized
        // group, a statement sequence, and a real clause-less `begin` —
        // end where their last statement does; `ensure` contributes no
        // value path exactly as in [`stmt_terminates`].
        Node::BeginRescue { main_body, clauses, .. } if clauses.is_empty() => {
            branch_jump_exits(ast, main_body)
        }
        Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
            branch_jump_exits(ast, body)
        }
        // Mirroring [`stmt_terminates`]'s `if` arm: both arms jumping
        // leaves no fall-through path. A write inside either arm rides
        // its own jump's sink scope, so the join is right for both.
        Node::If { then_body, else_body, .. } => {
            !else_body.is_empty()
                && branch_jump_exits(ast, then_body)
                && branch_jump_exits(ast, else_body)
        }
        _ => false,
    }
}

/// `branch_certainly_exits?` (statement_evaluator.rb:9712) — the STRICT,
/// syntactic-only exit test `if_join` applies to the body arm beside an
/// `else`: a `return`/`next`/`break`, a receiverless `raise`/`fail`/`exit`/
/// `exit!`/`abort`/`throw` call no project `def` names
/// (`!scope.project_method_name?`), a statement list or else/paren carrier whose last
/// statement exits, an `if`/`unless` whose BOTH arms certainly exit, and
/// a `case`/`case…in` with a present else whose every branch body
/// certainly exits (`case_certainly_exits?`). A `begin`/`rescue` is
/// deliberately NOT recognised — it is absent from the reference's case
/// list — and neither is the `Bot` half [`branch_terminates`] adds.
pub(crate) fn branch_certainly_exits(t: &Typer<'_>, ast: &LoweredAst, body: &[NodeId]) -> bool {
    match body.last() {
        Some(&last) => stmt_certainly_exits(t, ast, last),
        None => false,
    }
}

fn stmt_certainly_exits(t: &Typer<'_>, ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        Node::Return { .. } => true,
        Node::Other { jump: Some(_), .. } => true,
        Node::Statements { kind: StatementsKind::Jump(kind), .. } => {
            matches!(kind, JumpKind::Next | JumpKind::Break)
        }
        // `CERTAIN_EXIT_NAMES` — `exit!` is here and NOT in the looser
        // `EXIT_CALL_NAMES` [`stmt_terminates`] mirrors
        // (statement_evaluator.rb:9666 vs :9743).
        // `certain_exit_call?`'s `!scope.project_method_name?` veto: ANY
        // project `def` of the name — on any class or module, either side
        // — disqualifies it (rigor-rs#966; `class C; def raise; end; end;
        // if c; raise; else; x = "s"; end` joins both arms on the oracle).
        Node::Call { receiver: None, method, .. }
            if matches!(
                method.as_str(),
                "raise" | "fail" | "exit" | "exit!" | "abort" | "throw"
            ) =>
        {
            !t.project_defines_anywhere(method)
        }
        Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
            branch_certainly_exits(t, ast, body)
        }
        // The carriers `branch_certainly_exits?` DOES unwrap — an
        // `ElseNode`'s statements and a `ParenthesesNode`'s body. A real
        // `begin` node is not in its case list, so only the two carrier
        // identities qualify.
        Node::BeginRescue { body, .. }
            if ast.is_else_carrier(id) || ast.is_paren_carrier(id) =>
        {
            branch_certainly_exits(t, ast, body)
        }
        Node::If { then_body, else_body, .. } => {
            !else_body.is_empty()
                && branch_certainly_exits(t, ast, then_body)
                && branch_certainly_exits(t, ast, else_body)
        }
        // `case_certainly_exits?` — an else clause must be PRESENT for
        // either case kind (`!node.else_clause.nil?`,
        // statement_evaluator.rb:9736) — a `case`/`in` without one is not
        // recognised even though it cannot match-fall-through.
        Node::Case { branches, else_body, .. } => {
            !else_body.is_empty()
                && branch_certainly_exits(t, ast, else_body)
                && branches.iter().all(|&b| match ast.get(b) {
                    Node::When { body, .. } => branch_certainly_exits(t, ast, body),
                    Node::BeginRescue { body, .. } => branch_certainly_exits(t, ast, body),
                    _ => false,
                })
        }
        _ => false,
    }
}

/// Is `id` a binding VALUE whose carrier BOTH engines type `Dynamic`/`Top`?
///
/// The allow-list half of the carrier-fidelity fix
/// (docs/notes/20260808-narrowing-carrier-fidelity-fp.md). `narrow_class_other`
/// narrows a `Dynamic`/`Top` carrier only, so "we narrow only Dynamic" is a
/// SUBSET rule exactly while `Dynamic` means the same thing in both engines —
/// and it does not: rigor-rs collapses to `Dynamic[top]` a long tail of
/// carriers the reference types precisely (a `Logical` union, a `Range`, a
/// `Proc`, `self`, a `case`/`if` union, `defined?`, a loop's `nil`, …). On each
/// of those our gate fires where theirs declines — a live false positive.
///
/// Enumerating the coarse carriers is a losing game (`__method__`, `proc { }`,
/// `binding` and `defined?` all hide inside the same `Call`/`Statements`
/// carriers as the safe shapes), so the gate is an ALLOW-list instead, and every
/// member is oracle-measured as FIRING on the reference:
///
/// - a bare local that is itself narrowable (a parameter, or bound to a member
///   of this list) — `ctrl_param`, `ctrl_unbound`, `blockparam`, `allow_kwarg`,
///   `allow_optarg`, `allow_restarg`, `allow_block_arg`;
/// - an `@ivar` / `@@cvar` / `$gvar` read — the reference types none of them
///   (`ivar_read`, `gvar_read`, `cvar_read`);
/// - a call THROUGH such a receiver: an untyped receiver resolves no method on
///   either side, so the result is untyped on both (`plain_call_dyn`,
///   `index_read`, `safenav`, `block_call_dyn`, `call_chain`, `call_ivar_recv`,
///   `call_gvar_recv`, `allow_param_index`). `self` is deliberately NOT a
///   narrowable receiver — the reference resolves an in-source method through
///   it and gets that method's real return (`call_self_recv` is an FP), and
///   neither is a `ConstantRead` (`recv_const_float`).
///
/// Everything else declines. That costs coverage on carriers the reference does
/// narrow (`yield`, `super`, an implicit-self call, a `begin`/`ensure` value, a
/// `case` with no `else`, a constant receiver) — a strict subset, never an FP.
fn narrowable_binding(ast: &LoweredAst, id: NodeId, coarse: &HashSet<String>, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    match ast.get(id) {
        Node::LocalVariableRead { name, .. } => !coarse.contains(name),
        Node::VariableRead { .. } => true,
        Node::Call { receiver: Some(r), .. } => {
            narrowable_binding(ast, *r, coarse, depth - 1)
        }
        _ => false,
    }
}

/// The local names in ONE scope whose binding is not a [`narrowable_binding`] —
/// the set the `is_a?`/`case-when` gate refuses to narrow.
///
/// Scope-wide rather than flow-sensitive: a name coarse at ANY binding site in
/// the scope is coarse throughout it. That is deliberately conservative (a
/// rebind never resurrects narrowability) and needs no extra env threading.
/// The scope is delimited by its statements' byte range MINUS the range of every
/// nested `def`/`class`/`module`, whose locals are their own scope's business
/// (each gets its own `coarse_locals` call).
///
/// Three binding kinds enter the set:
/// - a `LocalVariableWrite` whose value is not a narrowable carrier;
/// - EVERY `LocalVariableOpWrite` (`h ||= {}` is a union on the reference —
///   probe `logical_orassign` — and our op-write arm types it `Dynamic[top]`);
/// - every `rescue => e` capture (the reference binds the exception CLASS).
///
/// `MultiWrite` targets are deliberately absent: destructuring loses precision
/// on both sides, and all three measured shapes (`multiwrite`, `mw_from_call`,
/// `mw_from_logical`) fire on the reference.
pub(crate) fn coarse_locals(
    ast: &LoweredAst,
    body: &[NodeId],
    index: &ReachIndex,
) -> HashSet<String> {
    let mut coarse: HashSet<String> = HashSet::new();
    let Some(lo) = body.iter().map(|&s| ast.get(s).span().0).min() else {
        return coarse;
    };
    let hi = body.iter().map(|&s| ast.get(s).span().1).max().unwrap_or(lo);
    // Both scans below are span-local. Going through `nodes_within` keeps
    // a file of thousands of sibling methods from paying a whole-arena scan
    // to compute each method's empty coarse set (rigor-rs#980). The final
    // fixpoint is order-independent, so the range index's start order is
    // equivalent to the original arena walk here.
    // A containment index, not a scan per node: the top-level body's range
    // holds every method of the file (rigor-rs#1107).
    let nested = crate::span_index::SpanCover::new(
        index
            .nodes_within(ast, (lo, hi))
            .filter(|&id| {
                matches!(
                    ast.get(id),
                    Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }
                )
            })
            .map(|id| ast.get(id).span())
            .collect(),
    );
    let inside = |sp: rigor_parse::Span| lo <= sp.0 && sp.1 <= hi && !nested.covers(sp);
    // (name, Some(value)) — narrowable iff the value is; (name, None) —
    // unconditionally coarse.
    let mut bindings: Vec<(String, Option<NodeId>)> = Vec::new();
    for id in index.nodes_within(ast, (lo, hi)) {
        match ast.get(id) {
            Node::LocalVariableWrite { name, value, span, .. } if inside(*span) => {
                bindings.push((name.clone(), Some(*value)));
            }
            Node::LocalVariableOpWrite { name, span, .. } if inside(*span) => {
                bindings.push((name.clone(), None));
            }
            Node::BeginRescue { clauses, span, .. } if inside(*span) => {
                for c in clauses {
                    if let Some(b) = &c.bound_name {
                        bindings.push((b.clone(), None));
                    }
                }
            }
            _ => {}
        }
    }
    // Fixpoint: a name whose value reads a name that just became coarse is
    // itself coarse. Monotone (the set only grows), so it terminates.
    loop {
        let mut changed = false;
        for (name, value) in &bindings {
            if coarse.contains(name) {
                continue;
            }
            let ok = value.is_some_and(|v| narrowable_binding(ast, v, &coarse, 32));
            if !ok {
                coarse.insert(name.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    coarse
}
