//! The reference's three branch-exit predicates, ported onto [`LoweredAst`].
//!
//! These functions are deliberately semantic twins, not a merger of the port's
//! legacy approximations:
//!
//! - [`branch_unconditionally_exits`] is the syntactic
//!   `branch_unconditionally_exits?` (`statement_evaluator.rb:9674`). In
//!   particular it does NOT unwrap an `ElseNode` at this pin: an `if` whose
//!   direct `else` arm exits therefore does not qualify through the `if` arm,
//!   however surprising that looks. `branch_terminates?` usually catches the
//!   same shape through its `Bot` half instead.
//! - [`branch_terminates`] is only the reference's OR-composition
//!   (`statement_evaluator.rb:9708`): syntactic exit, or the caller-supplied
//!   branch type is `Bot`. It does no type inference itself.
//! - [`branch_certainly_exits`] is the strict syntactic-only predicate
//!   (`statement_evaluator.rb:9720`), including `CERTAIN_EXIT_NAMES` and the
//!   project-method-name veto. It is not a stronger spelling of the first
//!   predicate: it adds `exit!` and `case`, unwraps `ElseNode`, excludes the
//!   `Bot` half, and vetoes names the project defines.
//!
//! F1 S2b switched `class_narrowing`, `guard_suppression` and `dead` onto
//! this module behind [`switch_on`]. Those walkers have no evaluated branch
//! type, so each supplies its legacy type walk as the `Bot` half (the
//! `bot` closures below); this module owns the syntactic half and the
//! `eval_if` / `if_join` arm-drop order ([`if_arm_drops`]). S2c moves the
//! collection rescue join onto [`body_terminates_with`] and removes the
//! intra-sequence exit test from statement replay. The dark S2b switch's
//! legacy paths still have callers.
//!
//! [`branch_terminates`]: crate::exits::branch_terminates

/// The S2b switch's default. Off restores the legacy `class_narrowing` /
/// `guard_suppression` / `dead` exit predicates unchanged (#1069's flag rule).
/// There is deliberately no environment variable: the flag changes
/// diagnostics, and a process-global toggle would race parallel tests.
///
/// OFF: PR #1140 reached review.md's two-round cap with a landing-blocking
/// item (a rescue-clause chain fact, fixed after round 2 but unreviewed), so
/// the slice lands dark as a neutral change. Turning it on needs a
/// fix-confirmation review; the switch-on behaviour is pinned by
/// `class_narrowing_tests::s2b_if_join_arm_drops_follow_the_reference`, and
/// the open rows are recorded on epic #1074.
pub(crate) const EXITS_SWITCH_DEFAULT: bool = false;

#[cfg(test)]
thread_local! {
    static TEST_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether the S2b consumers read this module ([`EXITS_SWITCH_DEFAULT`],
/// overridable per test thread by [`set_switch_for_test`]).
pub(crate) fn switch_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SWITCH.with(|t| t.get()) {
        return on;
    }
    EXITS_SWITCH_DEFAULT
}

/// Pin [`switch_on`] for the calling test's thread, for flag-off/flag-on
/// A/B tests. Thread-local so it cannot leak into tests running in parallel.
#[cfg(test)]
pub(crate) fn set_switch_for_test(on: Option<bool>) {
    TEST_SWITCH.with(|t| t.set(on));
}

/// Which arms of an `if` / `unless` the reference drops from the
/// continuation when the predicate is not folded: `eval_if` /
/// `eval_unless`'s two early returns, then `if_join`
/// (`statement_evaluator.rb:2289`, `:2331`, `:2368`). In order:
///
/// 1. no `else`, and the body arm passes `branch_terminates?` (syntactic on
///    the statement list, or its type is `Bot`): the body is dropped;
/// 2. a NON-EMPTY body beside an `else`/`elsif` that passes
///    `branch_terminates?` (syntactic on the raw subsequent node, or `Bot`):
///    the else is dropped and the body's scope wins, even when the body
///    exits too;
/// 3. an `else` beside a body that passes the strict
///    `branch_certainly_exits?`: the body is dropped. A `bot`-typed helper,
///    `Kernel.raise`, or a `raise` some project `def` names does not qualify
///    here (reference issues #1230, #3110);
/// 4. otherwise both arms join.
///
/// `then_body` is the `if` statements / `unless` body; `else_body` is the
/// lowered subsequent (one elsif `If` or else carrier), whatever edge runs
/// it. `then_bot` / `else_bot` are the caller's `Bot` half for that arm —
/// the legacy type walks, since these consumers have no evaluated type. An
/// empty arm types `nil` and never terminates, so neither closure is called
/// for one.
pub(crate) struct IfArmDrops {
    pub(crate) then_dropped: bool,
    pub(crate) else_dropped: bool,
}

pub(crate) fn if_arm_drops(
    t: &Typer<'_>,
    ast: &LoweredAst,
    then_body: &[NodeId],
    else_body: &[NodeId],
    then_bot: impl FnOnce() -> bool,
    else_bot: impl FnOnce() -> bool,
) -> IfArmDrops {
    if else_body.is_empty() {
        let then_dropped = !then_body.is_empty()
            && (branch_unconditionally_exits_body(ast, then_body) || then_bot());
        return IfArmDrops {
            then_dropped,
            else_dropped: false,
        };
    }
    if !then_body.is_empty() && (subsequent_unconditionally_exits(ast, else_body) || else_bot())
    {
        return IfArmDrops {
            then_dropped: false,
            else_dropped: true,
        };
    }
    IfArmDrops {
        then_dropped: branch_certainly_exits_body(t, ast, then_body),
        else_dropped: false,
    }
}

/// `branch_terminates?` on a lowered statement-list subject with the
/// caller's `Bot` half: the rescue-clause and statement-list sites. An empty
/// list never terminates.
pub(crate) fn body_terminates_with(
    ast: &LoweredAst,
    body: &[NodeId],
    bot: impl FnOnce() -> bool,
) -> bool {
    !body.is_empty() && (branch_unconditionally_exits_body(ast, body) || bot())
}

/// `branch_terminates?` on the node the reference caller hands it (a `case`
/// arm node, an `and`/`or` right operand), with the caller's `Bot` half.
pub(crate) fn node_terminates_with(
    ast: &LoweredAst,
    node: NodeId,
    bot: impl FnOnce() -> bool,
) -> bool {
    branch_unconditionally_exits(ast, node) || bot()
}

/// `branch_terminates?` on a lowered `if`/`unless` subsequent (the raw
/// elsif `IfNode` or `ElseNode`), with the caller's `Bot` half. An absent
/// subsequent never terminates.
pub(crate) fn subsequent_terminates_with(
    ast: &LoweredAst,
    subsequent: &[NodeId],
    bot: impl FnOnce() -> bool,
) -> bool {
    !subsequent.is_empty() && (subsequent_unconditionally_exits(ast, subsequent) || bot())
}

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Interner, Type, TypeId};

use crate::Typer;

/// `EXIT_CALL_NAMES` (`statement_evaluator.rb:9671`): raise / throw / exit /
/// abort / fail. Unlike `CERTAIN_EXIT_NAMES`, `exit!` is absent and there is
/// no project-definition veto.
fn exit_call_name(method: &str) -> bool {
    matches!(method, "raise" | "throw" | "exit" | "abort" | "fail")
}

/// `CERTAIN_EXIT_NAMES` (`statement_evaluator.rb:9743`): raise / fail / exit /
/// exit! / abort / throw. The caller applies the project-method-name veto.
fn certain_exit_name(method: &str) -> bool {
    matches!(
        method,
        "raise" | "fail" | "exit" | "exit!" | "abort" | "throw"
    )
}

/// `branch_unconditionally_exits?` for one lowered node.
///
/// The reference dispatches on Prism nodes. Lowering loses no shape this
/// predicate reads, with two deliberate encodings to know:
///
/// - argument-less `next`/`break` are `Node::Other`'s jump tag, while valued
///   ones are `StatementsKind::Jump` carriers;
/// - multi-statement parentheses and `else` clauses share the clause-less
///   `BeginRescue` carrier, distinguished by [`LoweredAst::is_paren_carrier`]
///   and [`LoweredAst::is_else_carrier`]. Only the parentheses carrier is in
///   this predicate's Prism case list; `ElseNode` is intentionally absent at
///   the pin.
pub(crate) fn branch_unconditionally_exits(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::Return { .. } => true,
        Node::Other {
            jump: Some(kind), ..
        } => {
            matches!(kind, JumpKind::Next | JumpKind::Break)
        }
        Node::Statements {
            kind: StatementsKind::Jump(kind),
            ..
        } => {
            matches!(kind, JumpKind::Next | JumpKind::Break)
        }
        Node::Call {
            receiver: None,
            method,
            ..
        } => exit_call_name(method),
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } => branch_unconditionally_exits_body(ast, body),
        Node::BeginRescue { body, clauses, .. }
            if clauses.is_empty() && ast.is_paren_carrier(node) =>
        {
            branch_unconditionally_exits_body(ast, body)
        }
        Node::If {
            then_body,
            else_body,
            ..
        } => {
            branch_unconditionally_exits_body(ast, then_body)
                && subsequent_unconditionally_exits(ast, else_body)
        }
        _ => false,
    }
}

/// [`branch_unconditionally_exits`] applied to a lowered statement-list body —
/// the virtual `Prism::StatementsNode` whose last statement the reference
/// recurses into. An absent or empty body is not an exit.
pub(crate) fn branch_unconditionally_exits_body(ast: &LoweredAst, body: &[NodeId]) -> bool {
    body.last()
        .is_some_and(|&tail| branch_unconditionally_exits(ast, tail))
}

/// The `node_else_branch` half of an `if`/`unless`. Lowering keeps the
/// subsequent node as the one element of `else_body`: an `elsif` is another
/// [`Node::If`], while a direct `else` is the marked `BeginRescue` carrier.
/// Keeping that node intact matters: the reference's predicate has no
/// `ElseNode` arm, so unwrapping it here would over-answer.
fn subsequent_unconditionally_exits(ast: &LoweredAst, subsequent: &[NodeId]) -> bool {
    match subsequent {
        [] => false,
        [node] => branch_unconditionally_exits(ast, *node),
        // The lowering currently always stores a subsequent as one node. An
        // unexpected flattened shape is outside the mapping; decline rather
        // than guess at a statement list the reference did not dispatch on.
        _ => false,
    }
}

/// `branch_terminates?` (`statement_evaluator.rb:9708`): syntactic exit OR
/// the caller-supplied evaluated branch type is `Bot`.
///
/// The reference callers hand this predicate the branch NODE, not the
/// branch's statement list. That distinction matters for `case`:
/// `join_case_branch_scopes` passes each `WhenNode` / `InNode` / raw
/// `ElseNode`, none of which `branch_unconditionally_exits?` recognises, so
/// only the evaluated `Bot` half can terminate a case arm there. A consumer
/// must not reach for [`branch_terminates_body`] on the arm's statements and
/// thereby invent a syntactic answer the reference never computes. The
/// lowered arena keeps a `case` else as a flat statement list rather than as
/// an else-carrier node; its syntactic half at this call site is therefore
/// always false.
pub(crate) fn branch_terminates(
    ast: &LoweredAst,
    branch_node: NodeId,
    branch_type: TypeId,
    interner: &Interner,
) -> bool {
    branch_unconditionally_exits(ast, branch_node)
        || matches!(interner.get(branch_type), Type::Bottom)
}

/// [`branch_terminates`] for a lowered statement-list body, with the type the
/// caller evaluated for that branch.
pub(crate) fn branch_terminates_body(
    ast: &LoweredAst,
    body: &[NodeId],
    branch_type: TypeId,
    interner: &Interner,
) -> bool {
    branch_unconditionally_exits_body(ast, body)
        || matches!(interner.get(branch_type), Type::Bottom)
}

/// `branch_certainly_exits?` (`statement_evaluator.rb:9720`), the strict
/// syntactic-only exit test. Unlike `branch_unconditionally_exits?`, this
/// predicate DOES unwrap `ElseNode` and DOES handle `case`/`case in` through
/// `case_certainly_exits?`; unlike `branch_terminates?`, it reads no type.
pub(crate) fn branch_certainly_exits(t: &Typer<'_>, ast: &LoweredAst, node: NodeId) -> bool {
    structural_exit(t, ast, node, ExitEvidence::Certain)
}

/// `collection_shape` does not evaluate rescue-arm value types. Its Bot witness
/// is limited to all-exiting structures with built-in exits at the leaves. Do
/// not infer Bot from a project helper's tail: `return 1 if c; raise` has a
/// returning path, which `dead`'s helper-tail proof does not account for.
/// `retry` is handled by collection replay, not by this proof.
pub(crate) fn collection_body_proves_bot(t: &Typer<'_>, ast: &LoweredAst, body: &[NodeId]) -> bool {
    structural_body_exit(t, ast, body, ExitEvidence::CollectionBot)
}

#[derive(Clone, Copy)]
enum ExitEvidence {
    Certain,
    CollectionBot,
}

/// The two proofs share the all-paths traversal, not the leaf rules. In
/// particular, a receiverless `raise { break }` qualifies for the syntactic
/// predicate even though the block break makes its VALUE non-Bot.
fn structural_exit(t: &Typer<'_>, ast: &LoweredAst, node: NodeId, evidence: ExitEvidence) -> bool {
    match ast.get(node) {
        Node::Return { .. } => true,
        Node::Other {
            jump: Some(kind), ..
        } => {
            matches!(kind, JumpKind::Next | JumpKind::Break)
        }
        Node::Statements {
            kind: StatementsKind::Jump(kind),
            ..
        } => {
            matches!(kind, JumpKind::Next | JumpKind::Break)
        }
        Node::Call {
            receiver: None,
            method,
            block_span,
            args_all_plain,
            ..
        } => match evidence {
            ExitEvidence::Certain => certain_exit_name(method) && !t.project_defines_anywhere(method),
            ExitEvidence::CollectionBot => {
                exit_call_name(method)
                    && block_span.is_none()
                    && *args_all_plain
                    && !t.project_defines_anywhere(method)
                    && t.kernel_call_terminates(ast, node)
            }
        },
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } => structural_body_exit(t, ast, body, evidence),
        Node::BeginRescue { body, main_body, clauses, .. } if clauses.is_empty() => match evidence {
            ExitEvidence::Certain => {
                (ast.is_else_carrier(node) || ast.is_paren_carrier(node))
                    && structural_body_exit(t, ast, body, evidence)
            }
            // For a real begin/ensure it is the main body's value that
            // contributes to the type, not the ensure's final statement.
            ExitEvidence::CollectionBot => structural_body_exit(t, ast, main_body, evidence),
        },
        Node::If {
            then_body,
            else_body,
            ..
        } => {
            structural_body_exit(t, ast, then_body, evidence)
                && matches!(else_body.as_slice(), [arm] if structural_exit(t, ast, *arm, evidence))
        }
        Node::Case { branches, else_body, .. } => {
            // Both proofs require an exiting else. For the Bot proof we
            // cannot treat a flattened empty else as a pattern miss: an
            // absent case/in else raises, but an explicit empty else is nil.
            structural_body_exit(t, ast, else_body, evidence)
                && branches.iter().all(|&branch| match ast.get(branch) {
                    Node::When { body, .. } => structural_body_exit(t, ast, body, evidence),
                    // InNode lowers to pattern followed by arm statements;
                    // the pattern is not the value of an empty arm.
                    Node::BeginRescue { body, clauses, .. } if clauses.is_empty() => {
                        structural_body_exit(t, ast, body.get(1..).unwrap_or(&[]), evidence)
                    }
                    _ => false,
                })
        }
        _ => false,
    }
}

/// [`branch_certainly_exits`] applied to a lowered statement-list body.
pub(crate) fn branch_certainly_exits_body(
    t: &Typer<'_>,
    ast: &LoweredAst,
    body: &[NodeId],
) -> bool {
    body.last()
        .is_some_and(|&tail| branch_certainly_exits(t, ast, tail))
}

fn structural_body_exit(
    t: &Typer<'_>,
    ast: &LoweredAst,
    body: &[NodeId],
    evidence: ExitEvidence,
) -> bool {
    body.last()
        .is_some_and(|&tail| structural_exit(t, ast, tail, evidence))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceIndex;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    fn fixture(src: &str) -> (CoreIndex, SourceIndex, LoweredAst) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        (index, source, ast)
    }

    fn first_if(ast: &LoweredAst) -> (Vec<NodeId>, Vec<NodeId>) {
        // Nested `if` nodes lower before their enclosing node. The test
        // snippets wrap the shape under test in an outer `if c`, so pick the
        // widest one rather than the first in arena order.
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::If {
                    then_body,
                    else_body,
                    span,
                    ..
                } => Some((span.1 - span.0, then_body.clone(), else_body.clone())),
                _ => None,
            })
            .max_by_key(|(width, _, _)| *width)
            .map(|(_, then_body, else_body)| (then_body, else_body))
            .expect("an if node")
    }

    fn unconditional_in_if(src: &str) -> bool {
        let (_index, _source, ast) = fixture(src);
        let (then_body, _) = first_if(&ast);
        branch_unconditionally_exits_body(&ast, &then_body)
    }

    fn certain_in_if(src: &str) -> bool {
        let (index, source, ast) = fixture(src);
        let typer = Typer::with_source(&index, &source);
        let (then_body, _) = first_if(&ast);
        branch_certainly_exits_body(&typer, &ast, &then_body)
    }

    #[test]
    fn jumps_and_exit_calls_match_the_name_tables() {
        for (tail, expected) in [
            ("return", true),
            ("return 1", true),
            ("next", true),
            ("next 1", true),
            ("break", true),
            ("break 1", true),
            ("raise", true),
            ("raise 'x'", true),
            ("throw :x", true),
            ("exit", true),
            ("abort", true),
            ("fail", true),
            ("exit!", false),
            ("Kernel.raise", false),
            ("redo", false),
            ("retry", false),
        ] {
            let src = format!("if c\n  {tail}\nend\n");
            assert_eq!(
                unconditional_in_if(&src),
                expected,
                "unconditional `{tail}`"
            );
            // `CERTAIN_EXIT_NAMES` adds `exit!` to the strict table. `retry`
            // is syntax-invalid outside a rescue, so leave it out of the
            // strict predicate's shared rows here; it is covered below.
            if tail != "retry" {
                let certain_expected = expected || tail == "exit!";
                assert_eq!(certain_in_if(&src), certain_expected, "certain `{tail}`");
            }
        }
    }

    #[test]
    fn redo_and_retry_are_not_certain_exits() {
        assert!(!certain_in_if("if c\n  redo\nend\n"));
        let src = "begin\n  1\nrescue\n  if c\n    retry\n  end\nend\n";
        assert!(!certain_in_if(src));
    }

    #[test]
    fn statement_lists_and_parentheses_recurse_to_the_tail() {
        assert!(unconditional_in_if("if c\n  x = 1\n  raise\nend\n"));
        assert!(unconditional_in_if("if c\n  (x = 1; raise)\nend\n"));
        assert!(certain_in_if("if c\n  x = 1\n  raise\nend\n"));
        assert!(certain_in_if("if c\n  (x = 1; raise)\nend\n"));
        assert!(!unconditional_in_if("if c\n  (x = 1; nil)\nend\n"));
    }

    #[test]
    fn direct_else_is_not_unwrapped_by_the_unconditional_predicate() {
        // The pin's `branch_unconditionally_exits?` has no `ElseNode` arm.
        // This surprising false is part of the parity contract; the strict
        // predicate below does unwrap `ElseNode`.
        let src = "if c\n  if d\n    raise\n  else\n    raise\n  end\nend\n";
        assert!(!unconditional_in_if(src));
        assert!(certain_in_if(src));
    }

    #[test]
    fn ternary_else_is_still_an_else_carrier() {
        // Prism represents the ternary false arm as an `ElseNode` too, so it
        // has the same surprising unconditional/strict split as `if/else`.
        assert!(!unconditional_in_if("if c\n  c ? raise : raise\nend\n"));
        assert!(certain_in_if("if c\n  c ? raise : raise\nend\n"));
    }

    #[test]
    fn case_arm_nodes_are_not_syntactic_exits() {
        let (_index, _source, ast) = fixture("case x\nwhen 1\n  raise\nelse\n  raise\nend\n");
        let (when_id, when_body) = ast
            .iter()
            .find_map(|(id, node)| match node {
                Node::When { body, .. } => Some((id, body.clone())),
                _ => None,
            })
            .expect("case when");
        let mut interner = Interner::new();
        let nonbot = interner.untyped();
        let bot = interner.bottom();

        // `join_case_branch_scopes` passes the `WhenNode` itself. It is not
        // in the syntactic predicate's case list, so only a caller-supplied
        // `Bot` type terminates it — even though the arm's statement list
        // answers true when fed to the body helper directly.
        assert!(!branch_unconditionally_exits(&ast, when_id));
        assert!(!branch_terminates(&ast, when_id, nonbot, &interner));
        assert!(branch_terminates(&ast, when_id, bot, &interner));
        assert!(branch_unconditionally_exits_body(&ast, &when_body));
    }

    #[test]
    fn missing_else_never_exits_syntactically() {
        let src = "if c\n  if d\n    raise\n  end\nend\n";
        assert!(!unconditional_in_if(src));
        assert!(!certain_in_if(src));
    }

    #[test]
    fn branch_terminates_is_syntax_or_caller_supplied_bot() {
        let (_index, _source, ast) = fixture("if c\n  nil\nend\n");
        let (then_body, _) = first_if(&ast);
        let mut interner = Interner::new();
        let nonbot = interner.untyped();
        let bot = interner.bottom();
        assert!(!branch_terminates_body(&ast, &then_body, nonbot, &interner));
        assert!(branch_terminates_body(&ast, &then_body, bot, &interner));
    }

    #[test]
    fn certain_exit_call_applies_the_project_method_veto() {
        assert!(certain_in_if("if c\n  exit!\nend\n"));
        assert!(!certain_in_if("def exit!; end\nif c\n  exit!\nend\n"));
        assert!(!certain_in_if(
            "class C\n  def exit!; end\nend\nif c\n  exit!\nend\n"
        ));
        // The veto is method-name-only, but `exit!` is absent from the looser
        // unconditional table regardless of whether the project defines it.
        assert!(!unconditional_in_if("if c\n  exit!\nend\n"));
    }

    #[derive(Clone, Copy)]
    enum ExitSubject {
        /// The caller hands the predicate the statement list (the if/unless
        /// and rescue-clause sites).
        Body,
        /// The caller hands this exact node (the `case` arm and
        /// logical-right-operand sites).
        Node(NodeId),
        /// The reference caller hands a raw `ElseNode`, which the syntactic
        /// predicate never recognises. The lowering keeps a `case` else as a
        /// flat list, so this is the faithful constant.
        Never,
    }

    struct ArmContext {
        kind: &'static str,
        span: rigor_parse::Span,
        body: Vec<NodeId>,
        subject: ExitSubject,
    }

    /// The positions the legacy walkers hand their exit predicates, plus the
    /// non-arm reference call sites that can be represented in the lowered
    /// arena: `if`/`unless` arms, `case` arms and else, rescue clauses, and
    /// the right operand of `and`/`or`. The span is the tail statement's
    /// where one exists, else the control node's.
    ///
    /// A rescue-modifier fallback is deliberately absent: the rescue modifier
    /// itself is recovered whole, so the arena has no node for the original
    /// fallback expression in general (only its recoverable descendants).
    /// S2b/S2c must choose that representation before the
    /// `eval_rescue_modifier` / `rescues_through?` call sites can join this
    /// table.
    fn arm_contexts(ast: &LoweredAst) -> Vec<ArmContext> {
        let mut out = Vec::new();
        for (_, node) in ast.iter() {
            let control_span = node.span();
            let mut push = |kind: &'static str, body: Vec<NodeId>, subject: ExitSubject| {
                let span = body
                    .last()
                    .map_or(control_span, |&tail| ast.get(tail).span());
                out.push(ArmContext {
                    kind,
                    span,
                    body,
                    subject,
                });
            };
            match node {
                Node::If {
                    then_body,
                    else_body,
                    is_unless,
                    ..
                } => {
                    // `then_body` is a virtual StatementsNode. `else_body`
                    // keeps the subsequent node (an elsif If or an else
                    // carrier), which is what the reference recurses into.
                    let then_kind: &'static str =
                        if *is_unless { "unless.body" } else { "if.then" };
                    let else_kind: &'static str =
                        if *is_unless { "unless.else" } else { "if.else" };
                    push(then_kind, then_body.clone(), ExitSubject::Body);
                    if let [subsequent] = else_body.as_slice() {
                        // `eval_if`/`eval_unless` pass the raw subsequent
                        // node (`node.subsequent` / `node.else_clause`) to
                        // `branch_terminates?`: an `IfNode` for `elsif`, or
                        // the raw `ElseNode` for a direct else.
                        push(else_kind, else_body.clone(), ExitSubject::Node(*subsequent));
                    }
                }
                Node::Case {
                    branches,
                    else_body,
                    ..
                } => {
                    for &branch in branches {
                        match ast.get(branch) {
                            // `join_case_branch_scopes` passes the arm node
                            // itself to `branch_terminates?`, not the arm's
                            // statements. `WhenNode`/`InNode` are absent from
                            // the syntactic predicate, so only the evaluated
                            // `Bot` half can terminate the arm. The certain
                            // predicate, by contrast, does read
                            // `arm.statements`, so `body` stays statement-shaped.
                            Node::When { body, .. } => {
                                push("case.when", body.clone(), ExitSubject::Node(branch))
                            }
                            Node::BeginRescue { body, clauses, .. } if clauses.is_empty() => push(
                                "case.in",
                                body.get(1..).unwrap_or(&[]).to_vec(),
                                ExitSubject::Node(branch),
                            ),
                            _ => {}
                        }
                    }
                    if !else_body.is_empty() {
                        // The reference passes the raw `ElseNode`; the
                        // lowering has only its flat statements. Since the
                        // syntactic predicate has no `ElseNode` arm, the
                        // node-level answer at that call site is always false.
                        push("case.else", else_body.clone(), ExitSubject::Never);
                    }
                }
                Node::BeginRescue { clauses, .. } => {
                    for clause in clauses {
                        push("rescue.clause", clause.body.clone(), ExitSubject::Body);
                    }
                }
                Node::Logical { right, .. } => {
                    // `and_or_with_edges` calls `branch_terminates?` on the
                    // right operand NODE (`statement_evaluator.rb:4401`).
                    push("logical.right", vec![*right], ExitSubject::Node(*right));
                }
                _ => {}
            }
        }
        out
    }

    fn ruby_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "rb") {
                out.push(path);
            }
        }
    }

    /// S2a's shadow worklist: run the new reference predicates, the remaining
    /// legacy predicates, and the switched production compositions over the
    /// fixture corpus and flow cluster rows, printing one TSV row per arm
    /// where any answer differs from the new syntactic reference answer. The
    /// print is the test's artifact:
    /// `cargo test -p rigor-infer exits_disagreement_table -- --nocapture`.
    #[test]
    fn exits_disagreement_table() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        ruby_files(&root.join("harness/corpus"), &mut files);
        ruby_files(&root.join("harness/clusters/flow"), &mut files);
        files.sort();
        assert!(
            files.len() >= 180,
            "fixture corpus missing: {}",
            files.len()
        );

        println!(
            "file\tline\tcol\tarm\tnew_uncond\tnew_term_nonbot\tnew_term_if_bot\tnew_certain\tcn_stmt\tcn_branch\tcn_certain\tdead_stmt\tdead_arm\ttail_bot\tcoll_arm"
        );
        let mut contexts = 0usize;
        let mut rows = 0usize;
        for path in files {
            let bytes = std::fs::read(&path).expect("read corpus row");
            let ast = lower(&parse(&bytes));
            let index = CoreIndex::new();
            let source = SourceIndex::build(&ast, &index);
            let scopes = crate::lexical_scopes(&ast);
            let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
            let mut interner = Interner::new();
            let nonbot = interner.untyped();
            let bot = interner.bottom();
            for arm in arm_contexts(&ast) {
                contexts += 1;
                let body = arm.body.as_slice();
                let tail = body.last().copied();
                let (new_uncond, new_term_nonbot, new_term_if_bot) = match arm.subject {
                    ExitSubject::Body => (
                        branch_unconditionally_exits_body(&ast, body),
                        branch_terminates_body(&ast, body, nonbot, &interner),
                        branch_terminates_body(&ast, body, bot, &interner),
                    ),
                    ExitSubject::Node(id) => (
                        branch_unconditionally_exits(&ast, id),
                        branch_terminates(&ast, id, nonbot, &interner),
                        branch_terminates(&ast, id, bot, &interner),
                    ),
                    ExitSubject::Never => (false, false, true),
                };
                let new_certain = branch_certainly_exits_body(&typer, &ast, body);
                // `branch_terminates` / `arm_exits` are exactly their tail
                // statement walk at this arity, so run the expensive legacy
                // type walk once and report both columns from it.
                let cn_branch = crate::class_narrowing::branch_terminates(&typer, &ast, body);
                let cn_stmt = cn_branch;
                let cn_certain = crate::class_narrowing::branch_certainly_exits(&typer, &ast, body);
                let dead_arm = typer.arm_exits(&ast, body, &mut Vec::new());
                let dead_stmt = dead_arm;
                let tail_bot = tail.is_some_and(|id| typer.stmt_bot(&ast, id, &mut Vec::new()));
                // Collection rescue joins use the clause statement list as
                // the subject and supply a restricted Bot witness.
                let coll_arm = body_terminates_with(&ast, body, || {
                    collection_body_proves_bot(&typer, &ast, body)
                });

                let differs = new_uncond != cn_stmt
                    || new_term_nonbot != cn_branch
                    || new_certain != cn_certain
                    || new_uncond != dead_stmt
                    || new_term_nonbot != dead_arm
                    || new_uncond != coll_arm;
                if differs {
                    rows += 1;
                    let (line, col) = ast.line_index().line_col(arm.span.0);
                    let bit = |v: bool| if v { "1" } else { "0" };
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        path.strip_prefix(&root).unwrap_or(&path).display(),
                        line,
                        col,
                        arm.kind,
                        bit(new_uncond),
                        bit(new_term_nonbot),
                        bit(new_term_if_bot),
                        bit(new_certain),
                        bit(cn_stmt),
                        bit(cn_branch),
                        bit(cn_certain),
                        bit(dead_stmt),
                        bit(dead_arm),
                        bit(tail_bot),
                        bit(coll_arm),
                    );
                }
            }
        }
        println!("summary\tcontexts={contexts}\tdisagreements={rows}");
        assert!(contexts > 0);
    }

    #[test]
    fn case_certainly_exits_requires_else_and_every_arm() {
        let src = "if c\n  case x\n  when 1\n    raise\n  else\n    raise\n  end\nend\n";
        assert!(certain_in_if(src));
        let src = "if c\n  case x\n  when 1\n    raise\n  end\nend\n";
        assert!(!certain_in_if(src));
        let src = "if c\n  case x\n  when 1\n    nil\n  else\n    raise\n  end\nend\n";
        assert!(!certain_in_if(src));
        // `case` is not in `branch_unconditionally_exits?` at all.
        let src = "if c\n  case x\n  when 1\n    raise\n  else\n    raise\n  end\nend\n";
        assert!(!unconditional_in_if(src));
    }
}
