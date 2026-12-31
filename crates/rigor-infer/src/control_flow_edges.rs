//! Port of `Rigor::Inference::ControlFlowEdges` at v0.5.1 (ADR-139 gate EG2,
//! `lib/rigor/inference/control_flow_edges.rb`, upstream `#3789`; ADR-138 G1
//! is the run-point column, `#3779`).
//!
//! Upstream classifies every Prism node class as straight-line, unevaluated,
//! or owning a set of control-flow edges. The port cannot observe Prism
//! classes after lowering, so the table is keyed on the port's 45 `Node`
//! variants instead: [`edges`] is an exhaustive `match` with no `_` arm, so
//! adding a `Node` variant without a row fails the build (strictly stronger
//! than upstream's spec-time totality).
//!
//! Collapsed variants take the fail-closed union of the Prism classes they
//! absorb, documented on each arm; the load-bearing rows for Phase 2.8's
//! `RaiseSources::BARRIER_CLASSES` stay exact: frame-only = `{Program,
//! Definition, ClassDef, ModuleDef}` and deferred-only = `{Lambda}`.
//!
//! `RUN_POINTS` (ADR-138 G1/R3) is deliberately NOT ported here: it has no
//! consumer until Phase 2.9's `GuardRebinding`/`RunPoint`, so porting it now
//! would be an invented classification (I10). Flip obligation: add the
//! run-point column alongside this table in Phase 2.9 / the pin PR; the
//! variant-keyed match lets that column be added without re-keying.
//!
//! # Provenance
//!
//! Extracted from `reference/rigor` at tag `v0.5.1`
//! (`39fb67d80b97d044312c47961a9985a312dd8eba`), path
//! `lib/rigor/inference/control_flow_edges.rb`; sha256 of the upstream file
//! bytes before the provenance header:
//! `b0680e147b8e5c4870f077ba57a3d3dbd01616f6ca93f4d713f6a7477c0237ca`.

use rigor_parse::{Compound, JumpKind, Node, OpWriteKind, StatementsKind};

/// The eight edge classes (ADR-139 § "Edges and their sources"), in the
/// reference's `KINDS` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EdgeKind {
    /// A clause entered after its body raised from any point: rescue, rescue
    /// modifier, ensure.
    Raise,
    /// The entry of a body that may run again: a loop, a repeating block, the
    /// body `retry` or `redo` re-enters.
    Back,
    /// The scope after a loop or a block call.
    Exit,
    /// The entry of the next `when` or `in` clause, after the previous one's
    /// condition failed.
    Arm,
    /// A forward merge of arms under `Scope#join`: a conditional, a
    /// short-circuit, a conditional or safe-navigation write, a parameter
    /// default.
    Join,
    /// A scope handed to a sink another edge reads (`break`, `next`,
    /// `return`).
    Jump,
    /// A body that runs later (ADR-138 WD3).
    Deferred,
    /// A body evaluated in a frame of its own, which no edge of the enclosing
    /// body enters.
    Frame,
}

/// `ControlFlowEdges::KINDS`.
pub(crate) const KINDS: [EdgeKind; 8] = [
    EdgeKind::Raise,
    EdgeKind::Back,
    EdgeKind::Exit,
    EdgeKind::Arm,
    EdgeKind::Join,
    EdgeKind::Jump,
    EdgeKind::Deferred,
    EdgeKind::Frame,
];

/// A straight-line node owns no edge (upstream `STRAIGHT_NODES`): its parts
/// run in order, or the owner names the edge.
pub(crate) const STRAIGHT: &[EdgeKind] = &[];

/// An unevaluated node (`defined?`'s operand; upstream `UNEVALUATED_NODES`
/// is `%i[DefinedNode]`): it owns no edge and its operand never runs.
pub(crate) const UNEVALUATED: &[EdgeKind] = &[];

/// The fail-closed union for the generic `Other { jump: None }` and
/// `Statements { kind: Recovered }` carriers. Absorbed Prism classes:
/// `RescueModifierNode` (`raise join`), `PostExecutionNode` (`deferred`),
/// `PreExecutionNode` (`frame`), `BreakNode`/`NextNode` (`jump`),
/// `RetryNode`/`RedoNode` (`back`), `FlipFlopNode`/`MatchPredicateNode`
/// (`join`), plus the straight-line tail (`SuperNode`, `ForwardingSuperNode`,
/// `YieldNode`, splats, block args, defined? payloads, …). Union in `KINDS`
/// order.
const COLLAPSED_UNION: &[EdgeKind] = &[
    EdgeKind::Raise,
    EdgeKind::Back,
    EdgeKind::Join,
    EdgeKind::Jump,
    EdgeKind::Deferred,
    EdgeKind::Frame,
];

/// The edges one lowered node owns. Exhaustive over all 45 `Node` variants
/// with no `_` arm: a new variant without a row is a compile error.
pub(crate) fn edges(node: &Node) -> &'static [EdgeKind] {
    match node {
        // ProgramNode → frame.
        Node::Program { .. } => &[EdgeKind::Frame],
        // StatementsNode / interpolation → straight; the generic recovery
        // carrier collapses `RescueModifierNode`, `PostExecutionNode`,
        // `PreExecutionNode`, … (the fail-closed union); the inert carrier
        // collapses `DefinedNode` (unevaluated), `PostExecutionNode`
        // (deferred), `PreExecutionNode` (frame) and the straight
        // `SuperNode`/`ForwardingSuperNode`/`YieldNode` argument carriers;
        // the jump carrier keys on the jump payload (Break/Next → jump,
        // Retry/Redo → back).
        Node::Statements { kind, .. } => match kind {
            StatementsKind::Sequence => STRAIGHT,
            StatementsKind::Recovered => COLLAPSED_UNION,
            StatementsKind::Inert => &[EdgeKind::Deferred, EdgeKind::Frame],
            StatementsKind::Jump(JumpKind::Next | JumpKind::Break) => &[EdgeKind::Jump],
            StatementsKind::Jump(JumpKind::Redo | JumpKind::Retry) => &[EdgeKind::Back],
        },
        // LocalVariableWriteNode → straight.
        Node::LocalVariableWrite { .. } => STRAIGHT,
        // LocalVariableAndWriteNode/OrWriteNode → join;
        // LocalVariableOperatorWriteNode → straight (split by `op`).
        Node::LocalVariableOpWrite { op, .. } => match op {
            OpWriteKind::And | OpWriteKind::Or => &[EdgeKind::Join],
            OpWriteKind::Operator(_) => STRAIGHT,
        },
        // MultiWriteNode (and its targets) → straight.
        Node::MultiWrite { .. } => STRAIGHT,
        // LocalVariableReadNode → straight.
        Node::LocalVariableRead { .. } => STRAIGHT,
        // IndexAndWriteNode/IndexOrWriteNode → join;
        // IndexOperatorWriteNode → straight (split by `compound`).
        Node::IndexWrite { compound, .. } => match compound {
            Compound::Or | Compound::And => &[EdgeKind::Join],
            Compound::Op(_) => STRAIGHT,
        },
        // CallAndWriteNode, CallOrWriteNode, CallOperatorWriteNode → join.
        Node::AttrWrite { .. } => &[EdgeKind::Join],
        // Literals and interpolation → straight.
        Node::StringLit { .. }
        | Node::InterpolatedString { .. }
        | Node::InterpolatedSymbol { .. }
        | Node::IntegerLit { .. }
        | Node::FloatLit { .. }
        | Node::RegexpLit { .. }
        | Node::RationalLit { .. }
        | Node::ImaginaryLit { .. }
        | Node::SymbolLit { .. }
        | Node::NilLit { .. }
        | Node::TrueLit { .. }
        | Node::FalseLit { .. } => STRAIGHT,
        // CallNode → join (safe navigation skips the arguments; the attached
        // block's `BlockNode` edges `back exit deferred` belong to the call's
        // timing, not to a separate lowered node in this port).
        Node::Call { .. } => &[EdgeKind::Join],
        // DefNode and SingletonClassNode → frame.
        Node::Definition { .. } => &[EdgeKind::Frame],
        // ClassNode → frame.
        Node::ClassDef { .. } => &[EdgeKind::Frame],
        // ModuleNode → frame.
        Node::ModuleDef { .. } => &[EdgeKind::Frame],
        // IfNode/UnlessNode → join.
        Node::If { .. } => &[EdgeKind::Join],
        // CaseNode/CaseMatchNode → arm join.
        Node::Case { .. } => &[EdgeKind::Arm, EdgeKind::Join],
        // WhenNode → straight (its owner names the arm edge).
        Node::When { .. } => STRAIGHT,
        // WhileNode/UntilNode/ForNode → back exit.
        Node::Loop { .. } => &[EdgeKind::Back, EdgeKind::Exit],
        // BeginNode (join) + RescueNode (raise) + EnsureNode (raise), plus
        // the reused `else`/`in`/parentheses carriers (ElseNode/InNode/
        // ParenthesesNode, straight). The payload cannot tell a plain real
        // `begin` from a reused carrier, so the row takes the fail-closed
        // union join ∪ raise.
        Node::BeginRescue { .. } => &[EdgeKind::Raise, EdgeKind::Join],
        // LambdaNode → deferred.
        Node::Lambda { .. } => &[EdgeKind::Deferred],
        // AndNode/OrNode → join.
        Node::Logical { .. } => &[EdgeKind::Join],
        // ArrayNode/HashNode/KeywordHashNode/RangeNode → straight.
        Node::ArrayLit { .. } | Node::HashLit { .. } | Node::Range { .. } => STRAIGHT,
        // InstanceVariableReadNode/ClassVariableReadNode/GlobalVariableReadNode
        // → straight.
        Node::VariableRead { .. } => STRAIGHT,
        // ClassVariableWriteNode/GlobalVariableWriteNode → straight.
        Node::VariableWrite { .. } => STRAIGHT,
        // InstanceVariableWriteNode → straight.
        Node::InstanceVariableWrite { .. } => STRAIGHT,
        // ConstantReadNode/ConstantPathNode → straight.
        Node::ConstantRead { .. } => STRAIGHT,
        // ConstantWriteNode/ConstantPathWriteNode → straight.
        Node::ConstantWrite { .. } => STRAIGHT,
        // SelfNode → straight.
        Node::SelfExpr { .. } => STRAIGHT,
        // ReturnNode → jump.
        Node::Return { .. } => &[EdgeKind::Jump],
        // DefinedNode → unevaluated.
        Node::RefineOnly { .. } => UNEVALUATED,
        // UnmodeledWrite collapses straight members (the operator/and/or
        // writes of ivar/cvar/global/constant/constant-path, InNode,
        // MatchRequiredNode, MatchWriteNode, LocalVariableTargetNode) with
        // MatchPredicateNode (`expr in pat` → join); fail-closed union is
        // join.
        Node::UnmodeledWrite { .. } => &[EdgeKind::Join],
        // Keyed on the jump payload: BreakNode/NextNode → jump,
        // RetryNode/RedoNode → back, and `None` takes the documented
        // fail-closed union over every collapsed class (RescueModifierNode,
        // valued jumps, super/yield, splats, defined? payloads, FlipFlop/
        // MatchPredicate shapes, END/BEGIN, …).
        Node::Other { jump, .. } => match jump {
            Some(JumpKind::Next | JumpKind::Break) => &[EdgeKind::Jump],
            Some(JumpKind::Redo | JumpKind::Retry) => &[EdgeKind::Back],
            None => COLLAPSED_UNION,
        },
        // AliasMethodNode → straight.
        Node::Alias { .. } => STRAIGHT,
    }
}

#[cfg(test)]
#[path = "control_flow_edges_tests.rs"]
mod tests;
