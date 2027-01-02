//! The ADR-0047 threaded-scope evaluator core.
//!
//! S4 ports the reference `StatementEvaluator`'s straight-line statement
//! threading and branch joins; S5 adds edge-sensitive narrowing; S7 adds the
//! loop machine in shadow. The production scope readers already consume the
//! pre-S7 statement table, so [`evaluate_program_without_loop_shadow`] keeps
//! loops on their old declined/default path until S8 switches consumers. The
//! fully shadowed [`evaluate_program`] is what the shadow-diff harness
//! compares with the legacy envs and the pinned oracle.
//!
//! S13 adds ordered operand threading for multi-assignment, compound writes
//! and expression consumers. Def/class/module bodies are evaluated under a
//! fresh local scope because Ruby gives them independent locals. S12 enters
//! literal blocks/lambdas under the reference's capture rules and writes
//! captured locals back through the shared [`body_fixpoint`] (cap 3). A node
//! outside the ported core is still typed best-effort for the shadow report
//! through the existing expression typer, but its output scope carries the
//! ADR-0038 decline bit.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::{
    BlockParamKind, Compound, JumpKind, LoopKind, LoweredAst, MultiTarget, Node, NodeId, Span,
    StatementsKind,
};
use rigor_parse::object_effects_tables::{
    ARRAY_NON_ESCAPING, CONSTRUCTION_BLOCK_READERS, CONSTRUCTION_ITERATORS, CONSTRUCTION_READERS,
    ENUMERABLE_NON_ESCAPING, HASH_NON_ESCAPING, INTEGER_NON_ESCAPING, IO_ITERATION,
    IO_SINGLETON_ITERATION, LAZY_NON_ESCAPING, OBJECT_NON_ESCAPING, RANGE_NON_ESCAPING,
};
use rigor_types::{Certainty, Interner, Scalar, Type, TypeId, subtype};

use crate::{
    Typer, body_fixpoint, exception_flow, exits,
    flow_writes::{IndexedFlow, MUTATOR_METHODS},
    narrowing::{
        Narrowing, PredicateEdges, has_opaque_write, type_of_in_scope,
        type_of_in_scope_with_operand_types, written_variables,
    },
    scope::{ChainReceiverKind, ConstructionFact, IndexedKey, Scope, combinator_union},
    version_guard,
};

/// Compile-time owner of the F1 S8 switch (#1146): production loop consumers
/// read the evaluator's converged loop scopes instead of the legacy loop-cap
/// / loop_edges / jump-loop overlay machinery. Default-on like the S6
/// reader switch; the const-false path keeps the pre-S8 wiring only for
/// bisection and review comparison.
pub const LOOP_CONSUMERS_SWITCH_DEFAULT: bool = true;

/// Compile-time owner of the F1 S10 switch (#1148): production exception
/// consumers read the evaluator's begin/rescue/ensure scopes instead of the
/// legacy replay and retry-decline evidence. Default-on like the earlier
/// consumer switches; the const-false path remains only for bisection and
/// review comparison while the legacy walkers are being retired.
pub const EXCEPTION_CONSUMERS_SWITCH_DEFAULT: bool = true;

/// Compile-time owner of the F1 S11a switch (#1149): production readers take
/// an `h[k] ||= v` record from the evaluator's `Scope#indexed_narrowings`
/// table instead of the legacy flat-env key, per stable root.
///
/// **Default-OFF at landing.** The evaluator's record lifecycle is sound for
/// the shapes this slice ported and probed (straight-line and `if`/rescue-arm
/// mints, loop-body declines, `invalidate_after_call`'s element half), and
/// under the flag the cluster rows moved (#406 #507 #511 #595 #596 all-match,
/// 1032-1/1032-2 matching). But the splice makes the evaluator's table the
/// AUTHORITY for a root's records, and three disciplines the legacy
/// flat-env replay owns positionally are not ported into the evaluator yet,
/// so flag-on also flipped ten oracle-verified `rigor-cli` check rows:
///
/// - the unmodeled-carrier poison (`unstable_receiver_roots_in`,
///   `captured_writes`) REBINDS its root, and a rebind drops records — but
///   the reference keeps the OUTER record across a block-body attribute
///   write (`[1].each { h.default ||= 0 }`; rigor-rs#366's post-block read)
///   and across a typed-operand/case-guard write. The poison was
///   calibrated for BINDINGS, where only the block's own scope read them;
///   as the record authority it over-drops.
/// - the closure WRITE-BACK rebind is S12 machinery: a block-body INDEX
///   write (`[1].each { h[:a] ||= "t" }`) drops the outer record in the
///   reference (rigor-rs#388's write-back rows) while the evaluator, which
///   does not enter the block, keeps it.
/// - the retry-edge rebind (#393) and a break-argument's joined mutation
///   drop records the evaluator's walk still carries.
///
/// Per the cluster contract (`docs/agents/review.md` — a `Kind: switch`
/// slice with a landing-blocking item lands with its switch off, as a
/// neutral change), the flag lands false: the table, the producer and the
/// `check_env_at` splice are in place and unit-pinned behind it, the
/// blocking rows are recorded on epic #1074, and the flag flips on in the
/// slice that ports the three disciplines above.
pub const INDEXED_NARROWING_SWITCH_DEFAULT: bool = false;

/// F1 S11b (#1150): the match frame / ErrorInfo / LastLine side tables'
/// producer (the regexp-global writers of `narrowing.rb`'s match edges and
/// `when` clauses, `LastLine.predicate_scopes`, `eval_match_write`) and the
/// frame-local specials' forget machinery (`MatchRebinding` /
/// `LastLine` / the stamped `Frame`), plus the check-env splice that serves
/// the evaluator's bindings at reached sites. Default ON per the slice
/// contract; `false` restores master's legacy behaviour byte-for-byte.
pub const MATCH_FRAME_SWITCH_DEFAULT: bool = true;

/// F1 S11c (#1151): content join and mutation state on Scope. The evaluator
/// is the producer (`with_mutated_local`, construction facts, mutator
/// argument types fed to `join_mutation_content`) and `check_env_at` splices
/// the mutated bindings. Default ON per the slice contract; `false` restores
/// master's legacy behaviour byte-for-byte.
pub const MUTATION_CONTENT_SWITCH_DEFAULT: bool = true;

/// F1 S11d (#1152): element-read provenance on Scope. The evaluator is the
/// producer (`ElementReadWidening.widen_element_read` → `with_mutated_local`)
/// and `check_env_at` splices the rebuilt root. Default ON per the slice
/// contract; `false` restores master's legacy replay of
/// `apply_element_read`. Do not flip `INDEXED_NARROWING_SWITCH_DEFAULT`.
pub const ELEMENT_READ_SWITCH_DEFAULT: bool = true;

/// F1 S11e (#1153): alias-mutation floor on Scope. The evaluator is the
/// producer (`AliasMutationFloor.floor_after_call` over copy links →
/// `with_mutated_local`) and `check_env_at` splices the floored aliases.
/// Default ON per the slice contract; `false` restores master's legacy
/// `floor_alias_linked` replay. Do not flip `INDEXED_NARROWING_SWITCH_DEFAULT`.
pub const ALIAS_FLOOR_SWITCH_DEFAULT: bool = true;

/// F1 S13 (#1155): multi-assignment, compound writes and operand typing use
/// the Scope evaluator's ordered bindings. Default ON per the slice contract.
pub const SCOPE_BINDERS_SWITCH_DEFAULT: bool = true;

/// F1 S12 (#1154): blocks, closures and def bodies on Scope. The evaluator
/// enters a literal block under the reference's barrier/capture rules,
/// writes captured locals back through [`body_fixpoint`] for a `:non_escaping`
/// call, and production consumers read those scopes inside method bodies and
/// closure interiors. Default ON per the slice contract.
///
/// This slice owns the closure WRITE-BACK rebind that blocks flipping
/// [`INDEXED_NARROWING_SWITCH_DEFAULT`]: a block-body INDEX write rebinds the
/// captured root (`with_mutated_local`) and drops its outer record. Do not
/// flip that switch here.
pub const BLOCK_CLOSURES_SWITCH_DEFAULT: bool = true;

const BEGIN_WALK_BUDGET: usize = 64;

/// `NodeId → Scope` at entry, the port of the reference ScopeIndexer's
/// `on_enter` record. Propagation fills expression-interior nodes from their
/// nearest recorded ancestor; unlike the reference's identity-keyed hash, the
/// lowered arena already keys nodes by stable id.
#[derive(Clone, Debug, Default)]
pub struct ScopeTable {
    entries: HashMap<NodeId, Scope>,
    /// #3884: the deferred body entry for a Call-with-block creation node,
    /// keyed by the call node with the block's span. `method_body_env` serves
    /// it only for sites inside the block; the call's own receiver, arguments
    /// and method token keep the creation scope.
    deferred_blocks: HashMap<NodeId, (Span, Scope)>,
}

impl ScopeTable {
    /// `StatementEvaluator`'s `on_enter` record. Last visit wins, matching
    /// ScopeIndexer's retry-pass contract; S4 itself has no re-evaluation yet.
    pub fn record(&mut self, node: NodeId, scope: &Scope) {
        self.entries.insert(node, scope.clone());
    }

    /// ScopeIndexer propagation fills only nodes the evaluator did not visit.
    fn propagate(&mut self, node: NodeId, scope: &Scope) {
        self.entries.entry(node).or_insert_with(|| scope.clone());
    }

    fn clear_descendants(&mut self, ast: &LoweredAst, root: NodeId) {
        let mut pending = propagation_children_of(ast.get(root));
        while let Some(node) = pending.pop() {
            self.entries.remove(&node);
            pending.extend(propagation_children_of(ast.get(node)));
        }
    }

    pub fn get(&self, node: NodeId) -> Option<&Scope> {
        self.entries.get(&node)
    }

    pub(crate) fn record_deferred_block(&mut self, node: NodeId, block_span: Span, scope: &Scope) {
        self.deferred_blocks
            .insert(node, (block_span, scope.clone()));
    }

    pub(crate) fn deferred_block(&self, node: NodeId) -> Option<(Span, &Scope)> {
        self.deferred_blocks
            .get(&node)
            .map(|(span, scope)| (*span, scope))
    }

    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &Scope)> {
        self.entries.iter().map(|(&node, scope)| (node, scope))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A reference mechanism S4 knowingly does not port yet. The evaluator must
/// not silently skip these: the shadow report aggregates them, and later slices
/// remove kinds as the corresponding machinery lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeferredKind {
    /// `evaluate`'s pre-dispatch `forget_last_line` step.
    ForgetLastLineFirst,
    /// The post-dispatch `forget_rebound_specials` regexp-global invalidation.
    ForgetReboundSpecials,
    /// `reset_ivars_past_unknown_code` around unknown code (`call`, `yield`, `super`).
    ResetIvarsPastUnknownCode,
    /// `forget_implicit_call_guards` for a compound write / `for` implicit call.
    ForgetImplicitCallGuards,
    /// `KeyPresenceGuard.invalidate_after_write` after an aliasing write.
    ForgetAliasedKeyGuards,
    /// `eval_call`'s scope effects and block entry. The value type is still the
    /// existing expression typer's best effort; the scope is declined.
    EvalCall,
    /// `Narrowing.predicate_scopes` / `case_when_scopes` (S5).
    NarrowingEdges,
    /// The special edge construction for an `&&`/`||` whose right operand has effects.
    AndOrRightEffects,
    /// `UntypedRejoin.apply` after a branch/case join.
    UntypedRejoin,
    /// Slice-C content writeback (`loop_content_writeback` / the block
    /// counterpart), owned by F1 S11c rather than the S7 rebind fixpoint.
    ContentJoin,
    /// `thread_operand` / `OperandWalk` for writes and jumps inside operands (S13).
    OperandThreading,
    /// `case`/`in` pattern binding and pattern narrowing.
    PatternBindings,
    /// Lambda bodies and closure block entry, plus the def/class/module body
    /// machinery S12 still owns (parameters, self, capture and writeback).
    ScopeBarriers,
    /// Constant, ivar, cvar and global write semantics beyond a plain passthrough.
    NonLocalWrites,
    /// Local-write provenance marks (`rhs_origin`, construction facts,
    /// inferred-param and optimistic-copy bookkeeping).
    WriteProvenance,
    /// `OptimisticOrigin` vetoes in `branch_certainty` / `right_operand_dead?`.
    /// S4 does not propagate optimistic marks, so it cannot decide the veto;
    /// recording the step keeps the missing judgment explicit (S11).
    OptimisticOriginVeto,
    /// Loops, real `begin`/`rescue`, multi-write and compound-write control edges.
    ControlFlowEdges,
    /// Next/break/return sink collection and join consumers.
    JumpSinks,
}

impl DeferredKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ForgetLastLineFirst => "forget_last_line_first",
            Self::ForgetReboundSpecials => "forget_rebound_specials",
            Self::ResetIvarsPastUnknownCode => "reset_ivars_past_unknown_code",
            Self::ForgetImplicitCallGuards => "forget_implicit_call_guards",
            Self::ForgetAliasedKeyGuards => "forget_aliased_key_guards",
            Self::EvalCall => "eval_call",
            Self::NarrowingEdges => "narrowing_edges",
            Self::AndOrRightEffects => "and_or_right_effects",
            Self::UntypedRejoin => "untyped_rejoin",
            Self::ContentJoin => "content_join",
            Self::OperandThreading => "operand_threading",
            Self::PatternBindings => "pattern_bindings",
            Self::ScopeBarriers => "scope_barriers",
            Self::NonLocalWrites => "non_local_writes",
            Self::WriteProvenance => "write_provenance",
            Self::OptimisticOriginVeto => "optimistic_origin_veto",
            Self::ControlFlowEdges => "control_flow_edges",
            Self::JumpSinks => "jump_sinks",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeferredStep {
    pub node: NodeId,
    pub kind: DeferredKind,
}

/// One shadow evaluation of a lowered file or body.
pub struct Evaluation {
    pub ty: TypeId,
    pub exit: Scope,
    pub table: ScopeTable,
    pub deferred: Vec<DeferredStep>,
    /// Whether each real rescue clause contributes a live exit scope to its
    /// begin's join (`live_rescue_results`). Keyed by the lowered clause span.
    pub rescue_live: HashMap<rigor_parse::Span, bool>,
    /// Roots of arms the evaluator folded dead.
    pub dead: HashSet<NodeId>,
    /// `(branch span, name)` of every local `ExitedArmLocals.bind` bound in an
    /// `if` / `unless` / `case` merge, for the def-body nil splice.
    pub exited_locals: Vec<(rigor_parse::Span, String)>,
}

/// Evaluate `ast`'s root in shadow from an empty S3 scope. `typer` is the
/// existing expression typer used where the reference's default arm reads
/// `scope.type_of`; it is not a consumer of the new table. This is the
/// SHADOW HARNESS entry point: every shadow machine (loops, exceptions) is
/// on. Production consumers must not call it — since S8 they share the loop
/// machine through [`evaluate_program_without_exception_shadow`], and S9's
/// exception flow is theirs only when S10 switches them.
pub fn evaluate_program(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Evaluation {
    evaluate_program_with_shadow(ast, typer, interner, true, true, true)
}

/// The production scope-reader evaluation under the S8 loop-consumer
/// switch: the loop machine is on (S8 switched those consumers) but the
/// exception machine stays dark — S9 is `Kind: neutral`, so a `begin` /
/// rescue modifier still takes the pre-S9 declined/default arm here exactly
/// as it does on master. S10 owns flipping `exception_shadow` for these
/// readers.
pub(crate) fn evaluate_program_without_exception_shadow(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Evaluation {
    evaluate_program_with_shadow(ast, typer, interner, true, false, true)
}

/// The production evaluation honoring both consumer switches. S8 owns the
/// loop half; S10 owns the exception half. This helper keeps the two flags
/// composed in one place rather than letting each call site pick a matrix
/// entry.
pub(crate) fn evaluate_program_for_consumers(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Evaluation {
    evaluate_program_with_shadow(
        ast,
        typer,
        interner,
        LOOP_CONSUMERS_SWITCH_DEFAULT,
        EXCEPTION_CONSUMERS_SWITCH_DEFAULT,
        true,
    )
}

/// The production scope-reader evaluation. S6's readers consume the
/// statement/branch scope table, but S7's loop machine is still dark there:
/// enabling it for production is S8's consumer switch. Keeping the old
/// declined/default arm for loops is what makes this slice neutral outside
/// the shadow-diff harness even though the evaluator now has a production
/// reader for earlier slices.
pub(crate) fn evaluate_program_without_loop_shadow(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Evaluation {
    evaluate_program_with_shadow(ast, typer, interner, false, false, true)
}

/// The deliberately loop-dark nil-receiver evaluation, with the exception
/// machine still governed by S10's consumer switch. S8 documented why the
/// nil reader cannot yet take loop scopes; that limitation is independent
/// of begin/rescue/ensure positions.
pub(crate) fn evaluate_program_without_loop_shadow_for_consumers(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Evaluation {
    evaluate_program_with_shadow(ast, typer, interner, false, EXCEPTION_CONSUMERS_SWITCH_DEFAULT, true)
}

fn evaluate_program_with_shadow(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    loop_shadow: bool,
    exception_shadow: bool,
    widen_clauses: bool,
) -> Evaluation {
    let mut seed = Scope::new(interner);
    // `ScopeIndexer`'s seeded scope (`scope_indexer.rb:223`): "the file's
    // top level runs in a frame of its own, whose match globals its blocks
    // and closures share" — so the frameless-implicit fallback (`frame
    // nil? ⇒ every implicit call forgets`) does not apply at top level;
    // only a frame that hands its slot to untraced code does.
    if MATCH_FRAME_SWITCH_DEFAULT {
        if let Node::Program { body, .. } = ast.get(ast.root()) {
            seed = seed.with_match_frame(crate::match_rebinding::MatchFrame::new(body.clone()));
        }
    }
    let global_seeds = collect_global_seeds(ast, typer, interner);
    let class_ivar_seeds = collect_class_ivar_seeds(ast, typer, interner);
    let mut evaluator = Evaluator {
        ast,
        typer,
        interner,
        table: ScopeTable::default(),
        indexed: crate::flow_writes::collect_indexed_flow(ast),
        flow_writes: crate::flow_writes::collect_flow_writes(ast),
        callee_floors: crate::flow_writes::direct_argument_floor_writes(ast, typer.source()),
        deferred: Vec::new(),
        dead: HashSet::new(),
        declined_interiors: HashSet::new(),
        collection_declined_interiors: HashSet::new(),
        unmodeled_writes: collect_unmodeled_writes(ast),
        unmodeled_effects: HashMap::new(),
        record_scopes: true,
        loop_shadow,
        exception_shadow,
        widen_clauses,
        rescue_live: HashMap::new(),
        raise_frames: Vec::new(),
        next_scope_sink: None,
        break_scope_sink: None,
        break_value_sink: None,
        iterated_depth: 0,
        unevaluated_operand: 0,
        operand_value_depth: 0,
        skip_chain_kill_for: None,
        chain_receiver_operand: None,
        in_singleton_class: false,
        store_sites: None,
        global_seeds,
        class_ivar_seeds,
        active_ivar_seeds: Vec::new(),
        exited_locals: Vec::new(),
    };
    let (ty, exit) = evaluator.evaluate(ast.root(), &seed);
    evaluator.propagate(ast.root(), &seed);
    Evaluation {
        ty,
        exit,
        table: evaluator.table,
        deferred: evaluator.deferred,
        rescue_live: evaluator.rescue_live,
        dead: evaluator.dead,
        exited_locals: evaluator.exited_locals,
    }
}

/// The jump nodes that target one loop body (`JumpTargets`). The sets are
/// node-id membership filters for the sinks, matching the reference's
/// identity-keyed maps. `redoes` is only a presence bit: a redo re-enters the
/// body without re-testing the predicate.
#[derive(Clone, Default)]
struct LoopJumps {
    nexts: Option<HashSet<NodeId>>,
    breaks: Option<HashSet<NodeId>>,
    redoes: bool,
}

/// The most recent fixpoint pass's break arms (`break_pass` in the reference).
/// When the converged binding equals the recorded entry, the arms are reused;
/// otherwise one unrecorded pass from the converged binding supplies them.
#[derive(Default)]
struct BreakPass {
    entry: Option<HashMap<String, TypeId>>,
    arms: Vec<Scope>,
    values: Vec<TypeId>,
}

/// One rescue-chain result (`[arm, current]` in the reference), reduced to
/// the values the join and retry edge consume.
struct RescueArm {
    ty: TypeId,
    scope: Scope,
    body: Vec<NodeId>,
    span: Span,
}

#[derive(Clone, Copy)]
enum RetryKind {
    Local,
    Ivar,
}

impl RetryKind {
    fn entries(self, scope: &Scope) -> Vec<(String, TypeId)> {
        match self {
            Self::Local => scope.local_entries(),
            Self::Ivar => scope.ivar_entries(),
        }
    }

    fn binding(self, scope: &Scope, name: &str) -> Option<TypeId> {
        match self {
            Self::Local => scope.local(name),
            Self::Ivar => scope.ivar(name),
        }
    }

    fn rebind(self, scope: &Scope, name: &str, ty: TypeId) -> Scope {
        match self {
            Self::Local => {
                let collection_class = scope.collection_class(name);
                let rebound = scope.with_local(name, ty);
                collection_class
                    .map(|class| rebound.with_collection_class(name, class))
                    .unwrap_or(rebound)
            }
            Self::Ivar => scope.with_ivar(name, ty),
        }
    }
}

/// The flat-body slice belonging to a real begin's `else` clause. Lowering
/// appends main-body statements, each rescue clause's exceptions and body,
/// the else statements, and finally the ensure statements.
fn begin_else_body<'a>(
    body: &'a [NodeId],
    main_body: &[NodeId],
    ensure_body: &[NodeId],
    clauses: &[rigor_parse::RescueClause],
) -> &'a [NodeId] {
    let clause_len: usize = clauses
        .iter()
        .map(|clause| clause.exceptions.len() + clause.body.len())
        .sum();
    let start = main_body.len() + clause_len;
    let end = body.len().saturating_sub(ensure_body.len());
    if start >= end || end > body.len() {
        &[]
    } else {
        &body[start..end]
    }
}

fn union_members(interner: &Interner, ty: TypeId) -> Vec<TypeId> {
    match interner.get(ty) {
        Type::Union(members) => members.clone(),
        _ => vec![ty],
    }
}

/// `ProgramGlobals.build_program_global_index` (scope_indexer/program_globals.rb):
/// the union of every global write in the file, typed under an empty scope
/// (the reference pre-pass has no local bindings). Frame-local and unseeded
/// globals (`$_`, `$~`, `$!`, `$@`, `$?`) stay out.
fn collect_global_seeds(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Vec<(String, TypeId)> {
    let empty = Scope::new(interner);
    let mut seeds: Vec<(String, TypeId)> = Vec::new();
    for (_, node) in ast.iter() {
        let Node::VariableWrite { name, value, .. } = node else {
            continue;
        };
        if !name.starts_with('$')
            || matches!(name.as_str(), "$_" | "$~" | "$!" | "$@" | "$?")
        {
            continue;
        }
        let ty = type_of_in_scope(ast, typer, *value, &empty, interner);
        if let Some((_, existing)) = seeds.iter_mut().find(|(n, _)| n == name) {
            *existing = rigor_types::Algebra::join(interner, *existing, ty);
        } else {
            seeds.push((name.clone(), ty));
        }
    }
    seeds
}

/// `ClassIvarIndex.build_class_ivar_index` (scope_indexer/class_ivar_index.rb):
/// the union of `@x = …` writes in each class's instance `def` bodies, typed
/// under an empty scope. Only plain instance `def`s contribute (a singleton
/// def writes the class object, not an instance); class-body writes belong to
/// the class object and are skipped.
fn collect_class_ivar_seeds(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> HashMap<String, Vec<(String, TypeId)>> {
    let mut defs: Vec<(Span, String)> = Vec::new();
    for (_, node) in ast.iter() {
        if let Node::Definition {
            span,
            name: Some(_),
            is_singleton_class: false,
            singleton_name: None,
            receiver_def_name: None,
            ..
        } = node
        {
            let prefix = typer.enclosing_prefix_in(ast, *span).join("::");
            if !prefix.is_empty() {
                defs.push((*span, prefix));
            }
        }
    }
    let empty = Scope::new(interner);
    let mut seeds: HashMap<String, HashMap<String, TypeId>> = HashMap::new();
    for (_, node) in ast.iter() {
        let Node::InstanceVariableWrite { name, value, span, .. } = node else {
            continue;
        };
        let Some((_, prefix)) = defs
            .iter()
            .filter(|(def_span, _)| def_span.0 <= span.0 && span.1 <= def_span.1)
            .min_by_key(|(def_span, _)| def_span.1 - def_span.0)
        else {
            continue;
        };
        let ty = type_of_in_scope(ast, typer, *value, &empty, interner);
        let per_class = seeds.entry(prefix.clone()).or_default();
        if let Some(existing) = per_class.get_mut(name) {
            *existing = rigor_types::Algebra::join(interner, *existing, ty);
        } else {
            per_class.insert(name.clone(), ty);
        }
    }
    seeds
        .into_iter()
        .map(|(prefix, entries)| (prefix, entries.into_iter().collect()))
        .collect()
}

struct Evaluator<'a, 'i> {
    ast: &'a LoweredAst,
    typer: &'a Typer<'i>,
    interner: &'a mut Interner,
    table: ScopeTable,
    /// The file's static indexed/copy-link census. Exception re-evaluation
    /// mutates through aliases as well as through the receiver spelling, and
    /// the table's memo makes the reach query proportional to the mutation
    /// sites rather than to every re-entered begin pass.
    indexed: IndexedFlow,
    flow_writes: Vec<(Span, String)>,
    /// `flow_writes::argument_floor_writes` — the old ADR-127 callee floor
    /// (including #3660's returned-parameter arm), applied per call so a
    /// project callee's hand-off floors the local inside `def` bodies too.
    callee_floors: Vec<(Span, String)>,
    deferred: Vec<DeferredStep>,
    /// Roots of arms a decidable predicate proved dead. Propagation must not
    /// synthesize scopes for them: in the reference they are never evaluated
    /// or recorded (`live_branch_for_if`, :2379).
    dead: HashSet<NodeId>,
    /// Nodes whose evaluation declines or whose operand writes S13 owns. Their
    /// post-scope is already poisoned; propagation must poison their interior
    /// too, because a read after an unevaluated operand write must not inherit
    /// the pre-write entry scope as though it were exact.
    declined_interiors: HashSet<NodeId>,
    collection_declined_interiors: HashSet<NodeId>,
    /// Floating pattern/unmodeled write markers by span. They are not
    /// structural children, so scanning the arena once up front keeps every
    /// span-containment query out of the evaluator's per-write hot path.
    unmodeled_writes: Vec<(Span, Vec<String>)>,
    /// Per-local poison an unmodeled node owns, computed once when the node is
    /// evaluated. Propagation must apply the same poison inside the node: the
    /// reference evaluates those children in order, but S6 does not, so an
    /// interior read must not inherit an apparently fresh pre-write local.
    unmodeled_effects: HashMap<NodeId, HashSet<String>>,
    /// Whether `evaluate` records entry scopes. The reference's unrecorded
    /// passes (a jump argument, a capped loop's extra converged pass) still
    /// evaluate side effects but must not overwrite the display/index scopes
    /// of the recorded pass.
    record_scopes: bool,
    /// S7's loop/compound-write handlers are shadow-only until S8 switches
    /// their consumers. With this off they take the pre-S7 default/decline
    /// arm, preserving the production scope readers' current contract.
    loop_shadow: bool,
    /// S9's exception handlers are harness-shadow-only until S10 chooses
    /// their consumers. `evaluate_program` (the shadow harness and the tests)
    /// enables them; the production scope readers go through
    /// `evaluate_program_without_exception_shadow`, which keeps the S8 loop
    /// machine but leaves this flag off.
    exception_shadow: bool,
    /// Upstream `@widen_clauses` (issue #1231 / risk 12): the check path
    /// records the floored clause entry; every other reader records the
    /// plain `at_raise_edge_facts` entry.
    widen_clauses: bool,
    /// Live-exit answers for real rescue clauses, recorded when the
    /// evaluator's `live_rescues` filter runs. Dead-position construction
    /// reads these instead of replaying a second approximation.
    rescue_live: HashMap<Span, bool>,
    /// The active `with_raise_frame` stack (`RETRY_FRAMES`), innermost last.
    raise_frames: Vec<exception_flow::RaiseFrame>,
    /// `@next_scope_sink`: scopes at `next`s collected by the loop-body pass
    /// currently evaluating. `None` is the reference's "not collecting".
    next_scope_sink: Option<Vec<(NodeId, Scope)>>,
    /// `BREAK_SINK`: scopes at `break`s collected for a loop continuation.
    break_scope_sink: Option<Vec<(NodeId, Scope)>>,
    /// `BREAK_VALUE_SINK`: values those `break`s carry out of the loop.
    break_value_sink: Option<Vec<(NodeId, TypeId)>>,
    /// Depth of ITERATED body passes (`loop_iteration`'s statement walk):
    /// a `while`/`until`/`for` body or a `Kernel#loop` block. An element
    /// mutator running here may execute zero or many times, so the indexed
    /// record its slot narrowed never serves a later read — the oracle is
    /// silent both inside the body and after the loop
    /// (`h = {a: 1}; h[:a] ||= "s"; while c; h[:a] << 2; h[:a].nope; end`),
    /// while the same store straight-line or in an `if` arm serves the
    /// widened record (`… ; h[:a] << 2; h[:a].nope` answers `1 | String`).
    iterated_depth: u32,
    /// Depth of operand interiors that Ruby does not evaluate — a
    /// safe-navigation call whose receiver is certainly `nil`
    /// (`x = nil; x&.foo(a.first << 2)`). Nested element-read mutators
    /// must not write the rebuilt carrier: the argument never ran
    /// (rigor-rs#993).
    unevaluated_operand: u32,
    /// Depth of OPERAND positions (call receiver/arguments, block-pass) where
    /// a write is another expression's operand (#3848).
    operand_value_depth: u32,
    /// Receiver-read node of a live chain address whose root mention must
    /// not invalidate the chain fact it reads (legacy `f11`).
    skip_chain_kill_for: Option<NodeId>,
    /// Node id of the direct receiver currently being evaluated as a call
    /// operand; a live chain-address read there must not clear its own fact.
    chain_receiver_operand: Option<NodeId>,
    /// True while evaluating the body of a `class << ...` singleton class, so
    /// nested `def`s resolve their RBS singleton signature for parameter
    /// binding (`MethodParameterBinder`'s `@singleton`).
    in_singleton_class: bool,
    /// Issue #3337: an enclosing loop's table of its body's content-mutation
    /// sites (`LoopStoreSites::Pass`). `evaluate` writes the scope it reaches
    /// such a site with.
    store_sites: Option<crate::loop_store_sites::SiteTable>,
    /// The file's program-global seed (`ScopeIndexer::ProgramGlobals`): the
    /// union of every global write in the file, typed without local bindings,
    /// materialised into each method body the way the reference's
    /// `seed_program_globals` does.
    global_seeds: Vec<(String, TypeId)>,
    /// The per-class instance-variable seed (`ClassIvarIndex`): the union of
    /// `@x = …` writes in the class's instance `def` bodies, typed without
    /// local bindings. Method bodies seed their `ivars` map from it so a
    /// sibling method reads the type a ctor wrote (`seed_instance_ivars`).
    class_ivar_seeds: HashMap<String, Vec<(String, TypeId)>>,
    /// The ivar seed entries of the class whose method body is being
    /// evaluated, exposed to `case` subject resolution only (not seeded into
    /// the method's general `Scope`).
    active_ivar_seeds: Vec<(String, TypeId)>,
    /// `(branch span, name)` of every local `ExitedArmLocals.bind` bound
    /// (upstream #3118 / #4091), carried out on [`Evaluation`] for the
    /// def-body check-env splice.
    exited_locals: Vec<(Span, String)>,
}

/// `BlockCallTiming.kernel_loop?` on the lowered receiver, exposed for the
/// loop-consumer census: receiverless, `self.`, `Kernel.` or `::Kernel.`.
pub(crate) fn kernel_loop_receiver_node(ast: &LoweredAst, receiver: Option<NodeId>) -> bool {
    match receiver {
        None => true,
        Some(id) => match ast.get(id) {
            Node::SelfExpr { .. } => true,
            Node::ConstantRead {
                name,
                dynamic_base: false,
                ..
            } => name.as_ref() == "Kernel",
            _ => false,
        },
    }
}

#[derive(Clone, Copy)]
enum DefSlotKind {
    RequiredPositional,
    OptionalPositional,
    Keyword,
}

enum SlotDeclared {
    Type(rigor_index::RetainedParamType),
    NotPassed,
    Misaligned,
}

impl<'a, 'i> Evaluator<'a, 'i> {
    fn defer(&mut self, node: NodeId, kind: DeferredKind) {
        self.deferred.push(DeferredStep { node, kind });
    }

    /// `Narrowing.predicate_scopes` for one already-evaluated predicate. The
    /// analyser owns shape recognition; unsupported catalogue-exterior shapes
    /// keep the entry scope here and leave an explicit `narrowing_edges` step.
    fn predicate_edges(&mut self, node: NodeId, post: &Scope) -> PredicateEdges {
        let mut edges = {
            let mut narrowing = Narrowing::new(self.ast, self.typer, &mut *self.interner);
            narrowing.predicate_scopes(node, post)
        };
        if !edges.supported {
            self.defer(node, DeferredKind::NarrowingEdges);
            // Unsupported narrowing is not a whole-scope poison: a bare
            // implicit call such as `if c` cannot rebind or narrow `x`. It
            // poisons only locals the unsupported predicate mentions. That
            // per-local evidence is what the S6 possible-nil reader requires;
            // treating every `narrowing_edges` defer as global would make the
            // Scope table useless in exactly the control-flow rows it exists
            // to serve, while treating it as exact would reopen rows like
            // `v != nil` where the missing edge narrows nil away.
            let targets = local_names_in(self.ast, node);
            if !targets.is_empty() {
                edges.truthy = edges.truthy.with_declined_locals(targets.iter());
                edges.falsey = edges.falsey.with_declined_locals(targets.iter());
            }
        }
        edges
    }

    /// `Narrowing.case_when_scopes` through the evaluator's interner. The
    /// boolean is the shadow port's coverage bit: an unread condition family
    /// keeps the conservative scopes but remains visible as a defer.
    fn case_when_scopes(
        &mut self,
        subject: NodeId,
        conditions: &[NodeId],
        scope: &Scope,
    ) -> (Scope, Scope, bool) {
        let mut narrowing = Narrowing::new(self.ast, self.typer, &mut *self.interner)
            .with_case_types(Some(&self.active_ivar_seeds), Some(&self.global_seeds));
        narrowing.case_when_scopes(subject, conditions, scope)
    }

    /// The variable key `when_test_rebinds_subject?` reads. Parentheses around
    /// a single expression are already unwrapped by lowering.
    fn case_subject_key(&self, subject: NodeId) -> Option<String> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                Some(name.clone())
            }
            Node::InstanceVariableWrite { name, .. } => Some(name.clone()),
            Node::VariableRead { name, .. } | Node::VariableWrite { name, .. }
                if (name.starts_with('@') && !name.starts_with("@@")) || name.starts_with('$') =>
            {
                Some(name.clone())
            }
            Node::ConstantRead {
                name,
                dynamic_base,
                rooted,
                ..
            } if !dynamic_base && !name.is_empty() => Some(if *rooted {
                format!("::{name}")
            } else {
                name.to_string()
            }),
            _ => None,
        }
    }

    /// The bare-local spelling of a case subject, when it is one. This is
    /// deliberately narrower than `case_subject_key`, which also names ivars,
    /// globals and constants for their own guard tables.
    fn case_subject_local_name(&self, subject: NodeId) -> Option<String> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                Some(name.clone())
            }
            _ => None,
        }
    }

    /// The binding `when_test_rebinds_subject?` compares before and after a
    /// test. Constant subjects read the constant-narrowing side table; the
    /// others read their slot.
    fn case_subject_binding(&self, subject: NodeId, scope: &Scope) -> Option<TypeId> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                scope.local(name)
            }
            Node::InstanceVariableWrite { name, .. } => scope.ivar(name),
            Node::VariableRead { name, .. } | Node::VariableWrite { name, .. }
                if name.starts_with('@') && !name.starts_with("@@") =>
            {
                scope.ivar(name)
            }
            Node::VariableRead { name, .. } | Node::VariableWrite { name, .. }
                if name.starts_with('$') =>
            {
                scope.global(name)
            }
            Node::ConstantRead {
                name,
                dynamic_base,
                rooted,
                ..
            } if !dynamic_base && !name.is_empty() => {
                let key = if *rooted {
                    format!("::{name}")
                } else {
                    name.to_string()
                };
                scope.constant_narrowing(&key)
            }
            _ => None,
        }
    }

    /// `UntypedRejoin.apply` (untyped_rejoin.rb:43): when a branch merge
    /// turned an originally untyped local into a union that still has a
    /// Dynamic member, the merge is read as the original untyped binding —
    /// unless an arm wrote the local, in which case the union is a real
    /// write union rather than merely a rejoined narrowing.
    fn untyped_rejoin(&self, joined: &Scope, entry: &Scope, arms: &[NodeId]) -> Scope {
        self.untyped_rejoin_except(joined, entry, arms, &HashSet::new())
    }

    fn untyped_type(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Dynamic(facet) => *facet == self.interner.top(),
            _ => false,
        }
    }

    /// `ran_edge` (`statement_evaluator.rb:4428`): run the whole operator's
    /// narrowing analysis over the post-right scope, then overlay only ivar and
    /// global entries the operator did not itself write. Local writes are
    /// already present in the right operand edge; constants are intentionally
    /// not part of the reference overlay.
    fn ran_edge_overlay(
        &mut self,
        node: NodeId,
        is_and: bool,
        right_edge: &Scope,
        right_scope: &Scope,
    ) -> Scope {
        let edges = self.predicate_edges(node, right_scope);
        let renarrowed = if is_and { edges.truthy } else { edges.falsey };
        let written = written_variables(self.ast, node);
        if has_opaque_write(self.ast, node) {
            // The lowered tree does not name every non-local operator/multi
            // write target. Where one is present the reference's
            // `written.include?` veto cannot be answered exactly; keeping the
            // right edge unoverlaid is the safe shadow answer, and S13's
            // operand-threading defer already marks the missing precision.
            return right_edge.clone();
        }
        let mut overlaid = right_edge.clone();
        for (name, ty) in renarrowed.ivar_entries() {
            if !written.contains(&name) && overlaid.ivar(&name) != Some(ty) {
                overlaid = overlaid.with_ivar(&name, ty);
            }
        }
        for (name, ty) in renarrowed.global_entries() {
            if !written.contains(&name) && overlaid.global(&name) != Some(ty) {
                overlaid = overlaid.with_global(&name, ty);
            }
        }
        overlaid
    }

    fn record_entry(&mut self, node: NodeId, scope: &Scope) {
        if self.record_scopes {
                self.table.record(node, scope);
        }
    }

    /// `record_operand_raises` (statement_evaluator.rb:3360): the nodes whose
    /// handler types their operands rather than evaluating them (and the
    /// barrier headers / parameter defaults no handler evaluates). Threaded
    /// once for the scopes they move through while a collector is installed;
    /// what they leave is discarded.
    fn record_operand_raises(&mut self, node: NodeId, scope: &Scope) {
        if !self
            .raise_frames
            .iter()
            .any(|frame| matches!(frame, exception_flow::RaiseFrame::Collector(_)))
        {
            return;
        }
        let (operands, record_node): (Vec<NodeId>, NodeId) = match self.ast.get(node) {
            Node::Return { values, .. } => (values.clone(), node),
            Node::Statements {
                kind: StatementsKind::Jump(JumpKind::Next | JumpKind::Break),
                body,
                ..
            } => (body.clone(), node),
            Node::AttrWrite {
                receiver, value, ..
            } => (
                receiver
                    .iter()
                    .copied()
                    .chain(std::iter::once(*value))
                    .collect(),
                node,
            ),
            Node::ClassDef {
                superclass_expr: Some(superclass),
                ..
            } => (vec![*superclass], *superclass),
            Node::Definition {
                is_singleton_class: false,
                receiver_expr: Some(receiver),
                ..
            } => (vec![*receiver], *receiver),
            Node::Definition {
                is_singleton_class: true,
                singleton_operand: Some(operand),
                ..
            } => (vec![*operand], *operand),
            Node::Call {
                block_param_defaults,
                ..
            } if !block_param_defaults.is_empty() => (
                block_param_defaults.clone(),
                block_param_defaults[0],
            ),
            Node::Statements {
                kind: StatementsKind::Inert,
                body,
                span,
                ..
            } if !body.is_empty()
                && (self.ast.yield_spans().iter().any(|(s, _)| *s == *span)
                    || self
                        .ast
                        .hand_off(node)
                        .is_some_and(|hand| hand.kind == rigor_parse::HandOffKind::Super)) =>
            {
                (body.clone(), node)
            }
            _ => return,
        };
        if !operands
            .iter()
            .any(|&operand| self.has_operand_effect(operand))
        {
            return;
        }
        let saved_next = self.next_scope_sink.take();
        let saved_break = self.break_scope_sink.take();
        let saved_break_value = self.break_value_sink.take();
        let saved_record = self.record_scopes;
        self.record_scopes = false;
        let mut after = scope.clone();
        for operand in operands {
            let (_, post) = self.evaluate(operand, &after);
            after = post;
        }
        self.record_scopes = saved_record;
        self.next_scope_sink = saved_next;
        self.break_scope_sink = saved_break;
        self.break_value_sink = saved_break_value;
        let frames = self.raise_frames.clone();
        exception_flow::record_raise_source(&frames, record_node, &after);
    }

    /// `StatementEvaluator#evaluate` (statement_evaluator.rb:447). Record the
    /// entry scope before dispatch, then run the S4 subset of the handler
    /// table. The reference's immutable-evaluator allocation is representation;
    /// Rust threads the scope by value-like immutable clones instead.
    fn evaluate(&mut self, node: NodeId, scope: &Scope) -> (TypeId, Scope) {
        // `forget_last_line_first?` (statement_evaluator.rb:511): a node
        // whose handler types its parts from the scope it starts in rather
        // than threading them, and that may set `$_`, is evaluated with
        // `$_` forgotten — a read before the reader keeps the narrowing.
        let entry = if MATCH_FRAME_SWITCH_DEFAULT
            && scope.last_line_bound()
            && !self.sequenced_for_last_line(node)
            && crate::match_rebinding::may_set(self.ast, node)
        {
            scope.forget_last_line()
        } else {
            scope.clone()
        };
        let scope = &entry;
        // #3884: the recorded Lambda / Call-with-block creation scope serves
        // def-body sites through `method_body_env`; widen the deferred body
        // entry there, never the frame continuation. Call-with-block body
        // statements are recorded from `block_entry_scope`, which applies the
        // same entry rule.
        let widened_entry = if matches!(self.ast.get(node), Node::Lambda { .. })
            || matches!(self.ast.get(node), Node::Call { block_span: Some(_), .. })
        {
            crate::deferred_capture_writes::entry_scope(
                self.typer,
                self.ast,
                scope,
                node,
                self.interner,
            )
        } else {
            None
        };
        match (&widened_entry, self.ast.get(node)) {
            (Some(widened), Node::Call { block_span: Some(block_span), .. }) => {
                self.record_entry(node, scope);
                self.table.record_deferred_block(node, *block_span, widened);
            }
            (Some(widened), Node::Lambda { .. }) => self.record_entry(node, widened),
            _ => self.record_entry(node, scope),
        }
        if let Some(table) = self.store_sites.clone() {
            if let Some(slot) = table
                .borrow_mut()
                .get_mut(&crate::loop_store_sites::SiteId::Node(node))
            {
                *slot = Some(scope.clone());
            }
        }
        if !self.raise_frames.is_empty() {
            let frames = self.raise_frames.clone();
            exception_flow::record_raise_source(&frames, node, scope);
            exception_flow::record_retry_scope(&frames, node, scope);
        }
        self.record_operand_raises(node, scope);
        self.record_evaluate_frame_steps(node, scope);
        let shaped = self.ast.get(node).clone();
        match shaped {
            Node::Program { body, .. } => self.eval_statements(&body, scope),
            Node::Statements {
                body,
                kind: StatementsKind::Sequence,
                ..
            } => self.eval_statements(&body, scope),
            Node::LocalVariableWrite { name, value, .. } => {
                self.defer(node, DeferredKind::ForgetAliasedKeyGuards);
                self.defer(node, DeferredKind::WriteProvenance);
                let (rhs, post_rhs) = self.evaluate(value, scope);
                let mut next = post_rhs.with_local(&name, rhs);
                let optimistic = crate::optimistic_origin::resolve(
                    self.ast,
                    value,
                    &post_rhs,
                    self.typer,
                    self.interner,
                );
                if optimistic.is_some() {
                    let miss = crate::optimistic_origin::miss_answer(
                        self.ast,
                        value,
                        &post_rhs,
                        self.typer,
                        self.interner,
                    );
                    next = next.with_optimistic_local(&name, optimistic, miss);
                }
                // `with_local` intentionally drops the name's poison mark: a
                // fresh exact write can re-establish exact evidence. Keep or
                // re-add the mark only when the RHS depended on a poisoned
                // local, or when evaluation of the RHS itself introduced a
                // poisoned write/refinement of this same slot (operand
                // threading, a closure write, or an unsupported narrowing).
                let rhs_reads_poisoned = local_read_names_in(self.ast, value)
                    .iter()
                    .any(|read| post_rhs.local_declined(read));
                let mut rhs_writes = local_write_names_in(self.ast, value);
                rhs_writes.extend(self.span_unmodeled_local_write_names(value));
                let rhs_writes_name = rhs_writes.contains(&name);
                let rhs_poisoned_name = post_rhs.local_declined(&name)
                    && (!scope.local_declined(&name) || rhs_writes_name);
                if rhs_reads_poisoned || rhs_poisoned_name {
                    next = next.with_declined_local(&name);
                }
                let collection_class = match self.ast.get(value) {
                    Node::LocalVariableRead {
                        name: source_name, ..
                    } if !post_rhs.local_declined(source_name) => {
                        post_rhs
                            .collection_class(source_name)
                            .or_else(|| self.shape_carrier_class(rhs))
                    }
                    _ => self.shape_carrier_class(rhs).or_else(|| {
                        self.constructed_carrier_class(rhs).filter(|class| {
                            matches!(*class, "Array" | "Hash")
                                || self.synthesised_construction(value, class)
                        })
                    }),
                };
                if let Some(class) = collection_class {
                    next = next.with_collection_class(&name, class);
                }
                if MUTATION_CONTENT_SWITCH_DEFAULT
                    && self.synthesised_write(value, rhs, &name, scope)
                {
                    next = next.with_construction_fact(&name, ConstructionFact::Synthesised);
                }
                (rhs, next)
            }
            // Literal containers are operand containers in the reference:
            // every element evaluates left to right, so a write inside one
            // is not a hidden effect. Hash literals lower key then value
            // into one flat list, which is already source order here.
            Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
                let entry = scope.clone();
                let mut post = scope.clone();
                let mut operand_types = HashMap::with_capacity(elements.len());
                for element in elements {
                    let (ty, next) = self.evaluate(element, &post);
                    operand_types.insert(element, ty);
                    post = next;
                }
                let ty = if SCOPE_BINDERS_SWITCH_DEFAULT
                    && (self.has_operand_effect(node) || entry.type_env() != post.type_env())
                {
                    type_of_in_scope_with_operand_types(
                        self.ast,
                        self.typer,
                        node,
                        &entry,
                        self.interner,
                        Some(&operand_types),
                    )
                } else {
                    type_of_in_scope(self.ast, self.typer, node, &post, self.interner)
                };
                (ty, post)
            }
            Node::Range { left, right, .. } => {
                let entry = scope.clone();
                let mut post = scope.clone();
                let mut operand_types = HashMap::new();
                for endpoint in [left, right].into_iter().flatten() {
                    let (ty, next) = self.evaluate(endpoint, &post);
                    operand_types.insert(endpoint, ty);
                    post = next;
                }
                let ty = if SCOPE_BINDERS_SWITCH_DEFAULT
                    && (self.has_operand_effect(node) || entry.type_env() != post.type_env())
                {
                    type_of_in_scope_with_operand_types(
                        self.ast,
                        self.typer,
                        node,
                        &entry,
                        self.interner,
                        Some(&operand_types),
                    )
                } else {
                    type_of_in_scope(self.ast, self.typer, node, &post, self.interner)
                };
                (ty, post)
            }
            Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. }
                if SCOPE_BINDERS_SWITCH_DEFAULT =>
            {
                let mut post = scope.clone();
                for part in parts {
                    post = self.evaluate(part, &post).1;
                }
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, post)
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => {
                let (ty, post) = self.eval_if(node, predicate, &then_body, &else_body, is_unless, scope);
                let hidden = self.span_unmodeled_local_write_names(node);
                (ty, post.with_declined_locals(hidden.iter()))
            }
            Node::Case {
                predicate,
                branches,
                else_body,
                has_else,
                ..
            } => {
                let (ty, post) = self.eval_case(
                    node,
                    predicate,
                    &branches,
                    &else_body,
                    has_else,
                    scope,
                );
                let hidden = self.span_unmodeled_local_write_names(node);
                (ty, post.with_declined_locals(hidden.iter()))
            }
            Node::Logical {
                left,
                right,
                is_and,
                ..
            } => self.eval_and_or(node, left, right, is_and, scope),
            // `eval_def` / `eval_class_or_module` (:4646/:4597) leave the
            // enclosing scope unchanged. Ruby gives each body a fresh LOCAL
            // scope, so evaluate it under one: this is deliberately only the
            // independence half of S12 (no parameter bindings, self type,
            // return-value writeback or closure capture), but it keeps the
            // per-node table honest for the many rule rows inside straight-line
            // method bodies. Blocks/lambdas still wait for S12 because they DO
            // capture outer locals.
            Node::Definition {
                name,
                is_singleton_class,
                singleton_name,
                receiver_def_name,
                def_receiver_path,
                param_shape,
                param_names,
                param_defaults,
                body,
                singleton_operand,
                span,
                ..
            } => {
                self.defer(node, DeferredKind::ScopeBarriers);
                let mut post = scope.clone();
                if let Some(operand) = singleton_operand {
                    post = self.evaluate(operand, &post).1;
                }
                if is_singleton_class {
                    let previous = self.in_singleton_class;
                    self.in_singleton_class = true;
                    self.eval_fresh_body(&body, &param_names);
                    self.in_singleton_class = previous;
                } else {
                    let bindings = self.def_param_bindings(
                        span,
                        name.as_deref(),
                        singleton_name.as_deref(),
                        receiver_def_name.as_deref(),
                        def_receiver_path.as_deref(),
                        &param_shape,
                        &param_names,
                    );
                    let is_instance_def = name.is_some()
                        && singleton_name.is_none()
                        && receiver_def_name.is_none();
                    self.eval_fresh_body_seeded(
                        &body,
                        &param_defaults,
                        &param_names,
                        &bindings,
                        Some(span),
                        is_instance_def,
                    );
                }
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, post)
            }
            Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => {
                self.defer(node, DeferredKind::ScopeBarriers);
                self.eval_fresh_body(&body, &[]);
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, scope.clone())
            }
            // A constant write does not thread local writes inside its value
            // in the reference (`eval_constant_write`, :1582). Its remaining
            // constant-guard/meta-class effects are non-local machinery, so
            // the scope passthrough stays exact while those steps are logged.
            Node::ConstantWrite { .. } => {
                self.defer(node, DeferredKind::NonLocalWrites);
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                (ty, scope.clone())
            }
            // `eval_return`: the control-transfer value is Bot. The method
            // return sink is block/def machinery outside this slice, so it
            // stays an explicit defer.
            Node::Return { .. } => {
                self.defer(node, DeferredKind::JumpSinks);
                (self.interner.bottom(), scope.clone())
            }
            // `eval_next` / `eval_break` and the redo/retry carriers. Loop
            // passes install the next/break scope and break-value sinks they
            // consume; outside those passes the sinks are simply absent, as in
            // the reference. The jump itself never mutates the downstream
            // scope and its flow value is Bot.
            Node::Other {
                jump: Some(kind @ (JumpKind::Next | JumpKind::Break)),
                ..
            } => self.eval_jump(node, kind, &[], scope),
            Node::Statements {
                body,
                kind: StatementsKind::Jump(kind),
                ..
            } => self.eval_jump(node, kind, &body, scope),
            // Statement-level multiple assignment. `MultiTargetBinder` owns
            // the tuple/union decomposition; the evaluator threads the RHS
            // and target expressions, then applies the ordered local
            // bindings. Non-local target writeback (ivar/index/attribute) is
            // still the explicit deferred machinery its kind names.
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } if self.loop_shadow && SCOPE_BINDERS_SWITCH_DEFAULT => {
                self.defer(node, DeferredKind::WriteProvenance);
                let (rhs, post_rhs) = self.evaluate(value, scope);
                let marks = crate::optimistic_origin::destructuring_marks_for(
                    self.ast,
                    &targets,
                    value,
                    &post_rhs,
                    self.typer,
                    self.interner,
                );
                let (miss, _) = crate::optimistic_origin::destructuring_slot_mark(
                    self.ast,
                    value,
                    &marks,
                    &post_rhs,
                    self.typer,
                    self.interner,
                );
                let mut post = post_rhs;
                for &target_expr in &target_exprs {
                    post = self.evaluate(target_expr, &post).1;
                }
                if targets.has_unmodeled_target() {
                    self.defer(node, DeferredKind::NonLocalWrites);
                }
                for (name, ty) in self.typer.bind_multi_targets(&targets, rhs, self.interner) {
                    if name.starts_with("@@") {
                        post = post.with_cvar(&name, ty);
                    } else if name.starts_with('$') {
                        post = post.with_global(&name, ty);
                    } else if name.starts_with('@') {
                        post = post.with_ivar(&name, ty).without_ivar_guard(&name);
                    } else {
                        post = post.with_local(&name, ty);
                        let collection_class = self.shape_carrier_class(ty).or_else(|| {
                            self.constructed_carrier_class(ty)
                                .filter(|class| matches!(*class, "Array" | "Hash"))
                        });
                        if let Some(class) = collection_class {
                            post = post.with_collection_class(&name, class);
                        }
                    }
                }
                if !matches!(marks, crate::optimistic_origin::DestructuringMarks::None) {
                    for name in crate::optimistic_origin::target_names(&targets) {
                        let cause = match &marks {
                            crate::optimistic_origin::DestructuringMarks::Whole(cause) => {
                                Some(*cause)
                            }
                            crate::optimistic_origin::DestructuringMarks::Slots(slots) => {
                                slots.get(&name).copied()
                            }
                            crate::optimistic_origin::DestructuringMarks::None => None,
                        };
                        let Some(cause) = cause else {
                            continue;
                        };
                        if name.starts_with('@') {
                            post = post.with_optimistic_ivar(&name, Some(cause), miss);
                        } else {
                            post = post.with_optimistic_local(&name, Some(cause), miss);
                        }
                    }
                }
                // Index targets store through `[]=` after the destructuring
                // bindings land (`eval_multi_write`:2218). Reuse the same
                // receiver widening the pre-S7 default arm applied.
                post = self.widen_for_index_writes(post, &targets.index_writes());
                (rhs, post)
            }
            // `eval_local_variable_operator_write`: the compound write's own
            // value is the operator result, and the local rebinds to it. The
            // provenance/implicit-call side effects remain explicit defers.
            Node::LocalVariableOpWrite { name, op, value, .. }
                if self.loop_shadow && SCOPE_BINDERS_SWITCH_DEFAULT =>
            {
                self.defer(node, DeferredKind::WriteProvenance);
                // `compound_eval` reads the target's CURRENT binding before
                // the RHS runs (`current_type_for`); an `x op= (x = v)` RHS
                // cannot rewrite the operator's left operand.
                let entry = scope.local(&name).unwrap_or_else(|| self.interner.untyped());
                let rhs_scope = self.compound_value_scope(scope, &name, &op);
                let (rhs, post_rhs) = self.evaluate(value, &rhs_scope);
                let env = post_rhs.type_env();
                let result = self.typer.op_write_result(
                    self.ast,
                    node,
                    entry,
                    &op,
                    value,
                    rhs,
                    &env,
                    self.interner,
                    Some(scope),
                );
                (result, rebind_preserving_decline(&post_rhs, &name, result))
            }
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } if self.loop_shadow && SCOPE_BINDERS_SWITCH_DEFAULT => {
                self.eval_sigilled_operator_write(node, &write, scope)
            }
            Node::IndexWrite {
                receiver,
                indices,
                value,
                ..
            } if self.loop_shadow && SCOPE_BINDERS_SWITCH_DEFAULT => {
                self.eval_index_write_operands(node, receiver, &indices, value, scope)
            }
            Node::AttrWrite {
                receiver,
                write_name,
                evaluated,
                closure_evaluated,
                span,
                ..
            } if self.loop_shadow && SCOPE_BINDERS_SWITCH_DEFAULT => {
                let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                if !(evaluated || closure_evaluated) {
                    let post = self.operand_chain_after(node, scope.clone());
                    (ty, post)
                } else {
                    let mut post = scope.clone();
                    if let Some(receiver) = receiver {
                        if let Some(name) = root_variable_name(self.ast, receiver) {
                            post = self.widen_variable_binding_at(
                                post,
                                &name,
                                &write_name,
                                &[],
                                span,
                                false,
                            );
                        }
                        match self.ast.get(receiver) {
                            Node::LocalVariableRead { name, .. } => {
                                post = post.without_method_chain_narrowings_for(
                                    ChainReceiverKind::Local,
                                    name,
                                );
                                if crate::flow_writes::is_shape_mutator(&write_name) {
                                    post = post.without_indexed_narrowings_for(
                                        ChainReceiverKind::Local,
                                        name,
                                    );
                                }
                            }
                            Node::VariableRead { name, .. }
                                if name.starts_with('@') && !name.starts_with("@@") =>
                            {
                                post = post.without_method_chain_narrowings_for(
                                    ChainReceiverKind::Ivar,
                                    name,
                                );
                                if crate::flow_writes::is_shape_mutator(&write_name) {
                                    post = post.without_indexed_narrowings_for(
                                        ChainReceiverKind::Ivar,
                                        name,
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                    (ty, post)
                }
            }
            // Plain ivar writes are part of the loop fixpoint's tracked state
            // (`loop_body_ivar_writes`). The mark/origin side tables remain
            // deferred non-local-write machinery; the binding transition
            // itself is the reference's `eval_ivar_write` core.
            Node::InstanceVariableWrite { name, value, .. } if self.loop_shadow => {
                self.defer(node, DeferredKind::NonLocalWrites);
                self.defer(node, DeferredKind::WriteProvenance);
                let (rhs, post_rhs) = self.evaluate(value, scope);
                let mut next = post_rhs.with_ivar(&name, rhs);
                let optimistic = crate::optimistic_origin::resolve(
                    self.ast,
                    value,
                    &post_rhs,
                    self.typer,
                    self.interner,
                );
                if optimistic.is_some() {
                    let miss = crate::optimistic_origin::miss_answer(
                        self.ast,
                        value,
                        &post_rhs,
                        self.typer,
                        self.interner,
                    );
                    next = next.with_optimistic_ivar(&name, optimistic, miss);
                }
                (rhs, next)
            }
            // `eval_cvar_write` / `eval_global_write`
            // (statement_evaluator.rb:1559/:1566): the plain write's binding
            // transition is exactly the RHS type. Provenance, optimistic
            // marks and guard invalidation stay side-table defers; recording
            // the binding is what exception re-evaluation needs for sigilled
            // names whose writes are re-run in source order.
            Node::VariableWrite { name, value, .. } if self.loop_shadow => {
                self.defer(node, DeferredKind::NonLocalWrites);
                self.defer(node, DeferredKind::WriteProvenance);
                let (rhs, post_rhs) = self.evaluate(value, scope);
                let post = if name.starts_with("@@") {
                    post_rhs.with_cvar(&name, rhs)
                } else if name.starts_with('$') {
                    post_rhs.with_global(&name, rhs)
                } else {
                    post_rhs
                };
                (rhs, post)
            }
            Node::Call {
                receiver,
                method,
                args,
                block_body,
                block_span,
                block_locals,
                block_params,
                block_param_clause,
                ..
            } if self.loop_shadow
                && method == "loop"
                && args.is_empty()
                && block_span.is_some()
                && self.kernel_loop_receiver(receiver) =>
            {
                self.eval_kernel_loop(
                    node,
                    receiver,
                    &block_body,
                    &block_locals,
                    &block_params,
                    block_param_clause,
                    scope,
                )
            }
            // `eval_call` still owns method-body effects, implicit guard
            // invalidation and closure entry, but its OPERAND order is not
            // optional machinery: the receiver and arguments evaluate left
            // to right before the call's receiver mutation/return edge. A
            // retry re-walk depends on that order for rows such as
            // `p(d = c, d = [2]); d.nope`. A `&expr` block-pass is an
            // operand (`block_span` is `None`) and evaluates after the
            // positional arguments. Literal block bodies are S12: entered
            // under the capture rules when [`BLOCK_CLOSURES_SWITCH_DEFAULT`]
            // is on.
            Node::Call {
                receiver,
                method,
                args,
                block_body,
                block_span,
                block_locals,
                block_params,
                ..
            } if self.loop_shadow => {
                self.eval_call_operands(
                    node,
                    receiver,
                    &method,
                    &args,
                    &block_body,
                    block_span,
                    &block_locals,
                    &block_params,
                    scope,
                )
            }
            Node::Loop {
                predicate,
                body,
                index,
                index_target,
                index_writes,
                kind,
                ..
            } if self.loop_shadow => {
                let (ty, post) = self.eval_loop_node(
                    node,
                    predicate,
                    &body,
                    &index,
                    index_target.as_ref(),
                    &index_writes,
                    kind,
                    scope,
                );
                (ty, post.without_narrowed_class_facts_and_chains())
            }
            // `eval_match_write` (statement_evaluator.rb:10246):
            // `/(?<year>\d+)/ =~ str` lowers to the `Recovered` carrier of
            // the wrapped `=~` call plus an `UnmodeledWrite` marker naming
            // the capture targets. The statement's value is the wrapped
            // call's; each target binds `String | nil` (the capture is nil
            // when the pattern does not match or the group did not
            // participate). The CONDITION's edge narrowing
            // (`analyse_match_write`) is the narrowing catalogue's.
            Node::Statements {
                body,
                span,
                kind: StatementsKind::Recovered,
                ..
            } if MATCH_FRAME_SWITCH_DEFAULT
                && crate::match_rebinding::match_write_call(self.ast, node)
                    .is_some() =>
            {
                let (ty, post) = match body.as_slice() {
                    [only] => self.evaluate(*only, scope),
                    _ => (self.interner.nil(), scope.clone()),
                };
                let string = self.typer.nominal_or_untyped("String", self.interner);
                let nil = self.interner.nil();
                let string_or_nil = rigor_types::Algebra::union(self.interner, &[string, nil]);
                let mut bound = post;
                for name in crate::match_rebinding::unmodeled_write_names_in(self.ast, span) {
                    bound = bound.with_local(&name, string_or_nil);
                }
                (ty, bound)
            }
            // `eval_rescue_modifier` (statement_evaluator.rb:4525). The
            // modifier lowers to a recovered-statements carrier; the
            // fallback-span table is what lets the evaluator split the two
            // operand regions again.
            Node::Statements {
                body,
                kind: StatementsKind::Recovered,
                ..
            } if self.exception_shadow && self.ast.is_rescue_modifier(node) => {
                self.eval_rescue_modifier(node, &body, scope)
            }
            // Real exception flow. Reused `BeginRescue` carriers (an `else`,
            // `when`/`in` arm or parenthesized group) have no clauses, no
            // ensure and `has_else == false`, so they keep their transparent
            // arms below; only a real begin node reaches this handler.
            Node::BeginRescue {
                body,
                main_body,
                ensure_body,
                has_else,
                clauses,
                ..
            } if self.exception_shadow
                && (!clauses.is_empty() || !ensure_body.is_empty() || has_else) =>
            {
                let (ty, post) = self.eval_begin_node(
                    node,
                    &body,
                    &main_body,
                    &ensure_body,
                    has_else,
                    &clauses,
                    scope,
                );
                (ty, post.without_narrowed_class_facts_and_chains())
            }
            Node::BeginRescue { body, clauses, .. }
                if clauses.is_empty()
                    && (self.ast.is_else_carrier(node) || self.ast.is_paren_carrier(node)) =>
            {
                self.eval_statements(&body, scope)
            }
            // A `begin`/`end` with no rescue, else or ensure clause is
            // control-flow-transparent: it neither catches nor adds an edge.
            // This matters for `begin … end while`, whose loop body is this
            // wrapper. Real rescue/ensure edges remain S9's explicit defer.
            Node::BeginRescue {
                body,
                clauses,
                ensure_body,
                has_else: false,
                ..
            } if self.loop_shadow && clauses.is_empty() && ensure_body.is_empty() => {
                self.eval_statements(&body, scope)
            }
            _ => self.eval_default(node, scope),
        }
    }

    /// Record the `forget_*` frame steps S4 cannot perform yet. These are
    /// deliberately attached at the same point `evaluate` applies them in the
    /// reference, rather than being silently absent.
    fn record_evaluate_frame_steps(&mut self, node: NodeId, scope: &Scope) {
        if !MATCH_FRAME_SWITCH_DEFAULT
            && scope.global("$_").is_some()
            && !self.sequenced_for_last_line(node)
        {
            self.defer(node, DeferredKind::ForgetLastLineFirst);
        }
        match self.ast.get(node) {
            Node::Call { .. } => {
                self.defer(node, DeferredKind::EvalCall);
                self.defer(node, DeferredKind::ResetIvarsPastUnknownCode);
            }
            Node::LocalVariableOpWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::Loop { .. } => {
                self.defer(node, DeferredKind::ForgetImplicitCallGuards);
            }
            Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::MultiWrite { .. }
            | Node::UnmodeledWrite { .. } => {
                self.defer(node, DeferredKind::ForgetAliasedKeyGuards);
            }
            _ => {}
        }
    }

    /// `SEQUENCED_NODES` (statement_evaluator.rb:498) as the lowered arena can
    /// represent it. A sequenced node threads its parts in order, so it does
    /// not need the whole-node pre-forget.
    fn sequenced_for_last_line(&self, node: NodeId) -> bool {
        matches!(
            self.ast.get(node),
            Node::Program { .. }
                | Node::Statements {
                    kind: StatementsKind::Sequence,
                    ..
                }
                | Node::If { .. }
                | Node::Case { .. }
                | Node::When { .. }
                | Node::BeginRescue { .. }
                | Node::Loop { .. }
                | Node::Logical { .. }
                | Node::Definition { .. }
                | Node::ClassDef { .. }
                | Node::ModuleDef { .. }
                | Node::Lambda { .. }
        )
    }

    /// `eval_statements` (statement_evaluator.rb:1351): thread every child in
    /// declaration order; the value is the tail's, nil for an empty body.
    fn eval_statements(&mut self, body: &[NodeId], scope: &Scope) -> (TypeId, Scope) {
        let mut result = self.interner.nil();
        let mut current = scope.clone();
        for &stmt in body {
            let entered = current.clone();
            let (ty, post) = self.evaluate(stmt, &current);
            // ADR-135 S3 (#3541, #3578) — the unmodelled uses the statement
            // holds where no post-call effect runs.
            let post = self.typer.unmodelled_after_statement(
                self.ast,
                self.interner,
                stmt,
                &post,
                &entered,
            );
            if !self.raise_frames.is_empty() {
                let frames = self.raise_frames.clone();
                exception_flow::record_raise_points(&frames, stmt, &post);
            }
            result = ty;
            current = post;
        }
        (result, current)
    }

    /// `eval_branch_or_nil` (statement_evaluator.rb:9746). In the lowered
    /// arena a missing branch and an empty statement list share one shape; both
    /// produce nil under the entry scope.
    fn eval_branch_or_nil(&mut self, body: &[NodeId], scope: &Scope) -> (TypeId, Scope) {
        self.eval_statements(body, scope)
    }

    // ------------------------------------------------------------------
    // F1 S9 exception flow (`eval_begin_node` through `eval_rescue_modifier`)
    // ------------------------------------------------------------------

    fn sink_positions(&self) -> (Option<usize>, Option<usize>) {
        (
            self.next_scope_sink.as_ref().map(Vec::len),
            self.break_scope_sink.as_ref().map(Vec::len),
        )
    }

    /// `ErrorInfo.restore` applied to every jump scope recorded inside an
    /// exception construct (`restoring_error_info`, statement_evaluator.rb:2758).
    fn restore_error_info_in_sinks_since(
        &mut self,
        entry: &Scope,
        marks: (Option<usize>, Option<usize>),
    ) {
        if let (Some(sink), Some(mark)) = (&mut self.next_scope_sink, marks.0) {
            for (_, scope) in sink.iter_mut().skip(mark) {
                *scope = exception_flow::restore_error_info(scope, entry);
            }
        }
        if let (Some(sink), Some(mark)) = (&mut self.break_scope_sink, marks.1) {
            for (_, scope) in sink.iter_mut().skip(mark) {
                *scope = exception_flow::restore_error_info(scope, entry);
            }
        }
    }

    fn with_raise_frame<R>(
        &mut self,
        edge: Option<&Rc<RefCell<exception_flow::RetryEdge>>>,
        collector: Option<&Rc<RefCell<crate::raise_sources::Collector>>>,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let depth = self.raise_frames.len();
        if let Some(edge) = edge {
            self.raise_frames
                .push(exception_flow::RaiseFrame::Retry(Rc::clone(edge)));
        }
        if let Some(collector) = collector {
            self.raise_frames
                .push(exception_flow::RaiseFrame::Collector(Rc::clone(collector)));
        }
        let result = run(self);
        self.raise_frames.truncate(depth);
        result
    }

    /// `raise_collector` (statement_evaluator.rb:3076): the collector of a
    /// begin's primary body when it has a rescue clause and a body.
    fn raise_collector(
        &self,
        main_body: &[NodeId],
        clauses: &[rigor_parse::RescueClause],
        entry: &Scope,
    ) -> Option<Rc<RefCell<crate::raise_sources::Collector>>> {
        if clauses.is_empty() || main_body.is_empty() {
            return None;
        }
        Some(Rc::new(RefCell::new(crate::raise_sources::collector(
            self.ast, main_body, entry,
        ))))
    }

    fn forget_last_line_if_may_set(&self, scope: &Scope, body: &[NodeId]) -> Scope {
        if MATCH_FRAME_SWITCH_DEFAULT {
            return crate::match_rebinding::forget_if_set(self.ast, scope.clone(), &[body]);
        }
        if scope.global("$_").is_some() && self.typer.scan_last_line_setters(self.ast, body) {
            scope.forget_last_line()
        } else {
            scope.clone()
        }
    }

    /// `forget_guard_if_rebinds` with the deliberately conservative S9 scan:
    /// the full `GuardRebinding` callee lattice is outside this slice, so any
    /// potentially foreign call drops the guard record (the sound side).
    fn forget_guard_if_rebinds(&mut self, scope: &Scope, body: &[NodeId]) -> Scope {
        if scope.guard_narrowed() && exception_flow::may_rebind_guards(self.ast, body) {
            scope.forget_guard_narrowings(self.interner)
        } else {
            scope.clone()
        }
    }

    /// `eval_begin_node` (statement_evaluator.rb:2736). A begin with no
    /// rescue chain has no ErrorInfo frame to restore; a retried one enters
    /// with `$?` forgotten because the retry edge never carries it.
    #[allow(clippy::too_many_arguments)]
    fn eval_begin_node(
        &mut self,
        _node: NodeId,
        body: &[NodeId],
        main_body: &[NodeId],
        ensure_body: &[NodeId],
        has_else: bool,
        clauses: &[rigor_parse::RescueClause],
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let edge = exception_flow::retry_edge_for(self.ast, main_body, clauses);
        if edge.is_some()
            && ensure_body.is_empty()
            && self.retrying_begin_scope_over_budget(_node, scope)
        {
            return self.decline_begin_for_budget(_node, clauses, scope);
        }
        if clauses.is_empty() {
            return self.eval_begin(_node, body, main_body, ensure_body, has_else, clauses, scope, edge);
        }
        let entry = if edge.is_some() && scope.global("$?").is_some() {
            scope.forget_last_status()
        } else {
            scope.clone()
        };
        let marks = self.sink_positions();
        let (ty, after) = self.eval_begin(
            _node,
            body,
            main_body,
            ensure_body,
            has_else,
            clauses,
            &entry,
            edge,
        );
        self.restore_error_info_in_sinks_since(scope, marks);
        (ty, exception_flow::restore_error_info(&after, scope))
    }

    fn retrying_begin_scope_over_budget(&self, node: NodeId, scope: &Scope) -> bool {
        if !scope.has_collection_classes() {
            return false;
        }
        let span = self.ast.get(node).span();
        let retrying_begins = self
            .ast
            .iter()
            .filter(|(_, candidate)| {
                let candidate_span = candidate.span();
                if candidate_span == span
                    || span.0 > candidate_span.0
                    || candidate_span.1 > span.1
                {
                    return false;
                }
                let Node::BeginRescue {
                    main_body, clauses, ..
                } = candidate
                else {
                    return false;
                };
                exception_flow::retry_edge_for(self.ast, main_body, clauses).is_some()
            })
            .count()
            + 1;
        if retrying_begins <= BEGIN_WALK_BUDGET.ilog2() as usize {
            return false;
        }

        let mut fresh_writes = HashSet::new();
        for (write_span, name) in
            crate::flow_writes::writes_within(&self.flow_writes, span)
        {
            if span.0 <= write_span.0 && write_span.1 <= span.1
                && scope.collection_class(name).is_none()
            {
                fresh_writes.insert(name.as_str());
            }
        }
        fresh_writes.len() >= BEGIN_WALK_BUDGET.ilog2() as usize
    }

    fn decline_begin_for_budget(
        &mut self,
        node: NodeId,
        clauses: &[rigor_parse::RescueClause],
        scope: &Scope,
    ) -> (TypeId, Scope) {
        self.table.clear_descendants(self.ast, node);
        self.declined_interiors.insert(node);
        self.collection_declined_interiors.insert(node);
        let span = self.ast.get(node).span();
        let untyped = self.interner.untyped();
        let mut after = scope.clone();
        let writes: Vec<String> = crate::flow_writes::writes_within(&self.flow_writes, span)
            .iter()
            .filter(|(write_span, _)| span.0 <= write_span.0 && write_span.1 <= span.1)
            .map(|(_, name)| name.clone())
            .collect();
        for name in writes
            .into_iter()
            .chain(clauses.iter().filter_map(|clause| clause.bound_name.clone()))
        {
            after = after
                .with_local(&name, untyped)
                .with_declined_local(&name);
        }
        (untyped, after)
    }

    /// `eval_begin` (statement_evaluator.rb:2778): primary path, rescue-chain
    /// paths, retry widening, live-arm filtering, then ensure layering.
    #[allow(clippy::too_many_arguments)]
    fn eval_begin(
        &mut self,
        _node: NodeId,
        body: &[NodeId],
        main_body: &[NodeId],
        ensure_body: &[NodeId],
        has_else: bool,
        clauses: &[rigor_parse::RescueClause],
        scope: &Scope,
        edge: Option<Rc<RefCell<exception_flow::RetryEdge>>>,
    ) -> (TypeId, Scope) {
        let ensure_marks = (!ensure_body.is_empty()).then(|| self.sink_positions());
        let mut entry = scope.clone();
        if edge.is_some() {
            // `LastLine.forget_if_set(scope, node)` over the whole begin, then
            // the guard-forgetting half for a body that may re-enter.
            entry = self.forget_last_line_if_may_set(&entry, body);
            entry = self.forget_guard_if_rebinds(&entry, body);
        }
        let rescue_entry = self.rescue_entry_scope(&entry, main_body, clauses);
        let collector = self.raise_collector(main_body, clauses, &entry);

        let (mut primary_type, mut primary_scope) = self.eval_begin_primary_under(
            main_body,
            body,
            ensure_body,
            has_else,
            clauses,
            &entry,
            edge.as_ref(),
            collector.as_ref(),
        );
        let mut rescue_chain = self.collect_rescue_chain_results(
            clauses,
            main_body,
            &rescue_entry,
            edge.as_ref(),
            edge.is_some(),
            collector.as_ref(),
            Some(&primary_scope),
        );

        if let Some(edge) = edge.as_ref() {
            if let Some((retried_type, retried_scope, retried_chain)) = self.eval_retried_begin(
                body,
                main_body,
                ensure_body,
                has_else,
                clauses,
                &entry,
                edge,
            ) {
                primary_type = retried_type;
                primary_scope = retried_scope;
                rescue_chain = retried_chain;
            }
        }

        // The reference's live rescue arms drive `locals` and the other
        // reference fields. The legacy collection walker kept an additional
        // arm live when a collection carrier is in scope and its tail is Bot
        // without a structural collection exit; apply that superset only to
        // the legacy fact fields below.
        let mut reference_live: Vec<&RescueArm> = Vec::new();
        let mut legacy_live: Vec<&RescueArm> = Vec::new();
        for arm in rescue_chain.iter() {
            let terminates = exits::body_terminates_with(self.ast, &arm.body, || {
                matches!(self.interner.get(arm.ty), Type::Bottom)
            });
            let retrying = edge.as_ref().is_some_and(|edge| {
                edge.borrow().retrying_arms.contains(&arm.span)
            });
            let legacy_extra = entry.has_collection_classes()
                && !retrying
                && !exits::body_terminates_with(self.ast, &arm.body, || {
                    exits::collection_body_proves_bot(self.typer, self.ast, &arm.body)
                });
            if !terminates {
                reference_live.push(arm);
            }
            if !terminates || legacy_extra {
                legacy_live.push(arm);
            }
        }
        let live_spans: HashSet<Span> = reference_live.iter().map(|arm| arm.span).collect();
        for clause in clauses {
            self.rescue_live
                .insert(clause.span, live_spans.contains(&clause.span));
        }
        let (exit_type, reference_exit_scope) = if reference_live.is_empty() {
            (primary_type, primary_scope.clone())
        } else {
            let mut ty = primary_type;
            let mut scopes = vec![primary_scope.clone()];
            for arm in &reference_live {
                ty = combinator_union(self.interner, ty, arm.ty);
                scopes.push(arm.scope.clone());
            }
            (ty, self.reduce_scopes_with_nil_injection(&scopes))
        };
        let mut exit_scope = if legacy_live.len() == reference_live.len() {
            reference_exit_scope
        } else {
            let mut scopes = vec![primary_scope];
            for arm in &legacy_live {
                scopes.push(arm.scope.clone());
            }
            let legacy_scope = self.reduce_scopes_with_nil_injection(&scopes);
            reference_exit_scope.with_legacy_fact_fields_from(&legacy_scope)
        };
        if !ensure_body.is_empty() {
            exit_scope = self.eval_begin_ensure(
                main_body,
                body,
                ensure_body,
                has_else,
                clauses,
                &exit_scope,
                ensure_marks.unwrap_or((None, None)),
            );
        }
        (exit_type, exit_scope)
    }

    /// `rescue_entry_scope`: the clause entry forgets a `$_` the protected
    /// body may set, and guard narrowings the body may rebind, then applies
    /// `ClauseContentFloor.enter` over the protected body.
    fn rescue_entry_scope(
        &mut self,
        entry: &Scope,
        main_body: &[NodeId],
        clauses: &[rigor_parse::RescueClause],
    ) -> Scope {
        let forgotten = self.forget_last_line_if_may_set(entry, main_body);
        let entered = self.forget_guard_if_rebinds(&forgotten, main_body);
        if clauses.is_empty() || main_body.is_empty() {
            return entered;
        }
        crate::clause_content_floor::enter(
            self.ast,
            self.typer,
            self.interner,
            &self.indexed,
            &self.callee_floors,
            &entered,
            main_body,
        )
    }

    /// `eval_begin_primary_under` (statement_evaluator.rb:3073), including
    /// raise-point collection and the else clause's replacement value.
    #[allow(clippy::too_many_arguments)]
    fn eval_begin_primary_under(
        &mut self,
        main_body: &[NodeId],
        body: &[NodeId],
        ensure_body: &[NodeId],
        has_else: bool,
        clauses: &[rigor_parse::RescueClause],
        entry: &Scope,
        edge: Option<&Rc<RefCell<exception_flow::RetryEdge>>>,
        collector: Option<&Rc<RefCell<crate::raise_sources::Collector>>>,
    ) -> (TypeId, Scope) {
        let (body_type, body_scope) = self.with_raise_frame(edge, collector, |evaluator| {
            evaluator.eval_statements(main_body, entry)
        });
        if let Some(collector) = collector {
            collector.borrow_mut().push(&body_scope);
        }
        if let Some(edge) = edge {
            edge.borrow_mut().raise_scopes.push(body_scope.clone());
        }
        if has_else {
            let else_body = begin_else_body(body, main_body, ensure_body, clauses);
            self.eval_statements(else_body, &body_scope)
        } else {
            (body_type, body_scope)
        }
    }

    /// `eval_begin_paths` (statement_evaluator.rb:3218): one full pass over
    /// the primary body and rescue chain from the supplied entry.
    #[allow(clippy::too_many_arguments)]
    fn eval_begin_paths(
        &mut self,
        body: &[NodeId],
        main_body: &[NodeId],
        ensure_body: &[NodeId],
        has_else: bool,
        clauses: &[rigor_parse::RescueClause],
        entry: &Scope,
        edge: Option<&Rc<RefCell<exception_flow::RetryEdge>>>,
    ) -> (TypeId, Scope, Vec<RescueArm>) {
        let collector = self.raise_collector(main_body, clauses, entry);
        let (primary_type, primary_scope) = self.eval_begin_primary_under(
            main_body,
            body,
            ensure_body,
            has_else,
            clauses,
            entry,
            edge,
            collector.as_ref(),
        );
        let chain = self.collect_rescue_chain_results(
            clauses,
            main_body,
            entry,
            edge,
            true,
            collector.as_ref(),
            Some(&primary_scope),
        );
        (primary_type, primary_scope, chain)
    }

    /// `collect_rescue_chain_results` (statement_evaluator.rb:3551). Each
    /// clause enters from `raised_entries`: the check recorder records the
    /// floored entry; a plain recorder records the `at_raise_edge_facts`
    /// entry and runs the widened pass unrecorded (`eval_widened_clause`).
    #[allow(clippy::too_many_arguments)]
    fn collect_rescue_chain_results(
        &mut self,
        clauses: &[rigor_parse::RescueClause],
        main_body: &[NodeId],
        entry: &Scope,
        edge: Option<&Rc<RefCell<exception_flow::RetryEdge>>>,
        retried: bool,
        sources: Option<&Rc<RefCell<crate::raise_sources::Collector>>>,
        legacy_guard_scope: Option<&Scope>,
    ) -> Vec<RescueArm> {
        let (plain, entry) = {
            let collector = sources.map(|c| c.borrow());
            let typer = self.typer;
            crate::scope::raised_entries(
                entry,
                collector.as_deref(),
                retried,
                Some(typer),
                self.interner,
            )
        };
        // Pin-safety floor: the v0.4.9 oracle's syntactic `ClauseWidening`
        // census widens every entry-bound local/ivar the protected body
        // writes and the clause mentions, plus every repeated write, at any
        // depth short of a `def`/`class`/`module` (blocks, lambdas and dead
        // branches included). Flooring those names here keeps the new
        // raise-edge pass a zero-FP subset of the pin on shapes the v0.5.1
        // edge is more precise about (shadowed block locals, dead writes,
        // stored-block ivar writes). Nil under a retry edge, as in the pin.
        let pin_writes = edge
            .is_none()
            .then(|| exception_flow::clause_writes(self.ast, main_body));
        let mut results = Vec::new();
        for clause in clauses {
            let clause_entry = pin_writes
                .as_ref()
                .and_then(|writes| {
                    exception_flow::widen_clause_entry(
                        self.ast,
                        &entry,
                        Some(writes),
                        &clause.body,
                        self.interner,
                    )
                })
                .unwrap_or_else(|| entry.clone());
            let mut rescue_scope = self.bind_rescue_reference(clause, &clause_entry);
            if !exits::switch_on() {
                if let Some(source) = legacy_guard_scope {
                    rescue_scope = rescue_scope.with_guard_evidence_from(source);
                }
            }
            let plain_scope = plain.as_ref().map(|plain_entry| {
                let widened = pin_writes
                    .as_ref()
                    .and_then(|writes| {
                        exception_flow::widen_clause_entry(
                            self.ast,
                            plain_entry,
                            Some(writes),
                            &clause.body,
                            self.interner,
                        )
                    })
                    .unwrap_or_else(|| plain_entry.clone());
                self.bind_rescue_reference(clause, &widened)
            });
            // `retry_scope_recorder` (:3269): the entry scope of each `retry`
            // the chain reaches is a scope control carries back into the
            // primary body.
            let (ty, arm_scope) = self.with_raise_frame(edge, None, |evaluator| {
                if let Some(plain_scope) = plain_scope.as_ref() {
                    evaluator.eval_widened_clause(&clause.body, plain_scope, &rescue_scope)
                } else {
                    evaluator.eval_branch_or_nil(&clause.body, &rescue_scope)
                }
            });
            if let Some(edge) = edge {
                if edge.borrow().retrying_arms.contains(&clause.span) {
                    edge.borrow_mut().retry_scopes.push(arm_scope.clone());
                }
            }
            results.push(RescueArm {
                ty,
                scope: arm_scope,
                body: clause.body.clone(),
                span: clause.span,
            });
        }
        results
    }

    /// `eval_widened_clause` (statement_evaluator.rb:3051): a recorder that
    /// keeps the clause's plain entry records a pass under `plain` with the
    /// jump sinks off, then evaluates the widened pass unrecorded.
    fn eval_widened_clause(
        &mut self,
        body: &[NodeId],
        plain: &Scope,
        widened: &Scope,
    ) -> (TypeId, Scope) {
        if self.widen_clauses || !self.record_scopes {
            return self.eval_branch_or_nil(body, widened);
        }
        let saved_next = self.next_scope_sink.take();
        let saved_break = self.break_scope_sink.take();
        let saved_break_value = self.break_value_sink.take();
        let saved_frames = std::mem::take(&mut self.raise_frames);
        let _ = self.eval_branch_or_nil(body, plain);
        self.next_scope_sink = saved_next;
        self.break_scope_sink = saved_break;
        self.break_value_sink = saved_break_value;
        self.raise_frames = saved_frames;
        let previous = self.record_scopes;
        self.record_scopes = false;
        let result = self.eval_branch_or_nil(body, widened);
        self.record_scopes = previous;
        result
    }

    /// The exception designator union (`rescue_exception_type`): bare rescue
    /// is `StandardError`; a designator evaluates to a class object
    /// (`Singleton[C]`) and contributes instances of `C`, while every other
    /// shape contributes `Dynamic[top]`.
    fn rescue_exception_type(
        &mut self,
        clause: &rigor_parse::RescueClause,
        scope: &Scope,
    ) -> TypeId {
        if clause.exceptions.is_empty() {
            return self
                .typer
                .nominal_or_untyped("StandardError", self.interner);
        }
        let mut out = self.interner.bottom();
        for &exception in &clause.exceptions {
            let (typed, post) = self.evaluate(exception, scope);
            // A single-statement `(e)` parens lowers unwrapped to `e`, while
            // the reference evaluates the `ParenthesesNode`'s statements body
            // and records the inner statement's post-scope as a raise point
            // (`eval_parentheses` -> `eval_statements` -> `record_raise_points`).
            // Record it here so an outer `begin`'s collector sees the designator
            // write (`begin; begin; raise; rescue (x = E); end; rescue ...`).
            if self.ast.paren_unwrapped(exception) && !self.raise_frames.is_empty() {
                let frames = self.raise_frames.clone();
                exception_flow::record_raise_points(&frames, exception, &post);
            }
            let shaped = self.interner.get(typed).clone();
            let member = match shaped {
                Type::Singleton(class) => self.interner.intern(Type::Nominal {
                    class,
                    args: Vec::new(),
                }),
                _ => self.interner.untyped(),
            };
            out = combinator_union(self.interner, out, member);
        }
        out
    }

    /// `ErrorInfo.rescue_entry`: `$!` is the rescued exception, `$@` its
    /// backtrace only when the clause reads it and no veto applies, and `$?`
    /// is unbound. The class-guard veto is the reference's own scan.
    fn error_info_entry(
        &mut self,
        scope: &Scope,
        exception_type: TypeId,
        body: &[NodeId],
        reference: Option<&str>,
    ) -> Scope {
        let mut entered = scope.forget_error_info().forget_last_status();
        if self.typer.error_info_guarded(self.ast, body, reference) {
            return entered;
        }
        let rescued = self
            .typer
            .rescued_error_type(self.ast, exception_type, self.interner);
        entered = entered.with_global("$!", rescued);
        if self.typer.error_info_backtrace_read(self.ast, body)
            && !self.typer.error_info_calls_set_backtrace(self.ast, body)
            && !self.typer.project_defines_anywhere("backtrace")
        {
            let backtrace = self.typer.error_info_backtrace_type(self.interner);
            entered = entered.with_global("$@", backtrace);
        }
        entered
    }

    /// `bind_rescue_reference` (statement_evaluator.rb:9784), including the
    /// target-specific local/ivar/global/cvar/index transitions.
    fn bind_rescue_reference(
        &mut self,
        clause: &rigor_parse::RescueClause,
        scope: &Scope,
    ) -> Scope {
        let exception_type = self.rescue_exception_type(clause, scope);
        let local_reference = match clause.reference {
            rigor_parse::RescueReference::Local => clause.bound_name.as_deref(),
            _ => None,
        };
        let mut bound = self.error_info_entry(scope, exception_type, &clause.body, local_reference);
        match (&clause.reference, &clause.bound_name) {
            (rigor_parse::RescueReference::Local, Some(name)) => {
                bound = bound.with_local(name, exception_type);
            }
            (rigor_parse::RescueReference::Ivar(name), _) => {
                bound = bound
                    .with_ivar(name, exception_type)
                    .without_ivar_guard(name);
            }
            (rigor_parse::RescueReference::Global(name), _) => {
                bound = bound.with_global(name, exception_type);
            }
            (rigor_parse::RescueReference::Cvar(name), _) => {
                bound = bound.with_cvar(name, exception_type);
            }
            (rigor_parse::RescueReference::Index, _) => {
                // The store is `receiver[key] = exception`: the key expression
                // is not represented in the lowered target table, but the
                // stored value is exactly the rescue designator's instance
                // type. Keeping it as content evidence is what stops a
                // widened Hash/Array carrier from reading as its pre-store
                // literal after the arm.
                for (name, _, _) in &clause.index_writes {
                    bound = self.widen_variable_binding(
                        bound,
                        name,
                        "[]=",
                        &[None, Some(exception_type)],
                    );
                }
            }
            (rigor_parse::RescueReference::Other, _) => {
                // The parse layer preserves the target kind but the port has
                // no binding transition for further Prism target forms. Keep
                // the bit rather than pretending the arm entry is exact.
                bound = bound.with_declined();
            }
            _ => {}
        }
        bound
    }

    /// `eval_retried_begin` (statement_evaluator.rb:3206). The first widening
    /// keeps literals; if the closing pass still moves a binding, a second
    /// widening maps value-pinned and shape carriers to their nominal
    /// envelopes and the resulting pass is taken as converged.
    #[allow(clippy::too_many_arguments)]
    fn eval_retried_begin(
        &mut self,
        body: &[NodeId],
        main_body: &[NodeId],
        ensure_body: &[NodeId],
        has_else: bool,
        clauses: &[rigor_parse::RescueClause],
        entry: &Scope,
        edge: &Rc<RefCell<exception_flow::RetryEdge>>,
    ) -> Option<(TypeId, Scope, Vec<RescueArm>)> {
        let mut weighed = HashMap::new();
        let literal = self.widen_entry_for_retry(entry, edge, false, &mut weighed)?;

        let closing = exception_flow::RetryEdge::fresh(edge);
        let result = self.eval_begin_paths(
            body,
            main_body,
            ensure_body,
            has_else,
            clauses,
            &literal,
            Some(&closing),
        );
        let mut closing_weighed = HashMap::new();
        if self
            .widen_entry_for_retry(&literal, &closing, false, &mut closing_weighed)
            .is_none()
        {
            return Some(result);
        }

        let merged = exception_flow::RetryEdge::merged(edge, &closing);
        let mut envelope_weighed = HashMap::new();
        let widened = self
            .widen_entry_for_retry(entry, &merged, true, &mut envelope_weighed)
            .unwrap_or_else(|| literal.clone());
        Some(self.eval_begin_paths(
            body,
            main_body,
            ensure_body,
            has_else,
            clauses,
            &widened,
            None,
        ))
    }

    /// `widen_entry_for_retry` (statement_evaluator.rb:3235). Returns `None`
    /// when no re-entered binding moved.
    fn widen_entry_for_retry(
        &mut self,
        entry: &Scope,
        edge: &Rc<RefCell<exception_flow::RetryEdge>>,
        envelope: bool,
        weighed: &mut HashMap<String, HashSet<TypeId>>,
    ) -> Option<Scope> {
        let (raise_scopes, retry_scopes, body_writes, retrying_arm_nodes) = {
            let edge = edge.borrow();
            (
                edge.raise_scopes.clone(),
                edge.retry_scopes.clone(),
                edge.body_writes.clone(),
                edge.retrying_arm_nodes.clone(),
            )
        };
        let mut widened = entry.clone();
        let mut changed = false;
        let mut slot_weighed: HashMap<IndexedKey, HashSet<TypeId>> = HashMap::new();
        for scope in &retry_scopes {
            let (next, did) = self.absorb_retry_rebinds(
                widened,
                scope,
                entry,
                &body_writes,
                &retrying_arm_nodes,
                false,
                envelope,
                weighed,
                &mut slot_weighed,
            );
            widened = next;
            changed |= did;
        }
        for scope in &raise_scopes {
            let (next, did) = self.absorb_retry_rebinds(
                widened,
                scope,
                entry,
                &body_writes,
                &retrying_arm_nodes,
                true,
                envelope,
                weighed,
                &mut slot_weighed,
            );
            widened = next;
            changed |= did;
        }
        changed.then_some(widened)
    }

    #[allow(clippy::too_many_arguments)]
    fn absorb_retry_rebinds(
        &mut self,
        accumulator: Scope,
        post_scope: &Scope,
        entry: &Scope,
        body_writes: &HashSet<String>,
        retrying_arm_nodes: &[NodeId],
        bound_on_entry: bool,
        envelope: bool,
        weighed: &mut HashMap<String, HashSet<TypeId>>,
        slot_weighed: &mut HashMap<IndexedKey, HashSet<TypeId>>,
    ) -> (Scope, bool) {
        let mut changed = false;
        let mut acc = self.absorb_retry_kind_rebinds(
            accumulator,
            post_scope,
            entry,
            body_writes,
            bound_on_entry,
            envelope,
            weighed,
            RetryKind::Local,
            &mut changed,
        );
        acc = self.absorb_retry_kind_rebinds(
            acc,
            post_scope,
            entry,
            body_writes,
            bound_on_entry,
            envelope,
            weighed,
            RetryKind::Ivar,
            &mut changed,
        );
        let ast = self.ast;
        let arms = if bound_on_entry {
            None
        } else {
            Some(retrying_arm_nodes)
        };
        let unknown_slot = self.interner.untyped();
        let (acc, slot_changed) = crate::retry_slot_widening::absorb(
            acc,
            post_scope,
            entry,
            arms,
            ast,
            unknown_slot,
            |key, pre, current, post| {
                let settled = !slot_weighed
                    .entry(key.clone())
                    .or_default()
                    .insert(post)
                    || pre == post;
                if settled || self.retry_binding_accepted(current, post) {
                    None
                } else {
                    Some(self.retry_widened_type(
                        Some(current),
                        post,
                        RetryKind::Local,
                        envelope,
                    ))
                }
            },
        );
        changed |= slot_changed;
        (acc, changed)
    }

    /// One half of `absorb_retry_rebinds` (`:local` or `:ivar`).
    #[allow(clippy::too_many_arguments)]
    fn absorb_retry_kind_rebinds(
        &mut self,
        mut accumulator: Scope,
        post_scope: &Scope,
        entry: &Scope,
        body_writes: &HashSet<String>,
        bound_on_entry: bool,
        envelope: bool,
        weighed: &mut HashMap<String, HashSet<TypeId>>,
        kind: RetryKind,
        changed: &mut bool,
    ) -> Scope {
        let mut names = BTreeSet::new();
        for (name, _) in kind.entries(entry) {
            names.insert(name);
        }
        if !bound_on_entry {
            for (name, _) in kind.entries(post_scope) {
                names.insert(name);
            }
        }
        for name in names {
            let Some(post) = kind.binding(post_scope, &name) else {
                continue;
            };
            let pre = kind.binding(entry, &name);
            let seen = weighed.entry(name.clone()).or_default();
            if !seen.insert(post) || pre == Some(post) {
                continue;
            }
            let current = kind.binding(&accumulator, &name);
            if current.is_some_and(|current| self.retry_binding_accepted(current, post))
                || (current.is_none() && body_writes.contains(&name))
            {
                continue;
            }
            let widened = self.retry_widened_type(current, post, kind, envelope);
            let before = kind.binding(&accumulator, &name);
            accumulator = kind.rebind(&accumulator, &name, widened);
            // `return nil if widened == widening.entry`: the only mutations
            // this absorption performs are these rebinds, so a same-type
            // rebind is not a moved edge and must not force the envelope
            // pass. This is also what keeps a retried literal join at its
            // least fixed point instead of erasing it to a nominal.
            *changed |= kind.binding(&accumulator, &name) != before;
        }
        accumulator
    }

    /// `retry_binding_accepted?`: Dynamic anywhere in the edge type can be
    /// any value and is covered only by an accumulated Dynamic member;
    /// otherwise the port uses the static subtype relation as its acceptance
    /// approximation (the gradual `Acceptance` lattice is not yet ported).
    fn retry_binding_accepted(&self, current: TypeId, post: TypeId) -> bool {
        // A post carrying Dynamic anywhere could be any value; only a
        // current union member that is itself Dynamic covers it. In
        // particular `Array[Integer]` does NOT accept `Array[untyped]`
        // here even though the gradual outer relation accepts that way —
        // keeping it would claim the elements were still integers.
        if self.carries_dynamic(post) {
            return union_members(self.interner, current)
                .iter()
                .any(|&member| matches!(self.interner.get(member), Type::Dynamic(_)));
        }
        self.gradual_accepts(current, post)
    }

    /// The yes half of the reference's gradual `Acceptance` relation, in the
    /// fragment retry widening needs. Dynamic is gradual in EITHER direction
    /// at a boundary, union-self is existential, union-other is universal,
    /// and nominal/shape type arguments compare covariantly. This is what
    /// lets `Array[1 | Dynamic]` accept a later `Array[1 | Dynamic | 2]`
    /// without forcing the second, shape-erasing envelope pass.
    fn gradual_accepts(&self, formal: TypeId, actual: TypeId) -> bool {
        if formal == actual
            || matches!(self.interner.get(actual), Type::Bottom | Type::Dynamic(_))
            || matches!(self.interner.get(formal), Type::Top | Type::Dynamic(_))
            || subtype(self.interner, actual, formal).certainty == Certainty::Yes
        {
            return true;
        }
        if let Type::Union(members) = self.interner.get(actual).clone() {
            return members
                .iter()
                .all(|&member| self.gradual_accepts(formal, member));
        }
        if let Type::Union(members) = self.interner.get(formal).clone() {
            return members
                .iter()
                .any(|&member| self.gradual_accepts(member, actual));
        }
        match (self.interner.get(formal).clone(), self.interner.get(actual).clone()) {
            (
                Type::Nominal {
                    class: formal_class,
                    args: formal_args,
                },
                Type::Nominal {
                    class: actual_class,
                    args: actual_args,
                },
            ) if formal_class == actual_class => {
                if formal_args.is_empty() {
                    return true;
                }
                formal_args.len() == actual_args.len()
                    && formal_args
                        .iter()
                        .zip(actual_args.iter())
                        .all(|(&formal_arg, &actual_arg)| self.gradual_accepts(formal_arg, actual_arg))
            }
            (Type::Nominal { class, args }, Type::Tuple(elements))
                if self.typer.index.class_name_for_id(class) == Some("Array") =>
            {
                args.is_empty()
                    || elements
                        .iter()
                        .all(|&element| self.gradual_accepts(args[0], element))
            }
            (Type::Tuple(formal_elements), Type::Tuple(actual_elements)) => {
                formal_elements.len() == actual_elements.len()
                    && formal_elements
                        .iter()
                        .zip(actual_elements.iter())
                        .all(|(&formal_element, &actual_element)| {
                            self.gradual_accepts(formal_element, actual_element)
                        })
            }
            _ => false,
        }
    }

    fn carries_dynamic(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Dynamic(_) => true,
            Type::Union(members) => members.iter().any(|&member| self.carries_dynamic(member)),
            Type::Nominal { args, .. } => args.iter().any(|&arg| self.carries_dynamic(arg)),
            Type::Tuple(elements) => elements
                .iter()
                .any(|&element| self.carries_dynamic(element)),
            Type::HashShape(members, _) => members
                .iter()
                .any(|member| self.carries_dynamic(member.value)),
            Type::Difference { base, .. } | Type::Refined { base, .. } => {
                self.carries_dynamic(*base)
            }
            _ => false,
        }
    }

    /// `retry_widened_type` (statement_evaluator.rb:3411). A local introduced
    /// only inside a retrying arm is nil on the first entry; an ivar's first
    /// value is unknown and therefore takes the rebind alone.
    fn retry_widened_type(
        &mut self,
        current: Option<TypeId>,
        post: TypeId,
        kind: RetryKind,
        envelope: bool,
    ) -> TypeId {
        let rebind = if envelope {
            self.nominal_envelope_for(post)
        } else {
            post
        };
        let Some(current) = current else {
            return if matches!(kind, RetryKind::Ivar) {
                rebind
            } else {
                combinator_union(self.interner, self.interner.nil(), rebind)
            };
        };
        let joined = combinator_union(self.interner, current, rebind);
        if envelope {
            self.nominal_envelope_for(joined)
        } else {
            joined
        }
    }

    /// `nominal_envelope_for` (statement_evaluator.rb:3427): constants widen
    /// to their class nominal except nil/true/false, and literal collection
    /// carriers erase through the shared mutation widening. Union members are
    /// widened individually.
    fn nominal_envelope_for(&mut self, ty: TypeId) -> TypeId {
        let members = union_members(self.interner, ty);
        let mut out = self.interner.bottom();
        for member in members {
            let widened = self.nominal_envelope_member(member);
            out = combinator_union(self.interner, out, widened);
        }
        out
    }

    fn nominal_envelope_member(&mut self, member: TypeId) -> TypeId {
        match self.interner.get(member).clone() {
            Type::Constant(scalar) => {
                let class_name = match scalar {
                    Scalar::Nil | Scalar::Bool(_) => return member,
                    Scalar::Int(_) | Scalar::BigInt(_) => "Integer",
                    Scalar::Str(_) | Scalar::BrokenStr(_) => "String",
                    Scalar::Sym(_) => "Symbol",
                    Scalar::Float(_) => "Float",
                    Scalar::Range(_) => "Range",
                    Scalar::Regexp(_) => "Regexp",
                    Scalar::Opaque(o) => o.class,
                };
                self.typer.nominal_or_untyped(class_name, self.interner)
            }
            Type::Tuple(_) | Type::HashShape(_, _) => self
                .typer
                .shape_erased_nominal(self.interner, member)
                .unwrap_or(member),
            _ => member,
        }
    }

    /// `eval_begin_ensure` + `eval_ensure` (statement_evaluator.rb:2819/:3474).
    /// The widened pass is the recorded one because exception-state reads in
    /// the clause may observe a raise path; the scope returned to the code
    /// after the begin is always the plain exit-scope pass — that code runs
    /// only when the begin and its ensure completed normally.
    #[allow(clippy::too_many_arguments)]
    fn eval_begin_ensure(
        &mut self,
        main_body: &[NodeId],
        body: &[NodeId],
        ensure_body: &[NodeId],
        has_else: bool,
        clauses: &[rigor_parse::RescueClause],
        exit_scope: &Scope,
        marks: (Option<usize>, Option<usize>),
    ) -> Scope {
        self.carry_jumps_through_ensure(ensure_body, marks);

        let mut sources = main_body.to_vec();
        if has_else {
            sources.extend(
                begin_else_body(body, main_body, ensure_body, clauses)
                    .iter()
                    .copied(),
            );
        }
        for clause in clauses {
            sources.extend(clause.exceptions.iter().copied());
            sources.extend(clause.body.iter().copied());
        }
        let mut writes = exception_flow::clause_writes(self.ast, &sources);
        // The reference census walks each whole RescueNode, whose `=>`
        // target is a write node (`rescue => e` writes `e`). The lowered
        // clause keeps the target as metadata rather than a node, so count
        // the local/ivar reference writes here — a name the ensure mentions
        // then widens exactly as the reference widens it.
        for clause in clauses {
            if let Some(name) = &clause.bound_name {
                writes.count_write(name);
            }
            if let rigor_parse::RescueReference::Ivar(name) = &clause.reference {
                writes.count_write(name);
            }
        }
        writes.finish();
        let widened = exception_flow::widen_clause_entry(
            self.ast,
            exit_scope,
            Some(&writes),
            ensure_body,
            self.interner,
        );
        if let Some(widened) = widened {
            // Populate the per-node table from the widened entry, then run
            // the plain continuation pass without overwriting those entries.
            self.eval_ensure_body(ensure_body, &widened);
            self.evaluate_ensure_unrecorded(ensure_body, exit_scope).1
        } else {
            self.eval_ensure_body(ensure_body, exit_scope).1
        }
    }

    fn evaluate_ensure_unrecorded(&mut self, body: &[NodeId], scope: &Scope) -> (TypeId, Scope) {
        let previous = self.record_scopes;
        self.record_scopes = false;
        let result = self.eval_ensure_body(body, scope);
        self.record_scopes = previous;
        result
    }

    /// The `EnsureNode` handler proper: error info and last status are
    /// forgotten on entry, a bound `$_` enters as untyped, and each is
    /// restored on the fall-through exit under the reference's rules.
    fn eval_ensure_body(&mut self, body: &[NodeId], scope: &Scope) -> (TypeId, Scope) {
        let mut entry = scope.forget_error_info().forget_last_status();
        let line = scope.global("$_");
        if line.is_some() {
            entry = entry.untyped_last_line(self.interner);
        }
        let (ty, after) = self.eval_statements(body, &entry);
        let mut after = after;
        if let Some(line_type) = line {
            let keeps_line = after
                .global("$_")
                .is_some_and(|ty| exception_flow::is_untyped(self.interner, ty))
                && !self.typer.scan_last_line_setters(self.ast, body);
            if keeps_line {
                after = after.with_global("$_", line_type);
            }
        }
        let mut restored = exception_flow::restore_error_info(&after, scope);
        if let Some(status) = scope.global("$?") {
            restored = restored.with_global("$?", status);
        }
        (ty, restored)
    }

    /// `carry_jumps_through_ensure`: a next/break recorded inside a begin
    /// leaves only after the ensure has run, so each collected jump scope is
    /// carried through the clause without overwriting the fall-through's
    /// per-node records.
    fn carry_jumps_through_ensure(
        &mut self,
        ensure_body: &[NodeId],
        marks: (Option<usize>, Option<usize>),
    ) {
        if let Some(mark) = marks.0 {
            self.carry_one_sink_through_ensure(ensure_body, mark, true);
        }
        if let Some(mark) = marks.1 {
            self.carry_one_sink_through_ensure(ensure_body, mark, false);
        }
    }

    fn carry_one_sink_through_ensure(&mut self, ensure_body: &[NodeId], mark: usize, next: bool) {
        let len = if next {
            self.next_scope_sink.as_ref().map(Vec::len).unwrap_or(0)
        } else {
            self.break_scope_sink.as_ref().map(Vec::len).unwrap_or(0)
        };
        for index in mark..len {
            let (jump, jump_scope) = if next {
                self.next_scope_sink.as_ref().unwrap()[index].clone()
            } else {
                self.break_scope_sink.as_ref().unwrap()[index].clone()
            };
            let (_, after) = self.evaluate_ensure_unrecorded(ensure_body, &jump_scope);
            if next {
                if let Some(sink) = &mut self.next_scope_sink {
                    sink[index] = (jump, after);
                }
            } else if let Some(sink) = &mut self.break_scope_sink {
                sink[index] = (jump, after);
            }
        }
    }

    /// `eval_rescue_modifier` (statement_evaluator.rb:4977) — the fallback
    /// enters from `ClauseContentFloor.enter(scope, expr).at_raise_edge` over
    /// the expression's collector, with the two-recording split.
    fn eval_rescue_modifier(
        &mut self,
        node: NodeId,
        body: &[NodeId],
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let fallback_span = self.ast.rescue_modifier_fallback(node);
        let mut expression = Vec::new();
        let mut fallback = Vec::new();
        for &child in body {
            let span = self.ast.get(child).span();
            if fallback_span.is_some_and(|fallback| fallback.0 <= span.0 && span.1 <= fallback.1) {
                fallback.push(child);
            } else {
                expression.push(child);
            }
        }
        let marks = self.sink_positions();
        let threaded = expression.len() != 1
            || self.has_operand_effect(expression[0])
            || !modifier_literal(self.ast, fallback.first().copied());
        let (expression_type, after_expression, entry, plain) = if threaded {
            let collector = Rc::new(RefCell::new(crate::raise_sources::collector(
                self.ast,
                &expression,
                scope,
            )));
            let (ty, after) = self.with_raise_frame(None, Some(&collector), |evaluator| {
                evaluator.eval_statements(&expression, scope)
            });
            collector.borrow_mut().push(&after);
            let floored_scope = crate::clause_content_floor::enter(
                self.ast,
                self.typer,
                self.interner,
                &self.indexed,
                &self.callee_floors,
                scope,
                &expression,
            );
            let (plain, entry) = {
                let collector = collector.borrow();
                crate::scope::raised_entries(
                    &floored_scope,
                    Some(&collector),
                    false,
                    Some(self.typer),
                    self.interner,
                )
            };
            (ty, after, entry, plain)
        } else {
            let (ty, after) = self.eval_statements(&expression, scope);
            let floored_scope = crate::clause_content_floor::enter(
                self.ast,
                self.typer,
                self.interner,
                &self.indexed,
                &self.callee_floors,
                scope,
                &expression,
            );
            (ty, after, floored_scope, None)
        };
        let standard_error = self
            .typer
            .nominal_or_untyped("StandardError", self.interner);
        let arm_entry = self.error_info_entry(&entry, standard_error, &fallback, None);
        let (fallback_type, after_rescue) = if let Some(plain) = plain.as_ref() {
            if self.widen_clauses || !self.record_scopes {
                self.eval_statements(&fallback, &arm_entry)
            } else {
                let plain_arm = self.error_info_entry(plain, standard_error, &fallback, None);
                let saved_next = self.next_scope_sink.take();
                let saved_break = self.break_scope_sink.take();
                let saved_break_value = self.break_value_sink.take();
                let saved_frames = std::mem::take(&mut self.raise_frames);
                let _ = self.eval_statements(&fallback, &plain_arm);
                self.next_scope_sink = saved_next;
                self.break_scope_sink = saved_break;
                self.break_value_sink = saved_break_value;
                self.raise_frames = saved_frames;
                let previous = self.record_scopes;
                self.record_scopes = false;
                let result = self.eval_statements(&fallback, &arm_entry);
                self.record_scopes = previous;
                result
            }
        } else {
            self.eval_statements(&fallback, &arm_entry)
        };
        let after = if exits::branch_unconditionally_exits_body(self.ast, &fallback) {
            after_expression.clone()
        } else {
            after_expression.join_with_nil_injection(&after_rescue, self.interner)
        };
        let _ = (expression_type, fallback_type);
        let ty = self.interner.untyped();
        self.restore_error_info_in_sinks_since(scope, marks);
        (ty, exception_flow::restore_error_info(&after, scope))
    }

    /// `eval_next` / `eval_break` (statement_evaluator.rb:9562/:9594), reduced
    /// to the sinks loop evaluation installs in S7. A jump's own flow value is
    /// Bot and its downstream scope is unchanged; the escaping value/scope is
    /// visible only to the construct collecting it.
    fn eval_jump(
        &mut self,
        node: NodeId,
        kind: JumpKind,
        args: &[NodeId],
        scope: &Scope,
    ) -> (TypeId, Scope) {
        match kind {
            JumpKind::Next => {
                if self.next_scope_sink.is_some() {
                    let jump_scope = self.jump_scope(args, scope);
                    if let Some(sink) = &mut self.next_scope_sink {
                        sink.push((node, jump_scope));
                    }
                }
            }
            JumpKind::Break => {
                let collect_scope = self.break_scope_sink.is_some();
                let collect_value = self.break_value_sink.is_some();
                let jump_scope = collect_scope.then(|| self.jump_scope(args, scope));
                let value = collect_value.then(|| self.jump_value_type(args, scope));
                if let Some(scope) = jump_scope {
                    if let Some(sink) = &mut self.break_scope_sink {
                        sink.push((node, scope));
                    }
                }
                if let Some(value) = value {
                    if let Some(sink) = &mut self.break_value_sink {
                        sink.push((node, value));
                    }
                }
            }
            // `redo` affects the loop-pass entry rule; it has no value or
            // continuation sink of its own. `retry` is S9's exception edge.
            JumpKind::Redo | JumpKind::Retry => {}
        }
        (self.interner.bottom(), scope.clone())
    }

    /// `jump_scope` (:9571): thread the jump arguments without recording their
    /// interior scopes, then discard that continuation for straight-line flow.
    fn jump_scope(&mut self, args: &[NodeId], scope: &Scope) -> Scope {
        args.iter().fold(scope.clone(), |acc, &arg| {
            self.evaluate_unrecorded(arg, &acc).1
        })
    }

    /// `jump_value_type` (:9621). Each argument is typed independently under
    /// the jump's entry scope; a multi-value jump packs a Tuple.
    fn jump_value_type(&mut self, args: &[NodeId], scope: &Scope) -> TypeId {
        match args {
            [] => self.interner.nil(),
            [one] => self.evaluate_unrecorded(*one, scope).0,
            many => {
                let values: Vec<TypeId> = many
                    .iter()
                    .map(|&arg| self.evaluate_unrecorded(arg, scope).0)
                    .collect();
                self.interner.intern(Type::Tuple(values))
            }
        }
    }

    /// Evaluate with `on_enter` suppressed. This is a dynamic flag rather than
    /// a separate evaluator object, but it has the same contract: nested
    /// evaluation does not overwrite the scopes the recorded pass owns.
    fn evaluate_unrecorded(&mut self, node: NodeId, scope: &Scope) -> (TypeId, Scope) {
        let previous = self.record_scopes;
        self.record_scopes = false;
        let result = self.evaluate(node, scope);
        self.record_scopes = previous;
        result
    }

    /// `loop_jumps` (:3749): the `next`/`break` sets and `redo` bit for jumps
    /// targeting this loop body. Nested loops, lambda/block bodies, defs and
    /// class bodies retarget jumps and are boundaries of the scan.
    fn loop_jumps(&self, body: &[NodeId]) -> LoopJumps {
        let mut nexts = HashSet::new();
        let mut breaks = HashSet::new();
        let mut redoes = false;
        for &stmt in body {
            collect_targeting_jumps(self.ast, stmt, &mut nexts, &mut breaks, &mut redoes);
        }
        LoopJumps {
            nexts: (!nexts.is_empty()).then_some(nexts),
            breaks: (!breaks.is_empty()).then_some(breaks),
            redoes,
        }
    }

    /// `BlockCallTiming.kernel_loop?` on the lowered receiver: receiverless,
    /// `self.`, `Kernel.` or `::Kernel.`.
    fn kernel_loop_receiver(&self, receiver: Option<NodeId>) -> bool {
        kernel_loop_receiver_node(self.ast, receiver)
    }

    /// The `Kernel#loop` block seam. The reference does NOT classify this
    /// receiverless/private-Kernel call as `:non_escaping`, so ADR-56's
    /// write-back fixpoint does not run for it: captured rebinds are floored
    /// as an unknown block capture. What this seam still owns for S7 is the
    /// invocation itself — parameter entry, `next` exits, `break` values and
    /// the stop-iteration-aware loop value — plus an explicit defer for the
    /// block/content machinery that remains outside this slice.
    #[allow(clippy::too_many_arguments)]
    fn eval_kernel_loop(
        &mut self,
        node: NodeId,
        receiver: Option<NodeId>,
        block_body: &[NodeId],
        block_locals: &[String],
        block_params: &[(String, rigor_parse::BlockParamKind)],
        block_param_clause: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let mut post_operands = scope.clone();
        if let Some(receiver) = receiver {
            post_operands = self.evaluate(receiver, &post_operands).1;
        }

        // `MatchRebinding.block_entry` / `LastLine.block_entry`
        // (statement_evaluator.rb:9108): a block shares the frame's
        // special-variable slot, so a body that may rebind the match
        // globals or set `$_` — or a frame that made a closure which may,
        // or a call that may set the line — enters with them forgotten.
        let mut entry = if MATCH_FRAME_SWITCH_DEFAULT {
            crate::match_rebinding::block_entry(
                self.ast,
                node,
                post_operands.clone(),
                post_operands.match_frame(),
                self.typer,
                self.interner,
            )
        } else {
            post_operands.clone()
        };
        if block_param_clause {
            // Optional defaults are evaluated by the callee on every
            // iteration; that binder is S12 machinery. Keep every parameter
            // gradual rather than inventing nil for those slots.
            self.defer(node, DeferredKind::ScopeBarriers);
        }
        for (name, kind) in block_params {
            use rigor_parse::BlockParamKind as K;
            let untyped = self.interner.untyped();
            let ty = match kind {
                // `Kernel#loop`'s block parameter type is the dispatcher's
                // untyped answer, not nil: the oracle keeps `loop { |x| x }`
                // Dynamic even though CRuby happens to pass no argument.
                K::Rest => self
                    .typer
                    .nominal_args(self.interner, "Array", vec![untyped])
                    .unwrap_or(untyped),
                K::Local => continue,
                K::SelfArg
                | K::SelfOpt
                | K::DestructuredSelfArg
                | K::RequiredArg
                | K::OptionalArg
                | K::PostArg
                | K::Other
                | K::ImplicitRest
                | K::Keyword
                | K::KwRest
                | K::Block => untyped,
            };
            entry = entry.with_local(name, ty);
        }

        let jumps = self.loop_jumps(block_body);
        let (_, _invocation_exit, _break_scopes, break_values) =
            self.loop_iteration(block_body, &entry, &jumps, true, false);

        // `record_closure_escape_if_any` + `drop_captured_narrowing` for the
        // reference's `:unknown` classification. Only outer locals already
        // bound at the call are captures; `block_locals` (including a local
        // first written in the block) never leak into the continuation.
        let mut continuation = post_operands.clone();
        let captured = captured_block_rebind_names(self.ast, block_body, &post_operands, block_locals);
        let untyped = self.interner.untyped();
        let content_mutated = content_mutated_locals_in(self.ast, block_body);
        let mut content_captures: Vec<String> = content_mutated
            .iter()
            .filter(|name| {
                !block_locals.iter().any(|shadow| shadow == *name)
                    && post_operands.local(name).is_some()
            })
            .cloned()
            .collect();
        content_captures.sort();
        content_captures.dedup();
        // Issue #4098 — a `Kernel#loop` that reaches the real `loop` runs its
        // block again after each pass, so body reads see the join of the
        // pre-loop binding and a pass's exit. The fixpoint only re-records
        // the body scopes; the continuation keeps the `:unknown` floor.
        if self.reaches_kernel_loop(node, receiver, &post_operands) && !captured.is_empty() {
            self.kernel_loop_fixpoint(
                &entry,
                block_body,
                &captured,
                &content_captures,
                &jumps,
                &post_operands,
            );
        }
        for name in &captured {
            continuation = self.bind_capture(&continuation, name, untyped);
        }
        if !content_captures.is_empty() {
            self.defer(node, DeferredKind::ContentJoin);
            for name in &content_captures {
                continuation = continuation.with_local(name, untyped);
            }
        }

        // `self.loop` is syntactically in the reference's Kernel spelling,
        // but receiver dispatch does not prove the private-Kernel `bot`
        // declaration there. The oracle therefore keeps the unknown
        // completion arm even for a parameterless StopIteration-free body
        // (`self.loop { break 2 }` is `2 | Dynamic[top]`), unlike the
        // receiverless/`Kernel.`/`::Kernel.` spellings.
        let explicit_self = receiver.is_some_and(|id| matches!(self.ast.get(id), Node::SelfExpr { .. }));
        let base = if explicit_self || self.kernel_loop_may_complete(block_body, block_param_clause) {
            self.interner.untyped()
        } else {
            self.interner.bottom()
        };
        let ty = break_values
            .into_iter()
            .fold(base, |acc, value| combinator_union(self.interner, acc, value));
        (ty, continuation)
    }

    /// `BlockCallTiming.loop_may_complete?`: the declared `bot` holds only
    /// for a parameterless body that provably cannot raise StopIteration.
    /// The scan mirrors the reference's whitelist on the lowered shapes.
    fn kernel_loop_may_complete(&self, body: &[NodeId], block_param_clause: bool) -> bool {
        block_param_clause
            || body
                .iter()
                .any(|&stmt| may_raise_stop_iteration(self.ast, stmt))
    }

    /// `BlockCallTiming.reaches_kernel_loop?` (upstream #2925): the call is
    /// spelled to reach the private `Kernel#loop`, the project defines no
    /// `loop` of its own (any def, macro, refinement or `pre_eval:` patch),
    /// and no project signature declares `loop` on the receiver's class with
    /// an owner outside the core roots. A project `loop` keeps one-pass.
    fn reaches_kernel_loop(
        &mut self,
        node: NodeId,
        receiver: Option<NodeId>,
        scope: &Scope,
    ) -> bool {
        if !self.kernel_loop_receiver(receiver) {
            return false;
        }
        if self.typer.project_defines_anywhere("loop") {
            return false;
        }
        if self.typer.source.project_method_name_any("loop") {
            return false;
        }
        let recv_ty = match receiver {
            Some(r) => match self.ast.get(r) {
                Node::SelfExpr { .. } => scope.self_type(),
                Node::ConstantRead { name, .. }
                    if name.trim_start_matches("::") == "Kernel" =>
                {
                    return true;
                }
                _ => Some(type_of_in_scope(self.ast, self.typer, r, scope, self.interner)),
            },
            None => scope.self_type(),
        };
        let Some(recv_ty) = recv_ty else {
            // The def-body seed carries no `self_type`; the implicit receiver
            // is the enclosing class/module, so ask the project signature for
            // it by lexical prefix (the project-sig veto control).
            let prefix = self
                .typer
                .enclosing_prefix_in(self.ast, self.ast.get(node).span());
            if prefix.is_empty() {
                return true;
            }
            let class_path = prefix.join("::");
            return !self.project_sig_declares_loop_on_class(&class_path, true)
                && !self.project_sig_declares_loop_on_class(&class_path, false);
        };
        !self.project_sig_declares_loop_on(recv_ty)
    }

    fn project_sig_declares_loop_on_class(&self, class_name: &str, singleton: bool) -> bool {
        const ROOTS: &[&str] = &["Object", "Kernel", "BasicObject", "Class", "Module"];
        let index = self.typer.index;
        let class_name = class_name.strip_prefix("::").unwrap_or(class_name);
        if ROOTS.contains(&class_name) {
            return false;
        }
        let project_sig = index.is_project_sig_class(class_name)
            || index.is_qualified_project_sig_class(class_name);
        if !project_sig {
            return false;
        }
        if singleton {
            return index.singleton_declared_own(class_name, "loop");
        }
        if index.instance_declared_own(class_name, "loop") {
            return true;
        }
        index.declaring_ancestor(class_name, "loop").is_some_and(|owner| {
            let owner = owner.strip_prefix("::").unwrap_or(owner);
            !ROOTS.contains(&owner)
                && (index.is_project_sig_class(owner)
                    || index.is_qualified_project_sig_class(owner)
                    || self.typer.source.class_id(owner).is_some())
        })
    }

    fn project_sig_declares_loop_on(&self, ty: TypeId) -> bool {
        let visit = |class_name: String, singleton: bool| -> bool {
            self.project_sig_declares_loop_on_class(&class_name, singleton)
        };
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            match self.interner.get(ty).clone() {
                Type::Nominal { class, .. } => {
                    if let Some(name) = self.typer.index.class_name_for_id(class)
                        .or_else(|| self.typer.source.class_name_for_id(class))
                    {
                        if visit(name.to_string(), false) {
                            return true;
                        }
                    }
                }
                Type::Singleton(class) => {
                    if let Some(name) = self.typer.index.class_name_for_id(class)
                        .or_else(|| self.typer.source.class_name_for_id(class))
                    {
                        if visit(name.to_string(), true) {
                            return true;
                        }
                    }
                }
                Type::Union(members) | Type::Intersection(members) => {
                    stack.extend(members);
                }
                Type::Refined { base, .. } | Type::Difference { base, .. } => stack.push(base),
                _ => {}
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn kernel_loop_fixpoint(
        &mut self,
        base_entry: &Scope,
        block_body: &[NodeId],
        captured: &[String],
        content_captures: &[String],
        jumps: &LoopJumps,
        outer: &Scope,
    ) {
        let local_names: Vec<String> = captured
            .iter()
            .filter(|name| is_local_capture_name(name))
            .cloned()
            .collect();
        let non_local_names: Vec<String> = captured
            .iter()
            .filter(|name| !is_local_capture_name(name))
            .cloned()
            .collect();
        let _settled = if local_names.is_empty() || non_local_names.is_empty() {
            self.kernel_loop_converge_subset(
                base_entry,
                block_body,
                captured,
                content_captures,
                jumps,
                outer,
            )
        } else {
            let mut settled = self.kernel_loop_converge_subset(
                base_entry,
                block_body,
                &local_names,
                content_captures,
                jumps,
                outer,
            );
            let non_locals = self.kernel_loop_converge_subset(
                base_entry,
                block_body,
                &non_local_names,
                content_captures,
                jumps,
                outer,
            );
            settled.extend(non_locals);
            let mut joint: Option<HashMap<String, TypeId>> = None;
            let max_rounds = captured.len() + 2;
            for _ in 0..max_rounds {
                let exits = self.kernel_loop_check_exits(
                    base_entry,
                    block_body,
                    captured,
                    content_captures,
                    jumps,
                    &settled,
                );
                let mut moved = Vec::new();
                for name in captured {
                    let Some(&exit_ty) = exits.get(name) else { continue };
                    let Some(&current) = settled.get(name) else { continue };
                    if joint
                        .as_ref()
                        .is_some_and(|j| j.get(name).copied() == Some(current))
                    {
                        continue;
                    }
                    if combinator_union(self.interner, current, exit_ty) != current {
                        moved.push(name.clone());
                    }
                }
                if moved.is_empty() {
                    break;
                }
                if joint.is_none() {
                    let j = self.kernel_loop_converge_subset(
                        base_entry,
                        block_body,
                        captured,
                        content_captures,
                        jumps,
                        outer,
                    );
                    joint = Some(j);
                }
                let j = joint.as_ref().expect("joint fixpoint computed");
                for name in moved {
                    if let Some(&ty) = j.get(&name) {
                        settled.insert(name, ty);
                    }
                }
            }
            settled
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn kernel_loop_converge_subset(
        &mut self,
        base_entry: &Scope,
        block_body: &[NodeId],
        names: &[String],
        content_captures: &[String],
        jumps: &LoopJumps,
        outer: &Scope,
    ) -> HashMap<String, TypeId> {
        let mut seed = HashMap::new();
        for name in names {
            if let Some(ty) = self.bound_type(outer, name) {
                seed.insert(name.clone(), ty);
            }
        }
        if names.is_empty() || seed.is_empty() {
            return HashMap::new();
        }
        let mut machine = KernelLoopFixpointMachine {
            evaluator: self,
            base_entry: base_entry.clone(),
            block_body: block_body.to_vec(),
            jumps: jumps.clone(),
            names: names.to_vec(),
            content_captures: content_captures.to_vec(),
        };
        body_fixpoint::converge(&mut machine, names, &seed)
    }

    #[allow(clippy::too_many_arguments)]
    fn kernel_loop_check_exits(
        &mut self,
        base_entry: &Scope,
        block_body: &[NodeId],
        names: &[String],
        content_captures: &[String],
        jumps: &LoopJumps,
        bindings: &HashMap<String, TypeId>,
    ) -> HashMap<String, TypeId> {
        let mut machine = KernelLoopFixpointMachine {
            evaluator: self,
            base_entry: base_entry.clone(),
            block_body: block_body.to_vec(),
            jumps: jumps.clone(),
            names: names.to_vec(),
            content_captures: content_captures.to_vec(),
        };
        body_fixpoint::FixpointMachine::evaluate_body(&mut machine, bindings)
    }

    /// Dispatch the lowered loop forms. `while`/`until` share `eval_loop`;
    /// `for` is the reference's separate non-fixpoint continuation.
    #[allow(clippy::too_many_arguments)]
    fn eval_loop_node(
        &mut self,
        node: NodeId,
        predicate: Option<NodeId>,
        body: &[NodeId],
        index: &[(String, Span)],
        index_target: Option<&MultiTarget>,
        index_writes: &rigor_parse::IndexWrites,
        kind: LoopKind,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        match kind {
            LoopKind::While { .. } | LoopKind::Until { .. } => {
                let Some(predicate) = predicate else {
                    self.defer(node, DeferredKind::ControlFlowEdges);
                    let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                    return (ty, scope.with_declined());
                };
                self.eval_while_until(node, predicate, body, kind, scope)
            }
            LoopKind::For => {
                let Some(collection) = predicate else {
                    self.defer(node, DeferredKind::ControlFlowEdges);
                    let ty = type_of_in_scope(self.ast, self.typer, node, scope, self.interner);
                    return (ty, scope.with_declined());
                };
                self.eval_for(node, collection, body, index, index_target, index_writes, scope)
            }
        }
    }

    /// `eval_loop` (:3524) for `while`/`until`, without the receiver-content
    /// writeback owned by S11c. The single pass still contributes everything
    /// the shadow evaluator already models; the fixpoint overlays only the
    /// rebound bindings it corrects.
    fn eval_while_until(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let pre_loop = self.loop_entry_scope(node, body, scope);
        let post_pred = self.loop_predicate_scope(node, predicate, body, &pre_loop);
        if body.is_empty() {
            return (
                self.interner.nil(),
                self.narrow_loop_exit_edge(node, predicate, body, kind, &post_pred),
            );
        }

        let jumps = self.loop_jumps(body);
        let content_mutated = content_mutated_locals_in(self.ast, body);
        let (body_scope, first_breaks, first_values) = self.single_pass(
            node,
            predicate,
            body,
            kind,
            &post_pred,
            &pre_loop,
            &jumps,
            &content_mutated,
        );
        let base_scope = post_pred.join_with_nil_injection(&body_scope, self.interner);
        let (names, body_first) = self.loop_rebound_names(body, &post_pred);

        if names.is_empty() {
            let sites = crate::loop_store_sites::scan(self.ast, body);
            let fast = self.loop_content_writeback(
                body,
                base_scope,
                Some(&post_pred),
                None,
                &sites.stores,
                &HashMap::new(),
            );
            return (
                self.loop_value(node, predicate, kind, first_values),
                self.loop_exit(node, predicate, body, kind, &post_pred, &fast),
            );
        }

        let (mut post_loop, values, arms) = self.converged_loop_scope(
            node,
            predicate,
            body,
            kind,
            &post_pred,
            &pre_loop,
            &base_scope,
            &names,
            &body_first,
            &jumps,
            &content_mutated,
        );
        if matches!(
            kind,
            LoopKind::While {
                begin_modifier: true
            } | LoopKind::Until {
                begin_modifier: true
            }
        ) {
            post_loop = self.join_break_scopes(&post_loop, &first_breaks, &names);
        }
        let endless_names: Vec<String> = names
            .iter()
            .filter(|name| !body_first.contains(*name))
            .cloned()
            .collect();
        post_loop = self.endless_loop_exit(node, post_loop, &arms, &endless_names);
        post_loop = self.loop_exit(node, predicate, body, kind, &post_pred, &post_loop);
        let mut all_values = first_values;
        all_values.extend(values);
        (self.loop_value(node, predicate, kind, all_values), post_loop)
    }

    /// `loop_entry_scope` (:3604): the scope before the loop, after the
    /// LastLine forget. The guard-forgetting side table is not ported.
    fn loop_entry_scope(&mut self, node: NodeId, body: &[NodeId], scope: &Scope) -> Scope {
        if MATCH_FRAME_SWITCH_DEFAULT {
            crate::match_rebinding::forget_if_set(self.ast, scope.clone(), &[body])
        } else {
            if scope.global("$_").is_some() {
                self.defer(node, DeferredKind::ForgetLastLineFirst);
            }
            scope.clone()
        }
    }

    /// `loop_predicate_scope` (:3613) plus `widen_predicate_pins`.
    fn loop_predicate_scope(
        &mut self,
        _node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        pre_loop: &Scope,
    ) -> Scope {
        let (_, post_pred) = self.evaluate(predicate, pre_loop);
        self.widen_predicate_pins(predicate, body, post_pred)
    }

    /// `widen_predicate_pins` (:3641): a predicate write whose later evaluation
    /// can differ because it reads itself or a body-written variable loses its
    /// value pin before the loop passes begin.
    fn widen_predicate_pins(&mut self, predicate: NodeId, body: &[NodeId], post_pred: Scope) -> Scope {
        let written = written_variables(self.ast, predicate);
        if written.is_empty() {
            return post_pred;
        }
        let reads = read_variables_in(self.ast, predicate);
        let mut body_writes = HashSet::new();
        for &stmt in body {
            body_writes.extend(written_variables(self.ast, stmt));
        }
        let reads_body_written = reads.iter().any(|name| body_writes.contains(name));
        let varying: HashSet<String> = if reads_body_written {
            written
        } else {
            written.intersection(&reads).cloned().collect()
        };

        varying.iter().fold(post_pred, |acc, name| {
            let Some(current) = self.bound_type(&acc, name) else {
                return acc;
            };
            let widened = self.typer.widen_value_pinned(current, self.interner);
            if widened == current {
                acc
            } else {
                self.bind_capture(&acc, name, widened)
            }
        })
    }

    /// `single_pass` (:3652). A body a `redo` targets outside a post-condition
    /// loop enters once from the post-predicate scope; every other pass enters
    /// on the predicate's loop-entry edge (a post-condition loop joins the
    /// pre-loop scope in `post_condition_entry`).
    #[allow(clippy::too_many_arguments)]
    fn single_pass(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        post_pred: &Scope,
        pre_loop: &Scope,
        jumps: &LoopJumps,
        content_mutated: &HashSet<String>,
    ) -> (Scope, Vec<Scope>, Vec<TypeId>) {
        let begin_modifier = matches!(
            kind,
            LoopKind::While {
                begin_modifier: true
            } | LoopKind::Until {
                begin_modifier: true
            }
        );
        let entry = if jumps.redoes && !begin_modifier {
            post_pred.clone()
        } else {
            self.loop_pass_entry(
                node,
                predicate,
                kind,
                body,
                post_pred,
                pre_loop,
                &HashMap::new(),
                &HashSet::new(),
                jumps,
                content_mutated,
            )
        };
        let (_, iteration_exit, breaks, values) =
            self.loop_iteration(body, &entry, jumps, true, true);
        (iteration_exit, breaks, values)
    }

    /// `loop_iteration` (:3768): evaluate the body once, join every targeting
    /// `next` scope into the iteration exit with nil injection, and return the
    /// targeting break scopes/values beside it.
    fn loop_iteration(
        &mut self,
        body: &[NodeId],
        entry: &Scope,
        jumps: &LoopJumps,
        recorded: bool,
        nil_inject_next: bool,
    ) -> (TypeId, Scope, Vec<Scope>, Vec<TypeId>) {
        let previous_record = self.record_scopes;
        let previous_store_sites = self.store_sites.clone();
        if !recorded {
            self.record_scopes = false;
            self.store_sites = None;
        }
        let previous_next = std::mem::replace(
            &mut self.next_scope_sink,
            jumps.nexts.as_ref().map(|_| Vec::new()),
        );
        let collect_breaks = jumps.breaks.is_some();
        let previous_break_scopes = if collect_breaks {
            Some(self.break_scope_sink.replace(Vec::new()))
        } else {
            None
        };
        let previous_break_values = if collect_breaks {
            Some(self.break_value_sink.replace(Vec::new()))
        } else {
            None
        };

        let (tail_type, mut exit_scope) = {
            self.iterated_depth += 1;
            let walked = self.eval_statements(body, entry);
            self.iterated_depth -= 1;
            walked
        };

        let next_entries = self.next_scope_sink.take().unwrap_or_default();
        self.next_scope_sink = previous_next;
        let (break_entries, value_entries) = if collect_breaks {
            let scopes = self.break_scope_sink.take().unwrap_or_default();
            let values = self.break_value_sink.take().unwrap_or_default();
            if let Some(previous) = previous_break_scopes {
                self.break_scope_sink = previous;
            }
            if let Some(previous) = previous_break_values {
                self.break_value_sink = previous;
            }
            (scopes, values)
        } else {
            (Vec::new(), Vec::new())
        };
        self.record_scopes = previous_record;
        self.store_sites = previous_store_sites;

        let breaks = jump_entries_scoped(self.ast, break_entries, jumps.breaks.as_ref());
        let values = jump_entries_typed(self.ast, value_entries, jumps.breaks.as_ref());
        if let Some(targets) = jumps.nexts.as_ref() {
            for (jump, next_scope) in next_entries {
                if targets.contains(&jump) {
                    exit_scope = if nil_inject_next {
                        exit_scope.join_with_nil_injection(&next_scope, self.interner)
                    } else {
                        exit_scope.join(&next_scope, self.interner)
                    };
                }
            }
        }
        (tail_type, exit_scope, breaks, values)
    }

    /// `converged_loop_scope` (:3659): overlay the capped rebind fixpoint on
    /// the single-pass join, then recover the converged pass's break arms.
    #[allow(clippy::too_many_arguments)]
    fn converged_loop_scope(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        post_pred: &Scope,
        pre_loop: &Scope,
        base_scope: &Scope,
        names: &[String],
        body_first: &HashSet<String>,
        jumps: &LoopJumps,
        content_mutated: &HashSet<String>,
    ) -> (Scope, Vec<TypeId>, Vec<Scope>) {
        let sites = crate::loop_store_sites::scan(self.ast, body);
        let site_pass = if sites.has_assigned() {
            Some(crate::loop_store_sites::Pass::new(&sites, self.store_sites.as_ref()))
        } else {
            None
        };
        let (converged, mut break_pass, site_pass) = self.loop_rebind_fixpoint(
            node,
            predicate,
            body,
            kind,
            post_pred,
            pre_loop,
            names,
            body_first,
            jumps,
            content_mutated,
            site_pass,
        );
        // `record_converged_loop_body` (:3917): the pass the scope table keeps
        // is one run from the converged assumptions, not the fixpoint's last
        // intermediate/capped pass. It also refreshes the break-pass record,
        // exactly as the reference's shared mutable record does.
        let converged_entry_bindings: HashMap<String, TypeId> = converged
            .iter()
            .filter(|(name, _)| !body_first.contains(*name))
            .map(|(name, ty)| (name.clone(), *ty))
            .collect();
        let entry = self.loop_pass_entry(
            node,
            predicate,
            kind,
            body,
            post_pred,
            pre_loop,
            &converged,
            body_first,
            jumps,
            content_mutated,
        );
        // The display re-record pass is given no store-site table: the check
        // and display paths must type a store from the same fixpoint pass.
        let previous_store_sites = self.store_sites.take();
        let (_, recorded_body, record_breaks, record_values) =
            self.loop_iteration(body, &entry, jumps, true, true);
        self.store_sites = previous_store_sites;
        if jumps.breaks.is_some() {
            break_pass.entry = Some(converged_entry_bindings);
            break_pass.arms = record_breaks;
            break_pass.values = record_values;
        }
        let mut post_loop = base_scope.clone();
        for (name, ty) in &converged {
            post_loop = self.bind_capture(&post_loop, name, *ty);
            // `bind_capture` is a `with_local`, which deliberately clears the
            // name's poison for a fresh exact write. The converged binding is
            // not that: it was derived inside passes whose own evidence may
            // be poisoned, so the per-local mark the converged record pass
            // carries rides the overlay (`x = y` under a poisoned `y` keeps
            // `x` unverifiable past the loop — the leniency the oracle shows
            // on the unknown-class conjunct chain).
            if recorded_body.local_declined(name) {
                post_loop = post_loop.with_declined_local(name);
            }
        }
        let mut site_pass = site_pass;
        let site_scopes = self.loop_argument_scopes(
            &sites,
            site_pass.as_mut(),
            &post_loop,
            &converged,
        );
        post_loop = self.loop_content_writeback(
            body,
            post_loop,
            Some(post_pred),
            Some(names),
            &sites.stores,
            &site_scopes,
        );
        let (arms, values) = self.loop_break_arms(
            node,
            predicate,
            body,
            kind,
            post_pred,
            pre_loop,
            &converged,
            body_first,
            jumps,
            content_mutated,
            &break_pass,
        );
        (
            self.join_break_scopes(&post_loop, &arms, names),
            values,
            arms,
        )
    }

    /// `loop_rebind_fixpoint` (:3928): seed pre-existing names from the
    /// post-predicate scope and body-first names with nil, then run the shared
    /// capped BodyFixpoint port.
    #[allow(clippy::too_many_arguments)]
    fn loop_rebind_fixpoint(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        post_pred: &Scope,
        pre_loop: &Scope,
        names: &[String],
        body_first: &HashSet<String>,
        jumps: &LoopJumps,
        content_mutated: &HashSet<String>,
        site_pass: Option<crate::loop_store_sites::Pass>,
    ) -> (HashMap<String, TypeId>, BreakPass, Option<crate::loop_store_sites::Pass>) {
        let nil = self.interner.nil();
        let seed: HashMap<String, TypeId> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    self.bound_type(post_pred, name).unwrap_or(nil),
                )
            })
            .collect();
        let mut machine = LoopFixpointMachine {
            evaluator: self,
            node,
            predicate,
            body: body.to_vec(),
            kind,
            post_pred: post_pred.clone(),
            pre_loop: pre_loop.clone(),
            names: names.to_vec(),
            body_first: body_first.clone(),
            jumps: jumps.clone(),
            content_mutated: content_mutated.clone(),
            break_pass: BreakPass::default(),
            site_pass,
        };
        let result = body_fixpoint::converge(&mut machine, names, &seed);
        (result, machine.break_pass, machine.site_pass)
    }

    /// `loop_pass_entry` (:4018): overlay the running assumptions of
    /// pre-existing names, then apply the predicate edge on which the body
    /// runs. Body-first locals stay unbound on entry; their nil seed is only
    /// the zero-iteration join constituent.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn loop_pass_entry(
        &mut self,
        _node: NodeId,
        predicate: NodeId,
        kind: LoopKind,
        body: &[NodeId],
        post_pred: &Scope,
        pre_loop: &Scope,
        bindings: &HashMap<String, TypeId>,
        body_first: &HashSet<String>,
        jumps: &LoopJumps,
        content_mutated: &HashSet<String>,
    ) -> Scope {
        let mut entry = post_pred.clone();
        for (name, ty) in bindings {
            if !body_first.contains(name) {
                entry = self.bind_capture(&entry, name, *ty);
            }
        }
        // `loop_content_entry`'s unknown-store widening is S11c. Until it
        // lands, poison exactly the content-mutated locals rather than
        // presenting first-pass mutation evidence as a converged answer.
        entry = entry.with_declined_locals(content_mutated.iter());
        let edges = self.predicate_edges(predicate, &entry);
        let edge = match kind {
            LoopKind::While { .. } => edges.truthy,
            LoopKind::Until { .. } => edges.falsey,
            LoopKind::For => unreachable!("for has no predicate-entry edge"),
        };
        let edge = match kind {
            LoopKind::While { begin_modifier: true }
            | LoopKind::Until { begin_modifier: true } => {
                self.post_condition_entry(pre_loop, &edge, content_mutated)
            }
            _ => edge,
        };
        // A redo re-enters without re-testing the predicate
        // (statement_evaluator.rb:4030), so a `$_` the predicate narrowed
        // does not hold there when the body may set it.
        if MATCH_FRAME_SWITCH_DEFAULT && jumps.redoes {
            return crate::match_rebinding::forget_if_set(self.ast, edge, &[body]);
        }
        edge
    }

    /// `post_condition_entry` (upstream #1497): a `begin … end while/until`
    /// body enters on the first-iteration scope (the pre-loop scope with the
    /// pass's content widening) joined with the predicate's continue edge.
    fn post_condition_entry(
        &mut self,
        pre_loop: &Scope,
        edge: &Scope,
        content_mutated: &HashSet<String>,
    ) -> Scope {
        let first = pre_loop.with_declined_locals(content_mutated.iter());
        first.join_with_nil_injection(edge, self.interner)
    }

    /// `endless_loop_exit` (upstream #1458): a loop whose predicate cannot be
    /// falsey leaves only through a `break`, so each name the body rebinds is
    /// the union of what its targeting break arms leave it with; an arm that
    /// does not bind the name falls back to the current binding.
    fn endless_loop_exit(
        &mut self,
        node: NodeId,
        post_loop: Scope,
        breaks: &[Scope],
        names: &[String],
    ) -> Scope {
        if breaks.is_empty() || !self.never_falsey_predicate(node) {
            return post_loop;
        }
        let mut acc = post_loop;
        for name in names {
            let Some(current) = self.bound_type(&acc, name) else {
                continue;
            };
            if self.untyped_type(current) {
                continue;
            }
            let arms: Vec<TypeId> = breaks
                .iter()
                .map(|break_scope| self.bound_type(break_scope, name).unwrap_or(current))
                .collect();
            let Some((&first_arm, rest)) = arms.split_first() else {
                continue;
            };
            let mut joined = first_arm;
            for &arm in rest {
                joined = combinator_union(self.interner, joined, arm);
            }
            acc = self.bind_capture(&acc, name, joined);
        }
        acc
    }

    /// `never_falsey_predicate?` (upstream #1458): a literal `while true` /
    /// `until false` / `until nil`, or a `while` whose predicate is a
    /// non-safe-navigation `readline` the port trusts. A predicate merely
    /// typed never-falsey is not one.
    fn never_falsey_predicate(&mut self, node: NodeId) -> bool {
        let Node::Loop {
            predicate: Some(predicate),
            kind,
            ..
        } = self.ast.get(node)
        else {
            return false;
        };
        let predicate = *predicate;
        let kind = *kind;
        if self.endless_loop_predicate(predicate, kind) {
            return true;
        }
        if matches!(kind, LoopKind::Until { .. }) {
            return false;
        }
        let mut pred = predicate;
        for _ in 0..8 {
            let next = match self.ast.get(pred) {
                Node::BeginRescue {
                    body,
                    clauses,
                    ensure_body,
                    has_else: false,
                    ..
                } if clauses.is_empty()
                    && ensure_body.is_empty()
                    && body.len() == 1
                    && self.ast.is_paren_carrier(pred) =>
                {
                    Some(body[0])
                }
                Node::Statements {
                    body,
                    kind: StatementsKind::Sequence,
                    ..
                } if body.len() == 1 => Some(body[0]),
                Node::LocalVariableWrite { value, .. } => Some(*value),
                _ => None,
            };
            match next {
                Some(node) => pred = node,
                None => break,
            }
        }
        let Node::Call {
            receiver,
            method,
            block_body,
            block_span,
            safe_nav,
            ..
        } = self.ast.get(pred)
        else {
            return false;
        };
        if method != "readline"
            || *safe_nav
            || block_span.is_some()
            || !block_body.is_empty()
        {
            return false;
        }
        if self.typer.project_defines_anywhere("readline")
            || self.typer.source.project_method_name_any("readline")
        {
            return false;
        }
        let receiver = *receiver;
        match receiver {
            None => true,
            Some(r) => match self.ast.get(r) {
                Node::SelfExpr { .. } => true,
                Node::VariableRead { name, .. } if name == "$stdin" || name == "$<" => true,
                _ => {
                    let ty = type_of_in_scope(
                        self.ast,
                        self.typer,
                        r,
                        &Scope::new(self.interner),
                        self.interner,
                    );
                    match self.interner.get(ty) {
                        Type::Nominal { class, .. } => self
                            .typer
                            .index
                            .class_name_for_id(*class)
                            .is_some_and(|name| {
                                matches!(name, "IO" | "File" | "StringIO")
                            }),
                        _ => false,
                    }
                }
            },
        }
    }

    /// `loop_break_arms` (:3815): reuse the final pass's arms when that pass
    /// ran from the converged assumptions; otherwise evaluate one unrecorded
    /// pass from them. Only loop-body breaks need the pass in S7 — the
    /// method-return sink is S12 machinery.
    #[allow(clippy::too_many_arguments)]
    fn loop_break_arms(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        post_pred: &Scope,
        pre_loop: &Scope,
        converged: &HashMap<String, TypeId>,
        body_first: &HashSet<String>,
        jumps: &LoopJumps,
        content_mutated: &HashSet<String>,
        break_pass: &BreakPass,
    ) -> (Vec<Scope>, Vec<TypeId>) {
        if jumps.breaks.is_none() {
            return (Vec::new(), Vec::new());
        }
        let converged_entry: HashMap<String, TypeId> = converged
            .iter()
            .filter(|(name, _)| !body_first.contains(*name))
            .map(|(name, ty)| (name.clone(), *ty))
            .collect();
        if break_pass.entry.as_ref() == Some(&converged_entry) {
            return (break_pass.arms.clone(), break_pass.values.clone());
        }
        let entry = self.loop_pass_entry(
            node,
            predicate,
            kind,
            body,
            post_pred,
            pre_loop,
            converged,
            body_first,
            jumps,
            content_mutated,
        );
        let (_, _, arms, values) = self.loop_iteration(body, &entry, jumps, false, true);
        (arms, values)
    }

    /// `join_break_scopes` (:3848): recover body-written bindings from every
    /// break path without overwriting a Dynamic floor.
    fn join_break_scopes(&mut self, continuation: &Scope, breaks: &[Scope], names: &[String]) -> Scope {
        if breaks.is_empty() || names.is_empty() {
            return continuation.clone();
        }
        let mut result = continuation.clone();
        for break_scope in breaks {
            for name in names {
                let Some(break_value) = self.bound_type(break_scope, name) else {
                    continue;
                };
                let current = self.bound_type(&result, name);
                if current.is_some_and(|ty| self.untyped_type(ty)) {
                    continue;
                }
                let joined = match current {
                    Some(current) => combinator_union(self.interner, current, break_value),
                    None => break_value,
                };
                result = self.bind_capture(&result, name, joined);
            }
        }
        result
    }

    /// `loop_content_writeback` (:3901): joins loop-body content mutations
    /// into the continuation collection bindings. A name the loop only
    /// content-mutates reads its pre-state from `pre_body` (the scope as of
    /// the loop predicate), never from `post_loop` whose body pass already
    /// widened it; a name the loop also rebinds keeps `post_loop`. Each
    /// store's arguments are typed in `site_scopes` when the rebind fixpoint
    /// reached the store (issue #3337).
    fn loop_content_writeback(
        &mut self,
        statements: &[NodeId],
        post_loop: Scope,
        pre_body: Option<&Scope>,
        rebound: Option<&[String]>,
        stores: &[(String, Vec<crate::loop_store_sites::SiteId>)],
        site_scopes: &HashMap<crate::loop_store_sites::SiteId, Scope>,
    ) -> Scope {
        if stores.is_empty() {
            return post_loop;
        }
        let evidence_base = post_loop.clone();
        let rewrites = crate::loop_store_sites::local_rewrites(self.ast, statements);
        let mut acc = post_loop;
        for (name, calls) in stores {
            let seed_scope = match pre_body {
                None => &acc,
                Some(_) if rebound.is_some_and(|names| names.iter().any(|n| n == name)) => &acc,
                Some(pre) => pre,
            };
            let mut seed = seed_scope.local(name);
            for method in crate::loop_store_sites::lookup_mutated_methods(self.ast, statements, name) {
                if let Some(ty) = seed {
                    seed = Some(
                        self.typer
                            .widen_mutated_binding(ty, &method, &[], self.interner)
                            .unwrap_or(ty),
                    );
                }
            }
            let Some(joined) =
                self.join_content_for_param(calls, seed, &evidence_base, site_scopes)
            else {
                continue;
            };
            let rewrite_methods = rewrites
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, methods)| methods.as_slice())
                .unwrap_or(&[]);
            let ty = match seed {
                Some(seed) => self.typer.rewritten_capture(
                    self.interner,
                    joined,
                    seed,
                    rewrite_methods,
                ),
                None => joined,
            };
            acc = acc
                .with_mutated_local(name, ty)
                .without_declined_local(name);
        }
        acc
    }

    /// `LoopStoreSites.argument_scopes` (:137): for each overlaid store the
    /// fixpoint's last pass reached, `post_loop` with every local the loop
    /// rebinds at `LoopStoreSites.binding`. The scope is also left in the
    /// pass's table, so an enclosing loop's join reads this loop's locals as
    /// settled here.
    fn loop_argument_scopes(
        &mut self,
        sites: &crate::loop_store_sites::Sites,
        pass: Option<&mut crate::loop_store_sites::Pass>,
        post_loop: &Scope,
        converged: &HashMap<String, TypeId>,
    ) -> HashMap<crate::loop_store_sites::SiteId, Scope> {
        let Some(pass) = pass else {
            return HashMap::new();
        };
        let capped = pass.entry != *converged;
        let closures = if sites.assigned.values().any(|names| !names.is_empty()) {
            match post_loop.match_frame() {
                Some(frame) => crate::loop_store_sites::closure_written(
                    self.ast,
                    frame.body(),
                    frame.parameters(),
                ),
                None => None,
            }
        } else {
            Some(Vec::new())
        };
        let assigned: Vec<(crate::loop_store_sites::SiteId, Vec<String>)> = sites
            .assigned
            .iter()
            .map(|(site, names)| (site.clone(), names.clone()))
            .collect();
        let mut scopes = HashMap::new();
        for (site, assigned_names) in assigned {
            let reached = {
                let table = pass.scopes.borrow();
                table.get(&site).cloned().flatten()
            };
            let Some(reached) = reached else {
                continue;
            };
            let follows: Vec<String> = match &closures {
                None => Vec::new(),
                Some(written) => assigned_names
                    .iter()
                    .filter(|name| !written.contains(name))
                    .cloned()
                    .collect(),
            };
            let argument_scope = self.loop_argument_scope(
                &reached,
                post_loop,
                converged,
                &sites.stores,
                capped,
                &follows,
            );
            pass.scopes
                .borrow_mut()
                .insert(site.clone(), Some(argument_scope.clone()));
            scopes.insert(site, argument_scope);
        }
        scopes
    }

    /// `LoopStoreSites.argument_scope` (:156): `post_loop` with each of
    /// `converged`'s names at `LoopStoreSites.binding`.
    fn loop_argument_scope(
        &mut self,
        reached: &Scope,
        post_loop: &Scope,
        converged: &HashMap<String, TypeId>,
        stores: &[(String, Vec<crate::loop_store_sites::SiteId>)],
        capped: bool,
        follows: &[String],
    ) -> Scope {
        let mut acc = post_loop.clone();
        for name in converged.keys() {
            let mutated = stores.iter().any(|(n, _)| n == name);
            if let Some(ty) = self.loop_store_binding(
                name,
                reached,
                post_loop,
                capped,
                follows.contains(name),
                mutated,
            ) {
                acc = acc.with_local(name, ty);
            }
        }
        acc
    }

    /// `LoopStoreSites.binding` (:216): the type a store's arguments read the
    /// rebound local `name` at, or `None` to keep `post_loop`'s binding.
    fn loop_store_binding(
        &mut self,
        name: &str,
        reached: &Scope,
        post_loop: &Scope,
        capped: bool,
        assigned: bool,
        mutated: bool,
    ) -> Option<TypeId> {
        let at_store = reached.local(name)?;
        let settled = post_loop.local(name)?;
        if self.untyped_type(settled) {
            return None;
        }
        let at_store = if capped {
            self.typer.widen_value_pinned(at_store, self.interner)
        } else {
            at_store
        };
        let joined = if !assigned {
            combinator_union(self.interner, at_store, settled)
        } else if mutated {
            let non_nil = {
                let mut narrowing = Narrowing::new(self.ast, self.typer, self.interner);
                narrowing.narrow_non_nil(settled)
            };
            combinator_union(self.interner, at_store, non_nil)
        } else {
            at_store
        };
        (joined != settled).then_some(joined)
    }

    /// `StatementEvaluator#join_content_for_param` (:8268) for the loop seam.
    fn join_content_for_param(
        &mut self,
        calls: &[crate::loop_store_sites::SiteId],
        seed: Option<TypeId>,
        post_loop: &Scope,
        site_scopes: &HashMap<crate::loop_store_sites::SiteId, Scope>,
    ) -> Option<TypeId> {
        let pre_state = seed?;
        if self.typer.is_string_union(self.interner, pre_state) {
            let members = match self.interner.get(pre_state) {
                Type::Union(members) => members.clone(),
                _ => vec![pre_state],
            };
            let rest: Vec<TypeId> = members
                .iter()
                .copied()
                .filter(|&m| !self.typer.string_member(self.interner, m))
                .collect();
            let string = self.typer.nominal_args(self.interner, "String", vec![])?;
            if rest.is_empty() {
                return Some(string);
            }
            let rest_t = self.typer.content_union(self.interner, &rest);
            let other = self
                .join_content_for_param(calls, Some(rest_t), post_loop, site_scopes)
                .unwrap_or(rest_t);
            return Some(combinator_union(self.interner, string, other));
        }
        if self.typer.is_stringish(self.interner, pre_state) {
            return self.typer.nominal_args(self.interner, "String", vec![]);
        }
        let arrayish = self.typer.is_arrayish(self.interner, pre_state);
        let hashish = self.typer.is_hashish(self.interner, pre_state);
        if arrayish && hashish {
            let (pairs, elements) =
                self.mixed_content_evidence(calls, post_loop, site_scopes);
            return Some(
                self.typer
                    .join_mixed_content(self.interner, pre_state, &pairs, &elements),
            );
        }
        if hashish {
            let pairs = self.hash_pair_evidence(calls, post_loop, site_scopes);
            return self.typer.join_hash_param(self.interner, pre_state, &pairs);
        }
        let elements = self.array_element_evidence(calls, post_loop, site_scopes);
        self.typer.join_array_param(self.interner, pre_state, &elements)
    }

    fn evidence_scope<'b>(
        post_loop: &'b Scope,
        site_scopes: &'b HashMap<crate::loop_store_sites::SiteId, Scope>,
        site: &crate::loop_store_sites::SiteId,
    ) -> &'b Scope {
        site_scopes.get(site).unwrap_or(post_loop)
    }

    fn content_arg_types(&mut self, node: NodeId, scope: &Scope) -> Vec<Option<TypeId>> {
        let Node::Call {
            method,
            args,
            args_plain_positional,
            ..
        } = self.ast.get(node).clone()
        else {
            return Vec::new();
        };
        let plain = args_plain_positional;
        let len = args.len();
        args.iter()
            .enumerate()
            .map(|(i, &arg)| {
                if method == "[]=" && !plain && i + 1 < len {
                    None
                } else {
                    Some(type_of_in_scope(
                        self.ast,
                        self.typer,
                        arg,
                        scope,
                        self.interner,
                    ))
                }
            })
            .collect()
    }

    fn index_write_arg_types(&mut self, node: NodeId, scope: &Scope) -> Vec<Option<TypeId>> {
        let Node::IndexWrite {
            receiver,
            indices,
            value,
            compound,
            ..
        } = self.ast.get(node).clone()
        else {
            return Vec::new();
        };
        let Some(receiver) = receiver else {
            return Vec::new();
        };
        let env = scope.type_env();
        let mut out: Vec<Option<TypeId>> = indices
            .iter()
            .map(|&index| {
                Some(type_of_in_scope(
                    self.ast,
                    self.typer,
                    index,
                    scope,
                    self.interner,
                ))
            })
            .collect();
        let stored = self.typer.index_write_value_type(
            self.ast,
            receiver,
            &indices,
            value,
            &compound,
            &env,
            self.interner,
        );
        out.push(Some(stored));
        out
    }

    fn array_element_evidence(
        &mut self,
        calls: &[crate::loop_store_sites::SiteId],
        post_loop: &Scope,
        site_scopes: &HashMap<crate::loop_store_sites::SiteId, Scope>,
    ) -> Vec<TypeId> {
        let mut out = Vec::new();
        for site in calls {
            let scope = Self::evidence_scope(post_loop, site_scopes, site);
            let added = match site {
                crate::loop_store_sites::SiteId::Node(id) => match self.ast.get(*id) {
                    Node::IndexWrite { .. } => {
                        let arg_types = self.index_write_arg_types(*id, scope);
                        self.typer
                            .array_added_elements(self.interner, "[]=", &arg_types)
                    }
                    Node::Call { method, .. } => {
                        let method = method.clone();
                        let arg_types = self.content_arg_types(*id, scope);
                        self.typer
                            .array_added_elements(self.interner, &method, &arg_types)
                    }
                    _ => Vec::new(),
                },
                crate::loop_store_sites::SiteId::Span(..) => Vec::new(),
            };
            out.extend(added);
        }
        out
    }

    fn hash_pair_evidence(
        &mut self,
        calls: &[crate::loop_store_sites::SiteId],
        post_loop: &Scope,
        site_scopes: &HashMap<crate::loop_store_sites::SiteId, Scope>,
    ) -> Vec<(TypeId, TypeId)> {
        let mut out = Vec::new();
        for site in calls {
            let scope = Self::evidence_scope(post_loop, site_scopes, site);
            match site {
                crate::loop_store_sites::SiteId::Node(id) => match self.ast.get(*id).clone() {
                    Node::IndexWrite { indices, .. } => {
                        if let Some(&first) = indices.first() {
                            let key = type_of_in_scope(
                                self.ast,
                                self.typer,
                                first,
                                scope,
                                self.interner,
                            );
                            let untyped = self.interner.untyped();
                            out.push((key, untyped));
                        }
                    }
                    Node::Call { method, .. }
                        if method == "[]=" || method == "store" =>
                    {
                        let arg_types = self.content_arg_types(*id, scope);
                        if arg_types.len() >= 2 {
                            let untyped = self.interner.untyped();
                            let key = arg_types
                                .first()
                                .copied()
                                .flatten()
                                .unwrap_or(untyped);
                            let value = arg_types
                                .last()
                                .copied()
                                .flatten()
                                .unwrap_or(untyped);
                            out.push((key, value));
                        }
                    }
                    _ => {}
                },
                crate::loop_store_sites::SiteId::Span(..) => {
                    let untyped = self.interner.untyped();
                    out.push((untyped, untyped));
                }
            }
        }
        out
    }

    fn mixed_content_evidence(
        &mut self,
        calls: &[crate::loop_store_sites::SiteId],
        post_loop: &Scope,
        site_scopes: &HashMap<crate::loop_store_sites::SiteId, Scope>,
    ) -> (Vec<(TypeId, TypeId)>, Vec<TypeId>) {
        let mut index_stores = Vec::new();
        let mut adders = Vec::new();
        for site in calls {
            let is_index_store = match site {
                crate::loop_store_sites::SiteId::Node(id) => match self.ast.get(*id) {
                    Node::IndexWrite { .. } => true,
                    Node::Call { method, .. } => method == "[]=",
                    _ => false,
                },
                crate::loop_store_sites::SiteId::Span(..) => true,
            };
            if is_index_store {
                index_stores.push(site.clone());
            } else {
                adders.push(site.clone());
            }
        }
        let mut hash_only = Vec::new();
        let mut either = Vec::new();
        for site in index_stores {
            let scope = Self::evidence_scope(post_loop, site_scopes, &site);
            if self.array_index_excluded(&site, scope) {
                hash_only.push(site);
            } else {
                either.push(site);
            }
        }
        let mut pair_calls = adders.clone();
        pair_calls.extend(hash_only);
        let pairs = self.hash_pair_evidence(&pair_calls, post_loop, site_scopes);
        let mut elements = self.array_element_evidence(&adders, post_loop, site_scopes);
        if !either.is_empty() {
            let untyped = self.interner.untyped();
            let mut pairs = pairs;
            pairs.push((untyped, untyped));
            elements.push(untyped);
            return (pairs, elements);
        }
        (pairs, elements)
    }

    /// `StatementEvaluator#array_index_excluded?` (:7903): true when one of
    /// the index store's index arguments provably holds no value an Array
    /// accepts as an index.
    fn array_index_excluded(
        &mut self,
        site: &crate::loop_store_sites::SiteId,
        scope: &Scope,
    ) -> bool {
        const NON_ARRAY_INDEX_CLASSES: &[&str] =
            &["Symbol", "String", "NilClass", "TrueClass", "FalseClass"];
        let args: Vec<NodeId> = match site {
            crate::loop_store_sites::SiteId::Node(id) => match self.ast.get(*id) {
                Node::Call { method, args, .. } if method == "[]=" => {
                    args[..args.len().saturating_sub(1)].to_vec()
                }
                Node::IndexWrite { indices, .. } => indices.clone(),
                _ => return false,
            },
            crate::loop_store_sites::SiteId::Span(..) => return false,
        };
        args.iter().any(|&arg| {
            let ty = type_of_in_scope(self.ast, self.typer, arg, scope, self.interner);
            let members: Vec<TypeId> = match self.interner.get(ty) {
                Type::Union(members) => members.clone(),
                _ => vec![ty],
            };
            members.iter().all(|&member| {
                let class = match self.interner.get(member) {
                    Type::Nominal { class, .. } => self.typer.index.class_name_for_id(*class),
                    Type::Constant(scalar) => Some(crate::folding::scalar_class(scalar)),
                    Type::Tuple(_) => Some("Array"),
                    Type::HashShape(_, _) => Some("Hash"),
                    _ => None,
                };
                class.is_some_and(|class| NON_ARRAY_INDEX_CLASSES.contains(&class))
            })
        })
    }

    /// `loop_exit` (:3693): untyped-rejoin narrowed locals, then apply the
    /// loop-exit predicate edge.
    fn loop_exit(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        post_pred: &Scope,
        post_loop: &Scope,
    ) -> Scope {
        let mut arms = vec![predicate];
        arms.extend(body.iter().copied());
        let rejoined = self.untyped_rejoin(post_loop, post_pred, &arms);
        self.narrow_loop_exit_edge(node, predicate, body, kind, &rejoined)
    }

    /// `narrow_loop_exit_edge` (:3699). A break anywhere under the body is the
    /// reference's conservative bail, even when it targets a nested construct.
    fn narrow_loop_exit_edge(
        &mut self,
        _node: NodeId,
        predicate: NodeId,
        body: &[NodeId],
        kind: LoopKind,
        post_loop: &Scope,
    ) -> Scope {
        if body
            .iter()
            .any(|&stmt| contains_jump_kind(self.ast, stmt, JumpKind::Break))
        {
            return post_loop.clone();
        }
        let edges = self.predicate_edges(predicate, post_loop);
        match kind {
            LoopKind::While { .. } => edges.falsey,
            LoopKind::Until { .. } => edges.truthy,
            LoopKind::For => post_loop.clone(),
        }
    }

    /// `loop_value` (:3619): `while`/`until` is nil on the predicate edge and
    /// unions every collected break value. An endless predicate keeps only the
    /// break values.
    fn loop_value(
        &mut self,
        _node: NodeId,
        predicate: NodeId,
        kind: LoopKind,
        break_values: Vec<TypeId>,
    ) -> TypeId {
        let nil = self.interner.nil();
        if break_values.is_empty() {
            return nil;
        }
        let mut values = break_values;
        if !self.endless_loop_predicate(predicate, kind) {
            values.insert(0, nil);
        }
        values.into_iter().reduce(|acc, ty| combinator_union(self.interner, acc, ty)).unwrap_or(nil)
    }

    fn endless_loop_predicate(&self, predicate: NodeId, kind: LoopKind) -> bool {
        matches!(
            (kind, self.ast.get(predicate)),
            (LoopKind::Until { .. }, Node::FalseLit { .. } | Node::NilLit { .. })
                | (LoopKind::While { .. }, Node::TrueLit { .. })
        )
    }

    /// Names the loop fixpoint tracks (`loop_rebound_names`): locals written
    /// anywhere under the body, partitioned into pre-existing and body-first,
    /// plus already-bound instance variables the body writes.
    fn loop_rebound_names(&self, body: &[NodeId], post_pred: &Scope) -> (Vec<String>, HashSet<String>) {
        let mut pre_existing = Vec::new();
        let mut body_first = Vec::new();
        for name in loop_local_write_names(self.ast, body) {
            if pre_existing.contains(&name) || body_first.contains(&name) {
                continue;
            }
            if post_pred.local(&name).is_some() {
                pre_existing.push(name);
            } else {
                body_first.push(name);
            }
        }

        let mut names = pre_existing;
        if !post_pred.ivar_entries().is_empty() {
            for name in loop_ivar_write_names(self.ast, body) {
                if post_pred.ivar(&name).is_some() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let first_set: HashSet<String> = body_first.iter().cloned().collect();
        names.extend(body_first);
        (names, first_set)
    }

    /// `eval_for` (:4077). `for` has no rebind fixpoint: its single body pass
    /// is the continuation, with next exits joined, break bindings recovered,
    /// and nil injection for the zero-iteration path.
    #[allow(clippy::too_many_arguments)]
    fn eval_for(
        &mut self,
        node: NodeId,
        collection: NodeId,
        body: &[NodeId],
        index: &[(String, Span)],
        index_target: Option<&MultiTarget>,
        index_writes: &rigor_parse::IndexWrites,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let (coll_type, post_coll) = self.evaluate(collection, scope);
        if index_target.is_none() && index.is_empty() && index_writes.is_empty() {
            // `for @x / @@x / $x / obj.attr in xs`: the reference binds or
            // writer-widens those non-local targets, but the lowering keeps
            // no target tree for them.
            self.defer(node, DeferredKind::NonLocalWrites);
        }
        let env = post_coll.type_env();
        // `for_iteration_element_type`: a single target takes the
        // `enumerator_floor` (upstream #3256).
        let element_type = if matches!(index_target, Some(MultiTarget::Local { .. })) {
            self.typer
                .for_single_target_element_ty(self.ast, &env, collection, self.interner)
        } else {
            self.typer
                .for_element_ty(self.ast, &env, collection, self.interner)
        };
        let mut body_entry = self.bind_for_index(node, index_target, element_type, &post_coll);
        // `LastLine.forget_if_set` (statement_evaluator.rb:4226): a `for`
        // body runs again after it ran, so a `$_` narrowing from before the
        // loop does not hold in it when the body may set the line.
        if MATCH_FRAME_SWITCH_DEFAULT {
            body_entry = crate::match_rebinding::forget_if_set(self.ast, body_entry, &[body]);
        }
        let content_mutated = content_mutated_locals_in(self.ast, body);
        if !content_mutated.is_empty() {
            self.defer(node, DeferredKind::ContentJoin);
            body_entry = body_entry.with_declined_locals(content_mutated.iter());
        }
        body_entry = self.widen_for_index_writes(body_entry, index_writes);

        let collection_may_mutate = !index_writes.is_empty()
            || body
                .iter()
                .any(|&stmt| may_contain_collection_mutation(self.ast, stmt));
        if body.is_empty() {
            let continuation = post_coll.join_with_nil_injection(&body_entry, self.interner);
            return (
                self.for_value(
                    node,
                    collection,
                    coll_type,
                    &continuation,
                    body,
                    index,
                    collection_may_mutate,
                    Vec::new(),
                ),
                continuation,
            );
        }

        let jumps = self.loop_jumps(body);
        let (_, body_scope, breaks, mut values) =
            self.loop_iteration(body, &body_entry, &jumps, true, true);
        values.extend(self.later_for_pass_values(body, &body_entry, &body_scope, &jumps));
        let mut continuation = post_coll.join_with_nil_injection(&body_scope, self.interner);
        let (pre_existing, body_first) = self.loop_body_local_writes(body, &post_coll);
        let mut names = pre_existing;
        names.extend(body_first);
        continuation = self.join_break_scopes(&continuation, &breaks, &names);
        let mut index_names: Vec<String> = index.iter().map(|(name, _)| name.clone()).collect();
        index_names.extend(names.iter().cloned());
        continuation = self.for_exit(&post_coll, continuation, body, &index_names);
        (
            self.for_value(
                node,
                collection,
                coll_type,
                &continuation,
                body,
                index,
                collection_may_mutate,
                values,
            ),
            continuation,
        )
    }

    /// `bind_for_index` for the local-binding shapes the lowered arena names.
    /// Index/attribute/non-local targets remain explicit non-local-write
    /// machinery; their `[]=` widening is applied separately.
    fn bind_for_index(
        &mut self,
        node: NodeId,
        index_target: Option<&MultiTarget>,
        element_type: TypeId,
        post_coll: &Scope,
    ) -> Scope {
        let Some(target) = index_target else {
            return post_coll.clone();
        };
        let mut scope = post_coll.clone();
        match target {
            MultiTarget::Local { name, .. } => scope.with_local(name, element_type),
            MultiTarget::Nested(targets) => {
                // Prism gives a bare `for *a in xs` index as a SplatNode,
                // not a MultiTargetNode. The lowering represents it as this
                // rest-only tree; unlike the general destructuring binder,
                // `bind_for_splat_index` does NOT distribute a union element
                // — a union is the Dynamic floor as a whole.
                if targets.lefts.is_empty() && targets.rights.is_empty() {
                    if let Some(MultiTarget::Local { name, .. }) = targets.rest.as_deref() {
                        let rest = self.bare_for_splat_rest_type(element_type);
                        return scope.with_local(name, rest);
                    }
                }
                for (name, ty) in crate::multi_target_binder::bind(targets, element_type, self.interner) {
                    if name.starts_with("@@") {
                        scope = scope.with_cvar(&name, ty);
                    } else if name.starts_with('$') {
                        scope = scope.with_global(&name, ty);
                    } else if name.starts_with('@') {
                        scope = scope.with_ivar(&name, ty);
                    } else {
                        scope = scope.with_local(&name, ty);
                    }
                }
                scope
            }
            MultiTarget::ClassVariable { name, .. } => scope.with_cvar(name, element_type),
            MultiTarget::GlobalVariable { name, .. } => scope.with_global(name, element_type),
            MultiTarget::Ivar { .. }
            | MultiTarget::Index { .. }
            | MultiTarget::Ignored { .. }
            | MultiTarget::CallTarget { .. } => {
                self.defer(node, DeferredKind::NonLocalWrites);
                scope
            }
        }
    }

    /// `MultiTargetBinder.decompose_slots` as `bind_for_splat_index` calls
    /// it (`wrap_single: false`): a Tuple element's exact rest tuple, an
    /// `Array[T]` element's `Array[T]`, and anything else — a union
    /// included — the Dynamic floor.
    fn bare_for_splat_rest_type(&mut self, element_type: TypeId) -> TypeId {
        match self.interner.get(element_type).clone() {
            Type::Tuple(elements) => self.interner.intern(Type::Tuple(elements)),
            Type::Nominal { class, args } => {
                if self.typer.index.class_name_for_id(class) == Some("Array") && args.len() == 1 {
                    let element = args[0];
                    if matches!(self.interner.get(element), Type::Dynamic(_) | Type::Top) {
                        self.interner.untyped()
                    } else {
                        self.typer
                            .nominal_args(self.interner, "Array", vec![element])
                            .unwrap_or_else(|| self.interner.untyped())
                    }
                } else {
                    self.interner.untyped()
                }
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.bare_for_splat_rest_type(base)
            }
            _ => self.interner.untyped(),
        }
    }

    /// Apply the `[]=` receiver widening an index target performs. The
    /// binder's stored-value channel is still deferred non-local-write
    /// machinery, so the evidence pair is unknown; crucially it is NOT empty,
    /// because an empty argument list asks the widening for its pre-store
    /// shape and would keep an over-precise closed `Hash[Symbol, Integer]`.
    fn widen_for_index_writes(
        &mut self,
        mut scope: Scope,
        index_writes: &rigor_parse::IndexWrites,
    ) -> Scope {
        for (name, _, _) in index_writes {
            scope = self.widen_variable_binding(scope, name, "[]=", &[None, None]);
        }
        scope
    }

    /// Apply the reference's receiver-content widening to whichever variable
    /// Mutation widening at a real call site. The direct receiver widens
    /// first; upstream `AliasMutationFloor` then floors every copy link that
    /// may hold the same object, with one unknown store of the site's own
    /// arity. This is what lets a retry re-enter through `d = c` after the
    /// rescue mutated the shared object through `d`.
    #[allow(clippy::too_many_arguments)]
    fn widen_variable_binding_at(
        &mut self,
        scope: Scope,
        name: &str,
        method: &str,
        arg_types: &[Option<TypeId>],
        span: Span,
        part_only: bool,
    ) -> Scope {
        let out = self.widen_variable_binding(scope, name, method, arg_types);
        self.floor_alias_copies(out, name, method, span, part_only)
    }

    /// Upstream `AliasMutationFloor.floor_after_call` over the copy-link
    /// slice (`alias_reach`): every local that may hold `name`'s object
    /// takes one unknown store. The named receiver itself is excluded —
    /// its precise widening already ran. `part_only` is the element-path
    /// gate (`f[0] << 2` floors a copy only when that copy can hold a
    /// mutable element). A mixed receiver (`non_floorable`) and an
    /// argument that never ran (`unevaluated_operand`) write nothing.
    fn floor_alias_copies(
        &mut self,
        scope: Scope,
        name: &str,
        method: &str,
        span: Span,
        part_only: bool,
    ) -> Scope {
        if !ALIAS_FLOOR_SWITCH_DEFAULT || self.unevaluated_operand > 0 {
            return scope;
        }
        // `non_floorable` marks a mixed receiver (`(c ? f : @a) << x`)
        // upstream cannot attribute. A DIRECT sigilled receiver is not that
        // case for the slice's keyed adjacency: the sigil write is exactly
        // what handed the local's object on, so the mutation must reach it.
        if self.indexed.non_floorable.contains(&span)
            && !name.starts_with('@')
            && !name.starts_with('$')
        {
            return scope;
        }
        if !MUTATOR_METHODS.contains(&method) {
            return scope;
        }
        let reached = crate::flow_writes::alias_reach_memo(self.ast, &self.indexed, name, span);
        if reached.is_empty() {
            return scope;
        }
        let unknown_args = self.typer.unknown_store_arg_types(
            self.ast,
            &self.indexed,
            span,
            method,
            self.interner,
        );
        let mut out = scope;
        for other in reached.iter() {
            let Some(pre) = variable_binding(&out, other) else {
                continue;
            };
            if part_only && !self.typer.mutable_parts(pre, self.interner) {
                continue;
            }
            let Some(widened) = self
                .typer
                .widen_mutated_binding(pre, method, &unknown_args, self.interner)
            else {
                continue;
            };
            let floored = if crate::mutation_content::VALUE_PRESERVING_MUTATORS.contains(&method)
                && !Typer::literal_carrier(self.interner, pre)
            {
                widened
            } else {
                self.typer.gradual_content(self.interner, widened)
            };
            if floored != pre {
                out = rebind_mutated_variable(&out, other, floored);
            }
        }
        out
    }

    /// kind the bare root names. The type operation is kind-independent;
    /// only the binding slot differs. Locals keep their per-local poison bit
    /// through the rebind.
    /// `IndexedNarrowing.fully_tracked_receiver_type?` (`indexed_narrowing.rb:93`):
    /// a `Dynamic`/`Top` constituent can hold a caller-supplied slot value the
    /// `||=` keeps, so the recorded default would invent a fact (issue #544).
    fn fully_tracked_receiver_type(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Dynamic(_) | Type::Top => false,
            Type::Union(members) => members
                .iter()
                .all(|&member| self.fully_tracked_receiver_type(member)),
            _ => true,
        }
    }

    /// `UnknownStoreWidening.carrier_class` as `verbatim_slot?` reads it: the
    /// `Hash`/`Array`/`String` carrier a member erases to, if any.
    fn carrier_class_of(&self, ty: TypeId) -> Option<&'static str> {
        match self.interner.get(ty) {
            Type::Tuple(_) => Some("Array"),
            Type::HashShape(_, _) => Some("Hash"),
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => Some("String"),
            Type::Nominal { class, .. } => {
                match self.typer.index.class_name_for_id(*class) {
                    Some(class @ ("Array" | "Hash" | "String")) => Some(class),
                    _ => None,
                }
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.carrier_class_of(*base)
            }
            Type::Intersection(members) => members
                .iter()
                .find_map(|&member| self.carrier_class_of(member)),
            _ => None,
        }
    }

    /// `IndexedNarrowing.verbatim_slot?` (`indexed_narrowing.rb:186`): every
    /// member is a `Hash`/`Array` carrier — a `String`'s `[]=` splices and an
    /// unknown carrier may store anything — and a negative Integer key records
    /// only on a `Hash`, where it cannot alias another literal slot.
    fn verbatim_slot(&self, receiver_ty: TypeId, key: &Scalar) -> bool {
        let members: Vec<TypeId> = match self.interner.get(receiver_ty) {
            Type::Union(members) => members.clone(),
            _ => vec![receiver_ty],
        };
        let all = |class: &str| {
            members
                .iter()
                .all(|&member| self.carrier_class_of(member) == Some(class))
        };
        let all_verbatim = members.iter().all(|&member| {
            matches!(self.carrier_class_of(member), Some("Hash" | "Array"))
        });
        if !all_verbatim {
            return false;
        }
        if matches!(key, Scalar::Int(v) if *v < 0) {
            return all("Hash");
        }
        true
    }

    /// `StatementEvaluator#eval_index_or_write`'s record half
    /// (`statement_evaluator.rb:1776`): the `(receiver, key, stored type)` an
    /// `operand` `receiver[key] ||= v` leaves for later `[]` reads. The record
    /// is minted on the PRE-widening scope (`index_write_stored_type(node,
    /// scope)`), then the caller widens the receiver and inserts it, exactly
    /// the reference's order.
    ///
    /// The lowering's `operand` flag is the port's spelling of the
    /// reference's joined-position discipline: inside a loop body (or any
    /// recovery-joined carrier) the reference's re-entry scope join erases
    /// the `h[k] -> stored` narrowing before ANY later statement reads it —
    /// not just at the loop's continuation (rigor-rs#325). Probed on the
    /// oracle: `h = {}; for x in [1]; h[:a] ||= "s"; h[:a].nope; end` is
    /// SILENT in the reference, while the same shape in an `if` arm
    /// (`if true; h[:a] ||= "s"; h[:a].nope; end`) and in a rescue arm both
    /// fire — an arm is a single joined edge, so its interior keeps the
    /// record, but a loop body re-joins at every point. A record minted in
    /// such a position would be a fact the reference does not have, so the
    /// mint is declined, exactly as the legacy `collect_indexed_flow` skips
    /// the write.
    fn indexed_or_write_record(
        &mut self,
        node: NodeId,
        scope: &Scope,
    ) -> Option<(ChainReceiverKind, String, Scalar, TypeId)> {
        let Node::IndexWrite {
            receiver: Some(receiver),
            indices,
            value,
            compound: Compound::Or,
            operand,
            ..
        } = self.ast.get(node)
        else {
            return None;
        };
        if !*operand || indices.len() != 1 {
            return None;
        }
        let (receiver, indices, value) = (*receiver, indices.clone(), *value);
        // The reference's `stable_receiver` also admits an ivar
        // (`scope.rb:2552` via `IndexedNarrowing`), but the port's three flat
        // `[]` readers are local-only (`call_dispatch`, `nilable`,
        // `record_guards`), so recording an ivar slot here would be a fact no
        // consumer can read. Ivar slots wait for the slice that ports those
        // readers.
        let Node::LocalVariableRead { name, .. } = self.ast.get(receiver) else {
            return None;
        };
        let (kind, name) = (ChainReceiverKind::Local, name.clone());
        let key = crate::flow_writes::stable_index_key(self.ast.get(indices[0]))?;
        let scalar = crate::expr_type::shape_key_to_scalar(&key)?;
        // `rvalue_rebinds_receiver?`: a store whose rvalue writes the receiver
        // went to the object it named BEFORE that write, so the slot fact
        // would describe the wrong object (issue #1218).
        if written_variables(self.ast, value).contains(&name) {
            return None;
        }
        let receiver_ty = type_of_in_scope(self.ast, self.typer, receiver, scope, self.interner);
        if !self.fully_tracked_receiver_type(receiver_ty)
            || !self.verbatim_slot(receiver_ty, &scalar)
        {
            return None;
        }
        let env = scope.type_env();
        let stored = self.typer.index_write_value_type(
            self.ast,
            receiver,
            &indices,
            value,
            &Compound::Or,
            &env,
            self.interner,
        );
        Some((kind, name, scalar, stored))
    }

    /// `IndexedNarrowing.element_address` (`indexed_narrowing.rb:246`) as
    /// the lowered arena exposes it: the `(root, literal key)` a mutator's
    /// receiver names, when that receiver is a single-argument `[]` read on
    /// a stable local — or the compound index write whose value is that
    /// element, `(h[k] ||= []) << x` (the reference's
    /// `ELEMENT_WRITE_NODES` arm). `None` for every other receiver shape.
    fn element_slot_address(&self, elem: NodeId) -> Option<(String, Scalar)> {
        let (root, args) = match self.ast.get(elem) {
            Node::Call {
                receiver: Some(root),
                method,
                args,
                block_body,
                ..
            } if method == "[]" && args.len() == 1 && block_body.is_empty() => (*root, args),
            Node::IndexWrite {
                receiver: Some(root),
                indices,
                ..
            } if indices.len() == 1 => (*root, indices),
            _ => return None,
        };
        let Node::LocalVariableRead { name, .. } = self.ast.get(root) else {
            return None;
        };
        let key = crate::flow_writes::stable_index_key(self.ast.get(args[0]))?;
        let scalar = crate::expr_type::shape_key_to_scalar(&key)?;
        Some((name.clone(), scalar))
    }

    /// `IndexedNarrowing.widen_mutated_slot` (`indexed_narrowing.rb:214`,
    /// the element half of `invalidate_after_call`, :131): a `[]=` or shape
    /// mutator whose receiver is the element a `(root, key)` record covers
    /// — `h[:a] << 2`, `h[:a][:x] = v`, `(h[:a] ||= []) << x` — changes
    /// the object the record claims, so the record is widened as the
    /// mutator widens that value (`widen_for_mutator` — memberwise for a
    /// union: `"s" | 1 << 2` keeps the `1` and widens the `"s"` to
    /// `String`), floored to `String` when a String mutator merely
    /// rewrites an all-String slot (`string_slot_floor`), and dropped when
    /// the widening declines. Without it the re-materialized record would
    /// outlive the mutation the legacy flat-env replay already widened.
    fn widen_mutated_slot(&mut self, node: NodeId, post_scope: &mut Scope) {
        let Node::Call {
            receiver: Some(elem),
            method,
            ..
        } = self.ast.get(node)
        else {
            return;
        };
        if method != "[]=" && !crate::flow_writes::is_shape_mutator(method) {
            return;
        }
        let Some((name, key)) = self.element_slot_address(*elem) else {
            return;
        };
        let Some(recorded) = post_scope.indexed_narrowing(ChainReceiverKind::Local, &name, &key)
        else {
            return;
        };
        // An ITERATED position (a `while`/`until`/`for` body, a
        // `Kernel#loop` block) may run its mutation zero or many times, so
        // the record never serves a later read there — the oracle is silent
        // both inside the body and after the loop, while the same store
        // straight-line or in an `if` arm serves the widened record. The
        // legacy replay's "a call that may not have run" arm removed the
        // flat-env record for exactly this shape; the evaluator's half of
        // the switch must keep that discipline or the splice would
        // re-materialize a record the reference no longer has
        // (rigor-rs#407 row 1).
        if self.iterated_depth > 0 {
            *post_scope =
                post_scope.without_indexed_narrowing(ChainReceiverKind::Local, &name, &key);
            return;
        }
        let widened = self
            .typer
            .widen_mutated_binding(recorded, method, &[], self.interner)
            .or_else(|| self.typer.string_slot_floor(recorded, method, self.interner));
        *post_scope = match widened {
            Some(ty) => {
                post_scope.with_indexed_narrowing(ChainReceiverKind::Local, &name, &key, ty)
            }
            None => post_scope.without_indexed_narrowing(ChainReceiverKind::Local, &name, &key),
        };
    }

    fn widen_variable_binding(
        &mut self,
        scope: Scope,
        name: &str,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> Scope {
        let Some(binding) = variable_binding(&scope, name) else {
            return scope;
        };
        let literal_carrier = matches!(
            self.interner.get(binding),
            Type::Tuple(_) | Type::HashShape(_, _)
        );
        let synthesised = MUTATION_CONTENT_SWITCH_DEFAULT
            && !name.starts_with('@')
            && !name.starts_with('$')
            && scope.construction_fact(name, ConstructionFact::Synthesised);
        let Some(widened) = self.typer.widen_mutated_carrier(
            binding,
            method,
            arg_types,
            self.interner,
            synthesised,
        ) else {
            return scope;
        };
        if MUTATION_CONTENT_SWITCH_DEFAULT {
            let mut scope = rebind_mutated_variable(&scope, name, widened);
            if literal_carrier && scope.collection_class(name).is_some() {
                scope = scope.with_construction_fact(name, ConstructionFact::Grown);
            }
            scope
        } else {
            rebind_variable(&scope, name, widened)
        }
    }

    /// `ElementReadWidening.widen_element_read` (element_read_widening.rb):
    /// a content mutator whose receiver is an element-read chain rooted at
    /// a local (`a.first << 1`, `c[0][0] << 1`, `h.dig(:k) << 1`) rebuilds
    /// the container one step inside and writes it back through
    /// `with_mutated_local`. `None` from `widen_through_path` leaves the
    /// binding standing (`a = [1]; a[0] << 2` keeps `[1]`: `Integer#<<`
    /// mutates nothing). A nested call under a certainly-nil safe-nav
    /// (`unevaluated_operand`) does not write: the argument never ran.
    fn widen_element_read(
        &mut self,
        node: NodeId,
        post_scope: Scope,
        arg_types: &[Option<TypeId>],
    ) -> Scope {
        if self.unevaluated_operand > 0 {
            return post_scope;
        }
        let span = self.ast.get(node).span();
        let Some((name, steps)) = self.ast.element_read_path(span) else {
            return post_scope;
        };
        let name = name.to_string();
        let steps = steps.to_vec();
        let send = crate::flow_writes::literal_send_target(self.ast, self.ast.get(node));
        let offset = usize::from(send.is_some());
        let method = match self.ast.get(node) {
            Node::Call { method, .. } => send.unwrap_or_else(|| method.clone()),
            _ => return post_scope,
        };
        let mut post = post_scope;
        if ELEMENT_READ_SWITCH_DEFAULT {
            let args = arg_types.get(offset..).unwrap_or(arg_types);
            if let Some(binding) = post.local(&name) {
                if let Some(widened) = self.typer.widen_through_path(
                    binding,
                    &steps,
                    &method,
                    args,
                    self.interner,
                ) {
                    post = post.with_mutated_local(&name, widened);
                }
            }
        }
        // S11e: `f[0] << 2` names no bare-local receiver, so the named
        // `floor_after_call` path never sees `f`. The element-read root is
        // the object a copy `g = f` shares; floor those copies as PART.
        self.floor_alias_copies(post, &name, &method, span, true)
    }

    /// `synthesised_write?` (statement_evaluator.rb:1395): a collection
    /// literal or core constructor whose local may not escape.
    fn synthesised_write(
        &self,
        value: NodeId,
        rhs: TypeId,
        name: &str,
        scope: &Scope,
    ) -> bool {
        let Some(class_name) = self.constructed_carrier_class(rhs) else {
            return false;
        };
        if !self.synthesised_construction(value, class_name) {
            return false;
        }
        let Some(frame) = scope.match_frame() else {
            return false;
        };
        !construction_escaped(self.typer.source, self.ast, frame.body(), name, class_name)
    }

    fn synthesised_construction(&self, value: NodeId, class_name: &str) -> bool {
        match self.ast.get(value) {
            Node::ArrayLit { .. } => class_name == "Array",
            Node::HashLit { .. } => class_name == "Hash",
            Node::Call {
                receiver: Some(receiver),
                method,
                ..
            } if method == "new" || method == "[]" => {
                // `core_constructor_call?` (statement_evaluator.rb:1414):
                // the constant receiver must resolve to the core class
                // itself — a qualified path lowers with its full spelling
                // (`Admin::Set`), so a spelling match on the full name
                // admits only the core class's own constructor.
                matches!(
                    self.ast.get(*receiver),
                    Node::ConstantRead { name, .. } if name.as_str() == class_name
                )
            }
            _ => false,
        }
    }

    /// `constructed_carrier_class` (statement_evaluator.rb:1423).
    fn constructed_carrier_class(&self, ty: TypeId) -> Option<&'static str> {
        match self.interner.get(ty) {
            Type::Tuple(_) => Some("Array"),
            Type::HashShape(_, _) => Some("Hash"),
            Type::Nominal { class, .. } => {
                match self.typer.index.class_name_for_id(*class) {
                    Some("Array") => Some("Array"),
                    Some("Hash") => Some("Hash"),
                    Some("Set") => Some("Set"),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn shape_carrier_class(&self, ty: TypeId) -> Option<&'static str> {
        let members = match self.interner.get(ty) {
            Type::Tuple(_) => return Some("Array"),
            Type::HashShape(_, _) => return Some("Hash"),
            Type::Union(members) => members,
            _ => return None,
        };
        let mut class = None;
        for &member in members.iter() {
            let member_class = match self.interner.get(member) {
                Type::Tuple(_) => "Array",
                Type::HashShape(_, _) => "Hash",
                _ => return None,
            };
            if class.is_some_and(|class| class != member_class) {
                return None;
            }
            class = Some(member_class);
        }
        class
    }

    /// `for` writes no fixpoint, so UntypedRejoin reads the collection/body as
    /// its arm set. The index target is syntactically a write even though the
    /// lowered tree stores it outside the arena.
    fn for_exit(
        &mut self,
        post_coll: &Scope,
        continuation: Scope,
        body: &[NodeId],
        extra_written: &[String],
    ) -> Scope {
        let mut written = HashSet::new();
        for &stmt in body {
            written.extend(written_variables(self.ast, stmt));
        }
        written.extend(extra_written.iter().cloned());
        self.untyped_rejoin_except(&continuation, post_coll, body, &written)
    }

    /// `later_for_pass_values` (:4139): when a break is present, one unrecorded
    /// pass from widened entry+exit bindings collects values reachable only on
    /// later iterations. The continuation itself remains the first pass's.
    fn later_for_pass_values(
        &mut self,
        body: &[NodeId],
        body_entry: &Scope,
        body_scope: &Scope,
        jumps: &LoopJumps,
    ) -> Vec<TypeId> {
        if jumps.breaks.is_none() {
            return Vec::new();
        }
        let (names, body_first) = self.loop_rebound_names(body, body_entry);
        let mut bindings = HashMap::new();
        for name in names {
            if body_first.contains(&name) {
                continue;
            }
            let mut parts = Vec::new();
            if let Some(ty) = self.bound_type(body_entry, &name) {
                parts.push(ty);
            }
            if let Some(ty) = self.bound_type(body_scope, &name) {
                parts.push(ty);
            }
            if parts.is_empty() {
                continue;
            }
            let joined = parts
                .into_iter()
                .reduce(|acc, ty| combinator_union(self.interner, acc, ty))
                .expect("non-empty parts");
            bindings.insert(
                name,
                self.typer.widen_value_pinned(joined, self.interner),
            );
        }
        if bindings.is_empty() {
            return Vec::new();
        }
        let mut entry = body_entry.clone();
        for (name, ty) in &bindings {
            entry = self.bind_capture(&entry, name, *ty);
        }
        self.loop_iteration(body, &entry, jumps, false, true).3
    }

    /// `loop_body_local_writes`'s partition, exposed for the `for` continuation
    /// where no fixpoint consumes the body-first set separately.
    fn loop_body_local_writes(&self, body: &[NodeId], base_scope: &Scope) -> (Vec<String>, Vec<String>) {
        let mut pre_existing = Vec::new();
        let mut body_first = Vec::new();
        for name in loop_local_write_names(self.ast, body) {
            if pre_existing.contains(&name) || body_first.contains(&name) {
                continue;
            }
            if base_scope.local(&name).is_some() {
                pre_existing.push(name);
            } else {
                body_first.push(name);
            }
        }
        (pre_existing, body_first)
    }

    /// `for_value` (:4163): core `each` answers its receiver unless a
    /// `break` value joins it. When the body may mutate the collection the
    /// answer is the reference's shape-erased collection rather than the
    /// literal shape; DeepErasure's element-alias half remains S11c machinery
    /// and is explicitly deferred through `ContentJoin` where its local
    /// mutation envelope is visible.
    #[allow(clippy::too_many_arguments)]
    fn for_value(
        &mut self,
        node: NodeId,
        collection: NodeId,
        coll_type: TypeId,
        continuation: &Scope,
        body: &[NodeId],
        index: &[(String, Span)],
        collection_may_mutate: bool,
        break_values: Vec<TypeId>,
    ) -> TypeId {
        let each_value = if self.each_answers_self(coll_type) {
            self.for_collection_after(
                node,
                collection,
                coll_type,
                continuation,
                body,
                index,
                collection_may_mutate,
            )
        } else {
            self.interner.untyped()
        };
        break_values
            .into_iter()
            .fold(each_value, |acc, value| combinator_union(self.interner, acc, value))
    }

    /// `for_collection_after` (:4178), without DeepErasure's element-alias
    /// widening. A mutation-capable body erases tuple/hash shapes and value
    /// pins; when the collection is an unrebound local or ivar, its
    /// continuation binding joins as the second evidence arm.
    #[allow(clippy::too_many_arguments)]
    fn for_collection_after(
        &mut self,
        node: NodeId,
        collection: NodeId,
        coll_type: TypeId,
        continuation: &Scope,
        body: &[NodeId],
        index: &[(String, Span)],
        may_mutate: bool,
    ) -> TypeId {
        if !may_mutate {
            return coll_type;
        }
        self.defer(node, DeferredKind::ContentJoin);
        let mut types = vec![self.shape_erased_collection(coll_type)];
        if let Some(name) = self.for_collection_variable(collection, body, index) {
            if let Some(bound) = self.bound_type(continuation, &name) {
                types.push(self.shape_erased_collection(bound));
            }
        }
        types
            .into_iter()
            .reduce(|acc, ty| combinator_union(self.interner, acc, ty))
            .unwrap_or(coll_type)
    }

    /// `for_collection_variable` (:4210): the local/ivar being iterated, only
    /// while neither the index nor the body rebinds that variable itself.
    fn for_collection_variable(
        &self,
        collection: NodeId,
        body: &[NodeId],
        index: &[(String, Span)],
    ) -> Option<String> {
        let name = match self.ast.get(collection) {
            Node::LocalVariableRead { name, .. } => name.clone(),
            Node::VariableRead { name, .. } if name.starts_with('@') && !name.starts_with("@@") => {
                name.clone()
            }
            _ => return None,
        };
        if index.iter().any(|(written, _)| *written == name) {
            return None;
        }
        let mut written = HashSet::new();
        for &stmt in body {
            written.extend(written_variables(self.ast, stmt));
        }
        (!written.contains(&name)).then_some(name)
    }

    /// `shape_erased_collection` (:4222) for the port's carriers. Tuple and
    /// HashShape erase to nominal Array/Hash with value pins widened;
    /// refinements erase through their base and unions erase memberwise.
    fn shape_erased_collection(&mut self, ty: TypeId) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Tuple(_) | Type::HashShape(_, _) => self
                .typer
                .shape_erased_nominal(self.interner, ty)
                .unwrap_or(ty),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.shape_erased_collection(base)
            }
            Type::Union(members) => {
                let erased: Vec<TypeId> = members
                    .into_iter()
                    .map(|member| self.shape_erased_collection(member))
                    .collect();
                erased
                    .into_iter()
                    .reduce(|acc, member| combinator_union(self.interner, acc, member))
                    .unwrap_or(ty)
            }
            _ => ty,
        }
    }

    /// `each_answers_self?` (:4311). Tuple/HashShape carriers and the core
    /// nominal Array/Hash/Range are self-returning; unions must agree.
    fn each_answers_self(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Nominal { class, .. } => matches!(
                self.typer.index.class_name_for_id(*class),
                Some("Array" | "Hash" | "Range")
            ),
            Type::Refined { base, .. } | Type::Difference { base, .. } => self.each_answers_self(*base),
            Type::Union(members) => members.iter().all(|&member| self.each_answers_self(member)),
            _ => false,
        }
    }

    /// `CapturedLocals.bound_type` for the names the loop machinery tracks.
    fn bound_type(&self, scope: &Scope, name: &str) -> Option<TypeId> {
        if name.starts_with('$') {
            scope.global(name)
        } else if name.starts_with("@@") {
            scope.cvar(name)
        } else if name.starts_with('@') {
            scope.ivar(name)
        } else {
            scope.local(name)
        }
    }

    /// `CapturedLocals.bind` without the optimistic/declaration marks S11 owns.
    fn bind_capture(&mut self, scope: &Scope, name: &str, ty: TypeId) -> Scope {
        if name.starts_with('$') {
            scope.with_global(name, ty)
        } else if name.starts_with("@@") {
            scope.with_cvar(name, ty)
        } else if name.starts_with('@') {
            scope.with_ivar(name, ty)
        } else {
            scope.with_local(name, ty)
        }
    }

    /// `untyped_rejoin` with an explicit extra-written set for writes the
    /// lowered arena keeps structurally rather than as nodes (a `for` index).
    fn untyped_rejoin_except(
        &self,
        joined: &Scope,
        entry: &Scope,
        arms: &[NodeId],
        extra_written: &HashSet<String>,
    ) -> Scope {
        let mut written = extra_written.clone();
        for &arm in arms {
            written.extend(written_variables(self.ast, arm));
        }
        let mut replacements = Vec::new();
        for (name, joined_ty) in joined.local_entries() {
            let Some(entry_ty) = entry.local(&name) else {
                continue;
            };
            if !self.untyped_type(entry_ty) || written.contains(&name) {
                continue;
            }
            let Type::Union(members) = self.interner.get(joined_ty) else {
                continue;
            };
            if members
                .iter()
                .any(|&member| matches!(self.interner.get(member), Type::Dynamic(_)))
            {
                replacements.push((name, entry_ty));
            }
        }
        joined.with_rejoined_locals(&replacements)
    }

    /// Issue #3118 / #4091 — `StatementEvaluator#bind_exited`
    /// (`ExitedArmLocals.bind`) onto the evaluator [`Scope`], recording the
    /// newly bound names for the def-body check-env splice.
    fn bind_exited_scope(
        &mut self,
        continuation: Scope,
        exited: &Scope,
        arm: &[NodeId],
        branch: NodeId,
        certain: bool,
    ) -> Scope {
        let typer = self.typer;
        let ast = self.ast;
        let (scope, bound) = crate::exited_arm_locals::bind_scope(
            typer, ast, branch, arm, &continuation, exited, certain, self.interner,
        );
        if !bound.is_empty() {
            let span = ast.get(branch).span();
            for name in bound {
                self.exited_locals.push((span, name));
            }
        }
        scope
    }

    /// `eval_if` / `eval_unless` (statement_evaluator.rb:2289/:2331). The
    /// branch-join mechanics are ported, `eval_with_edges` supplies S5's
    /// truthy/falsey entries, and the post-join untyped rejoin is the small
    /// local-only correction the reference applies at the same merge.
    fn eval_if(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        then_body: &[NodeId],
        else_body: &[NodeId],
        is_unless: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let (pred_type, post_pred, truthy_scope, falsey_scope) =
            self.eval_with_edges(predicate, scope);

        let guard = version_guard::guard_truthiness(self.ast, predicate);
        let certainty = guard.or_else(|| {
            // `branch_certainty` consults `optimistic_carrier?` before trusting
            // the type: a predicate carrying an `OptimisticOrigin` mark is a
            // bet, not proof, so both edges stay live.
            if crate::optimistic_origin::resolve(
                self.ast,
                predicate,
                &post_pred,
                self.typer,
                self.interner,
            )
            .is_some()
            {
                None
            } else {
                self.typer.predicate_certainty(pred_type, self.interner)
            }
        });
        if let Some(truthy) = certainty {
            // `live_branch_for_if` / `live_branch_for_unless`. Without S5's
            // operand-aware edge scopes the live branch starts at post_pred,
            // which is exactly the reference's non-and/or fast path.
            let live_is_then = if is_unless { !truthy } else { truthy };
            let live_body = if live_is_then { then_body } else { else_body };
            let dead_body = if live_is_then { else_body } else { then_body };
            self.dead.extend(dead_body.iter().copied());
            // `live_branch_scopes` (:2398): ordinarily the post-predicate
            // scope, but the operand-aware edge under an effect-bearing
            // `&&`/`||`. `eval_with_edges` already makes the ordinary edges
            // identical to post_pred, so selecting by polarity is exact here.
            let live_entry = if truthy { &truthy_scope } else { &falsey_scope };
            let live = self.eval_branch_or_nil(live_body, live_entry);
            // The reference reads `node.statements` here even when the live
            // arm was the absent/present else (:2302). That oddity matters to
            // the edge selection and is ported deliberately.
            if else_body.is_empty()
                && exits::branch_terminates_body(self.ast, then_body, live.0, self.interner)
            {
                let continuation = if is_unless {
                    truthy_scope
                } else {
                    falsey_scope
                };
                return (live.0, continuation);
            }
            return live;
        }

        let (then_entry, else_entry) = if is_unless {
            (&falsey_scope, &truthy_scope)
        } else {
            (&truthy_scope, &falsey_scope)
        };
        let (then_type, then_scope) = self.eval_branch_or_nil(then_body, then_entry);
        let (else_type, else_scope) = self.eval_branch_or_nil(else_body, else_entry);
        let result_type = combinator_union(self.interner, then_type, else_type);

        // Early-return narrowing, `eval_if`/:2313 and `eval_unless`/:2349.
        if else_body.is_empty()
            && exits::branch_terminates_body(self.ast, then_body, then_type, self.interner)
        {
            let continuation = if is_unless {
                truthy_scope
            } else {
                falsey_scope
            };
            let certain = exits::branch_certainly_exits_body(self.typer, self.ast, then_body);
            let continuation =
                self.bind_exited_scope(continuation, &then_scope, then_body, node, certain);
            return (result_type, continuation);
        }

        // Symmetric else/elsif termination. The reference passes the raw
        // subsequent node here, not a synthesized statement list.
        let else_terminates =
            !then_body.is_empty() && self.subsequent_terminates(else_body, else_type);
        let certain_exit = !else_body.is_empty()
            && exits::branch_certainly_exits_body(self.typer, self.ast, then_body);
        let unconditional_exit = !else_body.is_empty()
            && exits::branch_unconditionally_exits_body(self.ast, then_body);
        let both_arms_bottom = matches!(self.interner.get(then_type), Type::Bottom)
            && matches!(self.interner.get(else_type), Type::Bottom);
        let legacy_gate = exits::switch_on() || !both_arms_bottom;
        let reference_early1 = else_terminates;
        let reference_early2 = certain_exit;
        let legacy_early1 = else_terminates && legacy_gate;
        let legacy_early2 = legacy_gate
            && !else_body.is_empty()
            && (certain_exit || (!exits::switch_on() && unconditional_exit));
        let else_certain = reference_early1
            && exits::branch_certainly_exits_body(self.typer, self.ast, else_body);
        if reference_early1 && legacy_early1 {
            let scope =
                self.bind_exited_scope(then_scope, &else_scope, else_body, node, else_certain);
            return (result_type, scope);
        }
        if reference_early2 && legacy_early2 {
            let scope =
                self.bind_exited_scope(else_scope, &then_scope, then_body, node, true);
            return (result_type, scope);
        }

        let joined = then_scope.join_with_nil_injection(&else_scope, self.interner);
        let arms: Vec<NodeId> = then_body
            .iter()
            .chain(else_body.iter())
            .copied()
            .collect();
        let untyped_joined = self.untyped_rejoin(&joined, &post_pred, &arms);
        let reference_scope = if reference_early1 {
            self.bind_exited_scope(
                then_scope.clone(),
                &else_scope,
                else_body,
                node,
                else_certain,
            )
        } else if reference_early2 {
            self.bind_exited_scope(else_scope.clone(), &then_scope, then_body, node, true)
        } else {
            untyped_joined.clone()
        };
        let legacy_scope = if legacy_early1 {
            then_scope
        } else if legacy_early2 {
            else_scope
        } else {
            let mut scope = untyped_joined;
            if !exits::switch_on() {
                match (
                    matches!(self.interner.get(then_type), Type::Bottom),
                    matches!(self.interner.get(else_type), Type::Bottom),
                ) {
                    (true, false) => scope = scope.with_guard_evidence_from(&else_scope),
                    (false, true) => scope = scope.with_guard_evidence_from(&then_scope),
                    _ => {}
                }
            }
            scope
        };
        (
            result_type,
            reference_scope.with_legacy_fact_fields_from(&legacy_scope),
        )
    }

    /// `branch_terminates?(node.subsequent, else_type)`: an `elsif` is the
    /// nested If node, a direct else is the reference's raw ElseNode. The
    /// lowering stores that subsequent as the single element of `else_body`.
    fn subsequent_terminates(&mut self, else_body: &[NodeId], else_type: TypeId) -> bool {
        match else_body {
            [] => false,
            [subsequent] => {
                exits::branch_terminates(self.ast, *subsequent, else_type, self.interner)
            }
            // Not a shape the current lowering produces. The raw subsequent is
            // never a multi-statement list in Prism, so do not invent one.
            _ => false,
        }
    }

    /// `eval_case` (statement_evaluator.rb:2438), for `case`/`when`. Clause
    /// matching uses S5's class/regexp/range edge machinery; pattern matching
    /// still declines. The part that moves locals is ported too: code-running
    /// `when` tests are evaluated in clause order, subjectless conditions run
    /// through the predicate-edge walker, bodies enter from the nil-injected
    /// test-exit join, and branch post-scopes use the reference's Bot filter.
    /// `case`/`in` declines rather than reconstructing pattern bindings.
    fn eval_case(
        &mut self,
        node: NodeId,
        predicate: Option<NodeId>,
        branches: &[NodeId],
        else_body: &[NodeId],
        has_else: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let post_pred = if let Some(predicate) = predicate {
            self.evaluate(predicate, scope).1
        } else {
            scope.clone()
        };
        let mut falsey_scope = post_pred.clone();
        let mut results: Vec<(TypeId, Scope)> = Vec::new();
        let mut saw_pattern = false;
        // A `case` with a subject owns one extra narrowing mechanism per
        // `when` clause. The bit stays true only while every such clause is
        // covered by the S5 catalogue; unread condition families keep their
        // conservative scopes and re-add the defer marker.
        let mut subject_narrowing_complete = true;
        // `subject_when_scopes` returns its `rebound` bit to the case walker:
        // once one test may have rebound the subject, no LATER clause narrows
        // it either. This is not per-clause state.
        let mut subject_rebound = false;

        for &branch in branches {
            let shaped = self.ast.get(branch).clone();
            match shaped {
                Node::When {
                    conditions, body, ..
                } => {
                    // Issue #1359 (`:2498`): a clause's conditions run before
                    // its body and before every later clause, and the walk
                    // types them without evaluating them, so a reader there
                    // forgets `$_` on the running falsey edge.
                    if MATCH_FRAME_SWITCH_DEFAULT {
                        falsey_scope =
                            crate::match_rebinding::forget_if_set(self.ast, falsey_scope, &[&conditions]);
                    }
                    // ADR-47 WD2's clause-entry record: the first condition is
                    // the node downstream rules read, even though S5 will own
                    // the edge that produced it.
                    if let Some(&first) = conditions.first() {
                        self.record_entry(first, &falsey_scope);
                    }
                    let mut clause_covered = true;
                    let body_entry = if let Some(subject) = predicate {
                        if subject_rebound
                            || conditions
                                .iter()
                                .any(|&condition| self.when_test_runs_code(condition))
                        {
                            // `subject_when_scopes` (:2562): each test that runs
                            // code is evaluated in order, the body joins their
                            // exits, and the next clause starts from the last exit.
                            // Class narrowing is then applied over the joined
                            // body entry and the final after-test scope.
                            let mut after = falsey_scope.clone();
                            let mut test_exits = Vec::new();
                            let subject_key = self.case_subject_key(subject);
                            let mut rebound = subject_rebound;
                            for &condition in &conditions {
                                let before = after.clone();
                                let before_binding = self.case_subject_binding(subject, &before);
                                let (_, post_test) = self.evaluate(condition, &after);
                                after = post_test;
                                if let Some(key) = subject_key.as_deref() {
                                    rebound |= before_binding
                                        != self.case_subject_binding(subject, &after);
                                    rebound |= written_variables(self.ast, condition).contains(key);
                                    rebound |= has_opaque_write(self.ast, condition);
                                    // The exact `InterveningIvarReset` /
                                    // `GlobalWriterReach` / `GuardRebinding`
                                    // proofs are later call-effect machinery.
                                    // Until then any code-running test is a
                                    // conservative rebind of a non-local or
                                    // constant subject; locals cannot be
                                    // rebound through a call.
                                    rebound |= self.when_test_runs_code(condition)
                                        && ((key.starts_with('@') && !key.starts_with("@@"))
                                            || key.starts_with('$')
                                            || key.starts_with("::")
                                            || key
                                                .chars()
                                                .next()
                                                .is_some_and(|first| first.is_ascii_uppercase()));
                                }
                                test_exits.push(after.clone());
                            }
                            subject_rebound = rebound;
                            let joined_tests = self.reduce_scopes_with_nil_injection(&test_exits);
                            if rebound {
                                // A rebound subject is deliberately not
                                // re-narrowed. The precise may-write side of
                                // `when_test_rebinds_subject?` still belongs
                                // to the call-effect machinery, so keep the
                                // defer marker on every indirect-rebinding
                                // shape even though the direct-write answer is
                                // already correct. A global subject is the one
                                // slot the reference actively forgets here
                                // (`forget_called_global_subject`).
                                let (mut body_entry, mut after_test) = (joined_tests, after);
                                if subject_key.as_deref().is_some_and(|key| key.starts_with('$')) {
                                    let untyped = self.interner.untyped();
                                    if let Some(key) = subject_key.as_deref() {
                                        body_entry = body_entry.with_global(key, untyped);
                                        after_test = after_test.with_global(key, untyped);
                                    }
                                }
                                falsey_scope = after_test;
                                clause_covered = false;
                                body_entry
                            } else {
                                let (body_scope, _, body_covered) =
                                    self.case_when_scopes(subject, &conditions, &joined_tests);
                                let (_, next_falsey, falsey_covered) =
                                    self.case_when_scopes(subject, &conditions, &after);
                                falsey_scope = next_falsey;
                                clause_covered = body_covered && falsey_covered;
                                // A non-local subject can be rebindable through
                                // a call (`InterveningIvarReset`,
                                // `GlobalWriterReach`, `GuardRebinding`). S5
                                // narrows the class edges here but does not
                                // pretend that reachability proof is ported.
                                if subject_key.as_deref().is_some_and(|key| {
                                    (key.starts_with('@') && !key.starts_with("@@"))
                                        || key.starts_with('$')
                                        || key
                                            .chars()
                                            .next()
                                            .is_some_and(|first| first.is_ascii_uppercase())
                                        || key.starts_with("::")
                                }) {
                                    clause_covered = false;
                                }
                                body_scope
                            }
                        } else {
                            // Code-free tests are not evaluated at all
                            // (`subject_when_scopes`, :2564-2566); the two
                            // clause edges are exactly `case_when_scopes`.
                            let (body_scope, next_falsey, covered) =
                                self.case_when_scopes(subject, &conditions, &falsey_scope);
                            falsey_scope = next_falsey;
                            clause_covered = covered;
                            body_scope
                        }
                    } else {
                        // `subjectless_when_scopes` (:2696): the next clause is
                        // the running falsey edge; the body joins truthy edges.
                        // Each condition's own `eval_with_edges` carries its
                        // narrowing support bit, so no extra case-level defer
                        // is needed for this form.
                        let mut running_falsey = falsey_scope.clone();
                        let mut truthy_edges = Vec::new();
                        for &condition in &conditions {
                            let (_, _, truthy, falsey) =
                                self.eval_with_edges(condition, &running_falsey);
                            truthy_edges.push(truthy);
                            running_falsey = falsey;
                        }
                        falsey_scope = running_falsey.clone();
                        if truthy_edges.is_empty() {
                            running_falsey
                        } else {
                            self.reduce_scopes_with_nil_injection(&truthy_edges)
                        }
                    };
                    if predicate.is_some() && !conditions.is_empty() && !clause_covered {
                        self.defer(branch, DeferredKind::NarrowingEdges);
                        subject_narrowing_complete = false;
                    }
                    let mut body_entry = body_entry;
                    if !clause_covered {
                        if let Some(subject) = predicate {
                            if let Some(name) = self.case_subject_local_name(subject) {
                                // An unread case condition family may be exactly
                                // the edge that removes nil in the reference.
                                // Keep the subject precise only for other
                                // readers; a dependent bare-local reader must
                                // decline rather than treat the wide type as
                                // exact.
                                body_entry = body_entry.with_declined_local(&name);
                                falsey_scope = falsey_scope.with_declined_local(&name);
                            }
                        }
                    }

                    // `results << sub_eval(branch, body_scope)` records the
                    // When node itself before `eval_when_or_in` threads its body.
                    self.record_entry(branch, &body_entry);
                    let result = self.eval_statements(&body, &body_entry);
                    results.push(result);
                }
                Node::BeginRescue { body, clauses, .. } if clauses.is_empty() => {
                    // The `in` carrier's first child is the pattern. Pattern
                    // binding/narrowing is not reconstructed as a local write,
                    // and the lowered tree cannot distinguish an absent from an
                    // empty `case`/`in` else, so the whole construct declines.
                    if let Some(&pattern) = body.first() {
                        self.record_entry(pattern, &falsey_scope);
                    }
                    saw_pattern = true;
                    let arm_body = body.get(1..).unwrap_or(&[]);
                    let bare_class = predicate.and_then(|subject| {
                        body.first().filter(|&&pattern| {
                            matches!(self.ast.get(pattern), Node::ConstantRead { .. })
                        }).map(|&pattern| (subject, pattern))
                    });
                    let declined_entry = if let Some((subject, pattern)) = bare_class {
                        let (body_scope, next_falsey, _) =
                            self.case_when_scopes(subject, &[pattern], &falsey_scope);
                        falsey_scope = next_falsey;
                        body_scope.with_declined()
                    } else {
                        self.defer(branch, DeferredKind::PatternBindings);
                        falsey_scope.with_declined()
                    };
                    self.record_entry(branch, &declined_entry);
                    let result = self.eval_statements(arm_body, &declined_entry);
                    results.push(result);
                }
                _ => {
                    let result = self.evaluate(branch, &falsey_scope.with_declined());
                    results.push(result);
                }
            }
        }

        let else_result = self.eval_statements(else_body, &falsey_scope);
        // `case`/`when` without else has a real no-match nil path. For a
        // pattern case with no visible else the raising no-match path is Bot;
        // because the lowering cannot separate absent from empty else there,
        // the already-declined pattern arm determines the poison either way.
        // `Narrowing.exhausted_when_case?` (upstream #3446): a `case`/`when`
        // with no `else` whose subject slot reads `Bot` in the falsey scope
        // past the last clause has no "nothing matched" path, so neither the
        // `nil` arm nor that scope joins. The slot is the reference's
        // `case_subject_slot` (local, ivar, global or constant read, or a
        // local/ivar write); an inferred parameter's `Bot` proves nothing.
        // An empty `else` is a present arm (`has_else`), not an absent one.
        let no_else_when = !has_else
            && else_body.is_empty()
            && !saw_pattern
            && !branches.is_empty();
        let mut exhausted_when_case = false;
        let mut undecided_when_case = false;
        if let Some(subject) = predicate.filter(|_| no_else_when) {
            let slot_current = {
                let mut narrowing = Narrowing::new(self.ast, self.typer, &mut *self.interner)
                    .with_case_types(Some(&self.active_ivar_seeds), Some(&self.global_seeds));
                narrowing.case_subject_current(subject, &falsey_scope)
            };
            if let Some(current) = slot_current {
                let port_wide = matches!(
                    self.interner.get(current),
                    Type::Dynamic(_) | Type::Top
                );
                let port_declined = self
                    .case_subject_local_name(subject)
                    .is_some_and(|name| falsey_scope.local_declined(&name));
                if subject_narrowing_complete && !port_declined && !port_wide {
                    let mut narrowing = Narrowing::new(self.ast, self.typer, &mut *self.interner)
                        .with_case_types(Some(&self.active_ivar_seeds), Some(&self.global_seeds));
                    exhausted_when_case =
                        narrowing.case_exhausted_when(subject, &falsey_scope);
                } else {
                    // A subject the port reads wide (or whose narrowing is
                    // incomplete) cannot be decided from the port's own type.
                    // The reference's reach analysis tells a subject that is
                    // genuinely `Dynamic` (an untyped parameter, an unknown
                    // call's result, an unwritten ivar/global) from one the
                    // reference types precisely but the port declines (an
                    // RBS-union return, `Array#sample`, `bool`): only the
                    // former is safe to keep its `nil` arm on; the latter
                    // keeps the old untyped decline.
                    let reach = self.typer.case_subject_reach(self.ast, subject);
                    if reach.untyped && !reach.precise {
                        exhausted_when_case = false;
                    } else {
                        undecided_when_case = true;
                    }
                }
            }
            // A subject with no slot (`case o.kind`, `case ARGV[0]`, an
            // unwritten ivar the class never seeds) is never exhausted on the
            // reference; the `nil` arm stays.
        }
        let include_no_match_path =
            (!else_body.is_empty() || !saw_pattern) && !exhausted_when_case;
        if include_no_match_path {
            results.push(else_result);
        }

        let mut type_acc: Option<TypeId> = None;
        for (ty, _) in &results {
            type_acc = Some(match type_acc {
                None => *ty,
                Some(acc) => combinator_union(self.interner, acc, *ty),
            });
        }
        let mut result_type = type_acc.unwrap_or_else(|| self.interner.nil());
        if undecided_when_case {
            result_type = self.interner.untyped();
        }

        // `join_case_branch_scopes` (:2479). A When/In/Else node is not in the
        // syntactic exit predicate at the pin, so in practice this filter is
        // the type half: drop exactly the arms whose value type is Bot.
        let mut live: Vec<Scope> = results
            .iter()
            .filter(|(ty, _)| !matches!(self.interner.get(*ty), Type::Bottom))
            .map(|(_, scope)| scope.clone())
            .collect();
        if live.is_empty() {
            live = results.iter().map(|(_, scope)| scope.clone()).collect();
        }
        if predicate.is_some() && !subject_narrowing_complete {
            self.defer(node, DeferredKind::NarrowingEdges);
        }
        let mut joined = self.reduce_scopes_with_nil_injection(&live);
        // The reference passes the whole When/Else clause nodes to
        // UntypedRejoin: a write inside a code-running `when` test is an arm
        // write and suppresses rejoin exactly like a write in the body.
        let arms: Vec<NodeId> = branches
            .iter()
            .chain(else_body.iter())
            .copied()
            .collect();
        joined = self.untyped_rejoin(&joined, &post_pred, &arms);
        joined = joined.retain_class_facts_from(&post_pred);
        if undecided_when_case {
            // The no-match scope may not exist on the reference: a name a
            // clause writes holds neither the entry binding nor the
            // injected `nil` for certain.
            let untyped = self.interner.untyped();
            for &arm in &arms {
                for name in written_variables(self.ast, arm) {
                    if joined.local(&name).is_some() {
                        joined = joined.with_local(&name, untyped);
                    }
                }
            }
        }
        // Issue #3118 / #4091 — `join_case_branch_scopes` binds the locals
        // only an exited clause declares (`ExitedArmLocals.bind`).
        let ast = self.ast;
        for (i, (ty, scope)) in results.iter().enumerate() {
            if !matches!(self.interner.get(*ty), Type::Bottom) {
                continue;
            }
            let (arm, certain) = if i < branches.len() {
                let body = crate::exited_arm_locals::clause_body(ast, branches[i]);
                let certain = exits::branch_certainly_exits_body(self.typer, ast, body);
                (body, certain)
            } else {
                let certain = exits::branch_certainly_exits_body(self.typer, ast, else_body);
                (else_body, certain)
            };
            joined = self.bind_exited_scope(joined, scope, arm, node, certain);
        }
        if saw_pattern {
            joined = joined.with_declined();
            if else_body.is_empty()
                && !results.is_empty()
                && results
                    .iter()
                    .all(|(ty, _)| matches!(self.interner.get(*ty), Type::Bottom))
            {
                joined = joined.without_collection_classes();
            }
        }
        (result_type, joined)
    }

    /// `when_test_runs_code?` (:2590): an operand effect, or a call/super/yield/
    /// lambda anywhere in the test. The lowered tree represents super/yield as
    /// call-like nodes where it can; anything else is still safe because an
    /// unrecognized write is itself an operand effect.
    fn when_test_runs_code(&self, node: NodeId) -> bool {
        if self.has_operand_effect(node) {
            return true;
        }
        match self.ast.get(node) {
            Node::Call { .. } | Node::Lambda { .. } => true,
            shaped => children_of(shaped)
                .into_iter()
                .any(|child| self.when_test_runs_code(child)),
        }
    }

    /// `reduce_scopes_with_nil_injection` (:9769). Reduce order is immaterial
    /// in the reference; left-to-right keeps the construction deterministic.
    fn reduce_scopes_with_nil_injection(&mut self, scopes: &[Scope]) -> Scope {
        let Some((first, rest)) = scopes.split_first() else {
            return Scope::new(self.interner).with_declined();
        };
        rest.iter().fold(first.clone(), |acc, scope| {
            acc.join_with_nil_injection(scope, self.interner)
        })
    }

    /// `eval_and_or` (statement_evaluator.rb:4386). This is the
    /// statement/value-position entry point; it does not need the operator's
    /// predicate edges, but it still threads nested operands through
    /// `eval_with_edges` exactly as the reference does.
    fn eval_and_or(
        &mut self,
        node: NodeId,
        _left: NodeId,
        _right: NodeId,
        _is_and: bool,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let (ty, post, _, _) = self.and_or_with_edges(node, scope, false);
        (ty, post.retain_class_facts_from(scope))
    }

    /// `eval_with_edges` (:4449). The ordinary path evaluates the operand and
    /// then asks S5's shadow narrowing analyser for its truthy/falsey edge
    /// scopes. What is not narrowing — the operand-edge construction for an
    /// `&&`/`||` whose right side writes or jumps — is evaluator behaviour and
    /// stays in `and_or_with_edges`.
    fn eval_with_edges(&mut self, node: NodeId, entry: &Scope) -> (TypeId, Scope, Scope, Scope) {
        if self.and_or_right_effects(node) {
            // This path bypasses `evaluate` in the reference, which records the
            // operator explicitly before dispatching (`:4455`).
            self.record_entry(node, entry);
            self.defer(node, DeferredKind::AndOrRightEffects);
            return self.and_or_with_edges(node, entry, true);
        }
        let (ty, post) = self.evaluate(node, entry);
        let edges = self.predicate_edges(node, &post);
        (ty, post, edges.truthy, edges.falsey)
    }

    /// `and_or_right_effects?` (:4459) on the lowered tree. The port's
    /// operand-effect scan is conservative (it crosses barriers); a false
    /// positive only chooses the more precise operand-edge construction, while
    /// the join semantics stay the reference's.
    fn and_or_right_effects(&self, node: NodeId) -> bool {
        let Node::Logical { left, right, .. } = self.ast.get(node) else {
            return false;
        };
        self.has_operand_effect(*right) || self.and_or_right_effects(*left)
    }

    /// `and_or_with_edges` (:4392). With `edges` true the operator returns its
    /// truthy/falsey edge scopes as well as its ordinary post-scope. The ran
    /// edge starts from the right operand's own truthy (`&&`) or falsey (`||`)
    /// edge and applies the reference's ivar/global re-narrowing overlay.
    fn and_or_with_edges(
        &mut self,
        node: NodeId,
        scope: &Scope,
        edges: bool,
    ) -> (TypeId, Scope, Scope, Scope) {
        let Node::Logical {
            left,
            right,
            is_and,
            ..
        } = self.ast.get(node).clone()
        else {
            unreachable!("and_or_with_edges called for a non-logical node")
        };
        let (left_type, left_scope, truthy_left, falsey_left) = self.eval_with_edges(left, scope);
        let right_entry = if is_and {
            truthy_left.clone()
        } else {
            falsey_left.clone()
        };
        let (right_type, right_scope, truthy_right, falsey_right) = if edges {
            self.eval_with_edges(right, &right_entry)
        } else {
            let (ty, post) = self.evaluate(right, &right_entry);
            (ty, post.clone(), post.clone(), post)
        };
        let skipped_type = if is_and {
            self.typer.narrow_falsey(left_type, self.interner)
        } else {
            self.typer.narrow_truthy(left_type, self.interner)
        };

        if exits::branch_terminates(self.ast, right, right_type, self.interner) {
            let skipped_scope = if is_and { falsey_left } else { truthy_left };
            // Only the skipped edge flows on (`a or raise`). The reference
            // re-runs the whole operator's narrowing over that scope, because
            // a truthy/falsey fact about the operator can still refine ivars
            // and globals visible after it.
            if edges {
                let narrowed = self.predicate_edges(node, &skipped_scope);
                return (skipped_type, skipped_scope, narrowed.truthy, narrowed.falsey);
            }
            return (
                skipped_type,
                skipped_scope.clone(),
                skipped_scope.clone(),
                skipped_scope,
            );
        }

        // A dead RHS is still evaluated and its scope still joins; only its
        // value is omitted (`:4407-4410`). `dead_operand_side` picks the
        // proven operand, else the two fragments join.
        let result_type = match self.dead_operand_side(left, left_type, &left_scope, is_and) {
            Some(crate::certainty_gate::DeadOperandSide::Left) => skipped_type,
            Some(crate::certainty_gate::DeadOperandSide::Right) => right_type,
            None => combinator_union(self.interner, skipped_type, right_type),
        };
        let joined_scope = left_scope.join_with_nil_injection(&right_scope, self.interner);
        let joined_scope = self.untyped_rejoin(&joined_scope, &left_scope, &[right]);
        if !edges {
            return (
                result_type,
                joined_scope.clone(),
                joined_scope.clone(),
                joined_scope,
            );
        }

        // `ran_edge` (:4428): the right operand's own edge is the base; the
        // whole operator's narrowing can still overlay ivar/global facts it
        // established without writing their slots.
        if is_and {
            let truthy = self.ran_edge_overlay(node, true, &truthy_right, &right_scope);
            (
                result_type,
                joined_scope,
                truthy,
                falsey_left.join_with_nil_injection(&falsey_right, self.interner),
            )
        } else {
            let falsey = self.ran_edge_overlay(node, false, &falsey_right, &right_scope);
            (
                result_type,
                joined_scope,
                truthy_left.join_with_nil_injection(&truthy_right, self.interner),
                falsey,
            )
        }
    }

    /// Floating pattern/unmodeled write locals inside `node`'s span.
    fn span_unmodeled_local_write_names(&self, node: NodeId) -> HashSet<String> {
        let span = self.ast.get(node).span();
        let mut out = HashSet::new();
        for (write_span, names) in &self.unmodeled_writes {
            if span.0 <= write_span.0 && write_span.1 <= span.1 {
                out.extend(names.iter().cloned());
            }
        }
        out
    }

    /// Evaluate a scope-barrier body whose locals are independent of the
    /// enclosing scope (def/class/module). `dead` is propagation metadata keyed
    /// by node id, not a control-flow state: keeping the body's dead arms is
    /// exactly what stops propagation from inventing scopes inside them.
    fn eval_fresh_body(&mut self, body: &[NodeId], param_names: &[String]) {
        self.eval_fresh_body_with_bindings(body, &[], param_names, &[]);
    }

    fn eval_fresh_body_with_bindings(
        &mut self,
        body: &[NodeId],
        param_defaults: &[NodeId],
        param_names: &[String],
        bindings: &[(String, TypeId)],
    ) {
        self.eval_fresh_body_seeded(body, param_defaults, param_names, bindings, None, false);
    }

    fn eval_fresh_body_seeded(
        &mut self,
        body: &[NodeId],
        param_defaults: &[NodeId],
        param_names: &[String],
        bindings: &[(String, TypeId)],
        span: Option<Span>,
        seed_instance_ivars: bool,
    ) {
        if body.is_empty() {
            return;
        }
        // Parameters are in scope at the body's first statement. The precise
        // binding slice (defaults, destructuring, keyword/rest forwarding and
        // self) is S12, but an absent binding is NOT nil: treating it as one
        // makes branch nil-injection invent `T | nil` on every conditional
        // parameter rebind. Dynamic is the zero-FP seed.
        let mut seed = Scope::new(self.interner);
        for name in param_names {
            seed = seed.with_local(name, self.interner.untyped());
        }
        for (name, ty) in bindings {
            seed = seed.with_local(name, *ty);
        }
        // The class-ivar and program-global unions are used only to type a
        // `case` subject slot, not seeded into the general method scope:
        // seeding them there changes every ivar/global predicate snapshot,
        // while the reference's full `ClassIvarIndex` also widens mutated,
        // compound and multi-written ivars. A case subject keeps the
        // reference's `seed_instance_ivars` / `seed_program_globals` answer
        // without the flow-rule blast radius.
        let ivar_seed = if seed_instance_ivars {
            span.and_then(|span| {
                let prefix = self.typer.enclosing_prefix_in(self.ast, span).join("::");
                self.class_ivar_seeds.get(&prefix).cloned()
            })
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        // `Scope#with_match_frame` (scope.rb:1359, stamped by `eval_def`
        // :9272 and `eval_class_or_module` :9232): the body runs in a frame
        // of its own, whose closure and fallback answers the frame-local
        // specials' forget scans read. The FILE body gets no frame — as in
        // the reference, a frameless body keeps the implicit-self fallback.
        // The frame's `parameters` half (a default expression making a
        // closure) is a decline: the lowering keeps defaults outside the
        // body slice, so the frame's body scan cannot see them.
        if MATCH_FRAME_SWITCH_DEFAULT {
            seed = seed.with_match_frame(crate::match_rebinding::MatchFrame::new_with_parameters(
                body.to_vec(),
                param_defaults.to_vec(),
                param_names.to_vec(),
            ));
        }
        let previous_ivars =
            std::mem::replace(&mut self.active_ivar_seeds, ivar_seed);
        let _ = self.eval_statements(body, &seed);
        self.active_ivar_seeds = previous_ivars;
    }

    /// The RBS-declared parameter types of a project-`sig/` method, the
    /// reference's `MethodParameterBinder#bind`. A `def` in a class the
    /// project declares in `sig/` binds its parameters from the matching
    /// overloads (positional required/optional and keywords; the shape this
    /// port can align). Every other shape and every non-project-sig class
    /// keeps the untyped seed. The exhaustive `case`/`when` rule needs these
    /// types: a `(Integer | String x)` parameter narrows to `Bot` past its
    /// clauses on the reference, dropping the `nil` arm (issue #1412).
    #[allow(clippy::too_many_arguments)]
    fn def_param_bindings(
        &mut self,
        span: Span,
        name: Option<&str>,
        singleton_name: Option<&str>,
        receiver_def_name: Option<&str>,
        def_receiver_path: Option<&str>,
        param_shape: &rigor_parse::ParamShape,
        param_names: &[String],
    ) -> Vec<(String, TypeId)> {
        let prefix = self.typer.enclosing_prefix_in(self.ast, span);
        if prefix.is_empty() {
            return Vec::new();
        }
        let class_path = prefix.join("::");
        let lexical_tail = prefix.last().map(String::as_str);
        let (method, singleton) = if let Some(method) = singleton_name {
            (method, true)
        } else if let Some(method) = name {
            (method, self.in_singleton_class)
        } else if let Some(method) = receiver_def_name {
            let targets_self = def_receiver_path.is_some_and(|path| {
                lexical_tail.is_some_and(|tail| {
                    tail == path || tail.ends_with(&format!("::{path}"))
                })
            });
            if !targets_self {
                return Vec::new();
            }
            (method, true)
        } else {
            return Vec::new();
        };
        let index = self.typer.index;
        if !(index.is_qualified_project_sig_class(&class_path)
            || index.is_project_sig_class(&class_path))
        {
            return Vec::new();
        }
        // Rest/trailing/kwrest/block/destructured shapes need the full slot
        // alignment this slice does not carry; leave them untyped.
        if param_shape.has_rest
            || param_shape.posts != 0
            || param_shape.has_kwrest
            || param_shape.has_block
            || param_shape.forwarding
        {
            return Vec::new();
        }
        let positional = param_shape.required + param_shape.optional;
        if param_names.len() != positional + param_shape.keywords.len() {
            return Vec::new();
        }
        let overloads = if singleton {
            index.qualified_singleton_method_overloads(&class_path, method)
        } else {
            index.qualified_method_overloads(&class_path, method)
        };
        let Some(overloads) = overloads else {
            return Vec::new();
        };
        if overloads.is_empty() || overloads.iter().any(|ov| ov.has_untyped_overload) {
            return Vec::new();
        }
        let accepts_keywords = !param_shape.keywords.is_empty();
        let mut bindings: Vec<(String, TypeId)> = Vec::new();
        let mut slot_type = |slot_kind: DefSlotKind,
                             slot_name: &str,
                             slot_index: usize|
         -> Option<TypeId> {
            let mut translated: Vec<TypeId> = Vec::new();
            for ov in &overloads {
                let declared = match slot_kind {
                    DefSlotKind::RequiredPositional | DefSlotKind::OptionalPositional => {
                        let position = match slot_kind {
                            DefSlotKind::RequiredPositional => slot_index,
                            DefSlotKind::OptionalPositional => param_shape.required + slot_index,
                            DefSlotKind::Keyword => unreachable!(),
                        };
                        if !accepts_keywords
                            && (!ov.required_keywords.is_empty()
                                || !ov.optional_keywords.is_empty()
                                || ov.rest_keyword.is_some())
                            && position >= ov.required_positionals.len()
                        {
                            return None;
                        }
                        if ov.has_trailing_positionals {
                            return None;
                        }
                        let required = ov.required_positionals.len();
                        if position < required {
                            SlotDeclared::Type(ov.required_positionals[position].clone())
                        } else if let Some(ty) = ov.optional_positionals.get(position - required) {
                            SlotDeclared::Type(ty.clone())
                        } else if ov.has_rest_positionals {
                            SlotDeclared::Misaligned
                        } else {
                            SlotDeclared::NotPassed
                        }
                    }
                    DefSlotKind::Keyword => {
                        if let Some((_, ty)) = ov
                            .required_keywords
                            .iter()
                            .chain(ov.optional_keywords.iter())
                            .find(|(name, _)| *name == slot_name)
                        {
                            SlotDeclared::Type(ty.clone())
                        } else if ov.rest_keyword.is_some() {
                            SlotDeclared::Misaligned
                        } else {
                            SlotDeclared::NotPassed
                        }
                    }
                };
                match declared {
                    SlotDeclared::Misaligned => return None,
                    SlotDeclared::NotPassed => continue,
                    SlotDeclared::Type(declared) => {
                        let ty = self
                            .typer
                            .translate_retained_return(&declared, &class_path, self.interner)
                            .unwrap_or_else(|| self.interner.untyped());
                        if !translated.contains(&ty) {
                            translated.push(ty);
                        }
                    }
                }
            }
            if translated.is_empty() {
                return None;
            }
            Some(if translated.len() == 1 {
                translated[0]
            } else {
                rigor_types::Algebra::union(self.interner, &translated)
            })
        };
        for (i, name) in param_names.iter().take(param_shape.required).enumerate() {
            if let Some(ty) = slot_type(DefSlotKind::RequiredPositional, name, i) {
                bindings.push((name.clone(), ty));
            }
        }
        for (i, name) in param_names
            .iter()
            .skip(param_shape.required)
            .take(param_shape.optional)
            .enumerate()
        {
            if let Some(ty) = slot_type(DefSlotKind::OptionalPositional, name, i) {
                bindings.push((name.clone(), ty));
            }
        }
        for (name, _optional) in &param_shape.keywords {
            if let Some(ty) = slot_type(DefSlotKind::Keyword, name, 0) {
                bindings.push((name.clone(), ty));
            }
        }
        bindings
    }

    /// `StatementEvaluator#dead_operand_side` (:4719-4741): the operand the
    /// left type alone proves supplies the value, only when the left carries
    /// no doubt (`:any_doubt`) and its proof rides on the operand itself
    /// (a genuine Constant or a proof-carrying call chain, never a bare
    /// variable read).
    fn dead_operand_side(
        &mut self,
        left: NodeId,
        left_type: TypeId,
        left_scope: &Scope,
        is_and: bool,
    ) -> Option<crate::certainty_gate::DeadOperandSide> {
        let side = crate::certainty_gate::operand_side_by_type(
            is_and,
            left_type,
            self.typer,
            self.interner,
        )?;
        if crate::certainty_gate::doubtful(
            self.ast,
            left,
            left_scope,
            crate::certainty_gate::DeclinesOn::AnyDoubt,
            self.typer,
            self.interner,
        ) {
            return None;
        }
        if !self.dead_operand_proven(left, left_type, left_scope) {
            return None;
        }
        Some(side)
    }

    /// `StatementEvaluator#dead_operand_proven?`: a genuine Constant left
    /// type is proof; otherwise the left must be a proof-carrying call chain,
    /// with a bare variable read excluded.
    fn dead_operand_proven(
        &mut self,
        left: NodeId,
        left_type: TypeId,
        scope: &Scope,
    ) -> bool {
        if matches!(self.interner.get(left_type), Type::Constant(_)) {
            return true;
        }
        if crate::certainty_gate::bare_variable_read(self.ast, left) {
            return false;
        }
        self.proof_carrying_call(left, scope)
    }

    /// `StatementEvaluator#proof_carrying_call?`: every link a plain `.` call
    /// with an explicit receiver, the outermost declared in RBS (core, stdlib,
    /// gem or project `sig/`), every method unanswered by `NilClass`, and the
    /// bottom neither a container literal nor a write.
    fn proof_carrying_call(&mut self, node: NodeId, scope: &Scope) -> bool {
        let Some(mut current) = crate::certainty_gate::unwrap_value_node(self.ast, node) else {
            return false;
        };
        let Node::Call {
            receiver: Some(receiver),
            method,
            has_block,
            ..
        } = self.ast.get(current).clone()
        else {
            return false;
        };
        if crate::certainty_gate::setter_call_name(&method)
            || matches!(method.as_str(), "fetch" | "store")
            || (has_block && matches!(method.as_str(), "delete" | "class_eval" | "module_exec"))
        {
            return false;
        }
        let receiver_type = crate::narrowing::type_of_in_scope(
            self.ast,
            self.typer,
            receiver,
            scope,
            self.interner,
        );
        let Some((class_name, singleton)) = crate::certainty_gate::receiver_class_and_side(
            self.typer,
            self.interner,
            receiver_type,
        ) else {
            return false;
        };
        if singleton && method == "new" {
            return false;
        }
        if !crate::certainty_gate::declared_call_on(
            self.typer,
            &class_name,
            singleton,
            &method,
        ) {
            return false;
        }
        loop {
            let Node::Call {
                receiver,
                method,
                safe_nav,
                ..
            } = self.ast.get(current).clone()
            else {
                break;
            };
            let Some(receiver) = receiver else {
                return false;
            };
            if safe_nav {
                return false;
            }
            if crate::certainty_gate::nil_answers_for_proof(self.typer, &method) {
                return false;
            }
            let Some(next) = crate::certainty_gate::unwrap_value_node(self.ast, receiver) else {
                return false;
            };
            current = next;
        }
        !crate::certainty_gate::container_or_write_node(self.ast, current)
    }

    /// The stable local/ivar root of a receiver node.
    fn stable_chain_root(&self, node: NodeId) -> Option<(ChainReceiverKind, String)> {
        match self.ast.get(node) {
            Node::LocalVariableRead { name, .. } => {
                Some((ChainReceiverKind::Local, name.clone()))
            }
            Node::VariableRead { name, .. }
                if name.starts_with('@') && !name.starts_with("@@") =>
            {
                Some((ChainReceiverKind::Ivar, name.clone()))
            }
            _ => None,
        }
    }

    /// Whether `value` reads or writes the chain attribute `(kind, root, attr)`
    /// itself (then the scope before the expression types it; keep the fact).
    fn operand_value_reads_attribute(
        &self,
        value: NodeId,
        kind: ChainReceiverKind,
        root: &str,
        attr: &str,
    ) -> bool {
        let span = self.ast.get(value).span();
        self.ast.iter().any(|(_, node)| {
            let node_span = node.span();
            if node_span.0 < span.0 || node_span.1 > span.1 {
                return false;
            }
            let Node::Call { receiver: Some(receiver), method, .. } = node else {
                return false;
            };
            method == attr && self.stable_chain_root(*receiver) == Some((kind, root.to_string()))
        })
    }

    fn fact_admits_gradual(&self, fact: TypeId, ty: TypeId) -> bool {
        if let Type::Union(members) = self.interner.get(ty) {
            if members
                .iter()
                .any(|&member| matches!(self.interner.get(member), Type::Dynamic(_)))
            {
                return true;
            }
        }
        self.gradual_accepts(fact, ty)
    }

    /// #3848 `OperandChainEffects.after`: the scope past an expression that
    /// writes an attribute of a stable root in operand position, dropping only
    /// the written attribute's fact when the value written does not admit it.
    fn operand_chain_after(&mut self, node: NodeId, scope: Scope) -> Scope {
        let (receiver, attribute, value, compound) = match self.ast.get(node) {
            Node::Call {
                receiver: Some(receiver),
                method,
                args,
                attribute_write,
                ..
            } => {
                let attr = if *attribute_write {
                    let Some(attr) = method.strip_suffix('=') else { return scope };
                    attr.to_string()
                } else if let Some(sent) =
                    crate::flow_writes::literal_send_target(self.ast, self.ast.get(node))
                {
                    if args.len() != 2 {
                        return scope;
                    }
                    let Some(attr) = sent.strip_suffix('=') else { return scope };
                    attr.to_string()
                } else {
                    return scope;
                };
                (*receiver, attr, args.last().copied(), None)
            }
            Node::AttrWrite {
                receiver: Some(receiver),
                read_name,
                compound,
                value,
                ..
            } => (*receiver, read_name.clone(), Some(*value), Some(compound.clone())),
            _ => return scope,
        };
        let Some((kind, root)) = self.stable_chain_root(receiver) else { return scope };
        let Some(fact) = scope.method_chain_narrowing(kind, &root, &attribute) else {
            return scope;
        };
        if let Some(Compound::Or) = compound {
            if crate::narrowing::narrow_falsey_is_bottom(Some(self.typer), self.interner, fact) {
                return scope;
            }
        }
        if let Some(Compound::And) = compound {
            if crate::narrowing::narrow_truthy_is_bottom(Some(self.typer), self.interner, fact) {
                return scope;
            }
        }
        let Some(value) = value else { return scope };
        if self.operand_value_reads_attribute(value, kind, &root, &attribute) {
            return scope;
        }
        let value_ty =
            crate::narrowing::type_of_in_scope(self.ast, self.typer, value, &scope, self.interner);
        let after = match compound {
            None => value_ty,
            Some(Compound::Or) => {
                let truthy = self.typer.narrow_truthy(fact, self.interner);
                rigor_types::Algebra::union(self.interner, &[truthy, value_ty])
            }
            Some(Compound::And) => {
                let falsey = self.typer.narrow_falsey(fact, self.interner);
                rigor_types::Algebra::union(self.interner, &[falsey, value_ty])
            }
            Some(Compound::Op(op)) => {
                let env = scope.type_env();
                let op_kind = rigor_parse::OpWriteKind::Operator(op);
                self.typer.op_write_result(
                    self.ast,
                    node,
                    fact,
                    &op_kind,
                    value,
                    value_ty,
                    &env,
                    self.interner,
                    Some(&scope),
                )
            }
        };
        if self.fact_admits_gradual(fact, after) {
            scope
        } else {
            scope.without_method_chain_narrowing(kind, &root, &attribute)
        }
    }

    /// `IndexedNarrowing.invalidate_chain_after_call` (#3807/#3848): drop the
    /// root's chain facts after a call on it, except a proven repeatable read
    /// or a write that is another expression's operand (which drops only the
    /// written attribute).
    fn chain_after_call(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        method: &str,
        post_scope: Scope,
        call_in_operand: bool,
    ) -> Scope {
        if call_in_operand {
            let is_attr_write = matches!(
                self.ast.get(node),
                Node::Call { attribute_write: true, .. }
            ) || crate::flow_writes::literal_send_target(self.ast, self.ast.get(node))
                .is_some_and(|sent| sent.ends_with('='));
            if is_attr_write {
                return self.operand_chain_after(node, post_scope);
            }
            return post_scope;
        }
        let Some((kind, name)) = self.stable_chain_root(receiver) else {
            return post_scope;
        };
        let dropped = post_scope.without_method_chain_narrowings_for(kind, &name);
        let has_facts = !dropped.same_object(&post_scope);
        if kind == ChainReceiverKind::Local {
            let live_address =
                post_scope.method_chain_narrowing(ChainReceiverKind::Local, &name, method).is_some();
            let receiver_read = live_address && self.chain_receiver_operand == Some(node);
            if receiver_read {
                return post_scope;
            }
        }
        if has_facts
            && crate::chain_read_stability::stable_read(
                self.ast,
                self.typer,
                node,
                &post_scope,
                self.interner,
            )
        {
            return post_scope;
        }
        dropped
    }

    /// The operand-order half of `eval_call`. What this arm must not leave
    /// unordered is the call's own receiver/argument evaluation — retry
    /// re-runs those writes in source order on every pass. Literal block
    /// bodies are entered under [`BLOCK_CLOSURES_SWITCH_DEFAULT`] via
    /// [`Self::eval_call_block`]; the const-false path keeps the pre-S12
    /// conservative floor.
    #[allow(clippy::too_many_arguments)]
    fn eval_call_operands(
        &mut self,
        node: NodeId,
        receiver: Option<NodeId>,
        method: &str,
        args: &[NodeId],
        block_body: &[NodeId],
        block_span: Option<Span>,
        block_locals: &[String],
        block_params: &[(String, BlockParamKind)],
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let entry_scope = scope.clone();
        let mut post_scope = scope.clone();
        let mut operand_types = HashMap::new();
        let mut operand_has_effect = false;
        let call_in_operand = self.operand_value_depth > 0;
        let recv_ty = if let Some(receiver) = receiver {
            let prev_skip = self.skip_chain_kill_for;
            let prev_receiver_operand = self.chain_receiver_operand;
            self.chain_receiver_operand = Some(receiver);
            if let Node::LocalVariableRead { name, .. } = self.ast.get(receiver) {
                if post_scope
                    .method_chain_narrowing(ChainReceiverKind::Local, name, method)
                    .is_some()
                {
                    self.skip_chain_kill_for = Some(receiver);
                }
            }
            self.operand_value_depth += 1;
            let (ty, post) = self.evaluate(receiver, &post_scope);
            self.operand_value_depth -= 1;
            self.skip_chain_kill_for = prev_skip;
            self.chain_receiver_operand = prev_receiver_operand;
            operand_types.insert(receiver, ty);
            operand_has_effect |= self.has_operand_effect(receiver);
            post_scope = post;
            Some(ty)
        } else {
            None
        };
        // S11d (#1152): `x = nil; x&.foo(a.first << 2)` never evaluates
        // the argument (Ruby short-circuits). Nested element-read mutators
        // must not write the rebuilt carrier; the legacy replay still
        // would, which is the #993 FP the splice overwrites.
        let nil_safe_nav = ELEMENT_READ_SWITCH_DEFAULT
            && matches!(self.ast.get(node), Node::Call { safe_nav: true, .. })
            && recv_ty.is_some_and(|ty| {
                matches!(self.interner.get(ty), Type::Constant(Scalar::Nil))
            });
        if nil_safe_nav {
            self.unevaluated_operand += 1;
        }
        let mut arg_types = Vec::with_capacity(args.len());
        for &arg in args {
            self.operand_value_depth += 1;
            let (ty, post) = self.evaluate(arg, &post_scope);
            self.operand_value_depth -= 1;
            operand_types.insert(arg, ty);
            operand_has_effect |= self.has_operand_effect(arg);
            arg_types.push(Some(ty));
            post_scope = post;
        }
        // With no literal `BlockNode` span, a nonempty `block_body` is the
        // lowered reachability handle for a `&expr` block-pass. That
        // expression is an operand of the call and evaluates after `args`.
        if block_span.is_none() {
            for &expr in block_body {
                self.operand_value_depth += 1;
                let (ty, post) = self.evaluate(expr, &post_scope);
                self.operand_value_depth -= 1;
                operand_types.insert(expr, ty);
                operand_has_effect |= self.has_operand_effect(expr);
                post_scope = post;
            }
        }
        if nil_safe_nav {
            self.unevaluated_operand -= 1;
        }
        // `ReflectiveIvarWrite` literal-name `instance_variable_set(:@x, v)`
        // on `self` writes the ivar; the clause entry's raise edge sees the
        // moved binding (`raise_edge_entry_spec` moved-binding row).
        if method == "instance_variable_set"
            && receiver.is_none_or(|r| matches!(self.ast.get(r), Node::SelfExpr { .. }))
            && args.len() == 2
        {
            if let Some(name) = literal_ivar_name(self.ast, args[0]) {
                let ty = arg_types
                    .get(1)
                    .and_then(|t| *t)
                    .unwrap_or_else(|| self.interner.untyped());
                post_scope = post_scope.with_ivar(&name, ty);
            }
        }
        if !self.raise_frames.is_empty() && !post_scope.same_object(&entry_scope) {
            let frames = self.raise_frames.clone();
            exception_flow::record_raise_source(&frames, node, &post_scope);
        }
        if block_span.is_some() && !block_body.is_empty() {
            if BLOCK_CLOSURES_SWITCH_DEFAULT {
                post_scope = self.eval_call_block(
                    node,
                    method,
                    recv_ty,
                    block_body,
                    block_params,
                    &post_scope,
                );
            } else {
                post_scope = self.floor_unentered_block(
                    block_body,
                    block_span,
                    block_locals,
                    post_scope,
                );
            }
            post_scope = post_scope.without_narrowed_class_facts_and_chains();
        }

        // `IndexedNarrowing.invalidate_chain_after_call`: the call's own read
        // has happened by this point; later reads cannot keep a chain fact
        // derived through the same stable root.
        if let Some(receiver) = receiver {
            post_scope = self.chain_after_call(node, receiver, method, post_scope, call_in_operand);
            if !call_in_operand {
                if let Node::LocalVariableRead { name, .. } = self.ast.get(receiver) {
                    if crate::flow_writes::MUTATOR_METHODS.contains(&method) {
                        post_scope = post_scope.without_narrowed_class_fact(name);
                    }
                }
            }
            if let Some(name) = root_variable_name(self.ast, receiver) {
                let span = self.ast.get(node).span();
                post_scope = self.widen_variable_binding_at(
                    post_scope, &name, method, &arg_types, span, false,
                );
            }
        }
        // S11d (#1152): `ElementReadWidening.widen_element_read` — a
        // mutator whose receiver is an element-read chain (`a.first << 1`,
        // `c[0][0] << 1`) writes the rebuilt container through
        // `with_mutated_local`. Named-receiver widening above does not
        // see the local (the receiver is the `[]`/`first` call).
        post_scope = self.widen_element_read(node, post_scope, &arg_types);

        // `IndexedNarrowing.invalidate_after_call`'s element half
        // (`widen_mutated_slot`): a mutator against `local[literal]`
        // rewrites the slot a record claims. The root widening above does
        // not see the receiver (it is the `[]` read, not the local), so
        // without this the record the check-env splice re-materializes
        // would outlive the mutation (the consumer walk serves this path,
        // `eval_default` keeps the non-shadow walk in step).
        self.widen_mutated_slot(node, &mut post_scope);

        // ADR-135 S3 (#3541, #3578) — a receiver call nothing models, an
        // argument hand-off, and frame access.
        post_scope = self
            .typer
            .unmodelled_floor(self.ast, self.interner, node, &post_scope, &entry_scope);

        // Upstream ADR-127 callee floor (with #3660's returned-parameter arm):
        // a local this call hands to a project callee that writes or returns
        // it floors. Applied here (after `UnmodelledUse.floor`, as upstream
        // `widen_callee_escaped_argument_captures` runs after
        // `widen_mutated_receivers`) so `def` bodies floor too.
        let call_span = self.ast.get(node).span();
        if !self.callee_floors.is_empty() {
            let gradual_string = match self.ast.get(node) {
                Node::Call { receiver, method, .. } => {
                    receiver.is_some()
                        || !self.typer.source.unique_project_body(method)
                }
                _ => true,
            };
            let untyped = self.interner.untyped();
            for (wspan, name) in &self.callee_floors {
                if *wspan == call_span
                    && !name.starts_with('@')
                    && !name.starts_with('$')
                {
                    let current = post_scope.local(name).unwrap_or(untyped);
                    if let Some(floored) = self
                        .typer
                        .callee_argument_floor(self.interner, current, gradual_string)
                    {
                        post_scope = post_scope.with_mutated_local(name, floored);
                    }
                }
            }
        }

        // `rebind_statement_specials` (statement_evaluator.rb:4903), the
        // frame-local specials' half: the match globals forgotten when the
        // call may rebind them in this frame (`rebinds_match_globals?`:
        // match-capable itself, its block may match, or the frame made a
        // closure that may), and `$_` when the call may set it
        // (`LastLine.call_rebinds?`). A C reader that is not itself the
        // predicate leaves the line unbound; an explicit `$_ = v` operand
        // has already bound precisely and only a genuine setter erases it.
        if MATCH_FRAME_SWITCH_DEFAULT {
            let rebinds_match = post_scope.match_globals_bound()
                && (crate::match_rebinding::statement_rebinds(
                    self.ast,
                    node,
                    scope,
                    post_scope.match_frame(),
                    self.typer,
                    self.interner,
                ) || crate::match_rebinding::block_may_match(
                    self.ast,
                    node,
                    scope,
                    post_scope.match_frame(),
                    self.typer,
                    self.interner,
                ) || post_scope.match_rebinding_closure(self.ast));
            let rebinds_last_line = post_scope.last_line_bound() && {
                let frame = post_scope.match_frame();
                crate::match_rebinding::call_rebinds(self.ast, node, frame)
            };
            if rebinds_match {
                post_scope = post_scope.forget_match_globals();
            }
            if rebinds_last_line {
                post_scope = post_scope.forget_last_line();
            }
        } else if post_scope.global("$_").is_some()
            && self.typer.scan_last_line_reader_setters(self.ast, &[node])
        {
            post_scope = post_scope.forget_last_line();
        }

        let ty = if self.typer.exit_call_bot(self.ast, node) {
            self.interner.bottom()
        } else if SCOPE_BINDERS_SWITCH_DEFAULT
            && (operand_has_effect || entry_scope.type_env() != post_scope.type_env())
        {
            type_of_in_scope_with_operand_types(
                self.ast,
                self.typer,
                node,
                &entry_scope,
                self.interner,
                Some(&operand_types),
            )
        } else {
            type_of_in_scope(self.ast, self.typer, node, &post_scope, self.interner)
        };
        // Method-body effects and implicit guard invalidation remain
        // unevaluated (`EvalCall` is recorded by the evaluate frame). The
        // whole-scope decline records that missing judgment without erasing
        // the operand bindings this walk did evaluate exactly.
        (ty, post_scope.with_declined())
    }

    /// Pre-S12 conservative floor for an unentered literal block: captured
    /// rebinds and in-place mutations of outer names go to `Dynamic[top]`.
    fn floor_unentered_block(
        &mut self,
        block_body: &[NodeId],
        block_span: Option<Span>,
        block_locals: &[String],
        mut post_scope: Scope,
    ) -> Scope {
        let shadowed: HashSet<String> = block_locals.iter().cloned().collect();
        let mut captured_writes = HashSet::new();
        for &child in block_body {
            collect_local_write_names_in(self.ast, child, &shadowed, &mut captured_writes);
        }
        if let Some(block_span) = block_span {
            for (write_span, names) in &self.unmodeled_writes {
                if block_span.0 <= write_span.0 && write_span.1 <= block_span.1 {
                    captured_writes.extend(
                        names.iter().filter(|name| !shadowed.contains(*name)).cloned(),
                    );
                }
            }
        }
        if !captured_writes.is_empty() {
            for name in &captured_writes {
                post_scope = rebind_preserving_decline(
                    &post_scope,
                    name,
                    self.interner.untyped(),
                );
            }
            post_scope = post_scope.with_declined_locals(captured_writes.iter());
        }
        let mut mutations = Vec::new();
        for &child in block_body {
            collect_closure_mutation_receivers_in(
                self.ast,
                child,
                &shadowed,
                &mut mutations,
            );
        }
        mutations.sort();
        mutations.dedup();
        for (name, method, span, part_only) in mutations {
            let unknown_args = self.typer.unknown_store_arg_types(
                self.ast,
                &self.indexed,
                span,
                &method,
                self.interner,
            );
            post_scope = self.widen_variable_binding_at(
                post_scope,
                &name,
                &method,
                &unknown_args,
                span,
                part_only,
            );
            if !name.starts_with('@') && !name.starts_with('$') {
                post_scope = post_scope.with_declined_local(&name);
            }
        }
        post_scope
    }

    /// `evaluate_block_if_present` + `write_back_block_captures` +
    /// `content_writeback_block_captures` for a literal block on `node`.
    /// Parameters bind in a cloned outer scope (the barrier); only the
    /// reference's captured/write-back set is written back, via
    /// [`body_fixpoint`] when the call is catalogued `:non_escaping`.
    fn eval_call_block(
        &mut self,
        node: NodeId,
        method: &str,
        recv_ty: Option<TypeId>,
        block_body: &[NodeId],
        block_params: &[(String, BlockParamKind)],
        outer: &Scope,
    ) -> Scope {
        let classification = classify_closure_escape(self.interner, self.typer, recv_ty, method);
        let shadow = block_param_shadow(block_params);
        let shadow_vec: Vec<String> = shadow.iter().cloned().collect();
        let captured = captured_block_rebind_names(self.ast, block_body, outer, &shadow_vec);
        let mut content_captures: Vec<String> = Vec::new();
        let mut mutations = Vec::new();
        for &child in block_body {
            collect_closure_mutation_receivers_in(self.ast, child, &shadow, &mut mutations);
        }
        for (name, method, _, _) in mutations {
            // Attribute / lookup mutations (`default=`) keep the outer
            // indexed record (rigor-rs#366). INDEX writes and collection
            // mutators (`<<`) rebind the root and drop it.
            if crate::HASH_LOOKUP_MUTATORS.contains(&method.as_str()) {
                continue;
            }
            if !content_captures.contains(&name)
                && (outer.local(&name).is_some()
                    || name.starts_with('@')
                    || name.starts_with('$'))
            {
                content_captures.push(name);
            }
        }
        for name in index_write_roots(self.ast, block_body) {
            if !content_captures.contains(&name)
                && !shadow.contains(&name)
                && outer.local(&name).is_some()
            {
                content_captures.push(name);
            }
        }

        let mut entry = self.block_entry_scope(node, outer, block_params, recv_ty, method);
        entry = entry.without_narrowed_class_facts_and_chains();
        let jumps = self.loop_jumps(block_body);
        // Repeating blocks run 0..N times. A content-mutated capture's
        // pre-call literal (`prefix = []; each { prefix.last; prefix << n }`)
        // is not the entry the body sees. Floor those names on entry for
        // both Unknown and :non_escaping (review PR #1205 family B).
        entry = self.floor_entry_names(entry, &content_captures);

        if classification != ClosureEscape::NonEscaping || captured.is_empty() {
            if classification != ClosureEscape::NonEscaping {
                // Unknown callees may run the block 0..N times. Evaluating
                // interiors from the pre-call literal (`prefix = []; nums.each`)
                // makes `prefix.last` nil on the first pass — an FP. Floor
                // captures on the ENTRY as well as the continuation.
                let untyped = self.interner.untyped();
                let mut extra = HashSet::new();
                for &child in block_body {
                    collect_local_write_names_in(self.ast, child, &shadow, &mut extra);
                }
                extra.extend(captured.iter().cloned());
                extra.extend(content_captures.iter().cloned());
                for name in &extra {
                    if self.bound_type(&entry, name).is_some() {
                        entry = self.bind_capture(&entry, name, untyped);
                    }
                }
            }
            let (_, exit, breaks, _) =
                self.loop_iteration(block_body, &entry, &jumps, true, false);
            let mut continuation = outer.clone();
            if classification == ClosureEscape::NonEscaping {
                continuation =
                    self.write_back_content_captures(continuation, &exit, &content_captures);
                continuation = self.join_block_break_captures(
                    continuation,
                    &captured,
                    &breaks,
                );
            } else {
                let untyped = self.interner.untyped();
                let mut extra = HashSet::new();
                for &child in block_body {
                    collect_local_write_names_in(self.ast, child, &shadow, &mut extra);
                }
                extra.extend(captured.iter().cloned());
                for name in &extra {
                    if self.bound_type(&continuation, name).is_some() {
                        continuation = self.bind_capture(&continuation, name, untyped);
                    }
                }
                continuation =
                    self.write_back_content_captures(continuation, &exit, &content_captures);
            }
            return continuation;
        }

        let mut seed = HashMap::new();
        for name in &captured {
            if let Some(ty) = self.bound_type(outer, name) {
                seed.insert(name.clone(), ty);
            }
        }
        if seed.is_empty() {
            let (_, exit, breaks, _) =
                self.loop_iteration(block_body, &entry, &jumps, true, false);
            let mut continuation =
                self.write_back_content_captures(outer.clone(), &exit, &content_captures);
            continuation = self.join_block_break_captures(continuation, &captured, &breaks);
            return continuation;
        }

        // Reference `converge_captures_by_kind`: locals and non-locals
        // (ivars + cvars) converge apart first, with the other kind at its
        // pre-call binding; a check pass under the settled bindings catches
        // a name reading the other kind, which then takes the joint
        // fixpoint's answer.
        let local_names: Vec<String> = captured
            .iter()
            .filter(|name| is_local_capture_name(name))
            .cloned()
            .collect();
        let non_local_names: Vec<String> = captured
            .iter()
            .filter(|name| !is_local_capture_name(name))
            .cloned()
            .collect();
        let (converged, break_arms) = if local_names.is_empty() || non_local_names.is_empty() {
            self.converge_block_subset(
                node,
                block_body,
                block_params,
                outer,
                recv_ty,
                method,
                &captured,
                &content_captures,
                &jumps,
            )
        } else {
            let (mut settled, local_arms) = self.converge_block_subset(
                node,
                block_body,
                block_params,
                outer,
                recv_ty,
                method,
                &local_names,
                &content_captures,
                &jumps,
            );
            let (non_locals, non_local_arms) = self.converge_block_subset(
                node,
                block_body,
                block_params,
                outer,
                recv_ty,
                method,
                &non_local_names,
                &content_captures,
                &jumps,
            );
            settled.extend(non_locals);
            let mut arms = if non_local_arms.is_empty() {
                local_arms
            } else {
                non_local_arms
            };
            let mut joint: Option<HashMap<String, TypeId>> = None;
            let max_rounds = captured.len() + 2;
            for _ in 0..max_rounds {
                let exits = self.block_capture_check_exits(
                    node,
                    block_body,
                    block_params,
                    outer,
                    recv_ty,
                    method,
                    &captured,
                    &content_captures,
                    &jumps,
                    &settled,
                );
                let mut moved = Vec::new();
                for name in &captured {
                    let Some(&exit_ty) = exits.get(name) else { continue };
                    let Some(&current) = settled.get(name) else { continue };
                    if joint
                        .as_ref()
                        .is_some_and(|j| j.get(name).copied() == Some(current))
                    {
                        continue;
                    }
                    if combinator_union(self.interner, current, exit_ty) != current {
                        moved.push(name.clone());
                    }
                }
                if moved.is_empty() {
                    break;
                }
                if joint.is_none() {
                    let (j, joint_arms) = self.converge_block_subset(
                        node,
                        block_body,
                        block_params,
                        outer,
                        recv_ty,
                        method,
                        &captured,
                        &content_captures,
                        &jumps,
                    );
                    if !joint_arms.is_empty() {
                        arms = joint_arms;
                    }
                    joint = Some(j);
                }
                let j = joint.as_ref().expect("joint fixpoint computed");
                for name in moved {
                    if let Some(&ty) = j.get(&name) {
                        settled.insert(name, ty);
                    }
                }
            }
            (settled, arms)
        };
        let mut entry = self.block_pass_entry(node, outer, block_params, recv_ty, method, &converged);
        entry = self.floor_entry_names(entry, &content_captures);
        let jumps = self.loop_jumps(block_body);
        // Display re-record stays on the fixpoint's last pass (the reference
        // records scopes from the pass under the pre-widening assumption);
        // this continuation pass runs unrecorded.
        let (_, exit, record_breaks, _) =
            self.loop_iteration(block_body, &entry, &jumps, false, false);
        let breaks = if break_arms.is_empty() {
            record_breaks
        } else {
            break_arms
        };
        let mut continuation = outer.clone();
        for name in &captured {
            if let Some(&ty) = converged.get(name) {
                continuation = self.bind_capture(&continuation, name, ty);
            }
        }
        continuation = self.write_back_content_captures(continuation, &exit, &content_captures);
        self.join_block_break_captures(continuation, &captured, &breaks)
    }

    #[allow(clippy::too_many_arguments)]
    fn converge_block_subset(
        &mut self,
        node: NodeId,
        block_body: &[NodeId],
        block_params: &[(String, BlockParamKind)],
        outer: &Scope,
        recv_ty: Option<TypeId>,
        method: &str,
        names: &[String],
        content_captures: &[String],
        jumps: &LoopJumps,
    ) -> (HashMap<String, TypeId>, Vec<Scope>) {
        let mut seed = HashMap::new();
        for name in names {
            if let Some(ty) = self.bound_type(outer, name) {
                seed.insert(name.clone(), ty);
            }
        }
        if names.is_empty() || seed.is_empty() {
            return (HashMap::new(), Vec::new());
        }
        let mut machine = BlockFixpointMachine {
            evaluator: self,
            node,
            block_body: block_body.to_vec(),
            block_params: block_params.to_vec(),
            names: names.to_vec(),
            content_captures: content_captures.to_vec(),
            outer: outer.clone(),
            recv_ty,
            method: method.to_string(),
            jumps: jumps.clone(),
            break_arms: Vec::new(),
        };
        let converged = body_fixpoint::converge(&mut machine, names, &seed);
        (converged, machine.break_arms)
    }

    #[allow(clippy::too_many_arguments)]
    fn block_capture_check_exits(
        &mut self,
        node: NodeId,
        block_body: &[NodeId],
        block_params: &[(String, BlockParamKind)],
        outer: &Scope,
        recv_ty: Option<TypeId>,
        method: &str,
        names: &[String],
        content_captures: &[String],
        jumps: &LoopJumps,
        bindings: &HashMap<String, TypeId>,
    ) -> HashMap<String, TypeId> {
        let mut machine = BlockFixpointMachine {
            evaluator: self,
            node,
            block_body: block_body.to_vec(),
            block_params: block_params.to_vec(),
            names: names.to_vec(),
            content_captures: content_captures.to_vec(),
            outer: outer.clone(),
            recv_ty,
            method: method.to_string(),
            jumps: jumps.clone(),
            break_arms: Vec::new(),
        };
        body_fixpoint::FixpointMachine::evaluate_body(&mut machine, bindings)
    }

    fn block_entry_scope(
        &mut self,
        node: NodeId,
        outer: &Scope,
        block_params: &[(String, BlockParamKind)],
        recv_ty: Option<TypeId>,
        method: &str,
    ) -> Scope {
        let mut entry = if MATCH_FRAME_SWITCH_DEFAULT {
            // #3884: `MatchRebinding.block_entry` starts from
            // `DeferredCaptureWrites.entry(scope, block_node, call_node)`, so
            // a deferred block's later-written captures enter as
            // `Dynamic[top]`; the frame continuation keeps its binding.
            let block_outer = crate::deferred_capture_writes::entry_scope(
                self.typer,
                self.ast,
                outer,
                node,
                self.interner,
            )
            .unwrap_or_else(|| outer.clone());
            crate::match_rebinding::block_entry(
                self.ast,
                node,
                block_outer,
                outer.match_frame(),
                self.typer,
                self.interner,
            )
        } else {
            outer.clone()
        };
        let yielded = self.block_yielded_type(recv_ty, method);
        let untyped = self.interner.untyped();
        // `{ |k, v| }` autosplats a Hash/Array pair. Until that binder is
        // ported, a second positional means the first is NOT the whole pair
        // (`source_type.to_sym` on a `Hash#each` key, not on `[k, v]`).
        let multi_positional = block_params.iter().any(|(_, kind)| {
            matches!(
                kind,
                BlockParamKind::RequiredArg | BlockParamKind::PostArg | BlockParamKind::OptionalArg
            )
        });
        let first = if multi_positional { untyped } else { yielded };
        for (name, kind) in block_params {
            let ty = match kind {
                BlockParamKind::SelfArg | BlockParamKind::SelfOpt => first,
                BlockParamKind::Rest => self
                    .typer
                    .nominal_args(self.interner, "Array", vec![untyped])
                    .unwrap_or(untyped),
                BlockParamKind::KwRest => self.typer.nominal_or_untyped("Hash", self.interner),
                BlockParamKind::Block => self.typer.nominal_or_untyped("Proc", self.interner),
                BlockParamKind::ImplicitRest => continue,
                BlockParamKind::RequiredArg
                | BlockParamKind::OptionalArg
                | BlockParamKind::PostArg
                | BlockParamKind::Other
                | BlockParamKind::DestructuredSelfArg
                | BlockParamKind::Keyword
                | BlockParamKind::Local => untyped,
            };
            entry = entry.with_local(name, ty);
        }
        let self_preserving = matches!(
            classify_closure_escape(self.interner, self.typer, recv_ty, method),
            ClosureEscape::NonEscaping
        );
        if !self_preserving {
            entry = entry.entering_opaque_block();
        }
        entry
    }

    fn block_pass_entry(
        &mut self,
        node: NodeId,
        outer: &Scope,
        block_params: &[(String, BlockParamKind)],
        recv_ty: Option<TypeId>,
        method: &str,
        bindings: &HashMap<String, TypeId>,
    ) -> Scope {
        let mut entry = self.block_entry_scope(node, outer, block_params, recv_ty, method);
        for (name, &ty) in bindings {
            entry = self.bind_capture(&entry, name, ty);
        }
        entry
    }

    fn floor_entry_names(&mut self, mut entry: Scope, names: &[String]) -> Scope {
        let untyped = self.interner.untyped();
        for name in names {
            if entry.local(name).is_some() {
                entry = self.bind_capture(&entry, name, untyped);
            }
        }
        entry
    }

    fn block_yielded_type(&mut self, recv_ty: Option<TypeId>, method: &str) -> TypeId {
        let untyped = self.interner.untyped();
        let Some(recv_ty) = recv_ty else {
            return untyped;
        };
        if object_non_escaping_method(method) {
            return self.typer.block_self_type(recv_ty, self.interner);
        }
        let class = receiver_class_name(self.interner, self.typer, recv_ty);
        if block_yields_collection_element(class.as_deref(), method) {
            self.typer.collection_element_ty(recv_ty, self.interner)
        } else {
            untyped
        }
    }

    /// Content write-back: rebind each mutated capture through
    /// `with_mutated_local` so an INDEX write inside the block drops the
    /// outer indexed record (the S11a WRITE-BACK rebind, rigor-rs#388).
    fn write_back_content_captures(
        &mut self,
        mut continuation: Scope,
        block_exit: &Scope,
        names: &[String],
    ) -> Scope {
        let untyped = self.interner.untyped();
        for name in names {
            let seed = self.bound_type(&continuation, name);
            let exit_ty = self.bound_type(block_exit, name).or(seed);
            let Some(exit_ty) = exit_ty else {
                continue;
            };
            // If the body evaluation did not model the in-place mutation,
            // keeping the seed literal is an FP (`lines = []; foreach { lines << l }`
            // then `lines.first.upcase`). Floor to untyped — the established
            // unknown-store answer — rather than invent a nil element.
            let ty = if seed == Some(exit_ty) { untyped } else { exit_ty };
            if name.starts_with('@') || name.starts_with('$') || name.starts_with("@@") {
                continuation = self.bind_capture(&continuation, name, ty);
            } else {
                continuation = continuation.with_mutated_local(name, ty);
                if continuation.collection_class(name).is_some() {
                    continuation =
                        continuation.with_construction_fact(name, ConstructionFact::Grown);
                }
            }
        }
        continuation
    }

    fn join_block_break_captures(
        &mut self,
        mut continuation: Scope,
        names: &[String],
        breaks: &[Scope],
    ) -> Scope {
        if breaks.is_empty() || names.is_empty() {
            return continuation;
        }
        for name in names {
            let Some(current) = self.bound_type(&continuation, name) else {
                continue;
            };
            if self.untyped_type(current) {
                continue;
            }
            let mut joined = current;
            for arm in breaks {
                if let Some(ty) = self.bound_type(arm, name) {
                    joined = combinator_union(self.interner, joined, ty);
                }
            }
            continuation = self.bind_capture(&continuation, name, joined);
        }
        continuation
    }

    fn eval_default(&mut self, node: NodeId, scope: &Scope) -> (TypeId, Scope) {
        self.eval_default_with_operands(node, scope, scope.clone(), None)
    }

    fn compound_value_scope(
        &mut self,
        scope: &Scope,
        name: &str,
        op: &rigor_parse::OpWriteKind,
    ) -> Scope {
        if !matches!(op, rigor_parse::OpWriteKind::And) {
            return scope.clone();
        }
        let Some(current) = variable_binding(scope, name) else {
            return scope.clone();
        };
        let truthy = self.typer.narrow_truthy(current, self.interner);
        if name.starts_with("@@") {
            scope.with_cvar(name, truthy)
        } else if name.starts_with('@') {
            scope.with_ivar(name, truthy)
        } else if name.starts_with('$') {
            scope.with_global(name, truthy)
        } else {
            scope.with_local(name, truthy)
        }
    }

    fn eval_sigilled_operator_write(
        &mut self,
        node: NodeId,
        write: &rigor_parse::IvarWrite,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        self.defer(node, DeferredKind::WriteProvenance);
        self.defer(node, DeferredKind::NonLocalWrites);
        let entry = variable_binding(scope, &write.name)
            .unwrap_or_else(|| self.interner.untyped());
        let rhs_scope = self.compound_value_scope(scope, &write.name, &write.op);
        let (rhs, post_rhs) = self.evaluate(write.value, &rhs_scope);
        let env = post_rhs.type_env();
        let result = self.typer.op_write_result(
            self.ast,
            node,
            entry,
            &write.op,
            write.value,
            rhs,
            &env,
            self.interner,
            Some(scope),
        );
        let mut post = rebind_variable(&post_rhs, &write.name, result);
        if write.name.starts_with('@') && !write.name.starts_with("@@") {
            post = post.without_ivar_guard(&write.name);
        }
        (result, post)
    }

    fn eval_index_write_operands(
        &mut self,
        node: NodeId,
        receiver: Option<NodeId>,
        indices: &[NodeId],
        value: NodeId,
        scope: &Scope,
    ) -> (TypeId, Scope) {
        let mut post = scope.clone();
        let mut operand_types = HashMap::with_capacity(indices.len() + 2);
        if let Some(receiver) = receiver {
            let (ty, next) = self.evaluate(receiver, &post);
            operand_types.insert(receiver, ty);
            post = next;
        }
        for &index in indices {
            let (ty, next) = self.evaluate(index, &post);
            operand_types.insert(index, ty);
            post = next;
        }
        let (ty, post) = self.evaluate(value, &post);
        operand_types.insert(value, ty);
        self.eval_default_with_operands(node, scope, post, Some(&operand_types))
    }

    /// The default arm of `evaluate` (:455): type through the existing
    /// expression typer and leave the scope unchanged when the node is pure in
    /// the S4 subset. Anything whose evaluation order or scope effects are
    /// outside this slice declines instead of guessing them.
    fn eval_default_with_operands(
        &mut self,
        node: NodeId,
        scope: &Scope,
        mut post_scope: Scope,
        operand_types: Option<&HashMap<NodeId, TypeId>>,
    ) -> (TypeId, Scope) {
        if !MATCH_FRAME_SWITCH_DEFAULT && self.may_contain_call(node) {
            self.defer(node, DeferredKind::ForgetReboundSpecials);
        }
        if operand_types.is_none() && self.has_operand_effect(node) {
            self.defer(node, DeferredKind::OperandThreading);
        }
        match self.ast.get(node) {
            Node::Loop { .. }
            | Node::BeginRescue { .. }
            | Node::MultiWrite { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::AttrWrite { .. }
            | Node::UnmodeledWrite { .. }
            | Node::Statements {
                kind: StatementsKind::Recovered,
                ..
            } => self.defer(node, DeferredKind::ControlFlowEdges),
            Node::IndexWrite { .. } if operand_types.is_none() => {
                self.defer(node, DeferredKind::ControlFlowEdges)
            }
            Node::Lambda { .. } => self.defer(node, DeferredKind::ScopeBarriers),
            Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::Alias { .. } => self.defer(node, DeferredKind::NonLocalWrites),
            _ => {}
        }
        if let Node::LocalVariableRead { name, .. } = self.ast.get(node) {
            if self.skip_chain_kill_for != Some(node) {
                post_scope = post_scope
                    .without_method_chain_narrowings_for(ChainReceiverKind::Local, name);
            }
        }
        let mut ty = type_of_in_scope_with_operand_types(
            self.ast,
            self.typer,
            node,
            scope,
            self.interner,
            operand_types,
        );
        // `eval_call` types a non-returning callee as Bot. The port's
        // expression typer keeps that dispatch in `exit_call_bot` rather than
        // in `type_of`; using it here is what lets a declined `raise` arm still
        // terminate, without inventing any scope effect for the call.
        if matches!(self.ast.get(node), Node::Call { .. })
            && self.typer.exit_call_bot(self.ast, node)
        {
            ty = self.interner.bottom();
        }
        // `eval_index_or_write`'s record half, minted on the pre-widening
        // scope; the insertion follows the receiver widening and the
        // unmodeled-carrier poison below, exactly the reference's order
        // (widening first would drop the very record it re-adds). The mint
        // itself is `operand`-gated inside `indexed_or_write_record`: an
        // `if`/rescue ARM keeps its interior record (one joined edge), but a
        // loop body's re-entry join erases it before any later statement
        // reads it (rigor-rs#325).
        let indexed_record = self.indexed_or_write_record(node, scope);
        // `IndexedNarrowing.invalidate_chain_after_call`: any direct call
        // against a stable local/ivar root forgets every chain narrowing for
        // that root. The read that this call itself made has already been
        // typed above, which is exactly the reference's ordering.
        if let Node::Call {
            receiver: Some(receiver),
            method,
            ..
        } = self.ast.get(node)
        {
            let receiver = *receiver;
            let dropped = self.chain_after_call(
                node,
                receiver,
                method.as_str(),
                post_scope.clone(),
                false,
            );
            post_scope = dropped;
            if let Node::LocalVariableRead { name, .. } = self.ast.get(receiver) {
                if crate::flow_writes::MUTATOR_METHODS.contains(&method.as_str()) {
                    post_scope = post_scope.without_narrowed_class_fact(name);
                }
            }
        }
        // Receiver mutation is a scope effect even though the rest of
        // `eval_call` remains deferred. Reusing the legacy type lattice's
        // widening is deliberate: it is the same type operation the reference
        // applies, not a second flow env. Index writes take the `[]=` mutator
        // path (`IndexWriteWidening`). The binding cannot become nil through
        // mutation, but this widening decides whether later element reads mint
        // a nil union at all.
        if let Node::Call {
            receiver: Some(receiver),
            method,
            span,
            ..
        } = self.ast.get(node)
        {
            if let Some(name) = root_variable_name(self.ast, *receiver) {
                post_scope = self.widen_variable_binding_at(
                    post_scope, &name, method, &[], *span, false,
                );
            }
        }
        if ELEMENT_READ_SWITCH_DEFAULT {
            let arg_types: Vec<Option<TypeId>> = match self.ast.get(node) {
                Node::Call { args, .. } => args
                    .clone()
                    .into_iter()
                    .map(|arg| {
                        Some(type_of_in_scope(
                            self.ast,
                            self.typer,
                            arg,
                            &post_scope,
                            self.interner,
                        ))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            post_scope = self.widen_element_read(node, post_scope, &arg_types);
        }
        if let Node::IndexWrite {
            receiver: Some(receiver),
            indices,
            value,
            ..
        } = self.ast.get(node)
        {
            let (receiver, indices, value) = (*receiver, indices.clone(), *value);
            if let Some(name) = root_variable_name(self.ast, receiver) {
                let arg_types: Vec<Option<TypeId>> = if MUTATION_CONTENT_SWITCH_DEFAULT {
                    let mut args: Vec<Option<TypeId>> = indices
                        .iter()
                        .map(|&index| {
                            Some(operand_types
                                .and_then(|types| types.get(&index).copied())
                                .unwrap_or_else(|| {
                                    type_of_in_scope(
                                        self.ast,
                                        self.typer,
                                        index,
                                        &post_scope,
                                        self.interner,
                                    )
                                }))
                        })
                        .collect();
                    args.push(Some(
                        operand_types
                            .and_then(|types| types.get(&value).copied())
                            .unwrap_or_else(|| {
                                type_of_in_scope(
                                    self.ast,
                                    self.typer,
                                    value,
                                    &post_scope,
                                    self.interner,
                                )
                            }),
                    ));
                    args
                } else {
                    Vec::new()
                };
                post_scope =
                    self.widen_variable_binding(post_scope, &name, "[]=", &arg_types);
            }
        }
        // Index TARGETS store through `[]=` without being `IndexWrite` nodes:
        // `s[0], z = …`, `for s[0] in xs`, and `rescue => s[0]` all mutate the
        // receiver. The lowered target trees carry exactly those stores. Applying
        // the widening here is deliberately conservative for a conditional owner
        // (a loop or rescue may not run): an over-widened carrier only declines
        // later evidence, while a missed mutation would let a stale constant
        // mint a false non-nil answer.
        let index_target_writes = match self.ast.get(node) {
            Node::MultiWrite { targets, .. } => targets.index_writes(),
            Node::Loop { index_writes, .. } => index_writes.clone(),
            Node::BeginRescue { clauses, .. } => clauses
                .iter()
                .flat_map(|clause| clause.index_writes.iter().cloned())
                .collect(),
            _ => Vec::new(),
        };
        for (name, _, _) in index_target_writes {
            post_scope = self.widen_variable_binding(post_scope, &name, "[]=", &[]);
        }
        // `IndexedNarrowing.invalidate_after_call`'s element half: a mutator
        // against `local[literal]` rewrites the slot a record claims. The
        // root widening above does not see the receiver (it is the `[]`
        // read, not the local), so without this the record the splice
        // re-materializes would outlive the mutation.
        self.widen_mutated_slot(node, &mut post_scope);
        let unmodeled = self.unmodeled_construct(node);
        if unmodeled {
            self.declined_interiors.insert(node);
            // A sigiled operator/and/or write whose RHS lowering is not
            // represented still rebinds its slot. The value is unknown here,
            // so erase it rather than letting the pre-write binding leak
            // through exception re-evaluation as though the write never ran.
            if let Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } = self.ast.get(node)
            {
                post_scope = rebind_variable(&post_scope, &write.name, self.interner.untyped());
            }
            // Per-local poisoning is narrower than the whole-scope decline
            // bit. A write hidden in an operand/block/control carrier can
            // rebind exactly the locals it writes; an index/attribute write
            // can invalidate evidence derived through its receiver. Nothing
            // here poisons unrelated locals.
            let mut effects = if operand_types.is_some() {
                HashSet::new()
            } else {
                local_write_names_in(self.ast, node)
            };
            effects.extend(self.span_unmodeled_local_write_names(node));
            effects.extend(unstable_receiver_roots_in(
                self.ast,
                node,
                &post_scope,
                self.typer,
                self.interner,
            ));
            // S11c: `eval_index_or_write` widens the receiver and keeps
            // the content-joined binding. The unmodeled-carrier poison
            // (`unstable_receiver_roots_in`) would rebind that root to
            // untyped and drop the join (the S11a over-drop on records,
            // rigor-rs#366, also wipes mutation content). Only the
            // OPERAND-TRANSPARENT position (`operand: true`, the same
            // predicate `indexed_or_write_record` gates the slot record
            // on): there the reference keeps both the widening and the
            // record. A JOINED position — a loop/rescue/branch body —
            // lowers `operand: false`, and the reference's scope join
            // intersects the record away there, so the poison stands and
            // a pre-loop record still dies at the re-entry join
            // (`indexed_narrowing_declines_joined_loop_positions`).
            if MUTATION_CONTENT_SWITCH_DEFAULT {
                if let Node::IndexWrite {
                    receiver: Some(receiver),
                    operand: true,
                    ..
                } = self.ast.get(node)
                {
                    if let Some(name) = root_variable_name(self.ast, *receiver) {
                        effects.remove(&name);
                    }
                }
            }
            if let Node::Loop { index, .. } = self.ast.get(node) {
                effects.extend(index.iter().map(|(name, _)| name.clone()));
            }
            if !effects.is_empty() {
                // A write hidden in an operand/call carrier still binds its
                // target. The evaluator does not know the write's value or
                // ordering here, but erasing the binding is much worse than
                // dynamic evidence: nil-injection can otherwise manufacture a
                // precise nil on the edge where the write never happened
                // (`unless (last = xs.pop)[1] …; last = nil; end`).
                for name in &effects {
                    post_scope = rebind_preserving_decline(
                        &post_scope,
                        name,
                        self.interner.untyped(),
                    );
                }
                post_scope = post_scope.with_declined_locals(effects.iter());
                self.unmodeled_effects.insert(node, effects);
            }
        }
        // The unmodeled-carrier block above poisons an `IndexWrite`'s
        // receiver root (`unstable_receiver_roots_in`), and that poison's
        // rebind drops the root's slot table. For the one shape S11a models —
        // a stable local/ivar, one literal key, `||=` — the reference does
        // NOT lose the root: `eval_index_or_write` widens the receiver and
        // records the slot on the same scope. Re-apply the record after the
        // poison so the fact this statement establishes survives.
        if let Some((kind, name, key, stored)) = indexed_record {
            post_scope = post_scope.with_indexed_narrowing(kind, &name, &key, stored);
        }
        // `forget_rebound_specials` (statement_evaluator.rb:4990): the node,
        // typed without evaluating its calls as statements, may rebind the
        // frame's match globals (`MatchRebinding.value_may_rebind?`) or set
        // `$_` (`LastLine.may_set?`). A lambda literal is the one exclusion:
        // the reference's `eval_lambda` runs its body under a block-entry
        // scope and leaves the enclosing specials alone, so the outer `$_`
        // survives a `-> { gets }` statement (:9047).
        //
        // A compound global write (`$~ ||= v`, `$_ &&= v`) lowers to an
        // `Other` / `Recovered` carrier that reaches here, but the
        // reference evaluates it in its own handler, never through
        // `forget_rebound_specials`: only its value operand is asked.
        if MATCH_FRAME_SWITCH_DEFAULT {
            let compound_global =
                crate::match_rebinding::is_compound_global_write_carrier(self.ast, node);
            if post_scope.match_globals_bound()
                && crate::match_rebinding::value_may_rebind_unless_carrier(
                    self.ast,
                    node,
                    compound_global,
                    Some(&post_scope),
                    post_scope.match_frame(),
                    self.typer,
                    self.interner,
                )
            {
                post_scope = post_scope.forget_match_globals();
            }
            if post_scope.last_line_bound()
                && !matches!(self.ast.get(node), Node::Lambda { .. })
                && crate::match_rebinding::may_set_unless_carrier(self.ast, node, compound_global)
            {
                post_scope = post_scope.forget_last_line();
            }
        }
        if unmodeled {
            (ty, post_scope.with_declined())
        } else {
            (ty, post_scope)
        }
    }

    /// Constructs outside S4's handler subset. Calls are included because
    /// `eval_call` owns real scope effects (implicit invalidations, mutation
    /// widening and block entry); using the expression type is useful for the
    /// shadow report but is not a scope model.
    fn unmodeled_construct(&self, node: NodeId) -> bool {
        match self.ast.get(node) {
            Node::Call { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::MultiWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::Loop { .. }
            | Node::BeginRescue { .. }
            | Node::Lambda { .. }
            | Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::UnmodeledWrite { .. }
            | Node::Definition { .. }
            | Node::ClassDef { .. }
            | Node::ModuleDef { .. }
            | Node::Alias { .. }
            | Node::Other { jump: None, .. } => true,
            // `StatementsKind::Inert` is never evaluated in the reference
            // either (`defined?`, BEGIN/END, super/yield operands), so a
            // scope passthrough is exact. Recovered carriers are the ones
            // whose hidden writes S13 must own.
            Node::Statements { kind, .. } => {
                !matches!(kind, StatementsKind::Sequence | StatementsKind::Inert)
            }
            _ => self.has_operand_effect(node),
        }
    }

    /// Conservative lowered-AST analogue of the write/jump half of
    /// `OperandEffects.any?`. A write or jump anywhere under an operand means
    /// the reference's `thread_operand` owns ordering; barriers are still
    /// conservatively crossed here because S4 declines either way.
    fn has_operand_effect(&self, node: NodeId) -> bool {
        match self.ast.get(node) {
            Node::LocalVariableWrite { .. }
            | Node::LocalVariableOpWrite { .. }
            | Node::MultiWrite { .. }
            | Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::ConstantWrite { .. }
            | Node::IndexWrite { .. }
            | Node::AttrWrite { .. }
            | Node::UnmodeledWrite { .. }
            | Node::Return { .. }
            | Node::Other { jump: Some(_), .. }
            | Node::Statements {
                kind: StatementsKind::Jump(_),
                ..
            } => true,
            _ => children_of(self.ast.get(node))
                .into_iter()
                .any(|child| self.has_operand_effect(child)),
        }
    }

    fn may_contain_call(&self, node: NodeId) -> bool {
        matches!(self.ast.get(node), Node::Call { .. })
            || children_of(self.ast.get(node))
                .into_iter()
                .any(|child| self.may_contain_call(child))
    }

    /// ScopeIndexer.propagate's S4 subset: expression-interior nodes inherit
    /// the nearest recorded entry scope. Recorded nodes keep the evaluator's
    /// more precise edge scope. This is intentionally not a parallel evaluator:
    /// it never recomputes flow, it only fills the table.
    fn propagate(&mut self, node: NodeId, inherited: &Scope) {
        if self.dead.contains(&node) {
            return;
        }
        let current = self
            .table
            .get(node)
            .cloned()
            .unwrap_or_else(|| inherited.clone());
        self.table.propagate(node, &current);
        // The entry scope of the declined node itself is still exact: it is
        // what evaluation saw before the node ran. Its interior is different —
        // an operand write may already have rebound a local a later operand
        // reads, and S13 owns that ordering. Do not leave a confidently
        // pre-write scope on those reads (review counterexample:
        // `x = 1; arr = [(x = "s"), x]`).
        let interior = if self.declined_interiors.contains(&node) {
            let mut interior = current.with_declined();
            if self.collection_declined_interiors.contains(&node) {
                interior = interior.with_collection_locals_declined();
            }
            if let Some(effects) = self.unmodeled_effects.get(&node) {
                // Interior reads cannot use the node's pre-write bindings as
                // though they were post-write evidence. The exact ordering is
                // part of the deferred construct, so poison every owned write
                // throughout the interior rather than only at its exit.
                interior = interior.with_declined_locals(effects.iter());
            }
            interior
        } else {
            current.clone()
        };
        for child in propagation_children_of(self.ast.get(node)) {
            self.propagate(child, &interior);
        }
    }
}

/// The `FixpointMachine` a loop body evaluation exposes to the shared
/// BodyFixpoint port. The machine owns no evaluator state of its own; it only
/// carries the loop-shaped context the reference passes through
/// `loop_body_exit_bindings`.
struct LoopFixpointMachine<'e, 'a, 'i> {
    evaluator: &'e mut Evaluator<'a, 'i>,
    node: NodeId,
    predicate: NodeId,
    body: Vec<NodeId>,
    kind: LoopKind,
    post_pred: Scope,
    pre_loop: Scope,
    names: Vec<String>,
    body_first: HashSet<String>,
    jumps: LoopJumps,
    content_mutated: HashSet<String>,
    break_pass: BreakPass,
    site_pass: Option<crate::loop_store_sites::Pass>,
}

impl body_fixpoint::FixpointMachine for LoopFixpointMachine<'_, '_, '_> {
    fn union(&mut self, left: TypeId, right: TypeId) -> TypeId {
        combinator_union(self.evaluator.interner, left, right)
    }

    fn widen_value_pinned(&mut self, ty: TypeId) -> TypeId {
        self.evaluator
            .typer
            .widen_value_pinned(ty, self.evaluator.interner)
    }

    fn untyped(&mut self) -> TypeId {
        self.evaluator.interner.untyped()
    }

    fn evaluate_body(&mut self, bindings: &HashMap<String, TypeId>) -> HashMap<String, TypeId> {
        let entry_bindings: HashMap<String, TypeId> = bindings
            .iter()
            .filter(|(name, _)| !self.body_first.contains(*name))
            .map(|(name, ty)| (name.clone(), *ty))
            .collect();
        self.break_pass.entry = Some(entry_bindings);

        if let Some(pass) = self.site_pass.as_mut() {
            pass.start(bindings);
        }
        let entry = self.evaluator.loop_pass_entry(
            self.node,
            self.predicate,
            self.kind,
            &self.body,
            &self.post_pred,
            &self.pre_loop,
            bindings,
            &self.body_first,
            &self.jumps,
            &self.content_mutated,
        );
        let previous_store_sites = self.evaluator.store_sites.clone();
        self.evaluator.store_sites = self
            .site_pass
            .as_ref()
            .map(|pass| pass.scopes.clone());
        let (_, exit_scope, breaks, values) =
            self.evaluator
                .loop_iteration(&self.body, &entry, &self.jumps, true, true);
        self.evaluator.store_sites = previous_store_sites;
        self.break_pass.arms = breaks;
        self.break_pass.values = values;

        self.names
            .iter()
            .filter_map(|name| {
                self.evaluator
                    .bound_type(&exit_scope, name)
                    .map(|ty| (name.clone(), ty))
            })
            .collect()
    }
}

/// The `FixpointMachine` a non-escaping block's captured-local write-back
/// exposes to the shared BodyFixpoint port (`write_back_block_captures`).
struct BlockFixpointMachine<'e, 'a, 'i> {
    evaluator: &'e mut Evaluator<'a, 'i>,
    node: NodeId,
    block_body: Vec<NodeId>,
    block_params: Vec<(String, BlockParamKind)>,
    names: Vec<String>,
    content_captures: Vec<String>,
    outer: Scope,
    recv_ty: Option<TypeId>,
    method: String,
    jumps: LoopJumps,
    break_arms: Vec<Scope>,
}

impl body_fixpoint::FixpointMachine for BlockFixpointMachine<'_, '_, '_> {
    fn union(&mut self, left: TypeId, right: TypeId) -> TypeId {
        combinator_union(self.evaluator.interner, left, right)
    }

    fn widen_value_pinned(&mut self, ty: TypeId) -> TypeId {
        self.evaluator
            .typer
            .widen_value_pinned(ty, self.evaluator.interner)
    }

    fn untyped(&mut self) -> TypeId {
        self.evaluator.interner.untyped()
    }

    fn evaluate_body(&mut self, bindings: &HashMap<String, TypeId>) -> HashMap<String, TypeId> {
        let mut entry = self.evaluator.block_pass_entry(
            self.node,
            &self.outer,
            &self.block_params,
            self.recv_ty,
            &self.method,
            bindings,
        );
        entry = self.evaluator.floor_entry_names(entry, &self.content_captures);
        let (_, exit_scope, breaks, _) =
            self.evaluator
                .loop_iteration(&self.block_body, &entry, &self.jumps, true, false);
        self.break_arms = breaks;
        self.names
            .iter()
            .filter_map(|name| {
                self.evaluator
                    .bound_type(&exit_scope, name)
                    .map(|ty| (name.clone(), ty))
            })
            .collect()
    }
}

/// The `FixpointMachine` a `Kernel#loop` block's write-back passes expose to
/// the shared BodyFixpoint port (upstream #2925).
struct KernelLoopFixpointMachine<'e, 'a, 'i> {
    evaluator: &'e mut Evaluator<'a, 'i>,
    base_entry: Scope,
    block_body: Vec<NodeId>,
    jumps: LoopJumps,
    names: Vec<String>,
    content_captures: Vec<String>,
}

impl body_fixpoint::FixpointMachine for KernelLoopFixpointMachine<'_, '_, '_> {
    fn union(&mut self, left: TypeId, right: TypeId) -> TypeId {
        combinator_union(self.evaluator.interner, left, right)
    }

    fn widen_value_pinned(&mut self, ty: TypeId) -> TypeId {
        self.evaluator
            .typer
            .widen_value_pinned(ty, self.evaluator.interner)
    }

    fn untyped(&mut self) -> TypeId {
        self.evaluator.interner.untyped()
    }

    fn evaluate_body(&mut self, bindings: &HashMap<String, TypeId>) -> HashMap<String, TypeId> {
        let mut entry = self.base_entry.clone();
        for (name, &ty) in bindings {
            if self.names.iter().any(|n| n == name) {
                entry = self.evaluator.bind_capture(&entry, name, ty);
            }
        }
        entry = self.evaluator.floor_entry_names(entry, &self.content_captures);
        let (_, exit_scope, _, _) =
            self.evaluator
                .loop_iteration(&self.block_body, &entry, &self.jumps, true, false);
        self.names
            .iter()
            .filter_map(|name| {
                self.evaluator
                    .bound_type(&exit_scope, name)
                    .map(|ty| (name.clone(), ty))
            })
            .collect()
    }
}

/// Whether a captured name is a local (reference `CapturedLocals.local_name?`):
/// ivars, cvars and globals are the non-local kind.
fn is_local_capture_name(name: &str) -> bool {
    !name.starts_with('@') && !name.starts_with('$')
}

/// Captured outer names an unknown block rebinds, reduced to the binding
/// kinds S7 tracks. Prism's `block_locals` already excludes a captured outer
/// local, so any write to a name in that list is block-scoped rather than a
/// rebind. Nested-block shadowing and foreign-self ivar resolution remain
/// conservative: over-inclusion only floors a capture.
fn captured_block_rebind_names(
    ast: &LoweredAst,
    body: &[NodeId],
    base_scope: &Scope,
    block_locals: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for name in loop_local_write_names(ast, body) {
        if block_locals.contains(&name)
            || base_scope.local(&name).is_none()
            || out.contains(&name)
        {
            continue;
        }
        out.push(name);
    }
    for name in loop_ivar_write_names(ast, body) {
        if base_scope.ivar(&name).is_some() && !out.contains(&name) {
            out.push(name);
        }
    }
    for name in loop_cvar_write_names(ast, body) {
        if base_scope.cvar(&name).is_some() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClosureEscape {
    NonEscaping,
    Unknown,
}

/// `ClosureEscapeAnalyzer.classify` catalogue half. Ancestry of a project
/// class is left `:unknown` — writing back a method the project defined is
/// the likely mis-implementation the slice names.
pub(crate) fn classify_closure_escape(
    interner: &Interner,
    typer: &Typer<'_>,
    recv_ty: Option<TypeId>,
    method: &str,
) -> ClosureEscape {
    let Some(recv_ty) = recv_ty else {
        return ClosureEscape::Unknown;
    };
    let Some(class) = receiver_class_name(interner, typer, recv_ty) else {
        return ClosureEscape::Unknown;
    };
    if non_escaping_for(&class, method) {
        ClosureEscape::NonEscaping
    } else {
        ClosureEscape::Unknown
    }
}

fn object_non_escaping_method(method: &str) -> bool {
    OBJECT_NON_ESCAPING.contains(&method)
}

/// Methods whose block is yielded the collection **element** (or Hash pair).
/// Everything else (`each_key`, `inject` memo, `each_slice`, …) binds
/// `Dynamic[top]` until the RBS block signature is ported (review PR #1205 A).
fn block_yields_collection_element(class: Option<&str>, method: &str) -> bool {
    let element = matches!(
        method,
        "each"
            | "reverse_each"
            | "map"
            | "collect"
            | "flat_map"
            | "collect_concat"
            | "filter_map"
            | "find"
            | "detect"
            | "find_index"
            | "find_all"
            | "any?"
            | "all?"
            | "none?"
            | "one?"
            | "count"
            | "tally"
            | "min_by"
            | "max_by"
            | "sort_by"
            | "minmax_by"
            | "partition"
            | "group_by"
            | "take_while"
            | "drop_while"
            | "each_with_index"
            | "each_with_object"
            | "each_entry"
            | "rfind"
    );
    match class {
        Some("Hash") => element || method == "each_pair",
        Some("Array") => {
            element
                || matches!(
                    method,
                    "select" | "filter" | "reject" | "keep_if" | "delete_if" | "index" | "rindex"
                )
        }
        Some("Set" | "Range" | "Enumerator" | "Enumerator::Lazy") => {
            element || matches!(method, "select" | "filter" | "reject")
        }
        Some("Integer") => matches!(method, "times" | "upto" | "downto"),
        Some("IO" | "File" | "StringIO") => {
            element
                || matches!(
                    method,
                    "each_line" | "each_byte" | "each_char" | "each_codepoint" | "foreach"
                )
        }
        _ => element || matches!(method, "select" | "filter" | "reject"),
    }
}

pub(crate) fn non_escaping_for(class: &str, method: &str) -> bool {
    if object_non_escaping_method(method) {
        return true;
    }
    // v0.5.1 catalogue (#3815/#3744): the staged `object_effects_tables`
    // constants, so `chunk`/`chunk_while`/`slice_*`/`tally` are deferred and
    // `Enumerator::Lazy` keeps only its eager methods non-escaping.
    match class {
        "Array" => {
            ENUMERABLE_NON_ESCAPING.contains(&method) || ARRAY_NON_ESCAPING.contains(&method)
        }
        "Hash" => ENUMERABLE_NON_ESCAPING.contains(&method) || HASH_NON_ESCAPING.contains(&method),
        "Range" => {
            ENUMERABLE_NON_ESCAPING.contains(&method) || RANGE_NON_ESCAPING.contains(&method)
        }
        "Set" | "Enumerator" => ENUMERABLE_NON_ESCAPING.contains(&method),
        "Enumerator::Lazy" => LAZY_NON_ESCAPING.contains(&method),
        "Integer" => INTEGER_NON_ESCAPING.contains(&method),
        "IO" | "File" => {
            ENUMERABLE_NON_ESCAPING.contains(&method)
                || IO_ITERATION.contains(&method)
                || IO_SINGLETON_ITERATION.contains(&method)
        }
        "StringIO" => {
            ENUMERABLE_NON_ESCAPING.contains(&method) || IO_ITERATION.contains(&method)
        }
        _ => false,
    }
}

fn receiver_class_name(interner: &Interner, typer: &Typer<'_>, ty: TypeId) -> Option<String> {
    match interner.get(ty) {
        Type::Nominal { class, .. } => typer
            .index
            .class_name_for_id(*class)
            .map(str::to_string),
        Type::Singleton(class) => typer.index.class_name_for_id(*class).map(str::to_string),
        Type::Tuple(_) => Some("Array".to_string()),
        Type::HashShape(_, _) => Some("Hash".to_string()),
        Type::IntegerRange { .. } => Some("Range".to_string()),
        Type::FloatRange(_) => Some("Float".to_string()),
        Type::Constant(scalar) => match scalar {
            Scalar::Int(_) | Scalar::BigInt(_) => Some("Integer".to_string()),
            Scalar::Float(_) => Some("Float".to_string()),
            Scalar::Str(_) | Scalar::BrokenStr(_) => Some("String".to_string()),
            Scalar::Sym(_) => Some("Symbol".to_string()),
            Scalar::Bool(true) => Some("TrueClass".to_string()),
            Scalar::Bool(false) => Some("FalseClass".to_string()),
            Scalar::Nil => Some("NilClass".to_string()),
            Scalar::Range(_) => Some("Range".to_string()),
            Scalar::Regexp(_) => Some("Regexp".to_string()),
            Scalar::Opaque(o) => Some(o.class.to_string()),
        },
        Type::Refined { base, .. } | Type::Difference { base, .. } => {
            receiver_class_name(interner, typer, *base)
        }
        _ => None,
    }
}

fn block_param_shadow(block_params: &[(String, BlockParamKind)]) -> HashSet<String> {
    block_params
        .iter()
        .filter(|(_, kind)| !matches!(kind, BlockParamKind::ImplicitRest))
        .map(|(name, _)| name.clone())
        .collect()
}

/// `BlockCallTiming.may_raise_stop_iteration?` on lowered nodes. A whitelist
/// node still scans its children; anything else may dispatch user/core code
/// and therefore may raise.
fn may_raise_stop_iteration(ast: &LoweredAst, node: NodeId) -> bool {
    let free_shape = match ast.get(node) {
        Node::Statements { .. }
        | Node::Other {
            jump: Some(JumpKind::Next | JumpKind::Break | JumpKind::Redo),
            ..
        }
        | Node::LocalVariableRead { .. }
        | Node::LocalVariableWrite { .. }
        | Node::InstanceVariableWrite { .. }
        | Node::StringLit { .. }
        | Node::SymbolLit { .. }
        | Node::NilLit { .. }
        | Node::TrueLit { .. }
        | Node::FalseLit { .. }
        | Node::IntegerLit { .. }
        | Node::FloatLit { .. }
        | Node::RationalLit { .. }
        | Node::ImaginaryLit { .. }
        | Node::If { .. }
        | Node::Logical { .. }
        | Node::ArrayLit { .. }
        | Node::Return { .. }
        | Node::SelfExpr { .. } => true,
        Node::VariableRead { name, .. } => name.starts_with('@') && !name.starts_with("@@"),
        _ => false,
    };
    if !free_shape {
        return true;
    }
    children_of(ast.get(node))
        .into_iter()
        .any(|child| may_raise_stop_iteration(ast, child))
}

/// `JumpTargets` on the lowered tree. `node` itself is already below the
/// construct being scanned, so a loop/lambda/def/class node is always a
/// boundary. A call's receiver and arguments remain in the enclosing control
/// flow, but its literal block retargets jumps and is not descended into.
fn collect_targeting_jumps(
    ast: &LoweredAst,
    node: NodeId,
    nexts: &mut HashSet<NodeId>,
    breaks: &mut HashSet<NodeId>,
    redoes: &mut bool,
) {
    match ast.get(node) {
        Node::Loop { .. }
        | Node::Lambda { .. }
        | Node::Definition { .. }
        | Node::ClassDef { .. }
        | Node::ModuleDef { .. } => return,
        Node::Other {
            jump: Some(JumpKind::Next),
            ..
        } => {
            nexts.insert(node);
        }
        Node::Other {
            jump: Some(JumpKind::Break),
            ..
        } => {
            breaks.insert(node);
        }
        Node::Statements {
            kind: StatementsKind::Jump(kind),
            ..
        } => match kind {
            JumpKind::Next => {
                nexts.insert(node);
            }
            JumpKind::Break => {
                breaks.insert(node);
            }
            JumpKind::Redo => *redoes = true,
            JumpKind::Retry => {}
        },
        _ => {}
    }

    for child in jump_target_children(ast.get(node)) {
        collect_targeting_jumps(ast, child, nexts, breaks, redoes);
    }
}

fn jump_target_children(node: &Node) -> Vec<NodeId> {
    match node {
        Node::Call {
            receiver, args, ..
        } => receiver.iter().copied().chain(args.iter().copied()).collect(),
        Node::Loop { .. }
        | Node::Lambda { .. }
        | Node::Definition { .. }
        | Node::ClassDef { .. }
        | Node::ModuleDef { .. } => Vec::new(),
        shaped => children_of(shaped),
    }
}

/// Variable reads (locals plus sigilled variables) anywhere under `node`.
/// This is the lowered analogue of the portion of `OperandEffects.
/// read_variables` the loop predicate-pin rule needs.
fn read_variables_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
        match ast.get(node) {
            Node::LocalVariableRead { name, .. } | Node::VariableRead { name, .. } => {
                out.insert(name.clone());
            }
            Node::LocalVariableOpWrite { name, .. } => {
                out.insert(name.clone());
            }
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } if write.rereads => {
                out.insert(write.name.clone());
            }
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, out);
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, &mut out);
    out
}

fn jump_entries_scoped(
    _ast: &LoweredAst,
    entries: Vec<(NodeId, Scope)>,
    targets: Option<&HashSet<NodeId>>,
) -> Vec<Scope> {
    let Some(targets) = targets else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|(node, scope)| targets.contains(&node).then_some(scope))
        .collect()
}

fn jump_entries_typed(
    _ast: &LoweredAst,
    entries: Vec<(NodeId, TypeId)>,
    targets: Option<&HashSet<NodeId>>,
) -> Vec<TypeId> {
    let Some(targets) = targets else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|(node, ty)| targets.contains(&node).then_some(ty))
        .collect()
}

/// Conservative any-`break` scan for `loop_body_breaks?`. Unlike the targeting
/// scan this deliberately crosses loop/block boundaries: the reference bails
/// on every BreakNode under the body, even one that cannot target this loop.
fn contains_jump_kind(ast: &LoweredAst, node: NodeId, kind: JumpKind) -> bool {
    let matched = match ast.get(node) {
        Node::Other { jump, .. } => *jump == Some(kind),
        Node::Statements {
            kind: StatementsKind::Jump(jump),
            ..
        } => *jump == kind,
        _ => false,
    };
    matched
        || children_of(ast.get(node))
            .into_iter()
            .any(|child| contains_jump_kind(ast, child, kind))
}

/// Every local-write name under a loop body in pre-order. The reference's
/// loop scan has no introduced-name filter: a loop body shares the surrounding
/// scope, and nested blocks may capture outer locals. Multi-write, op-write,
/// unmodeled write and nested-`for` index forms count as writes.
fn loop_local_write_names(ast: &LoweredAst, body: &[NodeId]) -> Vec<String> {
    fn push(out: &mut Vec<String>, name: &str) {
        if !out.iter().any(|seen| seen == name) {
            out.push(name.to_string());
        }
    }

    fn visit(ast: &LoweredAst, node: NodeId, out: &mut Vec<String>) {
        match ast.get(node) {
            Node::LocalVariableWrite { name, .. } | Node::LocalVariableOpWrite { name, .. } => {
                push(out, name);
            }
            Node::MultiWrite { targets, .. } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                for (name, _) in bound {
                    push(out, &name);
                }
            }
            Node::UnmodeledWrite { names, .. } => {
                for name in names {
                    push(out, name);
                }
            }
            Node::Loop { index, .. } => {
                for (name, _) in index {
                    push(out, name);
                }
            }
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, out);
        }
    }

    let mut out = Vec::new();
    for &stmt in body {
        visit(ast, stmt, &mut out);
    }
    out
}

/// Instance-variable writes under a loop body, in pre-order.
fn loop_ivar_write_names(ast: &LoweredAst, body: &[NodeId]) -> Vec<String> {
    fn push(out: &mut Vec<String>, name: &str) {
        if !out.iter().any(|seen| seen == name) {
            out.push(name.to_string());
        }
    }

    fn visit(ast: &LoweredAst, node: NodeId, out: &mut Vec<String>) {
        match ast.get(node) {
            Node::InstanceVariableWrite { name, .. } => push(out, name),
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } if write.name.starts_with('@') && !write.name.starts_with("@@") => {
                push(out, &write.name)
            }
            Node::MultiWrite { targets, .. } => {
                collect_target_ivars(targets, &mut |name| push(out, name));
            }
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, out);
        }
    }

    let mut out = Vec::new();
    for &stmt in body {
        visit(ast, stmt, &mut out);
    }
    out
}

/// Class-variable writes under a loop/block body, in pre-order: plain
/// `VariableWrite` (`@@x = v`), compound `UnmodeledWrite` (`@@x += v`),
/// multi-assign targets, `rescue => @@x` references and `for @@x` indices.
fn loop_cvar_write_names(ast: &LoweredAst, body: &[NodeId]) -> Vec<String> {
    fn push(out: &mut Vec<String>, name: &str) {
        if name.starts_with("@@") && !out.iter().any(|seen| seen == name) {
            out.push(name.to_string());
        }
    }

    fn visit(ast: &LoweredAst, node: NodeId, out: &mut Vec<String>) {
        match ast.get(node) {
            Node::VariableWrite { name, .. } => push(out, name),
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } => push(out, &write.name),
            Node::MultiWrite { targets, .. } => {
                let mut names = Vec::new();
                targets.collect_non_local_names(&mut names);
                for (name, _) in names {
                    push(out, &name);
                }
            }
            Node::BeginRescue { clauses, .. } => {
                for clause in clauses {
                    if let rigor_parse::RescueReference::Cvar(name) = &clause.reference {
                        push(out, name);
                    }
                }
            }
            Node::Loop {
                index_target: Some(MultiTarget::ClassVariable { name, .. }),
                ..
            } => push(out, name),
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, out);
        }
    }

    let mut out = Vec::new();
    for &stmt in body {
        visit(ast, stmt, &mut out);
    }
    out
}

fn collect_target_ivars(targets: &rigor_parse::MultiTargets, push: &mut impl FnMut(&str)) {
    fn visit(target: &MultiTarget, push: &mut impl FnMut(&str)) {
        match target {
            MultiTarget::Ivar { name, .. } => push(name),
            MultiTarget::Nested(nested) => {
                for target in &nested.lefts {
                    visit(target, push);
                }
                if let Some(target) = nested.rest.as_deref() {
                    visit(target, push);
                }
                for target in &nested.rights {
                    visit(target, push);
                }
            }
            _ => {}
        }
    }
    for target in &targets.lefts {
        visit(target, push);
    }
    if let Some(target) = targets.rest.as_deref() {
        visit(target, push);
    }
    for target in &targets.rights {
        visit(target, push);
    }
}

/// Receiver roots of an `IndexWrite` (`h[:a] ||= v`) anywhere under `body`.
/// Used by S12 content write-back to drop the outer indexed record.
fn index_write_roots(ast: &LoweredAst, body: &[NodeId]) -> Vec<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut Vec<String>) {
        if let Node::IndexWrite {
            receiver: Some(receiver),
            ..
        } = ast.get(node)
        {
            if let Some(name) = root_variable_name(ast, *receiver) {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, out);
        }
    }
    let mut out = Vec::new();
    for &stmt in body {
        visit(ast, stmt, &mut out);
    }
    out
}

/// Locals whose collection contents a loop body may mutate in place. This is
/// only the relevance envelope for the missing S11c writeback, so it is
/// deliberately conservative and crosses closure boundaries.
fn content_mutated_locals_in(ast: &LoweredAst, body: &[NodeId]) -> HashSet<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
        match ast.get(node) {
            Node::Call {
                receiver: Some(receiver),
                method,
                ..
            } if MUTATOR_METHODS.contains(&method.as_str()) => {
                if let Some(name) = root_local_name(ast, *receiver) {
                    out.insert(name);
                }
            }
            Node::IndexWrite {
                receiver: Some(receiver),
                ..
            } => {
                if let Some(name) = root_local_name(ast, *receiver) {
                    out.insert(name);
                }
            }
            Node::Loop { index_writes, .. } => {
                out.extend(index_writes.iter().map(|(name, _, _)| name.clone()));
            }
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, out);
        }
    }
    let mut out = HashSet::new();
    for &stmt in body {
        visit(ast, stmt, &mut out);
    }
    out
}

/// Conservative `for_may_mutate?`: a call, write, or target store may reach
/// the iterated collection. Precision-erasing shape machinery is outside S7;
/// this bit keeps the loop value on the safe Dynamic side when it may matter.
fn may_contain_collection_mutation(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::Call { .. }
        | Node::IndexWrite { .. }
        | Node::AttrWrite { .. }
        | Node::MultiWrite { .. }
        | Node::LocalVariableOpWrite { .. }
        | Node::UnmodeledWrite { .. } => true,
        shaped => children_of(shaped)
            .into_iter()
            .any(|child| may_contain_collection_mutation(ast, child)),
    }
}

/// Every local read/write name syntactically inside `node`, ignoring scope
/// barriers. This is not a flow analysis; it is the relevance envelope for an
/// unsupported narrowing. Over-inclusion only declines a reader.
fn local_names_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    let mut out = local_read_names_in(ast, node);
    out.extend(local_write_names_in(ast, node));
    out
}

pub(crate) fn local_read_names_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
        match ast.get(node) {
            // Def/class/module bodies do not close over outer locals. Their
            // reads cannot be narrowed by the outer predicate either.
            Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
            Node::Definition {
                singleton_operand, ..
            } => {
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, out);
                }
            }
            Node::LocalVariableRead { name, .. } => {
                out.insert(name.clone());
            }
            shaped => {
                for child in children_of(shaped) {
                    visit(ast, child, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, &mut out);
    out
}

/// Bare-local writes that can affect the scope evaluating `node`. Unlike the
/// deliberately scope-blind operand census, this relevance scan respects Ruby's
/// independent def/class/module local scopes and Prism's `block_locals`: a
/// write to a block-local `|h|` is not a rebind of an outer `h`. Writes in a
/// lambda or captured block still count — the evaluator cannot know when that
/// closure runs, so poisoning them is the safe decline.
fn local_write_names_in(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_local_write_names_in(ast, node, &HashSet::new(), &mut out);
    out
}

fn collect_local_write_names_in(
    ast: &LoweredAst,
    node: NodeId,
    shadowed: &HashSet<String>,
    out: &mut HashSet<String>,
) {
    fn visit(
        ast: &LoweredAst,
        node: NodeId,
        shadowed: &HashSet<String>,
        out: &mut HashSet<String>,
    ) {
        match ast.get(node) {
            Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
            Node::Definition {
                singleton_operand, ..
            } => {
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, shadowed, out);
                }
            }
            Node::LocalVariableWrite { name, value, .. }
            | Node::LocalVariableOpWrite { name, value, .. } => {
                if !shadowed.contains(name) {
                    out.insert(name.clone());
                }
                visit(ast, *value, shadowed, out);
            }
            Node::UnmodeledWrite { names, .. } => {
                out.extend(
                    names
                        .iter()
                        .filter(|name| {
                            !shadowed.contains(*name)
                                && !name.starts_with('@')
                                && !name.starts_with('$')
                        })
                        .cloned(),
                );
            }
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                out.extend(
                    bound
                        .into_iter()
                        .map(|(name, _)| name)
                        .filter(|name| !shadowed.contains(name)),
                );
                visit(ast, *value, shadowed, out);
                for &target_expr in target_exprs {
                    visit(ast, target_expr, shadowed, out);
                }
            }
            Node::Loop {
                index,
                predicate,
                body,
                ..
            } => {
                out.extend(
                    index
                        .iter()
                        .map(|(name, _)| name.clone())
                        .filter(|name| !shadowed.contains(name)),
                );
                if let Some(predicate) = predicate {
                    visit(ast, *predicate, shadowed, out);
                }
                for &child in body {
                    visit(ast, child, shadowed, out);
                }
            }
            Node::BeginRescue {
                body, clauses, ..
            } => {
                for &child in body {
                    visit(ast, child, shadowed, out);
                }
                for clause in clauses {
                    if let Some(name) = &clause.bound_name {
                        if !shadowed.contains(name) {
                            out.insert(name.clone());
                        }
                    }
                    for &child in clause.exceptions.iter().chain(&clause.body) {
                        visit(ast, child, shadowed, out);
                    }
                }
            }
            Node::Call {
                receiver,
                args,
                block_body,
                block_locals,
                ..
            } => {
                if let Some(receiver) = receiver {
                    visit(ast, *receiver, shadowed, out);
                }
                for &arg in args {
                    visit(ast, arg, shadowed, out);
                }
                if !block_body.is_empty() {
                    let mut inner = shadowed.clone();
                    inner.extend(block_locals.iter().cloned());
                    for &child in block_body {
                        visit(ast, child, &inner, out);
                    }
                }
            }
            Node::Lambda { body, locals, .. } => {
                let mut inner = shadowed.clone();
                inner.extend(locals.iter().cloned());
                for &child in body {
                    visit(ast, child, &inner, out);
                }
            }
            shaped => {
                for child in children_of(shaped) {
                    visit(ast, child, shadowed, out);
                }
            }
        }
    }
    visit(ast, node, shadowed, out);
}

/// Mutation receivers inside an unentered closure body, as
/// `(root, method, mutation span, part-only)`. The scan threads block-local
/// shadow sets the way `collect_local_write_names_in` does: a block parameter
/// or closure-first local of the same name is not the outer capture. Nested
/// closures capture too, so only def/class/module bodies are barriers here.
fn collect_closure_mutation_receivers_in(
    ast: &LoweredAst,
    node: NodeId,
    shadowed: &HashSet<String>,
    out: &mut Vec<(String, String, Span, bool)>,
) {
    let shaped = ast.get(node);
    match shaped {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => return,
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            block_locals,
            span,
            ..
        } => {
            if MUTATOR_METHODS.contains(&method.as_str())
                && let Some(receiver) = receiver
                && let Some(name) = root_variable_name(ast, *receiver)
                && !shadowed.contains(&name)
            {
                out.push((name, method.clone(), *span, false));
            }
            if let Some(receiver) = receiver {
                collect_closure_mutation_receivers_in(ast, *receiver, shadowed, out);
            }
            for &arg in args {
                collect_closure_mutation_receivers_in(ast, arg, shadowed, out);
            }
            let mut inner = shadowed.clone();
            inner.extend(block_locals.iter().cloned());
            for &child in block_body {
                collect_closure_mutation_receivers_in(ast, child, &inner, out);
            }
            return;
        }
        Node::Lambda { body, locals, .. } => {
            let mut inner = shadowed.clone();
            inner.extend(locals.iter().cloned());
            for &child in body {
                collect_closure_mutation_receivers_in(ast, child, &inner, out);
            }
            return;
        }
        Node::IndexWrite {
            receiver: Some(receiver),
            span,
            ..
        } => {
            if let Some(name) = root_variable_name(ast, *receiver)
                && !shadowed.contains(&name)
            {
                out.push((name, "[]=".to_string(), *span, false));
            }
        }
        Node::MultiWrite { targets, span, .. } => {
            for (name, write_span, _) in targets.index_writes() {
                if !shadowed.contains(&name) {
                    out.push((name, "[]=".to_string(), write_span, false));
                }
            }
            let _ = span;
        }
        Node::Loop { index_writes, .. } => {
            for (name, write_span, _) in index_writes {
                if !shadowed.contains(name) {
                    out.push((name.clone(), "[]=".to_string(), *write_span, false));
                }
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                for (name, write_span, _) in &clause.index_writes {
                    if !shadowed.contains(name) {
                        out.push((name.clone(), "[]=".to_string(), *write_span, false));
                    }
                }
            }
        }
        _ => {}
    }
    for child in children_of(shaped) {
        collect_closure_mutation_receivers_in(ast, child, shadowed, out);
    }
}

/// The binding slot a sigiled or bare variable name occupies. Names in the
/// lowered arena already carry their sigils; a plain name is a local.
fn variable_binding(scope: &Scope, name: &str) -> Option<TypeId> {
    if name.starts_with("@@") {
        scope.cvar(name)
    } else if name.starts_with('@') {
        scope.ivar(name)
    } else if name.starts_with('$') {
        scope.global(name)
    } else {
        scope.local(name)
    }
}

/// Rebind the slot [`variable_binding`] reads. Local rebinds preserve the
/// evaluator's per-local poison bit; non-local writes have no per-name poison
/// yet and rely on the binding transition itself being modelled.
fn rebind_variable(scope: &Scope, name: &str, ty: TypeId) -> Scope {
    if name.starts_with("@@") {
        scope.with_cvar(name, ty)
    } else if name.starts_with('@') {
        scope.with_ivar(name, ty)
    } else if name.starts_with('$') {
        scope.with_global(name, ty)
    } else {
        rebind_preserving_decline(scope, name, ty)
    }
}

/// `ConstructionEscape.escaped?` (construction_escape.rb:102) on the lowered
/// arena. Conservative: an unknown method, an argument position, a closure
/// interior or a frame-reflective call withholds the fact. `source` answers
/// the reference's `project_defines?` veto (construction_escape.rb:88): an
/// admitted call whose name the project defines anywhere — a reopen, a
/// prepended or included module, a refinement, any class at all — escapes
/// the local all the same, because a def can put that name on Array, Hash
/// or Set without the seam seeing the owner.
fn construction_escaped(
    source: &crate::source_index::SourceIndex,
    ast: &LoweredAst,
    body: &[NodeId],
    name: &str,
    class_name: &str,
) -> bool {
    fn is_local_read(ast: &LoweredAst, node: NodeId, name: &str) -> bool {
        matches!(ast.get(node), Node::LocalVariableRead { name: n, .. } if n == name)
    }
    fn contains_local_ref(ast: &LoweredAst, node: NodeId, name: &str) -> bool {
        match ast.get(node) {
            Node::LocalVariableRead { name: n, .. }
            | Node::LocalVariableWrite { name: n, .. }
            | Node::LocalVariableOpWrite { name: n, .. } => n == name,
            _ => children_of(ast.get(node))
                .into_iter()
                .any(|child| contains_local_ref(ast, child, name)),
        }
    }
    /// `frame_access?`'s `TOPLEVEL_BINDING` arm (construction_escape.rb:170):
    /// a top-level binding reference under any qualification reaches the
    /// frame's locals by name.
    fn is_toplevel_binding(node: &Node) -> bool {
        match node {
            Node::ConstantRead { name, .. } => {
                name == "TOPLEVEL_BINDING" || name.ends_with("::TOPLEVEL_BINDING")
            }
            _ => false,
        }
    }
    fn contains_local_ref_or_binding(ast: &LoweredAst, node: NodeId, name: &str) -> bool {
        contains_local_ref(ast, node, name) || is_toplevel_binding(ast.get(node))
    }
    fn frame_access(method: &str) -> bool {
        matches!(
            method,
            "binding"
                | "eval"
                | "local_variable_get"
                | "local_variable_set"
                | "instance_variable_set"
                | "instance_eval"
                | "class_eval"
                | "module_eval"
                | "send"
                | "__send__"
                | "public_send"
        )
    }
    /// The reference's `project_defines?` (construction_escape.rb:88): an
    /// admitted name the project defines anywhere escapes. Deliberately
    /// coarse — `project_defines_method_name` — exactly like the other
    /// `project_method_name?` ports (narrowing's exit veto, block_call's
    /// iterator gate).
    fn admitted(source: &crate::source_index::SourceIndex, method: &str) -> bool {
        !source.project_defines_method_name(method)
    }
    fn safe_receiver(
        source: &crate::source_index::SourceIndex,
        method: &str,
        class_name: &str,
        discarded: bool,
    ) -> bool {
        let by_class_set_contains = |table: &[(&str, &[&str])], class: &str, name: &str| {
            table
                .iter()
                .any(|&(owner, selectors)| owner == class && selectors.contains(&name))
        };
        if by_class_set_contains(CONSTRUCTION_READERS, class_name, method)
            || by_class_set_contains(CONSTRUCTION_BLOCK_READERS, class_name, method)
        {
            return admitted(source, method);
        }
        if !discarded {
            return false;
        }
        if by_class_set_contains(CONSTRUCTION_ITERATORS, class_name, method) {
            return admitted(source, method);
        }
        match class_name {
            "Array" => {
                crate::ARRAY_MUTATORS.contains(&method) && admitted(source, method)
            }
            "Hash" => {
                (crate::HASH_MUTATORS.contains(&method)
                    || crate::HASH_LOOKUP_MUTATORS.contains(&method))
                    && admitted(source, method)
            }
            _ => crate::MUTATOR_METHODS.contains(&method) && admitted(source, method),
        }
    }
    fn walk(
        source: &crate::source_index::SourceIndex,
        ast: &LoweredAst,
        node: NodeId,
        name: &str,
        class_name: &str,
        discarded: bool,
    ) -> bool {
        match ast.get(node) {
            Node::Call {
                receiver,
                method,
                args,
                block_body,
                block_span,
                ..
            } => {
                if frame_access(method) {
                    return true;
                }
                if let Some(recv) = *receiver {
                    if is_local_read(ast, recv, name) {
                        if !safe_receiver(source, method, class_name, discarded) {
                            return true;
                        }
                    } else if walk(source, ast, recv, name, class_name, false) {
                        return true;
                    }
                }
                if args
                    .iter()
                    .any(|&arg| contains_local_ref_or_binding(ast, arg, name))
                {
                    return true;
                }
                if block_span.is_some()
                    && block_body
                        .iter()
                        .any(|&b| contains_local_ref_or_binding(ast, b, name))
                {
                    return true;
                }
                false
            }
            Node::Lambda { body, .. } => {
                body.iter().any(|&b| contains_local_ref_or_binding(ast, b, name))
            }
            Node::IndexWrite {
                receiver,
                indices,
                value,
                ..
            } => {
                if let Some(recv) = *receiver {
                    if is_local_read(ast, recv, name) {
                        if !safe_receiver(source, "[]=", class_name, discarded) {
                            return true;
                        }
                    } else if walk(source, ast, recv, name, class_name, false) {
                        return true;
                    }
                }
                indices
                    .iter()
                    .any(|&i| contains_local_ref_or_binding(ast, i, name))
                    || contains_local_ref_or_binding(ast, *value, name)
            }
            Node::LocalVariableWrite { name: n, value, .. } if n == name => {
                // A write whose value is used (`a = b = …`) escapes; a
                // statement-position write does not.
                !discarded || walk(source, ast, *value, name, class_name, false)
            }
            node if is_toplevel_binding(node) => true,
            _ => children_of(ast.get(node))
                .into_iter()
                .any(|child| walk(source, ast, child, name, class_name, false)),
        }
    }
    body
        .iter()
        .any(|&stmt| walk(source, ast, stmt, name, class_name, true))
}

/// Mutation write-back: the binding still names the same object, so
/// `with_mutated_local` keeps construction facts (scope.rb:930). Sigilled
/// slots have no construction-fact table.
fn rebind_mutated_variable(scope: &Scope, name: &str, ty: TypeId) -> Scope {
    if name.starts_with("@@") {
        scope.with_cvar(name, ty)
    } else if name.starts_with('@') {
        scope.with_ivar(name, ty)
    } else if name.starts_with('$') {
        scope.with_global(name, ty)
    } else {
        let poisoned = scope.local_declined(name);
        let rebound = scope.with_mutated_local(name, ty);
        if poisoned {
            rebound.with_declined_local(name)
        } else {
            rebound
        }
    }
}
/// The stable bare-local root of a receiver expression, where lowering makes
/// one visible. Parentheses are already erased for ordinary expressions; the
/// transparent one-statement carriers are the only wrapper worth looking
/// through here.
pub(crate) fn root_local_name(ast: &LoweredAst, node: NodeId) -> Option<String> {
    match ast.get(node) {
        Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
            Some(name.clone())
        }
        Node::BeginRescue { body, clauses, .. } if clauses.is_empty() && body.len() == 1 => {
            root_local_name(ast, body[0])
        }
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } if body.len() == 1 => root_local_name(ast, body[0]),
        _ => None,
    }
}

/// [`root_local_name`], widened to a sigiled receiver read (`@x`, `@@c`,
/// `$g`). Receiver mutation widens the object named by any of those slots in
/// the reference; keeping the scan local-only would leave the pre-mutation
/// type visible after exception re-evaluation.
fn root_variable_name(ast: &LoweredAst, node: NodeId) -> Option<String> {
    if let Node::VariableRead { name, .. } = ast.get(node) {
        return Some(name.clone());
    }
    root_local_name(ast, node)
}

fn collect_unmodeled_writes(ast: &LoweredAst) -> Vec<(Span, Vec<String>)> {
    ast.iter()
        .filter_map(|(_, shaped)| match shaped {
            Node::UnmodeledWrite { span, names, .. } if !names.is_empty() => {
                Some((*span, names.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Whether a Hash/Array receiver can carry the verbatim indexed slot a
/// compound `||=` records. String is deliberately false (`[]=` splices; the
/// reference records nothing), unknown carriers are true on the zero-FP side.
fn indexed_slot_receiver_can_narrow(
    typer: &Typer<'_>,
    interner: &Interner,
    ty: TypeId,
) -> bool {
    match interner.get(ty) {
        Type::Tuple(_) | Type::HashShape(_, _) => true,
        Type::Nominal { class, .. } => matches!(
            typer.index.class_name_for_id(*class),
            Some("Array" | "Hash")
        ),
        Type::Union(members) => members
            .iter()
            .any(|&member| indexed_slot_receiver_can_narrow(typer, interner, member)),
        Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => false,
        Type::Constant(_) => false,
        _ => true,
    }
}

/// Receiver roots whose element/attribute evidence an unmodelled compound
/// write can refine. Only `||=` records the narrowing in the reference
/// (`eval_index_or_write` / attribute compound writes); plain `[]=` widens
/// and is already modelled through `widen_mutated_binding`.
fn unstable_receiver_roots_in(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &Interner,
) -> HashSet<String> {
    fn visit(
        ast: &LoweredAst,
        node: NodeId,
        scope: &Scope,
        typer: &Typer<'_>,
        interner: &Interner,
        out: &mut HashSet<String>,
    ) {
        match ast.get(node) {
            Node::IndexWrite {
                receiver: Some(receiver),
                compound: Compound::Or,
                ..
            } => {
                if let Some(name) = root_local_name(ast, *receiver) {
                    let can_narrow = scope
                        .local(&name)
                        .is_none_or(|ty| indexed_slot_receiver_can_narrow(typer, interner, ty));
                    if can_narrow {
                        out.insert(name);
                    }
                }
            }
            Node::AttrWrite {
                receiver: Some(receiver),
                compound: Compound::Or,
                ..
            } => {
                if let Some(name) = root_local_name(ast, *receiver) {
                    out.insert(name);
                }
            }
            // Def/class/module bodies cannot write outer locals, but their
            // compound writes can still be irrelevantly expensive to scan;
            // skipping them is exact for this outer-effect census. Lambdas
            // and blocks are deliberately traversed because they capture.
            Node::ClassDef { .. } | Node::ModuleDef { .. } | Node::Definition { .. } => return,
            _ => {}
        }
        for child in children_of(ast.get(node)) {
            visit(ast, child, scope, typer, interner, out);
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, scope, typer, interner, &mut out);
    out
}

fn rebind_preserving_decline(scope: &Scope, name: &str, ty: TypeId) -> Scope {
    let poisoned = scope.local_declined(name);
    let rebound = scope.with_local(name, ty);
    if poisoned {
        rebound.with_declined_local(name)
    } else {
        rebound
    }
}

/// Children the ScopeIndexer-style propagation may fill. Closure barriers and
/// jump operands are excluded: lambda bodies are evaluated under a different
/// scope by later slices, and an unevaluated jump argument must stay
/// "unrecorded" rather than borrowing the jump's entry scope.
fn propagation_children_of(node: &Node) -> Vec<NodeId> {
    match node {
        Node::Lambda { .. }
        | Node::Return { .. }
        | Node::Statements {
            kind: StatementsKind::Inert | StatementsKind::Jump(_),
            ..
        } => Vec::new(),
        Node::Call { receiver, args, .. } => receiver.iter().chain(args.iter()).copied().collect(),
        shaped => children_of(shaped),
    }
}

/// Structural children of a lowered node, for table propagation and the
/// conservative operand scan. Evaluation order is preserved where the lowered
/// representation exposes it, but this helper is not itself a flow walker.
/// `ReflectiveIvarWrite.literal_name`: a literal `:@x` / `"@x"` ivar name.
fn literal_ivar_name(ast: &LoweredAst, node: NodeId) -> Option<String> {
    let name = match ast.get(node) {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => value.clone(),
        _ => return None,
    };
    (name.starts_with('@') && !name.starts_with("@@")).then_some(name)
}

/// `StatementEvaluator::MODIFIER_LITERALS` (`statement_evaluator.rb:4948`):
/// a fallback literal reading no state.
fn modifier_literal(ast: &LoweredAst, node: Option<NodeId>) -> bool {
    let Some(node) = node else {
        return false;
    };
    matches!(
        ast.get(node),
        Node::NilLit { .. }
            | Node::TrueLit { .. }
            | Node::FalseLit { .. }
            | Node::IntegerLit { .. }
            | Node::FloatLit { .. }
            | Node::StringLit { .. }
            | Node::SymbolLit { .. }
    )
}

pub(crate) fn children_of(node: &Node) -> Vec<NodeId> {
    match node {
        Node::Program { body, .. } | Node::Statements { body, .. } => body.clone(),
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => vec![*value],
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => vec![write.value],
        Node::MultiWrite {
            value,
            target_exprs,
            ..
        } => std::iter::once(*value)
            .chain(target_exprs.iter().copied())
            .collect(),
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => receiver
            .iter()
            .copied()
            .chain(indices.iter().copied())
            .chain(std::iter::once(*value))
            .collect(),
        Node::AttrWrite {
            receiver, value, ..
        } => receiver
            .iter()
            .copied()
            .chain(std::iter::once(*value))
            .collect(),
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            parts.clone()
        }
        Node::Call {
            receiver,
            args,
            block_body,
            ..
        } => receiver
            .iter()
            .copied()
            .chain(args.iter().copied())
            .chain(block_body.iter().copied())
            .collect(),
        Node::Definition {
            singleton_operand,
            body,
            ..
        } => singleton_operand
            .iter()
            .copied()
            .chain(body.iter().copied())
            .collect(),
        Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => body.clone(),
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => std::iter::once(*predicate)
            .chain(then_body.iter().copied())
            .chain(else_body.iter().copied())
            .collect(),
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => predicate
            .iter()
            .copied()
            .chain(branches.iter().copied())
            .chain(else_body.iter().copied())
            .collect(),
        Node::When {
            conditions, body, ..
        } => conditions.iter().chain(body.iter()).copied().collect(),
        Node::Loop {
            predicate, body, ..
        } => predicate.iter().chain(body.iter()).copied().collect(),
        Node::BeginRescue { body, .. } | Node::Lambda { body, .. } => body.clone(),
        Node::Logical { left, right, .. } => vec![*left, *right],
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => elements.clone(),
        Node::Range { left, right, .. } => left.iter().chain(right.iter()).copied().collect(),
        Node::Return { values, .. } => values.clone(),
        Node::Alias {
            new_name, old_name, ..
        } => vec![*new_name, *old_name],
        _ => Vec::new(),
    }
}

#[cfg(test)]
pub(crate) fn evaluate_body_with_collector(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    body: &[NodeId],
    entry: &Scope,
    collector: &Rc<RefCell<crate::raise_sources::Collector>>,
) -> (TypeId, Scope) {
    let mut evaluator = Evaluator {
        ast,
        typer,
        interner,
        table: ScopeTable::default(),
        indexed: crate::flow_writes::collect_indexed_flow(ast),
        flow_writes: crate::flow_writes::collect_flow_writes(ast),
        callee_floors: crate::flow_writes::direct_argument_floor_writes(ast, typer.source()),
        deferred: Vec::new(),
        dead: HashSet::new(),
        declined_interiors: HashSet::new(),
        collection_declined_interiors: HashSet::new(),
        unmodeled_writes: collect_unmodeled_writes(ast),
        unmodeled_effects: HashMap::new(),
        record_scopes: true,
        loop_shadow: true,
        exception_shadow: true,
        widen_clauses: true,
        rescue_live: HashMap::new(),
        raise_frames: vec![exception_flow::RaiseFrame::Collector(Rc::clone(collector))],
        next_scope_sink: None,
        break_scope_sink: None,
        break_value_sink: None,
        iterated_depth: 0,
        unevaluated_operand: 0,
        operand_value_depth: 0,
        skip_chain_kill_for: None,
        chain_receiver_operand: None,
        in_singleton_class: false,
        store_sites: None,
        global_seeds: Vec::new(),
        class_ivar_seeds: HashMap::new(),
        active_ivar_seeds: Vec::new(),
        exited_locals: Vec::new(),
    };
    evaluator.eval_statements(body, entry)
}

#[cfg(test)]
pub(crate) fn evaluate_program_with_seed_for_tests(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    seed: Scope,
) -> Evaluation {
    let mut evaluator = Evaluator {
        ast,
        typer,
        interner,
        table: ScopeTable::default(),
        indexed: crate::flow_writes::collect_indexed_flow(ast),
        flow_writes: crate::flow_writes::collect_flow_writes(ast),
        callee_floors: crate::flow_writes::direct_argument_floor_writes(ast, typer.source()),
        deferred: Vec::new(),
        dead: HashSet::new(),
        declined_interiors: HashSet::new(),
        collection_declined_interiors: HashSet::new(),
        unmodeled_writes: collect_unmodeled_writes(ast),
        unmodeled_effects: HashMap::new(),
        record_scopes: true,
        loop_shadow: true,
        exception_shadow: true,
        widen_clauses: true,
        rescue_live: HashMap::new(),
        raise_frames: Vec::new(),
        next_scope_sink: None,
        break_scope_sink: None,
        break_value_sink: None,
        iterated_depth: 0,
        unevaluated_operand: 0,
        operand_value_depth: 0,
        skip_chain_kill_for: None,
        chain_receiver_operand: None,
        in_singleton_class: false,
        store_sites: None,
        global_seeds: Vec::new(),
        class_ivar_seeds: HashMap::new(),
        active_ivar_seeds: Vec::new(),
        exited_locals: Vec::new(),
    };
    let (ty, exit) = evaluator.evaluate(ast.root(), &seed);
    evaluator.propagate(ast.root(), &seed);
    Evaluation {
        ty,
        exit,
        table: evaluator.table,
        deferred: evaluator.deferred,
        rescue_live: evaluator.rescue_live,
        dead: evaluator.dead,
        exited_locals: evaluator.exited_locals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceIndex, lexical_scopes};
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    fn evaluate_source(src: &str) -> (Interner, LoweredAst, Evaluation) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let evaluation = evaluate_program(&ast, &typer, &mut interner);
        (interner, ast, evaluation)
    }

    fn evaluate_source_with_seed(
        src: &str,
        seed: impl FnOnce(&mut Interner) -> Scope,
    ) -> (Interner, LoweredAst, Evaluation) {
        evaluate_source_with_index_seed(src, |interner, _| seed(interner))
    }

    fn evaluate_source_with_index_seed(
        src: &str,
        seed: impl FnOnce(&mut Interner, &CoreIndex) -> Scope,
    ) -> (Interner, LoweredAst, Evaluation) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let seed = seed(&mut interner, &index);
        let mut evaluator = Evaluator {
            ast: &ast,
            typer: &typer,
            interner: &mut interner,
            table: ScopeTable::default(),
            indexed: crate::flow_writes::collect_indexed_flow(&ast),
            flow_writes: crate::flow_writes::collect_flow_writes(&ast),
            callee_floors: crate::flow_writes::direct_argument_floor_writes(&ast, typer.source()),
            deferred: Vec::new(),
            dead: HashSet::new(),
            declined_interiors: HashSet::new(),
            collection_declined_interiors: HashSet::new(),
            unmodeled_writes: collect_unmodeled_writes(&ast),
            unmodeled_effects: HashMap::new(),
            record_scopes: true,
            loop_shadow: true,
            exception_shadow: true,
            widen_clauses: true,
            rescue_live: HashMap::new(),
            raise_frames: Vec::new(),
            next_scope_sink: None,
            break_scope_sink: None,
            break_value_sink: None,
            iterated_depth: 0,
            unevaluated_operand: 0,
            operand_value_depth: 0,
            skip_chain_kill_for: None,
            chain_receiver_operand: None,
            in_singleton_class: false,
            store_sites: None,
            global_seeds: Vec::new(),
            class_ivar_seeds: HashMap::new(),
            active_ivar_seeds: Vec::new(),
            exited_locals: Vec::new(),
        };
        let (ty, exit) = evaluator.evaluate(ast.root(), &seed);
        evaluator.propagate(ast.root(), &seed);
        let Evaluator {
            table,
            deferred,
            rescue_live,
            dead,
            exited_locals,
            ..
        } = evaluator;
        (
            interner,
            ast,
            Evaluation {
                ty,
                exit,
                table,
                deferred,
                rescue_live,
                dead,
                exited_locals,
            },
        )
    }

    fn type_leaves(interner: &Interner, ty: TypeId) -> Vec<Type> {
        match interner.get(ty) {
            Type::Union(members) => members
                .iter()
                .flat_map(|&member| type_leaves(interner, member))
                .collect(),
            shaped => vec![shaped.clone()],
        }
    }

    fn has_constant_int(interner: &Interner, ty: TypeId, want: i64) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Int(got)) if *got == want))
    }

    fn has_constant_str(interner: &Interner, ty: TypeId, want: &str) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Str(got)) if got == want))
    }

    fn has_constant_sym(interner: &Interner, ty: TypeId, want: &str) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Sym(got)) if got == want))
    }

    fn has_nil(interner: &Interner, ty: TypeId) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Constant(Scalar::Nil)))
    }

    fn local_type(evaluation: &Evaluation, name: &str) -> Option<TypeId> {
        evaluation.exit.local(name)
    }

    fn has_constant_bool(interner: &Interner, ty: TypeId) -> bool {
        type_leaves(interner, ty).iter().any(|leaf| {
            matches!(leaf, Type::Constant(Scalar::Bool(_)))
        })
    }

    fn has_dynamic(interner: &Interner, ty: TypeId) -> bool {
        type_leaves(interner, ty)
            .iter()
            .any(|leaf| matches!(leaf, Type::Dynamic(_)))
    }

    fn has_nominal(interner: &Interner, ty: TypeId, want: &str, index: &CoreIndex) -> bool {
        type_leaves(interner, ty).iter().any(|leaf| {
            matches!(leaf, Type::Nominal { class, .. } if index.class_name_for_id(*class) == Some(want))
        })
    }

    #[test]
    fn while_body_first_local_is_nil_injected() {
        let (interner, _ast, evaluation) = evaluate_source(
            "while flag\n  y = 1\nend\ny\n",
        );
        let y = local_type(&evaluation, "y").expect("y bound after while");
        assert!(has_constant_int(&interner, y, 1), "y keeps the body write");
        assert!(has_nil(&interner, y), "the zero-iteration path adds nil");
    }

    #[test]
    fn while_rebind_fixpoint_widens_a_compounding_counter() {
        let (interner, _ast, evaluation) = evaluate_source(
            "d = 1\nwhile flag\n  d += 2\nend\nd\n",
        );
        let d = local_type(&evaluation, "d").expect("d bound after while");
        assert!(has_nominal(&interner, d, "Integer", &CoreIndex::new()), "counter converged at Integer");
        assert!(!has_constant_int(&interner, d, 1), "the stale first-pass pin did not survive");
        assert!(!has_dynamic(&interner, d), "bounded arithmetic must not floor to Dynamic");
    }

    #[test]
    fn while_structural_compounding_hits_the_cap() {
        let (interner, _ast, evaluation) = evaluate_source(
            "y = []\nwhile flag\n  y = [y]\nend\ny\n",
        );
        let y = local_type(&evaluation, "y").expect("y bound after while");
        assert!(has_dynamic(&interner, y), "still-moving shape floors to Dynamic[top]");
    }

    #[test]
    fn next_scope_joins_the_iteration_exit() {
        let (interner, _ast, evaluation) = evaluate_source(
            "w = 0\nwhile flag\n  if other\n    w = 1\n    next\n  end\nend\nw\n",
        );
        let w = local_type(&evaluation, "w").expect("w bound after while");
        assert!(has_constant_int(&interner, w, 0), "zero-iteration/fall-through binding remains");
        assert!(has_constant_int(&interner, w, 1), "next-path binding joins");
    }

    #[test]
    fn break_scope_joins_the_loop_continuation() {
        let (interner, _ast, evaluation) = evaluate_source(
            "flag = false\nwhile cond\n  flag = true\n  break\nend\nflag\n",
        );
        let flag = local_type(&evaluation, "flag").expect("flag bound after while");
        assert!(has_constant_bool(&interner, flag), "break-path boolean survives");
    }

    #[test]
    fn break_value_is_the_loop_value() {
        let (interner, _ast, evaluation) = evaluate_source(
            "v = while true\n  break 3\nend\nv\n",
        );
        let v = local_type(&evaluation, "v").expect("v bound");
        assert!(has_constant_int(&interner, v, 3), "break value is the loop's value");
        assert!(!has_nil(&interner, v), "an endless loop's normal nil is absent");
    }

    #[test]
    fn while_exit_applies_the_falsey_predicate_edge() {
        let (interner, _ast, evaluation) = evaluate_source(
            "x = cond ? \"s\" : nil\nwhile x.nil?\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x bound after while");
        assert!(!has_nil(&interner, x), "while exits only when x.nil? is falsey: {:?}", type_leaves(&interner, x));
        assert!(has_constant_str(&interner, x, "s"));
    }

    #[test]
    fn break_suppresses_loop_exit_narrowing() {
        let (interner, _ast, evaluation) = evaluate_source(
            "x = cond ? \"s\" : nil\nwhile x.nil?\n  break\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x bound after while");
        assert!(has_nil(&interner, x), "break means the exit edge is not a proof");
    }

    #[test]
    fn break_arms_come_from_the_converged_pass() {
        let (interner, _ast, evaluation) = evaluate_source(
            "found = nil
seen = false
while flag
  if seen
    found = :second
    break
  end
  seen = true
end
found
",
        );
        let found = local_type(&evaluation, "found").expect("found bound after while");
        assert!(has_nil(&interner, found), "the zero-iteration path remains");
        assert!(
            has_constant_sym(&interner, found, "second"),
            "the arm only the converged pass reaches joins the continuation: {:?}",
            type_leaves(&interner, found)
        );
    }

    #[test]
    fn next_path_rebinds_a_tracked_ivar() {
        let (interner, _ast, evaluation) = evaluate_source(
            r#"@w = "s"
while flag
  if other
    @w = 1
    next
  end
end
"#,
        );
        let w = evaluation.exit.ivar("@w").expect("@w bound after while");
        assert!(has_constant_str(&interner, w, "s"), "the pre-loop/fall-through arm remains");
        assert!(has_constant_int(&interner, w, 1), "the next-path ivar rebind joins");
    }

    #[test]
    fn for_index_is_element_typed_and_nil_injected() {
        let (interner, _ast, evaluation) = evaluate_source(
            "for x in [1, \"s\"]\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x bound after for");
        assert!(has_constant_int(&interner, x, 1));
        assert!(has_constant_str(&interner, x, "s"));
        assert!(has_nil(&interner, x), "zero iterations leave x unbound");
    }

    fn read_nodes(ast: &LoweredAst, name: &str) -> Vec<NodeId> {
        ast.iter()
            .filter_map(|(id, node)| match node {
                Node::LocalVariableRead { name: read, .. } if read == name => Some(id),
                _ => None,
            })
            .collect()
    }

    fn variable_read_nodes(ast: &LoweredAst, name: &str) -> Vec<NodeId> {
        ast.iter()
            .filter_map(|(id, node)| match node {
                Node::VariableRead { name: read, .. } if read == name => Some(id),
                _ => None,
            })
            .collect()
    }

    fn table_local_at_read(
        interner: &Interner,
        ast: &LoweredAst,
        evaluation: &Evaluation,
        name: &str,
        ordinal: usize,
    ) -> Option<TypeId> {
        let reads = read_nodes(ast, name);
        let read = *reads
            .get(ordinal)
            .unwrap_or_else(|| panic!("missing read #{ordinal} of {name}; ast={ast:#?}"));
        let scope = evaluation
            .table
            .get(read)
            .unwrap_or_else(|| panic!("read {read:?} of {name} is unrecorded"));
        let ty = scope.local(name);
        let _ = interner;
        ty
    }

    /// `eval_statements` + `eval_local_write`: a rebind replaces the local's
    /// binding, and the RHS of a chained write is evaluated from the entry scope.
    #[test]
    fn straight_line_writes_thread_and_rebind() {
        let (interner, _ast, evaluation) = evaluate_source("x = 1\nx = \"a\"\n");
        let x = local_type(&evaluation, "x").expect("x is bound");
        assert!(
            has_constant_str(&interner, x, "a"),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(!has_constant_int(&interner, x, 1));

        let (interner, _ast, evaluation) = evaluate_source("a = b = 1\n");
        for name in ["a", "b"] {
            let ty = local_type(&evaluation, name).expect(name);
            assert!(
                has_constant_int(&interner, ty, 1),
                "{name} -> {:?}",
                interner.get(ty)
            );
        }
    }

    /// `if_join` + `join_with_nil_injection`: a local written on only one arm
    /// of an undecided if joins as `T | nil`; writes on both arms do not inject nil.
    #[test]
    fn undecided_if_join_nil_injects_half_bound_locals() {
        let (interner, _ast, evaluation) = evaluate_source("if flag\n  y = 1\nend\ny\n");
        let y = local_type(&evaluation, "y").expect("y survives the join");
        assert!(
            has_constant_int(&interner, y, 1),
            "y -> {:?}",
            interner.get(y)
        );
        assert!(has_nil(&interner, y), "y -> {:?}", interner.get(y));

        let (interner, _ast, evaluation) =
            evaluate_source("if flag\n  x = 1\nelse\n  x = \"a\"\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x survives the join");
        assert!(has_constant_int(&interner, x, 1));
        assert!(has_constant_str(&interner, x, "a"));
        assert!(!has_nil(&interner, x), "x -> {:?}", type_leaves(&interner, x));
    }

    /// `live_branch_for_if`: `if true` elides the dead arm completely; `if false`
    /// never evaluates or records its then arm.
    #[test]
    fn decidable_if_evaluates_only_the_live_arm() {
        let (interner, _ast, evaluation) = evaluate_source("if true\n  y = 1\nend\ny\n");
        let y = local_type(&evaluation, "y").expect("y is bound");
        assert!(has_constant_int(&interner, y, 1));
        assert!(!has_nil(&interner, y), "y -> {:?}", interner.get(y));

        let (interner, ast, evaluation) = evaluate_source("if false\n  y = 1\nend\ny\n");
        assert_eq!(local_type(&evaluation, "y"), None);
        let write = ast.iter().find_map(|(id, node)| match node {
            Node::LocalVariableWrite { name, .. } if name == "y" => Some(id),
            _ => None,
        });
        if let Some(write) = write {
            assert!(
                evaluation.table.get(write).is_none(),
                "dead write unexpectedly recorded"
            );
        }
        let _ = ast;
        let _ = interner;
    }

    /// The node/statement-list halves of `branch_terminates?`: a Bot-typed
    /// else arm is dropped, so the then arm's scope survives without nil.
    #[test]
    fn terminating_else_keeps_the_then_scope() {
        let (interner, _ast, evaluation) =
            evaluate_source("if flag\n  x = 1\nelse\n  raise\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x survives");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(!has_nil(&interner, x), "x -> {:?}", type_leaves(&interner, x));
    }

    /// The operand-edge half of `eval_with_edges`: a write in the RHS of `&&`
    /// is non-nil on the operator's truthy edge but nil-injected after the join.
    #[test]
    fn and_or_right_effects_feed_the_if_edges() {
        let (interner, ast, evaluation) = evaluate_source("if flag && (n = 1)\n  n\nend\nn\n");
        let in_then = table_local_at_read(&interner, &ast, &evaluation, "n", 0).expect("n in then");
        assert!(
            has_constant_int(&interner, in_then, 1),
            "then n -> {:?}",
            interner.get(in_then)
        );
        assert!(
            !has_nil(&interner, in_then),
            "then n -> {:?}",
            interner.get(in_then)
        );

        let after = table_local_at_read(&interner, &ast, &evaluation, "n", 1).expect("n after");
        assert!(has_constant_int(&interner, after, 1));
        assert!(
            has_nil(&interner, after),
            "after n -> {:?}",
            interner.get(after)
        );
    }

    /// A provably live `&&` predicate enters the branch on the operand edge,
    /// not on the nil-injected post-operator join (`live_branch_scopes`,
    /// statement_evaluator.rb:2398).
    #[test]
    fn live_and_predicate_uses_the_operand_edge_not_the_join() {
        let (interner, ast, evaluation) = evaluate_source("if true && (n = 1)\n  n\nend\nn\n");
        let in_then = table_local_at_read(&interner, &ast, &evaluation, "n", 0).expect("n in then");
        assert!(has_constant_int(&interner, in_then, 1));
        assert!(
            !has_nil(&interner, in_then),
            "then n -> {:?}",
            interner.get(in_then)
        );
        let after = table_local_at_read(&interner, &ast, &evaluation, "n", 1).expect("n after");
        assert!(has_constant_int(&interner, after, 1));
        assert!(
            !has_nil(&interner, after),
            "after n -> {:?}",
            interner.get(after)
        );
    }

    /// `false && (y = 1)` never supplies the operator's value, but the dead
    /// RHS is still evaluated for scope and nil-injected into the join.
    #[test]
    fn dead_and_or_rhs_still_joins_scope() {
        let (interner, _ast, evaluation) = evaluate_source("false && (y = 1)\ny\n");
        let y = local_type(&evaluation, "y").expect("y is analysed in the dead RHS");
        assert!(
            has_constant_int(&interner, y, 1),
            "y -> {:?}",
            interner.get(y)
        );
        assert!(has_nil(&interner, y), "y -> {:?}", interner.get(y));
    }

    /// An `elsif` is the nested subsequent If node; its branch writes join
    /// through the same mechanics as a direct else.
    #[test]
    fn elsif_chain_joins_every_live_arm() {
        let (interner, _ast, evaluation) = evaluate_source(
            "if flag\n  x = 1\nelsif other\n  x = \"s\"\nelse\n  x = nil\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x survives the elsif chain");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(
            has_constant_str(&interner, x, "s"),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(has_nil(&interner, x), "x -> {:?}", type_leaves(&interner, x));
    }

    /// `unless` swaps the truthy/falsey arm entries but uses the same join.
    #[test]
    fn unless_nil_injects_body_only_writes() {
        let (interner, _ast, evaluation) = evaluate_source("unless flag\n  u = 1\nend\nu\n");
        let u = local_type(&evaluation, "u").expect("u survives the join");
        assert!(
            has_constant_int(&interner, u, 1),
            "u -> {:?}",
            interner.get(u)
        );
        assert!(has_nil(&interner, u), "u -> {:?}", interner.get(u));
    }

    /// `subject_when_scopes`: a write inside a code-running `when` test is
    /// visible in that clause's body. Code-free tests are not evaluated.
    #[test]
    fn case_when_tests_that_run_code_bind_before_the_body() {
        let (interner, ast, evaluation) = evaluate_source("case value\nwhen (n = 1)\n  n\nend\n");
        let in_body = table_local_at_read(&interner, &ast, &evaluation, "n", 0).expect("n in body");
        assert!(
            has_constant_int(&interner, in_body, 1),
            "body n -> {:?}",
            interner.get(in_body)
        );
    }

    /// `case`/`when` branch post-scopes join with nil injection; because all
    /// three arms here bind `x`, the only nil is the else's own `nil` value.
    #[test]
    fn case_joins_branch_post_scopes() {
        let (interner, _ast, evaluation) = evaluate_source(
            "case value\nwhen 1\n  x = \"one\"\nwhen 2\n  x = 2\nelse\n  x = nil\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x survives the case join");
        assert!(
            has_constant_str(&interner, x, "one"),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(
            has_constant_int(&interner, x, 2),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(has_nil(&interner, x), "x -> {:?}", type_leaves(&interner, x));
    }

    /// `eval_def` leaves the enclosing scope unchanged. S4 does not enter the
    /// body, but the passthrough is exact and must not set the decline bit.
    #[test]
    fn def_body_is_a_scope_barrier_but_not_a_decline() {
        let (interner, ast, evaluation) = evaluate_source("x = 1\ndef foo\n  x = 2\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x remains bound");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
        assert!(!evaluation.exit.declined(), "def passthrough declined");
        let inner_write = ast.iter().find_map(|(id, node)| match node {
            Node::LocalVariableWrite { name, .. } if name == "x" => Some(id),
            _ => None,
        });
        // The first write is the outer one. The body's write IS evaluated,
        // but under a fresh independent local scope: at its entry no outer `x`
        // is visible. Ruby def bodies do not close over locals.
        let writes: Vec<NodeId> = ast
            .iter()
            .filter_map(|(id, node)| match node {
                Node::LocalVariableWrite { name, .. } if name == "x" => Some(id),
                _ => None,
            })
            .collect();
        assert!(writes.len() >= 2, "expected inner and outer writes");
        assert!(inner_write.is_some());
        let inner_scope = evaluation
            .table
            .get(writes[1])
            .expect("the independent def body is evaluated");
        assert!(inner_scope.local("x").is_none());
    }

    /// S12: a non-escaping block writes a captured local back through
    /// BodyFixpoint. The pre-call seed stays a join constituent (0-iteration
    /// soundness), so `x` after `each` is `1 | 2`.
    #[test]
    fn non_escaping_block_writes_captured_local_back() {
        let (interner, _ast, evaluation) =
            evaluate_source("x = 1\n[1].each { x = 2 }\nx\n");
        let x = local_type(&evaluation, "x").expect("x bound after each");
        assert!(
            has_constant_int(&interner, x, 1),
            "pre-call seed remains: {:?}",
            interner.get(x)
        );
        assert!(
            has_constant_int(&interner, x, 2),
            "body write joins: {:?}",
            interner.get(x)
        );
    }

    /// S12: a block parameter shadows the outer local. The body's read of
    /// `v` is the yielded element, not the outer `1`.
    #[test]
    fn block_parameter_shadows_the_outer_local() {
        let (interner, ast, evaluation) =
            evaluate_source("v = 1\n[\"ab\"].map { |v| v }\n");
        let reads = read_nodes(&ast, "v");
        assert!(!reads.is_empty(), "expected a read of v in the block");
        let inner = evaluation
            .table
            .get(reads[0])
            .expect("block-body read is recorded")
            .local("v")
            .expect("param v is bound");
        assert!(
            !has_constant_int(&interner, inner, 1),
            "param must not read the outer 1: {:?}",
            interner.get(inner)
        );
    }

    /// S12: a body-assigned name is a capture, not a block-local. The
    /// continuation sees the write-back (`o = 5`).
    #[test]
    fn body_assigned_name_writes_the_outer_local() {
        let (interner, _ast, evaluation) =
            evaluate_source("o = 1\n[1].each { |x| o = 5 }\no\n");
        let o = local_type(&evaluation, "o").expect("o bound after each");
        assert!(
            has_constant_int(&interner, o, 5),
            "body assignment writes back: {:?}",
            interner.get(o)
        );
        assert!(
            has_constant_int(&interner, o, 1),
            "pre-call seed remains: {:?}",
            interner.get(o)
        );
    }

    /// S12 / S11a WRITE-BACK rebind: `with_mutated_local` drops indexed
    /// records on the rebound root. The evaluator applies that to an INDEX
    /// write inside a non-escaping block (`h[:a] ||= "t"`). Does not flip
    /// `INDEXED_NARROWING_SWITCH_DEFAULT`.
    #[test]
    fn block_index_write_drops_the_outer_indexed_record() {
        let mut interner = Interner::new();
        let one = interner.intern(Type::Constant(Scalar::Int(1)));
        let mut seed = Scope::new(&interner);
        seed = seed.with_local("h", interner.untyped());
        seed = seed.with_indexed_narrowing(
            ChainReceiverKind::Local,
            "h",
            &Scalar::Sym("a".into()),
            one,
        );
        seed = seed.with_mutated_local("h", interner.untyped());
        assert!(
            seed.indexed_narrowing(
                ChainReceiverKind::Local,
                "h",
                &Scalar::Sym("a".into())
            )
            .is_none(),
            "with_mutated_local must drop the record"
        );

        let (interner, _ast, evaluation) =
            evaluate_source("h = { a: 1 }\n[1].each { h[:a] ||= \"t\" }\nh\n");
        assert!(
            evaluation.exit.local("h").is_some(),
            "content write-back keeps the captured root bound"
        );
        let _ = interner;
    }

    /// Production scope readers still consume the pre-S7 loop boundary; the
    /// loop machine itself is shadow-only until S8 flips its consumers.
    #[test]
    fn production_evaluation_keeps_the_loop_machine_dark() {
        let src = "x = 1\nwhile flag\n  x = 2\nend\nx\n";
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let production = evaluate_program_without_loop_shadow(&ast, &typer, &mut interner);
        assert!(production.exit.declined());
        assert!(
            production
                .deferred
                .iter()
                .any(|step| step.kind == DeferredKind::ControlFlowEdges)
        );

        let mut shadow_interner = Interner::new();
        let shadow = evaluate_program(&ast, &typer, &mut shadow_interner);
        assert!(
            !shadow
                .deferred
                .iter()
                .any(|step| step.kind == DeferredKind::ControlFlowEdges),
            "the shadow loop arm must not fall back to the pre-S7 decline"
        );
    }

    /// ScopeIndexer-style propagation fills an unevaluated expression interior
    /// from the nearest recorded ancestor. The read inside the array literal
    /// therefore sees the straight-line binding.
    #[test]
    fn propagation_fills_expression_interior_reads() {
        let (interner, ast, evaluation) = evaluate_source("x = 1\n[x]\n");
        let read = read_nodes(&ast, "x")[0];
        let scope = evaluation
            .table
            .get(read)
            .expect("interior read propagated");
        let x = scope.local("x").expect("x visible at the read");
        assert!(
            has_constant_int(&interner, x, 1),
            "x -> {:?}",
            interner.get(x)
        );
    }

    /// Reads inside an operand see the writes that precede them in Ruby's
    /// evaluation order. This is the operand-order half of S13 the exception
    /// re-walk needs; method-body effects still decline the call's exit scope
    /// after every operand has run.
    #[test]
    fn operand_write_interiors_thread_in_order() {
        let (interner, ast, evaluation) = evaluate_source("x = 1\narr = [(x = \"s\"), x]\n");
        let read = *read_nodes(&ast, "x")
            .last()
            .expect("the second operand reads x");
        let scope = evaluation.table.get(read).expect("operand read propagated");
        assert!(!scope.declined(), "pure container operand was declined");
        let x = scope.local("x").expect("x visible at the operand read");
        assert!(
            has_constant_str(&interner, x, "s"),
            "the operand read sees the preceding write: {:?}",
            interner.get(x)
        );

        let (interner, ast, evaluation) = evaluate_source("x = 1\nfoo((x = 2), x)\n");
        let read = *read_nodes(&ast, "x")
            .last()
            .expect("the second call operand reads x");
        let scope = evaluation
            .table
            .get(read)
            .expect("call operand read propagated");
        let x = scope.local("x").expect("x visible at the call operand read");
        assert!(
            has_constant_int(&interner, x, 2),
            "the call operand read sees the preceding argument write: {:?}",
            interner.get(x)
        );
    }

    #[test]
    fn operand_values_type_the_container_from_their_entry_scopes() {
        let (interner, _ast, evaluation) = evaluate_source("x = 1\n[x, (x = 2)]\n");
        let Type::Tuple(elements) = interner.get(evaluation.ty) else {
            panic!("array expression should retain its tuple type");
        };
        assert!(has_constant_int(&interner, elements[0], 1));
        assert!(has_constant_int(&interner, elements[1], 2));
    }

    #[test]
    fn multi_write_uses_conversion_free_scalar_and_binds_ivar_targets() {
        let (interner, ast, evaluation) = evaluate_source("@a, b = 1\nb\n");
        let b_read = *read_nodes(&ast, "b").last().expect("final b read");
        let scope = evaluation.table.get(b_read).expect("final read is recorded");
        let a = scope.ivar("@a").expect("@a is bound");
        let b = scope.local("b").expect("b is bound");
        assert!(has_constant_int(&interner, a, 1));
        assert!(matches!(interner.get(b), Type::Constant(Scalar::Nil)));
    }

    #[test]
    fn multi_write_wraps_a_conversion_free_range_before_destructuring() {
        let (interner, ast, evaluation) = evaluate_source("a, z = 1..2\nz\n");
        let z_read = *read_nodes(&ast, "z").last().expect("final z read");
        let scope = evaluation.table.get(z_read).expect("z read is recorded");
        let z = scope.local("z").expect("z is bound");
        assert!(
            matches!(interner.get(z), Type::Constant(Scalar::Nil)),
            "conversion-free range tail should be nil, got {:?}",
            interner.get(z)
        );
    }

    #[test]
    fn multi_write_decomposes_a_typed_array_scope() {
        let (interner, ast, evaluation) = evaluate_source_with_index_seed(
            "xs = xs\nfirst, *middle, last = xs\nlast\n",
            |interner, index| {
                let class = index.class_id("Array").expect("core Array class");
                let string =
                    interner.intern(Type::Constant(Scalar::Str("element".to_string())));
                let array = interner.intern(Type::Nominal {
                    class,
                    args: vec![string],
                });
                Scope::new(interner).with_local("xs", array)
            },
        );
        let xs_read = *read_nodes(&ast, "xs").last().expect("xs RHS read");
        let xs_scope = evaluation.table.get(xs_read).expect("xs read is recorded");
        assert!(
            matches!(interner.get(xs_scope.local("xs").expect("xs is seeded")), Type::Nominal { .. }),
            "xs seed type was not preserved: {:?}",
            xs_scope.local("xs").map(|ty| interner.get(ty))
        );
        let last_read = *read_nodes(&ast, "last").last().expect("last local read");
        let scope = evaluation.table.get(last_read).expect("last read is recorded");
        let last = scope.local("last").expect("last slot is bound");
        assert!(
            has_constant_str(&interner, last, "element"),
            "last slot did not receive Array's element type: {:?}",
            interner.get(last)
        );
    }

    #[test]
    fn index_write_operands_bind_in_receiver_index_rhs_order() {
        let (interner, ast, evaluation) =
            evaluate_source("x = 0\nh = {}\nh[(x = 1)] ||= (x = 2)\nx\n");
        let read = *read_nodes(&ast, "x").last().expect("final x read");
        let scope = evaluation.table.get(read).expect("final read is recorded");
        let x = scope.local("x").expect("x remains bound");
        assert!(
            has_constant_int(&interner, x, 2),
            "the RHS write follows the index write: {:?}",
            interner.get(x)
        );
    }

    #[test]
    fn local_and_write_rhs_uses_the_truthy_scope() {
        let (interner, ast, evaluation) = evaluate_source_with_seed("x &&= x\n", |interner| {
            let string = interner.intern(Type::Constant(Scalar::Str("s".to_string())));
            let nil = interner.nil();
            Scope::new(interner).with_local("x", combinator_union(interner, string, nil))
        });
        let rhs_read = *read_nodes(&ast, "x").last().expect("rhs reads x");
        let scope = evaluation.table.get(rhs_read).expect("rhs scope recorded");
        let x = scope.local("x").expect("x is bound in rhs scope");
        assert!(
            has_constant_str(&interner, x, "s"),
            "&&= evaluates its RHS after narrowing the current binding: {:?}",
            interner.get(x)
        );
    }

    #[test]
    fn sigilled_or_write_rebinds_its_scope_slot() {
        let (interner, ast, evaluation) = evaluate_source("@x = nil\n@x ||= \"s\"\n@x\n");
        let read = *variable_read_nodes(&ast, "@x")
            .last()
            .expect("final ivar read");
        let scope = evaluation.table.get(read).expect("final read is recorded");
        let x = scope.ivar("@x").expect("@x remains bound");
        assert!(
            has_constant_str(&interner, x, "s"),
            "the sigilled op-write binds its result: {:?}",
            interner.get(x)
        );
    }

    /// v0.5.1 Phase 4.2 (#1521 / upstream #3957) —
    /// `StatementEvaluator#compound_result_type`: a proven Constant old value
    /// whose falsey fragment is Bot answers the narrowed current on `||=`.
    #[test]
    fn local_or_write_proven_constant_answers_old_value() {
        let (interner, _ast, evaluation) = evaluate_source("x = 1\nx ||= \"s\"\n");
        let x = local_type(&evaluation, "x").expect("x bound");
        assert!(
            matches!(interner.get(x), Type::Constant(Scalar::Int(1))),
            "proven ||= answers the old value alone: {:?}",
            interner.get(x)
        );
    }

    /// The `&&=` twin: a proven Constant old value with a Bot truthy
    /// fragment answers the falsey fragment (`nil`), not `nil | rhs`.
    #[test]
    fn local_and_write_proven_falsey_constant_answers_old_value() {
        let (interner, _ast, evaluation) = evaluate_source("x = nil\nx &&= \"s\"\n");
        let x = local_type(&evaluation, "x").expect("x bound");
        assert!(
            matches!(interner.get(x), Type::Constant(Scalar::Nil)),
            "proven &&= answers the falsey old value alone: {:?}",
            interner.get(x)
        );
    }

    /// A proven Constant old value whose falsey fragment is Bot answers the
    /// RHS alone on `&&=`.
    #[test]
    fn local_and_write_proven_truthy_constant_answers_rhs() {
        let (interner, _ast, evaluation) = evaluate_source("x = 1\nx &&= \"s\"\n");
        let x = local_type(&evaluation, "x").expect("x bound");
        assert!(
            matches!(interner.get(x), Type::Constant(Scalar::Str(s)) if s == "s"),
            "proven &&= answers the RHS alone: {:?}",
            interner.get(x)
        );
    }

    /// An optimistic old binding is not proven: the `||=` keeps the RHS in
    /// the answer (the `H[k] || k` control).
    #[test]
    fn local_or_write_optimistic_old_value_keeps_the_rhs() {
        let (interner, _ast, evaluation) =
            evaluate_source("h = { a: 1, b: 1 }\nk = gets\nx = h[k]\nx ||= \"s\"\n");
        let x = local_type(&evaluation, "x").expect("x bound");
        assert!(
            !matches!(interner.get(x), Type::Constant(Scalar::Int(1))),
            "an optimistic old value must not drop the RHS: {:?}",
            interner.get(x)
        );
    }

    /// S5's slot machinery is not limited to locals: a seeded ivar truthiness
    /// edge drops nil inside the arm and the narrowing side table is what a
    /// read in that arm sees.
    #[test]
    fn narrowing_refines_a_seeded_ivar_truthiness_edge() {
        let (interner, ast, evaluation) = evaluate_source_with_seed(
            "if @x\n  kept = @x\nend\n",
            |interner| {
                let nil = interner.nil();
                let string = interner.intern(Type::Constant(Scalar::Str("s".to_string())));
                let union = combinator_union(interner, string, nil);
                Scope::new(interner).with_ivar("@x", union)
            },
        );
        let read = *variable_read_nodes(&ast, "@x")
            .last()
            .expect("body reads @x");
        let scope = evaluation.table.get(read).expect("ivar read propagated");
        let ty = scope.ivar("@x").expect("@x visible in the truthy arm");
        assert!(
            has_constant_str(&interner, ty, "s"),
            "@x -> {:?}",
            interner.get(ty)
        );
        assert!(!has_nil(&interner, ty), "@x -> {:?}", interner.get(ty));
    }

    /// The same class-predicate edge applies to a seeded global. The initial
    /// type is dynamic, so reaching a nominal type at all is evidence that the
    /// guarded slot edge — not the legacy flat env — produced the row.
    #[test]
    fn narrowing_refines_a_seeded_global_class_edge() {
        let (interner, ast, evaluation) = evaluate_source_with_seed(
            "if $payload.is_a?(String)\n  kept = $payload\nend\n",
            |interner| {
                let dynamic = interner.untyped();
                Scope::new(interner).with_global("$payload", dynamic)
            },
        );
        let read = *variable_read_nodes(&ast, "$payload")
            .last()
            .expect("body reads $payload");
        let scope = evaluation.table.get(read).expect("global read propagated");
        let ty = scope
            .global("$payload")
            .expect("$payload visible in the positive arm");
        assert!(
            matches!(interner.get(ty), Type::Nominal { .. }),
            "$payload -> {:?}",
            interner.get(ty)
        );
    }


    #[test]
    fn rescue_joins_the_primary_and_live_arm_scopes() {
        let (interner, _ast, evaluation) = evaluate_source(
            "x = \"a\"\nbegin\n  x = \"b\"\n  raise\nrescue\n  x = \"t\"\nend\nx\n",
        );
        let x = local_type(&evaluation, "x").expect("x bound after begin");
        assert!(
            has_constant_str(&interner, x, "b"),
            "primary write joins: {:?}",
            interner.get(x)
        );
        assert!(
            has_constant_str(&interner, x, "t"),
            "rescue write joins: {:?}",
            interner.get(x)
        );
        assert!(
            !has_constant_str(&interner, x, "a"),
            "the entry was overwritten on both live paths"
        );
    }

    #[test]
    fn rescue_clause_entry_widens_a_mentioned_body_write() {
        let (interner, ast, evaluation) =
            evaluate_source("y = \"a\"\nbegin\n  y = \"b\"\n  raise\nrescue\n  y\nend\n");
        let read = *read_nodes(&ast, "y").last().expect("rescue reads y");
        let scope = evaluation.table.get(read).expect("rescue read recorded");
        let y = scope.local("y").expect("y visible in rescue");
        assert!(
            has_dynamic(&interner, y),
            "a body write the clause mentions enters as Dynamic[top]: {:?}",
            interner.get(y)
        );
    }

    #[test]
    fn rescue_clause_floors_a_body_write_and_joins_the_primary() {
        // ADR-139 R2 (upstream #3992): a name the body moves is floored in
        // the clause (and its arm), so the entry's `"a"` no longer joins.
        let (interner, _ast, evaluation) =
            evaluate_source("x = \"a\"\nbegin\n  x = \"b\"\n  raise\nrescue\n  nil\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x bound after begin");
        assert!(
            !has_constant_str(&interner, x, "a"),
            "the entry's binding is floored at the raise edge"
        );
        assert!(
            has_constant_str(&interner, x, "b"),
            "the primary path keeps the body write"
        );
        assert!(
            has_dynamic(&interner, x),
            "the floored arm joins the primary: {:?}",
            interner.get(x)
        );
    }

    #[test]
    fn rescue_reference_binds_the_exception_inside_the_clause() {
        let (interner, ast, evaluation) =
            evaluate_source("begin\n  raise\nrescue => e\n  e\nend\ne\n");
        let inside = *read_nodes(&ast, "e").first().expect("clause reads e");
        let scope = evaluation.table.get(inside).expect("clause read recorded");
        let e = scope.local("e").expect("e bound in the clause");
        assert!(
            has_nominal(&interner, e, "StandardError", &CoreIndex::new()),
            "bare rescue binds StandardError: {:?}",
            interner.get(e)
        );
        let after = local_type(&evaluation, "e").expect("e observable after begin");
        assert!(
            has_nil(&interner, after),
            "the no-raise primary path nil-injects e"
        );
        assert!(has_nominal(
            &interner,
            after,
            "StandardError",
            &CoreIndex::new()
        ));
    }

    #[test]
    fn nonlocal_rescue_reference_threads_through_an_alias() {
        let (interner, _ast, evaluation) =
            evaluate_source("begin\n  raise\nrescue => @err\n  x = @err\nend\nx\n");
        let x = local_type(&evaluation, "x").expect("x bound after begin");
        assert!(has_nominal(
            &interner,
            x,
            "StandardError",
            &CoreIndex::new()
        ));
        assert!(has_nil(&interner, x), "the primary path nil-injects x");
    }

    #[test]
    fn ensure_layers_only_its_own_writes_on_the_joined_exit() {
        let (interner, _ast, evaluation) = evaluate_source(
            "x = \"a\"\ny = nil\nbegin\n  x = \"b\"\n  raise\nrescue\n  x = \"t\"\nensure\n  y = \"n\"\nend\nx\ny\n",
        );
        let x = local_type(&evaluation, "x").expect("x bound after begin");
        assert!(has_constant_str(&interner, x, "b"));
        assert!(has_constant_str(&interner, x, "t"));
        let y = local_type(&evaluation, "y").expect("y bound after begin");
        assert!(
            has_constant_str(&interner, y, "n"),
            "ensure write survives: {:?}",
            interner.get(y)
        );
    }

    #[test]
    fn retry_widening_converges_a_compounding_counter_to_its_envelope() {
        let (interner, _ast, evaluation) = evaluate_source(
            "tries = 0\nbegin\n  tries += 1\n  raise\nrescue\n  retry\nend\ntries\n",
        );
        let tries = local_type(&evaluation, "tries").expect("tries bound after begin");
        assert!(
            has_nominal(&interner, tries, "Integer", &CoreIndex::new()),
            "retry widening reaches the Integer envelope: {:?}",
            interner.get(tries)
        );
        assert!(
            !has_constant_int(&interner, tries, 0),
            "the first-pass pin did not survive"
        );
    }

    #[test]
    fn retry_gradual_acceptance_preserves_the_literal_carrier() {
        let (interner, _ast, evaluation) = evaluate_source(
            "c = [1]\nbegin\n  d = c\n  d.nope\nrescue\n  c << 2\n  retry\nend\nc\n",
        );
        let c = local_type(&evaluation, "c").expect("c bound after begin");
        let shaped = interner.get(c).clone();
        let Type::Union(members) = shaped else {
            panic!("c keeps the literal pass as a union, not the erased envelope: {shaped:?}");
        };
        assert!(
            members
                .iter()
                .any(|&member| matches!(interner.get(member), Type::Tuple(_))),
            "Array[1 | Dynamic] accepting the retry edge must not erase the original tuple: {members:?}"
        );
    }

    #[test]
    fn retry_alias_mutation_floors_the_copied_source() {
        let (interner, _ast, evaluation) = evaluate_source(
            "c = [1]\nbegin\n  d = c\n  d.nope\nrescue\n  e = d\n  e << 2\n  retry\nend\nc\n",
        );
        let c = local_type(&evaluation, "c").expect("c bound after begin");
        assert!(
            has_nominal(&interner, c, "Array", &CoreIndex::new()),
            "the mutation through e reaches c's object: {:?}",
            interner.get(c)
        );
        assert!(
            !matches!(interner.get(c), Type::Tuple(_)),
            "the original tuple cannot survive a mutation of its copy: {:?}",
            interner.get(c)
        );
    }

    #[test]
    fn rescue_modifier_floors_the_written_name_and_joins_the_expression() {
        // ADR-139 R2 (upstream #3992): the fallback enters from the
        // expression's raise sources, so `u` reads Dynamic[top] there and
        // the entry's `"x"` no longer joins.
        let (interner, _ast, evaluation) =
            evaluate_source("u = \"x\"\nv = (u = \"s\") rescue \"f\"\nu\n");
        let u = local_type(&evaluation, "u").expect("u bound after rescue modifier");
        assert!(
            has_constant_str(&interner, u, "s"),
            "expression write survives"
        );
        assert!(
            !has_constant_str(&interner, u, "x"),
            "the fallback's entry is floored"
        );
        assert!(
            has_dynamic(&interner, u),
            "the floored fallback joins the expression: {:?}",
            interner.get(u)
        );
    }

    #[test]
    fn begin_restores_the_entry_error_info_frame() {
        let outer = Type::Constant(Scalar::Str("outer".to_string()));
        let (interner, _ast, evaluation) =
            evaluate_source_with_seed("begin\n  raise\nrescue => e\n  e\nend\n", |interner| {
                let outer = interner.intern(outer.clone());
                Scope::new(interner).with_global("$!", outer)
            });
        let restored = evaluation
            .exit
            .global("$!")
            .expect("$! is restored after the begin");
        assert_eq!(
            interner.get(restored),
            &Type::Constant(Scalar::Str("outer".to_string())),
            "the rescue frame's $! does not escape the begin"
        );
        assert_eq!(evaluation.exit.global("$@"), None);
    }

    /// S11c: a content mutator in a def body joins the stored argument onto
    /// the seed (`c = [1]; c << 2` is `Array[1 | Dynamic | Integer]`, not a
    /// bare `Array`).
    #[test]
    fn def_body_content_join_grows_the_seed() {
        let (interner, ast, evaluation) =
            evaluate_source("def m\n  c = [1]\n  c << 2\n  c.nope\nend\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "c", 1)
            .expect("c bound at the nope receiver");
        assert!(
            has_nominal(&interner, ty, "Array", &CoreIndex::new()),
            "c -> {:?}",
            interner.get(ty)
        );
        let Type::Nominal { args, .. } = interner.get(ty) else {
            panic!("expected Nominal, got {:?}", interner.get(ty));
        };
        assert!(
            !args.is_empty(),
            "bare Array, expected content args: {:?}",
            interner.get(ty)
        );
    }

    #[test]
    fn def_body_index_or_write_joins_hash_content() {
        let (interner, ast, evaluation) =
            evaluate_source("def m\n  h = {a: 1}\n  h[:a] ||= 2\n  h.nope\nend\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "h", 1)
            .expect("h bound at the nope receiver");
        let Type::Nominal { args, .. } = interner.get(ty) else {
            panic!("expected Nominal, got {:?}", interner.get(ty));
        };
        assert!(
            !args.is_empty(),
            "bare Hash, expected content args: {:?}",
            interner.get(ty)
        );
    }

    /// S11d: `a.first << 1` rebuilds `a` through the element-read path
    /// (`ElementReadWidening.widen_element_read`). The inner empty tuple
    /// becomes a content-joined Array; the outer arity survives.
    #[test]
    fn element_read_mutator_rebuilds_the_root() {
        let (interner, ast, evaluation) =
            evaluate_source("a = [[]]\na.first << 1\na.nope\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "a", 1)
            .expect("a bound at the nope receiver");
        match interner.get(ty) {
            Type::Tuple(elems) => {
                assert_eq!(elems.len(), 1, "outer arity survives: {:?}", interner.get(ty));
                assert!(
                    has_nominal(&interner, elems[0], "Array", &CoreIndex::new())
                        || matches!(interner.get(elems[0]), Type::Tuple(_)),
                    "inner element widened, got {:?}",
                    interner.get(elems[0])
                );
            }
            Type::Nominal { args, .. } if !args.is_empty() => {}
            other => panic!("expected rebuilt carrier, got {other:?}"),
        }
    }

    /// S11d / rigor-rs#993: a certainly-nil safe-nav never evaluates its
    /// arguments, so `a.first << 2` must not rebuild `a`.
    #[test]
    fn nil_safe_nav_does_not_rebuild_element_read_arg() {
        let (interner, ast, evaluation) =
            evaluate_source("a = [[1]]\nx = nil\nx&.foo(a.first << 2)\na.nope\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "a", 1)
            .expect("a bound at the nope receiver");
        let Type::Tuple(elems) = interner.get(ty) else {
            panic!("expected Tuple still, got {:?}", interner.get(ty));
        };
        assert_eq!(elems.len(), 1, "outer arity: {:?}", interner.get(ty));
        match interner.get(elems[0]) {
            Type::Tuple(inner) => {
                assert_eq!(inner.len(), 1);
                assert!(
                    has_constant_int(&interner, inner[0], 1),
                    "inner still [1], got {:?}",
                    interner.get(inner[0])
                );
            }
            other => panic!("inner should stay Tuple[1], got {other:?}"),
        }
    }

    /// S11e: a copy `g = f` shares `f`'s object, so `f << 2` floors `g`
    /// (`AliasMutationFloor.floor_after_call`). The copy must not keep
    /// `Tuple[1]`.
    #[test]
    fn alias_copy_is_floored_after_named_mutator() {
        let (interner, ast, evaluation) =
            evaluate_source("f = [1]\ng = f\nf << 2\ng.nope\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "g", 0)
            .expect("g bound at the nope receiver");
        assert!(
            !matches!(interner.get(ty), Type::Tuple(_)),
            "g should be floored off Tuple[1], got {:?}",
            interner.get(ty)
        );
        assert!(
            has_nominal(&interner, ty, "Array", &CoreIndex::new())
                || matches!(interner.get(ty), Type::Union(_)),
            "g floored to an Array carrier, got {:?}",
            interner.get(ty)
        );
    }

    /// S11e / rigor-rs#600: `f[0] << 2` mutates an element of the shared
    /// object, so the copy `g = f` is floored as PART.
    #[test]
    fn alias_copy_is_floored_after_element_read_mutator() {
        let (interner, ast, evaluation) =
            evaluate_source("f = [[1]]\ng = f\nf[0] << 2\ng.nope\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "g", 0)
            .expect("g bound at the nope receiver");
        assert!(
            !matches!(interner.get(ty), Type::Tuple(_)),
            "g should be floored off [[1]], got {:?}",
            interner.get(ty)
        );
    }

    /// S11e: a certainly-nil safe-nav never evaluates its arguments, so
    /// `f << 2` inside `x&.foo(...)` must not floor the copy `g`.
    #[test]
    fn nil_safe_nav_does_not_floor_alias_copy_in_arg() {
        let (interner, ast, evaluation) =
            evaluate_source("f = [1]\ng = f\nx = nil\nx&.foo(f << 2)\ng.nope\n");
        let ty = table_local_at_read(&interner, &ast, &evaluation, "g", 0)
            .expect("g bound at the nope receiver");
        let Type::Tuple(elems) = interner.get(ty) else {
            panic!("expected Tuple still, got {:?}", interner.get(ty));
        };
        assert_eq!(elems.len(), 1);
        assert!(
            has_constant_int(&interner, elems[0], 1),
            "g still [1], got {:?}",
            interner.get(elems[0])
        );
    }


    // --- ADR-139 E1/E2 raise sources + raise edge (raise_sources_spec) ---

    type RaiseSourceView = (Scope, Option<Rc<crate::raise_sources::RaiseView>>);

    fn raise_sources_of(src: &str) -> (Interner, Vec<RaiseSourceView>) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut interner = Interner::new();
        let body = match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => Vec::new(),
        };
        let begin = *body.last().expect("begin statement");
        let Node::BeginRescue { main_body, .. } = ast.get(begin).clone() else {
            panic!("last statement is not a begin");
        };
        let prefix = &body[..body.len() - 1];
        let seed = Scope::new(&interner);
        let dummy = Rc::new(RefCell::new(crate::raise_sources::collector(&ast, &[], &seed)));
        let entry = evaluate_body_with_collector(&ast, &typer, &mut interner, prefix, &seed, &dummy).1;
        let collector = Rc::new(RefCell::new(crate::raise_sources::collector(
            &ast,
            &main_body,
            &entry,
        )));
        let _ = evaluate_body_with_collector(
            &ast,
            &typer,
            &mut interner,
            &main_body,
            &entry,
            &collector,
        );
        let c = collector.borrow();
        let out = c
            .scopes
            .iter()
            .cloned()
            .zip(c.views.iter().cloned())
            .collect();
        (interner, out)
    }

    fn source_has_str(
        interner: &Interner,
        sources: &[(Scope, Option<Rc<crate::raise_sources::RaiseView>>)],
        name: &str,
        want: &str,
        kind: &str,
    ) -> bool {
        sources.iter().any(|(scope, _)| {
            let ty = match kind {
                "ivar" => scope.ivar(name),
                "global" => scope.global(name),
                _ => scope.local(name),
            };
            ty.is_some_and(|ty| has_constant_str(interner, ty, want))
        })
    }

    fn program_src(body: &str, prelude: &str) -> String {
        format!("{prelude}\nbegin\n{body}\nrescue ArgumentError\nend\n")
    }

    #[test]
    fn raise_sources_r1_records_operand_entry_after_earlier_operand_wrote() {
        let (interner, sources) = raise_sources_of(&program_src("work(x = \"s\", Integer(s))", "x = nil"));
        assert!(source_has_str(&interner, &sources, "x", "s", "local"));
        assert!(sources.iter().any(|(s, _)| s.local("x").is_some_and(|t| has_nil(&interner, t))));
    }

    #[test]
    fn raise_sources_r2_r3_r3b_r11_r12_record_threaded_operand_writes() {
        for body in [
            "work(x = \"s\", Integer(s), x = nil)",
            "(x = \"s\") && Integer(s) && (x = nil)",
            "x = \"s\" and Integer(s) and x = nil",
            "work(x = \"s\", s, reset(x = nil))",
            "x = work(x = \"s\")",
        ] {
            let (interner, sources) = raise_sources_of(&program_src(body, "x = nil"));
            assert!(
                source_has_str(&interner, &sources, "x", "s", "local"),
                "{body}"
            );
        }
    }

    #[test]
    fn raise_sources_r4_records_entry_and_post_scope_of_call_write() {
        let (interner, sources) = raise_sources_of("r = nil\nbegin\n  r = work(s)\nrescue\nend\n");
        assert!(sources.iter().any(|(s, _)| s.local("r").is_some_and(|t| has_nil(&interner, t))));
        assert!(sources.iter().any(|(s, _)| s.local("r").is_some_and(|t| has_dynamic(&interner, t))));
    }

    #[test]
    fn raise_sources_r5_r6_r7_r8_r9_r10_record_frame_blocks_loops_and_barriers() {
        let (interner, sources) = raise_sources_of(&program_src(
            "if c\n  x = 1\n  raise ArgumentError\nend",
            "x = nil",
        ));
        assert!(source_has_str(&interner, &sources, "x", "1", "local") || sources.iter().any(|(s, _)| s.local("x").is_some_and(|t| has_constant_int(&interner, t, 1))));

        let (interner, sources) = raise_sources_of(&program_src(
            "[1].each do\n  x = 2\n  raise ArgumentError\nend",
            "x = nil",
        ));
        assert!(sources.iter().any(|(s, view)| view
            .as_ref()
            .is_some_and(|v| !v.locals.contains("x"))
            && s.local("x").is_some_and(|t| has_constant_int(&interner, t, 2))));

        let (interner, sources) = raise_sources_of(&program_src(
            "[1].each { |x| x = 2; work }",
            "x = \"a\"",
        ));
        let rebound: Vec<_> = sources
            .iter()
            .filter(|(s, _)| !s.local("x").is_some_and(|t| has_constant_str(&interner, t, "a")))
            .collect();
        assert!(!rebound.is_empty());
        assert!(rebound.iter().all(|(_, view)| view
            .as_ref()
            .is_some_and(|v| v.locals.contains("x"))));

        for body in [
            "def inner\n  x = 2\n  work\nend\nwork",
            "f = -> { x = 2; work }\nwork",
        ] {
            let (interner, sources) = raise_sources_of(&program_src(body, "x = nil"));
            assert!(!sources.iter().any(|(s, _)| s
                .local("x")
                .is_some_and(|t| has_constant_int(&interner, t, 2))));
        }

        let (interner, sources) = raise_sources_of(&program_src(
            "while i < 3\n  i += 1\n  work\nend",
            "i = 0",
        ));
        let distinct: HashSet<TypeId> = sources
            .iter()
            .filter_map(|(s, _)| s.local("i"))
            .collect();
        assert!(distinct.len() > 2, "{distinct:?}");
        let _ = interner;

        let (interner, sources) = raise_sources_of(&program_src(
            "[1].each { @x = 2; work }",
            "@x = \"a\"",
        ));
        assert!(source_has_str(&interner, &sources, "@x", "2", "ivar")
            || sources.iter().any(|(s, _)| s.ivar("@x").is_some_and(|t| has_constant_int(&interner, t, 2))));
        let (interner, sources) = raise_sources_of(&program_src(
            "[1].each { $g = 2; work }",
            "$g = \"a\"",
        ));
        assert!(sources.iter().any(|(s, _)| s.global("$g").is_some_and(|t| has_constant_int(&interner, t, 2))));
    }

    fn probe_fact(src: &str, kind: crate::scope::ChainReceiverKind, root: &str, method: &str) -> Option<TypeId> {
        let (interner, ast, evaluation) = evaluate_source(src);
        let probe = ast
            .iter()
            .find_map(|(id, node)| match node {
                Node::LocalVariableWrite { name, .. } if name == "probe" => Some(id),
                _ => None,
            })
            .expect("probe write");
        let scope = evaluation.table.get(probe).expect("probe scope recorded");
        let ty = scope.method_chain_narrowing(kind, root, method);
        ty.filter(|&ty| !matches!(interner.get(ty), Type::Bottom))
    }

    fn local_fact(body: &str) -> Option<TypeId> {
        let src = format!(
            "def m(o, others, q)\n  return unless o.r.is_a?(String)\n  begin\n{}\n  rescue ArgumentError\n    probe = o.r\n  end\nend\n",
            body.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
        );
        probe_fact(&src, crate::scope::ChainReceiverKind::Local, "o", "r")
    }

    fn ivar_fact(body: &str) -> Option<TypeId> {
        let src = format!(
            "def m(q)\n  return unless @o.r.is_a?(String)\n  begin\n{}\n  rescue ArgumentError\n    probe = @o.r\n  end\nend\n",
            body.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
        );
        probe_fact(&src, crate::scope::ChainReceiverKind::Ivar, "@o", "r")
    }

    fn is_string_chain_fact(body: &str, ivar: bool) -> bool {
        let wrapped = if ivar {
            format!("def m(q)\n  return unless @o.r.is_a?(String)\n  begin\n{}\n  rescue ArgumentError\n    probe = @o.r\n  end\nend\n", body.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n"))
        } else {
            format!("def m(o, others, q)\n  return unless o.r.is_a?(String)\n  begin\n{}\n  rescue ArgumentError\n    probe = o.r\n  end\nend\n", body.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n"))
        };
        let (interner, ast, evaluation) = evaluate_source(&wrapped);
        let probe = ast
            .iter()
            .find_map(|(id, node)| match node {
                Node::LocalVariableWrite { name, .. } if name == "probe" => Some(id),
                _ => None,
            })
            .expect("probe write");
        let Some(scope) = evaluation.table.get(probe) else {
            return false;
        };
        let ty = if ivar {
            scope.method_chain_narrowing(crate::scope::ChainReceiverKind::Ivar, "@o", "r")
        } else {
            scope.method_chain_narrowing(crate::scope::ChainReceiverKind::Local, "o", "r")
        };
        ty.is_some_and(|t| {
            let class = CoreIndex::new().class_id("String").unwrap();
            matches!(interner.get(t), Type::Nominal { class: c, args } if *c == class && args.is_empty())
        })
    }

    #[test]
    fn raise_sources_characterisation_fp_guards() {
        assert!(is_string_chain_fact("[1].each { |i| Integer('x') }", false));
        assert!(is_string_chain_fact("q.walk { |i| Integer('x') }", false));
        assert!(is_string_chain_fact("others.each { |o| o.r = 2; Integer('x') }", false));
        assert!(is_string_chain_fact("[Box.new(1)].each { |b| b.r = 2; Integer('x') }", false));
        assert!(is_string_chain_fact("def inner(o) = o.r = 2\nInteger('x')", false));
        assert!(is_string_chain_fact("f = -> { o.r = 2 }\nInteger('x')", false));
        assert!(is_string_chain_fact("f = lambda { o.r = 2 }\nInteger('x')", false));
        assert!(is_string_chain_fact("Thread.new { o.r = 2 }\nInteger('x')", false));
        assert!(is_string_chain_fact("k = Class.new do\n  def go = @o = nil\nend\nInteger('x')", true));
        assert!(is_string_chain_fact("q.instance_eval { Integer('x') }", true));
        assert!(is_string_chain_fact("Holder.new.instance_exec { @o.r = nil; Integer('x') }", true));
        assert!(is_string_chain_fact("[1].each { |i| puts(o.r.size) }\n[1, 2].map { |i| o.r + i.to_s }", false));
        // A statement-level attribute write drops the fact.
        assert!(!is_string_chain_fact("o.r = 2\nInteger('x')", false));
        // A block that writes the chain or reassigns the root drops the fact.
        assert!(!is_string_chain_fact("[1].each { |y| o.r = nil; Integer(y) }", false));
        assert!(!is_string_chain_fact("[1].each { |y| o = q; Integer(y) }", false));
        assert!(!is_string_chain_fact("[1].each { |y| @o.r = nil; Integer(y) }", true));
        assert!(!is_string_chain_fact("[1].each { |y| @o = q; Integer(y) }", true));
    }

    #[test]
    fn raise_sources_block_body_write_drops_the_fact() {
        assert!(local_fact("[1].each do\n  o.r = 2\n  raise ArgumentError\nend").is_none());
        assert!(local_fact("[1].each { [2].each { o.r = 2; raise ArgumentError } }").is_none());
        assert!(local_fact("q.walk { o.r = 2; raise ArgumentError }").is_none());
        let src = "def m(o, n)\n  return unless o.r.is_a?(String)\n  begin\n    n += 1\n    [1].each { o.r = 2; raise ArgumentError if n < 2 }\n  rescue ArgumentError\n    probe = o.r\n    retry\n  end\nend\n";
        assert!(probe_fact(src, crate::scope::ChainReceiverKind::Local, "o", "r").is_none());
    }

    #[test]
    fn raise_sources_indexed_fact_write_gate() {
        let indexed_fact = |body: &str, ty: TypeId, interner: &mut Interner| -> Option<TypeId> {
            let src = format!("begin\n{body}\nrescue ArgumentError\n  probe = @h[:k]\nend\n");
            let ast = lower(&parse(src.as_bytes()));
            let index = CoreIndex::new();
            let source = SourceIndex::build(&ast, &index);
            let scopes = lexical_scopes(&ast);
            let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
            let base = Scope::new(interner)
                .with_ivar("@h", interner.untyped())
                .with_indexed_narrowing(crate::scope::ChainReceiverKind::Ivar, "@h", &Scalar::Sym("k".into()), ty);
            let evaluation = evaluate_program_with_seed_for_tests(&ast, &typer, interner, base);
            let probe = ast
                .iter()
                .find_map(|(id, node)| match node {
                    Node::LocalVariableWrite { name, .. } if name == "probe" => Some(id),
                    _ => None,
                })
                .unwrap();
            evaluation
                .table
                .get(probe)
                .and_then(|s| s.indexed_narrowing(crate::scope::ChainReceiverKind::Ivar, "@h", &Scalar::Sym("k".into())))
        };
        let mut t = Interner::new();
        let class = CoreIndex::new().class_id("String").unwrap();
        let string = t.intern(Type::Nominal { class, args: vec![] });
        assert!(indexed_fact("[1].each { |y| puts(@h[:k]); Integer(y) }", string, &mut t).is_some());
        assert!(indexed_fact("[1].each { |y| @h[:k] = nil; Integer(y) }", string, &mut t).is_none());
        // The truthy or-write abstention is unit-pinned in scope::tests.
        let mut t2 = Interner::new();
        let class2 = CoreIndex::new().class_id("String").unwrap();
        let string2 = t2.intern(Type::Nominal { class: class2, args: vec![] });
        let nil2 = t2.nil();
        let maybe = rigor_types::Algebra::union(&mut t2, &[string2, nil2]);
        assert!(indexed_fact("[1].each { |y| @h[:k] ||= 'v'; Integer(y) }", maybe, &mut t2).is_none());
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn raise_edge_entry_diagnostic_rows_moved_bindings_and_controls() {
        // Moved-binding spellings withheld at the clause entry.
        let moved: [(&str, &str, &[(&str, &str)]); 19] = [
            ("x = nil", "x = \"s\"", &[("x", "local")]),
            ("x = nil", "x ||= \"s\"", &[("x", "local")]),
            ("@x = nil", "@x ||= \"s\"", &[("@x", "ivar")]),
            ("@@x = nil", "@@x = \"s\"", &[("@@x", "cvar")]),
            ("@@x = nil", "@@x ||= \"s\"", &[("@@x", "cvar")]),
            ("$e2_g = nil", "$e2_g = \"s\"", &[("$e2_g", "global")]),
            ("$e2_g = nil", "$e2_g ||= \"s\"", &[("$e2_g", "global")]),
            ("@x = nil", "instance_variable_set(:@x, \"s\")", &[("@x", "ivar")]),
            ("x = nil\n@x = nil", "x, @x = \"s\", \"s\"", &[("x", "local"), ("@x", "ivar")]),
            ("x = nil", "p(x = \"s\", Integer(s), x = nil)", &[("x", "local")]),
            ("x = nil", "p(x = \"s\", Integer(s))", &[("x", "local")]),
            ("x = nil", "[1].each { x = 1; Integer(s); x = nil }", &[("x", "local")]),
            ("x = nil", "yield(x = \"s\", Integer(s))", &[("x", "local")]),
            ("x = nil", "begin; x = \"s\"; Integer(s); ensure; x = nil; end", &[("x", "local")]),
            ("x = nil", "o.a += (x = \"s\"; Integer(s)); x = nil", &[("x", "local")]),
            ("x = nil", "o.a ||= (x = \"s\"; Integer(s)); x = nil", &[("x", "local")]),
            ("x = nil", "o.a &&= (x = \"s\"; Integer(s)); x = nil", &[("x", "local")]),
            ("x = nil", "case 1; in Integer if (x = \"s\"; Integer(s)); 1; end; x = nil", &[("x", "local")]),
            ("", "x = 1", &[("x", "local")]),
        ];
        for (init, write, reads) in moved {
            let read_expr = if reads.len() == 1 {
                reads[0].0.to_string()
            } else {
                format!("[{}, {}]", reads[0].0, reads[1].0)
            };
            let src = format!(
                "class Subject\n  def m(s, o, h)\n    {init}\n    begin\n      {write}\n      Integer(s)\n    rescue ArgumentError\n      Rigor.dump_type({read_expr})\n    end\n  end\nend\n"
            );
            let (interner, ast, evaluation) = evaluate_source(&src);
            for (name, kind) in reads {
                let read = ast
                    .iter()
                    .filter_map(|(id, node)| match (node, *kind) {
                        (Node::LocalVariableRead { name: n, .. }, "local") if n == name => Some(id),
                        (Node::VariableRead { name: n, .. }, _) if n == name => Some(id),
                        _ => None,
                    })
                    .last()
                    .unwrap_or_else(|| panic!("clause reads {name}: {write}"));
                let scope = evaluation.table.get(read).expect("clause read recorded");
                let ty = match *kind {
                    "ivar" => scope.ivar(name),
                    "cvar" => scope.cvar(name),
                    "global" => scope.global(name),
                    _ => scope.local(name),
                };
                assert!(
                    ty.is_none_or(|ty| has_dynamic(&interner, ty)),
                    "moved binding `{write}` ({name}) not withheld: {:?}",
                    ty.map(|ty| interner.get(ty))
                );
            }
        }
        // Kept controls.
        let (interner, _ast, evaluation) = evaluate_source(
            "x = \"k\"\nbegin\n  y = 1\nrescue ArgumentError\n  x\nend\n",
        );
        let read = _ast.iter().find_map(|(id, node)| match node {
            Node::LocalVariableRead { name, .. } if name == "x" => Some(id),
            _ => None,
        }).unwrap();
        let scope = evaluation.table.get(read).unwrap();
        assert!(has_constant_str(&interner, scope.local("x").unwrap(), "k"));

        // A block's own local of the name is still floored by the pin-safety
        // ClauseWidening floor: the pin's syntactic write census counts the
        // shadowed block-local write and widens the outer name.
        let (interner, ast, evaluation) = evaluate_source(
            "x = nil\nbegin\n  [1].each { |x| x = 2 }\nrescue ArgumentError\n  x\nend\n",
        );
        let read = ast.iter().filter_map(|(id, node)| match node {
            Node::LocalVariableRead { name, .. } if name == "x" => Some(id),
            _ => None,
        }).last().unwrap();
        let scope = evaluation.table.get(read).unwrap();
        assert!(has_dynamic(&interner, scope.local("x").unwrap()));
    }

    #[test]
    fn raise_edge_entry_moved_binding_withheld_and_unchanged_kept() {
        // The check-path entry floors a moved local, while an untouched one
        // keeps its type (both the clause and the fallback).
        let (interner, ast, evaluation) = evaluate_source(
            "x = nil\nbegin\n  x = \"s\"\n  Integer(s)\nrescue ArgumentError\n  p(x)\nend\n",
        );
        let read = ast.iter().filter_map(|(id, node)| match node {
            Node::LocalVariableRead { name, .. } if name == "x" => Some(id),
            _ => None,
        }).last().unwrap();
        let scope = evaluation.table.get(read).unwrap();
        assert!(has_dynamic(&interner, scope.local("x").unwrap()));


    }

    #[test]
    fn raise_edge_identity_probes_at_the_raise_edge() {
        // I-1: a same-value rewrite floors (always-stamp), silent like the pin.
        for src in [
            "x = 1\nbegin\n  x = 1\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n",
            "x = nil\nbegin\n  x = nil\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n",
            "x = c ? 1 : nil\nbegin\n  return unless x\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n",
        ] {
            let (interner, ast, evaluation) = evaluate_source(src);
            let read = ast.iter().filter_map(|(id, node)| match node {
                Node::LocalVariableRead { name, .. } if name == "x" => Some(id),
                _ => None,
            }).last().unwrap();
            let scope = evaluation.table.get(read).unwrap();
            assert!(has_dynamic(&interner, scope.local("x").unwrap()), "{src}");
        }
        // I-4: an unmoved binding survives.
        let (interner, ast, evaluation) =
            evaluate_source("x = 1\nbegin\n  Integer(\"x\")\nrescue ArgumentError\n  x.upcase\nend\n");
        let read = ast.iter().filter_map(|(id, node)| match node {
            Node::LocalVariableRead { name, .. } if name == "x" => Some(id),
            _ => None,
        }).last().unwrap();
        let scope = evaluation.table.get(read).unwrap();
        assert!(has_constant_int(&interner, scope.local("x").unwrap(), 1));
    }

    fn call_scope<'a>(ast: &LoweredAst, evaluation: &'a Evaluation, method: &str) -> &'a Scope {
        let id = ast
            .iter()
            .find_map(|(id, node)| match node {
                Node::Call { method: m, .. } if m == method => Some(id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no call to {method}"));
        evaluation.table.get(id).expect("call scope recorded")
    }

    #[test]
    fn post_condition_loop_exit_is_widened_on_an_unknown_guard() {
        let (interner, _ast, evaluation) = evaluate_source(
            "h = Array.new\nbegin\n  h.frob_m1\nend while h.is_a?(UnknownZzzClass)\nh\n",
        );
        let h = local_type(&evaluation, "h").expect("h bound");
        assert!(
            has_dynamic(&interner, h),
            "the first-pass join widens the post-condition body and its exit (fixture 120:103/105 retraction)"
        );
    }

    #[test]
    fn endless_loop_exit_narrows_to_the_break_arms() {
        for src in [
            "x = nil\nwhile true\n  x = \"s\"\n  break\nend\nx\n",
            "x = nil\nuntil false\n  x = \"s\"\n  break\nend\nx\n",
            "x = nil\nwhile readline\n  x = \"s\"\n  break\nend\nx\n",
        ] {
            let (interner, _ast, evaluation) = evaluate_source(src);
            let x = local_type(&evaluation, "x").expect("x bound");
            assert!(has_constant_str(&interner, x, "s"), "{src}");
            assert!(
                !has_nil(&interner, x),
                "an endless loop leaves only its break arms, not the pre-loop nil: {src}"
            );
        }
    }

    #[test]
    fn begin_end_while_top_level_first_pass_joins_pre_loop_with_continue_edge() {
        let (interner, ast, evaluation) = evaluate_source(
            "x = 1\nbegin\n  x.succ\n  x = nil\nend while x.nil?\n",
        );
        let body_scope = call_scope(&ast, &evaluation, "succ");
        let body_x = body_scope.local("x").expect("x bound in the first pass");
        assert!(has_constant_int(&interner, body_x, 1), "pre-loop value joins");
        assert!(has_nil(&interner, body_x), "the continue edge contributes nil");

        let (interner, ast, evaluation) = evaluate_source(
            "x = 1\nbegin\n  x.upcase\n  x = \"s\"\nend while x.nil?\n",
        );
        let body_scope = call_scope(&ast, &evaluation, "upcase");
        let body_x = body_scope.local("x").expect("x bound in the first pass");
        assert!(
            has_constant_int(&interner, body_x, 1),
            "the first pass reads the pre-loop value: {:?}",
            type_leaves(&interner, body_x)
        );
    }

    #[test]
    fn begin_end_while_method_body_first_pass_reads_the_joined_entry() {
        let (interner, ast, evaluation) = evaluate_source(
            "def h\n  x = 1\n  begin\n    x.succ\n    x = nil\n  end while x.nil?\nend\n",
        );
        let body_scope = call_scope(&ast, &evaluation, "succ");
        let body_x = body_scope.local("x").expect("x bound in the method loop body");
        assert!(has_constant_int(&interner, body_x, 1));
        assert!(has_nil(&interner, body_x));

        let (interner, ast, evaluation) = evaluate_source(
            "def k(line)\n  begin\n    key = $1\n    key.upcase\n  end until line !~ /(a)/\nend\n",
        );
        let body_scope = call_scope(&ast, &evaluation, "upcase");
        let key = body_scope.local("key").expect("key bound in the method loop body");
        assert!(
            has_dynamic(&interner, key),
            "$1 stays Dynamic in the port, so the method-body k row remains a coverage gap: {:?}",
            type_leaves(&interner, key)
        );
    }

    #[test]
    fn kernel_loop_body_pass_joins_captured_writes_but_continuation_stays_floored() {
        let (interner, ast, evaluation) =
            evaluate_source("x = 1\nloop do\n  x.upcase\n  x = \"s\"\nend\nx\n");
        let body_scope = call_scope(&ast, &evaluation, "upcase");
        let body_x = body_scope.local("x").expect("x bound in loop body");
        assert!(has_constant_int(&interner, body_x, 1));
        assert!(has_constant_str(&interner, body_x, "s"));
        let x = local_type(&evaluation, "x").expect("x bound after loop");
        assert!(has_dynamic(&interner, x), "the continuation keeps the unknown-block floor");
    }

    #[test]
    fn kernel_loop_project_def_keeps_the_one_pass_reading() {
        let (interner, ast, evaluation) = evaluate_source(
            "def loop = yield\ndef f\n  x = 1\n  loop do\n    x.upcase\n    x = 2\n  end\nend\n",
        );
        let body_scope = call_scope(&ast, &evaluation, "upcase");
        let body_x = body_scope.local("x").expect("x bound in loop body");
        assert!(has_constant_int(&interner, body_x, 1));
        assert!(!has_constant_int(&interner, body_x, 2), "a project `loop` is not Kernel#loop");
    }

    #[test]
    fn block_cvar_writeback_joins_the_continuation() {
        let (interner, _ast, evaluation) = evaluate_source(
            "@@s = \"a\"\n[1].each { @@s = 1 }\n@@s\n",
        );
        let s = evaluation.exit.cvar("@@s").expect("@@s bound");
        assert!(has_constant_str(&interner, s, "a"));
        assert!(has_constant_int(&interner, s, 1));
        // Globals stay `non_locals`-only: a block global write is not written
        // back at the pin.
        let (interner, _ast, evaluation) =
            evaluate_source("$g = 0\n[1].each { $g = \"s\" }\n$g\n");
        let g = evaluation.exit.global("$g").expect("$g bound");
        assert!(has_constant_int(&interner, g, 0));
    }

    #[test]
    fn multi_assign_binds_cvar_and_global_unsoftened() {
        let (interner, _ast, evaluation) =
            evaluate_source("@@c1, @@c2 = (c ? [1, 2] : nil)\n@@c2\n");
        let c2 = evaluation.exit.cvar("@@c2").expect("@@c2 bound");
        assert!(has_nil(&interner, c2), "a cvar target carries no optimistic softening");
        let (interner, _ast, evaluation) =
            evaluate_source("$g = nil\n$g, @@c = \"1\", 1\n$g\n");
        let g = evaluation.exit.global("$g").expect("$g bound");
        assert!(has_constant_str(&interner, g, "1"));
        let c = evaluation.exit.cvar("@@c").expect("@@c bound");
        assert!(has_constant_int(&interner, c, 1));
    }

}
