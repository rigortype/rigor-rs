//! Top-level flow evaluation: the straight-line env builders
//! ([`Typer::build_toplevel_env`], [`Typer::build_toplevel_check_env`]) and
//! the branch-joined local-constant propagation behind
//! [`Typer::always_truthy_snapshots`] (ADR-0022), which
//! `flow.always-truthy-condition` reads.

use std::borrow::Cow;
use std::rc::Rc;
use std::collections::{HashMap, HashSet};

use rigor_parse::{ElementReadStep, LoweredAst, Node, NodeId, StatementsKind};
use rigor_parse::object_effects_tables::PURE_SELF_RETURNERS;
use rigor_types::{Interner, Scalar, ShapeKey, Type, TypeId};

use crate::{
    closure_mutations, collect_flow_writes, indexed_flow_writes, join_flow_envs,
    qualify_self, toplevel_argument_floor, toplevel_mutations, toplevel_rebinds,
    widen_clause_entry, widen_flow_writes,
    DefKind, TypeEnv, Typer,
};
use crate::dead::DeadOp;
use crate::flow_writes::{
    collect_indexed_flow, drop_indexed_narrowings, drop_indexed_narrowings_for,
    indexed_narrowing_key, owns_deferred_body,
    is_content_mutator, is_shape_mutator, literal_send_target, node_child_ids, IndexedFlow, HASH_LOOKUP_MUTATORS,
    MUTATOR_METHODS, STRING_MUTATORS, writes_within,
};

/// The collection interface a receiver-call chain in a `for` collection
/// still proves. `Enumerator` is a value already behind an enumerator
/// interface (including `Enumerator::Lazy`), whose no-block `each` returns
/// `self`; `Other` is a core enumerable whose element the shape/type layer
/// proved. `ForChain::shape_backed` records whether an Array/Hash bottom is
/// a shape carrier rather than a nominal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForChainKind {
    Array,
    Hash,
    Enumerator,
    Other,
}

/// The iteration element a collection expression carries, plus the element
/// after a `-> self` call projects the collection through
/// `SelfSubstitute.deep_widen`. The two differ for a Hash: its type arguments
/// widen independently (`Hash[:k, 1]` iterates `[Symbol, Integer]` after a
/// self return), while one Enumerator type argument widens as a whole
/// (`Enumerator[[:k, 1]]` iterates `Array[Symbol | Integer]`).
#[derive(Clone, Copy)]
struct ForChain {
    elem: TypeId,
    self_elem: TypeId,
    kind: ForChainKind,
    /// A Hash receiver's key/value type arguments, before they collapse
    /// into the `[k, v]` pair `elem` — `each_key` / `each_value` project
    /// one side. `None` for arrays, enumerators and non-Hash enumerables.
    hash_args: Option<(TypeId, TypeId)>,
    /// Whether the bottom expression is a Tuple/HashShape carrier. Only
    /// those carriers take ShapeDispatch's shape-preserving pure
    /// self-returners; a nominal `-> self` deep-widens its type arguments.
    shape_backed: bool,
    /// Whether a nil-only block-level `break` can still make this chain's
    /// value nil. `each`/`lazy` drop that member because nil lacks the
    /// method; Object's self-returners (`dup`/`freeze`/`clone`/`itself`)
    /// preserve it. A chain reaching the `for` collection with this set
    /// has no precise element.
    maybe_nil: bool,
}

/// Whether Ruby can build a Range from two static endpoint values. Integer
/// and Float compare across the numeric tower; String compares with String.
/// A NaN endpoint makes `<=>` nil, and mixed numerics/strings raise the
/// `ArgumentError` that keeps `type_of_range` from pinning a Constant range.
fn static_range_compatible(left: &Scalar, right: &Scalar) -> bool {
    let numeric = |s: &Scalar| matches!(s, Scalar::Int(_) | Scalar::BigInt(_) | Scalar::Float(_));
    if matches!(left, Scalar::Float(f) if f.is_nan())
        || matches!(right, Scalar::Float(f) if f.is_nan())
    {
        return false;
    }
    (numeric(left) && numeric(right))
        || (left.string_bytes().is_some() && right.string_bytes().is_some())
}

/// Pin-safety floor for a rescue clause's `TypeEnv` (`ClauseWidening.widen`):
/// floor every entry-bound local/ivar the protected body writes that the
/// clause mentions, plus every repeated write, including writes inside
/// shadowed blocks, dead branches and stored blocks (which the flat replay's
/// span-keyed `rebinds` table filters out).
fn pin_floor_clause_env(
    ast: &LoweredAst,
    main_body: &[NodeId],
    clause_body: &[NodeId],
    env: &mut TypeEnv,
    interner: &mut Interner,
) {
    let writes = crate::exception_flow::clause_writes(ast, main_body);
    if writes.is_empty() {
        return;
    }
    let names = crate::exception_flow::widened_clause_names(ast, &writes, clause_body);
    let untyped = interner.untyped();
    for name in names {
        if let Some(current) = env.get_mut(name.as_str()) {
            if *current != untyped {
                *current = untyped;
            }
        }
    }
}

/// The syntactic write/mention census `ClauseWidening` walks
/// (`clause_widening.rb`): every local/ivar write under the statements,
/// nested blocks included and nested `def`/`class`/`module` scopes excluded.
/// The census is the UNION of two walks, each covering the other's blind
/// spot:
///
/// * the STRUCTURAL walk below — a heredoc interpolation's bytes can sit
///   after the enclosing `end` while its write still belongs to the
///   construct (`rigor-rs#965`; rigor-rs#1017's regression row), which a
///   span-keyed table misses;
/// * the SPAN-KEYED `DefLocalMarks` tables — the structural walk's child
///   links do not descend a `Range` bound, so a write or read inside
///   `(x = foo)..2` / `p(x..5)` is invisible to it while the byte-keyed
///   marks see every lowered node (`rigor-rs#965` review).
///
/// Write counts merge by MAX per name — the same write counted by both
/// walks must not count twice — and mentions union. The second returned
/// set is the mention census — reads plus writes, since a write mentions
/// its target upstream.
fn clause_write_census(
    ast: &LoweredAst,
    marks: &crate::def_local_marks::DefLocalMarks,
    stmts: &[NodeId],
) -> (HashMap<String, usize>, HashSet<String>) {
    fn walk(
        ast: &LoweredAst,
        id: NodeId,
        writes: &mut HashMap<String, usize>,
        mentions: &mut HashSet<String>,
    ) {
        let node = ast.get(id);
        if matches!(node, Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }) {
            return;
        }
        let mut mark_write = |name: &str| {
            *writes.entry(name.to_string()).or_insert(0) += 1;
            mentions.insert(name.to_string());
        };
        match node {
            Node::LocalVariableRead { name, .. } => {
                mentions.insert(name.clone());
            }
            Node::VariableRead { name, .. } if crate::def_local_marks::is_ivar(name) => {
                mentions.insert(name.clone());
            }
            Node::LocalVariableWrite { name, .. }
            | Node::LocalVariableOpWrite { name, .. }
            | Node::InstanceVariableWrite { name, .. } => mark_write(name),
            Node::MultiWrite { targets, .. } => {
                for (name, _) in targets.bound_names() {
                    mark_write(&name);
                }
            }
            Node::UnmodeledWrite { names, ivar_write, .. } => {
                for name in names {
                    mark_write(name);
                }
                if let Some(w) = ivar_write {
                    mark_write(&w.name);
                }
            }
            Node::Loop { index, .. } => {
                for (name, _) in index {
                    mark_write(name);
                }
            }
            Node::BeginRescue { clauses, .. } => {
                for clause in clauses {
                    if let Some(name) = &clause.bound_name {
                        mark_write(name);
                    }
                }
            }
            _ => {}
        }
        let mut children = Vec::new();
        node_child_ids(node, &mut children);
        for child in children {
            walk(ast, child, writes, mentions);
        }
    }

    let mut writes = HashMap::new();
    let mut mentions = HashSet::new();
    for &s in stmts {
        walk(ast, s, &mut writes, &mut mentions);
    }
    // The span-keyed half: positions the structural child links cannot
    // reach (a `Range` bound's write or read). Max-merge the write counts
    // — never sum the same write twice — and union the mentions.
    if let Some(span) = crate::def_local_marks::body_span(ast, stmts) {
        let mut span_counts: HashMap<&str, usize> = HashMap::new();
        for (_, name) in marks.write_positions_outside(span, &[], None) {
            *span_counts.entry(name).or_insert(0) += 1;
        }
        for (name, n) in span_counts {
            let e = writes.entry(name.to_string()).or_insert(0);
            *e = (*e).max(n);
            mentions.insert(name.to_string());
        }
        for name in marks.reads_within(span) {
            mentions.insert(name.to_string());
        }
        for name in marks.changed_within(span) {
            mentions.insert(name);
        }
    }
    (writes, mentions)
}

/// A slot mutation's literal key as the one element-read step it is
/// (`ElementReadWidening.index_step`): an Integer a position, a Symbol or
/// String a key, anything else (never recorded by `stable_index_key`
/// today) `:all`.
fn key_step(key: &ShapeKey) -> ElementReadStep {
    match key {
        ShapeKey::Int(i) => ElementReadStep::Index(Some(*i)),
        // A Bignum is an Integer position in the reference's `index_step`,
        // which names no `HashShape` key and no in-range `Tuple` position.
        ShapeKey::BigInt(_) => ElementReadStep::Index(None),
        ShapeKey::Sym(s) => ElementReadStep::Sym(s.clone()),
        ShapeKey::Str(s) => ElementReadStep::Str(s.clone()),
        ShapeKey::BrokenStr(b) => ElementReadStep::BrokenStr(b.clone()),
        _ => ElementReadStep::All,
    }
}

/// Whether `ty` is a root `ElementReadWidening.widen_through_path` can
/// rebuild — a `Tuple` or `HashShape`, or a union with one such member.
/// Any other root declines at the first step.
fn literal_shape_root(interner: &Interner, ty: TypeId) -> bool {
    match interner.get(ty) {
        Type::Tuple(_) | Type::HashShape(_, _) => true,
        Type::Union(members) => members
            .iter()
            .any(|&m| matches!(interner.get(m), Type::Tuple(_) | Type::HashShape(_, _))),
        _ => false,
    }
}

/// The error-info frame a literal block enters with
/// (`FreshFrameBlocks.entry` / `.closure_entry`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorInfoClosureEntry {
    /// Reads the writing frame's `$!`/`$@` — an ordinary yielding block.
    Same,
    /// Has no enclosing exception — a lambda/stored closure or an
    /// execution-context root block.
    Fresh,
    /// Reads whatever its eventual caller sees — a `define_method` body.
    Dynamic,
}

/// What a `while`/`until` loop's tracked locals converge to —
/// [`Typer::loop_continuation`]'s answer, applied by the caller over its
/// post-join / post-widen env.
enum LoopContinuation {
    /// The bounded replay's per-name bindings (rigor-rs#638): insert each.
    Fixpoint(HashMap<String, TypeId>),
    /// The rigor-rs#435 structural verdict — suspects floor to
    /// `Dynamic[top]`, every other tracked name sheds `Constant -> Nominal`
    /// — applied via [`Typer::apply_loop_cap_widen`].
    Structural(Vec<String>, std::collections::HashSet<String>),
}

impl<'i> Typer<'i> {
    /// Walk the top-level statement sequence in source order, binding each
    /// `LocalVariableWrite`'s name to the type of its value expression, and
    /// return the resulting [`TypeEnv`].
    ///
    /// This is the minimal flow needed so a later `s.lenght` can see `s :
    /// Constant["Hello"]`. Nested scopes / reassignment narrowing are out of
    /// scope for the tracer bullet.
    // TODO(spec): real flow-sensitive scoping + narrowing across branches (ADR-0022).
    pub fn build_toplevel_env(&self, ast: &LoweredAst, interner: &mut Interner) -> TypeEnv {
        let mut env = TypeEnv::new();
        let body = match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => return env,
        };
        for stmt in body {
            // A program body may wrap statements directly or via a Statements node.
            self.bind_statement(ast, stmt, &mut env, interner);
        }
        env
    }

    /// A def-local env for `sig-gen` return typing (rigor-rs#546): the
    /// straight-line binder replayed over `stmts` on top of `env` — the
    /// method-body analogue of [`Self::build_toplevel_env`], so
    /// `def z; a = 1; a; end` reads `a : Constant[1]`.
    pub fn bind_statements_into(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        stmts: &[NodeId],
        interner: &mut Interner,
    ) -> TypeEnv {
        let mut env = env.clone();
        let mut returns = Vec::new();
        self.replay_statements(ast, &mut env, stmts, interner, &mut returns);
        env
    }

    /// [`bind_statements_into`] plus the type of every `return`'s value at
    /// ITS position in the replay — `(value node, type)` pairs keyed by node
    /// id, so `a = :initial; if c; return a; end; a = 100; a` reads
    /// `(100 | :initial)` not the final-env `100` (rigor-rs#546 review).
    /// Returns under `def` / block bodies are never reached by the replay, so
    /// every recorded return is a real return-site of the body.
    pub fn bind_statements_into_with_returns(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        stmts: &[NodeId],
        interner: &mut Interner,
    ) -> (TypeEnv, Vec<(NodeId, TypeId)>) {
        let mut env = env.clone();
        let mut returns = Vec::new();
        self.replay_statements(ast, &mut env, stmts, interner, &mut returns);
        (env, returns)
    }

    /// A method body for return typing: the env the LAST statement runs in
    /// (the replay of every statement before it — the tail's own writes and
    /// decisions must not already be applied when its value is typed) plus the
    /// type of every `return`'s value at its position, tail construct
    /// included (rigor-rs#546 review 3).
    pub fn bind_body_for_tail(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        stmts: &[NodeId],
        interner: &mut Interner,
    ) -> (TypeEnv, Vec<(NodeId, TypeId)>) {
        let mut env = env.clone();
        let mut returns = Vec::new();
        let split = stmts.len().saturating_sub(1);
        self.replay_statements(ast, &mut env, &stmts[..split], interner, &mut returns);
        let before_tail = env.clone();
        self.replay_statements(ast, &mut env, &stmts[split..], interner, &mut returns);
        (before_tail, returns)
    }

    /// The straight-line statement replay behind [`bind_statements_into`]:
    /// `bind_statement` per statement, plus shallow branch JOINS for the
    /// conditional bodies sig-gen return typing reads (`if c; a = 1; end; a`
    /// → `(1 | nil)`, `while c; a = "s"; end` after `a = 1` → `("s" | 1)`).
    /// An arm's binding joins with the name's ENTRY type — `nil` when the
    /// name was unbound at entry, since the arm may not run.
    ///
    /// Everything the replay does not model DECLINES: a local the reference
    /// would re-type there is bound to `untyped`, so a later read is
    /// `Dynamic` — a coverage loss against the reference's flow env, never a
    /// wrong type. The declines (rigor-rs#546 reviews):
    ///
    /// - a statement holding a DECISION (an `if` / `case` / loop predicate,
    ///   `&&` / `||` left, `&.` receiver) that reads a typed local: the
    ///   reference narrows and constant-folds on it ([`Self::replay_opaque`]);
    /// - a local written at a position the replay does not walk — a
    ///   predicate, an argument, an interpolation, a pattern, an `else`
    ///   clause, a `for` index, a `rescue => e` ([`Self::widen_shell`]);
    /// - a named-capture `=~` (unknown bound names);
    /// - a construct arm that may leave the join (`return`, `raise`, a
    ///   possibly-`bot` helper call) — the names it writes
    ///   ([`Self::arm_suspect`]); a loop with `break` / `next` / `redo`;
    ///   `begin` with `else` or `retry`; `case`/`in`;
    /// - a rescue clause / ensure body reads the names the protected body
    ///   writes as `untyped` (the reference's #1837 rule).
    ///
    /// The one thing it deliberately does not do is treat the tail after a
    /// mid-sequence `return` / `raise` / jump as unknowable: the reference's
    /// `eval_statements` keeps threading the scope through every statement,
    /// dead tail included. There is no intra-sequence exit predicate to port
    /// here; writes before AND after the exit bind in exactly the order they
    /// appear, and sig-gen reads them.
    fn replay_statements(
        &self,
        ast: &LoweredAst,
        env: &mut TypeEnv,
        stmts: &[NodeId],
        interner: &mut Interner,
        returns: &mut Vec<(NodeId, TypeId)>,
    ) {
        for &stmt in stmts.iter() {
            let marks = self.def_local_marks(ast);
            let span = ast.get(stmt).span();
            let guards = self.typed_decision_reads(&marks, env, span, interner);
            let wild = marks.wild_within(span);
            // An unseen call / write in the statement may rewrite an instance
            // variable before a later part of it reads it (`while foo; return
            // @n; end`): the statement runs against declined ivars.
            if marks.ivar_reset_within(span) {
                Self::widen_ivars(env, interner);
            }
            // Capture the pre-loop env: `replay_one` + `apply_def_local_marks`
            // join/widen the body's writes, and the ADR-56 continuation must
            // overlay the *entry* seed afterwards (rigor-rs#638).
            // [`Self::loop_continuation`] picks the verdict — the bounded
            // replay when it is value-exact, the structural criterion
            // otherwise (and always under `def_scope`, where sig-gen's
            // def-local replay keeps the pre-#638 shape).
            let loop_entry = match ast.get(stmt) {
                Node::Loop { predicate, body, kind, .. } => {
                    Some((*predicate, body.clone(), *kind, env.clone()))
                }
                _ => None,
            };
            // A `loop_continuation` pass must model `if` decisions itself:
            // `replay_opaque` widens every typed decision subject and every
            // written name to `Dynamic`, which the exactness gate then reads
            // as an untrusted verdict (rigor-rs#437). `replay_one`'s `if`
            // arm already joins undecided arms and — under `loop_pass` —
            // takes a decided Constant predicate's live arm only. A write
            // whose value IS an `if` (`s = (if d then 2 else w = "x"; 3
            // end)`) is replayed the same way — `type_of` elides a decided
            // `if`'s dead arm and `widen_shell` drops the dead arm's stale
            // writes. Other decision shapes (`x = t && v`, `x = t&.m`, a
            // `case` value) stay opaque — `type_of`'s narrowing for them
            // was never in the fixpoint's trust base — and ivar or
            // class/global decisions stay opaque regardless.
            let modelled = self.loop_pass.get()
                && (matches!(ast.get(stmt), Node::If { .. })
                    || match ast.get(stmt) {
                        Node::LocalVariableWrite { value, .. }
                        | Node::LocalVariableOpWrite { value, .. }
                        | Node::MultiWrite { value, .. } => {
                            matches!(ast.get(*value), Node::If { .. })
                        }
                        _ => false,
                    })
                && !marks.decision_reset_within(span)
                && marks
                    .decision_cg_reads_within(span, self.def_scope.get())
                    .is_empty();
            let last_line_sequenced = Self::last_line_sequenced(ast.get(stmt));
            if !last_line_sequenced {
                self.forget_last_line_reader(ast, stmt, env, interner);
            }
            if (guards.is_empty() || modelled) && !wild {
                self.replay_one(ast, &marks, env, stmt, interner, returns);
            } else {
                self.replay_opaque(ast, &marks, env, stmt, &guards, wild, interner, returns);
            }
            // A mutation or closure write inside the statement leaves the
            // literal carrier a binding holds stale (`r = []; r << 1`,
            // `s = "a"; items.each { |i| s << i }`): the reference widens it,
            // the replay declines it (`def_local_marks`).
            self.apply_def_local_marks(ast, env, span, interner);
            if let Some((predicate, body, kind, entry)) = loop_entry {
                use crate::def_local_marks::ExitKind as K;
                let jumps =
                    marks.has_exit_within(span, &[K::Break, K::Next, K::Redo, K::Retry]);
                let once = matches!(
                    kind,
                    rigor_parse::LoopKind::While { begin_modifier: true }
                        | rigor_parse::LoopKind::Until { begin_modifier: true }
                );
                if !(jumps || once || matches!(kind, rigor_parse::LoopKind::For)) {
                    match self.loop_continuation(ast, &entry, predicate, kind, &body, interner)
                    {
                        Some(LoopContinuation::Fixpoint(bindings)) => {
                            for (n, ty) in bindings {
                                env.insert(Rc::from(n.as_str()), ty);
                            }
                        }
                        Some(LoopContinuation::Structural(tracked, suspect)) => {
                            self.apply_loop_cap_widen(env, &tracked, &suspect, interner);
                        }
                        None => {}
                    }
                }
            }
            if last_line_sequenced {
                self.forget_last_line_reader(ast, stmt, env, interner);
            }
        }
    }

    /// A statement the replay cannot model — a decision on a typed local, or
    /// an unknown-name binding. It is replayed on a CLONE with the decision's
    /// locals widened (so a `return` inside records its in-position type),
    /// then every local it writes — and the decision's locals — are declined
    /// in the real env.
    #[allow(clippy::too_many_arguments)]
    fn replay_opaque(
        &self,
        ast: &LoweredAst,
        marks: &crate::def_local_marks::DefLocalMarks,
        env: &mut TypeEnv,
        stmt: NodeId,
        guards: &[String],
        wild: bool,
        interner: &mut Interner,
        returns: &mut Vec<(NodeId, TypeId)>,
    ) {
        let span = ast.get(stmt).span();
        let before = returns.len();
        let mut clone = env.clone();
        if wild {
            Self::widen_all(&mut clone, interner);
        } else {
            Self::widen_names(&mut clone, guards, interner);
        }
        self.replay_one(ast, marks, &mut clone, stmt, interner, returns);
        // A `return` whose value holds the decision itself read it typed.
        let untyped = interner.untyped();
        for (value, ty) in returns[before..].iter_mut() {
            let vs = ast.get(*value).span();
            if wild || marks.wild_within(vs) || marks.reads_any_within_decisions(vs, guards) {
                *ty = untyped;
            }
        }
        if wild {
            Self::widen_all(env, interner);
        }
        Self::widen_names(env, guards, interner);
        Self::widen_names(env, &marks.written_within(span), interner);
    }

    /// One statement of the replay (see [`Self::replay_statements`]).
    fn replay_one(
        &self,
        ast: &LoweredAst,
        marks: &crate::def_local_marks::DefLocalMarks,
        env: &mut TypeEnv,
        stmt: NodeId,
        interner: &mut Interner,
        returns: &mut Vec<(NodeId, TypeId)>,
    ) {
        // `return e` mid-body: its value types at the position it runs,
        // not against the body's final env.
        if let Node::Return { values, .. } = ast.get(stmt) {
            if let [v] = values.as_slice() {
                let ty = self.type_of(ast, *v, env, interner);
                returns.push((*v, ty));
            }
        }
        let span = ast.get(stmt).span();
        // A write at a position this replay does not walk is stale.
        self.widen_shell(ast, marks, env, stmt, interner);
        match ast.get(stmt) {
            Node::If { predicate, then_body, else_body, is_unless, .. } => {
                // A literal-only predicate is constant-folded by the
                // reference: the dead arm never runs. A decided one replays
                // the live arm; an undecided one (`if true && false`) is not
                // modelled and declines.
                let pred_ty = self.type_of(ast, *predicate, env, interner);
                let folded = self.predicate_polarity(interner, pred_ty);
                let literal = crate::def_local_marks::literal_like(ast, *predicate);
                if literal && folded.is_none() {
                    self.replay_discard(ast, env, &[then_body, else_body], interner, returns);
                    Self::widen_names(env, &marks.written_within(span), interner);
                } else if literal
                    || (self.loop_pass.get()
                        && folded.is_some()
                        && matches!(interner.get(pred_ty), Type::Constant(_)))
                {
                    // Under `loop_pass` a decided non-literal predicate
                    // takes only its live arm too — the reference's per-pass
                    // `live_branch_for_if` kills the dead edge, so a write
                    // there (`if d … else t = nil end` on a pinned `d`)
                    // never reaches the pass env (rigor-rs#437). The elide
                    // is restricted to value-pinned (`Constant`) predicates:
                    // a `Nominal`/`Tuple` answer could be an optimistic
                    // carrier the reference declines to elide (its
                    // `OptimisticOrigin` channel has no port yet), where
                    // skipping the arm sheds a pin the reference keeps.
                    let (live, dead) =
                        if folded == Some(!*is_unless) { (then_body, else_body) } else { (else_body, then_body) };
                    if crate::def_local_marks::body_span(ast, dead)
                        .is_some_and(|sp| marks.has_exit_within(sp, &[crate::def_local_marks::ExitKind::Return]))
                    {
                        // A `return` in the dead arm: whether the reference
                        // still collects its value is not modelled.
                        self.replay_discard(ast, env, &[then_body, else_body], interner, returns);
                        Self::widen_names(env, &marks.written_within(span), interner);
                    } else {
                        self.replay_statements(ast, env, live, interner, returns);
                    }
                } else {
                    // An empty `else` IS an arm that leaves every name at its
                    // entry binding — `if c; a = 1; end` joins `a` with `nil`.
                    // The predicate also narrows its subject locals per
                    // edge, and the join keeps the narrowed arm types
                    // (`if h.empty?; end; h.frob` — `h` is `Dynamic` after,
                    // not `Array`, rigor-rs#451): a decided predicate —
                    // `[1].empty?` — is the reference's folded `if`, which
                    // narrows nothing, so its arm keeps the pin (`h.frob`
                    // fires `for [1]`).
                    let binds: [Vec<(String, TypeId)>; 2] = if folded.is_some() {
                        [Vec::new(), Vec::new()]
                    } else {
                        [
                            self.predicate_edge_binds(ast, *predicate, env, !*is_unless, interner),
                            self.predicate_edge_binds(ast, *predicate, env, *is_unless, interner),
                        ]
                    };
                    self.join_arm_writes_bound(
                        ast,
                        env,
                        &[(then_body, &[]), (else_body, &[])],
                        &binds,
                        interner,
                        returns,
                    );
                }
            }
            Node::Logical { left, right, .. } => {
                // `eval_and_or` (`statement_evaluator.rb:4386`): the LEFT
                // operand always runs, so its writes bind unconditionally
                // in the continuation (`left_scope`). The RIGHT operand's
                // scope joins nil-injected regardless of the left's
                // polarity — even a Constant left that kills the right's
                // VALUE keeps its writes (`nil && (a = 2)` reads
                // `a : 2 | nil`; a folded-dead arm's write joins too) —
                // and a right that never completes (`branch_terminates?`)
                // drops its scope entirely. The literal-left fold the old
                // arm declined was value-only; the scope treatment is
                // uniform, so one arm serves both shapes.
                self.replay_one(ast, marks, env, *left, interner, returns);
                if !self.stmt_never_completes(ast, *right) {
                    self.join_arm_writes(
                        ast,
                        env,
                        &[(std::slice::from_ref(right), &[]), (&[], &[])],
                        interner,
                        returns,
                    );
                }
            }
            // A write whose VALUE is a Logical: the operands run before
            // the write lands, so their writes bind first — the left's
            // unconditionally, the right's nil-injected (the same
            // `eval_and_or` scope treatment as the statement arm above) —
            // then the write itself binds the folded value.
            // `x = (v = 1) || 2` reads `v : 1`, `x = 1 || (v = 2)` reads
            // `v : 2 | nil`.
            Node::LocalVariableWrite { value, .. }
                if matches!(ast.get(*value), Node::Logical { .. }) =>
            {
                let (left, right) = match ast.get(*value) {
                    Node::Logical { left, right, .. } => (*left, *right),
                    _ => unreachable!(),
                };
                self.replay_one(ast, marks, env, left, interner, returns);
                if !self.stmt_never_completes(ast, right) {
                    self.join_arm_writes(
                        ast,
                        env,
                        &[(std::slice::from_ref(&right), &[]), (&[], &[])],
                        interner,
                        returns,
                    );
                }
                self.bind_statement(ast, stmt, env, interner);
            }
            // `begin`+`rescue`: the protected body and each clause are
            // alternative paths — `begin; a = 1; rescue; a = 2; end; a`
            // joins `(1 | 2)`, and a name only the protected body binds
            // widens to `nil`. A clause enters from ANY point of the body, so
            // it reads the names the body writes as `untyped`; so does the
            // `ensure`, which also runs on every path.
            Node::BeginRescue { main_body, body, clauses, ensure_body, has_else, .. } => {
                let retry = marks.has_exit_within(span, &[crate::def_local_marks::ExitKind::Retry]);
                if *has_else || retry {
                    // `else` replaces the body's value / `retry` re-enters it:
                    // not modelled — decline everything the begin writes.
                    let error_info = Self::error_info(env);
                    let forgotten = if clauses.is_empty() {
                        Vec::new()
                    } else {
                        self.rescue_entry_forgets(ast, stmt, env, interner)
                    };
                    let writes_last_line = env.contains_key("$_") && clauses.iter().any(|c| c.sets_last_line);
                    if forgotten.is_empty() && !writes_last_line {
                        let mut arms: Vec<&[NodeId]> = vec![body];
                        arms.extend(clauses.iter().map(|c| c.body.as_slice()));
                        self.replay_discard(ast, env, &arms, interner, returns);
                    } else {
                        // The flat body already contains the rescue statements.
                        // Don't collect a second copy of their returns under
                        // the stale entry in the discard-only path.
                        let mut primary = env.clone();
                        self.replay_statements(ast, &mut primary, main_body, interner, returns);
                        let mut header_entry = env.clone();
                        if forgotten.iter().any(|name| name == "$_") {
                            header_entry.insert(Rc::from("$_"), interner.untyped());
                        }
                        let mut tail = main_body.len();
                        for clause in clauses {
                            self.replay_discard(ast, &header_entry, &[&clause.exceptions], interner, returns);
                            let mut clause_entry = env.clone();
                            Self::widen_names(&mut clause_entry, &forgotten, interner);
                            Self::decline_rescue_last_line(clause, &mut clause_entry, interner);
                            for (name, ty) in self.error_info_entry_binds(ast, clause, interner) {
                                clause_entry.insert(Rc::from(name.as_str()), ty);
                            }
                            self.replay_statements(ast, &mut clause_entry, &clause.body, interner, returns);
                            tail += clause.exceptions.len() + clause.body.len();
                        }
                        self.replay_statements(ast, &mut primary, &body[tail..], interner, returns);
                    }
                    Self::widen_names(env, &marks.written_within(span), interner);
                    Self::restore_error_info(env, error_info);
                } else if clauses.is_empty() {
                    if ensure_body.is_empty() {
                        self.replay_statements(ast, env, body, interner, returns);
                    } else {
                        self.replay_statements(ast, env, main_body, interner, returns);
                        Self::widen_names(env, &marks.changed_within(span), interner);
                        self.replay_statements(ast, env, ensure_body, interner, returns);
                    }
                } else {
                    // ADR-139 R2 (upstream #3992) — the plain recording
                    // (`at_raise_edge_facts`): a clause keeps the entry's
                    // bindings (only the raise-entry forgets apply), the
                    // check path's floored entry is served by the evaluator's
                    // Scope splice.
                    let stale = self.rescue_entry_forgets(ast, stmt, env, interner);
                    let error_info = Self::error_info(env);
                    let mut arms: Vec<(&[NodeId], &[String])> = vec![(main_body.as_slice(), &[])];
                    arms.extend(clauses.iter().map(|c| (c.body.as_slice(), stale.as_slice())));
                    // `rescue [T, …] => e` binds `e` inside its clause only
                    // (rigor-rs#548); past the construct `e` joins with the
                    // entry's decline and stays `untyped`.
                    let mut binds: Vec<Vec<(String, TypeId)>> = vec![Vec::new()];
                    binds.extend(clauses.iter().map(|c| {
                        let mut binds = self.rescue_binding(ast, c, interner);
                        binds.extend(self.error_info_entry_binds(ast, c, interner));
                        if c.sets_last_line && env.contains_key("$_") {
                            binds.push(("$_".to_owned(), interner.untyped()));
                        }
                        binds
                    }));
                    self.join_arm_writes_bound(ast, env, &arms, &binds, interner, returns);
                    if !ensure_body.is_empty() {
                        Self::widen_names(env, &marks.changed_within(span), interner);
                        self.replay_statements(ast, env, ensure_body, interner, returns);
                    }
                    Self::restore_error_info(env, error_info);
                }
            }
            Node::Case { branches, else_body, .. } => {
                // Each `When` node's body is one arm; a missing `else`
                // reads as a no-op arm via `entry` inside the join.
                // `case`/`in` raises on no match and joins only the actual
                // arms — not modelled: decline what it writes.
                if branches.iter().all(|&b| matches!(ast.get(b), Node::When { .. })) {
                    let mut arms: Vec<(&[NodeId], &[String])> = branches
                        .iter()
                        .map(|&b| match ast.get(b) {
                            Node::When { body, .. } => (body.as_slice(), &[][..]),
                            _ => (&[][..], &[][..]),
                        })
                        .collect();
                    arms.push((else_body.as_slice(), &[]));
                    self.join_arm_writes(ast, env, &arms, interner, returns);
                } else {
                    let mut arms: Vec<&[NodeId]> = branches
                        .iter()
                        .map(|&b| match ast.get(b) {
                            Node::When { body, .. } => body.as_slice(),
                            Node::BeginRescue { body, .. } => body.get(1..).unwrap_or(&[]),
                            _ => &[][..],
                        })
                        .collect();
                    arms.push(else_body.as_slice());
                    self.replay_discard(ast, env, &arms, interner, returns);
                    Self::widen_names(env, &marks.written_within(span), interner);
                }
            }
            Node::Loop { body, kind, .. } => {
                use crate::def_local_marks::ExitKind as K;
                let (body, kind) = (body.clone(), *kind);
                let before = returns.len();
                let changed = marks.changed_within(span);
                // A `begin … end while` body runs at least once; `for` types
                // as its collection; `break` / `next` / `redo` leave the loop
                // from the middle of the body — none is modelled.
                let jumps = marks.has_exit_within(span, &[K::Break, K::Next, K::Redo, K::Retry]);
                let once = matches!(
                    kind,
                    rigor_parse::LoopKind::While { begin_modifier: true }
                        | rigor_parse::LoopKind::Until { begin_modifier: true }
                );
                if jumps || once || matches!(kind, rigor_parse::LoopKind::For) {
                    self.replay_discard(ast, env, &[&body], interner, returns);
                    Self::widen_names(env, &marks.written_within(span), interner);
                } else {
                    // The body runs zero or more times: the empty arm below
                    // is the zero-iteration path (entry env). A name the loop
                    // both reads and writes is carried round to the next
                    // iteration (`a = [a]`): the body must not read the entry
                    // binding of it.
                    let written = marks.written_within(span);
                    let carried: Vec<String> = marks
                        .reads_within(span)
                        .into_iter()
                        .filter(|r| written.iter().any(|w| w == r))
                        .map(str::to_string)
                        .collect();
                    // ADR-56 slice B: the single-pass join (nil-injection +
                    // carried names). The bounded rebind fixpoint overlays
                    // the continuation after `apply_def_local_marks` in
                    // [`Self::replay_statements`] so a loop-body rebind does
                    // not wipe the converged pins (rigor-rs#638).
                    self.join_arm_writes(ast, env, &[(&body, &carried), (&[], &[])], interner, returns);
                }
                // A `return` recorded inside the body typed its value at
                // its source position, but the loop carries later writes
                // (and mutations) of the names it reads round to the next
                // iteration (`while c; return a if x; a = "s"; end`).
                if !changed.is_empty() {
                    let untyped = interner.untyped();
                    for (value, ty) in returns[before..].iter_mut() {
                        if marks.reads_any_within(ast.get(*value).span(), &changed) {
                            *ty = untyped;
                        }
                    }
                }
            }
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                self.replay_statements(ast, env, body, interner, returns);
            }
            // A carrier with no sequence order (`rescue` modifier,
            // `super(…)`, `yield(…)`, `defined?`, `BEGIN` / `END`): its
            // writes were declined by `widen_shell`; nothing binds.
            Node::Statements { .. } => {}
            // `@x = v` / `$g = v` / `@@c = v` bind the sigilled name
            // through `bind_statement`'s shared arm — `def m; @i = 1;
            // @i; end` reads `1` (rigor-rs#548), and a gvar/cvar write
            // binds the same way (rigor-rs#891).
            // `a op= v` rebinds `a` to the fold of its entry binding and `v`:
            // `a = 1; a += 2` ⇒ `3`, `a = nil; a ||= 5` ⇒ `5`. Anything the
            // fold cannot decide exactly (an unbound / `untyped` entry, a
            // non-constant operand, a fold the port lacks) declines the local
            // to `untyped`. Inside a loop / block body the entry binding is
            // already `untyped` when the name is read-and-written there
            // (`Self::replay_one`'s `Loop` and block arms carry it round).
            Node::LocalVariableOpWrite { name, value, op, .. } => {
                if ast.in_blocked_carrier(ast.get(stmt).span()) || ast.closure_bound_names(stmt).contains(name) {
                    return;
                }
                let (name, value, op) = (name.clone(), *value, op.clone());
                let v_ty = self.type_of(ast, value, env, interner);
                let new_ty = match env.get(name.as_str()).copied() {
                    Some(entry) => self.op_write_result(ast, stmt, entry, &op, value, v_ty, env, interner),
                    None => interner.untyped(),
                };
                drop_indexed_narrowings(env, &name);
                env.insert(Rc::from(name.as_str()), new_ty);
            }
            Node::Call { block_body, block_params, block_locals, block_span, .. } if !block_body.is_empty() => {
                // A block may run and rebind a captured local — its
                // writes are not modelled (block params are unbindable
                // here), so every name the block could rebind widens to
                // `untyped`. Without this `a = :s; loop do; a = 1; break;
                // end; a` kept `:s` (review).
                self.bind_statement(ast, stmt, env, interner);
                let mut block_env = env.clone();
                // A block parameter / block-local SHADOWS the outer local of
                // the same name: the body reads the argument, not the binding
                // (`i = 1; c.each { |i| return i }` returns the argument).
                let shadowed: Vec<String> = block_params
                    .iter()
                    .map(|(n, _)| n.clone())
                    .chain(block_locals.iter().cloned())
                    .collect();
                Self::widen_names(&mut block_env, &shadowed, interner);
                // A block runs zero or more times: a name it both reads and
                // writes (`s += 1`, `a = [a]`) is carried round to the next
                // run, so the body must not read the entry binding of it.
                let bspan = block_span.unwrap_or(span);
                let written = marks.written_within(bspan);
                let carried: Vec<String> = marks
                    .reads_within(bspan)
                    .into_iter()
                    .filter(|r| written.iter().any(|w| w == r))
                    .map(str::to_string)
                    .collect();
                Self::widen_names(&mut block_env, &carried, interner);
                self.replay_statements(ast, &mut block_env, block_body, interner, returns);
                let untyped = interner.untyped();
                for (name, ty) in block_env.iter() {
                    if shadowed.iter().any(|b| b.as_str() == &**name) {
                        continue;
                    }
                    if env.get(name) != Some(ty) {
                        env.insert(name.clone(), untyped);
                    }
                }
            }
            _ => self.bind_statement(ast, stmt, env, interner),
        }
    }

    /// The binding a `rescue` clause gives its `=> e` reference, as
    /// `(name, type)` pairs (empty when the clause binds nothing or the type
    /// is not known exactly): a bare clause binds `StandardError`, a listed
    /// one the union of the listed classes.
    fn rescue_binding(
        &self,
        ast: &LoweredAst,
        clause: &rigor_parse::RescueClause,
        interner: &mut Interner,
    ) -> Vec<(String, TypeId)> {
        let Some(name) = &clause.bound_name else { return Vec::new() };
        let ty = if clause.exceptions.is_empty() {
            self.nominal_or_untyped("StandardError", interner)
        } else {
            self.exception_union(ast, &clause.exceptions, interner)
        };
        if matches!(interner.get(ty), Type::Dynamic(_)) {
            return Vec::new();
        }
        vec![(name.clone(), ty)]
    }

    /// The union of the (non-generic) core exception classes a `rescue T1,
    /// T2` list names. A name the core index does not register, a project
    /// definition that may shadow it, a path (`Errno::ENOENT`), a splat or
    /// any other expression declines the WHOLE binding to `untyped`.
    fn exception_union(
        &self,
        ast: &LoweredAst,
        exceptions: &[NodeId],
        interner: &mut Interner,
    ) -> TypeId {
        let mut members: Vec<TypeId> = Vec::new();
        for &ex in exceptions {
            // A `dynamic_base` path (`k::ArgumentError`) is opaque: the
            // reference types the node through the expression typer
            // (`ErrorInfo.rescue_exception_type`), which answers a
            // non-Singleton for it, so the member is `Dynamic[top]` — the
            // lenient trailing name must NOT bind here (rigor-rs#673).
            let Node::ConstantRead {
                name,
                span,
                dynamic_base: false,
                ..
            } = ast.get(ex)
            else {
                return interner.untyped();
            };
            let Some(class) = self.index.class_id(name) else { return interner.untyped() };
            let prefix = self.enclosing_prefix(*span);
            // rigor-rs#817: an ancestor's `Base::Error` preempts the
            // top-level `Error` as well.
            if self.source.knows_class(name)
                || self.source.constant_shadowed(name, prefix)
                || self.toplevel_answer_preempted(name, prefix, &self.enclosing_ns_boundaries(*span))
            {
                return interner.untyped();
            }
            let n = interner.intern(Type::Nominal { class, args: Vec::new() });
            if !members.contains(&n) {
                members.push(n);
            }
        }
        match members.len() {
            0 => interner.untyped(),
            1 => members[0],
            _ => members
                .iter()
                .skip(1)
                .fold(members[0], |acc, &m| rigor_types::Algebra::join(interner, acc, m)),
        }
    }

    /// The new binding of `a` after `a <op>= v`, from `a`'s entry binding and
    /// `v`'s type (`untyped` declines). `site` is the op-write node and
    /// `value` its operand: an operator write the constant fold cannot
    /// answer dispatches `a.<op>(v)` the way the reference's
    /// `dispatch_operator` does (rigor-rs#944).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn op_write_result(
        &self,
        ast: &LoweredAst,
        site: NodeId,
        entry: TypeId,
        op: &rigor_parse::OpWriteKind,
        value: NodeId,
        v_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        use rigor_parse::OpWriteKind;
        let untyped = interner.untyped();
        if matches!(interner.get(entry), Type::Dynamic(_)) {
            return untyped;
        }
        if matches!(interner.get(v_ty), Type::Dynamic(_)) && !matches!(op, OpWriteKind::Operator(_)) {
            return untyped;
        }
        match op {
            // `a ||= v` ⇒ `a = a || v`: the truthy part of the entry plus
            // `v` — `a = nil; a ||= 5` ⇒ `5`, `a = 1; a ||= "x"` ⇒
            // `("x" | 1)`.
            OpWriteKind::Or => match self.split_truthiness(entry, interner) {
                Some((Some(truthy), _)) => rigor_types::Algebra::join(interner, truthy, v_ty),
                Some((None, _)) => v_ty,
                None => untyped,
            },
            // `a &&= v` ⇒ `a = a && v`: the falsy part of the entry plus `v`.
            OpWriteKind::And => match self.split_truthiness(entry, interner) {
                Some((_, Some(falsy))) => rigor_types::Algebra::join(interner, falsy, v_ty),
                Some((_, None)) => v_ty,
                None => untyped,
            },
            // `a <binop>= v` ⇒ `a = a.<binop>(v)` (`compound_result_type` →
            // `dispatch_operator`): the literal-by-literal fold first, then
            // the plain-call dispatch on the entry type.
            OpWriteKind::Operator(opname) => {
                // `local_variable_operator_write` expands to the entry's own
                // binary call, which the reference dispatches through the
                // String projections a plain `s + "e"` takes
                // (`dispatch_string_binary_from_arg` /
                // `empty_string_binary`, rigor-rs#774): a mutated `s <<
                // "d"` leaves `s` a `String`, and `s += "e"` then answers
                // `non-empty-string`.
                if opname == "+" {
                    if let Some(ty) = self.string_op_write_projection(entry, v_ty, interner) {
                        return ty;
                    }
                }
                if let Some(ty) = self.op_write_constant_fold(entry, opname, v_ty, interner) {
                    return ty;
                }
                self.op_write_dispatch(ast, site, entry, opname, value, v_ty, env, interner)
            }
        }
    }

    /// The constant half of an operator write: `a`'s entry (a `Constant` or a
    /// union of them) folded against a `Constant` operand. `None` when the
    /// fold cannot answer — the caller then dispatches.
    fn op_write_constant_fold(
        &self,
        entry: TypeId,
        opname: &str,
        v_ty: TypeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // Memberwise over a union of constants so a loop fixpoint can
        // see `x |= 1` stabilize at `0 | 1` instead of declining the
        // second pass to `Dynamic` (rigor-rs#638) — the port's
        // answer to the reference's `ConstantFolding
        // .try_fold_binary_set`, including its caps
        // (`UNION_FOLD_INPUT_LIMIT` = 32 input members × arg sets,
        // `UNION_FOLD_OUTPUT_LIMIT` = 8 deduped results): past them
        // the reference widens or declines, and so does this. A
        // non-constant member declines the whole write.
        const UNION_FOLD_INPUT_LIMIT: usize = 32;
        const UNION_FOLD_OUTPUT_LIMIT: usize = 8;
        let v_scalars: Vec<Scalar> = match interner.get(v_ty) {
            Type::Constant(a) => vec![a.clone()],
            Type::Union(ms) => {
                let mut scalars = Vec::with_capacity(ms.len());
                for &member in ms {
                    match interner.get(member) {
                        Type::Constant(a) => scalars.push(a.clone()),
                        _ => return None,
                    }
                }
                scalars
            }
            _ => return None,
        };
        let members: Vec<TypeId> = match interner.get(entry) {
            Type::Union(ms) => ms.clone(),
            _ => vec![entry],
        };
        if members.len() > UNION_FOLD_INPUT_LIMIT
            || members.len().saturating_mul(v_scalars.len()) > UNION_FOLD_INPUT_LIMIT
        {
            return None;
        }
        let mut folded: Vec<Scalar> = Vec::new();
        let mut acc: Option<TypeId> = None;
        for m in members {
            let r = match interner.get(m) {
                Type::Constant(r) => r.clone(),
                _ => return None,
            };
            for v_scalar in &v_scalars {
                match crate::folding::fold_outcome(&r, opname, std::slice::from_ref(v_scalar)) {
                    crate::folding::FoldOutcome::Value(sc) => {
                        if !folded.contains(&sc) {
                            if folded.len() >= UNION_FOLD_OUTPUT_LIMIT {
                                return None;
                            }
                            folded.push(sc.clone());
                        }
                        let f = interner.intern(Type::Constant(sc));
                        acc = Some(match acc {
                            None => f,
                            Some(a) => rigor_types::Algebra::join(interner, a, f),
                        });
                    }
                    // `build_constant_type`'s `WidenedResult` partition:
                    // a member fold past `INTEGER_FOLD_BIT_LIMIT` joins
                    // its `Nominal[cls]` into the union, it does not
                    // count toward the output cap and it does not
                    // decline the whole write (rigor-rs#694) —
                    // `x = c ? 1 : 2; x <<= 13605` answers
                    // `<literal> | Integer` on the oracle.
                    crate::folding::FoldOutcome::Widened(class) => {
                        let n = self.nominal_or_untyped(class, interner);
                        acc = Some(match acc {
                            None => n,
                            Some(a) => rigor_types::Algebra::join(interner, a, n),
                        });
                    }
                    // An op-write (`x /= y`) never asks for a Tuple
                    // or an unrepresentable carrier — treat either as
                    // a decline, same as `invoke`'s nil.
                    crate::folding::FoldOutcome::Tuple(_)
                    | crate::folding::FoldOutcome::Unrepresentable
                    | crate::folding::FoldOutcome::Declined => return None,
                }
            }
        }
        acc
    }

    /// `dispatch_operator` (`statement_evaluator.rb`): an operator write the
    /// constant fold cannot answer types as the call `entry.<op>(value)` —
    /// `MethodDispatcher.dispatch` on the entry type, the dispatch a plain
    /// `s + v` reaches (`s = "abc"; s += nil` is `String`, `a = [1]; a +=
    /// [2]` the concatenated `[1, 2]`, rigor-rs#944). The port answers it
    /// through the plain-call cascade with the entry as the receiver
    /// override, but only on the rows [`Self::op_write_dispatch_admits`]
    /// lists — where the reference cannot fold whatever the operands'
    /// precision, so the RBS answer the cascade gives is the reference's
    /// too. Beyond them:
    ///
    /// - a `Union` entry declines: the port's union dispatch is the
    ///   ExpressionTyper's `try_non_nil_receiver_retry`, which the
    ///   statement evaluator's direct dispatch never runs (`x = nil; x = 1
    ///   if c; x += 1` stays silent on the oracle where `(x + 1)` answers
    ///   `2`);
    /// - a bare `Array`/`Hash`/`Set`/`Range` answer declines: the reference
    ///   carries the RBS type arguments the port's erased nominal drops
    ///   (`a += unresolved` is `Array[1 | Dynamic[top]]`), so a witness on it
    ///   would drift its message;
    /// - sig-gen's def-local replay (`def_scope`) keeps the old decline: its
    ///   byte-identity bar needs the reference's fold tables, which the
    ///   plain-call `decline_fold_gap` guard only approximates.
    #[allow(clippy::too_many_arguments)]
    fn op_write_dispatch(
        &self,
        ast: &LoweredAst,
        site: NodeId,
        entry: TypeId,
        opname: &str,
        value: NodeId,
        v_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let untyped = interner.untyped();
        if self.def_scope.get().is_some() || !self.op_write_dispatch_admits(entry, opname, v_ty, interner) {
            return untyped;
        }
        let ty = self.type_call_declines(
            ast,
            site,
            opname,
            std::slice::from_ref(&value),
            true,
            false,
            false,
            false,
            &[],
            env,
            interner,
            true,
            Some(entry),
        );
        match interner.get(ty) {
            // The `Tuple` rows answer only through the shape folds.
            _ if matches!(interner.get(entry), Type::Tuple(_)) && !matches!(interner.get(ty), Type::Tuple(_)) => {
                untyped
            }
            Type::Nominal { class, args }
                if args.is_empty()
                    && matches!(
                        self.index.class_name_for_id(*class),
                        Some("Array" | "Hash" | "Set" | "Range")
                    ) =>
            {
                untyped
            }
            _ => ty,
        }
    }

    /// The operator-write rows [`Self::op_write_dispatch`] answers. The
    /// hazard is precision: a port carrier is often coarser than the
    /// reference's (`1.5.to_s` is the port's `non-empty-string` but the
    /// oracle's `"1.5"`; `1r` is the port's `Dynamic`), and where the
    /// reference can still FOLD the call the RBS answer drifts its message
    /// (`1 <<= 2.0` is `4`, `"abc" %= [2]` is `"abc"`) or fires where the
    /// literal-string tier is silent (`"abc" <<= 1.5.to_s`). So the rows are
    /// the ones the reference cannot fold whatever the operands' precision:
    ///
    /// - a `TypeError` operand on a `String` / `Integer` / `Float` entry
    ///   (`Constant` or plain `Nominal`): a pinned `nil` / `true` / `false`
    ///   / Symbol, a `Tuple` / `HashShape`, a String on a numeric entry, a
    ///   non-String on `String#+`, a String or negative count on
    ///   `String#*` — `invoke_binary` rescues the raise to `nil` and the RBS
    ///   tier answers;
    /// - `String#+` on an untyped operand (`s += unresolved` is `String`:
    ///   the one overload answers `String` for any argument);
    /// - a plain `Nominal` entry (no literal to fold): `String * n` for a
    ///   pinned `n >= 0`, and numeric arithmetic on a pinned or plain
    ///   numeric operand;
    /// - a `Tuple` entry on a `Tuple` / pinned-Integer operand (the
    ///   `tuple_concat` / `tuple_star` / set-operation shape folds).
    ///
    /// `String#<<` is never admitted: its literal-string answer turns on
    /// operand literalness the port's carriers lose.
    ///
    /// This is a heuristic, not an exact subset of the reference's
    /// no-fold rows: a plain-`Nominal` entry the oracle still holds as a
    /// literal (`"1".to_i`, `"abc".chomp`) answers the RBS class where the
    /// oracle folds (message drift), and an operand the port types
    /// `Dynamic` but the oracle types as a literal string (`"x" "y"`) is
    /// admitted on `String#+` (PR #978 review, F2/F4 follow-ups).
    fn op_write_dispatch_admits(
        &self,
        entry: TypeId,
        opname: &str,
        v_ty: TypeId,
        interner: &Interner,
    ) -> bool {
        let plain_nominal = |ty: TypeId| match interner.get(ty) {
            Type::Nominal { class, args } if args.is_empty() => self
                .index
                .class_name_for_id(*class)
                .filter(|n| matches!(*n, "String" | "Integer" | "Float")),
            _ => None,
        };
        let array_union = |ty: TypeId| match interner.get(ty) {
            Type::Union(members) => members.iter().all(|&member| {
                matches!(interner.get(member), Type::Tuple(_))
                    || matches!(interner.get(member), Type::Nominal { class, .. }
                        if self.index.class_name_for_id(*class) == Some("Array"))
            }),
            _ => false,
        };
        let (entry_class, entry_pinned) = match interner.get(entry) {
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => ("String", true),
            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) => ("Integer", true),
            Type::Constant(Scalar::Float(_)) => ("Float", true),
            Type::Tuple(_) => ("Array", false),
            // `dispatch_union` owns an array-carrier union: no memberwise
            // literal concatenation runs there, so the erased `Array#+`
            // answer is exact rather than the precision guess this table is
            // otherwise avoiding.
            Type::Union(_) if array_union(entry) => ("Array", false),
            _ => match plain_nominal(entry) {
                Some(n) => (n, false),
                None => return false,
            },
        };
        let v = interner.get(v_ty);
        let collection = matches!(v, Type::Tuple(_) | Type::HashShape(_, _));
        let non_coercible = matches!(
            v,
            Type::Constant(Scalar::Nil | Scalar::Bool(_) | Scalar::Sym(_))
        );
        let pinned_str = matches!(v, Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)));
        let pinned_numeric = matches!(
            v,
            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_) | Scalar::Float(_))
        );
        match entry_class {
            "Array" => {
                matches!(v, Type::Tuple(_) | Type::Constant(Scalar::Int(_)))
                    && matches!(opname, "+" | "-" | "*" | "&" | "|")
            }
            "String" => match opname {
                "+" => {
                    ((non_coercible || pinned_numeric || collection) && !pinned_str)
                        || matches!(v, Type::Dynamic(_))
                }
                "*" => {
                    non_coercible
                        || pinned_str
                        || collection
                        || matches!(v, Type::Constant(Scalar::Int(n)) if *n < 0 || !entry_pinned)
                }
                _ => false,
            },
            _ => {
                if non_coercible || pinned_str || collection {
                    return true;
                }
                !entry_pinned
                    && matches!(opname, "+" | "-" | "*" | "/" | "%" | "**")
                    && (pinned_numeric
                        || matches!(plain_nominal(v_ty), Some("Integer" | "Float")))
            }
        }
    }

    /// Split `ty` into its `(truthy, falsy)` parts, each the join of the
    /// members on that side (`None` when empty). `None` when any member's
    /// truthiness is not statically known.
    fn split_truthiness(
        &self,
        ty: TypeId,
        interner: &mut Interner,
    ) -> Option<(Option<TypeId>, Option<TypeId>)> {
        let members: Vec<TypeId> = match interner.get(ty) {
            Type::Union(ms) => ms.clone(),
            _ => vec![ty],
        };
        let (mut truthy, mut falsy): (Vec<TypeId>, Vec<TypeId>) = (Vec::new(), Vec::new());
        for m in members {
            let falsy_member = match interner.get(m) {
                Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => true,
                Type::Constant(_)
                | Type::Tuple(_)
                | Type::HashShape(_, _)
                | Type::IntegerRange { .. }
                | Type::FloatRange(_) => false,
                Type::Nominal { class, .. } => match self.index.class_name_for_id(*class)? {
                    "NilClass" | "FalseClass" => true,
                    "String" | "Integer" | "Float" | "Symbol" | "Array" | "Hash" | "Range" | "Regexp"
                    | "Rational" | "Complex" | "Proc" | "TrueClass" => false,
                    _ => return None,
                },
                _ => return None,
            };
            if falsy_member { falsy.push(m) } else { truthy.push(m) }
        }
        let join = |v: Vec<TypeId>, interner: &mut Interner| -> Option<TypeId> {
            let first = *v.first()?;
            Some(v.iter().skip(1).fold(first, |acc, &m| rigor_types::Algebra::join(interner, acc, m)))
        };
        Some((join(truthy, interner), join(falsy, interner)))
    }

    /// Replay each arm on its own clone of `env` and discard the result —
    /// only to record the `return`s inside (typed at their positions).
    fn replay_discard(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        arms: &[&[NodeId]],
        interner: &mut Interner,
        returns: &mut Vec<(NodeId, TypeId)>,
    ) {
        for arm in arms {
            let mut e = env.clone();
            self.replay_statements(ast, &mut e, arm, interner, returns);
        }
    }

    /// Join the locals rebound inside each `arm` body into `env`: every name an
    /// arm binds gets the union of the type each arm leaves it at — the entry
    /// binding on an arm that does not rebind it, `nil` when it was unbound
    /// both there and at entry (the arm may never have run). Each arm carries
    /// the names its ENTRY reads as `untyped`. An arm that may leave the
    /// construct (`Self::arm_suspect`) has the names it writes declined: the
    /// reference drops a terminating arm from the join.
    fn join_arm_writes(
        &self,
        ast: &LoweredAst,
        env: &mut TypeEnv,
        arms: &[(&[NodeId], &[String])],
        interner: &mut Interner,
        returns: &mut Vec<(NodeId, TypeId)>,
    ) {
        self.join_arm_writes_bound(ast, env, arms, &[], interner, returns);
    }

    /// The `(name, type)` bindings a predicate's `edge` gives its subject
    /// locals — the same edge map `while`/`until` uses
    /// ([`Typer::subject_edge`]): a subject the edge keeps is absent; every
    /// other answer (a widened guard member, a dead edge's `Bot` — the port
    /// has no `non-empty-array` shape to mint, rigor-rs#451) binds
    /// `Dynamic`, which is never an FP: the oracle's joined arm types never
    /// leave the pre-`if` nominal either (`if h.empty?; end; h.frob` is
    /// reference-silent, and `if h.is_a?(Array); else; h.frob`'s
    /// `non-empty-array[top]` is a shape this port declines instead).
    fn predicate_edge_binds(
        &self,
        ast: &LoweredAst,
        pred: NodeId,
        env: &TypeEnv,
        edge: bool,
        interner: &mut Interner,
    ) -> Vec<(String, TypeId)> {
        let mut out = Vec::new();
        for (subject, _read) in self.subjects_within(ast, pred) {
            let crate::loop_edges::Subject::Local(name) = &subject else { continue };
            if out.iter().any(|(n, _)| n == name) {
                continue;
            }
            let ty = env
                .get(name.as_str())
                .copied()
                .unwrap_or_else(|| interner.untyped());
            // An untyped carrier is the guard map's domain — `subject_edge`
            // only speaks for a resolved one (rigor-rs#451).
            if matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                continue;
            }
            let e = self.subject_edge(
                ast,
                pred,
                &subject,
                ty,
                edge,
                false,
                interner,
            );
            if e != crate::loop_edges::Edge::Keep {
                out.push((name.clone(), interner.untyped()));
            }
        }
        out
    }

    /// [`Self::join_arm_writes`] where arm `i` additionally starts with the
    /// `(name, type)` bindings in `binds[i]` (a `rescue => e` clause binds
    /// `e`; a missing entry binds nothing).
    fn join_arm_writes_bound(
        &self,
        ast: &LoweredAst,
        env: &mut TypeEnv,
        arms: &[(&[NodeId], &[String])],
        binds: &[Vec<(String, TypeId)>],
        interner: &mut Interner,
        returns: &mut Vec<(NodeId, TypeId)>,
    ) {
        let entry = env.clone();
        let nil = interner.nil();
        let marks = self.def_local_marks(ast);
        let mut bound: Vec<String> = Vec::new();
        let mut arm_envs: Vec<TypeEnv> = Vec::new();
        let mut written: Vec<String> = Vec::new();
        let mut any_suspect = false;
        for (i, (arm, entry_stale)) in arms.iter().enumerate() {
            let mut e = entry.clone();
            Self::widen_names(&mut e, entry_stale, interner);
            for (name, ty) in binds.get(i).into_iter().flatten() {
                e.insert(Rc::from(name.as_str()), *ty);
            }
            self.replay_statements(ast, &mut e, arm, interner, returns);
            arm_envs.push(e);
            if let Some(sp) = crate::def_local_marks::body_span(ast, arm) {
                written.extend(marks.written_within(sp));
                any_suspect |= self.arm_suspect(ast, arm);
            }
        }
        // The reference drops a terminating arm from the join, so a sibling
        // arm's write is the only one left (`if c; a = 2; else; raise; end`
        // reads `2`): when ANY arm may leave, every name the arms write is
        // declined.
        let suspect = if any_suspect { written } else { Vec::new() };
        // An EMPTY arm contributes the entry env unchanged (the `else_body`
        // of an else-less `if` is `[]`, and the loop body's zero-iteration
        // path is `entry` itself — appended by callers below).
        for ae in &arm_envs {
            for (name, _) in ae.iter() {
                if !bound.iter().any(|b| b.as_str() == &**name) {
                    bound.push(name.to_string());
                }
            }
        }
        // A local match fact an arm dropped (a non-match rebind) cannot
        // survive the join, even when no arm carries a replacement key.
        let stale_facts: Vec<Rc<str>> = env
            .keys()
            .filter(|name| {
                let key: &str = name;
                crate::match_facts::is_fact_key(key)
                    && arm_envs
                        .iter()
                        .any(|ae| ae.get(key).is_none())
            })
            .cloned()
            .collect();
        for name in stale_facts {
            env.remove(&*name);
        }
        for name in bound {
            // A `\u{1f}`-keyed synthetic record — an indexed narrowing —
            // intersects on PRESENCE like the reference's `join_bindings`:
            // an arm that dropped it (a carrier rebind invalidates its slots
            // — `bind_statement`'s `drop_indexed_narrowings`) leaves the slot
            // un-narrowed in that arm's scope, so the joined scope drops the
            // record outright — never resurrect `entry`'s through the
            // absent-arm fallback, never nil-inject it (rigor-rs#1013). The
            // same rule [`Self::join_arm_envs`] gives the folded-arm join.
            if name.contains('\u{1f}')
                && arm_envs.iter().any(|ae| ae.get(name.as_str()).is_none())
            {
                env.remove(&*name);
                continue;
            }
            // Only names an arm actually CHANGED need the join; a name no arm
            // rebinds keeps its entry binding.
            if arm_envs.iter().all(|ae| ae.get(name.as_str()) == entry.get(name.as_str())) {
                continue;
            }
            // A sigilled name (ivar/cvar/gvar) unbound at entry reads its
            // class seed there, not `nil`: the reference's arm join drops a
            // binding one arm holds (`join_bindings` keeps only keys both
            // sides bind, and `join_with_nil_injection` augments LOCALS
            // only — `c or (@i = 2)` leaves `@i` unbound), so the flat env
            // declines it (rigor-rs#891).
            let absent =
                if crate::def_local_marks::is_sigilled(&name) { interner.untyped() } else { nil };
            let mut members: Vec<TypeId> = Vec::new();
            for ae in &arm_envs {
                let ty = ae.get(name.as_str()).or_else(|| entry.get(name.as_str())).copied().unwrap_or(absent);
                if !members.contains(&ty) {
                    members.push(ty);
                }
            }
            let joined = members.iter().skip(1).fold(members[0], |acc, &m| {
                rigor_types::Algebra::join(interner, acc, m)
            });
            env.insert(Rc::from(name.as_str()), joined);
        }
        Self::widen_names(env, &suspect, interner);
    }

    /// `Type::Combinator.widen_value_pinned` — the widener a capped fixpoint's
    /// last pass applies: `Constant[1]` -> `Integer`, `IntegerRange` ->
    /// `Integer`, a `Refined` to its (recursively widened) base, a union
    /// memberwise. `Constant[nil]` keeps its pin, exactly as the reference's
    /// `type.value.nil? ? type : …` arm does.
    pub(crate) fn widen_value_pinned(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty) {
            Type::Constant(Scalar::Nil) => ty,
            Type::Constant(s) => {
                let class = crate::folding::scalar_class(s);
                self.nominal_or_untyped(class, interner)
            }
            Type::IntegerRange { .. } => self.nominal_or_untyped("Integer", interner),
            Type::FloatRange(_) => self.nominal_or_untyped("Float", interner),
            Type::Refined { base, .. } => {
                let base = *base;
                self.widen_value_pinned(base, interner)
            }
            Type::Union(members) => {
                let members = members.clone();
                // `Combinator.union` over the memberwise widened list —
                // verbatim members, NOT `join`'s Dynamic-facet merge:
                // `Dynamic[top] | Symbol` stays two members the way the
                // oracle prints it (rigor-rs#771).
                let widened: Vec<TypeId> = members
                    .iter()
                    .map(|&m| self.widen_value_pinned(m, interner))
                    .collect();
                rigor_types::Algebra::union(interner, &widened)
            }
            _ => ty,
        }
    }

    /// ADR-56 slice B — what a `while`/`until` loop's tracked locals
    /// converge to (the reference's `loop_rebind_fixpoint`,
    /// `BodyFixpoint.converge`, CAP = 3). Two verdicts:
    ///
    /// - **Fixpoint (rigor-rs#638).** Bounded passes replay the body via
    ///   [`Self::replay_statements`] — the port's `single_pass` +
    ///   `join_with_nil_injection` — on `env` overlaid with the running
    ///   assumption (pre-existing names only; a body-first local's `nil`
    ///   seed is a 0-iteration join constituent, never a leak — the
    ///   reference's `except(*body_first)`). Per-name stability is `TypeId`
    ///   equality after `Algebra::join`; on the last permitted pass both
    ///   sides are [`Self::widen_value_pinned`] before the join and a
    ///   still-moving name floors to `Dynamic[top]`. Stabilizing self-ops
    ///   (`x |= 1`, `i += 0`) converge in pass 1–2 and never hit the widen,
    ///   so a sibling dead-arm pin (`t = 1` with `if false; t = nil`) stays
    ///   `Constant` — the structural criterion below treated every op-write
    ///   as compounding and over-capped those rows (rigor-rs#638).
    ///   A still-growing shape (`y = [y]`) reaches CAP and sheds every
    ///   tracked pin, exactly as `BodyFixpoint`'s cap pass does.
    ///
    ///   The replay verdict is trusted only when it is **value-exact end to
    ///   end**: every tracked seed and every tracked pass exit free of
    ///   `Dynamic` / `Top` / `Bottom` / `Void` ([`Self::type_has_decline`]),
    ///   and the predicate reading or writing no tracked name (the pass
    ///   does not model `loop_pass_entry`'s edge narrowing). A pass that
    ///   returns `Dynamic` for a tracked name DECLINED — `type_of` missed,
    ///   `replay_opaque` widened a typed-local decision, an op-write union
    ///   hit a non-constant member — and `join(Dynamic, Dynamic) ==
    ///   Dynamic` then reports the name "stable": trusting it reads a loop
    ///   the reference still caps as converged and leaks a sibling pin
    ///   (`x = f(x)`, `i += 1 if i < 3`, `x = (x || 0) + 1` — the FP
    ///   family #638's own remediation anticipated).
    ///
    /// - **Structural (rigor-rs#435).** When the replay is not exact —
    ///   and always under `def_scope`, where sig-gen's def-local replay
    ///   keeps the pre-#638 shape — [`Self::loop_cap_widening`]'s static
    ///   moved/suspect analysis answers instead.
    ///
    /// Returns `None` when the body writes nothing tracked.
    fn loop_continuation(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        predicate: Option<NodeId>,
        kind: rigor_parse::LoopKind,
        body: &[NodeId],
        interner: &mut Interner,
    ) -> Option<LoopContinuation> {
        let marks = self.def_local_marks(ast);
        let body_span = crate::def_local_marks::body_span(ast, body)?;
        let (names, ivar_writes) = self.loop_tracked_names(ast, env, &marks, body_span);
        if names.is_empty() {
            return None;
        }
        // A tracked ivar the env does not bind still seeds off its last
        // in-scope write — `rebindable_ivar?` counts a WRITE binding the
        // flat envs never record, and the pass replay must see the real
        // entry binding to move the name (rigor-rs#639).
        let mut seeded_env: Option<TypeEnv> = None;
        for n in &names {
            if !crate::def_local_marks::is_ivar(n) || env.contains_key(n.as_str()) {
                continue;
            }
            let ty = match ivar_writes.get(n) {
                Some(Some(v)) => self.type_of(ast, *v, env, interner),
                _ => interner.untyped(),
            };
            seeded_env
                .get_or_insert_with(|| env.clone())
                .insert(Rc::from(n.as_str()), ty);
        }
        let env = seeded_env.as_ref().unwrap_or(env);
        // Save/restore for a NESTED call: a `loop_continuation` inside this
        // body's replay must hand the flag back to the outer pass, not reset
        // it (design-review N5).
        let prev_loop_pass = self.loop_pass.replace(true);
        macro_rules! structural {
            () => {{
                self.loop_pass.set(prev_loop_pass);
                return self
                    .loop_cap_widening(ast, env, body, interner)
                    .map(|(tracked, suspect)| LoopContinuation::Structural(tracked, suspect));
            }};
        }
        // sig-gen's def-local replay keeps the structural verdict — its
        // body replay must keep declining the loops the reference's
        // def-local pass declines, and the fixpoint would fold them.
        if self.def_scope.get().is_some() {
            structural!();
        }
        // rigor-rs#639 — a tracked name whose body holds a write the pass
        // cannot replay (an ivar `x op= v` lowered to `UnmodeledWrite`, or a
        // literal-name `instance_variable_set`) stays at its assumption
        // inside every pass: the binding may be env-unbound, so even
        // `widen_ivars` never lands on it. Its "stable" verdict is then a
        // decline wearing a converged answer.
        {
            let nested = marks.nested_scopes_within(body_span);
            let unmodelled = ast.iter().any(|(_, n)| {
                let span = n.span();
                if !(body_span.0 <= span.0 && span.1 <= body_span.1)
                    || nested.iter().any(|s| s.0 <= span.0 && span.1 <= s.1)
                {
                    return false;
                }
                match n {
                    Node::UnmodeledWrite { ivar_write, .. } => ivar_write
                        .as_ref()
                        .is_some_and(|w| names.contains(&w.name)),
                    Node::Call { receiver, method, args, args_plain_positional, .. } => {
                        Self::ivar_set_literal_name(
                            ast,
                            receiver,
                            method,
                            args,
                            *args_plain_positional,
                        )
                        .is_some_and(|name| names.iter().any(|n| n == name))
                    }
                    _ => false,
                }
            });
            if unmodelled {
                structural!();
            }
        }
        // The pass does not model `loop_pass_entry` — the per-pass
        // predicate edge narrowing — so a predicate that reads or writes
        // a tracked name leaves the verdict unobservable to the replay.
        if let Some(p) = predicate {
            let pspan = ast.get(p).span();
            let reads = marks.reads_within(pspan);
            let writes = marks.written_within(pspan);
            if names
                .iter()
                .any(|n| reads.contains(&n.as_str()) || writes.iter().any(|w| w == n))
            {
                structural!();
            }
        }
        // Every tracked seed must be value-exact: a `Dynamic` seed means
        // the pass never observed the name — and where the reference holds
        // a precise seed that MOVES (`nil` → `nil | 2`), an absorbing
        // `Dynamic` would converge a pass earlier and keep pins the
        // reference's cap widen sheds (design-review of #437).
        if names.iter().any(|n| {
            env.get(n.as_str())
                .map(|&t| Self::type_has_decline(interner, t))
                .unwrap_or(false)
        }) {
            structural!();
        }
        let nil = interner.nil();
        // Pre-existing names only: a body-first local's `nil` seed must not
        // leak into the body (reference `loop_pass_entry` /
        // `except(*body_first)`).
        let overlay: Vec<String> = names
            .iter()
            .filter(|n| env.contains_key(n.as_str()))
            .cloned()
            .collect();
        let mut assumption: HashMap<String, TypeId> = names
            .iter()
            .map(|n| (n.clone(), env.get(n.as_str()).copied().unwrap_or(nil)))
            .collect();
        const CAP: usize = 3;
        self.loop_pass.set(true);
        for iteration in 0..CAP {
            let last = iteration + 1 == CAP;
            let mut pass_env = env.clone();
            for n in &overlay {
                pass_env.insert(Rc::from(n.as_str()), assumption[n]);
            }
            // rigor-rs#681 — `loop_pass_entry`'s edge narrowing: every pass
            // enters the body on the predicate's loop-entry edge (truthy
            // for `while`, falsey for `until`), narrowing its subject
            // locals. An UNTRACKED subject the body copies into a tracked
            // write (`x = y` under `while y.is_a?(Integer)`) otherwise
            // leaks its un-narrowed binding into the fixpoint. Subjects
            // `predicate_edge_locals` does not recognise keep the entry
            // binding — the decline side. The ORDERED variant keeps every
            // conjunct's op per name and each narrows the previous
            // narrowing in turn (`y.is_a?(Integer) && y.is_a?(Unresolved)`
            // ends `untyped`, not `Integer` — the reference chains the
            // conjunct scopes left-to-right).
            if let Some(p) = predicate {
                let truthy_entry =
                    matches!(kind, rigor_parse::LoopKind::While { .. });
                let mut subjects = Vec::new();
                Self::predicate_edge_locals_ordered(ast, p, truthy_entry, &mut subjects);
                for (name, op) in subjects {
                    let Some(&cur) = pass_env.get(name.as_str()) else { continue };
                    let narrowed = self.dead_subject_type(ast, cur, &op, interner);
                    if narrowed != cur {
                        pass_env.insert(Rc::from(name.as_str()), narrowed);
                    }
                }
            }
            let mut returns = Vec::new();
            self.replay_statements(ast, &mut pass_env, body, interner, &mut returns);
            // A non-exact exit is a decline wearing a "stable" verdict —
            // `join(Dynamic, Dynamic) == Dynamic` — so the run falls back
            // to the structural criterion rather than trust the pass.
            if names.iter().any(|n| {
                Self::type_has_decline(
                    interner,
                    pass_env.get(n.as_str()).copied().unwrap_or(assumption[n]),
                )
            }) {
                structural!();
            }
            let mut stable = true;
            for n in &names {
                let exit_ty = pass_env.get(n.as_str()).copied().unwrap_or(assumption[n]);
                if last {
                    let base = self.widen_value_pinned(assumption[n], interner);
                    let exit_w = self.widen_value_pinned(exit_ty, interner);
                    let joined = rigor_types::Algebra::join(interner, base, exit_w);
                    assumption.insert(
                        n.clone(),
                        if joined == base {
                            joined
                        } else {
                            interner.untyped()
                        },
                    );
                } else {
                    let joined = rigor_types::Algebra::join(interner, assumption[n], exit_ty);
                    if joined != assumption[n] {
                        stable = false;
                        assumption.insert(n.clone(), joined);
                    }
                }
            }
            if stable {
                break;
            }
        }
        self.loop_pass.set(prev_loop_pass);
        Some(LoopContinuation::Fixpoint(assumption))
    }

    /// Whether `ty` carries a decline marker a replay verdict must not
    /// trust — `Dynamic` (a `type_of` miss, a `replay_opaque` widen, an
    /// op-write decline), `Top` or `Void` — anywhere in the shape.
    /// `Constant`, `Nominal`, `Tuple` &co. are value-exact: a `Tuple`
    /// that keeps growing converges only via the cap pass, which is the
    /// verdict the fixpoint exists to observe. `Bottom` is exact too: it
    /// is a REAL edge answer (every entry-edge member excluded — `until
    /// y` on a `1 | "s"` `y` — writes nothing the reference would keep),
    /// not a miss, and `join` absorbs it into the running assumption
    /// exactly as `BodyFixpoint`'s `converge` does (rigor-rs#681).
    fn type_has_decline(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Top | Type::Void | Type::Dynamic(_) => true,
            Type::Union(ms) | Type::Intersection(ms) | Type::Tuple(ms) => {
                ms.iter().any(|&m| Self::type_has_decline(interner, m))
            }
            Type::HashShape(ms, _) => {
                ms.iter().any(|m| Self::type_has_decline(interner, m.value))
            }
            Type::Nominal { args, .. } | Type::App { args, .. } => {
                args.iter().any(|&a| Self::type_has_decline(interner, a))
            }
            Type::Refined { base, .. } | Type::Complement(base) => {
                Self::type_has_decline(interner, *base)
            }
            Type::Difference { base, removed } => {
                Self::type_has_decline(interner, *base)
                    || Self::type_has_decline(interner, *removed)
            }
            Type::DataInstance { members, .. } => {
                members.iter().any(|(_, t)| Self::type_has_decline(interner, *t))
            }
            _ => false,
        }
    }

    /// `loop_body_local_writes` + `loop_body_ivar_writes`: every local the
    /// body writes textually (nested `def` / `class` / `module` scopes are
    /// another local scope and stay out), plus the ivars bound at entry —
    /// `CapturedLocals.rebindable_ivar?` wants a name the scope binds off a
    /// WRITE, not merely its ADR-58 declaration seed. The replay env binds an
    /// ivar it saw written (`replay_one`'s `InstanceVariableWrite` arm), so
    /// `env.contains_key` answers there; the flat envs bind no ivar at all,
    /// so an earlier in-scope write answers for them (rigor-rs#639).
    ///
    /// Also returns the in-scope ivar writes map (`name` → last value node
    /// before the body, `None` for a write the arena cannot read) — the
    /// caller overlays unbound tracked ivars' seeds from it.
    fn loop_tracked_names(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        marks: &crate::def_local_marks::DefLocalMarks,
        body_span: rigor_parse::Span,
    ) -> (Vec<String>, std::collections::HashMap<String, Option<NodeId>>) {
        let scope_writes = self.ivar_scope_writes(ast, marks, body_span);
        let rebindable = |name: &str| {
            env.contains_key(name) || scope_writes.contains_key(name)
        };
        let mut names: Vec<String> = Vec::new();
        for name in marks.written_within(body_span) {
            if crate::def_local_marks::is_ivar(&name) {
                if rebindable(name.as_str()) {
                    names.push(name);
                }
            } else {
                names.push(name);
            }
        }
        // Ivar writes carry no local mark: `@x op= v` lowers to
        // `UnmodeledWrite` and `instance_variable_set` is a plain call
        // (rigor-rs#639).
        let nested = marks.nested_scopes_within(body_span);
        for (_, n) in ast.iter() {
            let span = n.span();
            if !(body_span.0 <= span.0 && span.1 <= body_span.1)
                || nested.iter().any(|s| s.0 <= span.0 && span.1 <= s.1)
            {
                continue;
            }
            let name: Option<&str> = match n {
                Node::InstanceVariableWrite { name, .. } => Some(name.as_str()),
                Node::UnmodeledWrite { ivar_write, .. } => {
                    ivar_write.as_ref().map(|w| w.name.as_str())
                }
                Node::Call { receiver, method, args, args_plain_positional, .. } => {
                    Self::ivar_set_literal_name(ast, receiver, method, args, *args_plain_positional)
                }
                _ => None,
            };
            if let Some(name) = name {
                if rebindable(name) && !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        }
        (names, scope_writes)
    }

    /// The ivar writes inside the loop's enclosing local scope before the
    /// body — `name` → its LAST value node (`None` for a write the arena
    /// cannot read, `@x op= v`), for [`Self::loop_tracked_names`]'s
    /// `rebindable_ivar?` gate and the caller's seed overlay. Writes inside a
    /// nested `def`/`class`/`module` run at another time and stay out.
    fn ivar_scope_writes(
        &self,
        ast: &LoweredAst,
        marks: &crate::def_local_marks::DefLocalMarks,
        body_span: rigor_parse::Span,
    ) -> std::collections::HashMap<String, Option<NodeId>> {
        // Enclosing local scope's start: the smallest `lexical_scopes` span
        // containing the body (the file root leaves 0).
        let scope_start = self
            .lexical_scopes
            .iter()
            .filter(|(s, _)| s.0 <= body_span.0 && body_span.1 <= s.1)
            .map(|(s, _)| s.0)
            .max()
            .unwrap_or(0);
        let nested = marks.nested_scopes_within((scope_start, body_span.0));
        let mut out: std::collections::HashMap<String, Option<NodeId>> =
            std::collections::HashMap::new();
        for (_, n) in ast.iter() {
            let span = n.span();
            if !(scope_start <= span.0 && span.1 <= body_span.0)
                || nested.iter().any(|s| s.0 <= span.0 && span.1 <= s.1)
            {
                continue;
            }
            match n {
                Node::InstanceVariableWrite { name, value, .. } => {
                    out.insert(name.clone(), Some(*value));
                }
                Node::UnmodeledWrite { ivar_write: Some(w), .. } => {
                    out.insert(w.name.clone(), None);
                }
                Node::Call { receiver, method, args, args_plain_positional, .. } => {
                    if let Some(name) =
                        Self::ivar_set_literal_name(ast, receiver, method, args, *args_plain_positional)
                    {
                        out.insert(name.to_string(), Some(args[1]));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// `ReflectiveIvarWrite.literal_name`: `instance_variable_set` on an
    /// implicit or `self` receiver with exactly two plain positional
    /// arguments, the first a Symbol or String literal naming an ivar
    /// (`:@n` / `"@n"`), writes that ivar. Any other argument list names no
    /// single ivar (the reference's `unknown_target?` may write every bound
    /// ivar — unmodelled here).
    fn ivar_set_literal_name<'a>(
        ast: &'a LoweredAst,
        receiver: &Option<NodeId>,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
    ) -> Option<&'a str> {
        if method != "instance_variable_set" || !args_plain_positional || args.len() != 2 {
            return None;
        }
        match receiver {
            None => {}
            Some(r) if matches!(ast.get(*r), Node::SelfExpr { .. }) => {}
            _ => return None,
        }
        let name = match ast.get(args[0]) {
            Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => value.as_str(),
            _ => return None,
        };
        crate::def_local_marks::is_ivar(name).then_some(name)
    }

    /// ADR-56 slice B — the structural convergence criterion for the loop
    /// rebind fixpoint, the port of the reference's pass analysis
    /// (`StatementEvaluator#loop_rebind_fixpoint`'s suspect-name logic,
    /// upstream #1359). Runs when [`Self::loop_continuation`] cannot trust
    /// the replay: every local the body writes textually is TRACKED
    /// (`loop_body_local_writes` + `loop_body_ivar_writes`), a name whose
    /// binding can differ from its seed at any pass is MOVED, and a name
    /// that can still move at pass >= 2 is SUSPECT — the cap trigger.
    /// Returns `(tracked, suspect)` on a cap — the caller widens over its
    /// POST-JOIN env via [`Self::apply_loop_cap_widen`] — `None` when the
    /// body provably converges or is untracked.
    fn loop_cap_widening(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        body: &[NodeId],
        interner: &mut Interner,
    ) -> Option<(Vec<String>, std::collections::HashSet<String>)> {
        use std::collections::HashSet;
        use rigor_parse::OpWriteKind;

        // `loop_body_local_writes` + `loop_body_ivar_writes` — see
        // [`Self::loop_tracked_names`].
        let marks = self.def_local_marks(ast);
        let body_span = crate::def_local_marks::body_span(ast, body)?;
        let (names, ivar_writes) = self.loop_tracked_names(ast, env, &marks, body_span);
        if names.is_empty() {
            return None;
        }
        // A tracked ivar the env does not bind still seeds off its last
        // in-scope write — `rebindable_ivar?` counts a WRITE binding the
        // flat envs never record, and the leaf and `moved` tests must see
        // the real entry binding (rigor-rs#639).
        let mut seeded_env: Option<TypeEnv> = None;
        for n in &names {
            if !crate::def_local_marks::is_ivar(n) || env.contains_key(n.as_str()) {
                continue;
            }
            let ty = match ivar_writes.get(n) {
                Some(Some(v)) => self.type_of(ast, *v, env, interner),
                _ => interner.untyped(),
            };
            seeded_env
                .get_or_insert_with(|| env.clone())
                .insert(Rc::from(n.as_str()), ty);
        }
        let env = seeded_env.as_ref().unwrap_or(env);
        let tracked: HashSet<&str> = names.iter().map(String::as_str).collect();
        let nested = marks.nested_scopes_within(body_span);
        let inside_nested =
            |span: rigor_parse::Span| nested.iter().any(|s| s.0 <= span.0 && span.1 <= s.1);
        let dead = self.dead_positions(ast, &mut Vec::new());

        let mut sites: Vec<LoopCapSite> = Vec::new();
        for (_, n) in ast.iter() {
            let span = n.span();
            if !(body_span.0 <= span.0 && span.1 <= body_span.1) || inside_nested(span) {
                continue;
            }
            match n {
                Node::LocalVariableWrite { name, value, span, .. }
                | Node::InstanceVariableWrite { name, value, span, .. } => {
                    if !tracked.contains(name.as_str()) {
                        continue;
                    }
                    let vs = ast.get(*value).span();
                    // A plain self-write's compound verdict is re-derived
                    // per operand post-`live` (`self_compound` below,
                    // rigor-rs#683): `x = x || v` converges, but a self-read
                    // buried in an operand (`x = [1, 2][x] || 0`,
                    // `x = f(x)`) can compound.
                    let compound = marks.reads_within(vs).contains(&name.as_str())
                        && !matches!(ast.get(*value), Node::LocalVariableRead { name: n2, .. } | Node::VariableRead { name: n2, .. } if n2 == name);
                    sites.push(LoopCapSite {
                        target: name.clone(),
                        span: *span,
                        value: Some(vs),
                        value_node: Some(*value),
                        compound,
                        unmodeled: false,
                        plain: true,
                        op: false,
                    });
                }
                Node::LocalVariableOpWrite { name, value, op, span, .. } => {
                    if !tracked.contains(name.as_str()) {
                        continue;
                    }
                    let vs = ast.get(*value).span();
                    // `x <binop>= v` folds `x.binop(v)` afresh per pass —
                    // compounding. `x ||= v` / `x &&= v` only unions with
                    // the entry binding (converges) unless `v` itself reads
                    // `x` (`x ||= [x]`).
                    let compound = matches!(op, OpWriteKind::Operator(_))
                        || (marks.reads_within(vs).contains(&name.as_str())
                            && !matches!(ast.get(*value), Node::LocalVariableRead { name: n2, .. } if n2 == name));
                    sites.push(LoopCapSite {
                        target: name.clone(),
                        span: *span,
                        value: Some(vs),
                        value_node: Some(*value),
                        compound,
                        unmodeled: false,
                        plain: false,
                        op: true,
                    });
                }
                Node::MultiWrite { targets, value, span, .. } => {
                    let vs = ast.get(*value).span();
                    // A masgn RHS evaluates before any target binds, so every
                    // read inside it sees the assumption — `a, b = b, a`
                    // swaps the pass-entry bindings.
                    for (name, _) in targets.bound_names() {
                        if !tracked.contains(name.as_str()) {
                            continue;
                        }
                        sites.push(LoopCapSite {
                            target: name,
                            span: *span,
                            value: Some(vs),
                            value_node: Some(*value),
                            compound: false,
                            unmodeled: false,
                            plain: false,
                            op: false,
                        });
                    }
                }
                Node::UnmodeledWrite { span, names: writes, ivar_write, .. } => {
                    for name in writes {
                        if !tracked.contains(name.as_str()) {
                            continue;
                        }
                        sites.push(LoopCapSite {
                            target: name.clone(),
                            span: *span,
                            value: None,
                            value_node: None,
                            compound: false,
                            unmodeled: true,
                            plain: false,
                            op: false,
                        });
                    }
                    // rigor-rs#639 — an ivar `x op= v` mirrors the local
                    // op-write rule: an `Operator` write compounds
                    // unconditionally (the implicit self-read lowers no
                    // `VariableRead`), `||=`/`&&=` only when the value
                    // re-reads the name. The RHS node is not linked, so the
                    // write's own span stands in for `value`: every read
                    // inside it came from the RHS (the LHS is not a read).
                    if let Some(w) = ivar_write {
                        if tracked.contains(w.name.as_str()) {
                            let compound = matches!(w.op, OpWriteKind::Operator(_)) || w.rereads;
                            sites.push(LoopCapSite {
                                target: w.name.clone(),
                                span: *span,
                                value: Some(*span),
                                value_node: None,
                                compound,
                                unmodeled: false,
                                plain: false,
                                op: true,
                            });
                        }
                    }
                }
                Node::Call { receiver, method, args, args_plain_positional, span, .. } => {
                    // rigor-rs#639 — `instance_variable_set(:@n, v)` on `self`
                    // writes `@n` like a plain `@n = v`
                    // (`ReflectiveIvarWrite.literal_name`); the value is the
                    // second argument.
                    if let Some(name) = Self::ivar_set_literal_name(
                        ast,
                        receiver,
                        method,
                        args,
                        *args_plain_positional,
                    ) {
                        if tracked.contains(name) {
                            let v = args[1];
                            let vs = ast.get(v).span();
                            let compound = marks.reads_within(vs).contains(&name)
                                && !matches!(ast.get(v), Node::LocalVariableRead { name: n2, .. } | Node::VariableRead { name: n2, .. } if n2 == name);
                            sites.push(LoopCapSite {
                                target: name.to_string(),
                                span: *span,
                                value: Some(vs),
                                value_node: Some(v),
                                compound,
                                unmodeled: false,
                                plain: true,
                                op: false,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        let live: Vec<&LoopCapSite> = sites.iter().filter(|s| !dead.covers(s.span)).collect();
        // A name's first live write position in the body: a read of it left
        // of that position sees the pass-entry ASSUMPTION; a later read sees
        // the body's own binding.
        let first_write = |name: &str| -> usize {
            live.iter()
                .filter(|s| s.target == name)
                .map(|s| s.span.0)
                .min()
                .unwrap_or(usize::MAX)
        };
        // `for`-index writes never land a `Site` (`Node::Loop.index` /
        // `index_writes`), and they bind the name for the WHOLE body
        // window — a `for k` after the leaf still rebinds `k` on the same
        // pass — so any `for` write of a leaf-read name makes its value
        // unprovable here (the element type is not computed either way).
        let mut for_writes: HashSet<String> = HashSet::new();
        for (_, m) in ast.iter() {
            let Node::Loop { index, index_writes, span, kind, .. } = m
            else {
                continue;
            };
            if matches!(kind, rigor_parse::LoopKind::For)
                && body_span.0 <= span.0
                && span.1 <= body_span.1
                && !inside_nested(*span)
            {
                for_writes.extend(index.iter().map(|(nm, _)| nm.clone()));
                for_writes.extend(index_writes.iter().map(|(nm, _, _)| nm.clone()));
            }
        }
        let nil = interner.nil();
        // rigor-rs#683 — a plain self-write compounds when a self-read feeds
        // its result unboundedly. `x = x || v` only unions with the entry
        // binding, but `x = [1, 2][x] || 0` / `x = x.succ || 0` / `x = f(x)`
        // keep moving until the cap. Walk the value's `&&`/`||` tree: a leaf
        // inherits an x-polarity gate — `x || R` evaluates `R` only while
        // `x` is falsey (bounded), `x && R` while `x` is truthy, a leaf
        // behind a statically-decided operand never (`x = 0 || f(x)`) — and
        // an `&&` left operand contributes only its FALSEY part to the
        // result ({nil,false}: bounded — `x = [x] && 0` converges). A leaf
        // reading the name while it may be truthy compounds, unless the
        // read is not an ASSUMPTION read — a name the body's earlier
        // x-free write cut from the pass-entry binding (`x = 1; x = f(x)`)
        // — or the operand's own type proves the write converged:
        // `x + 0` folds back to the entry binding, `x[0]`'s `Integer`
        // stays inside the entry's widened envelope (the reference's
        // `0[0] -> 0` fold converges), and an unresolved `foo(x)`
        // declines to `Dynamic`, which joins the binding into a stable
        // `Dynamic`-union on the second pass.
        // A write's new binding replaces the pass-entry binding only
        // when the write always runs — a top-level body statement.
        // `x = 0` dominates; `x = 0 if d`, `c2 && (x = 1)`, a
        // `begin`/`rescue` or block write, and `x <op>=` (an implicit
        // self-read) do not — the entry binding survives the untaken
        // arm or joins the op's result.
        let dominates = |s: &LoopCapSite| loop_write_dominates(ast, body, s);
        // A read at `p` sees the pass-entry binding iff no earlier
        // write of the name produced a DOMINATING `n`-free binding
        // before it. A write that itself reads the name (`x = x`,
        // `x = x || 0`, `x = [x]`) is assumption-derived and does not
        // cut either.
        let assumption_read = |n: &str, p: usize| {
            live.iter()
                .filter(|s| s.target == n && s.span.1 <= p)
                .all(|s| {
                    if !dominates(s) {
                        return true;
                    }
                    match s.value {
                        Some(sv) => marks.reads_within(sv).contains(&n),
                        // An unmodeled write may or may not carry the
                        // assumption — keep the read (compound is the
                        // FP-safe side).
                        None => true,
                    }
                })
        };
        let mut self_compound: HashSet<usize> = HashSet::new();
        for site in &live {
            if !site.plain || !site.compound {
                continue;
            }
            let Some(v) = site.value_node else {
                continue;
            };
            let n = site.target.as_str();
            let entry = env.get(n).copied().unwrap_or(nil);
            // {FALSEY = 0b01, TRUTHY = 0b10}: the x-polarities under which
            // this leaf's read can evaluate unboundedly.
            let mut stack: Vec<(NodeId, u8)> = vec![(v, 0b11)];
            'site: while let Some((id, gate)) = stack.pop() {
                match ast.get(id) {
                    Node::Logical { left, right, is_and, .. } => {
                        let (left, right, is_and) = (*left, *right, *is_and);
                        stack.push((left, if is_and { gate & 0b01 } else { gate }));
                        let cond = if is_and {
                            Self::logical_truthy_cond(ast, left, n)
                        } else {
                            Self::logical_falsey_cond(ast, left, n)
                        };
                        stack.push((right, gate & cond));
                    }
                    node => {
                        // A bare `name` operand contributes the entry
                        // binding itself — the monotone term.
                        if matches!(node, Node::LocalVariableRead { name: n2, .. } | Node::VariableRead { name: n2, .. } if n2 == n) {
                            continue;
                        }
                        // Gated to `name` falsey, or never: the read is
                        // bounded by the {nil,false} set.
                        if gate & 0b10 == 0 {
                            continue;
                        }
                        let has_assumption_read = marks
                            .read_positions_within(node.span())
                            .iter()
                            .any(|(p, r)| *r == n && assumption_read(n, *p));
                        if !has_assumption_read {
                            continue;
                        }
                        // The operand's type proves the write converged.
                        // A foreign read sees the BODY's binding, not the
                        // entry's — `k = 0` pre-loop then `k = 1` and
                        // `x = x + k` inside must type the leaf as
                        // `x + 1`, so overlay each earlier dominating
                        // write's value type onto the entry env.
                        // `x + 0` folds back to the entry binding (`vt ⊆
                        // entry`; a nominal codomain like `x[0]`'s
                        // `Integer` is NOT enough — `x.bit_length` types
                        // `Integer` too and keeps moving inside it), and a
                        // `Dynamic` operand joins the binding into a
                        // stable union on the next pass — but only for a
                        // decline the reference must share: the name is
                        // unbound at entry (a body-first `x`'s nil seed
                        // declines identically), or the leaf is a
                        // receiverless call nothing resolves — no
                        // toplevel `def`, no Object/Kernel surface, no
                        // project `def` on the enclosing class (`foo(x)`
                        // converges; a defined `g(x)` or `Rational(x)`
                        // compounds). A decline the reference resolves
                        // (`[1,2].fetch(x)`) keeps moving — compound.
                        let Some(leaf_env) = self.loop_body_env_overlay(
                            ast,
                            &marks,
                            env,
                            body,
                            &live,
                            &for_writes,
                            n,
                            node.span(),
                            interner,
                        ) else {
                            // An unprovable read binding (`for k in …`, a
                            // pattern bind) proves NOTHING — the leaf's
                            // value is untrusted, so the site compounds.
                            self_compound.insert(site.span.0);
                            break 'site;
                        };
                        let vt = self.type_of(ast, id, &leaf_env, interner);
                        let vt_decline = Self::type_has_decline(interner, vt);
                        let unresolvable = matches!(node, Node::Call { receiver: None, method, .. } if {
                            let scope = self
                                .lexical_scopes
                                .iter()
                                .filter(|(s, _)| {
                                    s.0 <= node.span().0 && node.span().1 <= s.1
                                })
                                .min_by_key(|(s, _)| s.1 - s.0)
                                .map(|(_, segs)| segs.join("::"));
                            let class_name = scope.as_deref().unwrap_or("Object");
                            let resolves = self
                                .source
                                .is_toplevel_def(self.file_key, method)
                                || self.index.class_has_method("Object", method)
                                || self.source.project_declares_method(
                                    self.file_key,
                                    class_name,
                                    method,
                                );
                            !resolves
                        });
                        let converged = rigor_types::Algebra::join(interner, vt, entry)
                            == entry
                            || (vt_decline && (!env.contains_key(n) || unresolvable));
                        if !converged {
                            self_compound.insert(site.span.0);
                            break 'site;
                        }
                    }
                }
            }
        }

        // `moved`: a name whose binding can differ from its seed at ANY pass
        // — a write whose value types differently than the seed binding,
        // plus the propagated cases below. rigor-rs#639 — typed at the
        // WRITE's body position, not the entry env: `k = y` reads the body's
        // own `y`, so `y = [k]; k = y` marks `k` a pass-1 mover — the move
        // the entry env cannot see. `suspect`: a name that can still move at
        // pass >= 2 — the cap trigger.
        let mut moved: HashSet<String> = HashSet::new();
        for site in &live {
            let n = site.target.as_str();
            // A pass-1 mover: the write's value at its body position is not
            // the seed binding (`y = 2` for `y = nil` seeds it `nil | 2`).
            let differs = match site.value_node {
                Some(v) => {
                    let vs = ast.get(v).span();
                    match self.loop_body_env_overlay(
                        ast,
                        &marks,
                        env,
                        body,
                        &live,
                        &for_writes,
                        n,
                        vs,
                        interner,
                    ) {
                        Some(site_env) => {
                            self.type_of(ast, v, &site_env, interner)
                                != env.get(n).copied().unwrap_or(nil)
                        }
                        // An unprovable read binding may differ — moved is
                        // the FP-safe side.
                        None => true,
                    }
                }
                None => true,
            };
            if differs {
                moved.insert(n.to_string());
            }
        }
        let mut suspect: HashSet<String> = HashSet::new();
        loop {
            let mut grew = false;
            for site in &live {
                let n = site.target.as_str();
                if site.unmodeled {
                    grew |= suspect.insert(n.to_string());
                }
                // For a plain write the per-operand pass is authoritative
                // (its `site.compound` was only the scan's coarse
                // "reads-self" flag); `x <op>=` and masgn keep it.
                if if site.plain {
                    self_compound.contains(&site.span.0)
                } else {
                    site.compound
                } {
                    grew |= suspect.insert(n.to_string());
                }
                // Assumption reads: a value read of a moved name that
                // precedes the name's first body write sees the pass-entry
                // binding — it changes again next pass, so the reader moves
                // at pass >= 2 (`s = t` before `t`'s write). Reads of a
                // SUSPECT name move regardless of position.
                if !suspect.contains(n) {
                    if let Some(vs) = site.value {
                        let hits = marks
                            .read_positions_within(vs)
                            .iter()
                            .any(|(pos, r)| {
                                *r != n
                                    && (suspect.contains(*r)
                                        || (moved.contains(*r) && *pos < first_write(r)))
                            });
                        if hits {
                            suspect.insert(n.to_string());
                            grew = true;
                        }
                    }
                }
            }
            // A decision whose read can still move flips an arm's liveness
            // between passes — every name written inside its construct (the
            // smallest node enclosing the predicate span: the `if`, `while`,
            // `&&`/`||`, `case`/`when`) moves at pass >= 2 (`if s then
            // y = 1 end`, o8).
            for d in marks.decision_spans_within(body_span) {
                if dead.covers(d) {
                    continue;
                }
                let hot = marks.read_positions_within(d).iter().any(|(pos, r)| {
                    suspect.contains(*r) || (moved.contains(*r) && *pos < first_write(r))
                });
                if !hot {
                    continue;
                }
                if let Some(gate) = marks.decision_gate(ast, d) {
                    for site in &live {
                        if gate.0 <= site.span.0 && site.span.1 <= gate.1 {
                            grew |= suspect.insert(site.target.clone());
                        }
                    }
                }
            }
            for n in suspect.iter() {
                moved.insert(n.clone());
            }
            if !grew {
                break;
            }
        }
        if suspect.is_empty() {
            return None;
        }
        Some((names, suspect))
    }

    /// The env `vs`'s reads are typed under inside [`Self::loop_cap_widening`]:
    /// `env` overlaid, per read position, with the join of that name's live
    /// writes before it — a DOMINATING write's typed value replaces the
    /// entry binding; anything else (`k = 0 if d`, `c2 && (k = 0)`, a block
    /// or op write) joins the entry binding back in — the conditional arm
    /// still leaves the name at its seed. `skip` (the site's own target)
    /// keeps its entry binding. `None` when a read's binding is unprovable
    /// — a `for` index write or a write with no readable value proves
    /// NOTHING — the caller then treats the site as moved / compounding
    /// (rigor-rs#683; shared by rigor-rs#639's write-position `moved` test).
    #[allow(clippy::too_many_arguments)]
    fn loop_body_env_overlay(
        &self,
        ast: &LoweredAst,
        marks: &crate::def_local_marks::DefLocalMarks,
        env: &TypeEnv,
        body: &[NodeId],
        live: &[&LoopCapSite],
        for_writes: &std::collections::HashSet<String>,
        skip: &str,
        vs: rigor_parse::Span,
        interner: &mut Interner,
    ) -> Option<TypeEnv> {
        let nil = interner.nil();
        let mut out = env.clone();
        for (pos, r) in marks.read_positions_within(vs) {
            if r == skip {
                continue;
            }
            if for_writes.contains(r) {
                return None;
            }
            let mut r_ty = None;
            let mut entry_survives = false;
            for s in live
                .iter()
                .filter(|s| s.target == r && s.span.1 <= pos)
            {
                if !(s.plain && loop_write_dominates(ast, body, s)) {
                    entry_survives = true;
                }
                match s.value_node {
                    Some(sv) => {
                        let wv = self.type_of(ast, sv, env, interner);
                        r_ty = Some(match r_ty {
                            None => wv,
                            Some(prev) => {
                                rigor_types::Algebra::join(interner, prev, wv)
                            }
                        });
                    }
                    // A write with no readable value (`for k in …`, a
                    // pattern bind) proves NOTHING.
                    None => return None,
                }
            }
            if entry_survives {
                let e = env.get(r).copied().unwrap_or(nil);
                r_ty = Some(match r_ty {
                    None => e,
                    Some(prev) => rigor_types::Algebra::join(interner, prev, e),
                });
            }
            if let Some(wv) = r_ty {
                out.insert(Rc::from(r), wv);
            }
        }
        Some(out)
    }

    /// The `x`-polarities under which a `&&`/`||` operand can evaluate
    /// FALSEY, as a bitmask `{FALSEY = 0b01, TRUTHY = 0b10}` over the
    /// tracked name's polarity — the gate [`Self::loop_cap_widening`]
    /// threads into right operands (rigor-rs#683). A bare `name` operand
    /// is falsey exactly when `name` is; a `||` / `&&` composes
    /// distributively (`a || b` falsey iff both are, `a && b` iff either
    /// is); literals carry their static polarity; every other leaf may go
    /// either way (conservative `0b11`).
    fn logical_falsey_cond(ast: &LoweredAst, id: NodeId, name: &str) -> u8 {
        match ast.get(id) {
            Node::LocalVariableRead { name: n2, .. } | Node::VariableRead { name: n2, .. }
                if n2 == name =>
            {
                0b01
            }
            Node::Logical { left, right, is_and, .. } => {
                let (l, r) = (Self::logical_falsey_cond(ast, *left, name), Self::logical_falsey_cond(ast, *right, name));
                if *is_and {
                    l | r
                } else {
                    l & r
                }
            }
            Node::NilLit { .. } | Node::FalseLit { .. } => 0b11,
            Node::StringLit { .. }
            | Node::InterpolatedString { .. }
            | Node::InterpolatedSymbol { .. }
            | Node::IntegerLit { .. }
            | Node::FloatLit { .. }
            | Node::RegexpLit { .. }
            | Node::RationalLit { .. }
            | Node::ImaginaryLit { .. }
            | Node::SymbolLit { .. }
            | Node::TrueLit { .. }
            | Node::ArrayLit { .. }
            | Node::HashLit { .. }
            | Node::Range { .. }
            | Node::Lambda { .. }
            | Node::SelfExpr { .. } => 0,
            _ => 0b11,
        }
    }

    /// [`Self::logical_falsey_cond`]'s dual: the `x`-polarities under
    /// which the operand can evaluate TRUTHY.
    fn logical_truthy_cond(ast: &LoweredAst, id: NodeId, name: &str) -> u8 {
        match ast.get(id) {
            Node::LocalVariableRead { name: n2, .. } | Node::VariableRead { name: n2, .. }
                if n2 == name =>
            {
                0b10
            }
            Node::Logical { left, right, is_and, .. } => {
                let (l, r) = (Self::logical_truthy_cond(ast, *left, name), Self::logical_truthy_cond(ast, *right, name));
                if *is_and {
                    l & r
                } else {
                    l | r
                }
            }
            Node::NilLit { .. } | Node::FalseLit { .. } => 0,
            Node::StringLit { .. }
            | Node::InterpolatedString { .. }
            | Node::InterpolatedSymbol { .. }
            | Node::IntegerLit { .. }
            | Node::FloatLit { .. }
            | Node::RegexpLit { .. }
            | Node::RationalLit { .. }
            | Node::ImaginaryLit { .. }
            | Node::SymbolLit { .. }
            | Node::TrueLit { .. }
            | Node::ArrayLit { .. }
            | Node::HashLit { .. }
            | Node::Range { .. }
            | Node::Lambda { .. }
            | Node::SelfExpr { .. } => 0b11,
            _ => 0b11,
        }
    }

    /// Applies a capped fixpoint's last-pass widen to the caller's POST-JOIN
    /// env: a still-moving (suspect) tracked name floors to `Dynamic[top]`;
    /// every other tracked name sheds `Constant -> Nominal` the reference's
    /// way ([`Self::widen_value_pinned`]). The widen reads the binding the
    /// join produced — a body write to a non-suspect name (`w = 1` under a
    /// `w = nil` seed) must survive, and a name the join does not bind is
    /// left alone, never minted `nil`.
    fn apply_loop_cap_widen(
        &self,
        env: &mut TypeEnv,
        tracked: &[String],
        suspect: &std::collections::HashSet<String>,
        interner: &mut Interner,
    ) {
        let untyped = interner.untyped();
        for n in tracked {
            let Some(&post) = env.get(n.as_str()) else { continue };
            let widened = if suspect.contains(n) {
                untyped
            } else {
                self.widen_value_pinned(post, interner)
            };
            env.insert(Rc::from(n.as_str()), widened);
        }
    }

    /// [`Self::build_toplevel_env`] for the `check` rules: the same straight-line
    /// binder, except that every statement it does not bind WIDENS (to
    /// `Dynamic`) each top-level local rebound inside it, in statement order.
    ///
    /// The flat binder sees only a top-level `x = …` / `a, b = …`; a rebind
    /// nested in an `if`, a loop, a block, a `begin`, or an `x += …` is
    /// invisible to it, so the local kept its FIRST type past the construct.
    /// The reference joins every path that leaves the construct — including a
    /// `next` / `break` path, since upstream #1248 (loops) and #1215 (blocks) —
    /// so `w = String.new; while …; w = i; next; end; w.even?` and
    /// `n = String.new; xs.each { |e| n = e; next }; n.even?` are silent there
    /// while the flat env still fired `for String` (rigor-rs#133). The port has
    /// no flow evaluator behind this env to join into, so it declines instead:
    /// a strict loss of information, which cannot add a diagnostic. A local
    /// the construct does not rebind keeps its type, so the no-rebind controls
    /// still fire.
    ///
    /// A write inside a `def` / `class` / `module` body is a different local
    /// scope and widens nothing. A write in a `->` or block body does widen: a
    /// closure may run and rebind a CAPTURED local. A write to a name the
    /// block/lambda binds itself (a parameter or `;`-declared block-local —
    /// [`Node::Call::block_locals`], rigor-rs#166) shadows the top-level name
    /// and widens nothing either.
    pub fn build_toplevel_check_env(&self, ast: &LoweredAst, interner: &mut Interner) -> TypeEnv {
        self.build_toplevel_check_flow(ast, interner).env
    }

    /// [`Self::build_toplevel_check_env`] plus the boundary/effect data
    /// [`Self::check_env_at`] needs to give a use site the env it was ENTERED
    /// from: the env snapshot before each top-level statement, and the
    /// span-keyed rebind/mutation lists an ordered replay inside the
    /// statement applies (rigor-rs#136, the port of upstream rigor#1310's
    /// per-node scope index).
    pub fn build_toplevel_check_flow(&self, ast: &LoweredAst, interner: &mut Interner) -> CheckFlow {
        let mut env = TypeEnv::new();
        let body = match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => {
                return CheckFlow {
                    env,
                    boundaries: Vec::new(),
                    boundary_stmts: Vec::new(),
                    boundary_stride: 1,
                    effects: FlowEffects::new(Vec::new(), Vec::new(), Default::default()),
                    closure_mutations: Vec::new(),
                    escaped: Vec::new(),
                    indexed: IndexedFlow::default(),
                    dead: std::rc::Rc::new(crate::dead::DeadPositions::default()),
                    loops: Vec::new(),
                    ifs: Vec::new(),
                    record_guards: Vec::new(),
                    retrying_spans: Vec::new(),
                    retry_derived_orders: HashMap::new(),
                    reader_spans: Vec::new(),
                    loop_scopes: None,
                }
            }
        };
        // rigor-rs#368 — provably-dead positions (computed once for the file;
        // `seen` starts empty — the predicate fold is a fresh walk).
        let mut dead = self.dead_positions(ast, &mut Vec::new());
        let mut rebinds = toplevel_rebinds(ast);
        // Upstream v0.4.7 (ADR-127): a mutable local a call may hand to a
        // project body is floored after the call — read as a rebind here,
        // which widens it (the receiver typing behind `call.*` reads this
        // env, not the condition walkers' indexed writes).
        rebinds.extend(toplevel_argument_floor(ast, self.source));
        let mut mutations = toplevel_mutations(ast);
        let mut closure_muts = closure_mutations(ast);
        // A write or mutation inside a folded-dead arm never lands — it must
        // not widen the flat env either (`x = 1; if false; x = "s"; end; x.w`
        // fires `for 1` on the oracle, not a widened decline). A `rescue`
        // arm's writes keep widening: they are real writes whose reach the
        // position rule in `DeadPositions::write_reaches` decides per-use.
        // One mutation exception survives: a content-writeback-scan call
        // (`CONTENT_MUTATORS`/index write) inside an iterated body — the
        // reference's textual scan lands it on the post-body scope even
        // from a folded arm (`while c; if false; h[:a] = 9; end; end`
        // still drops `h[:a]` on the oracle — rigor-rs#363 review).
        // `mutation_reaches` decides the per-use reach; a use INSIDE the
        // body keeps the record.
        rebinds.retain(|(s, _)| !dead.covers(*s));
        mutations.retain(|(s, _, m, _)| {
            !dead.covers(*s) || (is_content_mutator(m) && dead.inside_iterated(ast, *s))
        });
        closure_muts.retain(|(_, w, _)| !dead.covers(*w));
        let mut indexed = collect_indexed_flow(ast);
        // Upstream #2677's `SiteCollector` walks the whole program — a
        // copy link inside a folded-dead arm still counts (`if false;
        // g = f; end; g << 2` floors `f` on the oracle), so no
        // dead-position filter applies to the links. A mutation inside
        // one still never ran, so it takes the `mutations` retain.
        indexed.alias_mutations.retain(|am| {
            !dead.covers(am.span)
                || (is_content_mutator(&am.method) && dead.inside_iterated(ast, am.span))
        });
        // Spans of every retrying `begin`. Interior sites must reconstruct
        // from the pre-begin env — the second walk's last-write types must
        // not leak through the flat env (PR #1040 review). The S10 Scope
        // splice owns exception-carried names from here; the textual
        // retry-edge decline table is gone.
        let retrying_spans = self.retrying_begin_spans(ast);
        // A plain `gets`/`readline`/`foreach` is an env effect the write
        // tables cannot see: it unbinds `$_` in the continuation. Treat each
        // top-level statement that may run one as a boundary-relevant
        // effect, or the end-of-file env (already unbound) would leak back
        // into reads before the reader.
        let reader_spans: Vec<rigor_parse::Span> = body
            .iter()
            .filter(|&&stmt| self.scan_last_line_reader_setters(ast, &[stmt]))
            .map(|&stmt| ast.get(stmt).span())
            .collect();
        // Boundaries only matter while a recorded effect could postdate a use
        // site, a folded-dead arm could hold one, or a `rescue` clause could
        // (its own bindings + `=> e` reach only through replay — rigor-rs#368);
        // a file with none of these gets the flat env for every site. An
        // in-closure attribute write is an effect only a site inside that
        // body can observe (rigor-rs#366), but it still requires the
        // boundary + replay path to reach the site at all.
        // The after-statement floor mutates the flat env without a rebind or
        // mutation entry, so every statement's entry env must be recoverable
        // (ADR-135 S3, #3541/#3578): record the boundaries unconditionally.
        let record = true;
        // A boundary env per statement is a full clone of a growing map —
        // O(statements × env size) time and memory on a flat file
        // (rigor-rs#424). Checkpoints at `stride` spacing bound the table
        // to ~sqrt(N) envs; `check_env_at` replays the ≤ stride-1
        // statements between a checkpoint and the queried one through the
        // same `bind_check_statement`, so the env it sees is identical.
        let stride = (body.len() as f64).sqrt().ceil().max(1.0) as usize;
        // Exact `begin`/`rescue` replay makes a statement containing a
        // large real begin expensive to REPLAY, and `check_env_at` replays
        // the statements since the last checkpoint once per interior use
        // site. Put a checkpoint after any top-level statement holding a
        // large enough begin — including one nested under an `if` — so a
        // later site does not repay that subtree for every query. The
        // checkpoint is only the canonical env the same replay would
        // produce, so this changes memory/time, never semantics. The byte
        // floor keeps a flat file of tiny `begin`s from becoming one env
        // clone per statement; a begin large enough to cross it is the one
        // whose positional replay can dominate (rigor-rs#965 review).
        const EXPENSIVE_BEGIN_BYTES: usize = 512;
        let mut expensive_begins: Vec<rigor_parse::Span> = ast
            .iter()
            .filter_map(|(_, n)| match n {
                Node::BeginRescue { span, clauses, .. }
                    if !clauses.is_empty()
                        && span.1.saturating_sub(span.0) >= EXPENSIVE_BEGIN_BYTES =>
                {
                    Some(*span)
                }
                _ => None,
            })
            .collect();
        expensive_begins.sort_unstable();
        let holds_expensive_begin = |span: rigor_parse::Span| {
            let i = expensive_begins.partition_point(|b| b.0 < span.0);
            expensive_begins[i..]
                .iter()
                .take_while(|b| b.0 < span.1)
                .any(|b| b.1 <= span.1)
        };
        let mut boundaries = Vec::new();
        let mut boundary_stmts = Vec::with_capacity(body.len());
        let designator_rebinds = self.discarded_rescue_designator_rebinds(ast, &body);
        let effects = FlowEffects::new(rebinds, mutations, designator_rebinds);
        for (i, &stmt) in body.iter().enumerate() {
            if record {
                boundary_stmts.push((stmt, ast.get(stmt).span()));
                if i % stride == 0 && boundaries.last().is_none_or(|(at, _)| *at != i) {
                    boundaries.push((i, env.clone()));
                }
            }
            // The last top-level statement has no later use site to serve,
            // and the end-of-file env doubles as the flat fallback for
            // class/def bodies; keeping its pre-floor binding preserves that
            // fallback (the floor still lands at every use site through the
            // boundary replay).
            let floor_after = i + 1 < body.len();
            self.bind_check_statement(ast, stmt, &mut env, &effects, &indexed, &dead, interner, floor_after);
            if record
                && i + 1 < body.len()
                && holds_expensive_begin(ast.get(stmt).span())
                && boundaries.last().is_none_or(|(at, _)| *at != i + 1)
            {
                boundaries.push((i + 1, env.clone()));
            }
        }
        // rigor-rs#492 — a heredoc interpolation body lies outside its
        // statement's span, so `check_env_at`'s containment lookup cannot
        // find its statement. Chain every node that escapes its own
        // parent's span back to its boundary statement, so the site can
        // replay to the statement's entry env and descend the recorded
        // links (a Barrier link takes the closure's entry env, exactly as
        // `entry_children` does).
        let mut escaped = Vec::new();
        if record {
            for (i, &(stmt, span)) in boundary_stmts.iter().enumerate() {
                let mut chain = vec![stmt];
                collect_escaped(ast, stmt, span, i, &mut chain, &mut escaped);
            }
        }
        let record_guards = self.collect_record_guards(ast, &indexed);
        // ADR-0047 S8/S10: one evaluator walk serves both loop-carried and
        // exception-carried reads. Each census walks the file once either
        // way, so a file with neither construct never pays for evaluation.
        let loop_scopes = if crate::evaluator::LOOP_CONSUMERS_SWITCH_DEFAULT
            || crate::evaluator::EXCEPTION_CONSUMERS_SWITCH_DEFAULT
        {
            let census = loop_census(ast);
            let exceptions = if crate::evaluator::EXCEPTION_CONSUMERS_SWITCH_DEFAULT {
                let mutation_writes: Vec<(rigor_parse::Span, String)> = effects.mutations
                    .iter()
                    .map(|(span, name, ..)| (*span, name.clone()))
                    .collect();
                let sigilled_writes = self.sigilled_writes(ast);
                exception_census(
                    ast,
                    &effects.rebinds,
                    &mutation_writes,
                    sigilled_writes.as_slice(),
                    &census.closure_spans,
                )
            } else {
                ExceptionCensus {
                    names: HashSet::new(),
                    spans: Vec::new(),
                    barriers: Vec::new(),
                }
            };
            let use_loops =
                crate::evaluator::LOOP_CONSUMERS_SWITCH_DEFAULT && census.has_loops;
            // S11a (#1149): even a file with neither a loop nor an exception
            // needs the evaluator table when an indexed `||=` record exists,
            // because the branch join owns the record's union (rigor-rs#1032).
            // `consumer_evaluation` is memoized and already built for S6's
            // readers, so this adds no second walk.
            let indexed_roots: HashSet<String> = if crate::evaluator::INDEXED_NARROWING_SWITCH_DEFAULT
            {
                indexed
                    .slot_writes
                    .iter()
                    .map(|w| w.name.clone())
                    .collect()
            } else {
                HashSet::new()
            };
            let use_indexed = !indexed_roots.is_empty();
            // S11b (#1150): a file whose code touches the frame-local
            // specials — a `=~` match edge, a `when /re/` clause, a
            // `MatchWriteNode` carrier, a `$_`/`$~`-family write, or a
            // `gets`-family reader — needs the evaluator table even with
            // no loop, exception or indexed write, because the legacy
            // replay's own last-line and match handling is
            // reachability-blind (the `if true; else; gets; end` family).
            let use_specials = crate::evaluator::MATCH_FRAME_SWITCH_DEFAULT
                && special_globals_census(ast);
            // A retrying begin inside a literal closure still needs the
            // closure-interior decline overlay even though the exception
            // census correctly excludes the construct from the top-level
            // Scope splice.
            let closure_retry = retrying_spans.iter().any(|&retry| {
                census
                    .closure_spans
                    .iter()
                    .any(|&(s, e)| s < retry.0 && retry.1 <= e)
            });
            let use_exceptions = crate::evaluator::EXCEPTION_CONSUMERS_SWITCH_DEFAULT
                && (!exceptions.spans.is_empty() || closure_retry);
            // S11c (#1151): a file whose code mutates a local collection
            // needs the evaluator table even with no loop, exception,
            // indexed write or special — the content-joined carrier lives
            // on Scope, and the legacy def-body / straight-line replay
            // mints a bare nominal (rigor-rs#781).
            //
            // The one exclusion is a retrying `begin`: the evaluator's
            // retry re-walk (`eval_retried_begin`, the reference's
            // B2.1 two-pass design) re-descends a nesting level's inner
            // begins once per edge-moving pass, and a retry arm that
            // binds a name the entry lacks moves its edge EVERY level —
            // 2^depth work with no walk budget (the coll walker's
            // `BEGIN_WALK_BUDGET` machinery does not exist in the
            // evaluator). The reference has the same property: the
            // 40-level fresh-arm file of
            // `coll_nested_retry_walk_budget_declines` times the oracle
            // out at 90 s+, so such files stay with the legacy walker
            // exactly as on master.
            // Conservative on purpose — a retrying begin anywhere in the
            // file withholds the table even where the evaluator could
            // have managed (identical arms never move the edge; the
            // oracle finishes that 30-level file in 0.56 s), because a
            // static census cannot tell an edge-moving arm from a
            // still one.
            let (mutation_names, mutation_names_by_def) =
                if (crate::evaluator::MUTATION_CONTENT_SWITCH_DEFAULT
                    || crate::evaluator::ELEMENT_READ_SWITCH_DEFAULT
                    || crate::evaluator::ALIAS_FLOOR_SWITCH_DEFAULT)
                    && retrying_spans.is_empty()
                {
                    mutation_content_census(ast)
                } else {
                    (HashSet::new(), std::collections::HashMap::new())
                };
            let floor_names_by_def = {
                let defs = crate::method_body_spans(ast);
                let mut map: std::collections::HashMap<
                    rigor_parse::Span,
                    HashSet<String>,
                > = std::collections::HashMap::new();
                if !defs.is_empty() {
                    let def_of = |span: rigor_parse::Span| {
                        defs.iter()
                            .filter(|d| d.0 <= span.0 && span.1 <= d.1)
                            .min_by_key(|d| d.1 - d.0)
                            .copied()
                    };
                    for (span, locals) in ast.yield_spans() {
                        if let Some(def) = def_of(*span) {
                            map.entry(def).or_default().extend(locals.iter().cloned());
                        }
                    }
                    for (span, name) in
                        crate::flow_writes::direct_argument_floor_writes(ast, self.source)
                    {
                        if let Some(def) = def_of(span) {
                            map.entry(def).or_default().insert(name);
                        }
                    }
                    for (_, n) in ast.iter() {
                        let Node::Call { span, .. } = n else {
                            continue;
                        };
                        let names = crate::flow_writes::opaque_receiver_locals(ast, n);
                        if !names.is_empty() {
                            if let Some(def) = def_of(*span) {
                                map.entry(def).or_default().extend(names);
                            }
                        }
                    }
                    loop {
                        let mut updates: Vec<(rigor_parse::Span, String)> = Vec::new();
                        for (_, n) in ast.iter() {
                            let Node::LocalVariableWrite { name, value, span, .. } = n else {
                                continue;
                            };
                            let Some(def) = def_of(*span) else {
                                continue;
                            };
                            let Some(set) = map.get(&def) else {
                                continue;
                            };
                            if set.contains(name) {
                                continue;
                            }
                            if crate::evaluator::local_read_names_in(ast, *value)
                                .iter()
                                .any(|read| set.contains(read))
                            {
                                updates.push((def, name.clone()));
                            }
                        }
                        if updates.is_empty() {
                            break;
                        }
                        for (def, name) in updates {
                            map.entry(def).or_default().insert(name);
                        }
                    }
                }
                map
            };
            let use_mutations = !mutation_names.is_empty();
            let binder_names = if crate::evaluator::SCOPE_BINDERS_SWITCH_DEFAULT {
                scope_binder_names(ast, &effects)
            } else {
                HashSet::new()
            };
            let binder_mutation_names: HashSet<String> = if
                crate::evaluator::SCOPE_BINDERS_SWITCH_DEFAULT
            {
                effects.mutations.iter().map(|(_, name, _, _)| name.clone()).collect()
            } else {
                HashSet::new()
            };
            let use_binders = !binder_names.is_empty();
            // S12 (#1154): def bodies and literal closures need the
            // evaluator table even with no loop/exception/indexed/special/
            // mutation gate — #688's method-body locals and #190's block
            // params live only there.
            let use_defs = crate::evaluator::BLOCK_CLOSURES_SWITCH_DEFAULT
                && retrying_spans.is_empty()
                && !crate::method_body_spans(ast).is_empty();
            let use_closures = crate::evaluator::BLOCK_CLOSURES_SWITCH_DEFAULT
                && retrying_spans.is_empty()
                && !census.closure_spans.is_empty();
            if use_loops
                || use_exceptions
                || use_indexed
                || use_specials
                || use_mutations
                || use_binders
                || use_defs
                || use_closures
            {
                let evaluation = self.consumer_evaluation(ast, interner);
                let mut spans: Vec<(rigor_parse::Span, NodeId)> = evaluation
                    .table
                    .iter()
                    .map(|(id, _)| (ast.get(id).span(), id))
                    .collect();
                // The table is a HashMap: equal-start spans must be ordered by
                // containment depth, not left to hash iteration. Both
                // `scope_at` and `scope_inside_closure` scan backward and take
                // the first hit, so the INNERMOST entry (larger start, then
                // smaller end, then later pre-order id) must come last. Without
                // the tie-break an `if` and its single-statement body share a
                // start offset and the query flips between the pre-guard and
                // narrowed scopes across processes.
                spans.sort_by_key(|(span, id)| (span.0, std::cmp::Reverse(span.1), *id));
                // S11c: the mutation names join the splice ONLY when no
                // legacy gate already turned the table on for this file.
                // Where loops, exceptions, indexed writes or specials own
                // the splice, master already serves its own names there,
                // and adding the mutation names would change what those
                // sites read (the #357 rescue-modifier row regressed
                // exactly so). The mutation-content rows the slice closes
                // are files the legacy gates never turned the table on
                // (#781's def bodies, #506, #339).
                let mut names = if use_loops {
                    census.carried
                } else {
                    HashSet::new()
                };
                if use_closures {
                    names.extend(census.closure_written.iter().cloned());
                }
                let mut served_mutations = HashSet::new();
                let mut mutations_by_def = std::collections::HashMap::new();
                if !(use_loops || use_exceptions || use_indexed || use_specials) {
                    served_mutations = mutation_names.clone();
                    mutations_by_def = mutation_names_by_def.clone();
                    names.extend(mutation_names);
                }
                // A held local (closure capture / container element / frame
                // call) must not be served from the evaluator's pre-floor
                // binding when the legacy env has floored it.
                let mut held_names: HashSet<String> = HashSet::new();
                let has_shape_mutation = !indexed.alias_mutations.is_empty()
                    || !indexed.held_mutations.is_empty()
                    || !indexed.slot_mutations.is_empty()
                    || !indexed.element_reads.is_empty()
                    || ast.iter().any(|(_, n)| {
                        matches!(n, Node::IndexWrite { .. } | Node::AttrWrite { .. })
                    });
                if has_shape_mutation {
                    for (_, held) in &indexed.held_locals {
                        held_names.extend(held.iter().cloned());
                    }
                }
                for span in &indexed.held_all_spans {
                    for (_, n) in ast.iter() {
                        let nspan = n.span();
                        if span.0 <= nspan.0 && nspan.1 <= span.1 {
                            match n {
                                Node::LocalVariableRead { name, .. }
                                | Node::LocalVariableWrite { name, .. } => {
                                    held_names.insert(name.clone());
                                    names.insert(name.clone());
                                }
                                _ => {}
                            }
                        }
                    }
                }

                let loop_spans: Vec<rigor_parse::Span> = ast
                    .iter()
                    .filter_map(|(_, node)| node.loop_region_span())
                    .collect();
                let exited_locals = evaluation.exited_locals.clone();
                Some(LoopScopes {
                    evaluation,
                    spans,
                    exited_locals,
                    names,
                    held_names,
                    mutation_names: served_mutations,
                    mutation_names_by_def: mutations_by_def,
                    floor_names_by_def,
                    exception_names: if use_exceptions {
                        exceptions.names
                    } else {
                        HashSet::new()
                    },
                    exception_spans: if use_exceptions {
                        exceptions.spans
                    } else {
                        Vec::new()
                    },
                    exception_barriers: if use_exceptions {
                        exceptions.barriers
                    } else {
                        Vec::new()
                    },
                    indexed_roots,
                    binder_names,
                    binder_mutation_names,
                    specials: use_specials,
                    closure_written: census.closure_written,
                    def_written_globals: census.def_written_globals,
                    closure_spans: census.closure_spans,
                    loop_spans,
                })
            } else {
                None
            }
        } else {
            None
        };
        // The evaluator owns rescue liveness once it has run. Its walk may
        // itself have consulted the legacy dead scan recursively, so patch
        // the consumer-facing copy after the fact rather than making
        // `dead_positions` depend on the evaluation it helps type.
        if let Some(scopes) = loop_scopes.as_ref() {
            dead = std::rc::Rc::new(
                dead.with_evaluator_rescue_live(&scopes.evaluation.rescue_live),
            );
        }
        let retry_derived_orders = retrying_spans
            .iter()
            .map(|&span| (span, collect_retry_derived_orders(ast, &effects, &indexed, span)))
            .collect();
        CheckFlow {
            env,
            boundaries,
            boundary_stmts,
            boundary_stride: stride,
            effects,
            closure_mutations: closure_muts,
            escaped,
            indexed,
            dead,
            loops: self.collect_loop_edges(ast),
            ifs: self.collect_if_edges(ast),
            record_guards,
            retrying_spans,
            retry_derived_orders,
            reader_spans,
            loop_scopes,
        }
    }

    /// Plain local assignments that are themselves exception designators
    /// (single-expression parentheses lower to the assignment). The reference
    /// keeps `sub_eval(exception, scope).first`, not the resulting scope.
    /// This slice handles statement and `if`-arm begins, not a begin nested
    /// in another rescue's protected body, where the outer `ClauseWidening`
    /// can still count the designator as a protected-body write.
    fn discarded_rescue_designator_rebinds(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
    ) -> std::collections::HashSet<rigor_parse::Span> {
        let mut discarded = std::collections::HashSet::new();
        let mut stack = body.to_vec();
        while let Some(id) = stack.pop() {
            match ast.get(id) {
                Node::If { then_body, else_body, .. } => {
                    stack.extend(then_body);
                    stack.extend(else_body);
                }
                Node::Statements { body, kind: StatementsKind::Sequence, .. } => stack.extend(body),
                Node::BeginRescue { body, .. } if ast.is_else_carrier(id) => stack.extend(body),
                Node::BeginRescue { clauses, .. } => {
                    // `ClauseWidening` walks children, not source spans, so a
                    // heredoc interpolation that sits after `end` still counts
                    // as a write of the construct. Span containment missed
                    // those and restoring the pre-begin pin was an FP.
                    let skip: std::collections::HashSet<_> =
                        clauses.iter().flat_map(|c| c.exceptions.iter().copied()).collect();
                    let written = Self::construct_local_writes(ast, id, &skip);
                    for &ex in clauses.iter().flat_map(|c| &c.exceptions) {
                        let Node::LocalVariableWrite { name, span, .. } = ast.get(ex) else {
                            continue;
                        };
                        if !written.contains(name) {
                            discarded.insert(*span);
                        }
                    }
                }
                _ => {}
            }
        }
        discarded
    }

    /// Local names a `begin` construct writes, walking structural children so
    /// a heredoc interpolation that escapes the node's source span still
    /// counts. `skip` is the rescue exception-list (the discarded designator
    /// assignments themselves). Nested `def`/`class`/`module` bodies are
    /// another scope, matching `ClauseWidening`.
    fn construct_local_writes(
        ast: &LoweredAst,
        root: NodeId,
        skip: &std::collections::HashSet<NodeId>,
    ) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        let mut stack = Vec::new();
        node_child_ids(ast.get(root), &mut stack);
        while let Some(id) = stack.pop() {
            match ast.get(id) {
                Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                    continue;
                }
                Node::LocalVariableWrite { name, .. } if !skip.contains(&id) => {
                    names.insert(name.clone());
                }
                Node::LocalVariableOpWrite { name, .. } => {
                    names.insert(name.clone());
                }
                Node::MultiWrite { targets, .. } => {
                    names.extend(targets.bound_names().into_iter().map(|(n, _)| n));
                }
                Node::UnmodeledWrite { names: writes, .. } => {
                    names.extend(writes.iter().cloned());
                }
                _ => {}
            }
            node_child_ids(ast.get(id), &mut stack);
        }
        names
    }

    /// [`CheckFlow::loops`]: every `while`/`until` loop with a predicate
    /// local, its body hull, its innermost `def`, and per local the first
    /// write after the loop (a later binding the overlay must not cover).
    fn collect_loop_edges(&self, ast: &LoweredAst) -> Vec<LoopEdges> {
        let scopes = EdgeScopes::new(ast);
        let mut out = Vec::new();
        for (id, n) in ast.iter() {
            let Node::Loop { span, .. } = n else { continue };
            let span = *span;
            let names = self.loop_predicate_locals(ast, id);
            if names.is_empty() {
                continue;
            }
            let locals = names
                .into_iter()
                .map(|name| {
                    let next = scopes.next_write(&name, span.1);
                    (name, next)
                })
                .collect();
            let def = scopes.defs.innermost_span(span);
            let closure = scopes.closures.innermost_span(span);
            out.push(LoopEdges {
                id,
                span,
                body: Self::loop_body_hull(ast, id),
                def,
                closure,
                locals,
            });
        }
        out
    }

    /// [`CheckFlow::ifs`]: every `if`/`unless` whose predicate reads a
    /// local, each arm's hull, its innermost `def`, and per local the first
    /// write after the `if` (a later binding the overlay must not cover).
    fn collect_if_edges(&self, ast: &LoweredAst) -> Vec<IfEdges> {
        let scopes = EdgeScopes::new(ast);
        let mut out = Vec::new();
        for (_id, n) in ast.iter() {
            let Node::If { predicate, span, then_body, else_body, is_unless, .. } = n else {
                continue;
            };
            let (predicate, span, is_unless) = (*predicate, *span, *is_unless);
            let names: Vec<String> = self
                .subjects_within(ast, predicate)
                .into_iter()
                .filter_map(|(s, _)| match s {
                    crate::loop_edges::Subject::Local(n) => Some(n),
                    _ => None,
                })
                .collect();
            if names.is_empty() {
                continue;
            }
            let locals = names
                .into_iter()
                .map(|name| {
                    let next = scopes.next_write(&name, span.1);
                    (name, next)
                })
                .collect();
            let def = scopes.defs.innermost_span(span);
            let closure = scopes.closures.innermost_span(span);
            out.push(IfEdges {
                predicate,
                span,
                then_hull: crate::dead::body_hull(ast, then_body),
                else_hull: crate::dead::body_hull(ast, else_body),
                is_unless,
                def,
                closure,
                locals,
            });
        }
        out
    }

    /// [`Typer::loop_edge_overlay`] for `if`/`unless` statements
    /// (rigor-rs#451): a site AFTER an `if` whose predicate narrows a local
    /// reads the join of the arms' edge types (`if h.empty?; end; h.frob`
    /// is reference-silent — `h` is `Dynamic` after, not `Array`), and a
    /// site INSIDE an arm reads that edge's narrowing. A decided
    /// predicate — `[1].empty?` — is the reference's folded `if` and
    /// narrows nothing.
    fn if_edge_overlay(
        &self,
        ast: &LoweredAst,
        flow: &CheckFlow,
        site: rigor_parse::Span,
        env: &mut Cow<'_, TypeEnv>,
        interner: &mut Interner,
    ) {
        for i in &flow.ifs {

            let outside = |c: Option<rigor_parse::Span>| {
                c.is_some_and(|c| !(c.0 <= site.0 && site.1 <= c.1))
            };
            if outside(i.def) || outside(i.closure) {
                continue;
            }
            let edge_in_arm = if i.then_hull.is_some_and(|b| b.0 <= site.0 && site.1 <= b.1) {
                Some(!i.is_unless)
            } else if i.else_hull.is_some_and(|b| b.0 <= site.0 && site.1 <= b.1) {
                Some(i.is_unless)
            } else {
                None
            };
            let after = edge_in_arm.is_none() && site.0 >= i.span.1;
            if edge_in_arm.is_none() && !after {
                continue;
            }
            for (name, next) in &i.locals {
                if next.is_some_and(|w| w < site.0) {
                    continue;
                }
                let Some(&ty) = env.get(name.as_str()) else { continue };
                if matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                    continue;
                }
                if self.known_polarity(ast, env, i.predicate, interner).is_some() {
                    continue;
                }
                match edge_in_arm {
                    Some(edge) => {
                        let e = self.subject_edge(
                            ast,
                            i.predicate,
                            &crate::loop_edges::Subject::Local(name.clone()),
                            ty,
                            edge,
                            false,
                            interner,
                        );
                        if e != crate::loop_edges::Edge::Keep {
                            let u = interner.untyped();
                            env.to_mut().insert(Rc::from(name.as_str()), u);
                            drop_indexed_narrowings(env.to_mut(), name);
                        }
                    }
                    None => {
                        let t = self.subject_edge(ast, i.predicate, &crate::loop_edges::Subject::Local(name.clone()), ty, !i.is_unless, false, interner);
                        let f = self.subject_edge(ast, i.predicate, &crate::loop_edges::Subject::Local(name.clone()), ty, i.is_unless, false, interner);
                        use crate::loop_edges::Edge;
                        if t == Edge::Other || f == Edge::Other {
                            let u = interner.untyped();
                            env.to_mut().insert(Rc::from(name.as_str()), u);
                            drop_indexed_narrowings(env.to_mut(), name);
                        }
                    }
                }
            }
        }
    }

    /// Upstream #1359 (`eval_loop`'s `loop_pass_entry` /
    /// `narrow_loop_exit_edge`): a site inside a `while`/`until` body reads
    /// the predicate's loop-entry edge, and a site after the loop reads the
    /// exit edge over the joined scope. No engine here models either edge,
    /// so a predicate local whose edge the reference does not leave
    /// unchanged ([`Typer::loop_edge_keeps`]) is widened at the site — the
    /// decline side. A site after the loop is covered until the local's next
    /// write; a loop inside a `def` or a block / `->` body the site is not in
    /// narrows a different scope.
    fn loop_edge_overlay(
        &self,
        ast: &LoweredAst,
        flow: &CheckFlow,
        site: rigor_parse::Span,
        env: &mut Cow<'_, TypeEnv>,
        interner: &mut Interner,
    ) {
        for l in &flow.loops {
            let outside = |c: Option<rigor_parse::Span>| {
                c.is_some_and(|c| !(c.0 <= site.0 && site.1 <= c.1))
            };
            if outside(l.def) || outside(l.closure) {
                continue;
            }
            let side = if l.body.is_some_and(|b| b.0 <= site.0 && site.1 <= b.1) {
                crate::loop_edges::LoopSide::Body
            } else if site.0 >= l.span.1 {
                crate::loop_edges::LoopSide::Exit
            } else {
                continue;
            };
            for (name, next) in &l.locals {
                if side == crate::loop_edges::LoopSide::Exit && next.is_some_and(|w| w < site.0) {
                    continue;
                }
                let Some(&ty) = env.get(name.as_str()) else { continue };
                if matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                    continue;
                }
                if !self.loop_edge_keeps(ast, l.id, name, ty, side, interner) {
                    let u = interner.untyped();
                    let env = env.to_mut();
                    env.insert(Rc::from(name.as_str()), u);
                    drop_indexed_narrowings(env, name);
                }
            }
        }
    }

    /// The env a use site at `site` was entered from: the pre-statement
    /// boundary env, replayed in evaluation order through the effects that
    /// run before the site. An operand earlier than a same-statement
    /// mutation or rebind therefore still types from the binding it saw —
    /// the reference's `argument_scope` / per-node scope index
    /// (`OperandWalk`, rigor-rs#136) — while a LATER operand still sees the
    /// effect, exactly as the flat env already produced.
    ///
    /// Sites inside a literal block body or lambda read the env at the
    /// closure with the body's own effects applied conservatively
    /// ([`Self::closure_entry`], issue #473). Sites inside a `def`, `class`
    /// or `module` body get the flat env, and so does a site with no
    /// recorded effect at or after its statement — the replayed env is then
    /// byte-identical to the flat one.
    /// [`Self::check_env_at`] plus the ADR-0047 S8 loop-consumer splice:
    /// a loop-carried local/ivar at a non-closure site reads the evaluator's
    /// converged scope rather than the replay's loop overlays. Everything
    /// else — non-carried names, closure interiors, positions the evaluator
    /// never reached — keeps the legacy answer bit-for-bit.
    pub fn check_env_at<'f>(
        &self,
        ast: &LoweredAst,
        flow: &'f CheckFlow,
        site: rigor_parse::Span,
        interner: &mut Interner,
    ) -> Cow<'f, TypeEnv> {
        let base = self.check_env_at_legacy(ast, flow, site, interner);
        let Some(loop_scopes) = flow.loop_scopes.as_ref() else {
            return base;
        };
        // A non-`Kernel#loop` closure interior. S12 enters the body and
        // records an entry scope; splice those locals when the switch is
        // on. The pre-S12 path keeps the legacy closure replay (plus the
        // retry-in-closure mutation overlay).
        if let Some(&(closure_start, closure_end)) = loop_scopes
            .closure_spans
            .iter()
            .find(|&&(s, e)| s < site.0 && site.1 <= e)
        {
            if crate::evaluator::BLOCK_CLOSURES_SWITCH_DEFAULT {
                if let Some(scope) =
                    loop_scopes.scope_inside_closure(site, (closure_start, closure_end))
                {
                    let mut env = base.into_owned();
                    for (name, ty) in scope.local_entries() {
                        if scope.local_declined(&name) {
                            continue;
                        }
                        env.insert(std::rc::Rc::from(name.as_str()), ty);
                    }
                    let untyped = interner.untyped();
                    for &retry_span in &flow.retrying_spans {
                        let inside_closure =
                            closure_start < retry_span.0 && retry_span.1 <= closure_end;
                        let reached = (retry_span.0 <= site.0 && site.1 <= retry_span.1)
                            || retry_span.1 <= site.0;
                        if !inside_closure || !reached {
                            continue;
                        }
                        for (write_span, name, ..) in &flow.effects.mutations {
                            if retry_span.0 <= write_span.0 && write_span.1 <= retry_span.1 {
                                env.insert(std::rc::Rc::from(name.as_str()), untyped);
                                drop_indexed_narrowings(&mut env, name);
                            }
                        }
                    }
                    return Cow::Owned(env);
                }
            }
            let mut env = base.into_owned();
            let untyped = interner.untyped();
            for &retry_span in &flow.retrying_spans {
                let inside_closure = closure_start < retry_span.0 && retry_span.1 <= closure_end;
                let reached = (retry_span.0 <= site.0 && site.1 <= retry_span.1)
                    || retry_span.1 <= site.0;
                if !inside_closure || !reached {
                    continue;
                }
                for (write_span, name, ..) in &flow.effects.mutations {
                    if retry_span.0 <= write_span.0 && write_span.1 <= retry_span.1 {
                        env.insert(std::rc::Rc::from(name.as_str()), untyped);
                        drop_indexed_narrowings(&mut env, name);
                    }
                }
            }
            return Cow::Owned(env);
        }
        let Some((scope, _)) = loop_scopes.scope_at(site) else {
            return base;
        };
        let untyped = interner.untyped();
        let mut env = base.into_owned();
        let mut touched: Vec<&str> = Vec::new();
        for name in &loop_scopes.names {
            // Same `GlobalWriterReach` gap as the exception splice below:
            // a loop-carried global a `def` writes can change across a call
            // after the loop, so the converged Scope binding is not exact
            // evidence there.
            if name.starts_with('$') && loop_scopes.def_written_globals.contains(name) {
                continue;
            }
            let (binding, declined) = if name.starts_with("@@") {
                (scope.cvar(name), false)
            } else if name.starts_with('@') {
                (scope.ivar(name), false)
            } else if name.starts_with('$') {
                (scope.global(name), false)
            } else {
                (scope.local(name), scope.local_declined(name))
            };
            // S11c (#1151): a mutation-content name is served only when its
            // evaluator binding carries content evidence. A bare nominal
            // can be the port's call-typed mint of a seed the reference
            // declines (`Kernel#Array(<untyped>)`), and serving it here
            // would unmask that pre-existing typing divergence as a fresh
            // undefined-method; the site keeps the legacy env instead,
            // exactly as on master.
            if loop_scopes.mutation_names.contains(name)
                && (declined
                    || binding.is_none_or(|ty| {
                        !crate::Typer::content_evidenced(interner, ty)
                    }))
            {
                continue;
            }
            // A poisoned local declines rather than trust either answer: the
            // evaluator cannot vouch for the binding, and the replay's loop
            // overlays are exactly what this switch retires. The one exception
            // mirrors the S6 reader discipline (`trust_constant_in_declined_scope`):
            // an immutable scalar constant is narrowing-invariant — narrowing
            // never rebinds the local, mutation cannot rewrite it in place, and
            // no supported or unsupported edge refines `1` into anything but
            // `1` or a dead edge — so the poison (almost always an opaque loop
            // predicate that merely reads the local) is not evidence against it.
            let ty = if declined {
                match binding {
                    Some(ty) if immutable_scalar_constant(interner, ty) => Some(ty),
                    // A poisoned binding is the evaluator saying it cannot
                    // vouch — there is no evaluator evidence to read. Where
                    // the replay still carries a PRECISE binding, that
                    // binding is the oracle-verified legacy narrowing
                    // walkers' answer, and dropping it to untyped is a pure
                    // coverage loss against master (`while y.eql?(1)` — an
                    // opaque, catalogue-exterior predicate — poisons the
                    // locals it merely reads, although both edges unchanged
                    // IS the reference's exact answer there). Keeping it can
                    // never be worse than master; where the legacy overlay
                    // was genuinely corrupt the row simply stays open for
                    // the narrowing-catalogue slices. Only a declined or
                    // absent legacy binding falls to untyped.
                    _ => match env.get(name.as_str()).copied() {
                        Some(legacy)
                            if !matches!(
                                interner.get(legacy),
                                Type::Dynamic(_) | Type::Top
                            ) =>
                        {
                            continue
                        }
                        _ => Some(untyped),
                    },
                }
            } else {
                binding
            };
            let Some(ty) = ty else { continue };
            if loop_scopes.held_names.contains(name)
                && env.get(name.as_str()).copied().is_some_and(|legacy| {
                    matches!(interner.get(legacy), Type::Dynamic(_) | Type::Top)
                })
            {
                continue;
            }
            if env.get(name.as_str()).copied() != Some(ty) {
                env.insert(std::rc::Rc::from(name.as_str()), ty);
                touched.push(name.as_str());
            }
        }
        // S13: make the Scope-produced values observable at check sites for
        // multi-target, compound-write and operand-threaded bindings. Keep
        // ordinary statement writes on the legacy replay unless one of these
        // constructs made their result part of the Scope binder contract.
        if crate::evaluator::SCOPE_BINDERS_SWITCH_DEFAULT {
            for name in &loop_scopes.binder_names {
                let (binding, declined) = if name.starts_with("@@") {
                    (scope.cvar(name), false)
                } else if name.starts_with('@') {
                    (scope.ivar(name), false)
                } else if name.starts_with('$') {
                    (scope.global(name), false)
                } else {
                    (scope.local(name), scope.local_declined(name))
                };
                if declined {
                    continue;
                }
                let Some(ty) = binding else { continue };
                if loop_scopes.binder_mutation_names.contains(name)
                    && !crate::Typer::content_evidenced(interner, ty)
                {
                    continue;
                }
                if env.get(name.as_str()).copied() != Some(ty) {
                    env.insert(std::rc::Rc::from(name.as_str()), ty);
                    touched.push(name.as_str());
                }
                // Local match-call facts on a Scope-served binder are
                // authoritative for the site too.
                let facts = scope.match_fact_entries_for(name);
                if !facts.is_empty() {
                    env.retain(|key, _| !crate::match_facts::is_fact_key_for(key, name));
                    for (fact, fact_ty) in facts {
                        env.insert(std::rc::Rc::from(fact.as_str()), fact_ty);
                    }
                }
            }
        }
        // S10: inside or downstream of a modeled exception construct, the
        // exception-carried names read the same Scope table. The decline
        // discipline is the loop splice's: a poisoned local has no evaluator
        // evidence, but a precise legacy binding may still be an
        // oracle-verified narrowing answer, so only absent/dynamic legacy
        // falls to untyped. Sigilled names have no per-local poison bit yet;
        // their modeled writes and mutations update the binding itself.
        let exception_site = exception_site_reaches(
            &loop_scopes.exception_spans,
            &loop_scopes.exception_barriers,
            site,
        );
        if exception_site {
            let retry_derived_declines = retry_derived_declines(flow, site);
            for name in &loop_scopes.exception_names {
                if retry_derived_declines.contains(name) {
                    if env.get(name.as_str()).copied() != Some(untyped) {
                        env.insert(std::rc::Rc::from(name.as_str()), untyped);
                        touched.push(name.as_str());
                    }
                    drop_indexed_narrowings(&mut env, name);
                    continue;
                }
                // `GlobalWriterReach` is still outside the evaluator. A
                // global any `def` writes can change across a later call, so
                // the joined exception Scope is not evidence for it; keep
                // the legacy env rather than revive the pre-call union.
                if name.starts_with('$') && loop_scopes.def_written_globals.contains(name) {
                    continue;
                }
                // S12 write-back owns a closure-written exception name when
                // the switch is on; the pre-S12 path still declines it so
                // the stale replay cannot revive once the retry table is gone.
                if loop_scopes.closure_written.contains(name)
                    && !crate::evaluator::BLOCK_CLOSURES_SWITCH_DEFAULT
                {
                    if env.get(name.as_str()).copied() != Some(untyped) {
                        env.insert(std::rc::Rc::from(name.as_str()), untyped);
                        touched.push(name.as_str());
                    }
                    drop_indexed_narrowings(&mut env, name);
                    continue;
                }
                // Exception re-evaluation can rebind or mutate the receiver
                // after the replay learned an `x[key]` fact. The Scope table
                // carries the root binding but not the indexed side table
                // (S11). Only a RETRYING construct invalidates the record
                // wholesale: a plain rescue/ensure arm is one joined edge,
                // and the reference keeps the arm's re-recorded slot there.
                let retry_writes_name = flow.retrying_spans.iter().any(|&retry_span| {
                    flow.effects
                        .rebinds
                        .iter()
                        .any(|(span, write_name)| {
                            write_name == name
                                && retry_span.0 <= span.0
                                && span.1 <= retry_span.1
                        })
                        || flow.effects.mutations.iter().any(|(span, write_name, ..)| {
                            write_name == name
                                && retry_span.0 <= span.0
                                && span.1 <= retry_span.1
                        })
                });
                // An element-path mutation (`d[0] << 2`) does not rebind the
                // root on one straight-line pass — the reference keeps even a
                // declining element rebuild's binding there. Under `retry`
                // the same element is re-entered after the mutation, so the
                // pre-edge tuple element is no longer a stable answer at all:
                // decline the root rather than witness on its first-pass
                // shape (`d = [c]; d[0].nope; …; d[0] << 2; retry`).
                let retry_part_mutates_name = flow.retrying_spans.iter().any(|&retry_span| {
                    flow.indexed.alias_mutations.iter().any(|mutation| {
                        mutation.part_only
                            && mutation.name == *name
                            && retry_span.0 <= mutation.span.0
                            && mutation.span.1 <= retry_span.1
                    })
                });
                if retry_writes_name || retry_part_mutates_name {
                    drop_indexed_narrowings(&mut env, name);
                }
                if retry_part_mutates_name {
                    if env.get(name.as_str()).copied() != Some(untyped) {
                        env.insert(std::rc::Rc::from(name.as_str()), untyped);
                        touched.push(name.as_str());
                    }
                    continue;
                }
                let (binding, declined) = if name.starts_with("@@") {
                    (scope.cvar(name), false)
                } else if name.starts_with('@') {
                    (scope.ivar(name), false)
                } else if name.starts_with('$') {
                    (scope.global(name), false)
                } else {
                    (scope.local(name), scope.local_declined(name))
                };
                let ty = if declined {
                    match binding {
                        Some(ty) if immutable_scalar_constant(interner, ty) => Some(ty),
                        // A retrying construct is exactly where the legacy
                        // replay's precise answer is the stale pre-edge one:
                        // the decline table that used to suppress it is gone,
                        // so the evaluator's decline wins over the replay.
                        _ if !retry_writes_name => match env.get(name.as_str()).copied() {
                            Some(legacy)
                                if !matches!(
                                    interner.get(legacy),
                                    Type::Dynamic(_) | Type::Top
                                ) =>
                            {
                                continue
                            }
                            _ => Some(untyped),
                        },
                        _ => Some(untyped),
                    }
                } else {
                    binding
                };
                let Some(ty) = ty else { continue };
                if env.get(name.as_str()).copied() != Some(ty) {
                    env.insert(std::rc::Rc::from(name.as_str()), ty);
                    touched.push(name.as_str());
                }
            }
        }
        // S11a (#1149): the evaluator's `Scope#indexed_narrowings` replaces
        // the legacy flat-env `\u{1f}` records for every root it modeled. The
        // drop first is the switch's other half: a legacy record the Scope
        // join intersected away (a rebind in one arm, a terminating `ensure`)
        // must not survive, and a record the arms union (`"x" | "y"`) is
        // re-materialized from the joined table rather than the replay's
        // last-writer answer (rigor-rs#1032). Closure interiors returned
        // above, so a captured write the evaluator does not model keeps the
        // legacy evidence.
        if !loop_scopes.indexed_roots.is_empty() {
            let roots: Vec<&str> = loop_scopes
                .indexed_roots
                .iter()
                .map(String::as_str)
                .collect();
            drop_indexed_narrowings_for(&mut env, &roots);
            for name in &loop_scopes.indexed_roots {
                scope.materialize_indexed_narrowings_for(name, &mut env);
            }
        }
        // S11b (#1150): the evaluator's frame-local specials — `$_` and the
        // match-data globals (`$~`, `$&`, `` $` ``, `$'`, `$+`, `$1..$N`) —
        // replace the legacy replay's answer at every reached site. The
        // writers are the evaluator's match edges, `when` clauses and
        // `LastLine.predicate_scopes`; the forgets are the `MatchRebinding`
        // scans, reachability-aware where the replay is blind; the read
        // side is `RegexpFolding.fold_last_match` and the direct `$`-reads.
        // These slots are FRAME-LOCAL (a `def` body writes its own frame's
        // slot, never its caller's), so a name the site's scope does not
        // bind is authoritative: the replay's stale binding drops. `$!` /
        // `$@` / `$?` stay out — the S10 exception splice owns them where
        // exception constructs exist, and without one no rescue-entry
        // binding exists to serve.
        if loop_scopes.specials {
            for (name, ty) in scope.special_global_entries() {
                if env.get(name.as_str()).copied() != Some(ty) {
                    env.insert(std::rc::Rc::from(name.as_str()), ty);
                }
            }
            let stale: Vec<std::rc::Rc<str>> = env
                .keys()
                .filter(|name| {
                    (name.as_ref() == "$_" || crate::scope::is_match_data_global(name))
                        && scope.global(name).is_none()
                })
                .cloned()
                .collect();
            for name in stale {
                env.remove(&*name);
            }
            // The thread-local trio — `$!`, `$@`, `$?` — is served
            // INSERT-only, and only where the S10 exception splice is not
            // active: these are not frame-local (a `def` body's write IS
            // visible to its caller), so a name the evaluator's scope does
            // not bind keeps the replay's answer, and the exception splice
            // owns the exception-construct sites with its own decline
            // disciplines.
            if !exception_site {
                for (name, ty) in scope.error_info_global_entries() {
                    if env.get(name.as_str()).copied() != Some(ty) {
                        env.insert(std::rc::Rc::from(name.as_str()), ty);
                    }
                }
            }
        }
        // The splice is not a rebind event in the program — it is a better
        // answer for the same binding. Loop-only names keep the replay's
        // indexed-narrowing keys positional; retry-written exception names
        // drop theirs above until S11 ports the side table.
        let _ = touched;
        Cow::Owned(env)
    }

    fn check_env_at_legacy<'f>(
        &self,
        ast: &LoweredAst,
        flow: &'f CheckFlow,
        site: rigor_parse::Span,
        interner: &mut Interner,
    ) -> Cow<'f, TypeEnv> {
        let base: Cow<'f, TypeEnv> = 'env: {
            // The containing statement: `boundary_stmts` is in program
            // (span) order and top-level statements never overlap, so the
            // last one starting at or before the site is the only
            // candidate — a binary search, not the per-statement `find`
            // this used to run (rigor-rs#424).
            let k = flow
                .boundary_stmts
                .partition_point(|(_, s)| s.0 <= site.0);
            let (stmt_idx, mut chain) = match k
                .checked_sub(1)
                .and_then(|i| flow.boundary_stmts.get(i))
            {
                Some(&(_, stmt_span)) if stmt_span.0 <= site.0 && site.1 <= stmt_span.1 => {
                    (k - 1, None)
                }
                // rigor-rs#492 — the site may sit in a heredoc interpolation
                // body, which lies outside its statement's span entirely:
                // `escaped` chains it back to its statement.
                _ => match flow
                    .escaped
                    .iter()
                    .filter(|e| e.span.0 <= site.0 && site.1 <= e.span.1)
                    .min_by_key(|e| e.span.1 - e.span.0)
                {
                    Some(e) => (e.stmt_idx, Some(e.chain.as_slice())),
                    None => break 'env Cow::Borrowed(&flow.env),
                },
            };
            let (stmt, _stmt_span) = flow.boundary_stmts[stmt_idx];
            // The env before `stmt`: the checkpoint at or before its index
            // plus the same `bind_check_statement` replay the flat env ran
            // over the ≤ `boundary_stride` statements in between — the env
            // is byte-identical to the per-statement snapshot this
            // replaced (rigor-rs#424).
            let ci = flow
                .boundaries
                .partition_point(|&(i, _)| i <= stmt_idx)
                .saturating_sub(1);
            let (cp_idx, ref cp_env) = flow.boundaries[ci];
            let mut env = cp_env.clone();
            for &(s, _) in &flow.boundary_stmts[cp_idx..stmt_idx] {
                self.bind_check_statement(
                    ast, s, &mut env, &flow.effects, &flow.indexed, &flow.dead, interner, true,
                );
            }
            match chain.take() {
                Some(chain) => self.entry_descend_chain(ast, chain, site, &mut env, flow, interner),
                None => {
                    self.entry_descend(ast, stmt, site, true, false, &mut env, flow, interner)
                }
            }
            Cow::Owned(env)
        };
        // rigor-rs#368 — a site inside a folded-dead `if`/`unless` arm reads
        // the arm's ENTRY scope: the reference never evaluates the arm, and
        // `propagate` fills its nodes with the predicate's edge scope, whose
        // subject locals narrowed to `Bot` on the dead edge (`q = nil; if q;
        // q.w; end` is silent on the oracle). This also catches a dead-arm
        // site the boundary descent cannot reach (buried under a `Loop` /
        // `Case` — `apply_subtree_effects` is flat there).
        let mut base = base;
        self.loop_edge_overlay(ast, flow, site, &mut base, interner);
        self.if_edge_overlay(ast, flow, site, &mut base, interner);
        // rigor-rs#405 — a class guard's rebind drops the records rooted at
        // its local, on both edges and past the join.
        self.record_guard_overlay(&flow.record_guards, site, &mut base, interner);
        if let Some(subjects) = flow.dead.subjects_at(site) {
            let mut env = base.into_owned();
            for (name, op) in subjects {
                let cur = env
                    .get(name.as_str())
                    .copied()
                    .unwrap_or_else(|| interner.untyped());
                let narrowed = self.dead_subject_type(ast, cur, op, interner);
                env.insert(Rc::from(name.as_str()), narrowed);
            }
            return Cow::Owned(env);
        }
        base
    }

    /// [`check_env_at`] for a site inside a span-escaped node
    /// (rigor-rs#492): the recorded containment chain from its boundary
    /// statement to the escaped node, replayed in evaluation order. Each
    /// link descends through the same `flow_children` edges
    /// [`Self::entry_descend`] walks — earlier children still bind — and a
    /// `Barrier` link takes the closure's entry env. The containers the
    /// reference arm keeps flat (`If`, `Loop`, `Case`, `When`,
    /// `BeginRescue`, a non-sequence `Statements`) apply their subtree
    /// effects conservatively; `Definition`/`ClassDef`/`ModuleDef` take the
    /// flat env, exactly as `entry_descend` does.
    fn entry_descend_chain(
        &self,
        ast: &LoweredAst,
        chain: &[NodeId],
        site: rigor_parse::Span,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        interner: &mut Interner,
    ) {
        let mut uncond = true;
        let mut preserve_env = false;
        for (i, &id) in chain.iter().enumerate() {
            match ast.get(id) {
                Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                    *env = flow.env.clone();
                    return;
                }
                Node::Statements { kind, .. } if !matches!(kind, StatementsKind::Sequence) => {
                    self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
                    return;
                }
                Node::If { .. }
                | Node::Loop { .. }
                | Node::Case { .. }
                | Node::When { .. }
                | Node::BeginRescue { .. } => {
                    self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
                    if matches!(ast.get(id), Node::Loop { .. } | Node::Case { .. }) {
                        preserve_env = true;
                    }
                    if i + 1 < chain.len() {
                        continue;
                    }
                    return;
                }
                _ => {}
            }
            let Some(&next) = chain.get(i + 1) else {
                self.entry_descend(ast, id, site, uncond, preserve_env, env, flow, interner);
                return;
            };
            for (child, edge) in self.flow_children(ast.get(id)) {
                if child == next {
                    if edge == FlowEdge::Barrier {
                        if !preserve_env {
                            self.closure_entry(ast, id, site, env, flow, interner);
                        }
                        if matches!(ast.get(id), Node::Call { .. }) {
                            self.closure_descend(ast, id, site, env, flow, id);
                        }
                        return;
                    }
                    uncond = uncond && edge == FlowEdge::Uncond;
                    break;
                }
                if edge != FlowEdge::Barrier && ast.get(child).span().1 <= site.0 {
                    let floor_child = matches!(
                        ast.get(id),
                        Node::Program { .. }
                            | Node::Statements {
                                kind: StatementsKind::Sequence,
                                ..
                            }
                    );
                    self.bind_check_statement(
                        ast,
                        child,
                        env,
                        &flow.effects,
                        &flow.indexed,
                        &flow.dead,
                        interner,
                        floor_child,
                    );
                }
            }
        }
    }

    /// Replay `id`'s contained effects into `env` in evaluation order until
    /// the node holding `site` is reached. `uncond` says `id`'s own position
    /// evaluates unconditionally — a mutation on an all-unconditional path
    /// mints the widened nominal (the flat env's own answer for a
    /// same-statement mutator call); anything else widens `Dynamic`, the
    /// flat env's conservative decline for a conditional position.
    /// `preserve_env` says `env` already holds this position's flat scope —
    /// descent under a non-descending container (`loop`/`case`/`when`,
    /// `begin`'s else/ensure; rigor-rs#380) — so the barrier captures that
    /// would overwrite it with `flow.env` (the end-of-FILE env, which
    /// resurrects post-statement rebinds) are skipped.
    // too_many_arguments: the replay context (ast, flow, env, interner) is
    // threaded through each recursive step; bundling into a struct would
    // obscure the recursion.
    #[allow(clippy::too_many_arguments)]
    fn entry_descend(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        site: rigor_parse::Span,
        uncond: bool,
        preserve_env: bool,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        interner: &mut Interner,
    ) {
        if !Self::last_line_sequenced(ast.get(id)) {
            self.forget_last_line_reader(ast, id, env, interner);
        }
        match ast.get(id) {
            // `if` evaluates its predicate first, then ONE branch — the
            // sibling branch's writes never reach the site (upstream probe:
            // `if c; b.unshift("s"); else; b.first.upcase; end` still fires
            // on the pre-branch `b`). Sites inside the taken branch replay
            // its earlier statements conditionally.
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => {
                let (predicate, then_body, else_body, is_unless) = (
                    *predicate,
                    then_body.clone(),
                    else_body.clone(),
                    *is_unless,
                );
                let pspan = ast.get(predicate).span();
                if pspan.0 <= site.0 && site.1 <= pspan.1 {
                    self.entry_descend(ast, predicate, site, uncond, preserve_env, env, flow, interner);
                    return;
                }
                self.apply_subtree_effects(ast, predicate, site, uncond, env, flow, interner);
                // A reader in the predicate at least disproves the entry
                // binding on every branch edge. The reference keeps a
                // nil/String edge for a direct `gets`; until that narrowing
                // is ported, forgetting is the non-inventing side and avoids
                // the stale `for 1` positive.
                self.forget_last_line_reader(ast, predicate, env, interner);
                let (branch, edge) = if then_body
                    .iter()
                    .any(|&s| within_span(site, ast.get(s).span()))
                {
                    (&then_body[..], !is_unless)
                } else if else_body
                    .iter()
                    .any(|&s| within_span(site, ast.get(s).span()))
                {
                    (&else_body[..], is_unless)
                } else {
                    return; // the site is the `if`'s own span, no child holds it
                };
                // A site inside the arm reads the predicate's edge-narrowed
                // locals — `if h.is_a?(Array); else; h.frob` keeps `h`
                // `Dynamic` inside on the oracle (rigor-rs#451).
                if self
                    .known_polarity(ast, env, predicate, interner)
                    .is_none()
                {
                    for (name, ty) in
                        self.predicate_edge_binds(ast, predicate, env, edge, interner)
                    {
                        env.insert(Rc::from(name.as_str()), ty);
                    }
                }
                // rigor-rs#368 — a folded-dead arm never runs: the site reads
                // the arm's ENTRY scope (the post-predicate env), so neither
                // its own earlier writes nor any nested effect replay. The
                // `check_env_at` post-pass floors the predicate's subject
                // locals to `Bot` on top of this.
                if flow.dead.arm_dead(crate::dead::body_hull(ast, branch)) {
                    return;
                }
                for &s in branch {
                    let sspan = ast.get(s).span();
                    if sspan.0 <= site.0 && site.0 < sspan.1 {
                        self.entry_descend(ast, s, site, false, preserve_env, env, flow, interner);
                        return;
                    }
                    if sspan.1 <= site.0 {
                        // rigor-rs#362 — the arm's own earlier statements
                        // evaluate in order on the oracle (`if c; x = 2;
                        // x.w; return; end` fires `for 2`), so replay them
                        // with real bindings the way the `rescue` clause
                        // arm below does, not the flat untyped subtree
                        // replay.
                        self.bind_check_statement(
                            ast,
                            s,
                            env, &flow.effects,
                            &flow.indexed,
                            &flow.dead,
                            interner,
                            true,
                        );
                    }
                }
            }
            // A `begin`'s main body runs in order unconditionally; a rescue
            // clause, the else arm and `ensure` are conditional or later, so
            // a site inside one takes every contained effect conservatively
            // — the flat env's own decline.
            Node::BeginRescue {
                body, main_body, clauses, ensure_body, span, ..
            } => {
                let (body, main_body, clauses, ensure_body) =
                    (body.clone(), main_body.clone(), clauses.clone(), ensure_body.clone());
                // rigor-rs#1031 — `eval_retried_begin`: start the in-order
                // descent from the local/ivar-widened entry so later writes
                // and retrying-clause rebinds reach earlier reads, while
                // sigilled names stay in source order.
                let has_retry = self
                    .def_local_marks(ast)
                    .has_exit_within(*span, &[crate::def_local_marks::ExitKind::Retry]);
                if has_retry && clauses.iter().any(|c| self.clause_retries(ast, c.span)) {
                    *env = self.widen_entry_for_retry(
                        ast, id, env, &flow.effects, &flow.indexed, &flow.dead, interner,
                    );
                }
                if main_body
                    .iter()
                    .any(|&s| within_span(site, ast.get(s).span()))
                {
                    self.entry_children(ast, id, site, uncond, preserve_env, env, flow, interner);
                    return;
                }
                // rigor-rs#368 — a site inside a `rescue` clause replays the
                // clause's own statements in order with real bindings: the
                // reference evaluates each arm from the entry scope
                // (`collect_rescue_chain_results`), so `x = 2; x.w; raise`
                // inside fires `w for 2`. Statements after the site, and
                // sibling arms, do not reach it.
                for c in &clauses {
                    if let Some(&s) = c
                        .body
                        .iter()
                        .find(|&&s| within_span(site, ast.get(s).span()))
                    {
                        let forgotten = self.rescue_entry_forgets(ast, id, env, interner);
                        Self::widen_names(env, &forgotten, interner);
                        Self::decline_rescue_last_line(c, env, interner);
                        for (name, ty) in self.error_info_entry_binds(ast, c, interner) {
                            env.insert(Rc::from(name.as_str()), ty);
                        }
                        // Upstream #1837 (rigor #1231): the arm reads each
                        // local the protected body writes as `Dynamic[top]`
                        // — before the reference binds, so `rescue => e`
                        // still wins. Under a retry edge the widening holds
                        // for EVERY arm (`rescue_writes` is nil; rigor-rs#468)
                        // plus the retrying clauses' own writes via
                        // `absorb_retry_rebinds`.
                        if let (Some(&f), Some(&l)) = (main_body.first(), main_body.last()) {
                            let region = (ast.get(f).span().0, ast.get(l).span().1);
                            widen_clause_entry(
                                &flow.effects.rebinds, region, &flow.indexed.scope_spans, env, interner,
                            );
                        }
                        if !has_retry {
                            pin_floor_clause_env(ast, &main_body, &c.body, env, interner);
                        }
                        if has_retry {
                            for rs in clauses
                                .iter()
                                .filter(|rc| self.clause_retries(ast, rc.span))
                                .map(|rc| rc.span)
                            {
                                widen_flow_writes(flow.effects.rebinds.iter(), rs, env, interner);
                            }
                        }
                        // `rescue => e` binds the exception inside the arm —
                        // `bind_rescue_reference` on the oracle
                        // (`statement_evaluator.rb:5100`).
                        if let Some(name) = c.bound_name.clone() {
                            let ty = self.rescue_reference_type(ast, c, interner);
                            env.insert(Rc::from(name.as_str()), ty);
                        }
                        for &pre_s in c.body.iter().take_while(|&x| *x != s) {
                            self.bind_check_statement(
                                ast, pre_s, env, &flow.effects, &flow.indexed, &flow.dead, interner,
                                true,
                            );
                        }
                        self.entry_descend(ast, s, site, false, preserve_env, env, flow, interner);
                        return;
                    }
                }
                // The exception designators also run after a protected-body
                // prefix, but run before ErrorInfo binds the new exception.
                if env.get("$_").is_some_and(|&ty| ty != interner.untyped())
                    && clauses.iter().any(|c| {
                        c.exceptions.iter().any(|&e| within_span(site, ast.get(e).span()))
                    })
                    && self.last_line_may_set(ast, id)
                {
                    env.insert(Rc::from("$_"), interner.untyped());
                }
                // `else` and `ensure` run after the protected body. A plain
                // reader anywhere in that body has already invalidated the
                // entry binding there (`LastLine`'s continuation rule), even
                // though this positional fallback cannot replay the body
                // statement by statement.
                if Self::last_line_precisely_bound(env, interner)
                    && self.scan_last_line_reader_setters(ast, &main_body)
                {
                    env.remove("$_");
                }
                // The flat `body` appends the else statements after every
                // rescue exception/body and before `ensure_body`. Inside one
                // of those clauses its own earlier statements still thread
                // in order, so a plain reader there invalidates `$_` before
                // a later read exactly as it does in the protected body.
                let mut covered: std::collections::HashSet<NodeId> =
                    main_body.iter().copied().collect();
                covered.extend(ensure_body.iter().copied());
                for clause in &clauses {
                    covered.extend(clause.exceptions.iter().copied());
                    covered.extend(clause.body.iter().copied());
                }
                let else_body: Vec<NodeId> = body
                    .iter()
                    .copied()
                    .filter(|c| !covered.contains(c))
                    .collect();
                if else_body
                    .iter()
                    .any(|&s| within_span(site, ast.get(s).span()))
                {
                    self.forget_last_line_before_site(ast, &else_body, site, env, interner);
                } else if ensure_body
                    .iter()
                    .any(|&s| within_span(site, ast.get(s).span()))
                {
                    // The check index records an ensure clause from its
                    // widened entry with ErrorInfo forgotten
                    // (`record_operand_clause`), even when the enclosing
                    // rescue still has an exception in flight.
                    env.remove("$!");
                    env.remove("$@");
                    // `ensure` runs after the body and after whichever
                    // rescue/else path the begin took, so a reader on any of
                    // those paths joins against the forgotten binding here.
                    for clause in &clauses {
                        self.forget_last_line_in(ast, &clause.body, env, interner);
                    }
                    self.forget_last_line_before_site(ast, &else_body, site, env, interner);
                    self.forget_last_line_before_site(ast, &ensure_body, site, env, interner);
                }
                self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
                self.entry_descend_site_child(ast, id, site, env, flow, interner);
            }
            // Conditional container: nothing inside orders against the site
            // (recovery carrier, loop, case/when), so apply every contained
            // effect conservatively — byte-identical to the flat env.
            Node::Statements { kind, .. } if !matches!(kind, StatementsKind::Sequence) => {
                self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
            }
            // …but the flat pass cannot cross a deferred body's barrier: a
            // literal block/lambda nested under a `loop`/`case`/`when`
            // still evaluates its own attribute writes positionally on the
            // oracle, so descend into the child holding the site as well
            // (rigor-rs#380). The non-Sequence `Statements` carriers stay
            // flat — `Recovered`/`Jump`/`Inert` children never evaluate on
            // the reference (`x = (each { w; r }) rescue nil` and
            // `break each { w; r }` both fire there).
            Node::Loop { predicate, body, .. } => {
                self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
                // The collection/predicate runs before the body it controls
                // (`for x in gets` is a plain reader; a direct reader
                // condition proves nothing about the pre-loop binding either,
                // even where the reference keeps a nil/String edge we do not
                // model). Do not carry the stale entry binding into the body.
                if let Some(predicate) = predicate {
                    self.forget_last_line_reader(ast, *predicate, env, interner);
                }
                // Inside one iteration the body still threads in order: a
                // read after a plain reader in an earlier body statement
                // cannot carry the entry `$_`. The flat pass has already
                // declined the loop's conditional writes, so only this
                // invisible invalidation is replayed here.
                for &s in body.clone().iter() {
                    let sspan = ast.get(s).span();
                    if sspan.0 <= site.0 && site.0 < sspan.1 {
                        break;
                    }
                    if sspan.1 <= site.0 {
                        self.forget_last_line_reader(ast, s, env, interner);
                    }
                }
                self.entry_descend_site_child(ast, id, site, env, flow, interner);
            }
            Node::Case { predicate, .. } => {
                self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
                if let Some(predicate) = predicate {
                    self.forget_last_line_reader(ast, *predicate, env, interner);
                }
                self.entry_descend_site_child(ast, id, site, env, flow, interner);
            }
            // A `when`/`in` arm descends into its BODY only: the oracle
            // keeps a condition-position block's writes out of the in-body
            // read's scope (`when [1].each { h.default ||= 0; h[:a].m }`
            // fires there), so `conditions` stays flat.
            Node::When { conditions, body, .. } => {
                self.apply_subtree_effects(ast, id, site, false, env, flow, interner);
                for &condition in conditions.clone().iter() {
                    self.forget_last_line_reader(ast, condition, env, interner);
                }
                for &s in body.clone().iter() {
                    let sspan = ast.get(s).span();
                    if sspan.0 <= site.0 && site.0 < sspan.1 {
                        self.entry_descend(ast, s, site, false, preserve_env, env, flow, interner);
                        return;
                    }
                    if sspan.1 <= site.0 {
                        self.forget_last_line_reader(ast, s, env, interner);
                    }
                }
            }
            // A closure body reads the env at the closure, with its own
            // rebinds and mutations applied conservatively (issue #473,
            // `closure_entry`), unless the descent came from a
            // non-descending container, whose flat env is already in place
            // (`preserve_env`). A class/module body captures the whole env.
            // A lambda body is also a deferred scope with its OWN evaluated
            // attribute writes: replay them positionally inside it
            // (rigor-rs#366).
            Node::Lambda { .. } => {
                if !preserve_env {
                    self.closure_entry(ast, id, site, env, flow, interner);
                }
                self.closure_descend(ast, id, site, env, flow, id);
            }
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                if !preserve_env {
                    *env = flow.env.clone();
                }
            }
            _ => self.entry_children(ast, id, site, uncond, preserve_env, env, flow, interner),
        }
    }

    /// `rescue_exception_type` (`statement_evaluator.rb:5115`): the type a
    /// `rescue … => e` reference binds — `StandardError` for a bare `rescue`,
    /// the union of the named classes otherwise; a name the index cannot
    /// resolve contributes `Dynamic[top]` exactly as the reference's does.
    fn rescue_reference_type(
        &self,
        ast: &LoweredAst,
        clause: &rigor_parse::RescueClause,
        interner: &mut Interner,
    ) -> TypeId {
        let named = |name: &str, interner: &mut Interner| {
            self.index
                .class_id(name)
                .or_else(|| self.source.class_id(name))
                .map(|class| interner.intern(Type::Nominal { class, args: vec![] }))
                .unwrap_or_else(|| interner.untyped())
        };
        if clause.exceptions.is_empty() {
            return named("StandardError", interner);
        }
        let mut ty = interner.bottom();
        for &e in &clause.exceptions {
            let member = match ast.get(e) {
                // A `dynamic_base` path types `Dynamic[top]` upstream
                // (`rescue_exception_type` maps a non-Singleton member to
                // untyped), never its lenient trailing name (rigor-rs#673).
                Node::ConstantRead {
                    name,
                    dynamic_base: false,
                    ..
                } => named(name, interner),
                _ => interner.untyped(),
            };
            ty = rigor_types::Algebra::join(interner, ty, member);
        }
        ty
    }

    /// Ordered-children descent ([`Self::flow_children`]): apply each child's
    /// contained effects in evaluation order until the child holding `site`
    /// is entered. A `Barrier` child is a scope boundary — it gets the flat
    /// env, which for a block body is the `ScopedEnv::at` answer from before
    /// this pass.
    // too_many_arguments: same replay context as `entry_descend`; a bundle
    // struct would obscure the recursion.
    #[allow(clippy::too_many_arguments)]
    fn entry_children(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        site: rigor_parse::Span,
        uncond: bool,
        preserve_env: bool,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        interner: &mut Interner,
    ) {
        for (child, edge) in self.flow_children(ast.get(id)) {
            let cspan = ast.get(child).span();
            if cspan.0 <= site.0 && site.0 < cspan.1 {
                if edge == FlowEdge::Barrier {
                    // A literal block body's scope is the env at the call
                    // with the body's own effects applied conservatively
                    // (`closure_entry`, issue #473) — skipped when the
                    // descent came from a non-descending container, whose
                    // flat env already stands (`preserve_env`, rigor-rs#380).
                    // Then the body's own evaluated attribute writes drop
                    // their indexed narrowings positionally inside it
                    // (rigor-rs#366).
                    if !preserve_env {
                        self.closure_entry(ast, id, site, env, flow, interner);
                    }
                    if matches!(ast.get(id), Node::Call { .. }) {
                        self.closure_descend(ast, id, site, env, flow, id);
                    }
                } else {
                    self.entry_descend(
                        ast,
                        child,
                        site,
                        uncond && edge == FlowEdge::Uncond,
                        preserve_env,
                        env,
                        flow,
                        interner,
                    );
                }
                return;
            }
            if cspan.1 <= site.0 && edge != FlowEdge::Barrier {
                // An earlier statement in the same sequential scope ran
                // before `site` on the oracle — replay it with real
                // bindings (`begin;1;rescue;x=2;x.w` and `if c; else;
                // x=2; x.w; end` both fire `for 2`), the way
                // `bind_check_statement` already does for the toplevel
                // env, rather than the flat untyped subtree replay
                // (rigor-rs#362 review).
                let floor_child = matches!(
                    ast.get(id),
                    Node::Program { .. }
                        | Node::Statements {
                            kind: StatementsKind::Sequence,
                            ..
                        }
                );
                self.bind_check_statement(
                    ast,
                    child,
                    env, &flow.effects,
                    &flow.indexed,
                    &flow.dead,
                    interner,
                    floor_child,
                );
            }
        }
    }

    /// The env a site inside the literal block / lambda `closure` reads:
    /// the env replayed up to the closure (`env`, already in place), with
    /// every rebind and mutation the closure's own subtree holds applied
    /// conservatively — the body may run more than once, so a captured
    /// local it rebinds is widened as the flat env widened it.
    ///
    /// Issue #473: this used to be the end-of-FILE flat env, so a later
    /// top-level write leaked in (`y = "s"; [1].each { y.upcase }; y = 1`
    /// fired `for 1`). The reference types the body from the scope at the
    /// closure (silent there, and `y = 1; [1].each { y.upcase }; y = "s"`
    /// fires `for 1`); a write after the closure never reaches it, even for
    /// a lambda called after the write.
    fn closure_entry(
        &self,
        ast: &LoweredAst,
        closure: NodeId,
        site: rigor_parse::Span,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        interner: &mut Interner,
    ) {
        // `LastLine.block_entry`: a block entered through a reader owning
        // call (`IO.foreach`) — or whose own body may run one later in the
        // same frame — does not keep the caller's narrowed `$_`.
        self.forget_last_line_reader(ast, closure, env, interner);
        // `ErrorInfo`/`FreshFrameBlocks`: a lambda or a block stored for a
        // later call does not read the exception the enclosing rescue is
        // handling; a definer body reads whatever its eventual caller sees
        // (`Dynamic[top]`), and a thread/fiber/ractor root has an error
        // frame of its own. An ordinary yielding block keeps the clause's
        // binding (`each { $!.… }` stays precise).
        match self.error_info_closure_entry(ast, closure) {
            ErrorInfoClosureEntry::Fresh => {
                env.remove("$!");
                env.remove("$@");
            }
            ErrorInfoClosureEntry::Dynamic => {
                let untyped = interner.untyped();
                env.insert(Rc::from("$!"), untyped);
                env.insert(Rc::from("$@"), untyped);
            }
            ErrorInfoClosureEntry::Same => {}
        }
        self.apply_subtree_effects(ast, closure, site, false, env, flow, interner);
        // #3884: a deferred closure's captured locals that the enclosing
        // frame body writes at or after the closure enter as `Dynamic[top]`
        // (the legacy replay path: top-level lambdas and any site the
        // evaluator table does not splice). The frame continuation is not
        // widened.
        let frame_body =
            crate::deferred_capture_writes::enclosing_frame_body(self, ast, closure);
        if let Some(names) = crate::deferred_capture_writes::entry_env_names(
            self, ast, env, frame_body, closure, interner,
        ) {
            crate::deferred_capture_writes::widen_env(env, &names, interner);
        }
    }

    /// How a literal block or lambda's error-info frame relates to the
    /// frame that wrote it (`FreshFrameBlocks.entry` / `.closure_entry`).
    fn error_info_closure_entry(&self, ast: &LoweredAst, closure: NodeId) -> ErrorInfoClosureEntry {
        match ast.get(closure) {
            Node::Lambda { .. } => ErrorInfoClosureEntry::Fresh,
            Node::Call { method, receiver, .. } => {
                if matches!(method.as_str(), "define_method" | "define_singleton_method") {
                    return ErrorInfoClosureEntry::Dynamic;
                }
                if self.last_line_root_call(ast, *receiver, method) {
                    return ErrorInfoClosureEntry::Fresh;
                }
                let kernel_wrapper = matches!(method.as_str(), "lambda" | "proc")
                    && self.kernel_spelled_receiver(ast, *receiver);
                let stored_constructor = method == "new"
                    && receiver.is_some_and(|r| {
                        matches!(Self::root_constant_name(ast, r), Some("Proc" | "Enumerator" | "Hash"))
                    });
                if kernel_wrapper || stored_constructor {
                    ErrorInfoClosureEntry::Fresh
                } else {
                    ErrorInfoClosureEntry::Same
                }
            }
            _ => ErrorInfoClosureEntry::Same,
        }
    }

    fn root_constant_name(ast: &LoweredAst, receiver: NodeId) -> Option<&str> {
        let Node::ConstantRead { name, dynamic_base: false, self_anchored: false, .. } = ast.get(receiver)
        else {
            return None;
        };
        Some(name.trim_start_matches("::"))
    }

    /// After a non-descending container's flat
    /// [`Self::apply_subtree_effects`], descend into the one child holding
    /// `site` so a deferred body nested under it still reaches the
    /// `FlowEdge::Barrier` handling that replays its `closure_mutations`
    /// (rigor-rs#380). No child containing the site — or a descent that
    /// never crosses a barrier — leaves the flat env as it stands.
    fn entry_descend_site_child(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        site: rigor_parse::Span,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        interner: &mut Interner,
    ) {
        for (child, _edge) in self.flow_children(ast.get(id)) {
            let cspan = ast.get(child).span();
            if cspan.0 <= site.0 && site.0 < cspan.1 {
                // `preserve_env`: the container's flat pass already built
                // this position's env; a barrier capture would replace it
                // with the end-of-file `flow.env`.
                self.entry_descend(ast, child, site, false, true, env, flow, interner);
                return;
            }
        }
    }

    /// The value a [`DeadOp`] subject local reads inside a folded-dead arm —
    /// the reference's `propagate` edge scope (`dead.rs` has the shapes). An
    /// unbound local reads `untyped` (the reference's `dynamic_top`); a
    /// carrier member the op cannot decide keeps its env value rather than
    /// invent `Bot` where the oracle does not narrow.
    fn dead_subject_type(
        &self,
        ast: &LoweredAst,
        ty: TypeId,
        op: &DeadOp,
        interner: &mut Interner,
    ) -> TypeId {
        match op {
            // A bare operand keeps the edge-consistent members only —
            // `q = nil; if q; q.w` reads `Bot`, but `a = "x"; …; if a && b`
            // keeps `a` `"x"` (its truthy part is nonempty).
            DeadOp::Bare(edge) => {
                let edge = *edge;
                self.narrow_type_members(
                    ty,
                    |t| match t {
                        Type::Constant(s) => {
                            matches!(s, Scalar::Nil | Scalar::Bool(false)) != edge
                        }
                        // `Dynamic`/`Top` may hold either and keep both
                        // ways (the decline side); `Bottom` stays `Bottom`.
                        Type::Top | Type::Dynamic(_) | Type::Bottom => true,
                        // Every other carrier (`Nominal`, `Singleton`,
                        // shapes, `Void`, …) is non-`nil`/`false`.
                        _ => edge,
                    },
                    interner,
                )
            }
            // `q == p` on the arm's edge: the local keeps iff its pin
            // compares as the edge requires. An unpinned peer declines —
            // the fold that made the arm dead came from a sibling operand.
            DeadOp::Cmp { peer, eq } => {
                let eq = *eq;
                // The peer must be a literal NODE — `static_literal_type`
                // (narrowing.rb:2568) reads no other shape: `q == r` with a
                // pinned-local `r` narrows nothing on the oracle
                // (`equality_local_literal` declines a non-literal operand).
                match crate::reach::literal_scalar(ast, *peer) {
                    // Reference `narrow_equal` / `narrow_not_equal`
                    // (narrowing.rb:207,222). A singleton literal
                    // (`nil`/`true`/`false`) narrows memberwise
                    // (`narrow_singleton_*`); any other TRUSTED literal —
                    // String/Symbol/Integer, Float EXCLUDED
                    // (`TRUSTED_EQUALITY_LITERAL_CLASSES`,
                    // narrowing.rb:51) — narrows only a FINITE
                    // trusted-literal domain: every member a Constant of
                    // a trusted class (or `Bot`). Any other member keeps
                    // the WHOLE domain — `x == 1` on `1 | 2.0` narrows
                    // nothing, so the Float survives (rigor-rs#681
                    // review).
                    Some(lit) => match lit {
                        Scalar::Float(_) => ty,
                        Scalar::Nil | Scalar::Bool(_) => self.narrow_type_members(
                            ty,
                            |t| match t {
                                Type::Constant(s) => (*s == lit) == eq,
                                // `narrow_singleton_equal`/`_not_equal`
                                // (narrowing.rb:1054,1071): a Nominal
                                // keeps iff its class is the singleton's;
                                // `narrow_singleton_equal_other`
                                // (narrowing.rb:1064) drops shapes and
                                // class objects on the positive edge.
                                Type::Nominal { class, .. } => {
                                    (self.index.class_name_for_id(*class)
                                        == Some(crate::folding::scalar_class(&lit)))
                                        == eq
                                }
                                Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => !eq,
                                _ => true,
                            },
                            interner,
                        ),
                        _ => {
                            let finite_trusted = match interner.get(ty) {
                                Type::Union(ms) => ms.iter().all(|&m| {
                                    match interner.get(m) {
                                        Type::Constant(s) => !matches!(s, Scalar::Float(_)),
                                        Type::Bottom => true,
                                        _ => false,
                                    }
                                }),
                                Type::Constant(s) => !matches!(s, Scalar::Float(_)),
                                Type::Bottom => true,
                                _ => false,
                            };
                            if !finite_trusted {
                                return ty;
                            }
                            self.narrow_type_members(
                                ty,
                                |t| match t {
                                    Type::Constant(s) => (*s == lit) == eq,
                                    _ => true,
                                },
                                interner,
                            )
                        }
                    },
                    None => ty,
                }
            }
            DeadOp::NilQ(want) => {
                let want = *want;
                self.narrow_type_members(
                    ty,
                    |t| match t {
                        Type::Constant(s) => matches!(s, Scalar::Nil) == want,
                        _ => true,
                    },
                    interner,
                )
            }
            DeadOp::Isa {
                class,
                exact,
                holds,
            } => {
                let (class, exact, holds) = (class.as_str(), *exact, *holds);
                // `narrow_class`'s ordering is environment-only
                // (narrowing.rb:3670 — `environment.class_ordering`): an
                // asked class the INDEX cannot resolve — undeclared, or
                // project-only like `class Bar`, or a leaf name that only
                // a nested decl keys (`Stat`) — makes every member's
                // ordering `:unknown`, where the positive edge answers
                // `untyped`, never `Bot` (`declines_bot?`,
                // narrowing.rb:3651), and the negative edge keeps every
                // member (`subclass_of?` folds `:unknown` to false).
                // The resolution test is the codebase's established pair:
                // `toplevel_classes` for genuine top-level decls plus the
                // qualified registry — which also holds MODULES at their
                // bare/qualified key (`Comparable`, `Digest::Instance`),
                // so a module guard still narrows (`rigor-rs#681` review
                // round 2). `instance_of?` is exempt: the exact-class
                // test answers `Bot` on its own semantics.
                if !exact
                    && !self.index.knows_toplevel_class(class)
                    && !self.index.knows_qualified_class(class)
                {
                    return if holds { interner.untyped() } else { ty };
                }
                self.narrow_type_members(
                    ty,
                    |t| {
                        let own = match t {
                            Type::Constant(s) => Some(crate::folding::scalar_class(s)),
                            Type::Nominal { class: c, .. } => self.index.class_name_for_id(*c),
                            _ => None,
                        };
                        match own {
                            Some(own) => {
                                let is = own == class
                                    || (!exact
                                        && self.index.ancestor_names(own).is_some_and(
                                            |anc| anc.contains(&class),
                                        ));
                                is == holds
                            }
                            // `Dynamic`/shapes/etc — the class test is
                            // undecidable; keep the member.
                            None => true,
                        }
                    },
                    interner,
                )
            }
        }
    }

    /// `keep` a type's members individually — a `Union` narrows memberwise
    /// and collapses to `Bottom` when none survive; a lone carrier keeps or
    /// empties as a whole. Shared by [`Self::dead_subject_type`]'s edge
    /// narrowing.
    fn narrow_type_members(
        &self,
        ty: TypeId,
        keep: impl Fn(&Type) -> bool,
        interner: &mut Interner,
    ) -> TypeId {
        match interner.get(ty) {
            Type::Union(members) => {
                let members = members.clone();
                let kept: Vec<TypeId> = members
                    .into_iter()
                    .filter(|m| keep(interner.get(*m)))
                    .collect();
                // `Algebra::union`, not a raw intern: a kept member can be a
                // `Union` itself whenever the INPUT union was minted
                // unflattened, and the result must hold the canonical
                // member set (rigor-rs#685). `[]` → bottom, `[only]` → the
                // member, same as the match it replaces.
                rigor_types::Algebra::union(interner, &kept)
            }
            t => {
                if keep(t) {
                    ty
                } else {
                    interner.bottom()
                }
            }
        }
    }

    /// Apply every recorded effect inside `id`'s span to `env`: a rebind
    /// always widens `Dynamic` (the flat env's own envelope); a mutation
    /// mints the unconditional nominal only when it sits on an
    /// all-`Uncond` descent from `id` — a conditional position widens
    /// `Dynamic`, byte-identical to the flat env.
    #[allow(clippy::too_many_arguments)]
    fn apply_subtree_effects(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        site: rigor_parse::Span,
        uncond: bool,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        interner: &mut Interner,
    ) {
        let span = ast.get(id).span();
        for (wspan, name) in &flow.effects.rebinds {
            if wspan.0 >= span.0
                && wspan.1 <= span.1
                && flow.dead.write_reaches(ast, *wspan, site)
            {
                let u = interner.untyped();
                env.insert(Rc::from(name.as_str()), u);
                drop_indexed_narrowings(env, name);
                crate::match_facts::drop_local(env, name);
            }
        }
        for (wspan, name, method, drop_key) in &flow.effects.mutations {
            if wspan.0 >= span.0
                && wspan.1 <= span.1
                && flow
                    .dead
                    .mutation_reaches(ast, *wspan, site, is_content_mutator(method))
            {
                self.apply_mutation_effects(
                    ast,
                    &flow.indexed,
                    id,
                    uncond,
                    *wspan,
                    name,
                    method,
                    drop_key.as_ref(),
                    env,
                    interner,
                );
            }
        }
        for m in &flow.indexed.slot_mutations {
            if m.span.0 >= span.0
                && m.span.1 <= span.1
                && flow.dead.write_reaches(ast, m.span, site)
                // (rigor-rs#407): a slot mutation inside a block body's `break` argument
                // is a scope effect on a locals-only join — its widening
                // lands nowhere, not even inside the argument.
                && !ast.in_block_break_locals_only_carrier(m.span)
            {
                // The binding half stays OFF on the read-site replay: the
                // boundary snapshots this env replays from already carry
                // the arm-level landings' answers (the #443 join's entry
                // binding for a conditional arm, the slot floor a loop /
                // `&&` / rescue body takes), and a conditional container's
                // contained effects land RECORD-only here, byte-identical
                // to the pre-#774 replay (`if c; h[:a] << "b"; end; h.w`
                // keeps the entry shape through the arm join).
                self.apply_slot_mutation(ast, &flow.indexed, id, m, false, false, env, interner);
            }
        }
        // An element-read chain's landing replays its record half alone,
        // as a slot mutation's does: the narrowings rooted at its local
        // drop, as the rebind it replaced dropped them.
        for (_, m) in flow.indexed.element_reads_within(span) {
            if flow.dead.write_reaches(ast, m.span, site)
                && !ast.in_block_break_locals_only_carrier(m.span)
            {
                drop_indexed_narrowings(env, &m.name);
            }
        }
        // Upstream #2677 — mutations the named tables filter out (a
        // block-local `b << "s"` whose `b` was bound to `a`'s object, a
        // `def`-internal mutator) still reach the shared object: floor
        // every copy-linked local they cover. Toplevel mutations appear
        // here too, so a floor can run twice — `widen_mutated_binding`
        // declines an already-widened carrier, keeping it idempotent.
        for am in &flow.indexed.alias_mutations {
            if am.span.0 >= span.0
                && am.span.1 <= span.1
                && flow.dead.write_reaches(ast, am.span, site)
                && !ast.in_block_break_locals_only_carrier(am.span)
            {
                self.floor_alias_linked(
                    ast,
                    &flow.indexed,
                    &am.name,
                    &am.method,
                    am.span,
                    am.part_only,
                    env,
                    interner,
                );
            }
        }
    }

    /// Replay `owner`'s own [`closure_mutations`](crate::closure_mutations)
    /// into `env` in the deferred body's evaluation order until `site` — the
    /// block-scope `widen_attribute_write` (`x.each { h.default ||= 0;
    /// h[:a].m }` drops `h`'s indexed narrowings for the in-body reads that
    /// follow it) the flat env cannot see, while the outer scope's records
    /// survive (rigor-rs#366). Called at the `FlowEdge::Barrier` boundary —
    /// `id` is the `Node::Call`/`Node::Lambda` whose body holds the site and
    /// IS `owner`; recursion into a nested barrier re-keys `owner` to the
    /// inner body, and a body-owning `id`'s earlier Barrier-edged siblings
    /// (its own body statements) apply under `id` as well — their writes
    /// key there, not to `owner` (rigor-rs#379).
    ///
    /// The ordering is EVALUATION order through `flow_children`, not source
    /// order — `h[:a].m if h.default ||= 0` inside a body evaluates the
    /// predicate first, so the write still lands before the read's scope.
    /// A write in a subtree that completes before the site drops outright:
    /// the reference joins each conditional arm's post-scope and a record
    /// absent on any path is gone. A write in a SIBLING conditional arm —
    /// the other `if`/`case`/`when` arm, a `rescue` clause beside the
    /// site's, a recovery carrier's other children — evaluates on a path
    /// that never reaches the site's scope, so [`Self::same_cond_path`]
    /// declines it.
    fn closure_descend(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        site: rigor_parse::Span,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        owner: NodeId,
    ) {
        let node = ast.get(id);
        let children = self.flow_children(node);
        // Whether `id` itself owns a deferred body — a literal block or
        // lambda — whose writes `closure_mutations` keys to `id`. Its
        // Barrier-edged children are that body's own statements: an
        // earlier one must apply under `id`, not the inherited `owner`
        // (rigor-rs#379 — `[1].each { [2].each { h.a ||= 0; h[:b].m } }`
        // applies the write under the inner `each`, one level late
        // otherwise).
        let body_owning = owns_deferred_body(node);
        for (i, &(child, edge)) in children.iter().enumerate() {
            let cspan = ast.get(child).span();
            if cspan.0 <= site.0 && site.0 < cspan.1 {
                for &(sib, sedge) in &children[..i] {
                    if sedge == FlowEdge::Uncond
                        || self.same_cond_path(node, sib, child)
                    {
                        let sib_owner = if sedge == FlowEdge::Barrier && body_owning {
                            id
                        } else {
                            owner
                        };
                        self.apply_closure_mutations(ast, sib, site, env, flow, sib_owner);
                    }
                }
                if edge == FlowEdge::Barrier {
                    // A nested literal block/lambda: its own writes belong
                    // to ITS body — `id` becomes the owner. Any other
                    // barrier child (`def`/`class`/`module` — a fresh local
                    // scope) is still descended into, but nothing inside it
                    // keys to `id` (its writes key to `None` or an inner
                    // body), so no mutation replays there.
                    if body_owning {
                        self.closure_descend(ast, child, site, env, flow, id);
                    }
                    return;
                }
                self.closure_descend(ast, child, site, env, flow, owner);
                return;
            }
        }
    }

    /// Whether `earlier` and `later` — both `Cond`-edged children of
    /// `parent` — lie on one evaluation path, so `earlier`'s post-scope
    /// reaches `later`'s entry. True except across branch alternatives:
    /// an `if`'s two arms, a `case`'s `when`/`else` arms, a `begin`'s
    /// protected body versus its `rescue` clauses, and a recovery
    /// carrier's children each run exclusively — a write in one never
    /// lands in another's scope. An `ensure` body runs after whichever
    /// path completed, on the joined scope — a record absent on any path
    /// is gone — so every earlier child reaches it.
    fn same_cond_path(&self, parent: &Node, earlier: NodeId, later: NodeId) -> bool {
        match parent {
            Node::If {
                then_body,
                else_body,
                ..
            } => !(then_body.contains(&earlier) && else_body.contains(&later)),
            Node::Case {
                branches,
                else_body,
                ..
            } => {
                // Each `when` arm is its own path, as is the `else` arm;
                // only statements sharing `else_body` stay on one path.
                let earlier_else = else_body.contains(&earlier);
                let later_else = else_body.contains(&later);
                earlier_else && later_else
                    || !(earlier_else
                        || later_else
                        || branches.contains(&earlier)
                        || branches.contains(&later))
            }
            Node::BeginRescue {
                ensure_body,
                clauses,
                ..
            } => {
                if ensure_body.contains(&later) {
                    return true;
                }
                // The protected body and the `else` arm share the
                // normal-completion path; each `rescue` clause is an
                // alternative to them and to each other.
                let clause = |c: NodeId| {
                    clauses
                        .iter()
                        .position(|cl| cl.body.contains(&c))
                };
                clause(earlier) == clause(later)
            }
            // A recovery carrier's (`Recovered`/`Jump`/`Inert`) children are
            // mutually conditional — none's effects reach a sibling.
            Node::Statements { kind, .. } if !matches!(kind, StatementsKind::Sequence) => false,
            // Sequential: a `while`/`for`/`when` predicate or condition
            // before its body, an operand list, `&&`'s left — and every
            // other shape carries `Uncond` children only.
            _ => true,
        }
    }

    /// Every `owner`-keyed attribute write inside `id`'s span drops its
    /// receiver's indexed narrowings — the block-scope sibling of
    /// [`Self::apply_subtree_effects`]' mutation half. The write drops
    /// unconditionally on the post-subtree scope: the reference joins every
    /// arm and a record absent on any path is gone. `method` is not carried
    /// — every collected writer is a shape mutator, never `[]=`, so the
    /// drop is always the receiver's whole record set. A write inside an
    /// evaluated-but-join-dropped position still must reach `site`
    /// positionally (rigor-rs#362 — `each { if d; w; return; end; r }`
    /// keeps `h`'s record for the post-`if` in-body read).
    fn apply_closure_mutations(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        site: rigor_parse::Span,
        env: &mut TypeEnv,
        flow: &CheckFlow,
        owner: NodeId,
    ) {
        let span = ast.get(id).span();
        for (o, wspan, name) in &flow.closure_mutations {
            if *o == owner
                && wspan.0 >= span.0
                && wspan.1 <= span.1
                && flow.dead.write_reaches(ast, *wspan, site)
                // A block body's `break` argument lands on the locals-only
                // break join — its drop applies nowhere (rigor-rs#363),
                // and on a block break EVERY scope effect is dropped
                // (rigor-rs#407), adder widens included.
                && !(ast.in_block_break_locals_only_carrier(*wspan)
                    || (ast.in_locals_only_carrier(*wspan)
                        && ast.iter().any(|(_, n)| {
                            matches!(n, Node::AttrWrite { span: s, .. } if s == wspan)
                        })))
            {
                drop_indexed_narrowings(env, name);
            }
        }
    }

    /// One mutation's env effects — the receiver's binding AND the indexed
    /// narrowings (`rigor-rs#325`). Three stages, in the reference's order:
    ///
    /// 1. `IndexedNarrowing.invalidate_after_call`: a stable-key `local[k]
    ///    = v` `[]=` drops that one slot's record (`drop_key`) — the index
    ///    targets (`h[k], z = …`, `for h[k] in xs`, `rescue => h[k]`) carry
    ///    the same key since `widen_index_target` runs
    ///    `invalidate_indexed_write` on them (rigor-rs#342) — every other
    ///    shape mutator drops every record rooted at the receiver
    ///    (`invalidate_mutator`), and a compound `h[k] op= v` or a
    ///    non-literal / non-local index target — `method == "[]="` with
    ///    `drop_key == None` — drops none (those never reach
    ///    `invalidate_indexed_write`).
    /// 2. `index_write_stored_type` on the env the write was ENTERED with —
    ///    an `operand`-flagged `h[k] ||= v` — computed BEFORE the `[]=`
    ///    widening lands, exactly as `eval_index_or_write` does.
    /// 3. The binding itself: an unconditional mutation mints the widened
    ///    nominal (`widen_mutated_binding`), a conditional one widens to
    ///    `Dynamic`; an `operand` write additionally passes
    ///    `path_operand_evaluated`, so a `puts(*[h[k] ||= v])` mints `h`'s
    ///    nominal carrier instead of `Dynamic` (`IndexWriteWidening` widens
    ///    it unconditionally there).
    // too_many_arguments: shared replay context — a bundle struct would obscure.
    #[allow(clippy::too_many_arguments)]
    fn apply_mutation_effects(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        root: NodeId,
        uncond: bool,
        wspan: rigor_parse::Span,
        name: &str,
        method: &str,
        drop_key: Option<&ShapeKey>,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        // `break`'s argument scope lands on `join_break_scopes` — a
        // LOCALS-only union — so an indexed-record drop there (a scope
        // effect, not a binding) never propagates, not even to reads
        // inside the argument (rigor-rs#363). The exception is the
        // CONTENT_MUTATORS scan set (`[]=`/`store`/`replace`/`<<` … plus
        // the String-only mutators `upcase!`/`sub!`/…) under an iterated
        // body: `loop_content_writeback` text-scans it and re-joins the
        // receiver binding, so the read declines anyway — the flat env
        // cannot express "record present, read declined", so the port
        // keeps the drop.
        // `break h[:a] = 9` under `while` stays silent; under a bare
        // `for` (no writeback) or any non-scanned mutator — `break
        // h.merge!(…)`, `break a.pop` — the record survives and fires,
        // exactly as the oracle reports.
        if !crate::flow_writes::break_join_suppresses(ast, wspan, method) {
            self.drop_indexed_mutation(name, method, drop_key, env);
        }
        // A `[]=` replayed through a content write-back boundary drops
        // EVERY narrowing rooted at the receiver, whatever `drop_key`
        // says: `content_writeback_block_captures` /
        // `loop_content_writeback` rebind the captured local on those
        // paths, and the rebind invalidates its records — the compound
        // `h[k] op= v` a `drop_key == None` entry otherwise keeps alive
        // is exactly the stale record of rigor-rs#388. A `for` `break`
        // argument is the exception: its scope lands on the locals-only
        // join, so a nested block's captured `[]=` lands nowhere
        // (`for i in xs; break (x.each { h[:a] = 9 }); end` keeps the
        // record — rigor-rs#363 review).
        // rigor-rs#658 — the three `path_*` predicates answer from ONE DFS's
        // marks rather than re-walking the shared path prefix per mutation
        // (a `local.<mutator>` chain went cubic); a `wspan` no node carries
        // falls back to the recursive walk.
        let marks = self.path_marks(ast, root);
        if method == "[]="
            && !ast.in_bare_locals_only_carrier(wspan)
            && marks
                .writeback(wspan)
                .unwrap_or_else(|| self.path_content_writeback(ast, root, wspan))
        {
            drop_indexed_narrowings(env, name);
        }
        let evaluated = uncond
            && (marks
                .uncond(wspan)
                .unwrap_or_else(|| self.path_unconditional(ast, root, wspan))
                || (indexed.operand_spans.contains(&wspan)
                    && marks
                        .operand(wspan)
                        .unwrap_or_else(|| self.path_operand_evaluated(ast, root, wspan))));
        // The `h[k] ||= v` record computes on the PRE-widening env
        // (`eval_index_or_write`: `index_write_stored_type(node, scope)`
        // before `IndexWriteWidening.widen`, then `with_indexed_narrowing`).
        let stored = if evaluated {
            indexed
                .slot_writes
                .iter()
                .find(|w| w.span == wspan)
                .and_then(|w| {
                    self.slot_stored_type(ast, w, env, interner)
                        .map(|ty| (indexed_narrowing_key(&w.name, &w.key), ty))
                })
        } else {
            None
        };
        // The receiver-binding widen is a scope effect too: inside a
        // locals-only `break` argument it lands nowhere for a
        // NON-scanned mutator — `break h.clear` leaves `h` at its
        // literal carrier on the oracle, so `h[:a]` still answers `1`
        // (rigor-rs#363 review) — and under a bare `for` at all. A
        // SCANNED mutator's writeback DOES rejoin the receiver to a
        // different carrier (`Hash[:a | Symbol, 1 | 9]`), so its widen
        // must still land: keeping the `{a: 1}` literal there would let
        // a post-loop `h[:a]` read serve stale `1` evidence the oracle
        // does not emit.
        if MUTATOR_METHODS.contains(&method)
            && !crate::flow_writes::break_join_suppresses(ast, wspan, method)
        {
            if let Some(&pre) = env.get(name) {
                if evaluated {
                    // `mutator_arg_types` (statement_evaluator.rb:2152):
                    // the call's argument types, read off `env` — the
                    // pre-widening scope, the same point `index_write_arg_types`'
                    // `type_scope` types them.
                    let arg_types =
                        self.mutation_arg_types(ast, indexed, wspan, method, env, interner);
                    if let Some(widened) =
                        self.widen_mutated_binding(pre, method, &arg_types, interner)
                    {
                        env.insert(Rc::from(name), widened);
                    }
                } else {
                    env.insert(Rc::from(name), interner.untyped());
                }
            }
        }
        self.floor_alias_linked(ast, indexed, name, method, wspan, false, env, interner);
        if let Some((key, ty)) = stored {
            env.insert(Rc::from(key.as_str()), ty);
        }
    }

    /// Upstream #2677 (`AliasMutationFloor.floor_after_call`) — a mutation
    /// through `name` may reach the object another local's copy `x = name`
    /// (or `name = x`) bound, so the copy's literal carrier goes stale the
    /// same way. The floor lands once the copy site may have run: earlier
    /// in the body, or anywhere inside an iterated body the mutation also
    /// sits in (the copy may have run on an earlier pass). A binding the
    /// widening declines keeps its type, exactly as upstream floors only
    /// literal shapes. `part_only` marks a mutation that reached `name`'s
    /// ELEMENT — `f[0] << 2`, never `name`'s own object — so the copy is
    /// floored only when its binding can hold a mutable element
    /// (`mutable_parts`, upstream's `kind == PART` gate): `z = w` where
    /// `w = [1]` keeps `Tuple[1]` under `w[0] << 2` — `1` is immutable —
    /// while `g = f` where `f = [[1]]` floors. The port's slice sees copy
    /// links only — element, ivar, argument and foreign-locals links are
    /// not modelled.
    #[allow(clippy::too_many_arguments)]
    fn floor_alias_linked(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        name: &str,
        method: &str,
        wspan: rigor_parse::Span,
        part_only: bool,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        // A compound index write (`h[k] ||= v` / `&&=` / `op=`) is not an
        // upstream floor trigger — only `CallNode` shape mutators and the
        // plain `=` store are.
        if indexed.non_floorable.contains(&wspan) {
            return;
        }
        // The reach closes over chained copies (upstream
        // `AliasMutationFloor.reach`): `a = b; b = c; c << x` floors `a`
        // and `b`. Each link's own site decides whether it may have run
        // before this mutation.
        // The walk is memoized per `(site, name)` (rigor-rs#605): it never
        // reads the env, and a replayed mutation re-lands here per site.
        let reached = crate::flow_writes::alias_reach_memo(ast, indexed, name, wspan);
        if reached.is_empty() {
            return;
        }
        // `UnknownStoreWidening.unknown_store` — the site's own name and
        // ARITY, every argument unknown (one unknown store).
        let arg_types = self.unknown_store_arg_types(ast, indexed, wspan, method, interner);
        for other in reached.iter() {
            if let Some(&pre) = env.get(other.as_str()) {
                if part_only && !self.mutable_parts(pre, interner) {
                    continue;
                }
                if let Some(widened) = self.widen_mutated_binding(pre, method, &arg_types, interner)
                {
                    // `widen_store` (unknown_store_widening.rb:97): a
                    // value-preserving mutator on a NON-literal carrier
                    // keeps the widening's answer; everything else takes
                    // `gradual_content` — the gradual arm on every site
                    // that can store.
                    let floored = if crate::mutation_content::VALUE_PRESERVING_MUTATORS
                        .contains(&method)
                        && !Self::literal_carrier(interner, pre)
                    {
                        widened
                    } else {
                        self.gradual_content(interner, widened)
                    };
                    if floored != pre {
                        env.insert(Rc::from(other.as_str()), floored);
                    }
                }
            }
            crate::flow_writes::drop_indexed_narrowings(env, other);
        }
    }

    /// Upstream `AliasMutationFloor.mutable_parts?` — whether `ty`'s
    /// binding can hold a mutable element: any collection member that is a
    /// container (Tuple, HashShape, literal or nominal `String`/`Array`/
    /// `Hash`/`Set`) or an untyped member. A `Tuple[1]` whose elements are
    /// all immutable scalars answers false.
    pub(crate) fn mutable_parts(&self, ty: TypeId, interner: &mut Interner) -> bool {
        self.coll_value_members(interner, ty)
            .iter()
            .any(|&m| self.mutable_member(m, interner))
    }

    fn mutable_member(&self, m: TypeId, interner: &mut Interner) -> bool {
        match interner.get(m) {
            Type::Tuple(_) | Type::HashShape(_, _) | Type::DataInstance { .. } => true,
            // A String literal is mutable; every other literal scalar
            // (Integer, Symbol, nil, true/false) is not.
            Type::Constant(rigor_types::Scalar::Str(_) | rigor_types::Scalar::BrokenStr(_)) => true,
            Type::Constant(_)
            | Type::IntegerRange { .. }
            | Type::FloatRange(_)
            | Type::Bottom
            | Type::Void => false,
            Type::Nominal { class, .. } => matches!(
                self.index.class_name_for_id(*class),
                Some("Array" | "Hash" | "Set" | "String")
            ),
            Type::Union(members) => {
                let members = members.clone();
                members
                    .iter()
                    .any(|&m| self.mutable_member(m, interner))
            }
            // An untyped or Dynamic member may hold anything — floor it.
            _ => true,
        }
    }

    /// `IndexedNarrowing.widen_mutated_slot` (`indexed_narrowing.rb:166`): a
    /// mutator call whose receiver IS a recorded slot's element — `h[k] <<
    /// x`, `h[k][j] = v`, `(h[k] ||= []) << x` — widens the recorded value
    /// as the mutator widens it, or drops the record when the widening
    /// declines. A call that may not have evaluated drops the record
    /// instead — the reference's join diverges the narrowing away.
    #[allow(clippy::too_many_arguments)]
    fn apply_slot_mutation(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        root: NodeId,
        m: &crate::flow_writes::SlotMutation,
        live: bool,
        slot_floor: bool,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        // A slot mutation inside a lexical `break` argument lands on the
        // locals-only break join — its record widening or drop never
        // propagates: `break h[:a] << 2` keeps `h[:a]`'s `"s" | 1`
        // (rigor-rs#363).
        let lookup = indexed_narrowing_key(&m.name, &m.key);
        let recorded = env.get(lookup.as_str()).copied();
        // Upstream #2677: a mutator on `name`'s element mutates the shared
        // object a copy `x = name` also holds — the copy's whole carrier
        // goes stale, not just the touched slot — but only when the copy
        // can hold a mutable element (`part_only`: `w = [1]` under
        // `w[0] << 2` does not stale `z = w`, whose `1`s are immutable).
        // Floored even when `name` itself has no slot record:
        // `f = [[1]]; g = f; f[0] << 2` stales `g` although `f[0]`
        // recorded nothing.
        self.floor_alias_linked(ast, indexed, &m.name, &m.method, m.span, true, env, interner);
        // Element mutators live in ordinary expression positions (argument
        // lists, splats), so the lenient operand path — not the strict
        // carrier mint — decides whether the call ran.
        let evaluated = self
            .path_marks(ast, root)
            .operand(m.span)
            .unwrap_or_else(|| self.path_operand_evaluated(ast, root, m.span));
        // `ElementReadWidening.widen_element_read` (element_read_widening.rb,
        // upstream #2395 / #643): a call that DID run also widens the
        // element's pin ONE STEP INSIDE the receiver local's own binding —
        // `h = {a: []}; h[:a] << 1` keeps the record shape and answers `{ a:
        // Array[Dynamic[top] | Integer] }`, where the port's element-rebind
        // floor alone would lose the whole carrier to `untyped`. The rebuild
        // runs through the port's own `widen_mutated_binding` on the element
        // at the key, so a decline leaves the binding standing exactly as
        // the reference's `widen_through_path` nil does (`a = [1]; a[0] <<
        // 2` keeps `[1]` — `Integer#<<` mutates nothing). `live` gates the
        // arm-liveness the rebind tables apply (#362): a terminated arm's
        // scope dies before the join, so its mutation rebuilds nothing.
        // The PREDICATE is the exception — it evaluates before any arm,
        // so its rebuild stays live in every arm.
        //
        // The binding half asks the STRICT position (`element_read_ran`):
        // a `rescue` modifier's body (`h[:a] << 1 rescue nil`) evaluates
        // under the lenient operand rule, but the reference joins its
        // rescue path's floored scope and stays silent, so the binding
        // floors exactly as a call that may not have run does.
        //
        // An undecided `if` arm (`slot_floor` off) JOINS its bindings
        // rather than flooring them, but a mutation the arm may have run
        // that DOES rebuild the carrier leaves the join with no answer the
        // flat env can express — the reference's join is silent (`a =
        // [[1]]; if c; a[0] << 2; end; a.w`) — so that binding floors too.
        // One the rebuild declines on stands (`a = [1]; if c; a[0] << 2;
        // end; a.w` fires `for [1]` on both: `Integer#<<` mutates nothing).
        if live {
            if evaluated && self.element_read_ran(ast, root, m.span) {
                if let Some(ty) = self.rebuild_element_carrier(ast, indexed, m, env, interner) {
                    env.insert(Rc::from(m.name.as_str()), ty);
                }
            } else if slot_floor
                || (self.literal_shape_bound(env, &m.name, interner)
                    && self.rebuild_element_carrier(ast, indexed, m, env, interner).is_some())
            {
                env.insert(Rc::from(m.name.as_str()), interner.untyped());
            }
        }
        if !evaluated {
            // The element rebind this landing replaces (upstream #2395's
            // port-side widen): a call that may not have run FLOORS the
            // receiver binding where its scope reaches the join — the
            // oracle's loop-body / `&&`-operand / rescue joins answer
            // `Dynamic` and stay silent (`while c; h[:a] << "b"; end`)
            // — and leaves it standing where the dead set proves the
            // scope dies first (a terminated arm: `if c; h[:a] << "b";
            // raise; end` keeps the literal shape on the oracle too).
            // `slot_floor` carries the CALLING arm's binding treatment:
            // the unfold `if` arm JOINS instead of flooring, so it passes
            // `false` and only its predicate's rebuild (evaluated above)
            // lands.
            env.remove(lookup.as_str());
            return;
        }
        let Some(recorded) = recorded else {
            return;
        };
        let widened = self
            .widen_mutated_binding(recorded, &m.method, &[], interner)
            .or_else(|| self.string_slot_floor(recorded, &m.method, interner));
        match widened {
            Some(ty) => {
                env.insert(Rc::from(lookup.as_str()), ty);
            }
            None => {
                env.remove(lookup.as_str());
            }
        }
    }

    /// `ElementReadWidening.widen_element_read` (element_read_widening.rb,
    /// upstream #2395 / #643) — the binding half of a slot mutation: rebuild
    /// `m`'s receiver local with the element at `m`'s key widened by the
    /// mutator, so `h = {a: []}; h[:a] << 1` rebinds `h` to `{ a:
    /// Array[Dynamic[top] | Integer] }` and `h = {a: "s"}; h[:a] << "b"`
    /// rebinds it to `{ a: String }` — the record SHAPE survives with only
    /// the touched element widened, where the port's element-rebind floor
    /// answers `untyped` and the diagnostic disappears.
    ///
    /// `element_read_path` rebuilds through element-READ chains only: the
    /// mutator's receiver must be the single-argument `[]` read the slot
    /// table's key came from. A compound index write's value (`(h[k] ||= [])
    /// << x`) and a literal `send`'s receiver are no such read — the
    /// reference widens the RECORDED slot alone there, and so does the port.
    fn rebuild_element_carrier(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        m: &crate::flow_writes::SlotMutation,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let read = match ast.get(m.id) {
            Node::Call { receiver: Some(r), .. } => *r,
            _ => return None,
        };
        match ast.get(read) {
            Node::Call { method, args, block_body, .. }
                if method == "[]" && args.len() == 1 && block_body.is_empty() => {}
            _ => return None,
        }
        let binding = *env.get(m.name.as_str())?;
        // `mutator_arg_types` — the same typed arguments the name-mutation
        // landing joins its content from, read off the env the call saw.
        let arg_types = self.mutation_arg_types(ast, indexed, m.span, &m.method, env, interner);
        let step = [key_step(&m.key)];
        self.widen_through_path(binding, &step, &m.method, &arg_types, interner)
    }

    /// `ElementReadWidening.widen_element_read` for a chain the slot table
    /// cannot express — `b[0][0] << 1`, `a.first << 1`, `h.dig(:a, 0) <<
    /// 1`, `h[k] << 1`, `a[0].map! { … }` ([`ElementReadMutation`]): the
    /// binding half of [`Self::apply_slot_mutation`] over the whole chain.
    /// A call that DID run (and whose scope reaches the join, `live`)
    /// rebuilds the root local through every step; one that may not have
    /// run floors it where `slot_floor` asks, as the rebind this landing
    /// replaces did. No slot record names a chain, so the record half is
    /// the rebind's own: every narrowing rooted at the local drops (the
    /// reference keeps them — `element_address` names no chain — and
    /// forgetting a record only ever declines).
    ///
    /// [`ElementReadMutation`]: crate::flow_writes::ElementReadMutation
    #[allow(clippy::too_many_arguments)]
    fn apply_element_read(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        root: NodeId,
        m: &crate::flow_writes::ElementReadMutation,
        live: bool,
        slot_floor: bool,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        drop_indexed_narrowings(env, &m.name);
        if !live {
            return;
        }
        let rebuild = |env: &TypeEnv, interner: &mut Interner| {
            self.element_read_rebuild(ast, indexed, m, env, interner)
        };
        // The slot landing's binding treatment (`apply_slot_mutation`): a
        // rebuild that ran lands, one that may not have run floors where
        // the calling arm floors, and in an undecided arm too when the
        // rebuild would change the carrier.
        if self.element_read_ran(ast, root, m.span) {
            if let Some(ty) = rebuild(env, interner) {
                env.insert(Rc::from(m.name.as_str()), ty);
            }
        } else if slot_floor
            || (self.literal_shape_bound(env, &m.name, interner) && rebuild(env, interner).is_some())
        {
            env.insert(Rc::from(m.name.as_str()), interner.untyped());
        }
    }

    /// `m`'s root binding rebuilt through its whole chain
    /// ([`Self::widen_through_path`]), or `None` when nothing widened.
    fn element_read_rebuild(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        m: &crate::flow_writes::ElementReadMutation,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let binding = *env.get(m.name.as_str())?;
        let arg_types = self.mutation_arg_types(ast, indexed, m.span, &m.method, env, interner);
        self.widen_through_path(binding, &m.steps, &m.method, &arg_types, interner)
    }

    /// Whether `name` is bound to a carrier [`Self::widen_through_path`]
    /// can rebuild ([`literal_shape_root`]) — the cheap gate in front of
    /// an undecided arm's would-it-change rebuild, so a binding already
    /// floored skips the argument typing.
    fn literal_shape_bound(&self, env: &TypeEnv, name: &str, interner: &Interner) -> bool {
        env.get(name).is_some_and(|&ty| literal_shape_root(interner, ty))
    }

    /// Whether the element-read mutator at `span` certainly ran by the end
    /// of `root`, for the binding half of its landing: the lenient operand
    /// rule (an argument list or a splat evaluates its children), minus
    /// either operand of a `rescue` modifier — `b[0][0] << 1 rescue nil`
    /// may raise before the mutation, and the reference's rescue-path join
    /// stays silent there. The strict [`Self::path_unconditional`] answer
    /// settles most positions; only a `Recovered` / `Jump` carrier on the
    /// path (where the two rules part) pays the modifier scan.
    fn element_read_ran(&self, ast: &LoweredAst, root: NodeId, span: rigor_parse::Span) -> bool {
        let marks = self.path_marks(ast, root);
        if marks.uncond(span).unwrap_or_else(|| self.path_unconditional(ast, root, span)) {
            return true;
        }
        marks
            .operand(span)
            .unwrap_or_else(|| self.path_operand_evaluated(ast, root, span))
            && !marks
                .rescued(span)
                .unwrap_or_else(|| ast.in_rescue_modifier_within(span, ast.get(root).span()))
    }

    /// `ElementReadWidening.widen_through_path` (element_read_widening.rb):
    /// rebuild `binding` with the element `steps` selects widened by the
    /// mutator, or `None` — the binding stands — when nothing along the
    /// path widened. The reference's own step semantics (`tuple_positions`
    /// / `hash_shape_keys`): an Integer step names one `Tuple` position —
    /// negative counts from the end, out of range (a Bignum included)
    /// selects nothing — and no `HashShape` key; a Symbol or String key
    /// names one pair of a `HashShape` (nothing when the shape lacks it)
    /// and, against a `Tuple`, no statically known position, so every one
    /// widens; an `All` step (a non-literal index) selects every position
    /// and every key. A union widens memberwise, each declining member
    /// surviving whole; any other carrier declines. At the path's end the
    /// element takes the port's `widen_mutated_binding`, whose decline is
    /// the reference's nil (`a = [1]; a[0] << 2` keeps `[1]`:
    /// `Integer#<<` mutates nothing).
    pub(crate) fn widen_through_path(
        &self,
        binding: TypeId,
        steps: &[ElementReadStep],
        method: &str,
        arg_types: &[Option<TypeId>],
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Some((step, rest)) = steps.split_first() else {
            return self.widen_mutated_binding(binding, method, arg_types, interner);
        };
        match interner.get(binding).clone() {
            Type::Tuple(elements) => {
                let size = elements.len();
                let positions: Vec<usize> = match step {
                    ElementReadStep::Index(i) => {
                        let pos = i.and_then(|i| if i < 0 { i.checked_add(size as i64) } else { Some(i) });
                        match pos {
                            Some(p) if (0..size as i64).contains(&p) => vec![p as usize],
                            _ => return None,
                        }
                    }
                    ElementReadStep::Sym(_)
                    | ElementReadStep::Str(_)
                    | ElementReadStep::BrokenStr(_)
                    | ElementReadStep::All => (0..size).collect(),
                };
                let mut out = elements.clone();
                let mut widened_any = false;
                for pos in positions {
                    if let Some(inner) = self.widen_through_path(out[pos], rest, method, arg_types, interner) {
                        out[pos] = inner;
                        widened_any = true;
                    }
                }
                widened_any.then(|| interner.intern(Type::Tuple(out)))
            }
            Type::HashShape(members, open) => {
                let selected: Vec<usize> = match step {
                    ElementReadStep::All => (0..members.len()).collect(),
                    ElementReadStep::Sym(k) => members
                        .iter()
                        .position(|mem| matches!(&mem.key, ShapeKey::Sym(s) if s == k))
                        .into_iter()
                        .collect(),
                    ElementReadStep::Str(k) => members
                        .iter()
                        .position(|mem| matches!(&mem.key, ShapeKey::Str(s) if s == k))
                        .into_iter()
                        .collect(),
                    ElementReadStep::BrokenStr(k) => members
                        .iter()
                        .position(|mem| matches!(&mem.key, ShapeKey::BrokenStr(b) if b == k))
                        .into_iter()
                        .collect(),
                    // A position names no key of a `HashShape` —
                    // `hash_shape_keys`'s `else` row.
                    ElementReadStep::Index(_) => Vec::new(),
                };
                let mut out = members.clone();
                let mut widened_any = false;
                for idx in selected {
                    if let Some(inner) = self.widen_through_path(out[idx].value, rest, method, arg_types, interner) {
                        out[idx].value = inner;
                        widened_any = true;
                    }
                }
                widened_any.then(|| interner.intern(Type::HashShape(out, open)))
            }
            // `widen_union_path`.
            Type::Union(members) => {
                let mut out: Vec<TypeId> = Vec::with_capacity(members.len());
                let mut widened_any = false;
                for member in members {
                    match self.widen_through_path(member, steps, method, arg_types, interner) {
                        Some(w) => {
                            widened_any = true;
                            out.push(w);
                        }
                        None => out.push(member),
                    }
                }
                widened_any.then(|| rigor_types::Algebra::union(interner, &out))
            }
            _ => None,
        }
    }

    /// [`PathMarks`] for `root`, through the small LRU on the typer: one DFS
    /// over `root`'s subtree recording the flag each of the three
    /// `path_*` walks would derive edge-by-edge — the same total ONE deep
    /// walk spends, then shared by every contained mutation (rigor-rs#658:
    /// the walks' shared prefixes made a `v.push(1)` × N chain cubic).
    fn path_marks(&self, ast: &LoweredAst, root: NodeId) -> std::rc::Rc<PathMarks> {
        let key = (ast.uid() as usize, root);
        {
            let mut cache = self.path_marks.borrow_mut();
            if let Some(pos) = cache.iter().position(|&(k, _)| k == key) {
                let entry = cache.remove(pos);
                let marks = entry.1.clone();
                cache.push(entry);
                return marks;
            }
        }
        let mut marks = PathMarks::default();
        // `window` is the intersection of the node's ancestors' spans: a
        // node is marked only when its own span nests inside every
        // ancestor, mirroring the recursive walks, which only descend a
        // child whose span CONTAINS `wspan`. Most Prism nodes nest, but a
        // heredoc's interpolated parts sit in the body while the
        // `InterpolatedString` node's span is the `<<~T` opener — the
        // parts escape, get no mark, and the callers' fallback then
        // reproduces the recursion's off-child answer verbatim
        // (rigor-rs#658 heredoc row: `if … #{v.push(1)} … end` used to
        // drop the mutation where the recursion minted `for Integer`).
        let mut stack = vec![(
            root,
            PathFlags { uncond: true, operand: true, writeback: false, rescued: false },
            ast.get(root).span(),
        )];
        while let Some((id, flags, window)) = stack.pop() {
            let node = ast.get(id);
            let nspan = node.span();
            // Ancestors mark before their descendants exist on the stack,
            // so `or_insert` keeps the OUTERMOST node's flags on a shared
            // span — exactly as the recursive walks stop at the first node
            // whose span is `wspan`. A node whose span escapes an
            // ancestor's gets NO mark — the fallback answers it.
            if nspan.0 >= window.0 && nspan.1 <= window.1 {
                marks.by_span.entry(nspan).or_insert(flags);
            }
            let child_window = (
                window.0.max(nspan.0),
                window.1.min(nspan.1),
            );
            let lenient = matches!(
                node,
                Node::Statements {
                    kind: StatementsKind::Recovered | StatementsKind::Jump(_),
                    ..
                }
            );
            for (child, edge) in self.flow_children(node) {
                // `path_content_writeback`'s edge test, verbatim: a
                // `Barrier`, or a body child of a `while`/`until` loop (a
                // `for` — no `predicate` — joins rather than writing back,
                // and an index-target `for` misreads as `while` without
                // the empty-index gate).
                let writeback = flags.writeback
                    || edge == FlowEdge::Barrier
                    || matches!(
                        node,
                        Node::Loop {
                            predicate: Some(_),
                            index,
                            index_writes,
                            body,
                            ..
                        } if body.contains(&child)
                            && index.is_empty()
                            && index_writes.is_empty()
                    );
                stack.push((
                    child,
                    PathFlags {
                        uncond: flags.uncond && edge == FlowEdge::Uncond,
                        operand: flags.operand && (edge == FlowEdge::Uncond || lenient),
                        writeback,
                        rescued: flags.rescued || (lenient && ast.is_rescue_modifier(id)),
                    },
                    child_window,
                ));
            }
        }
        let marks = std::rc::Rc::new(marks);
        let mut cache = self.path_marks.borrow_mut();
        if cache.len() >= 8 {
            cache.remove(0);
        }
        cache.push((key, marks.clone()));
        marks
    }

    /// Whether `wspan`'s position inside `id` sits on an all-`Uncond` descent
    /// — `f(b.unshift("s"), …)` evaluates it before the call's dispatch (yes)
    /// while `x && b.unshift("s")` may never reach it (no).
    fn path_unconditional(&self, ast: &LoweredAst, id: NodeId, wspan: rigor_parse::Span) -> bool {
        let node = ast.get(id);
        if node.span() == wspan {
            return true;
        }
        for (child, edge) in self.flow_children(node) {
            let cspan = ast.get(child).span();
            if cspan.0 <= wspan.0 && wspan.1 <= cspan.1 {
                return edge == FlowEdge::Uncond && self.path_unconditional(ast, child, wspan);
            }
        }
        // `wspan` sits inside `id` but inside no linked child — it rides
        // `id`'s own position, UNLESS the position is one the node keeps off
        // its child list and evaluates conditionally (rigor-rs#306):
        // - a `for` index target: `for h[:k] in xs` stores each element
        //   through `[]=` on `h` per iteration (`bind_for_index`), and the
        //   loop may never run — the post-loop scope joins the zero-iteration
        //   binding (`eval_for`'s `join_with_nil_injection`), so the store is
        //   conditional;
        // - a `rescue` clause's header: the exception list and the `=>`
        //   target run only when the clause fires
        //   (`bind_rescue_reference` binds inside the clause's edge). The
        //   clause's own span covers both, and its body statements already
        //   declined through their `Cond` edges above.
        match node {
            Node::Loop { index_writes, .. }
                if index_writes
                    .iter()
                    .any(|(_, s, _)| s.0 <= wspan.0 && wspan.1 <= s.1) =>
            {
                return false;
            }
            Node::BeginRescue { clauses, .. }
                if clauses
                    .iter()
                    .any(|c| c.span.0 <= wspan.0 && wspan.1 <= c.span.1) =>
            {
                return false;
            }
            _ => {}
        }
        true
    }

    /// Whether `wspan`'s position inside `id` descends through a content
    /// write-back boundary — a literal block/lambda body
    /// ([`FlowEdge::Barrier`]) or a `while`/`until` body. The reference
    /// rebinds the captured receiver on those paths
    /// (`content_writeback_block_captures` for the non-escaping-block call,
    /// `loop_content_writeback` for the iterated body), and the rebind
    /// drops every indexed narrowing rooted at it (rigor-rs#388). A
    /// `for` body (`predicate` `None`) joins scopes rather than writing
    /// back — the record an arm's own eval re-recorded survives the join,
    /// the same way an `if`/`case`/`rescue` arm keeps it.
    fn path_content_writeback(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        wspan: rigor_parse::Span,
    ) -> bool {
        let node = ast.get(id);
        if node.span() == wspan {
            return false;
        }
        for (child, edge) in self.flow_children(node) {
            let cspan = ast.get(child).span();
            if cspan.0 <= wspan.0 && wspan.1 <= cspan.1 {
                // A `for` body JOINS its scope rather than writing back
                // (`eval_for` has no `loop_content_writeback` — the arm's
                // own eval re-records the slot), so only `while`/`until`
                // count: `for` lowers its collection into `predicate` too,
                // and a `for` whose target binds no local and stores no
                // index (`for @a in xs`) misreads as `while` — a decline
                // toward silence, never a new fire.
                let writeback = edge == FlowEdge::Barrier
                    || matches!(
                        node,
                        Node::Loop {
                            predicate: Some(_),
                            index,
                            index_writes,
                            body,
                            ..
                        } if body.contains(&child)
                            && index.is_empty()
                            && index_writes.is_empty()
                    );
                return writeback || self.path_content_writeback(ast, child, wspan);
            }
        }
        false
    }

    /// The lenient sibling of [`Self::path_unconditional`] for a recovery-
    /// flagged `operand` `IndexWrite` (rigor-rs#325): the recovery collect
    /// already decided the write evaluates inline — its `Cond` edges ride a
    /// `StatementsKind::Recovered`/`Jump` carrier that flattened an arbitrary
    /// expression shape (a splat argument, a `return` operand, a `p(...)`
    /// argument list), not a real branch. An edge out of such a carrier
    /// counts as `Uncond` here; every other `Cond` — `if` arms, `&&`/`||`
    /// operands, `begin` bodies, loop bodies — still declines, so a
    /// `narrows`-flagged write records only where its stored slot can
    /// actually reach a read.
    fn path_operand_evaluated(&self, ast: &LoweredAst, id: NodeId, span: rigor_parse::Span) -> bool {
        let node = ast.get(id);
        if node.span() == span {
            return true;
        }
        // A `Recovered` / `Jump` carrier flattens evaluated operands behind
        // `Cond` edges — treated as `Uncond` here, never the other kinds
        // (`Inert` carriers hold no flagged writes at all).
        let lenient = matches!(
            node,
            Node::Statements {
                kind: StatementsKind::Recovered | StatementsKind::Jump(_),
                ..
            }
        );
        for (child, edge) in self.flow_children(node) {
            let cspan = ast.get(child).span();
            if cspan.0 <= span.0 && span.1 <= cspan.1 {
                return (edge == FlowEdge::Uncond || lenient)
                    && self.path_operand_evaluated(ast, child, span);
            }
        }
        // Same off-child-position rule `path_unconditional` applies: a `for`
        // index target or rescue header position never evaluates inline.
        match node {
            Node::Loop { index_writes, .. }
                if index_writes
                    .iter()
                    .any(|(_, s, _)| s.0 <= span.0 && span.1 <= s.1) =>
            {
                return false;
            }
            Node::BeginRescue { clauses, .. }
                if clauses
                    .iter()
                    .any(|c| c.span.0 <= span.0 && span.1 <= c.span.1) =>
            {
                return false;
            }
            _ => {}
        }
        true
    }

    /// `node`'s children in evaluation order, each flagged by the certainty
    /// its position evaluates ([`FlowEdge`]). The order feeds both
    /// [`Self::entry_children`] (positional replay to a site) and
    /// [`Self::path_unconditional`] (is an effect's position unconditional).
    // exhaustive: every variant with value children lists them in eval order.
    #[allow(clippy::too_many_lines)]
    fn flow_children(&self, node: &Node) -> Vec<(NodeId, FlowEdge)> {
        match node {
            Node::Statements {
                body,
                kind: StatementsKind::Sequence,
                ..
            } => body.iter().map(|&c| (c, FlowEdge::Uncond)).collect(),
            Node::Statements { body, .. } => {
                body.iter().map(|&c| (c, FlowEdge::Cond)).collect()
            }
            Node::Call {
                receiver,
                args,
                block_body,
                block_span,
                ..
            } => {
                let mut v: Vec<(NodeId, FlowEdge)> =
                    receiver.iter().map(|&c| (c, FlowEdge::Uncond)).collect();
                v.extend(args.iter().map(|&c| (c, FlowEdge::Uncond)));
                // A literal block body is a scope barrier (it may run more
                // than once, so its own effects widen, `closure_entry`); a `&expr`
                // block-pass is an operand evaluated before dispatch — its
                // `block_span` is `None` by construction.
                let edge = if block_span.is_some() {
                    FlowEdge::Barrier
                } else {
                    FlowEdge::Cond
                };
                v.extend(block_body.iter().map(|&c| (c, edge)));
                v
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                ..
            } => {
                let mut v = vec![(*predicate, FlowEdge::Uncond)];
                v.extend(then_body.iter().map(|&c| (c, FlowEdge::Cond)));
                v.extend(else_body.iter().map(|&c| (c, FlowEdge::Cond)));
                v
            }
            Node::Logical { left, right, .. } => {
                vec![(*left, FlowEdge::Uncond), (*right, FlowEdge::Cond)]
            }
            Node::Case {
                predicate,
                branches,
                else_body,
                ..
            } => {
                let mut v: Vec<(NodeId, FlowEdge)> =
                    predicate.iter().map(|&c| (c, FlowEdge::Uncond)).collect();
                v.extend(branches.iter().map(|&c| (c, FlowEdge::Cond)));
                v.extend(else_body.iter().map(|&c| (c, FlowEdge::Cond)));
                v
            }
            Node::When {
                conditions, body, ..
            } => conditions
                .iter()
                .chain(body.iter())
                .map(|&c| (c, FlowEdge::Cond))
                .collect(),
            Node::Loop {
                predicate, body, ..
            } => predicate
                .iter()
                .chain(body.iter())
                .map(|&c| (c, FlowEdge::Cond))
                .collect(),
            Node::BeginRescue {
                body,
                main_body,
                ensure_body,
                clauses,
                ..
            } => {
                // `main_body` is `Cond`, not `Uncond`: a `rescue` exit can
                // leave a mutation inside it unrun, and the joined
                // post-statement scope still sees the pre-mutation binding
                // (upstream probe: `begin; b.unshift("s"); rescue; nil; end;
                // b.frobnicate` is silent on the reference). Sites inside it
                // still replay in order — the flag only widens to `Dynamic`.
                let mut v: Vec<(NodeId, FlowEdge)> =
                    main_body.iter().map(|&c| (c, FlowEdge::Cond)).collect();
                let mut covered: std::collections::HashSet<NodeId> =
                    main_body.iter().copied().collect();
                covered.extend(ensure_body.iter().copied());
                for clause in clauses {
                    covered.extend(clause.body.iter().copied());
                    v.extend(clause.body.iter().map(|&c| (c, FlowEdge::Cond)));
                }
                v.extend(
                    body.iter()
                        .filter(|c| !covered.contains(c))
                        .map(|&c| (c, FlowEdge::Cond)),
                );
                v.extend(ensure_body.iter().map(|&c| (c, FlowEdge::Cond)));
                v
            }
            Node::LocalVariableWrite { value, .. }
            | Node::LocalVariableOpWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. }
            | Node::ConstantWrite { value, .. } => vec![(*value, FlowEdge::Uncond)],
            Node::MultiWrite {
                value,
                target_exprs,
                ..
            } => {
                let mut v = vec![(*value, FlowEdge::Uncond)];
                v.extend(target_exprs.iter().map(|&c| (c, FlowEdge::Uncond)));
                v
            }
            // A compound index write evaluates receiver, index arguments and
            // value in order (`eval_index_or_write` / `eval_index_write`
            // sub_eval each); its `[]=` widening is applied by the mutation
            // pass, not these edges.
            Node::IndexWrite {
                receiver: Some(r),
                indices,
                value,
                ..
            } => std::iter::once(*r)
                .chain(indices.iter().copied())
                .chain(std::iter::once(*value))
                .map(|c| (c, FlowEdge::Uncond))
                .collect(),
            // `recv.attr op= v` — `eval_attribute_compound_write` reads the
            // receiver unconditionally; the RHS is conditional under
            // `||=`/`&&=` (runs only when `recv.attr`'s truthiness requires)
            // and unconditional under `op=`. `Cond` is the safe join for all
            // three (rigor-rs#343).
            Node::AttrWrite {
                receiver, value, ..
            } => receiver
                .iter()
                .map(|&c| (c, FlowEdge::Uncond))
                .chain(std::iter::once((*value, FlowEdge::Cond)))
                .collect(),
            Node::ArrayLit { elements, .. }
            | Node::HashLit { elements, .. }
            | Node::InterpolatedString {
                parts: elements, ..
            }
            | Node::InterpolatedSymbol {
                parts: elements, ..
            }
            | Node::Return {
                values: elements, ..
            } => elements.iter().map(|&c| (c, FlowEdge::Uncond)).collect(),
            Node::Alias {
                new_name, old_name, ..
            } => vec![
                (*new_name, FlowEdge::Uncond),
                (*old_name, FlowEdge::Uncond),
            ],
            // A range evaluates each bound unconditionally in source order —
            // the reference's `OPERAND_CONTAINERS` includes `RangeNode`
            // (`eval_value_container` threads each child into the next), so
            // `(b.unshift("s"))..b.first` widens `b` before `first` types and
            // `b.first..(b.unshift("s"))` does not (rigor-rs#306).
            Node::Range { left, right, .. } => left
                .iter()
                .chain(right.iter())
                .map(|&c| (c, FlowEdge::Uncond))
                .collect(),
            // A class/module header may hold a superclass or `<<` operand;
            // read it under the same barrier as the body.
            Node::Lambda { body, .. }
            | Node::Definition { body, .. }
            | Node::ClassDef { body, .. }
            | Node::ModuleDef { body, .. } => {
                body.iter().map(|&c| (c, FlowEdge::Barrier)).collect()
            }
            _ => vec![],
        }
    }

    /// `node -> parent` over every [`Self::flow_children`] edge — the ancestor
    /// index `flow.always-raises`'s `AlwaysRaisesShield` port walks when it
    /// asks whether an enclosing `begin` may catch the proven
    /// ZeroDivisionError (rigor-rs#877). `IndexWrite`'s
    /// `receiver: None` arm adds the `indices`/`value` edges `flow_children`
    /// leaves out (flow order never reaches them, but structurally they are
    /// still the write's children).
    pub fn ancestor_map(
        &self,
        ast: &LoweredAst,
    ) -> std::collections::HashMap<NodeId, NodeId> {
        let mut parents = std::collections::HashMap::new();
        for (id, node) in ast.iter() {
            for (child, _) in self.flow_children(node) {
                parents.insert(child, id);
            }
            if let Node::IndexWrite {
                receiver: None,
                indices,
                value,
                ..
            } = node
            {
                for &child in indices.iter().chain(std::iter::once(value)) {
                    parents.insert(child, id);
                }
            }
        }
        parents
    }

    /// One statement of [`Self::build_toplevel_check_env`]: a direct write binds
    /// as [`Self::bind_statement`] does, after widening the rebinds and
    /// receiver mutations nested in its value (`x = xs.each { |e| w = e }`,
    /// `y = (a << 1)`); any other statement widens every rebind inside it and
    /// applies the contained `local.<mutator>` calls.
    ///
    #[allow(clippy::too_many_arguments)]
    fn bind_check_statement(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &mut TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
        floor: bool,
    ) {
        self.bind_check_statement_effects(ast, id, env, effects, indexed, dead, interner, floor);
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_check_statement_effects(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &mut TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
        floor: bool,
    ) {
        // The statement-entry scope for the after-statement floor's
        // refinement-keep rule, captured before any binding below mutates
        // `env` (built only when a local holds a literal shape).
        let floor_before = if floor {
            self.check_floor_before_scope(interner, env)
        } else {
            None
        };
        // A non-sequenced node whose operands may run a plain reader is
        // evaluated with `$_` already forgotten (`LastLine`'s
        // `forget_last_line_first?`); a read before the reader pays the
        // same conservative cost upstream documents.
        let last_line_sequenced = Self::last_line_sequenced(ast.get(id));
        if !last_line_sequenced {
            self.forget_last_line_reader(ast, id, env, interner);
        }
        // rigor-rs#891 — a sigilled write (`@x`/`@@c`/`$g`) at a position
        // this statement does not run unconditionally must not leave the
        // name's earlier binding live: the reference joins the construct's
        // arms (`@x = "s"; if c; @x = 1; end` reads `"s" | 1`), a join the
        // flat env cannot reproduce — decline instead, before any arm
        // re-binds the write it OWNS. Only a binding the env already holds
        // can go stale; an unbound name stays unbound (its `untyped` read
        // is already the decline). A write the dead set proves never runs
        // (a folded-dead arm) keeps the entry binding — so does one inside
        // an inert (`defined?`) or blocked carrier and one in a nested
        // `def`/`class`/`module` body, all pre-filtered by the table.
        //
        // One exemption: a fixpoint-modeled `while`/`until` loop JOINS its
        // body's tracked ivar writes with the entry binding (the `Loop`
        // arm's continuation, the `@x = "s"; while c; @x = 1; end` →
        // `"s" | 1` row), so pre-widening one would poison the fixpoint's
        // entry seed and kill the join. Skip exactly the tracked names
        // (rigor-rs#639's `rebindable_ivar?` set — a name the fixpoint
        // does not track is never bound at entry, so its widen was a
        // no-op); everything else the body writes (an untracked global, a
        // jump-loop's ivar) keeps the widen.
        let loop_tracked: Option<Vec<String>> = match ast.get(id) {
            Node::Loop { body, kind, .. } => {
                use crate::def_local_marks::ExitKind as K;
                let marks = self.def_local_marks(ast);
                let lspan = ast.get(id).span();
                let jumps = marks.has_exit_within(lspan, &[K::Break, K::Next, K::Redo, K::Retry]);
                let once = matches!(
                    kind,
                    rigor_parse::LoopKind::While { begin_modifier: true }
                        | rigor_parse::LoopKind::Until { begin_modifier: true }
                );
                if jumps || once || matches!(kind, rigor_parse::LoopKind::For) {
                    None
                } else {
                    crate::def_local_marks::body_span(ast, body)
                        .map(|bs| self.loop_tracked_names(ast, env, &marks, bs).0)
                }
            }
            _ => None,
        };
        {
            let span = ast.get(id).span();
            let untyped = interner.untyped();
            for (wspan, name) in self.sigilled_writes(ast).iter() {
                if !(span.0 <= wspan.0 && wspan.1 <= span.1 && dead.write_reaches(ast, *wspan, (span.1, span.1))) {
                    continue;
                }
                // `$!`/`$@` writes inside a rescue begin never escape it:
                // `ErrorInfo.restore` puts the entry binding back as the
                // begin exits. Treating them as conditional writes here
                // would destroy that entry before the restore.
                if self.restored_error_info_write(ast, span, *wspan, name) {
                    continue;
                }
                if loop_tracked.as_ref().is_some_and(|tracked| tracked.contains(name)) {
                    continue;
                }
                if let Some(ty) = env.get_mut(name.as_str()) {
                    *ty = untyped;
                }
            }
        }
        match ast.get(id) {
            Node::LocalVariableWrite { value, .. } | Node::MultiWrite { value, .. } => {
                let vspan = ast.get(*value).span();
                widen_flow_writes(effects.rebinds_within(vspan), vspan, env, interner);
                self.drop_indexed_rebinds(effects.rebinds_within(vspan), vspan, indexed, env);
                self.widen_mutated_locals(
                    ast, effects.mutations_within(vspan), indexed, dead, true, *value, vspan, env, interner,
                );
                // The write's value is a Logical: its LEFT operand always
                // runs, so a write directly in it binds — `x = (v = 1) || 2`
                // reads `v : 1` (`eval_and_or`'s `left_scope`). The right
                // operand's writes stay widened above: the reference
                // nil-injects them (`v : 2 | nil`), a receiver whose nil
                // arm the check surface declines on every probed row.
                if let Node::Logical { left, .. } = ast.get(*value) {
                    let left = *left;
                    self.bind_statement(ast, left, env, interner);
                }
                self.bind_statement(ast, id, env, interner);
                // An `h[k]` index target stores through `[]=` on the POST-binding
                // scope — `swap, swap[:a] = swap, 1` stores into the object `swap`
                // was just bound to — so the reference widens each receiver AFTER
                // `MultiTargetBinder` applies (`eval_multi_write`, rigor-rs#134).
                // Widening by the TARGET span mints the unconditional carrier
                // (`path_unconditional` reaches it through `target_exprs`),
                // as a straight-line `h[k] = v` gets.
                if let Node::MultiWrite { targets, .. } = ast.get(id) {
                    for (_, tspan, _) in targets.index_writes() {
                        self.widen_mutated_locals(
                            ast, effects.mutations_within(tspan), indexed, dead, true, id, tspan, env, interner,
                        );
                    }
                }
            }
            // Only a real statement sequence is straight-line code. A recovery
            // carrier (a `rescue` modifier, `super(…)`, …) runs its writes
            // conditionally or out of order, so it widens; an inert one
            // (`defined?`, `END`, `BEGIN`) has no writes in `rebinds` and so
            // changes nothing (rigor-rs#153).
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                for &s in body {
                    self.bind_check_statement(ast, s, env, effects, indexed, dead, interner, true);
                }
            }
            // rigor-rs#368 — `live_branch_for_if`: a certainty-folded
            // `if`/`unless` runs ONE arm unconditionally, so its writes must
            // BIND their values, not widen (`x = nil; unless x; x = "s"; end;
            // x.w` fires `for "s"` on the oracle). The folded-dead arm's
            // writes and mutations never reach the continuation.
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => {
                let span = ast.get(id).span();
                match crate::version_guard::guard_truthiness(ast, *predicate)
                    .or_else(|| self.expr_truthiness(ast, *predicate, &mut Vec::new()))
                {
                    Some(truthy) => {
                        let live = if truthy != *is_unless {
                            then_body.clone()
                        } else {
                            else_body.clone()
                        };
                        // rigor-rs#942 — `eval_if`/`eval_unless` return
                        // the live arm's scope UNLESS the body arm
                        // unconditionally exits AND there is no else
                        // (`branch_terminates?(node.statements, live_type)
                        // && node.subsequent.nil?`,
                        // statement_evaluator.rb:2302; `… &&
                        // node.else_clause.nil?`, :2336). `then_body` is
                        // `node.statements` under both keywords, and an
                        // else clause — even an empty `else; end` — keeps
                        // `else_body` non-empty (it lowers to one
                        // carrier), so `is_empty` reads
                        // `subsequent.nil?`/`else_clause.nil?` exactly. A
                        // live ELSE arm therefore never drops: `if
                        // false; else; x << "b"; raise; end` answers
                        // `for String` on the oracle, and a terminated
                        // then arm beside an else keeps its writes
                        // (`if true; x = "s"; raise; else; y = 1; end`
                        // answers `for "s"`).
                        let arm_terminates = else_body.is_empty()
                            && crate::class_narrowing::branch_terminates(self, ast, then_body);
                        // The dropped arm's own writes and mutations
                        // contribute nothing to the post-`if` env — its
                        // scope never reaches the join (`x = "a"; if
                        // true; x = "s"; raise; end` keeps `"a"`) — so
                        // exclude the live statements' spans from both
                        // tables' slices on top of the dead-set filter.
                        let live_stmt_spans: Vec<rigor_parse::Span> =
                            live.iter().map(|&s| ast.get(s).span()).collect();
                        let dropped_scope = |w: rigor_parse::Span| {
                            arm_terminates
                                && live_stmt_spans
                                    .iter()
                                    .any(|ls| ls.0 <= w.0 && w.1 <= ls.1)
                        };
                        // Only the effects INSIDE the `if`'s span are ever
                        // applied — every consumer below keeps the span
                        // check — so the tables' span slice replaces the
                        // whole-table scan (rigor-rs#424).
                        let live_rebinds: Vec<_> = effects
                            .rebinds_within(span)
                            .filter(|(w, _)| {
                                dead.write_reaches(ast, *w, (span.1, span.1))
                                    && !dropped_scope(*w)
                            })
                            .cloned()
                            .collect();
                        let live_mutations: Vec<_> = effects
                            .mutations_within(span)
                            .filter(|(w, _, m, _)| {
                                dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                                    && !dropped_scope(*w)
                            })
                            .cloned()
                            .collect();
                        // Replay the live arm on the ENTRY env first: an
                        // op-write's fold (`x += 3` ⇒ `4`, rigor-rs#694) and
                        // a self-reading write (`x = x + 1` ⇒ `2`) need the
                        // pre-widen binding `widen_flow_writes` destroys.
                        // Names whose only write sits in a position
                        // `bind_statement` cannot see (a nested conditional,
                        // an index target) keep the widened decline — their
                        // replay binding equals the entry's, so they never
                        // reach the overlay.
                        //
                        // Each statement's own mutations land on `replay`
                        // FIRST, positionally — a pin the arm mutates
                        // (`s << "d"; s += "e"`) must not fold a stale
                        // literal into a `Constant` the runtime never
                        // produces (`"abce"` for `"abcde"` minted `for 1`
                        // downstream where the oracle stays silent —
                        // rigor-rs#694 review).
                        let before = env.clone();
                        let mut replay = env.clone();
                        // The predicate evaluates BEFORE the fold decision —
                        // its mutations are the one `Uncond` descent from the
                        // `if` and land rooted there, ahead of the body
                        // statements on both envs (`if (s << "d"); t = s;
                        // end` widens `s` before the body binds `t`).
                        let pspan = ast.get(*predicate).span();
                        self.widen_mutated_locals(
                            ast, live_mutations.iter(), indexed, dead, true, id, pspan, &mut replay, interner,
                        );
                        // rigor-rs#362's folded twin: a TERMINATED live arm's
                        // scope dies at the join, so its mutations contribute
                        // nothing to the post-`if` binding (`s = "abc"; if
                        // true; s << "d"; raise; end` keeps `"abc"` on the
                        // oracle) — the `dropped_scope` filter above already
                        // excluded the whole arm's writes and mutations, and
                        // the fused replay below skips it. The predicate
                        // above still lands: it evaluated before the arm did
                        // (`if (s << "d"); raise; end` widens `s` on the
                        // oracle too).
                        if !arm_terminates {
                            self.bind_live_arm_stmts(
                                ast, &live, &live_mutations, &mut replay, effects, indexed, dead, interner,
                            );
                        }
                        widen_flow_writes(live_rebinds.iter(), span, env, interner);
                        self.drop_indexed_rebinds(live_rebinds.iter(), span, indexed, env);
                        // The env-side landing keeps the per-statement
                        // rooting: it exists for the scope effects the
                        // replay's env clone cannot carry back (the
                        // indexed-record drops, the `||=` stored slot), and
                        // a mutation whose widening DECLINES must not floor
                        // the binding the overlay then leaves standing
                        // (`x, y = 1, "s"; x << "b"` keeps `1` on the
                        // oracle, rigor-rs#774). The predicate lands first,
                        // exactly as it does on the replay.
                        self.widen_mutated_locals(
                            ast, live_mutations.iter(), indexed, dead, true, id, pspan, env, interner,
                        );
                        if !arm_terminates {
                            self.bind_live_arm_stmts(
                                ast, &live, &live_mutations, env, effects, indexed, dead, interner,
                            );
                        }
                        for (name, ty) in replay.iter() {
                            if before.get(&**name) != Some(ty) {
                                env.insert(name.clone(), *ty);
                            }
                        }
                    }
                    None => {
                        // rigor-rs#362 — a non-folded `if`'s terminated arm
                        // still evaluates but its scope dies at the join:
                        // its writes must not widen the post-`if` env.
                        // Same in-span slice as the folded arm above —
                        // `widen_*`/`drop_*`/`if_scope_join_ty` only ever read
                        // the inside-`span` entries (rigor-rs#424).
                        let exited_info = self.if_exited_arm(ast, then_body, else_body);
                        let exited_known: Vec<String> = exited_info
                            .map(|(arm, _, continuation)| {
                                let own = crate::exited_arm_locals::own_names(ast, arm);
                                let continuation_own =
                                    crate::exited_arm_locals::own_names(ast, continuation);
                                own.into_iter()
                                    .filter(|name| {
                                        env.contains_key(name.as_str())
                                            || continuation_own.contains(name)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let live_rebinds: Vec<_> = effects
                            .rebinds_within(span)
                            .filter(|(w, _)| dead.write_reaches(ast, *w, (span.1, span.1)))
                            .cloned()
                            .collect();
                        let live_mutations = effects.mutations_within(span).filter(
                            |(w, _, m, _)| {
                                dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                            },
                        );
                        // rigor-rs#443 — the post-`if` env JOINS a conditional
                        // write's value with the entry type, not a blanket
                        // `Dynamic`: `v = nil if p` on `v = nil` keeps `nil`
                        // and `v.zz` fires `for nil` on the oracle; a write
                        // whose value disagrees with the entry (`v = "s"`)
                        // unions into a decline-side type. Each arm
                        // contributes its exit binding of the name, or the
                        // entry binding when it wrote nothing
                        // ([`Self::if_scope_join_ty`]).
                        let mut seen_names = Vec::new();
                        for (wspan, name) in &live_rebinds {
                            if !(span.0 <= wspan.0 && wspan.1 <= span.1) {
                                continue;
                            }
                            if seen_names.iter().any(|n| n == name) {
                                continue;
                            }
                            seen_names.push(name.clone());
                            // rigor-rs#951 — the join of BOTH arms' exit
                            // scopes, each arm read in statement order with
                            // a nested `if`/elsif contributing its own arm
                            // join, not the lexically-last write.
                            let u = interner.untyped();
                            let entry_ty = env.get(name.as_str()).copied().unwrap_or(u);
                            // rigor-rs#998 — the arms evaluate from the
                            // POST-PREDICATE binding: a write inside the
                            // predicate (`if (x = rand) > 0`) is the scope
                            // both arms start from (`eval_if`'s
                            // `eval_with_edges`), so the pre-`if` binding
                            // stands in only for a predicate that never
                            // wrote the name.
                            let arm_entry = self
                                .node_scope_ty(ast, env, *predicate, name, entry_ty, interner, false)
                                .unwrap_or(entry_ty);
                            let j = self.if_scope_join_ty(
                                ast, env, *is_unless, then_body, else_body, name, arm_entry, interner, false,
                            );
                            drop_indexed_narrowings(env, name);
                            env.insert(Rc::from(name.as_str()), j);
                        }
                        self.drop_indexed_rebinds(live_rebinds.iter(), span, indexed, env);
                        // `slot_floor: false` — this arm's binding treatment
                        // is the #443 JOIN above, not a floor: a name an
                        // arm only MUTATES (never writes) joins back to its
                        // entry binding (`c = [1].empty?; h = {a: "s"}; if c;
                        // h[:a] << "b"; end; h.w` fires `for { a: "s" }` on
                        // the oracle — the join leaves `h` alone, and so
                        // must the slot landing (rigor-rs#774).
                        self.widen_mutated_locals(
                            ast, live_mutations, indexed, dead, false, id, span, env, interner,
                        );
                        let exited = exited_info.map(|(arm, certain, _)| (arm, certain));
                        self.bind_if_exited(
                            ast,
                            id,
                            exited,
                            &exited_known,
                            env,
                            effects,
                            indexed,
                            dead,
                            interner,
                        );
                    }
                }
            }
            // rigor-rs#368 — `live_rescue_results` (`statement_evaluator.rb:1351`):
            // a rescue arm `branch_terminates?` drops contributes NO scope to
            // the post-`begin` join, so its writes do not widen the
            // continuation either (`begin 1 rescue x = "s" raise end; x.w`
            // fires `for 1` on the oracle — `x` keeps its pre-begin binding).
            Node::BeginRescue {
                body,
                main_body,
                clauses,
                ensure_body,
                has_else,
                ..
            } if !clauses.is_empty() => {
                let span = ast.get(id).span();
                let (body, main_body, clauses, ensure_body, has_else) = (
                    body.clone(),
                    main_body.clone(),
                    clauses.clone(),
                    ensure_body.clone(),
                    *has_else,
                );
                // rigor-rs#965 — the post-scope is `eval_begin`'s join of
                // the primary path and every LIVE rescue arm, not a flat
                // widen. The same replay carries a retrying begin's second
                // walk (rigor-rs#1031).
                let live_mutations: Vec<_> = effects
                    .mutations_within(span)
                    .filter(|(w, _, m, _)| {
                        dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                    })
                    .cloned()
                    .collect();
                self.bind_live_begin_rescue(
                    ast,
                    id,
                    &body,
                    &main_body,
                    &clauses,
                    &ensure_body,
                    has_else,
                    &live_mutations,
                    env,
                    effects,
                    indexed,
                    dead,
                    interner,
                );
            }
            Node::Loop { predicate, body, kind, .. } => {
                use crate::def_local_marks::ExitKind as K;
                let span = ast.get(id).span();
                let (predicate, body, kind) = (*predicate, body.clone(), *kind);
                let marks = self.def_local_marks(ast);
                let jumps =
                    marks.has_exit_within(span, &[K::Break, K::Next, K::Redo, K::Retry]);
                let once = matches!(
                    kind,
                    rigor_parse::LoopKind::While { begin_modifier: true }
                        | rigor_parse::LoopKind::Until { begin_modifier: true }
                );
                // The continuation criterion reads the entry env — after
                // `widen_flow_writes` every tracked name is pre-declined and
                // the replay would always answer "converged" — and lands on
                // the post-widen env so a body write to a non-suspect name
                // survives (rigor-rs#638).
                let entry = env.clone();
                let cont = if !(jumps || once || matches!(kind, rigor_parse::LoopKind::For)) {
                    self.loop_continuation(ast, &entry, predicate, kind, &body, interner)
                } else if !matches!(kind, rigor_parse::LoopKind::For) {
                    // rigor-rs#639 — the join stays declined for a
                    // jump/`begin…end while` body, but the structural cap
                    // check still runs (a static scan needs no replay).
                    self.loop_cap_widening(ast, &entry, &body, interner)
                        .map(|(tracked, suspect)| LoopContinuation::Structural(tracked, suspect))
                } else {
                    None
                };
                let live_rebinds: Vec<_> = effects
                    .rebinds_within(span)
                    .filter(|(w, _)| dead.write_reaches(ast, *w, (span.1, span.1)))
                    .cloned()
                    .collect();
                let live_mutations = effects.mutations_within(span).filter(|(w, _, m, _)| {
                    dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                });
                widen_flow_writes(live_rebinds.iter(), span, env, interner);
                self.drop_indexed_rebinds(live_rebinds.iter(), span, indexed, env);
                self.widen_mutated_locals(ast, live_mutations, indexed, dead, true, id, span, env, interner);
                // rigor-rs#958 — a jump-loop's floor drops the if-arm join
                // the reference's `join_break_scopes` keeps (`x = "a"; while
                // c; if d; x = "s"; else; break; end; end` reads `"a" | "s"`
                // on the oracle). Overlay each rebound name's body-scope
                // join (the same arm walk the `If` arm uses) with the
                // 0-iteration entry, BEFORE the cap so a compounding write
                // still sheds. An unmodelled write keeps the floor.
                if jumps && !once && !matches!(kind, rigor_parse::LoopKind::For) {
                    let mut seen_names: Vec<String> = Vec::new();
                    for (_wspan, name) in &live_rebinds {
                        if seen_names.iter().any(|n| n == name) {
                            continue;
                        }
                        seen_names.push(name.clone());
                        let u = interner.untyped();
                        let entry_ty = entry.get(name.as_str()).copied().unwrap_or(u);
                        if Self::type_has_decline(interner, entry_ty) {
                            continue;
                        }
                        let Some(body_ty) = self.arm_scope_ty(
                            ast, &entry, &body, name, entry_ty, interner, true,
                        ) else {
                            continue;
                        };
                        if Self::type_has_decline(interner, body_ty) || body_ty == entry_ty {
                            // Equal to the entry means the arm walk dropped a
                            // terminating write the jump sinks do not recover
                            // (a `return`/`raise`-terminated arm — a
                            // `next`/`break`-terminated one now JOINS through
                            // the `jump_join` walk, rigor-rs#1044). Overlaying
                            // it would re-pin the pre-loop type and FP
                            // (`w.even?` for String, rigor-rs#133).
                            continue;
                        }
                        let j = rigor_types::Algebra::join(interner, entry_ty, body_ty);
                        drop_indexed_narrowings(env, name);
                        env.insert(Rc::from(name.as_str()), j);
                    }
                }
                match cont {
                    Some(LoopContinuation::Fixpoint(bindings)) => {
                        for (n, ty) in bindings {
                            env.insert(Rc::from(n.as_str()), ty);
                        }
                    }
                    Some(LoopContinuation::Structural(tracked, suspect)) => {
                        self.apply_loop_cap_widen(env, &tracked, &suspect, interner);
                    }
                    None => {}
                }
            }
            // `x <op>= v` binds the fold of its entry binding and `v` — the
            // same memberwise answer `replay_one`'s arm gives the per-def
            // env: `x += 3` on `x = 1` is `4`, `x ||= 5` on `x = nil` is `5`,
            // and a fold past `INTEGER_FOLD_BIT_LIMIT` mints the widened
            // `Nominal[Integer]` (rigor-rs#694). Anything the fold cannot
            // decide (`untyped` entry, non-constant operand, a fold the port
            // lacks) lands on `untyped` — the widen `other =>` used to give
            // every op-write.
            Node::LocalVariableOpWrite { name, value, op, .. } => {
                // The `replay_one` guards: a write inside a position whose
                // post-scope is discarded, or to a name a closure within
                // binds, binds nothing — the entry binding stands.
                if !ast.in_blocked_carrier(ast.get(id).span()) && !ast.closure_bound_names(id).contains(name)
                {
                let (name, value, op) = (name.clone(), *value, op.clone());
                let vspan = ast.get(value).span();
                // `compound_eval` reads `current_type` from the ENTRY scope
                // BEFORE the rvalue's effects land: `x += (x = 2)` is
                // `1 + 2` → `for 3` on the oracle, not the widened carrier
                // an early `widen_flow_writes` would leave (rigor-rs#694
                // review, Q1).
                let entry_ty = env.get(name.as_str()).copied();
                widen_flow_writes(effects.rebinds_within(vspan), vspan, env, interner);
                self.drop_indexed_rebinds(effects.rebinds_within(vspan), vspan, indexed, env);
                self.widen_mutated_locals(
                    ast,
                    effects.mutations_within(vspan),
                    indexed, dead, true,
                    id,
                    vspan,
                    env,
                    interner,
                );
                let v_ty = self.type_of(ast, value, env, interner);
                let new_ty = match entry_ty {
                    Some(entry) => self.op_write_result(ast, id, entry, &op, value, v_ty, env, interner),
                    None => interner.untyped(),
                };
                drop_indexed_narrowings(env, &name);
                env.insert(Rc::from(name.as_str()), new_ty);
                }
            }
            // A straight-line sigilled write binds the flat env — the read
            // side (`type_of`'s `VariableRead` arm) has always keyed these
            // names, but only the sig-gen replay ever wrote them
            // (rigor-rs#548), so `check` read `untyped`. The value's LOCAL
            // rebinds/mutations keep the plain-write arm's treatment (widen
            // inside the value span), and the sigilled pre-step above already
            // declined every conditional sigilled write this statement holds.
            Node::InstanceVariableWrite { value, .. } | Node::VariableWrite { value, .. } => {
                let vspan = ast.get(*value).span();
                widen_flow_writes(effects.rebinds_within(vspan), vspan, env, interner);
                self.drop_indexed_rebinds(effects.rebinds_within(vspan), vspan, indexed, env);
                self.widen_mutated_locals(
                    ast, effects.mutations_within(vspan), indexed, dead, true, *value, vspan, env, interner,
                );
                self.bind_statement(ast, id, env, interner);
            }
            // A bare `&&`/`||`/`and`/`or` STATEMENT (`x = [1] or [2]`):
            // the left operand always runs, so a write directly in it binds
            // its value (`eval_and_or`'s `left_scope`); the right operand's
            // writes stay widened — the reference nil-injects them, and
            // every probed right-write row is check-silent there, so the
            // decline is the safe side.
            Node::Logical { left, .. } => {
                let span = ast.get(id).span();
                let live_rebinds: Vec<_> = effects
                    .rebinds_within(span)
                    .filter(|(w, _)| dead.write_reaches(ast, *w, (span.1, span.1)))
                    .cloned()
                    .collect();
                let live_mutations = effects.mutations_within(span).filter(|(w, _, m, _)| {
                    dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                });
                widen_flow_writes(live_rebinds.iter(), span, env, interner);
                self.drop_indexed_rebinds(live_rebinds.iter(), span, indexed, env);
                self.widen_mutated_locals(ast, live_mutations, indexed, dead, true, id, span, env, interner);
                self.bind_statement(ast, *left, env, interner);
            }
            // rigor-rs#954 — `eval_case`'s scope join
            // (`join_case_branch_scopes`) applies to a `case` at ANY
            // statement position, not only inside a folded arm: every
            // live branch's exit scope joins with nil-injection. The
            // arm-replay helper does the whole-span decline itself, so
            // the `other` arm's treatment is folded into it.
            Node::Case { .. } => {
                let span = ast.get(id).span();
                let live_mutations: Vec<_> = effects
                    .mutations_within(span)
                    .filter(|(w, _, m, _)| {
                        dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                    })
                    .cloned()
                    .collect();
                self.bind_live_arm_case(
                    ast, id, &live_mutations, env, effects, indexed, dead, interner,
                );
            }
            other => {
                let span = other.span();
                // rigor-rs#362 — the `if`/`begin` arms above already filter
                // through `dead.write_reaches`; every other statement kind
                // (`case`, `&&`/`||`, a `while` holding a terminated arm)
                // needs the same drop: a write inside an
                // evaluated-but-join-dropped position must not widen the
                // post-statement scope.
                let live_rebinds: Vec<_> = effects
                    .rebinds_within(span)
                    .filter(|(w, _)| dead.write_reaches(ast, *w, (span.1, span.1)))
                    .cloned()
                    .collect();
                let live_mutations = effects.mutations_within(span).filter(|(w, _, m, _)| {
                    dead.mutation_reaches(ast, *w, (span.1, span.1), is_content_mutator(m))
                });
                widen_flow_writes(live_rebinds.iter(), span, env, interner);
                self.drop_indexed_rebinds(live_rebinds.iter(), span, indexed, env);
                self.widen_mutated_locals(ast, live_mutations, indexed, dead, true, id, span, env, interner);
            }
        }
        // A sequenced construct's own statements rebind precisely where
        // they run; once the construct joins, a reader on ANY path still
        // proves nothing about the line (and a path before the reader may
        // be the one that left), so the binding does not survive past it.
        if last_line_sequenced {
            self.forget_last_line_reader(ast, id, env, interner);
        }
        // ADR-135 S3 (#3541, #3578) — the unmodelled-use floor after the
        // statement (the flat check env's half; the evaluator carries it on
        // its Scope for closures and method bodies). Not at an operand child:
        // a later operand of one statement still reads the pre-floor binding.
        if floor {
            self.check_floor_env(ast, interner, id, env, dead, floor_before.as_ref());
        }
    }

    /// Which arm of an undecided `if`/`unless` exits (`ExitedArmLocals.bind`,
    /// upstream #3118 / #4091), with the continuation arm for the flat env's
    /// stale-placeholder cleanup. Precedence: a terminating body with no else,
    /// a terminating else beside a body, or a body `branch_certainly_exits?`
    /// beside an else.
    fn if_exited_arm<'a>(
        &self,
        ast: &LoweredAst,
        then_body: &'a [NodeId],
        else_body: &'a [NodeId],
    ) -> Option<(&'a [NodeId], bool, &'a [NodeId])> {
        if else_body.is_empty()
            && !then_body.is_empty()
            && crate::class_narrowing::branch_terminates(self, ast, then_body)
        {
            Some((
                then_body,
                crate::class_narrowing::branch_certainly_exits(self, ast, then_body),
                &[],
            ))
        } else if !then_body.is_empty()
            && !else_body.is_empty()
            && crate::class_narrowing::value_branch_terminates(self, ast, else_body)
        {
            Some((
                else_body,
                crate::class_narrowing::branch_certainly_exits(self, ast, else_body),
                then_body,
            ))
        } else if !else_body.is_empty()
            && crate::class_narrowing::branch_certainly_exits(self, ast, then_body)
        {
            Some((then_body, true, else_body))
        } else {
            None
        }
    }

    /// The exited-arm binding of an undecided `if`/`unless` (`ExitedArmLocals.bind`,
    /// upstream #3118 / #4091). The names the arm alone declares read `nil`
    /// when it certainly exits, and `arm_type | nil` when only its `Bot` type
    /// terminated it (a `bot`-typed helper). Names the continuation already
    /// binds keep their binding; a re-entrant branch
    /// (`ReentrantBranches.straight?`) binds nothing.
    #[allow(clippy::too_many_arguments)]
    fn bind_if_exited(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        exited: Option<(&[NodeId], bool)>,
        known: &[String],
        env: &mut TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
    ) {
        let Some((arm, certain)) = exited else {
            return;
        };
        let own = crate::exited_arm_locals::own_names(ast, arm);
        let untyped = interner.untyped();
        for name in &own {
            if !known.contains(name)
                && env.get(name.as_str()) == Some(&untyped)
            {
                env.remove(name.as_str());
            }
        }
        let mut arm_env = env.clone();
        self.bind_live_arm_stmts(ast, arm, &[], &mut arm_env, effects, indexed, dead, interner);
        crate::exited_arm_locals::bind_env(
            self, ast, id, arm, env, &arm_env, certain, interner,
        );
    }

    /// The post-`if` binding of `name` for an undecided `if`/`unless`
    /// (rigor-rs#443, #942, #951): `eval_if`/`eval_unless` evaluate both
    /// arms from the entry scope and `if_join` joins the two exit scopes.
    /// Each arm's exit binding is [`Self::arm_scope_ty`]; `entry` is the
    /// binding the arms START from — the post-predicate binding a caller
    /// computes via [`Self::node_scope_ty`] (`eval_if`'s `eval_with_edges`,
    /// rigor-rs#998) — standing in for an arm that wrote nothing.
    ///
    /// The drops are PHYSICAL (`node.statements` is the port's `then_body`
    /// under both keywords; `subsequent`/`else_clause` is `else_body`): the
    /// body arm terminating beside NO else returns the other edge's scope —
    /// the ENTRY binding (its writes never reach the join — rigor-rs#451
    /// review); an else arm terminating beside a body returns the body's
    /// scope alone (the else is an `ElseNode`/elsif `subsequent`, which only
    /// its TYPE can terminate — rigor-rs#966); and `if_join` returns the
    /// else's scope only for a body arm `branch_certainly_exits?` — the
    /// strict test, so a `begin`/`rescue` or a `Bot`-typed arm still joins.
    /// Anything else joins both scopes.
    ///
    /// `jump_join` is set only for the jump-loop overlay's walk
    /// (rigor-rs#1044): an arm whose termination is EXCLUSIVELY a
    /// `next`/`break` jump ([`crate::class_narrowing::branch_jump_exits`])
    /// then JOINS instead of dropping — the jump's sink scope reaches the
    /// reference's `join_break_scopes` / iteration-exit join, so its writes
    /// are not dead the way a `return`/`raise`-terminated arm's are.
    #[allow(clippy::too_many_arguments)]
    fn if_scope_join_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        is_unless: bool,
        then_body: &[NodeId],
        else_body: &[NodeId],
        name: &str,
        entry: TypeId,
        interner: &mut Interner,
        jump_join: bool,
    ) -> TypeId {
        let then_ty = self.arm_scope_ty(ast, env, then_body, name, entry, interner, jump_join).unwrap_or(entry);
        let else_ty = self.arm_scope_ty(ast, env, else_body, name, entry, interner, jump_join).unwrap_or(entry);
        // A jump-terminated arm keeps the drop UNLESS the overlay's
        // jump-join mode applies to it — the cancellation never widens a
        // non-loop `if`'s join, where `jump_join` is always false.
        // `jump_joins` is true exactly when the drop is CANCELLED: the
        // arm's termination is exclusively a `next`/`break` whose sink
        // scope the reference joins back.
        let jump_joins = |body: &[NodeId]| {
            jump_join && crate::class_narrowing::branch_jump_exits(ast, body)
        };
        if else_body.is_empty()
            && !then_body.is_empty()
            && crate::class_narrowing::branch_terminates(self, ast, then_body)
            && !jump_joins(then_body)
        {
            entry
        } else if !then_body.is_empty()
            && !else_body.is_empty()
            && crate::class_narrowing::value_branch_terminates(self, ast, else_body)
            && !jump_joins(else_body)
        {
            then_ty
        } else if !else_body.is_empty()
            && crate::class_narrowing::branch_certainly_exits(self, ast, then_body)
            && !jump_joins(then_body)
        {
            else_ty
        } else if is_unless {
            rigor_types::Algebra::join(interner, else_ty, then_ty)
        } else {
            rigor_types::Algebra::join(interner, then_ty, else_ty)
        }
    }

    /// The exit binding of `name` after one arm of an undecided `if`, read
    /// statement by statement from `entry`, or `None` when the arm never
    /// writes it. A statement that is itself an `if`/`unless`/elsif
    /// contributes its own scope join from the binding so far (rigor-rs#951
    /// — `if a; x = "s"; elsif b; x = "t"; else; x = "u"; end` answers
    /// `"s" | "t" | "u"`, not the lexically-last write's `"s" | "u"`); a
    /// certainty-folded one contributes its live arm alone, as
    /// `live_branch_for_if` evaluates it. Any other statement contributes
    /// the LAST write of `name` inside it, typed from its node kind: a plain
    /// `v = e` yields `type_of(e)`, an `op=` yields `op_write_result(binding
    /// so far, op, e)` (`v = 2; v += 3` is `5`), and a `v, w = rhs` yields
    /// the destructure's bound type for `name` (`"a" | 1` on `v, w = "a",
    /// "b"` — rigor-rs#443 review). Every other statement shape — a `for`,
    /// an `&&`/`||`, a nested `if` whose predicate writes `name` — answers
    /// through [`Self::node_scope_ty`] (rigor-rs#998); only the narrowing
    /// the reference's edge scopes carry stays unmodelled here.
    #[allow(clippy::too_many_arguments)]
    fn arm_scope_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        body: &[NodeId],
        name: &str,
        entry: TypeId,
        interner: &mut Interner,
        jump_join: bool,
    ) -> Option<TypeId> {
        let mut cur: Option<TypeId> = None;
        for &s in body {
            let at = cur.unwrap_or(entry);
            if !self.writes_name_within(ast, ast.get(s).span(), name) {
                continue;
            }
            cur = Some(
                self.node_scope_ty(ast, env, s, name, at, interner, jump_join)
                    .unwrap_or(at),
            );
        }
        cur
    }

    /// [`clause_write_census`] memoized per exact statement slice. The
    /// type-level arm walk asks the same begin's census once per tracked
    /// local; without the shared entry, nested rescue trees repay a full
    /// structural walk per name (rigor-rs#965 review).
    fn clause_census(
        &self,
        ast: &LoweredAst,
        marks: &crate::def_local_marks::DefLocalMarks,
        stmts: &[NodeId],
    ) -> crate::typer::ClauseCensus {
        let key = (ast as *const LoweredAst as usize, stmts.to_vec());
        if let Some(census) = self.clause_census.borrow().get(&key) {
            return census.clone();
        }
        let census = std::rc::Rc::new(clause_write_census(ast, marks, stmts));
        self.clause_census.borrow_mut().insert(key, census.clone());
        census
    }

    /// The binding `name` holds after a real `begin`/`rescue`, read with
    /// the reference's `eval_begin` shape rather than as one last-write
    /// span: the protected body's exit binding (then the `else` clause's,
    /// which replaces it) joins every LIVE rescue arm's exit binding. An
    /// arm starts from the construct entry, not the body's exit; a name
    /// the body writes more than once, or one the arm mentions at all,
    /// enters it as `untyped` (`ClauseWidening`). A terminating rescue arm
    /// contributes no scope (`live_rescue_results`). `ensure` layers only
    /// the names it writes, reading a name the construct already changed
    /// as `untyped`.
    ///
    /// This is the type-only analogue of [`Self::bind_live_begin_rescue`]
    /// for [`Self::node_scope_ty`]'s undecided-arm walk: it has no env to
    /// nil-inject, so an unwritten arm contributes the entry type it was
    /// already given (the decline side for a previously-unbound local).
    #[allow(clippy::too_many_arguments)]
    fn begin_rescue_scope_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        id: NodeId,
        body: &[NodeId],
        main_body: &[NodeId],
        clauses: &[rigor_parse::RescueClause],
        ensure_body: &[NodeId],
        has_else: bool,
        name: &str,
        at: TypeId,
        interner: &mut Interner,
        jump_join: bool,
    ) -> Option<TypeId> {
        let body_exit = self
            .arm_scope_ty(ast, env, main_body, name, at, interner, jump_join)
            .unwrap_or(at);
        let mut primary = body_exit;
        if has_else {
            let clause_ids: usize = clauses
                .iter()
                .map(|c| c.exceptions.len() + c.body.len())
                .sum();
            let else_stmts = &body[main_body.len() + clause_ids..body.len() - ensure_body.len()];
            primary = self
                .arm_scope_ty(ast, env, else_stmts, name, body_exit, interner, jump_join)
                .unwrap_or(body_exit);
        }

        let marks = self.def_local_marks(ast);
        let body_census = self.clause_census(ast, &marks, main_body);
        let body_writes = body_census.0.get(name).copied().unwrap_or(0);
        let untyped = interner.untyped();
        let mut arm_types = vec![primary];
        for clause in clauses {
            if crate::class_narrowing::branch_terminates(self, ast, &clause.body) {
                continue;
            }
            let clause_census = self.clause_census(ast, &marks, &clause.body);
            let mentioned = clause_census.1.contains(name);
            let mut arm_entry = if body_writes > 1 || mentioned { untyped } else { at };
            if clause.bound_name.as_deref() == Some(name) {
                arm_entry = self
                    .rescue_binding(ast, clause, interner)
                    .first()
                    .map(|(_, ty)| *ty)
                    .unwrap_or(untyped);
            }
            arm_types.push(
                self.arm_scope_ty(ast, env, &clause.body, name, arm_entry, interner, jump_join)
                    .unwrap_or(arm_entry),
            );
        }
        let mut joined = arm_types
            .iter()
            .skip(1)
            .fold(arm_types[0], |acc, &m| rigor_types::Algebra::join(interner, acc, m));

        if !ensure_body.is_empty() {
            let bspan = ast.get(id).span();
            let espan = crate::def_local_marks::body_span(ast, ensure_body).unwrap_or(bspan);
            let stale = marks.changed_within((bspan.0, espan.0)).iter().any(|n| n == name);
            let ensure_entry = if stale { untyped } else { joined };
            if let Some(ty) =
                self.arm_scope_ty(ast, env, ensure_body, name, ensure_entry, interner, jump_join)
            {
                joined = ty;
            }
        }
        Some(joined)
    }

    /// The binding `name` holds after node `id` evaluates — the
    /// [`Self::arm_scope_ty`] statement walk's per-node half, shared so an
    /// `if` PREDICATE (`post_pred`), a `&&`/`||` OPERAND or a `for`
    /// collection reads its sub-expressions the same way an arm reads its
    /// statements (rigor-rs#998):
    ///
    /// * an `if`/`unless` contributes its own [`Self::if_scope_join_ty`] (or
    ///   the certainty-folded live arm) computed from the POST-PREDICATE
    ///   binding — the reference evaluates the predicate before either arm
    ///   (`eval_if` → `eval_with_edges`), so a write inside the predicate
    ///   (`if (x = rand) > 0`) is the binding both arms start from, not the
    ///   last write of the whole span;
    /// * an `&&`/`||` node is a conditional: the post-scope joins the right
    ///   operand's exit with the left-skipped edge (`eval_and_or`), so
    ///   `(x = "s") && (x = "t")` contributes `"s" | "t"`, not the
    ///   lexically-last write alone;
    /// * a `for` joins the pre-loop binding with the body's exit (the body
    ///   may run zero times), the body entered with the index bound to the
    ///   collection's element type (`bind_for_index` — `for x in [1]` binds
    ///   `x` to `1`);
    /// * a clause-less `BeginRescue` carrier or a `Sequence` statement list
    ///   runs its statements in order;
    /// * anything else contributes the last write inside its span
    ///   ([`Self::last_write_ty`]).
    #[allow(clippy::too_many_arguments)]
    fn node_scope_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        id: NodeId,
        name: &str,
        at: TypeId,
        interner: &mut Interner,
        jump_join: bool,
    ) -> Option<TypeId> {
        match ast.get(id) {
            // A real `begin`/`rescue` joins its primary path with every
            // live rescue arm (`eval_begin`), the `else` replacing the
            // protected body's value path and `ensure` layering only its
            // own writes. The type-level arm walk needs the same shape — a
            // rescue write is not the whole answer when the primary path
            // or an unwritten arm keeps the entry binding (rigor-rs#965).
            Node::BeginRescue { body, main_body, clauses, ensure_body, has_else, .. }
                if !clauses.is_empty() =>
            {
                self.begin_rescue_scope_ty(
                    ast, env, id, body, main_body, clauses, ensure_body, *has_else, name, at, interner, jump_join,
                )
            }
            // A straight-line carrier — an `else` clause, a parenthesized
            // group, a rescue-less `begin` — runs its statements in order.
            Node::BeginRescue { body, clauses, ensure_body, has_else: false, .. }
                if clauses.is_empty() && ensure_body.is_empty() =>
            {
                self.arm_scope_ty(ast, env, body, name, at, interner, jump_join)
            }
            Node::Statements { body, kind: rigor_parse::StatementsKind::Sequence, .. } => {
                self.arm_scope_ty(ast, env, body, name, at, interner, jump_join)
            }
            Node::If { predicate, then_body, else_body, is_unless, .. } => {
                let post_pred = self
                    .node_scope_ty(ast, env, *predicate, name, at, interner, jump_join)
                    .unwrap_or(at);
                let truthy = crate::version_guard::guard_truthiness(ast, *predicate)
                    .or_else(|| self.expr_truthiness(ast, *predicate, &mut Vec::new()))
                    .or_else(|| {
                        // The reference's `branch_certainty` —
                        // `Narrowing.predicate_certainty(pred_type)`: a
                        // masgn predicate (`if (x, y = rand, "p")` — the
                        // value is an array, always truthy) or a literal
                        // comparison (`if (x = 1) > 0`) decides the arm
                        // where the scalar fold declined on the writes.
                        // `branch_certainty` also vetoes an optimistic
                        // carrier (`optimistic_carrier?`).
                        if self.optimistic_call_cause(ast, *predicate).is_some() {
                            return None;
                        }
                        let ty = self.type_of(ast, *predicate, env, interner);
                        self.predicate_certainty(ty, interner)
                    });
                Some(match truthy {
                    Some(truthy) => {
                        let live = if truthy != *is_unless { then_body } else { else_body };
                        // The folded-arm drop twin of the top-level
                        // `arm_terminates` gate
                        // (`eval_if`/`eval_unless`'s
                        // `branch_terminates? && subsequent.nil?`,
                        // statement_evaluator.rb:2302/:2336) — a
                        // refinement to it (rigor-rs#966 shape) must
                        // move both sites. The surviving edge is the
                        // predicate's skipped-edge scope — POST-predicate,
                        // not the pre-`if` `at`.
                        if else_body.is_empty()
                            && crate::class_narrowing::branch_terminates(self, ast, then_body)
                            && !(jump_join && crate::class_narrowing::branch_jump_exits(ast, then_body))
                        {
                            post_pred
                        } else {
                            self.arm_scope_ty(ast, env, live, name, post_pred, interner, jump_join)
                                .unwrap_or(post_pred)
                        }
                    }
                    None => self.if_scope_join_ty(
                        ast, env, *is_unless, then_body, else_body, name, post_pred, interner, jump_join,
                    ),
                })
            }
            Node::Logical { left, right, .. } => {
                // `a && b` / `a || b` — the left always runs, the right runs
                // on one edge; the post-scope joins the right's post-scope
                // with the left-skipped edge (`eval_and_or`). The right's
                // entry is the left's exit — `l` precedes `r` — and a right
                // operand that unconditionally exits was lowered DISCARDED
                // (rigor-rs#362), leaving the left's scope alone to bind
                // (`x or (x = "t"; raise)`).
                let left_ty = self
                    .node_scope_ty(ast, env, *left, name, at, interner, jump_join)
                    .unwrap_or(at);
                let right_ty = self
                    .node_scope_ty(ast, env, *right, name, left_ty, interner, jump_join)
                    .unwrap_or(left_ty);
                Some(rigor_types::Algebra::join(interner, left_ty, right_ty))
            }
            Node::Loop {
                kind: rigor_parse::LoopKind::For,
                predicate,
                body,
                index_target,
                ..
            } => {
                // `for t in coll` — the collection evaluates unconditionally,
                // the body zero or more times (`bind_for_index` →
                // `for_body_entry` → the loop's join). The exit binding joins
                // the pre-loop `at` with the body's exit, the body entered
                // with the index bound to the collection's element type. A
                // multi-target index decomposes the element exactly as a
                // masgn RHS does, a splat index as its rest slot
                // (`bind_for_splat_index`).
                let coll_scope = predicate
                    .and_then(|c| self.node_scope_ty(ast, env, c, name, at, interner, jump_join))
                    .unwrap_or(at);
                let index_ty = index_target.as_ref().and_then(|t| {
                    let single = matches!(t, rigor_parse::MultiTarget::Local { .. });
                    let element = match predicate {
                        Some(c) if single => {
                            self.for_single_target_element_ty(ast, env, *c, interner)
                        }
                        Some(c) => self.for_element_ty(ast, env, *c, interner),
                        None => interner.untyped(),
                    };
                    match t {
                        rigor_parse::MultiTarget::Local { name: n2, .. } if n2 == name => {
                            Some(element)
                        }
                        rigor_parse::MultiTarget::Nested(targets) => {
                            self.bind_multi_targets(targets, element, interner)
                                .into_iter()
                                .find(|(n2, _)| n2 == name)
                                .map(|(_, ty)| ty)
                        }
                        _ => None,
                    }
                });
                let body_entry = index_ty.unwrap_or(coll_scope);
                let body_ty = self
                    .arm_scope_ty(ast, env, body, name, body_entry, interner, jump_join)
                    .unwrap_or(body_entry);
                // The zero-iteration edge is the POST-COLLECTION scope: the
                // collection evaluates unconditionally, so a write inside it
                // precedes the iteration decision on every edge — `for y in
                // (x = [1])` answers `… | [1]`, never the pre-`for` binding
                // (`coll_scope` IS `at` whenever the collection wrote
                // nothing — rigor-rs#998 review).
                Some(rigor_types::Algebra::join(interner, coll_scope, body_ty))
            }
            _ => self.last_write_ty(ast, env, ast.get(id).span(), name, at, interner),
        }
    }

    /// The per-iteration element type a `for` index binds
    /// (`for_iteration_element_type` → `collection_element_type`,
    /// statement_evaluator.rb): the collection's literal shape — a `Tuple`
    /// / `Array` carrier joins its elements, a `Hash` carrier its `[k, v]`
    /// pair tuple, a range its lifted endpoint class — and `Dynamic[top]`
    /// for anything unresolved. When that structural answer is untyped, a
    /// receiver-call collection (`[1].each` / `{k: 1}.each` / `[1].lazy`)
    /// falls back to the receiver's element, the port of asking `each`'s
    /// block params (rigor-rs#1006). The untyped answer is load-bearing,
    /// not a decline: `for x in coll` on an unresolvable `coll` binds `x`
    /// to `Dynamic[top]` on the oracle, which is what keeps a later `x.m`
    /// SILENT there (rigor-rs#998).
    pub(crate) fn for_element_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        coll: NodeId,
        interner: &mut Interner,
    ) -> TypeId {
        // Range element class. A missing left (`..3`) is beginless:
        // `constant_element_type` reads `first == nil` and declines. A
        // present left — literal, write, local, even `nil..3` — goes through
        // `nominal_range_for_endpoints` (untyped/`nil` endpoints dropped).
        if let Node::Range { left, right, .. } = ast.get(coll) {
            return self.range_for_element_ty(ast, env, *left, *right, interner);
        }
        let ty = self.type_of(ast, coll, env, interner);
        let structural = self.collection_element_ty(ty, interner);
        if self.for_element_precise(structural, interner) {
            return structural;
        }
        // `for_iteration_element_type` asks
        // `MethodDispatcher.expected_block_param_types` on `coll.each` when
        // the structural answer is untyped. The port has no dispatcher probe
        // here; the receiver-call chain walk below is its strict core-shape
        // subset. It carries the element through the pure self-returners,
        // `lazy`, and `each`/`each_pair`, including the self-return widening
        // an enumerator's own no-block `each` performs (rigor-rs#1042).
        let mut force_untyped = false;
        if let Some(chain) =
            self.for_collection_chain(ast, env, coll, interner, &mut force_untyped, true)
        {
            return if chain.maybe_nil {
                interner.untyped()
            } else {
                chain.elem
            };
        }
        // A live block-level `break` can replace the collection call's
        // result, and a proven plain-positional arity error has no self
        // return to read. Both decline to untyped even when the ordinary
        // call type still looks like a bare Hash; keeping that
        // `[untyped, untyped]` pair shell would invent a diagnostic
        // (`{k:1}.each { break }`).
        if force_untyped {
            return interner.untyped();
        }
        structural
    }

    /// [`Self::for_element_ty`] for a SINGLE-target index (`for v in coll`),
    /// with the reference's `enumerator_floor` (upstream #3256): an
    /// `Enumerator[[A, B]]` does not say whether its `each` yields the two
    /// values (`each_with_index`: a single target binds `A`) or one array
    /// (`Hash#each`: it binds `[A, B]`), so a single target over an
    /// enumerator — `Enumerator::Lazy` and the other descendants included —
    /// whose element has a tuple member of two or more slots binds
    /// `Dynamic[top]`. A multi-target or splat index keeps the element.
    pub(crate) fn for_single_target_element_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        coll: NodeId,
        interner: &mut Interner,
    ) -> TypeId {
        let element = self.for_element_ty(ast, env, coll, interner);
        let pair = |ty: TypeId, interner: &Interner| {
            matches!(interner.get(ty), Type::Tuple(elements) if elements.len() >= 2)
        };
        let has_pair = match interner.get(element) {
            Type::Union(members) => members.iter().any(|&m| pair(m, interner)),
            _ => pair(element, interner),
        };
        if !has_pair || matches!(ast.get(coll), Node::Range { .. }) {
            return element;
        }
        let ty = self.type_of(ast, coll, env, interner);
        if let Type::Nominal { class, .. } = interner.get(ty) {
            let name = self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class));
            if name.is_some_and(|name| {
                matches!(
                    self.index.class_ordering(name, "Enumerator"),
                    rigor_index::ClassOrdering::Equal | rigor_index::ClassOrdering::Subclass
                )
            }) {
                return interner.untyped();
            }
        }
        // The element a precise structure answers is the structure's own
        // (an Array of pairs, a Hash): no enumerator stands in between.
        let structural = self.collection_element_ty(ty, interner);
        if self.for_element_precise(structural, interner) {
            return element;
        }
        let mut force_untyped = false;
        match self.for_collection_chain(ast, env, coll, interner, &mut force_untyped, true) {
            Some(chain) if chain.kind == ForChainKind::Enumerator => interner.untyped(),
            _ => element,
        }
    }

    /// Whether the structural element answer carries any precise
    /// information. A bare nominal Hash projects to `[untyped, untyped]`,
    /// which is a Tuple shell around no answer at all; treating that shell
    /// as precise would hide the receiver-call fallback (`{k: 1}.each {}`).
    /// A partially precise pair keeps its evidence.
    fn for_element_precise(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Dynamic(_) | Type::Top => false,
            Type::Tuple(elements) => elements
                .iter()
                .any(|&e| !matches!(interner.get(e), Type::Dynamic(_) | Type::Top)),
            _ => true,
        }
    }

    /// The strict collection-chain subset of the reference's
    /// `expected_block_param_types` fallback. `None` declines unless the
    /// chain bottoms out in a shape/type whose element answer the reference
    /// also proves — a bare Array has no such answer, while even a bare Hash
    /// carries the oracle's `[untyped, untyped]` pair shell.
    fn for_collection_chain(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        id: NodeId,
        interner: &mut Interner,
        force_untyped: &mut bool,
        is_root: bool,
    ) -> Option<ForChain> {
        if let Node::Call {
            receiver: Some(receiver),
            method,
            args,
            block_body,
            block_params,
            block_span,
            safe_nav,
            args_have_definite_positional,
            ..
        } = ast.get(id)
        {
            let receiver = *receiver;
            let has_block = block_span.is_some() || !block_body.is_empty();
            let mut own_nil_break = false;
            // A break carried by the collection's OUTERMOST literal block
            // replaces that call's result (`[1].dup { break }` is untyped).
            // Inside the chain, a nil break arm is only the zero-ish union
            // member the reference still sees through (`[1].freeze { break }.each`
            // keeps Integer), while a non-nil arm poisons the receiver type
            // (`break 1` / `break [2]` both decline). Dead break arms are
            // filtered in the block-entry scope.
            if let Some(span) = block_span {
                if self.block_level_break(ast, *span) {
                    let recv_ty = self.type_of(ast, receiver, env, interner);
                    let arms = self.block_level_live_break_arms(
                        ast,
                        *span,
                        block_body,
                        block_params,
                        recv_ty,
                        env,
                        interner,
                    );
                    let nonnil_arm = arms.iter().any(|&arm| {
                        let nonnil = self.narrow_non_nil(arm, interner);
                        !matches!(interner.get(nonnil), Type::Bottom)
                    });
                    if (!arms.is_empty() && is_root) || nonnil_arm {
                        *force_untyped = true;
                        return None;
                    }
                    // Inside the chain, nil is the one break member the
                    // reference's next `each`/`lazy` link can still see
                    // through. Keep it as a state rather than collapsing the
                    // chain: Object's self-returners answer on nil and carry
                    // that member onward.
                    own_nil_break = !arms.is_empty();
                }
            }
            // ShapeDispatch's pure self-returners preserve a Tuple/HashShape
            // carrier byte-for-byte (`dup`/`clone` copy the object, not its
            // immutable shape description).
            if PURE_SELF_RETURNERS.contains(&method.as_str()) {
                if let Some(chain) =
                    self.for_collection_chain(ast, env, receiver, interner, force_untyped, false)
                {
                    // ShapeDispatch's carrier-preserving arm is no-block
                    // only. With a block the call falls to the RBS `-> self`
                    // arm, whose type arguments deep-widen. Arguments do not
                    // change either answer: a wrong-arity spelling is
                    // diagnosed independently and the reference still types
                    // the block parameters from the signature.
                    let mut result = if chain.shape_backed && !has_block {
                        chain
                    } else {
                        self.nominal_self_for_chain(chain, interner)
                    };
                    result.maybe_nil = chain.maybe_nil || own_nil_break;
                    return Some(result);
                }
            }
            match method.as_str() {
                // `Enumerable#lazy: () -> Enumerator::Lazy[E]` constructs a
                // fresh enumerator. The element variable is substituted
                // directly, so a pinned element survives (`[1].lazy` yields
                // `1`); only a later `-> self` call widens it.
                "lazy" => {
                    let chain = self.for_collection_chain(ast, env, receiver, interner, force_untyped, false)?;
                    let mut result = self.enumerator_for_chain(chain.elem, interner);
                    result.maybe_nil = if *safe_nav {
                        // `recv&.lazy` skips the call on nil, so the nil
                        // member survives instead of being dropped by dispatch.
                        chain.maybe_nil || own_nil_break
                    } else {
                        own_nil_break
                    };
                    return Some(result);
                }
                // `Array#each` / `Hash#each`/`each_pair` without a block
                // construct `Enumerator[E, self]` and preserve E, even on a
                // wrong-arity spelling whose arity is diagnosed separately.
                // On an Enumerator receiver, though, `Enumerator#each`
                // returns `self`; the `SelfSubstitute` projection deep-widens
                // the type argument. With a block, Array/Hash `each` itself
                // returns `self`, so the same widening applies to the
                // receiver's key/element/value type arguments.
                "each" | "each_pair" | "each_key" | "each_value" => {
                    if has_block && !args.is_empty() && *args_have_definite_positional {
                        // A definite positional cannot reach the zero-arity
                        // block overload's `-> self` arm. A splat-only list
                        // is different: it may expand empty, so the
                        // reference keeps the signature answer.
                        *force_untyped = true;
                        return None;
                    }
                    let chain = self.for_collection_chain(ast, env, receiver, interner, force_untyped, false)?;
                    let hash_only = !matches!(method.as_str(), "each");
                    if hash_only && chain.kind != ForChainKind::Hash {
                        return None;
                    }
                    if has_block {
                        // The block form of `Enumerator#each` returns its R
                        // type parameter, not necessarily an enumerable. That
                        // substitution is outside this subset; decline rather
                        // than inventing a carrier.
                        if chain.kind == ForChainKind::Enumerator {
                            return None;
                        }
                        let hash_args = chain.hash_args.map(|(k, v)| {
                            (
                                self.deep_widen_for_self(k, interner),
                                self.deep_widen_for_self(v, interner),
                            )
                        });
                        return Some(ForChain {
                            elem: chain.self_elem,
                            self_elem: chain.self_elem,
                            kind: chain.kind,
                            hash_args,
                            shape_backed: false,
                            maybe_nil: if *safe_nav {
                                chain.maybe_nil || own_nil_break
                            } else {
                                own_nil_break
                            },
                        });
                    }
                    let mut result = if chain.kind == ForChainKind::Enumerator {
                        self.enumerator_for_chain(chain.self_elem, interner)
                    } else {
                        let elem = match method.as_str() {
                            "each_key" => chain.hash_args?.0,
                            "each_value" => chain.hash_args?.1,
                            _ => chain.elem,
                        };
                        self.enumerator_for_chain(elem, interner)
                    };
                    result.maybe_nil = if *safe_nav {
                        chain.maybe_nil || own_nil_break
                    } else {
                        own_nil_break
                    };
                    return Some(result);
                }
                _ => {}
            }
            if own_nil_break {
                // The method is outside the modeled chain. Its ordinary
                // return might still look like a precise collection, but a
                // live nil break means this subset cannot prove that value
                // is the one the loop receives.
                *force_untyped = true;
                return None;
            }
        }
        if *force_untyped {
            return None;
        }
        self.structural_for_chain(ast, env, id, interner)
    }

    /// One Enumerator-carried element. Its future `-> self` projection deep-
    /// widens the element as ONE type argument (`SelfSubstitute.deep_widen`),
    /// which is why a pair element becomes an Array on a second `each`.
    fn enumerator_for_chain(&self, elem: TypeId, interner: &mut Interner) -> ForChain {
        ForChain {
            elem,
            self_elem: self.deep_widen_for_self(elem, interner),
            kind: ForChainKind::Enumerator,
            hash_args: None,
            shape_backed: false,
            maybe_nil: false,
        }
    }

    /// A nominal `-> self` projection of a collection chain: the object keeps
    /// its collection interface, but its type arguments are deep-widened. This
    /// is distinct from ShapeDispatch's carrier-preserving `dup`/`freeze` on
    /// a Tuple/HashShape.
    fn nominal_self_for_chain(&self, chain: ForChain, interner: &mut Interner) -> ForChain {
        let hash_args = chain.hash_args.map(|(k, v)| {
            (
                self.deep_widen_for_self(k, interner),
                self.deep_widen_for_self(v, interner),
            )
        });
        ForChain {
            elem: chain.self_elem,
            self_elem: chain.self_elem,
            kind: chain.kind,
            hash_args,
            shape_backed: false,
            maybe_nil: chain.maybe_nil,
        }
    }

    /// Bottom of [`Self::for_collection_chain`]: read the expression's type
    /// and keep only the core collection shapes whose element is precise.
    fn structural_for_chain(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        id: NodeId,
        interner: &mut Interner,
    ) -> Option<ForChain> {
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty).clone() {
            Type::Tuple(_) => {
                let elem = self.collection_element_ty(ty, interner);
                (!matches!(interner.get(elem), Type::Dynamic(_) | Type::Top)).then(|| ForChain {
                    elem,
                    self_elem: self.deep_widen_for_self(elem, interner),
                    kind: ForChainKind::Array,
                    hash_args: None,
                    shape_backed: true,
                    maybe_nil: false,
                })
            }
            Type::HashShape(members, false) => {
                let keys: Vec<TypeId> = members
                    .iter()
                    .map(|m| self.for_shape_key_ty(interner, &m.key))
                    .collect();
                let values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                if keys.is_empty() {
                    // `collection_element_type` reads an empty Hash shape as
                    // its `[untyped, untyped]` pair (unlike an empty Array,
                    // which has no element answer at all). Keep that shell:
                    // it is the oracle's own binding for `{}.each`.
                    let pair = vec![interner.untyped(), interner.untyped()];
                    let elem = interner.intern(Type::Tuple(pair));
                    return Some(ForChain {
                        elem,
                        self_elem: elem,
                        kind: ForChainKind::Hash,
                        hash_args: Some((interner.untyped(), interner.untyped())),
                        shape_backed: true,
                        maybe_nil: false,
                    });
                }
                let k = rigor_types::Algebra::union(interner, &keys);
                let v = rigor_types::Algebra::union(interner, &values);
                let elem = interner.intern(Type::Tuple(vec![k, v]));
                let self_k = self.deep_widen_for_self(k, interner);
                let self_v = self.deep_widen_for_self(v, interner);
                let self_elem = interner.intern(Type::Tuple(vec![self_k, self_v]));
                Some(ForChain {
                    elem,
                    self_elem,
                    kind: ForChainKind::Hash,
                    hash_args: Some((k, v)),
                    shape_backed: true,
                    maybe_nil: false,
                })
            }
            Type::Nominal { class, args } => {
                let class_name = self.index.class_name_for_id(class)?;
                let (kind, hash_parts) = match class_name {
                    "Array" => (ForChainKind::Array, false),
                    "Hash" => (ForChainKind::Hash, true),
                    "Range" | "Set" => (ForChainKind::Other, false),
                    "Enumerator" | "Enumerator::Lazy" => (ForChainKind::Enumerator, false),
                    _ => return None,
                };
                let elem = self.collection_element_ty(ty, interner);
                if matches!(interner.get(elem), Type::Dynamic(_) | Type::Top) {
                    return None;
                }
                let hash_args = if hash_parts {
                    let k = args.first().copied().unwrap_or_else(|| interner.untyped());
                    let v = args.get(1).copied().unwrap_or_else(|| interner.untyped());
                    Some((k, v))
                } else {
                    None
                };
                let self_elem = if let Some((k, v)) = hash_args {
                    let k = self.deep_widen_for_self(k, interner);
                    let v = self.deep_widen_for_self(v, interner);
                    interner.intern(Type::Tuple(vec![k, v]))
                } else {
                    self.deep_widen_for_self(elem, interner)
                };
                Some(ForChain {
                    elem,
                    self_elem,
                    kind,
                    hash_args,
                    shape_backed: false,
                    maybe_nil: false,
                })
            }
            _ => None,
        }
    }

    /// `SelfSubstitute.deep_widen`: value pins lift to their classes, and the
    /// widening recurses through type arguments and nested shape carriers. A
    /// Tuple becomes `Array[union]`; a HashShape becomes `Hash[key, value]`.
    /// `Constant[nil]` keeps its pin, matching `widen_value_pinned`.
    pub(crate) fn deep_widen_for_self(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty).clone() {
            Type::Tuple(elements) => {
                let Some(array) = self.index.class_id("Array") else {
                    return interner.untyped();
                };
                if elements.is_empty() {
                    return interner.intern(Type::Nominal { class: array, args: vec![] });
                }
                let union = rigor_types::Algebra::union(interner, &elements);
                let elem = self.deep_widen_for_self(union, interner);
                interner.intern(Type::Nominal { class: array, args: vec![elem] })
            }
            Type::HashShape(members, _) => {
                let Some(hash) = self.index.class_id("Hash") else {
                    return interner.untyped();
                };
                if members.is_empty() {
                    return interner.intern(Type::Nominal { class: hash, args: vec![] });
                }
                let keys: Vec<TypeId> = members
                    .iter()
                    .map(|m| self.for_shape_key_ty(interner, &m.key))
                    .collect();
                let values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                let k = rigor_types::Algebra::union(interner, &keys);
                let v = rigor_types::Algebra::union(interner, &values);
                let k = self.deep_widen_for_self(k, interner);
                let v = self.deep_widen_for_self(v, interner);
                interner.intern(Type::Nominal { class: hash, args: vec![k, v] })
            }
            Type::Nominal { class, args } => {
                if args.is_empty() {
                    ty
                } else {
                    let args: Vec<TypeId> = args
                        .iter()
                        .map(|&a| self.deep_widen_for_self(a, interner))
                        .collect();
                    interner.intern(Type::Nominal { class, args })
                }
            }
            Type::Union(members) => {
                let members: Vec<TypeId> = members
                    .iter()
                    .map(|&m| self.deep_widen_for_self(m, interner))
                    .collect();
                rigor_types::Algebra::union(interner, &members)
            }
            Type::Dynamic(facet) => {
                if matches!(interner.get(facet), Type::Top) {
                    ty
                } else {
                    let facet = self.deep_widen_for_self(facet, interner);
                    interner.intern(Type::Dynamic(facet))
                }
            }
            _ => self.widen_value_pinned(ty, interner),
        }
    }

    /// Range element class (`type_of_range` → `collection_element_type`).
    /// A missing left (`..3`) is a beginless Constant range whose `first`
    /// is nil → `Dynamic[top]`. When both endpoints are static and Ruby can
    /// build the range, `type_of_range` pins the Range object and
    /// `constant_element_type` reads only `first.class` — `(1..3.5)` yields
    /// `Integer`, `(1.5..3)` `Float`. Otherwise the endpoints feed
    /// `nominal_range_for_endpoints`: lift each endpoint, drop untyped/`nil`,
    /// union the rest (`1.."z"` keeps the invalid range's `Integer | String`).
    fn range_for_element_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        left: Option<NodeId>,
        right: Option<NodeId>,
        interner: &mut Interner,
    ) -> TypeId {
        let Some(left_id) = left else {
            return interner.untyped();
        };
        let left_scalar = self.static_range_endpoint_scalar(ast, env, left_id, interner);
        let right_scalar = right.map(|r| self.static_range_endpoint_scalar(ast, env, r, interner));
        if let Some(left_scalar) = left_scalar {
            let static_range = match right_scalar {
                None => true, // endless: `Range.new(left, nil)` never compares the end
                Some(Some(right_scalar)) => static_range_compatible(&left_scalar, &right_scalar),
                Some(None) => false,
            };
            if static_range {
                return self.nominal_or_untyped(crate::folding::scalar_class(&left_scalar), interner);
            }
        }
        let mut ends = Vec::new();
        for end in left.into_iter().chain(right) {
            let ty = self.range_endpoint_element_ty(ast, env, end, interner);
            if !matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                ends.push(ty);
            }
        }
        if ends.is_empty() {
            interner.untyped()
        } else {
            rigor_types::Algebra::union(interner, &ends)
        }
    }

    /// `static_range_endpoint`: the endpoint's statically pinned Integer,
    /// Float or String value. Ruby Bignums are Integers for the class read;
    /// booleans, symbols and nil deliberately do not qualify, as in the
    /// reference.
    fn static_range_endpoint_scalar(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        id: NodeId,
        interner: &mut Interner,
    ) -> Option<Scalar> {
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty) {
            Type::Constant(
                s @ (Scalar::Int(_)
                | Scalar::BigInt(_)
                | Scalar::Float(_)
                | Scalar::Str(_)
                | Scalar::BrokenStr(_)),
            ) => {
                Some(s.clone())
            }
            _ => None,
        }
    }

    /// `range_endpoint_element_type` (expression_typer.rb): `type_of` the
    /// endpoint, lift a `Constant` to its class, an `IntegerRange` to
    /// `Integer`, and keep any other typed shape (a local already bound to
    /// `Integer`). `nil` declines — a beginless range's `first` is nil.
    fn range_endpoint_element_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        id: NodeId,
        interner: &mut Interner,
    ) -> TypeId {
        let ty = self.type_of(ast, id, env, interner);
        if matches!(interner.get(ty), Type::Constant(Scalar::Nil)) {
            return interner.untyped();
        }
        if let Type::Constant(s) = interner.get(ty) {
            let class = crate::folding::scalar_class(s);
            return self.nominal_or_untyped(class, interner);
        }
        if matches!(interner.get(ty), Type::IntegerRange { .. }) {
            return self.nominal_or_untyped("Integer", interner);
        }
        if matches!(interner.get(ty), Type::FloatRange(_)) {
            return self.nominal_or_untyped("Float", interner);
        }
        ty
    }

    /// `collection_element_type` (statement_evaluator.rb): the element a
    /// `for`/`each` yields from a carrier — a `Tuple` joins its elements, an
    /// `Array` / `Range` / `Set` / `Enumerator` nominal its first type arg,
    /// a `Hash` nominal or `HashShape` its `[k, v]` pair (`for x in {k: 1}`
    /// binds `[:k, 1]` on the oracle), an `IntegerRange` `Integer`;
    /// anything else declines to `Dynamic[top]`.
    pub(crate) fn collection_element_ty(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty) {
            Type::Tuple(elements) => {
                let elements = elements.clone();
                if elements.is_empty() {
                    interner.untyped()
                } else {
                    rigor_types::Algebra::union(interner, &elements)
                }
            }
            Type::HashShape(members, false) => {
                let members = members.clone();
                let keys: Vec<TypeId> = members
                    .iter()
                    .map(|m| self.for_shape_key_ty(interner, &m.key))
                    .collect();
                let values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                let k = if keys.is_empty() {
                    interner.untyped()
                } else {
                    rigor_types::Algebra::union(interner, &keys)
                };
                let v = if values.is_empty() {
                    interner.untyped()
                } else {
                    rigor_types::Algebra::union(interner, &values)
                };
                interner.intern(Type::Tuple(vec![k, v]))
            }
            Type::Nominal { class, args } => {
                let args = args.clone();
                match self.index.class_name_for_id(*class) {
                    Some("Array" | "Range" | "Set" | "Enumerator" | "Enumerator::Lazy") => args
                        .first()
                        .copied()
                        .unwrap_or_else(|| interner.untyped()),
                    Some("Hash") => {
                        let k = args.first().copied().unwrap_or_else(|| interner.untyped());
                        let v = args.get(1).copied().unwrap_or_else(|| interner.untyped());
                        interner.intern(Type::Tuple(vec![k, v]))
                    }
                    _ => interner.untyped(),
                }
            }
            Type::IntegerRange { .. } => self.nominal_or_untyped("Integer", interner),
            Type::FloatRange(_) => self.nominal_or_untyped("Float", interner),
            Type::Union(members) => {
                let members = members.clone();
                let elements: Vec<TypeId> = members
                    .iter()
                    .map(|&m| self.collection_element_ty(m, interner))
                    .collect();
                rigor_types::Algebra::union(interner, &elements)
            }
            Type::Difference { base, .. } => {
                let base = *base;
                self.collection_element_ty(base, interner)
            }
            _ => interner.untyped(),
        }
    }

    /// One hash-literal key as the pinned carrier it contributes to a
    /// `for`'s `[k, v]` element pair — `ShapeKey::Sym("k")` stays
    /// `Constant[:k]` (`for x in {k: 1}` binds `[:k, 1]` on the oracle),
    /// not the `Symbol` nominal [`Typer::key_union_for`] widens to for
    /// content evidence. `Other` declines to `Dynamic[top]`.
    fn for_shape_key_ty(&self, interner: &mut Interner, key: &ShapeKey) -> TypeId {
        match key {
            ShapeKey::Sym(s) => interner.intern(Type::Constant(Scalar::Sym(s.clone()))),
            ShapeKey::Str(s) => interner.intern(Type::Constant(Scalar::Str(s.clone()))),
            ShapeKey::BrokenStr(b) => {
                interner.intern(Type::Constant(Scalar::BrokenStr(b.clone())))
            }
            ShapeKey::Int(i) => interner.intern(Type::Constant(Scalar::Int(*i))),
            ShapeKey::BigInt(digits) => {
                interner.intern(Type::Constant(Scalar::BigInt(digits.clone())))
            }
            ShapeKey::Float(bits) => {
                interner.intern(Type::Constant(Scalar::Float(f64::from_bits(*bits))))
            }
            ShapeKey::Bool(b) => interner.intern(Type::Constant(Scalar::Bool(*b))),
            ShapeKey::Nil => interner.intern(Type::Constant(Scalar::Nil)),
            ShapeKey::Other => interner.untyped(),
        }
    }

    /// Whether a write for `name` (`v = e`, `v op= e`, `v, w = rhs`, a `for`
    /// index binding it) lies inside `span`.
    fn writes_name_within(
        &self,
        ast: &LoweredAst,
        span: rigor_parse::Span,
        name: &str,
    ) -> bool {
        // Span-keyed membership in the same write forms the arm walk
        // models. The reach-index scan this replaces answered the same
        // predicate, but paid a full node walk of every nested statement
        // once per tracked name — quadratic on a deep begin/rescue tree
        // (rigor-rs#965 review).
        self.def_local_marks(ast).arm_writes_name_within(span, name)
    }

    /// The value the LAST write of `name` inside `span` binds, typed from its
    /// node kind ([`Self::arm_scope_ty`]); `entry` is the op-write's left
    /// operand.
    fn last_write_ty(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        span: rigor_parse::Span,
        name: &str,
        entry: TypeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let idx = self.reach_index(ast);
        let mut last: Option<(rigor_parse::Span, TypeId)> = None;
        let mut consider = |wspan: rigor_parse::Span, ty: TypeId| {
            if last.is_none_or(|(ls, _)| ls.0 < wspan.0) {
                last = Some((wspan, ty));
            }
        };
        for n in idx.nodes_within(ast, span) {
            let wspan = ast.get(n).span();
            match ast.get(n) {
                Node::LocalVariableWrite { name: n2, value, .. } if n2 == name => {
                    let ty = self.type_of(ast, *value, env, interner);
                    consider(wspan, ty);
                }
                Node::LocalVariableOpWrite { name: n2, value, op, .. } if n2 == name => {
                    let v_ty = self.type_of(ast, *value, env, interner);
                    let ty = self.op_write_result(ast, n, entry, op, *value, v_ty, env, interner);
                    consider(wspan, ty);
                }
                Node::MultiWrite { targets, value, .. } => {
                    let rhs = self.type_of(ast, *value, env, interner);
                    for (n2, ty) in self.bind_multi_targets(targets, rhs, interner) {
                        if n2 == name {
                            consider(wspan, ty);
                        }
                    }
                }
                _ => {}
            }
        }
        last.map(|(_, ty)| ty)
    }

    /// Bind the statements of a certainty-folded `if`'s LIVE arm — the port
    /// of the reference evaluating ONLY the live branch
    /// (`live_branch_for_if` → `eval_branch_or_nil`). The lowered arm
    /// carries two carriers a plain per-statement [`Self::bind_statement`]
    /// walk cannot see through:
    ///
    /// * an `else` clause lowers to a single clause-less `BeginRescue`
    ///   carrier ([`LoweredAst::is_else_carrier`]) whose body IS the else's
    ///   statements — a `bind_statement` on the carrier binds nothing, so a
    ///   falsey fold's live `else` silently lost every write (`if
    ///   RUBY_VERSION < "3.4"; a = "s"; else; a = 1; end; a.w` was silent
    ///   here, `for 1` on the oracle — rigor-rs#909);
    /// * an `elsif` link lowers to a nested `If` the reference evaluates as
    ///   its OWN `eval_if` — its predicate folds by the same
    ///   guard-then-literal certainty, and an undecided link joins its arms
    ///   per name exactly as the unfolded statement walk does (recursing
    ///   into [`Self::bind_check_statement_effects`]'s own `Node::If` arm).
    ///
    /// Everything else is the live statement it appears to be.
    ///
    /// rigor-rs#942 — the walk is FUSED with the mutation landing: each
    /// effective live statement lands its own mutations BEFORE its binds,
    /// positionally (a pin the arm mutates — `s << "d"; s += "e"` — must
    /// not fold a stale literal into a `Constant` the runtime never
    /// produces, rigor-rs#694 review). Two carriers ride the same
    /// unconditional treatment:
    ///
    /// * a clause-less `BeginRescue` — the `else` carrier above, a
    ///   `(…; …)` paren group, a bare `begin … end` — runs its `body`
    ///   unconditionally, so each body statement is itself an effective
    ///   live statement (rooted at the carrier the `begin`-body `Cond`
    ///   edge floored its mutations to `Dynamic`: `if false; else; x <<
    ///   "b"; end` answers `for String` on the oracle, and `if true;
    ///   begin; x = "s"; end; end` `for "s"`);
    /// * a nested `if` delegates to [`Self::bind_check_statement_effects`]
    ///   WHOLE — the inner arm lands its own span's mutations rooted at
    ///   its own live statements. Rooted at the inner `if` from here,
    ///   they ride a `Cond` edge and floor to `Dynamic` before the inner
    ///   folded arm can mint the nominal (`if true; if true; x << "b";
    ///   end; end` answers `for String` on the oracle).
    #[allow(clippy::too_many_arguments)]
    fn bind_live_arm_stmts(
        &self,
        ast: &LoweredAst,
        live: &[NodeId],
        mutations: &[(rigor_parse::Span, String, String, Option<ShapeKey>)],
        env: &mut TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
    ) {
        for &s in live {
            match ast.get(s) {
                Node::BeginRescue { body, clauses, .. } if clauses.is_empty() => {
                    let body = body.clone();
                    self.bind_live_arm_stmts(
                        ast, &body, mutations, env, effects, indexed, dead, interner,
                    );
                }
                // rigor-rs#953 — a REAL `begin`/`rescue` is an effective
                // live statement too: `eval_begin`'s exit scope joins the
                // primary path's (the protected body's, or the `else`
                // clause's which replaces it — `eval_begin_primary_under`)
                // with every LIVE rescue arm's (`live_rescue_results`
                // drops one that unconditionally exits), nil-injecting a
                // name an arm does not bind.
                Node::BeginRescue {
                    body,
                    main_body,
                    clauses,
                    ensure_body,
                    has_else,
                    ..
                } if !clauses.is_empty() => {
                    let (body, main_body, clauses, ensure_body, has_else) = (
                        body.clone(),
                        main_body.clone(),
                        clauses.clone(),
                        ensure_body.clone(),
                        *has_else,
                    );
                    self.bind_live_begin_rescue(
                        ast,
                        s,
                        &body,
                        &main_body,
                        &clauses,
                        &ensure_body,
                        has_else,
                        mutations,
                        env,
                        effects,
                        indexed,
                        dead,
                        interner,
                    );
                }
                // rigor-rs#954 — `eval_case`/`eval_case_match`: a `case`
                // inside a folded live arm still joins every LIVE branch's
                // exit scope (`join_case_branch_scopes`), the predicate
                // having run unconditionally before all of them.
                Node::Case { .. } => {
                    self.bind_live_arm_case(ast, s, mutations, env, effects, indexed, dead, interner);
                }
                // A `while`/`until`/`for` delegates whole like the `if`
                // — `bind_check_statement_effects`'s Loop arm joins the
                // body's fixpoint writes the same way an undecided
                // statement does (`x = "a"; case rand; when Integer;
                // while c; x = "s"; end; end` reads `"a" | "s"` in that
                // arm's scope on the oracle, rigor-rs#954).
                Node::If { .. } | Node::Loop { .. } => {
                    self.bind_check_statement_effects(ast, s, env, effects, indexed, dead, interner, true);
                }
                _ => {
                    let sspan = ast.get(s).span();
                    self.widen_mutated_locals(
                        ast,
                        mutations.iter(),
                        indexed, dead, true,
                        // Rooted at the LIVE STATEMENT, not the `if`:
                        // a certainty-folded arm runs unconditionally,
                        // so each of its statements is straight-line
                        // code to the path marks and a mutator call in
                        // one lands the nominal (`s << "d"` mints
                        // `String`) exactly as it would outside the
                        // `if`. Rooted at the `if` the statement rides
                        // a `Cond` edge and the mutation floors to
                        // `untyped`, where the reference's
                        // `live_branch_for_if` evaluation answers the
                        // nominal (rigor-rs#774).
                        s,
                        sspan,
                        env,
                        interner,
                    );
                    // rigor-rs#965 — a write nested in an OPERAND position
                    // (`puts(x = 1)`, an interpolation part) evaluates with
                    // the live statement but no replay binder reaches it;
                    // leaving the entry binding standing re-pins the
                    // pre-write type where the oracle at least drops it
                    // (`x = "a"; begin; raise; rescue; ensure; puts(x = 1);
                    // end; x.w` fired `for "a"`). Widen exactly those
                    // writes — the same decline the flat pass gives them —
                    // BEFORE `bind_statement` overlays the direct writes'
                    // exact values. The walk is structural: a heredoc
                    // interpolation body escapes its statement's byte
                    // span, so the span-keyed rebind tables miss it.
                    let nested = nested_operand_writes(ast, s);
                    if !nested.is_empty() {
                        let untyped = interner.untyped();
                        for (wspan, name) in nested {
                            if dead.write_reaches(ast, wspan, (sspan.1, sspan.1)) {
                                env.insert(Rc::from(name.as_str()), untyped);
                            }
                        }
                    }
                    self.bind_statement(ast, s, env, interner);
                }
            }
        }
    }

    /// Spans of every `begin` whose rescue chain holds a `retry` that
    /// re-enters it.
    fn retrying_begin_spans(&self, ast: &LoweredAst) -> Vec<rigor_parse::Span> {
        let marks = self.def_local_marks(ast);
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::BeginRescue { span, clauses, .. } if !clauses.is_empty() => {
                    (marks.has_exit_within(*span, &[crate::def_local_marks::ExitKind::Retry])
                        && clauses.iter().any(|c| self.clause_retries(ast, c.span)))
                    .then_some(*span)
                }
                _ => None,
            })
            .collect()
    }

    /// Names `widen_entry_for_retry` joins — the reference's
    /// `RETRY_KIND_TABLES` (`:local` and `:ivar` only). Cvars/gvars are
    /// never entry-widened: their retry-pass bindings change only through
    /// in-order re-execution (rigor-rs#1031).
    fn retry_kind_name(name: &str) -> bool {
        !name.starts_with('$') && !name.starts_with("@@") && !name.contains('\u{1f}')
    }

    /// Join each local/ivar binding from `scopes` into `entry`
    /// (`absorb_retry_rebinds`). An unbound local is `nil | post`; an
    /// unbound ivar takes `post` alone.
    fn absorb_retry_scopes(
        entry: &TypeEnv,
        scopes: &[TypeEnv],
        interner: &mut Interner,
    ) -> TypeEnv {
        let mut out = entry.clone();
        let nil = interner.nil();
        for scope in scopes {
            for (name, &post) in scope {
                if !Self::retry_kind_name(name) {
                    continue;
                }
                match out.get(name) {
                    Some(&cur) if cur == post => {}
                    Some(&cur) => {
                        let j = rigor_types::Algebra::join(interner, cur, post);
                        drop_indexed_narrowings(&mut out, name);
                        out.insert(name.clone(), j);
                    }
                    None => {
                        let ty = if name.starts_with('@') {
                            post
                        } else {
                            rigor_types::Algebra::join(interner, nil, post)
                        };
                        out.insert(name.clone(), ty);
                    }
                }
            }
        }
        out
    }

    /// First half of `eval_retried_begin`: walk body + clauses once from
    /// `entry`, collect `raise_scopes` (env after each protected-body
    /// statement) and `retry_scopes` (envs along a retrying clause), then
    /// join local/ivar bindings into the entry. `ensure` is not walked.
    #[allow(clippy::too_many_arguments)]
    fn widen_entry_for_retry(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        entry: &TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
    ) -> TypeEnv {
        let (main_body, clauses) = match ast.get(id) {
            Node::BeginRescue {
                main_body, clauses, ..
            } if !clauses.is_empty() => (main_body.clone(), clauses.clone()),
            _ => return entry.clone(),
        };
        if !clauses.iter().any(|c| self.clause_retries(ast, c.span)) {
            return entry.clone();
        }
        let mut scopes: Vec<TypeEnv> = Vec::new();
        let mut body_env = entry.clone();
        for &s in &main_body {
            self.bind_check_statement(ast, s, &mut body_env, effects, indexed, dead, interner, true);
            scopes.push(body_env.clone());
        }
        let body_region = match (main_body.first(), main_body.last()) {
            (Some(&f), Some(&l)) => Some((ast.get(f).span().0, ast.get(l).span().1)),
            _ => None,
        };
        for c in &clauses {
            let mut cenv = entry.clone();
            if let Some(region) = body_region {
                widen_clause_entry(
                    &effects.rebinds,
                    region,
                    &indexed.scope_spans,
                    &mut cenv,
                    interner,
                );
            }
            let retries = self.clause_retries(ast, c.span);
            for &s in &c.body {
                self.bind_check_statement(ast, s, &mut cenv, effects, indexed, dead, interner, true);
                if retries {
                    scopes.push(cenv.clone());
                }
            }
            if retries && c.body.is_empty() {
                scopes.push(cenv);
            }
        }
        Self::absorb_retry_scopes(entry, &scopes, interner)
    }

    /// `rescue_entry_scope` and the forgetting half of `ErrorInfo.rescue_entry`.
    /// A handler can run after any prefix of the protected body, so an
    /// entry-bound `$_` does not survive a possible same-frame setter. `$!`
    /// and `$@` describe the rescued exception and `$?` is unbound (e.g. a
    /// subprocess wait may have raised). Do not synthesize exception/backtrace
    /// types here: the reference's exception matching and guard vetoes are
    /// separate from invalidating the incoming values.
    fn rescue_entry_forgets(
        &self,
        ast: &LoweredAst,
        begin: NodeId,
        env: &TypeEnv,
        interner: &Interner,
    ) -> Vec<String> {
        let bound = |name: &str| {
            env.get(name)
                .is_some_and(|&ty| !matches!(interner.get(ty), Type::Dynamic(_) | Type::Top))
        };
        let mut names: Vec<String> = ["$!", "$@", "$?"]
            .into_iter()
            .filter(|name| bound(name))
            .map(str::to_owned)
            .collect();
        if bound("$_") && self.last_line_may_set(ast, begin) {
            names.push("$_".to_owned());
        }
        names
    }

    fn last_line_may_set(&self, ast: &LoweredAst, begin: NodeId) -> bool {
        let Node::BeginRescue { main_body, .. } = ast.get(begin) else { return false };
        let uid = ast.uid();
        let mut cache = self.last_line_scans.borrow_mut();
        if cache.as_ref().is_some_and(|(cached_uid, _)| *cached_uid != uid) {
            *cache = None;
        }
        let (_, by_begin) = cache.get_or_insert_with(|| (uid, HashMap::new()));
        *by_begin.entry(begin).or_insert_with(|| self.scan_last_line_setters(ast, main_body))
    }

    /// The lowered forms of `LastLine.may_set?`. Use syntax, not liveness:
    /// the oracle checks possible setters even in an arm that folds away.
    pub(crate) fn scan_last_line_setters(&self, ast: &LoweredAst, body: &[NodeId]) -> bool {
        self.scan_last_line_setters_mode(ast, body, true)
    }

    /// The reader/call half of `LastLine.may_set?` — the invalidation a
    /// straight-line continuation needs. Explicit `$_` writes are left to
    /// the ordinary write and join logic: `$_ = "x"` rebinds precisely and a
    /// conditional write already widens, while a bare `gets` proves nothing
    /// about the line it may have read.
    pub(crate) fn scan_last_line_reader_setters(&self, ast: &LoweredAst, body: &[NodeId]) -> bool {
        self.scan_last_line_setters_mode(ast, body, false)
    }

    fn scan_last_line_setters_mode(&self, ast: &LoweredAst, body: &[NodeId], include_writes: bool) -> bool {
        let setter = |name: &str| matches!(name, "gets" | "readline" | "foreach");
        let mut pending = body.to_vec();
        while let Some(id) = pending.pop() {
            let node = ast.get(id);
            match node {
                Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => continue,
                Node::VariableWrite { name, .. } if include_writes && name == "$_" => return true,
                // The compound write itself may be an orphan with an
                // Other/Recovered carrier at the same source start.
                Node::Other { span, .. }
                | Node::Statements { kind: StatementsKind::Recovered, span, .. }
                    if include_writes && self.def_local_marks(ast).writes_name_at(span.0, "$_") => return true,
                Node::MultiWrite { targets, .. } if include_writes && targets.sets_last_line() => return true,
                Node::Loop { index_target: Some(target), .. } if include_writes && target.sets_last_line() => return true,
                Node::BeginRescue { clauses, .. } if include_writes && clauses.iter().any(|c| c.sets_last_line) => return true,
                Node::Call {
                    method, receiver, args, block_span, block_body, explicit_arg_list, ..
                } => {
                    let name = method.as_str();
                    let setter_call = match name {
                        "sub" | "gsub" | "chop" | "chomp" => receiver.is_none(),
                        "eval" | "instance_eval" | "class_eval" | "module_eval" => *explicit_arg_list,
                        "send" | "__send__" | "public_send" => args.first().is_some_and(|&arg| {
                            match ast.get(arg) {
                                Node::StringLit { value, .. } | Node::SymbolLit { value, .. }
                                    if !ast.paren_unwrapped(arg) => setter(value),
                                _ => true,
                            }
                        }),
                        name => setter(name),
                    };
                    if setter_call {
                        return true;
                    }
                    // FreshFrameBlocks: a core execution-context root has its
                    // own last-line slot. Its receiver, arguments and any
                    // `&expr` expression are still evaluated in this frame.
                    if self.last_line_root_call(ast, *receiver, name) {
                        pending.extend(receiver);
                        pending.extend(args);
                        if block_span.is_none() {
                            pending.extend(block_body);
                        }
                        continue;
                    }
                    let block_pass_sets = block_span.is_none() && block_body.iter().any(|&expr| {
                        match ast.get(expr) {
                            Node::SymbolLit { value, .. } if !ast.paren_unwrapped(expr) => setter(value),
                            _ => true,
                        }
                    });
                    if block_pass_sets {
                        return true;
                    }
                }
                _ => {}
            }
            pending.extend(self.flow_children(node).into_iter().map(|(child, _)| child));
        }
        false
    }

    /// Whether the lowered node is one of the reference's
    /// `LastLine::SEQUENCED_NODES` shapes — a node whose handler threads its
    /// parts in order. Anything else that may run a reader is evaluated with
    /// `$_` already forgotten, because one of its operands may run after the
    /// reader.
    fn last_line_sequenced(node: &Node) -> bool {
        matches!(
            node,
            Node::Program { .. }
                | Node::Statements { kind: StatementsKind::Sequence, .. }
                | Node::If { .. }
                | Node::Loop { .. }
                | Node::Case { .. }
                | Node::When { .. }
                | Node::BeginRescue { .. }
                | Node::Logical { .. }
                | Node::Definition { .. }
                | Node::ClassDef { .. }
                | Node::ModuleDef { .. }
                | Node::Lambda { .. }
        )
    }

    fn last_line_precisely_bound(env: &TypeEnv, interner: &Interner) -> bool {
        env.get("$_")
            .is_some_and(|&ty| !matches!(interner.get(ty), Type::Dynamic(_) | Type::Top))
    }

    /// `LastLine`'s plain-reader invalidation: a reader outside a condition
    /// leaves `$_` unbound (nothing proves the line non-nil), so the stale
    /// entry binding must not reach the continuation. Scans run only while a
    /// precise binding exists, as upstream's do.
    fn forget_last_line_reader(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &mut TypeEnv,
        interner: &Interner,
    ) {
        if Self::last_line_precisely_bound(env, interner)
            && self.scan_last_line_reader_setters(ast, &[id])
        {
            env.remove("$_");
        }
    }

    /// Forget `$_` when any statement in `body` may run a plain reader.
    /// The scan is syntactic, like upstream's `may_set?`; callers use it at
    /// a join or clause-entry point where the exact reader position is not
    /// threaded.
    fn forget_last_line_in(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        env: &mut TypeEnv,
        interner: &Interner,
    ) {
        if Self::last_line_precisely_bound(env, interner)
            && body.iter().any(|&s| self.scan_last_line_reader_setters(ast, &[s]))
        {
            env.remove("$_");
        }
    }

    /// Forget `$_` for the plain readers in the statements of `body` that
    /// precede `site`. The statement holding the site is left to the
    /// positional descent, which applies the reader/non-reader order inside
    /// it.
    fn forget_last_line_before_site(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        site: rigor_parse::Span,
        env: &mut TypeEnv,
        interner: &Interner,
    ) {
        for &s in body {
            let sspan = ast.get(s).span();
            if sspan.0 <= site.0 && site.0 < sspan.1 {
                break;
            }
            if sspan.1 <= site.0 {
                self.forget_last_line_reader(ast, s, env, interner);
            }
        }
    }

    /// `true` when `wspan` is a `$!`/`$@` write inside a real rescue begin
    /// contained in `stmt_span`. Ruby restores both specials when that begin
    /// exits, however it exits, so the write is not a conditional-write
    /// effect of any statement at or outside the begin (it remains one for
    /// statements evaluated inside the clause itself).
    fn restored_error_info_write(
        &self,
        ast: &LoweredAst,
        stmt_span: rigor_parse::Span,
        wspan: rigor_parse::Span,
        name: &str,
    ) -> bool {
        if !matches!(name, "$!" | "$@") {
            return false;
        }
        ast.iter().any(|(_, node)| match node {
            Node::BeginRescue { clauses, span, .. } if !clauses.is_empty() => {
                within_span(wspan, *span)
                    && stmt_span.0 <= span.0
                    && span.1 <= stmt_span.1
            }
            _ => false,
        })
    }

    fn last_line_root_call(&self, ast: &LoweredAst, receiver: Option<NodeId>, method: &str) -> bool {
        let Some(receiver) = receiver else { return false };
        let Node::ConstantRead { name, dynamic_base: false, self_anchored: false, .. } = ast.get(receiver)
        else { return false };
        let name = name.trim_start_matches("::");
        matches!((name, method), ("Thread", "new" | "start" | "fork") | ("Fiber" | "Ractor", "new"))
            && !ast.paren_unwrapped(receiver)
            && !self.source.constant_defined_anywhere(name)
    }

    fn decline_rescue_last_line(
        clause: &rigor_parse::RescueClause,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        if clause.sets_last_line && let Some(ty) = env.get_mut("$_") {
            *ty = interner.untyped();
        }
    }

    fn error_info(env: &TypeEnv) -> [Option<TypeId>; 2] {
        ["$!", "$@"].map(|name| env.get(name).copied())
    }

    /// `ErrorInfo.restore`: the handler's exception does not escape the begin.
    fn restore_error_info(env: &mut TypeEnv, saved: [Option<TypeId>; 2]) {
        for (name, bound) in ["$!", "$@"].into_iter().zip(saved) {
            if env.get(name).copied() == bound {
                continue;
            }
            if let Some(ty) = bound {
                env.insert(Rc::from(name), ty);
            } else {
                env.remove(name);
            }
        }
    }

    /// The binding half of `ErrorInfo.rescue_entry`: `$!` is the rescued
    /// exception instance and `$@` its `Array[String]` backtrace. The guard
    /// and backtrace vetoes are upstream's: a class guard the narrowing
    /// does not understand, any `set_backtrace` call in the clause, or a
    /// project `backtrace` definition anywhere leaves the global unbound.
    fn error_info_entry_binds(
        &self,
        ast: &LoweredAst,
        clause: &rigor_parse::RescueClause,
        interner: &mut Interner,
    ) -> Vec<(String, TypeId)> {
        if self.error_info_guarded(ast, &clause.body, clause.bound_name.as_deref()) {
            return Vec::new();
        }
        let exception = self.rescue_reference_type(ast, clause, interner);
        let rescued = self.rescued_error_type(ast, exception, interner);
        let mut out = vec![("$!".to_owned(), rescued)];
        if self.error_info_backtrace_read(ast, &clause.body)
            && !self.error_info_calls_set_backtrace(ast, &clause.body)
            && !self.project_defines_anywhere("backtrace")
        {
            out.push(("$@".to_owned(), self.error_info_backtrace_type(interner)));
        }
        out
    }

    /// `ErrorInfo.rescued_type`: a rescue designator that is not certainly
    /// an `Exception` instance contributes `Dynamic[top]` — a module with a
    /// custom `===`, a non-exception class, or an unresolved name may match
    /// something outside the nominal class.
    pub(crate) fn rescued_error_type(&self, ast: &LoweredAst, exception: TypeId, interner: &mut Interner) -> TypeId {
        let members: Vec<TypeId> = match interner.get(exception) {
            Type::Union(members) => members.clone(),
            _ => vec![exception],
        };
        let mut out = interner.bottom();
        for member in members {
            let member = if self.exception_instance_type(ast, member, interner) {
                member
            } else {
                interner.untyped()
            };
            out = rigor_types::Algebra::join(interner, out, member);
        }
        out
    }

    fn exception_instance_type(&self, ast: &LoweredAst, ty: TypeId, interner: &Interner) -> bool {
        let Type::Nominal { class, .. } = interner.get(ty) else { return false };
        let Some(name) = self
            .index
            .class_name_for_id(*class)
            .or_else(|| self.source.class_name_for_id(*class))
        else {
            return false;
        };
        // `own_case_equality?`: a `define_method(:===)` anywhere in the
        // file cannot be attributed to an owner upstream, so it vetoes
        // every class; a written singleton `===` vetoes the exception class
        // itself or a project ancestor whose singleton method it inherits.
        if self.file_defines_case_equality(ast) || self.project_singleton_case_equality(name) {
            return false;
        }
        self.exception_class_name(name)
    }

    /// `ErrorInfo.defines_case_equality?`: a literal `===` passed to
    /// `define_method`/`define_singleton_method` anywhere in this file. The
    /// reference's discovery bit is file-wide because such a definer cannot
    /// be attributed to its owner; it therefore vetoes every rescue class.
    fn file_defines_case_equality(&self, ast: &LoweredAst) -> bool {
        // The scan's exact predicate, precomputed once by the reach index.
        // One rescue clause per method otherwise pays a whole-file scan just
        // to learn that no `define_method(:===)` exists (rigor-rs#980).
        self.reach_index(ast).defines_case_equality()
    }

    /// The project half of `ErrorInfo.own_case_equality?`: the first
    /// singleton `===` on the class object's own table, an `extend`ed
    /// module's instance surface, or the superclass chain. Includes do not
    /// reach the singleton side, matching `singleton_def_through_ancestors`.
    fn project_singleton_case_equality(&self, class_name: &str) -> bool {
        let mut current = class_name.trim_start_matches("::").to_owned();
        let mut seen = Vec::new();
        loop {
            if seen.iter().any(|n| n == &current) {
                return false;
            }
            seen.push(current.clone());
            if self.source.owner_defines(&current, "===", DefKind::Singleton) {
                return true;
            }
            if self
                .source
                .extended_names(&current)
                .iter()
                .any(|ext| self.source.owner_defines(ext, "===", DefKind::Instance))
            {
                return true;
            }
            let Some(superclass) = self.source.project_superclass(&current) else {
                return false;
            };
            current = superclass.trim_start_matches("::").to_owned();
        }
    }

    /// Whether `name` is certainly below `Exception`, following the
    /// project's written superclass links when the core RBS does not know
    /// the class (`class MyError < StandardError`). Unknown links answer
    /// false, matching `ErrorInfo.rescued_type`'s decline to `Dynamic`.
    fn exception_class_name(&self, name: &str) -> bool {
        let mut current = name.trim_start_matches("::").to_owned();
        let mut seen = Vec::new();
        loop {
            if matches!(
                self.index.class_ordering(&current, "Exception"),
                rigor_index::ClassOrdering::Equal | rigor_index::ClassOrdering::Subclass
            ) {
                return true;
            }
            if seen.iter().any(|n| n == &current) || !self.source.knows_class(&current) {
                return false;
            }
            seen.push(current.clone());
            let Some(superclass) = self.source.discovered_superclass(&current) else {
                return false;
            };
            current = superclass.trim_start_matches("::").to_owned();
        }
    }

    pub(crate) fn error_info_backtrace_type(&self, interner: &mut Interner) -> TypeId {
        let string = self.nominal_or_untyped("String", interner);
        match self.index.class_id("Array") {
            Some(class) => interner.intern(Type::Nominal { class, args: vec![string] }),
            None => interner.untyped(),
        }
    }

    /// `ErrorInfo.guarded?` over the lowered clause body: `$!` (or the
    /// clause's `=> e`, the same object) under a class guard the port does
    /// not narrow jointly means the bound `$!` would contradict the guard.
    pub(crate) fn error_info_guarded(&self, ast: &LoweredAst, body: &[NodeId], reference: Option<&str>) -> bool {
        let mut pending = body.to_vec();
        while let Some(id) = pending.pop() {
            let node = ast.get(id);
            let guarded = match node {
                Node::Call { receiver, method, args, .. } => {
                    (matches!(method.as_str(), "is_a?" | "kind_of?" | "instance_of?" | "respond_to?")
                        && receiver.is_some_and(|r| Self::error_info_read_node(ast, r, reference)))
                        || (method == "==="
                            && args.first().is_some_and(|&a| Self::error_info_read_node(ast, a, reference)))
                }
                Node::Case { predicate: Some(predicate), .. } => {
                    Self::error_info_read_node(ast, *predicate, reference)
                }
                _ => false,
            };
            if guarded {
                return true;
            }
            node_child_ids(node, &mut pending);
        }
        false
    }

    fn error_info_read_node(ast: &LoweredAst, id: NodeId, reference: Option<&str>) -> bool {
        match ast.get(id) {
            Node::VariableRead { name, .. } => name == "$!",
            Node::LocalVariableRead { name, .. } => reference.is_some_and(|r| name == r),
            _ => false,
        }
    }

    pub(crate) fn error_info_backtrace_read(&self, ast: &LoweredAst, body: &[NodeId]) -> bool {
        let mut pending = body.to_vec();
        while let Some(id) = pending.pop() {
            let node = ast.get(id);
            if matches!(node, Node::VariableRead { name, .. } if name == "$@") {
                return true;
            }
            node_child_ids(node, &mut pending);
        }
        false
    }

    pub(crate) fn error_info_calls_set_backtrace(&self, ast: &LoweredAst, body: &[NodeId]) -> bool {
        let mut pending = body.to_vec();
        while let Some(id) = pending.pop() {
            let node = ast.get(id);
            if matches!(node, Node::Call { method, .. } if method == "set_backtrace") {
                return true;
            }
            node_child_ids(node, &mut pending);
        }
        false
    }

    /// The live-arm replay of a real `begin`/`rescue` statement
    /// (rigor-rs#953). The reference's `eval_begin` exits with
    /// `reduce_scopes_with_nil_injection([primary_scope, *live_rescues])`:
    /// the protected body's exit scope — or the `else` clause's, which
    /// replaces it (`eval_begin_primary_under` evaluates `else` from
    /// `body_scope`) — joined with every LIVE rescue arm's exit scope
    /// (`live_rescue_results` drops an arm `branch_terminates?`
    /// proves exits: `rescue; x = "t"; raise` contributes nothing),
    /// nil-injecting a name an arm does not bind. The primary path ALWAYS
    /// contributes — even a body ending in `raise` (`begin; x = "b";
    /// raise; rescue; x = "t"; end` reads `"b" | "t"`).
    ///
    /// Each arm replays as effective live statements on its own entry
    /// clone — a rescue arm's reads of names the protected body changed
    /// come back `untyped` only when the arm mentions the name or the
    /// body writes it more than once (upstream #1837, `ClauseWidening`),
    /// and its `=> e` reference binds inside it only (`rescue_binding`,
    /// falling back to `untyped` when the exception type is not known
    /// exactly — `bind_rescue_reference` binds `Dynamic[top]` regardless;
    /// past the construct `e` nil-injects and stays silent). A `retry`
    /// re-entering the `begin` (rigor-rs#1031) re-walks from
    /// `widen_entry_for_retry`'s local/ivar join — the second walk of
    /// `eval_retried_begin` — rather than declining every written name.
    ///
    /// `ensure` runs on the joined exit scope (`eval_begin_ensure`): its
    /// statements read every name the construct changed as `untyped`,
    /// and only the names it changes land back on `env` — a name the
    /// join produced and the clause did not touch keeps the join
    /// (`begin; x = "b"; rescue; x = "t"; ensure; y = "n"; end`
    /// reads `x : "b" | "t"`, `y : "n"`).
    #[allow(clippy::too_many_arguments)]
    fn bind_live_begin_rescue(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        body: &[NodeId],
        main_body: &[NodeId],
        clauses: &[rigor_parse::RescueClause],
        ensure_body: &[NodeId],
        has_else: bool,
        mutations: &[(rigor_parse::Span, String, String, Option<ShapeKey>)],
        env: &mut TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
    ) {
        let bspan = ast.get(id).span();
        let marks = self.def_local_marks(ast);
        // rigor-rs#1031 — `eval_retried_begin`: re-walk from the local/ivar
        // join of every raise/retry scope. Sigilled names stay at `entry`.
        let mut entry = if marks.has_exit_within(bspan, &[crate::def_local_marks::ExitKind::Retry]) {
            self.widen_entry_for_retry(ast, id, env, effects, indexed, dead, interner)
        } else {
            env.clone()
        };
        // rigor-rs#965 review — the conservative floor the flat pass's
        // `widen_flow_writes` used to give every write in the span. The
        // positional replay binds exactly only a DIRECT write statement in
        // one of its sequences (or a write inside a nested control-flow
        // construct its own delegated handler joins); every other write in
        // the construct — a callee argument floor (`fill(xs)` mutating its
        // parameter, keyed at the whole-call span), a named capture, a
        // write in a `Range` or call operand, a pattern bind — is invisible
        // to the replay, so the precise entry binding would stand in every
        // arm and re-pin the pre-write type downstream where the oracle at
        // least drops it. Floor exactly those names in the entry every arm
        // clones; direct writes keep the exact overlay the brief rows need
        // (`x = "a"; begin; raise; rescue; x = "e"; end` stays `"a" | "e"`).
        let floor = unmanaged_begin_writes(ast, id, main_body, clauses, body, ensure_body, has_else, effects, dead, bspan);
        if !floor.is_empty() {
            Self::widen_names(&mut entry, &floor, interner);
        }
        // Unchanged names keep the (possibly widened) entry, not the
        // pre-`begin` env `join_arm_envs` would otherwise leave standing.
        *env = entry.clone();
        let mut arm_envs: Vec<TypeEnv> = Vec::with_capacity(clauses.len() + 1);
        // The primary path: the protected body's exit scope, replaced by
        // the `else` clause's when one exists (the flat `body` merges it
        // after the clause children and before `ensure_body`).
        let mut primary = entry.clone();
        self.bind_live_arm_stmts(
            ast, main_body, mutations, &mut primary, effects, indexed, dead, interner,
        );
        if has_else {
            let clause_ids: usize = clauses
                .iter()
                .map(|c| c.exceptions.len() + c.body.len())
                .sum();
            let else_stmts =
                &body[main_body.len() + clause_ids..body.len() - ensure_body.len()];
            self.bind_live_arm_stmts(
                ast, else_stmts, mutations, &mut primary, effects, indexed, dead, interner,
            );
        }
        arm_envs.push(primary);
        // A rescue arm runs after the body raised from any point in it.
        // `ClauseWidening` (upstream #1837/#1839) does NOT widen every name
        // the body wrote — only one the arm MENTIONS (reads or writes:
        // `rescue; y = x` reads `x` untyped) or one the body writes MORE
        // THAN ONCE (it can hold a value neither the entry nor the body's
        // exit binds); a name written once and never mentioned leaves the
        // arm at its entry binding, which the join then pairs with the
        // body's exit binding (`begin; x = "b"; rescue; nil; end` reads
        // `"a" | "b"`). The per-name census is the marks write table — its
        // `all_writes` covers `for` indices, `rescue => e` references,
        // masgn and sigilled-op targets the reference's
        // `LOCAL_WRITE_NODES | InstanceVariable*Node` set walks, and
        // `write_positions_outside` already drops the `def`/`class`/
        // `module` nested scopes the reference's `SCOPE_BODY_NODES` skips.
        let body_census = self.clause_census(ast, &marks, main_body);
        let write_counts = &body_census.0;
        let forgotten = self.rescue_entry_forgets(ast, id, &entry, interner);
        for clause in clauses {
            // `live_rescue_results` — an arm that unconditionally exits
            // leaves through the `begin` and contributes no scope.
            if crate::class_narrowing::branch_terminates(self, ast, &clause.body) {
                continue;
            }
            let mut e = entry.clone();
            Self::widen_names(&mut e, &forgotten, interner);
            Self::decline_rescue_last_line(clause, &mut e, interner);
            for (name, ty) in self.error_info_entry_binds(ast, clause, interner) {
                e.insert(Rc::from(name.as_str()), ty);
            }
            // Body writes never flow in as values. `ClauseWidening`'s
            // names read as `untyped` where the entry already binds them.
            let clause_census = self.clause_census(ast, &marks, &clause.body);
            let mentions = &clause_census.1;
            let untyped = interner.untyped();
            for (name, n) in write_counts {
                if (*n > 1 || mentions.contains(name)) && e.contains_key(name.as_str()) {
                    e.insert(Rc::from(name.as_str()), untyped);
                }
            }
            // `bind_rescue_reference` binds `e` inside the arm even when
            // its exception type is not known exactly — the reference
            // binds `Dynamic[top]` there, so an unresolvable list must not
            // leave `e` at its entry binding.
            let mut bound_e = false;
            for (name, ty) in self.rescue_binding(ast, clause, interner) {
                bound_e = true;
                e.insert(Rc::from(name.as_str()), ty);
            }
            if !bound_e {
                if let Some(name) = &clause.bound_name {
                    e.insert(Rc::from(name.as_str()), untyped);
                }
            }
            // `rescue => h[:e]` stores the exception through `[]=` on the
            // receiver as the clause ENTERS (`bind_rescue_reference`,
            // rigor-rs#134): the `index_writes` mark sits in the clause's
            // pre-body region — exceptions and the `=>` reference —
            // which no replayed statement's span covers. Rooted at the
            // `begin` the conditional path floors it, the same widen
            // the flat `_` arm gave it.
            let body_start = clause
                .body
                .first()
                .map(|&b| ast.get(b).span().0)
                .unwrap_or(clause.span.1);
            self.widen_mutated_locals(
                ast,
                mutations.iter(),
                indexed, dead, true,
                id,
                (clause.span.0, body_start),
                &mut e,
                interner,
            );
            self.bind_live_arm_stmts(
                ast, &clause.body, mutations, &mut e, effects, indexed, dead, interner,
            );
            arm_envs.push(e);
        }
        // The `join_arm_writes_bound` memberwise join, minus its
        // suspect-arm decline: the primary path contributes its exit
        // scope unconditionally, and a leaving rescue arm was dropped
        // above rather than declining every written name.
        self.join_arm_envs(&entry, &arm_envs, &[], env, interner);
        if !ensure_body.is_empty() {
            // `eval_begin_ensure` — the clause runs on the JOINED scope,
            // reading every name the construct before it changed as
            // `untyped`; only the names it changes land back.
            let espan = crate::def_local_marks::body_span(ast, ensure_body)
                .unwrap_or(bspan);
            let stale = marks.changed_within((bspan.0, espan.0));
            // `changed` gates which names land back, so it must see every
            // write the clause can make — including one whose byte span
            // escapes the clause's hull (a heredoc interpolation body,
            // which the span-keyed census misses; rigor-rs#965). The
            // structural walk covers the in-span writes too.
            let mut changed = marks.changed_within(espan);
            let no_skip = std::collections::HashSet::new();
            for &s in ensure_body {
                for name in Self::construct_local_writes(ast, s, &no_skip) {
                    if !changed.contains(&name) {
                        changed.push(name);
                    }
                }
            }
            let mut eenv = env.clone();
            Self::widen_names(&mut eenv, &stale, interner);
            self.bind_live_arm_stmts(
                ast, ensure_body, mutations, &mut eenv, effects, indexed, dead, interner,
            );
            for name in changed {
                if let Some(&ty) = eenv.get(name.as_str()) {
                    env.insert(Rc::from(name.as_str()), ty);
                }
            }
        }
        Self::restore_error_info(env, Self::error_info(&entry));
    }

    /// The `join_with_nil_injection` memberwise join over ALREADY-REPLAYED
    /// arm envs (a folded `begin`/`rescue`'s arm envs,
    /// [`Self::bind_live_arm_case`]'s branch envs): every name an arm binds
    /// gets the union of the type each arm leaves it at — the entry binding
    /// on an arm that does not rebind it, `nil` when it was unbound both
    /// there and at entry (`reduce_scopes_with_nil_injection` nil-injects
    /// locals), `untyped` for a sigilled name — the reference's arm join
    /// DROPS a binding one arm holds (locals alone are nil-injected), so
    /// the flat env declines it (rigor-rs#891). A name in `skip` keeps
    /// `env`'s current binding — [`Self::bind_live_arm_case`] uses it to
    /// decline a name a `when` condition or `in` pattern may write, a
    /// write the arm replay cannot see (rigor-rs#954).
    fn join_arm_envs(
        &self,
        entry: &TypeEnv,
        arm_envs: &[TypeEnv],
        skip: &[String],
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        let nil = interner.nil();
        let mut bound: Vec<String> = Vec::new();
        for ae in arm_envs {
            for (name, _) in ae.iter() {
                if !bound.iter().any(|b| b.as_str() == &**name) {
                    bound.push(name.to_string());
                }
            }
        }
        let stale_facts: Vec<Rc<str>> = env
            .keys()
            .filter(|name| {
                let key: &str = name;
                crate::match_facts::is_fact_key(key)
                    && arm_envs
                        .iter()
                        .any(|ae| ae.get(key).is_none())
            })
            .cloned()
            .collect();
        for name in stale_facts {
            env.remove(&*name);
        }
        for name in bound {
            if skip.iter().any(|s| s.as_str() == name) {
                continue;
            }
            // A `\u{1f}`-keyed synthetic record — an indexed narrowing
            // or a match-global slot — takes the sigilled side of the
            // join, not nil-injection: a scope that lacks the record is
            // a scope where the slot is UN-NARROWED, so the joined
            // scope drops it outright (the reference's arm join drops a
            // binding an arm lacks; locals alone are nil-injected).
            // Keeping `env`'s stale record would answer a union no
            // joined scope held — `h[:a] ||= "s"; case c; when 1;
            // h.default ||= 0; end` kills the `h[:a]` record on its
            // live arm AND on the oracle's join (rigor-rs#954).
            if name.contains('\u{1f}')
                && arm_envs.iter().any(|ae| ae.get(name.as_str()).is_none())
            {
                env.remove(&*name);
                continue;
            }
            // Only names an arm actually CHANGED need the join; a name no
            // arm rebinds keeps its entry binding.
            if arm_envs
                .iter()
                .all(|ae| ae.get(name.as_str()) == entry.get(name.as_str()))
            {
                continue;
            }
            let absent = if crate::def_local_marks::is_sigilled(&name) {
                interner.untyped()
            } else {
                nil
            };
            let mut members: Vec<TypeId> = Vec::new();
            for ae in arm_envs {
                let ty = ae
                    .get(name.as_str())
                    .or_else(|| entry.get(name.as_str()))
                    .copied()
                    .unwrap_or(absent);
                if !members.contains(&ty) {
                    members.push(ty);
                }
            }
            let joined = members
                .iter()
                .skip(1)
                .fold(members[0], |acc, &m| rigor_types::Algebra::join(interner, acc, m));
            env.insert(Rc::from(name.as_str()), joined);
        }
    }

    /// The live-arm replay of a `case`/`case…in` statement (rigor-rs#954) —
    /// `eval_case`'s `join_case_branch_scopes` shape on
    /// [`Self::bind_live_arm_stmts`]'s folded path: the subject predicate
    /// runs unconditionally, each branch body is replayed on the
    /// POST-PREDICATE entry as effective live statements, and the live
    /// arms' exit scopes join with nil-injection. A branch
    /// `branch_terminates?` proves exits contributes no scope — for a
    /// `WhenNode`/`InNode`/`ElseNode` only the Bot-type half of
    /// `branch_terminates?` speaks, which
    /// [`crate::class_narrowing::value_branch_terminates`] ports; when every
    /// branch exits the reference still joins them all (its
    /// `live.empty?` fallback). A `case`/`when` with no `else` contributes
    /// the entry scope as its no-match arm; a `case`/`in` raises on no
    /// match, so its absent `else` contributes nothing
    /// (`pattern_case_matches_every_path?`).
    ///
    /// Two positions the per-branch replay cannot model stay declined:
    /// a `when` CONDITION or `in` PATTERN that writes a name binds it on
    /// the oracle (`run_when_test` / `apply_in_pattern_bindings`) —
    /// joining the arm envs memberwise without it could answer a member
    /// the reference's scope never held (`when (x = "s"); else; x = "t"`
    /// is `"s" | "t"` there, not `"a" | "t"`), so every name the
    /// pre-body region writes keeps `env`'s widened binding. A MUTATION
    /// in the same region ran before the body on every path that reaches
    /// it, so it floors the name in the arm envs the path threads
    /// (clause `i`'s tests run on the paths of clause `i`'s body and of
    /// every later clause, and on the `else` path).
    #[allow(clippy::too_many_arguments)]
    fn bind_live_arm_case(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        mutations: &[(rigor_parse::Span, String, String, Option<ShapeKey>)],
        env: &mut TypeEnv,
        effects: &FlowEffects,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        interner: &mut Interner,
    ) {
        let Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } = ast.get(id)
        else {
            return;
        };
        let (predicate, branches, else_body) =
            (*predicate, branches.clone(), else_body.clone());
        let cspan = ast.get(id).span();
        // `seed` freezes the env BEFORE the decline widens: the arm envs
        // replay from it (the `when Integer; x = "s"` no-else arm's
        // no-match sibling contributes the ENTRY binding — `"a" | "s"`,
        // not `"s" | Dynamic`), and the join's unchanged check reads it.
        let seed = env.clone();
        // The same blanket decline `bind_check_statement_effects`'s
        // `other` arm gives every statement: a write or mutation the arm
        // replay below cannot bind (a `when` condition, an `in` pattern,
        // a `for`/`while` body inside an arm, a terminated arm) keeps
        // this widened binding. Idempotent on the folded path —
        // `widen_flow_writes`/`widen_mutated_locals` already declined
        // the same positions — and required on the plain-statement
        // path, where `env` still holds the pre-`case` binding.
        let live_rebinds: Vec<_> = effects
            .rebinds_within(cspan)
            .filter(|(w, _)| dead.write_reaches(ast, *w, (cspan.1, cspan.1)))
            .cloned()
            .collect();
        widen_flow_writes(live_rebinds.iter(), cspan, env, interner);
        self.drop_indexed_rebinds(live_rebinds.iter(), cspan, indexed, env);
        self.widen_mutated_locals(
            ast, mutations.iter(), indexed, dead, true, id, cspan, env, interner,
        );
        // The predicate evaluates unconditionally before every branch
        // (`sub_eval(node.predicate, scope)` → `post_pred`): its own
        // writes bind and its own mutations land the nominal — on `env`
        // AND on `seed`, since every arm's entry IS the post-predicate
        // scope.
        let mut seed = seed;
        if let Some(p) = predicate {
            let pspan = ast.get(p).span();
            self.widen_mutated_locals(
                ast, mutations.iter(), indexed, dead, true, id, pspan, env, interner,
            );
            self.bind_statement(ast, p, env, interner);
            self.widen_mutated_locals(
                ast, mutations.iter(), indexed, dead, true, id, pspan, &mut seed, interner,
            );
            self.bind_statement(ast, p, &mut seed, interner);
        }
        let marks = self.def_local_marks(ast);
        // Each branch's replayable body and the pre-body region its tests
        // occupy (a `when`'s conditions, an `in` clause's lowered pattern —
        // the `BeginRescue` carrier's `body[0]`).
        let mut bodies: Vec<&[NodeId]> = Vec::with_capacity(branches.len() + 1);
        let mut test_regions: Vec<Option<rigor_parse::Span>> =
            Vec::with_capacity(branches.len());
        let mut test_names: Vec<String> = Vec::new();
        let sigilled = self.sigilled_writes(ast);
        for &b in &branches {
            let bspan = ast.get(b).span();
            let body = match ast.get(b) {
                Node::When { body, .. } => body.as_slice(),
                // An `in` clause's carrier holds [pattern, *statements] —
                // the replay covers the statements; the pattern's
                // writes (the `UnmodeledWrite`'s names at the clause's
                // own span) stay declined: `bind_statement` cannot
                // elaborate a pattern.
                Node::BeginRescue { body, .. } => body.get(1..).unwrap_or(&[]),
                _ => &[][..],
            };
            bodies.push(body);
            // The pre-body TEST region — a `when`'s conditions, an `in`
            // clause's pattern, and the `UnmodeledWrite` node a pattern
            // lowering planted at the clause's own span — holds writes
            // the arm replay cannot bind: every position under it is
            // `blocked` at lowering (rigor-rs#362 — `case_when_scopes`
            // shape-narrows the tests rather than `sub_eval`-ing them,
            // and whether the reference then lands the write is
            // context-dependent — rigor-rs#357 shows it dropped under a
            // `rescue` modifier). The names keep `env`'s widened
            // binding through the join's `skip` list.
            let body_start = body
                .first()
                .map(|&f| ast.get(f).span().0)
                .unwrap_or(bspan.1);
            let test = (bspan.0 < body_start).then_some((bspan.0, body_start));
            test_regions.push(test);
            if let Some(tspan) = test {
                for n in marks.written_within(tspan) {
                    if !test_names.iter().any(|t| t.as_str() == n) {
                        test_names.push(n);
                    }
                }
                for (wspan, n) in sigilled.iter() {
                    if tspan.0 <= wspan.0
                        && wspan.1 <= tspan.1
                        && !test_names.iter().any(|t| t.as_str() == n)
                    {
                        test_names.push(n.clone());
                    }
                }
            }
        }
        let all_when = branches
            .iter()
            .all(|&b| matches!(ast.get(b), Node::When { .. }));
        let has_else = !else_body.is_empty();
        if has_else {
            bodies.push(else_body.as_slice());
        }
        // (body, how many leading test regions ran on this arm's path);
        // a `case`/`when` without `else` adds the no-match arm — every
        // test ran on it, and its scope is the entry unchanged.
        let mut live: Vec<(&[NodeId], usize)> = Vec::with_capacity(bodies.len() + 1);
        let mut exited_arms: Vec<&[NodeId]> = Vec::new();
        for (i, arm) in bodies.iter().enumerate() {
            if !crate::class_narrowing::value_branch_terminates(self, ast, arm) {
                live.push((*arm, (i + 1).min(test_regions.len())));
            } else {
                exited_arms.push(*arm);
            }
        }
        if !has_else && all_when {
            live.push((&[], test_regions.len()));
        }
        // `join_case_branch_scopes` falls back to the FULL join when every
        // branch exits (the merge is unreachable but the continuation
        // scope stays well-formed).
        if live.is_empty() {
            for (i, arm) in bodies.iter().enumerate() {
                live.push((*arm, (i + 1).min(test_regions.len())));
            }
            if !has_else && all_when {
                live.push((&[], test_regions.len()));
            }
            exited_arms.clear();
        }
        let mut arm_envs: Vec<TypeEnv> = Vec::with_capacity(live.len());
        for &(arm, tests) in &live {
            let mut e = seed.clone();
            for tspan in test_regions.iter().take(tests).flatten() {
                self.widen_mutated_locals(
                    ast, mutations.iter(), indexed, dead, true, id, *tspan, &mut e, interner,
                );
            }
            self.bind_live_arm_stmts(
                ast, arm, mutations, &mut e, effects, indexed, dead, interner,
            );
            // A name the arm CHANGES but the replay could not rebind — a
            // `for`/`while` body's write the loop arm declined, a
            // mutation in a position `widen_mutated_locals` floors
            // without landing — still holds the SEED binding. The
            // oracle's arm scope holds whatever the unreachable write
            // left there instead, so joining the stale entry member
            // answers a union the reference never produces (`for i in
            // [1]; x = "s"` in one arm gave `"a" | "t"` for an
            // `"a" | "s" | "t"` oracle) — decline it, the same side
            // `arm_suspect`'s whole-arm fallback takes.
            if let Some(aspan) = crate::def_local_marks::body_span(ast, arm) {
                let untyped = interner.untyped();
                for name in marks.changed_within(aspan) {
                    if e.get(name.as_str()) == seed.get(name.as_str()) {
                        e.insert(Rc::from(name.as_str()), untyped);
                    }
                }
            }
            arm_envs.push(e);
        }
        self.join_arm_envs(&seed, &arm_envs, &test_names, env, interner);
        // Upstream #3446: an exhaustive `case`/`when` without `else` has no
        // no-match arm, so a name its clauses write does not join the entry
        // binding (or the injected `nil`). This walk does not narrow the
        // subject; where it may be exhausted, what the clauses write
        // declines.
        if self.case_may_exhaust_subject(ast, id) {
            Self::widen_names(env, &marks.changed_within(cspan), interner);
        }
        // Issue #3118 / #4091 — `join_case_branch_scopes` binds the locals
        // only an exited clause declares after the live-scope reduce
        // (`ExitedArmLocals.bind`). A name the continuation already binds
        // keeps its binding; a re-entrant `case` binds nothing.
        let untyped = interner.untyped();
        for arm in exited_arms {
            let own = crate::exited_arm_locals::own_names(ast, arm);
            for name in &own {
                if !seed.contains_key(name.as_str())
                    && !arm_envs.iter().any(|ae| ae.contains_key(name.as_str()))
                    && env.get(name.as_str()) == Some(&untyped)
                {
                    env.remove(name.as_str());
                }
            }
            let certain = crate::class_narrowing::branch_certainly_exits(self, ast, arm);
            let mut arm_env = seed.clone();
            self.bind_live_arm_stmts(ast, arm, &[], &mut arm_env, effects, indexed, dead, interner);
            crate::exited_arm_locals::bind_env(
                self, ast, id, arm, env, &arm_env, certain, interner,
            );
        }
    }

    /// Apply the `local.<mutator>(…)` entries inside `span` to `env` — the
    /// flat-env port of the reference's `MutationWidening` (`widen_after_call`
    /// runs on every statement). A mutation on an all-`Uncond` descent from
    /// `root` ([`Self::path_unconditional`]) — the statement's own call, a
    /// write's unconditional operand, a positional argument — definitely
    /// ran, so the binding becomes the widened nominal outright and a later
    /// `a.frobnicate` keeps firing (the reference's sequential rebind,
    /// rigor-rs#136). A mutation in a conditional position (inside an `if`
    /// branch, a `&&` operand, a `rescue` arm — including `begin`'s main
    /// body, whose `rescue` exit can leave it unrun) widens to `Dynamic`
    /// instead, where the flat env cannot reproduce `Scope#join`, handing
    /// the convergence question to the collection-shape pass: two edges that
    /// mint the same carrier join back to it and still fire through
    /// `check_collection_call`'s Dynamic gate, while divergent edges decline
    /// there and stay silent — exactly the reference's union-then-decline
    /// (rigor-rs#139).
    ///
    /// `indexed` threads the rigor-rs#325 side table: a recovery-flagged
    /// `operand` `h[k] ||= v` mints the receiver's nominal where strict
    /// `path_unconditional` declines — the reference's `IndexWriteWidening`
    /// applies it unconditionally at an evaluated operand position — and
    /// records its stored slot (`eval_index_or_write` →
    /// `Scope#with_indexed_narrowing`) through [`Self::apply_mutation_effects`].
    // too_many_arguments: shared replay context — a bundle struct would obscure.
    #[allow(clippy::too_many_arguments)]
    // `mutations` is an ITERATOR, not a slice: the `bind_check_statement`
    // arms that dead-gate the table used to `.cloned().collect()` a filtered
    // Vec per statement — two `String` clones plus a `ShapeKey` clone per
    // entry, O(mutations) per replayed call subtree — the largest single
    // allocation stream of rigor-rs#658's mutator chain.
    fn widen_mutated_locals<'m>(
        &self,
        ast: &LoweredAst,
        mutations: impl Iterator<Item = &'m (rigor_parse::Span, String, String, Option<ShapeKey>)>,
        indexed: &IndexedFlow,
        dead: &crate::dead::DeadPositions,
        slot_floor: bool,
        root: NodeId,
        span: rigor_parse::Span,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        for (wspan, name, method, drop_key) in mutations {
            if !(span.0 <= wspan.0 && wspan.1 <= span.1) {
                continue;
            }
            self.apply_mutation_effects(
                ast,
                indexed,
                root,
                true,
                *wspan,
                name,
                method,
                drop_key.as_ref(),
                env,
                interner,
            );
        }
        // The slot table and the other element-read chains land in ONE
        // source order — both rebuild the root local's binding, and two
        // mutators of one carrier compose in the order they ran.
        let in_span = |s: rigor_parse::Span| span.0 <= s.0 && s.1 <= span.1;
        let mut landings: Vec<(rigor_parse::Span, Result<usize, usize>)> = indexed
            .slot_mutations
            .iter()
            .enumerate()
            .filter(|(_, m)| in_span(m.span))
            .map(|(i, m)| (m.span, Ok(i)))
            .chain(indexed.element_reads_within(span).map(|(i, m)| (m.span, Err(i))))
            .collect();
        landings.sort_by_key(|(s, _)| s.0);
        for (mspan, which) in landings {
            // The same liveness the rebind tables apply (#362): a
            // slot mutation in a position whose scope reaches the
            // join point (`dead.write_reaches`) may floor the
            // binding when the call may not have run; one in a
            // scope that dies first (a terminated arm) leaves the
            // binding standing, exactly as its writes were dropped.
            let live = dead.write_reaches(ast, mspan, (span.1, span.1));
            // A slot mutation inside a block body's `break` argument
            // widens no RECORD anywhere — `join_block_break_bindings`
            // drops every scope effect but the locals (rigor-rs#407).
            // The local itself still changed: the reference's block-level
            // `widen_outer_element_read` widens it with no argument types
            // (`[1].each { break b[0] << 1 }` answers `[Array[[]]]`), which
            // the port does not model — it floors a literal-shape binding
            // (the only root `widen_through_path` rebuilds), as the rebind
            // this landing replaced did, never keeping the stale literal. A
            // nominal root (`h = {}; h[:a] ||= "s"`) stands on both sides.
            if ast.in_block_break_locals_only_carrier(mspan) {
                let name = match which {
                    Ok(i) => &indexed.slot_mutations[i].name,
                    Err(i) => &indexed.element_reads[i].name,
                };
                if live && slot_floor && self.literal_shape_bound(env, name, interner) {
                    // `widen_through_path`'s nil leaves the binding standing
                    // on the reference too (`h = {a: 1}; [1].each { break
                    // h[:a] << 2 }` keeps `{ a: 1 }`: `Integer#<<` mutates
                    // nothing — rigor-rs#407's row).
                    let changes = match which {
                        Ok(i) => self
                            .rebuild_element_carrier(ast, indexed, &indexed.slot_mutations[i], env, interner)
                            .is_some(),
                        Err(i) => self.element_read_rebuild(ast, indexed, &indexed.element_reads[i], env, interner).is_some(),
                    };
                    if changes {
                        env.insert(Rc::from(name.as_str()), interner.untyped());
                    }
                }
                continue;
            }
            match which {
                Ok(i) => self.apply_slot_mutation(
                    ast, indexed, root, &indexed.slot_mutations[i], live, slot_floor, env, interner,
                ),
                Err(i) => self.apply_element_read(
                    ast, indexed, root, &indexed.element_reads[i], live, slot_floor, env, interner,
                ),
            }
        }
        // Upstream #2677 — the unfiltered `alias_mutations` covers the
        // block- and def-internal mutators the named tables drop; a
        // toplevel mutation may floor twice, harmlessly
        // (`widen_mutated_binding` declines an already-widened carrier).
        for am in &indexed.alias_mutations {
            if am.span.0 >= span.0 && am.span.1 <= span.1 {
                self.floor_alias_linked(
                    ast,
                    indexed,
                    &am.name,
                    &am.method,
                    am.span,
                    am.part_only,
                    env,
                    interner,
                );
                if indexed.foreign_names.contains(&am.name)
                    || indexed
                        .held_all_spans
                        .iter()
                        .any(|s| s.0 <= am.span.0 && am.span.1 <= s.1)
                {
                    self.floor_held_locals(indexed, am.span, env, interner);
                }
            }
        }
        for (mspan, _method) in &indexed.held_mutations {
            if mspan.0 >= span.0 && mspan.1 <= span.1 {
                self.floor_held_locals(indexed, *mspan, env, interner);
            }
        }
    }

    /// Upstream `AliasMutationFloor`'s held-local floor: a shape mutation on
    /// a receiver that may be another local's object floors every held local
    /// whose hand-off may have run first; a frame call (`binding` / `eval` /
    /// a frame-name call) aliases every local in its scope.
    fn floor_held_locals(
        &self,
        indexed: &IndexedFlow,
        mutation_span: rigor_parse::Span,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        let untyped = interner.untyped();
        if indexed
            .held_all_spans
            .iter()
            .any(|s| s.0 <= mutation_span.0 && mutation_span.1 <= s.1)
        {
            let names: Vec<crate::LocalKey> = env.keys().cloned().collect();
            for name in names {
                if !name.starts_with('@') && !name.starts_with('$') {
                    env.insert(name, untyped);
                }
            }
            return;
        }
        for (hspan, names) in &indexed.held_locals {
            if hspan.0 > mutation_span.0 {
                continue;
            }
            for name in names {
                if env.contains_key(name.as_str()) {
                    env.insert(Rc::from(name.as_str()), untyped);
                }
            }
        }
    }

    /// The `h[k] -> stored` pairs every in-span `operand` `||=` writes —
    /// `eval_index_or_write`'s `with_indexed_narrowing` record — computed on
    /// `env` AS ENTERED: `index_write_stored_type` reads the slot's `current`
    /// and the rvalue before `IndexWriteWidening` touches the receiver, so
    /// this MUST run before the span's rebind/mutation widenings land. A
    /// `None` `slot_stored_type` declines the record (a `Dynamic`/`Top`
    /// receiver — `fully_tracked_receiver_type?`, upstream issue #544).
    #[allow(clippy::too_many_arguments)]
    fn stored_slot_writes(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        root: NodeId,
        span: rigor_parse::Span,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<(rigor_parse::Span, String, TypeId)> {
        if indexed.slot_writes.is_empty() {
            return Vec::new();
        }
        let marks = self.path_marks(ast, root);
        indexed
            .slot_writes
            .iter()
            .filter(|w| w.span.0 >= span.0 && w.span.1 <= span.1)
            .filter(|w| {
                marks
                    .operand(w.span)
                    .unwrap_or_else(|| self.path_operand_evaluated(ast, root, w.span))
            })
            .filter_map(|w| {
                self.slot_stored_type(ast, w, env, interner)
                    .map(|ty| (w.span, indexed_narrowing_key(&w.name, &w.key), ty))
            })
            .collect()
    }

    /// The second half of one statement's indexed-narrowing effect for the
    /// always-truthy env, whose bindings `widen_flow_writes` already moved:
    /// the `Scope#type_of=` rebind drops, the `invalidate_after_call`
    /// `[]=`/mutator drops, the `with_indexed_narrowing` inserts, and the
    /// `widen_mutated_slot` element-mutator widenings — all in SOURCE order
    /// so `h[:a] ||= 1; h[:a] = 2` leaves the slot dropped while
    /// `h[:a] ||= []; h[:a] << 1` widens the record it just wrote.
    #[allow(clippy::too_many_arguments)]
    fn land_indexed_stored(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        root: NodeId,
        span: rigor_parse::Span,
        rebinds: &[(rigor_parse::Span, String)],
        mutations: &[(rigor_parse::Span, String, String, Option<ShapeKey>)],
        stored: Vec<(rigor_parse::Span, String, TypeId)>,
        env: &mut TypeEnv,
        interner: &mut Interner,
    ) {
        self.drop_indexed_rebinds(rebinds.iter(), span, indexed, env);
        // The element-read chains' record half — the rebind drop they
        // replaced (`apply_element_read`).
        for (_, m) in indexed.element_reads_within(span) {
            if !ast.in_block_break_locals_only_carrier(m.span)
            {
                drop_indexed_narrowings(env, &m.name);
            }
        }
        // Merge the three event lists by span start; kind order on a tie is
        // drop < insert < slot-widen (a `h[k] = v` after the `||=` still
        // drops the record the `||=` just wrote).
        enum Ev {
            Drop(usize),
            Insert(usize),
            SlotMut(usize),
        }
        let mut events: Vec<(rigor_parse::Span, Ev)> = Vec::new();
        for (i, (wspan, ..)) in mutations.iter().enumerate() {
            if wspan.0 >= span.0 && wspan.1 <= span.1 {
                events.push((*wspan, Ev::Drop(i)));
            }
        }
        for (i, (wspan, ..)) in stored.iter().enumerate() {
            events.push((*wspan, Ev::Insert(i)));
        }
        for (i, m) in indexed.slot_mutations.iter().enumerate() {
            if m.span.0 >= span.0 && m.span.1 <= span.1 {
                events.push((m.span, Ev::SlotMut(i)));
            }
        }
        events.sort_by_key(|(s, ev)| {
            (
                s.0,
                match ev {
                    Ev::Drop(_) => 0,
                    Ev::Insert(_) => 1,
                    Ev::SlotMut(_) => 2,
                },
            )
        });
        for (_, ev) in events {
            match ev {
                Ev::Drop(i) => {
                    let (wspan, name, method, drop_key) = &mutations[i];
                    // The `apply_mutation_effects` locals-only gate
                    // (rigor-rs#363): a `break` argument's scope lands on
                    // the locals-only break join, so the record drop
                    // applies nowhere — except an iterated-body
                    // content-scan call, whose writeback-joined rebind
                    // declines the read anyway.
                    if !crate::flow_writes::break_join_suppresses(ast, *wspan, method) {
                        self.drop_indexed_mutation(name, method, drop_key.as_ref(), env);
                    }
                }
                Ev::Insert(i) => {
                    env.insert(Rc::from(stored[i].1.as_str()), stored[i].2);
                }
                Ev::SlotMut(i) => {
                    // `join_block_break_bindings` drops the widening
                    // (rigor-rs#407).
                    if !ast.in_block_break_locals_only_carrier(
                        indexed.slot_mutations[i].span,
                    ) {
                        // `replay_one`'s events replay one statement's
                        // scope effects; the binding half stays OFF here
                        // (the def-local env's element widening is a
                        // separate slice — master's replay never touched
                        // the binding, and an undecided arm's join is not
                        // modelled), so the record half alone lands.
                        self.apply_slot_mutation(
                            ast,
                            indexed,
                            root,
                            &indexed.slot_mutations[i],
                            false,
                            false,
                            env,
                            interner,
                        );
                    }
                }
            }
        }
        // Upstream #2677 — the unfiltered `alias_mutations` covers the
        // block- and def-internal mutators the named tables drop; a
        // toplevel mutation may floor twice, harmlessly
        // (`widen_mutated_binding` declines an already-widened carrier).
        for am in &indexed.alias_mutations {
            if am.span.0 >= span.0 && am.span.1 <= span.1 {
                self.floor_alias_linked(
                    ast,
                    indexed,
                    &am.name,
                    &am.method,
                    am.span,
                    am.part_only,
                    env,
                    interner,
                );
            }
        }
    }

    /// `Scope#type_of=`'s rebind invalidation: a local rebound anywhere in
    /// `span` drops every indexed narrowing rooted at it.
    fn drop_indexed_rebinds<'r>(
        &self,
        rebinds: impl Iterator<Item = &'r (rigor_parse::Span, String)>,
        span: rigor_parse::Span,
        indexed: &IndexedFlow,
        env: &mut TypeEnv,
    ) {
        // A `name\u{1f}key` env entry is only ever minted from an
        // `indexed.slot_writes` record — where there are none the O(env)
        // `retain` inside `drop_indexed_narrowings` cannot find anything,
        // and a flat generated file pays it once per statement
        // (rigor-rs#424).
        if indexed.slot_writes.is_empty() {
            return;
        }
        for (wspan, name) in rebinds {
            if wspan.0 >= span.0 && wspan.1 <= span.1 {
                drop_indexed_narrowings(env, name);
            }
        }
    }

    /// The `arg_types` [`Self::widen_mutated_binding`]'s content joins
    /// read — `mutator_arg_types` (`statement_evaluator.rb:2152`) for a
    /// `Call` mutator and `index_write_arg_types`
    /// (`statement_evaluator.rb:1952`) for a compound index write, typed
    /// on the pre-widening `env` exactly as the reference types them on
    /// the entry scope. `Option` members carry `index_store_form`'s splat
    /// `nil` mark; the empty vec is `NO_ARG_TYPES`, which reproduces the
    /// pre-join widening.
    ///
    /// A `[]=` mark with no call/index-write site — a multi-assign, `for`
    /// or `rescue` index target, whose stored key and decomposed value
    /// this slice cannot read — still takes the unknown-pair join: the
    /// reference's `widen_index_target` types them there, and the untyped
    /// pair lands the same `Dynamic[top]` floor.
    fn mutation_arg_types(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        wspan: rigor_parse::Span,
        method: &str,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<Option<TypeId>> {
        let Some(&site) = indexed.arg_sites.get(&wspan) else {
            return if method == "[]=" {
                let u = interner.untyped();
                vec![Some(u), Some(u)]
            } else {
                Vec::new()
            };
        };
        match ast.get(site) {
            Node::Call {
                args,
                args_plain_positional,
                ..
            } => {
                // `AliasMutationFloor.literal_send_target` — a literal
                // `send` is the call it makes, with the method symbol
                // dropped from the argument list.
                let offset = usize::from(literal_send_target(ast, ast.get(site)).is_some());
                let plain = *args_plain_positional;
                args.iter()
                    .skip(offset)
                    .enumerate()
                    .map(|(i, &a)| {
                        // `content_arg_types`' splat `nil` mark
                        // (statement_evaluator.rb:8793) — a splat in a
                        // `[]=` index position leaves the store's arity
                        // open. The lowered AST keeps no per-argument
                        // plainness, so a call ANY argument of which is
                        // non-plain marks every index position —
                        // `index_store_form`'s `Either` is the safe
                        // superset either way.
                        if method == "[]=" && !plain && i + 1 < args.len() - offset {
                            None
                        } else {
                            Some(self.type_of(ast, a, env, interner))
                        }
                    })
                    .collect()
            }
            Node::IndexWrite {
                receiver: Some(r),
                indices,
                value,
                compound,
                ..
            } => {
                let (r, indices, value, compound) =
                    (*r, indices.clone(), *value, compound.clone());
                let mut out: Vec<Option<TypeId>> = indices
                    .iter()
                    .map(|&i| Some(self.type_of(ast, i, env, interner)))
                    .collect();
                // `[index_type..., stored_value_type]` — the stored type
                // is `index_write_stored_type`'s compound result
                // (`index_write_arg_types`, statement_evaluator.rb:1952).
                out.push(Some(self.index_write_value_type(
                    ast, r, &indices, value, &compound, env, interner,
                )));
                out
            }
            _ => Vec::new(),
        }
    }

    /// `UnknownStoreWidening.unknown_store` — the arg_types one unknown
    /// store contributes through the alias floor: the site's own ARITY,
    /// every argument `Dynamic[top]` (with the `[]=` splat nil-mark for
    /// a non-plain call), since nothing at the call says what was stored.
    pub(crate) fn unknown_store_arg_types(
        &self,
        ast: &LoweredAst,
        indexed: &IndexedFlow,
        wspan: rigor_parse::Span,
        method: &str,
        interner: &mut Interner,
    ) -> Vec<Option<TypeId>> {
        let u = interner.untyped();
        let Some(&site) = indexed.arg_sites.get(&wspan) else {
            return vec![Some(u), Some(u)];
        };
        match ast.get(site) {
            Node::Call {
                args,
                args_plain_positional,
                ..
            } => {
                let offset = usize::from(literal_send_target(ast, ast.get(site)).is_some());
                let plain = *args_plain_positional;
                let n = args.len().saturating_sub(offset);
                (0..n)
                    .map(|i| {
                        if method == "[]=" && !plain && i + 1 < n {
                            None
                        } else {
                            Some(u)
                        }
                    })
                    .collect()
            }
            _ => vec![Some(u), Some(u)],
        }
    }

    /// `IndexedNarrowing.invalidate_after_call` for ONE mutation entry —
    /// the record-drop half `apply_mutation_effects` also runs.
    pub(crate) fn drop_indexed_mutation(
        &self,
        name: &str,
        method: &str,
        drop_key: Option<&ShapeKey>,
        env: &mut TypeEnv,
    ) {
        match drop_key {
            Some(key) => {
                env.remove(indexed_narrowing_key(name, key).as_str());
            }
            None if method != "[]=" => drop_indexed_narrowings(env, name),
            _ => {}
        }
    }

    /// The binding a `local.<mutator>(…)` call leaves behind — the flat-env
    /// port of the reference's `MutationWidening.widen_for_mutator`: a
    /// literal-shape carrier loses its shape but keeps its class (`Tuple` →
    /// `Nominal[Array]`, `HashShape` → `Nominal[Hash]`), a union widens
    /// memberwise (`widen_union`), an already-widened nominal re-joins
    /// (`MutationRejoin.widen_nominal` — rigor-rs#771), and every other
    /// binding is untouched (`None` — a precise `Nominal` has no shape to
    /// lose and a `Dynamic` gains nothing).
    ///
    /// The widened nominal carries the seed's CONTENT args exactly as
    /// `widen_tuple` / `widen_hash_shape` mint them — `Array[1]`,
    /// `Hash[Symbol, 1]` — grown by the content-adder joins
    /// (`join_added_elements` / `join_added_pairs`, in
    /// `mutation_content.rs`) with the call's typed `arg_types` and the
    /// `gradual_floor` `Dynamic[top]` arm. `arg_types` mirrors the
    /// reference's keyword of the same name: `Option` members carry
    /// `index_store_form`'s splat `nil` mark and an EMPTY slice is
    /// `NO_ARG_TYPES` — the joins then reproduce the pre-join widening,
    /// which is what paths that cannot type the call's arguments
    /// (`widen_mutated_slot`, the nilable replay) pass.
    ///
    /// The union arm's per-member mint is load-bearing for silence, not
    /// just spelling: `widen_union` grows each arm memberwise and
    /// `Combinator.union` dedups on STRUCTURAL equality, so two DISTINCT
    /// literal arms (`c ? [1] : [2]` then `a.push(3)`) must mint two
    /// distinct carriers — `Array[1 | Dynamic[top] | Integer]` vs
    /// `Array[2 | …]` — or the union collapses to one nominal and
    /// `a.frobnicate` fires where the oracle stays silent (adversarial
    /// review of rigor-rs#309).
    pub(crate) fn widen_mutated_binding(
        &self,
        ty: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
        interner: &mut Interner,
    ) -> Option<TypeId> {
        self.widen_mutated_carrier(ty, method, arg_types, interner, false)
    }

    /// `widen_mutated_binding` with the `:synthesised` construction fact
    /// (`MutationRejoin.widen_nominal`, mutation_rejoin.rb:34).
    pub(crate) fn widen_mutated_carrier(
        &self,
        ty: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
        interner: &mut Interner,
        synthesised: bool,
    ) -> Option<TypeId> {
        let mint = |name: &str, interner: &mut Interner| {
            self.index
                .class_id(name)
                .map(|class| interner.intern(Type::Nominal { class, args: vec![] }))
        };
        match interner.get(ty) {
            // `widen_tuple` / `widen_hash_shape` plus the content-adder
            // joins (`mutation_content.rs`): the seed's own evidence
            // (`Array[1]`, `Hash[Symbol, 1]`, floored open once a store
            // lands) instead of the bare `Nominal` this arm used to mint —
            // the rigor-rs#771 message drift.
            Type::HashShape(_, _) if HASH_LOOKUP_MUTATORS.contains(&method) => {
                self.widen_hash_lookup_shape(interner, ty, method)
            }
            Type::Tuple(_) | Type::HashShape(_, _) => {
                let widened = self.widened_shape_nominal(interner, ty, method)?;
                Some(self.join_mutation_content(interner, ty, widened, method, arg_types))
            }
            // `MutationRejoin.widen_nominal` — a carrier this seam already
            // widened once re-opens for the SECOND and later stores.
            Type::Nominal { .. } => {
                self.rejoin_nominal(interner, ty, method, arg_types, synthesised)
            }
            // `StringMutation.widen_constant` (string_mutation.rb): a
            // String-valued `Constant` under a String mutator loses its value
            // pin to the bare `String` nominal — `s = "abc"; s[0] = 5` makes
            // `s` a `String` whose `s[k]` reads answer `String | nil` (the
            // RBS `String?`), so a chained `s[0].frobnicate` declines instead
            // of witnessing on the erased bare `String` (rigor-rs#352). Only
            // the String table applies: the pinned value is what the mutation
            // falsifies, and no other Constant carrier has a value an
            // in-place call can change.
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_))
                if STRING_MUTATORS.contains(&method) =>
            {
                mint("String", interner)
            }
            // `StringMutation.widen_refined` (string_mutation.rb): a
            // predicate refinement over String (`decimal-int-string`,
            // `lowercase-string`) under a String mutator → its `String`
            // base. ANY in-place mutation can falsify the predicate
            // (`s.clear` leaves a `decimal-int-string` empty, `s << "A"` a
            // `lowercase-string` mixed-case), so none keeps it — the base
            // nominal answers directly.
            Type::Refined { base, .. } if STRING_MUTATORS.contains(&method) => {
                match interner.get(*base) {
                    Type::Nominal { class, .. }
                        if self.index.class_name_for_id(*class) == Some("String") =>
                    {
                        Some(*base)
                    }
                    _ => None,
                }
            }
            // `RefinementMutation.widen` → `string_base`
            // (refinement_mutation.rb / string_mutation.rb): a
            // `non-empty-string` keeps its witness under the
            // EMPTY_PRESERVING mutators (returns `None` — the binding
            // stands); every other String mutator can leave the buffer
            // empty, so it widens to the `String` base.
            Type::Difference { base, removed } if STRING_MUTATORS.contains(&method) => {
                let non_empty_string = matches!(interner.get(*base),
                    Type::Nominal { class, .. }
                        if self.index.class_name_for_id(*class) == Some("String"))
                    && matches!(interner.get(*removed),
                        Type::Constant(Scalar::Str(s)) if s.is_empty());
                if non_empty_string
                    && !crate::flow_writes::STRING_MUTATOR_EMPTY_PRESERVING.contains(&method)
                {
                    Some(*base)
                } else {
                    None
                }
            }
            Type::Union(members) => {
                let members = members.clone();
                let mut out = Vec::with_capacity(members.len());
                let mut changed = false;
                for m in members {
                    let widened =
                        self.widen_mutated_carrier(m, method, arg_types, interner, synthesised);
                    match widened {
                        Some(w) => {
                            changed = true;
                            out.push(w);
                        }
                        None => out.push(m),
                    }
                }
                if !changed {
                    return None;
                }
                // A widened member can itself be a `Union` (the recursive
                // `widen_mutated_binding` on a union member hits this same
                // arm): mint the canonical flattened set (rigor-rs#685).
                Some(rigor_types::Algebra::union(interner, &out))
            }
            _ => None,
        }
    }

    /// Flow-sensitive local CONSTANT propagation (ADR-0022 first substrate
    /// slice). For every `if`/`unless`/ternary predicate NOT lexically inside a
    /// loop / block, record the [`TypeId`] the predicate folds to under the
    /// branch-joined flow environment that dominates it. The companion rule
    /// `flow.always-truthy-condition` fires only when that recorded type is a
    /// `Type::Constant`, so this query is the zero-FP keystone: it must be a
    /// strict UNDER-approximation of the reference's flow folder (witness set ⊆
    /// reference), achieved by **widening on any doubt**.
    ///
    /// Soundness model (why a constant here can never be a false positive):
    /// - **Straight-line writes** bind the local to the RHS type, exactly as the
    ///   flat env does.
    /// - **`if`/`unless` branches** are evaluated independently and JOINED: a
    ///   local keeps a binding only when both branches agree on the IDENTICAL
    ///   `TypeId`; any disagreement (or a local written in only one branch)
    ///   widens it to `Dynamic`. This is what stops `x = 5; if c; x = f; end;
    ///   if x` from folding `x` to `5` — the flat env's central unsoundness.
    /// - **Loops / blocks / `case` / `begin`-`rescue` / `&&`-`||` / any other
    ///   node** widen EVERY local written anywhere in their span (a loop iterates
    ///   0..n times; a closure may write a captured local; a `case`/`begin` arm
    ///   is conditional) and are NOT descended for predicate snapshots. Skipping
    ///   loop/block predicates matches the reference's own envelope; declining
    ///   the others is an extra conservative miss (never an FP).
    /// - **`def` / `class` / `module` bodies** are independent scopes: they are
    ///   descended with a FRESH local env (Ruby method/class bodies do not see
    ///   the enclosing locals) but INHERIT the loop/block suppression flag, so a
    ///   `def` nested in a block keeps its predicates suppressed (reference parity)
    ///   while a top-level `def`'s predicates are recorded. A nested scope never
    ///   perturbs the enclosing env.
    ///
    /// Writes are collected once (span-keyed) and widening filters that list by
    /// span-containment — orphan-proof, the same discipline as
    /// the dead-assignment collector.
    pub fn always_truthy_snapshots(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
    ) -> HashMap<NodeId, TypeId> {
        let mut out = HashMap::new();
        let mut writes = collect_flow_writes(ast);
        writes.extend(indexed_flow_writes(ast, self.source));
        // The indexed-narrowing side table (rigor-rs#325): `rebinds` drops a
        // rebinding name's records, `mutations` carries the `[]=` / mutator
        // drops, `indexed` the `h[k] ||= v` records themselves.
        let mut rebinds = collect_flow_writes(ast);
        rebinds.extend(indexed_flow_writes(ast, self.source));
        let mut mutations = toplevel_mutations(ast);
        let mut indexed = collect_indexed_flow(ast);
        // rigor-rs#368 — a write/mutation inside a folded-dead arm never
        // lands; it must not widen this env either. Same iterated-body
        // writeback exception as the `check_flow` retain above
        // (rigor-rs#363 review).
        let dead = self.dead_positions(ast, &mut Vec::new());
        writes.retain(|(s, _)| !dead.covers(*s));
        // Start-sorted so each widening slices it to `writes_within` instead
        // of scanning the file's writes once per statement (rigor-rs#1103,
        // the #424 discipline; every consumer keeps its own span filter).
        writes.sort_by_key(|(w, _)| w.0);
        rebinds.retain(|(s, _)| !dead.covers(*s));
        mutations.retain(|(s, _, m, _)| {
            !dead.covers(*s) || (is_content_mutator(m) && dead.inside_iterated(ast, *s))
        });
        indexed.alias_mutations.retain(|am| {
            !dead.covers(am.span)
                || (is_content_mutator(&am.method) && dead.inside_iterated(ast, am.span))
        });
        // The copy links keep their dead-arm rows — upstream's
        // `SiteCollector` walks the whole program.
        let body = match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => return out,
        };
        let mut env = TypeEnv::new();
        self.flow_eval_scope(ast, &body, &mut env, false, None, DefKind::Instance, &writes, &rebinds, &mutations, &indexed, interner, &mut out);
        out
    }

    /// Thread `env` through a scope's statements in source order. `self_qual` /
    /// `self_kind` carry the enclosing class/module QUALIFIED name + method kind
    /// so an implicit-self predicate call can be resolved for the interprocedural
    /// literal-tail fold (ADR-0038); `None` at the top level (a receiverless call
    /// there has no project self to resolve against).
    #[allow(clippy::too_many_arguments)]
    fn flow_eval_scope(
        &self,
        ast: &LoweredAst,
        stmts: &[NodeId],
        env: &mut TypeEnv,
        in_loop_or_block: bool,
        self_qual: Option<&str>,
        self_kind: DefKind,
        writes: &[(rigor_parse::Span, String)],
        rebinds: &[(rigor_parse::Span, String)],
        mutations: &[(rigor_parse::Span, String, String, Option<ShapeKey>)],
        indexed: &IndexedFlow,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, TypeId>,
    ) {
        for &s in stmts {
            let last_line_sequenced = Self::last_line_sequenced(ast.get(s));
            if !last_line_sequenced {
                self.forget_last_line_reader(ast, s, env, interner);
            }
            self.flow_eval_stmt(ast, s, env, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out);
            if last_line_sequenced {
                self.forget_last_line_reader(ast, s, env, interner);
            }
        }
    }

    /// Evaluate one statement's effect on `env`, recording predicate snapshots.
    #[allow(clippy::too_many_arguments)]
    fn flow_eval_stmt(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &mut TypeEnv,
        in_loop_or_block: bool,
        self_qual: Option<&str>,
        self_kind: DefKind,
        writes: &[(rigor_parse::Span, String)],
        rebinds: &[(rigor_parse::Span, String)],
        mutations: &[(rigor_parse::Span, String, String, Option<ShapeKey>)],
        indexed: &IndexedFlow,
        interner: &mut Interner,
        out: &mut HashMap<NodeId, TypeId>,
    ) {
        match ast.get(id) {
            // A recovery / inert carrier is not straight-line code: it goes to
            // the widening arm below (rigor-rs#153). An inert carrier's writes
            // are not in `writes`, so it leaves `env` as the reference does.
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                let body = body.clone();
                self.flow_eval_scope(ast, &body, env, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out);
            }
            Node::LocalVariableWrite { name, value, .. } => {
                let (name, value) = (name.clone(), *value);
                // A value expression may itself write OTHER locals (`x = (y = 5)`)
                // or capture-write via a block — widen those first, then bind.
                let vspan = ast.get(value).span();
                // The `h[k] ||= v` records compute on the env the write is
                // ENTERED with, before the widenings land
                // (`index_write_stored_type` runs on the entry scope).
                let stored =
                    self.stored_slot_writes(ast, indexed, id, vspan, env, interner);
                widen_flow_writes(writes_within(writes, vspan).iter(), vspan, env, interner);
                self.land_indexed_stored(
                    ast, indexed, id, vspan, rebinds, mutations, stored, env, interner,
                );
                // An if-EXPRESSION assigned to a local (`strategies = if
                // Gitlab::Database.read_write?; …`) still carries a predicate the
                // always-truthy rule visits — record its snapshot here (the
                // statement walk only reaches an `if` that is a bare statement).
                // The branch writes are already conservatively widened above, so
                // this only ADDS the predicate snapshot (no env perturbation).
                if !in_loop_or_block {
                    if let Node::If { predicate, .. } = ast.get(value) {
                        let predicate = *predicate;
                        let pty = self
                            .flow_predicate_type(ast, predicate, env, self_qual, self_kind, interner);
                        out.insert(value, pty);
                    }
                }
                let ty = self.type_of(ast, value, env, interner);
                drop_indexed_narrowings(env, &name);
                env.insert(Rc::from(name.as_str()), ty);
            }
            // `a, b = rhs` — destructure the RHS and rebind every target. This
            // is the arm that closes the multi-write flow-write FP: without it
            // an earlier `x = 5` survived the rebind and `if x` folded to a
            // constant.
            Node::MultiWrite { targets, value, .. } => {
                let (targets, value) = (targets.clone(), *value);
                // Same discipline as the single-target arm: the RHS may itself
                // write other locals — widen those first, then bind.
                let vspan = ast.get(value).span();
                let stored =
                    self.stored_slot_writes(ast, indexed, id, vspan, env, interner);
                widen_flow_writes(writes_within(writes, vspan).iter(), vspan, env, interner);
                self.land_indexed_stored(
                    ast, indexed, id, vspan, rebinds, mutations, stored, env, interner,
                );
                let rhs = self.type_of(ast, value, env, interner);
                for (name, ty) in self.bind_multi_targets(&targets, rhs, interner) {
                    drop_indexed_narrowings(env, &name);
                    env.insert(Rc::from(name.as_str()), ty);
                }
                // An `h[k]` index target stores through `[]=` on the
                // POST-binding scope (`h, h[:a] = h, 1` stores into the rebound
                // `h`), so each receiver's locals widen after the bindings —
                // exactly as `h[k] = v` widens them (`eval_multi_write` →
                // `IndexWriteWidening.widen`, rigor-rs#134).
                for (_, tspan, _) in targets.index_writes() {
                    widen_flow_writes(writes_within(writes, tspan).iter(), tspan, env, interner);
                }
            }
            Node::LocalVariableOpWrite { name, value, op, .. } => {
                // `x += 1` / `x ||= 5` reads-then-writes: bind the fold of
                // the entry and `v` (`x += 3` on `x = 1` ⇒ `4`, the oracle's
                // own answer — rigor-rs#694), declining to `untyped` where
                // the fold cannot decide — the widen this arm used to give
                // every op-write.
                let (name, value, op) = (name.clone(), *value, op.clone());
                let v_ty = self.type_of(ast, value, env, interner);
                let new_ty = match env.get(name.as_str()).copied() {
                    Some(entry) => self.op_write_result(ast, id, entry, &op, value, v_ty, env, interner),
                    None => interner.untyped(),
                };
                drop_indexed_narrowings(env, &name);
                env.insert(Rc::from(name.as_str()), new_ty);
            }
            Node::If { predicate, then_body, else_body, is_unless, .. } => {
                let (predicate, then_body, else_body, is_unless) =
                    (*predicate, then_body.clone(), else_body.clone(), *is_unless);
                let pty = self.flow_predicate_type(
                    ast, predicate, env, self_qual, self_kind, interner,
                );
                if !in_loop_or_block {
                    out.insert(id, pty);
                }
                // A predicate `h[k] ||= v` records its slot on the env the
                // predicate is ENTERED with; the record lands in BOTH branch
                // scopes, so it survives the join the same way the
                // reference's `with_indexed_narrowing` does.
                let if_span = ast.get(id).span();
                let stored =
                    self.stored_slot_writes(ast, indexed, id, if_span, env, interner);
                // rigor-rs#368 — `live_branch_for_if`: a certainty-folded
                // predicate keeps ONE arm — the dead arm's writes never join
                // the continuation. It is still walked into a DISCARDED env
                // so the always-truthy snapshots inside it record the
                // scope-fill the reference's `propagate` produces.
                // rigor-rs#909 — `branch_certainty` answers the version guard
                // FIRST (`statement_evaluator.rb:2408`): a decidable guard
                // runs ONE arm, so the dead arm's writes/value never join.
                // `Unreadable` declines here (both arms live — the port
                // cannot tell which arm the reference's own runtime killed,
                // and the wider join is coverage loss, never a false elide).
                match crate::version_guard::guard_truthiness(ast, predicate)
                    .or_else(|| {
                        if self.optimistic_call_cause(ast, predicate).is_some() {
                            None
                        } else {
                            self.predicate_certainty(pty, interner)
                        }
                    })
                {
                    Some(truthy) => {
                        let (live, dead_arm) = if truthy != is_unless {
                            (&then_body, &else_body)
                        } else {
                            (&else_body, &then_body)
                        };
                        // The reference fills the dead arm's scope from the
                        // dead EDGE — the arm would have run on the opposite
                        // of the folded truthiness, and each predicate-
                        // subject local narrows to the members consistent
                        // with that edge (`q = nil; if q; if q; end` warns
                        // on neither on the oracle — the inner `q` is `Bot`;
                        // `a = "x"; b = nil; if a && b; a.w` fires `w` for
                        // `"x"`, `&&`'s truthy edge keeping `a`).
                        let mut dead_env = env.clone();
                        let mut subjects = Vec::new();
                        Self::predicate_edge_locals(ast, predicate, !truthy, &mut subjects);
                        for (name, op) in subjects {
                            let cur = dead_env
                                .get(name.as_str())
                                .copied()
                                .unwrap_or_else(|| interner.untyped());
                            let narrowed = self.dead_subject_type(ast, cur, &op, interner);
                            dead_env.insert(Rc::from(name.as_str()), narrowed);
                        }
                        self.flow_eval_scope(
                            ast, dead_arm, &mut dead_env, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                        );
                        let mut live_env = env.clone();
                        self.flow_eval_scope(
                            ast, live, &mut live_env, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                        );
                        *env = live_env;
                    }
                    None => {
                        // Independently evaluate each branch from the dominating env, then
                        // join: a binding survives only if both branches agree exactly.
                        let mut then_env = env.clone();
                        self.flow_eval_scope(
                            ast, &then_body, &mut then_env, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                        );
                        let mut else_env = env.clone();
                        self.flow_eval_scope(
                            ast, &else_body, &mut else_env, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                        );
                        *env = join_flow_envs(&then_env, &else_env, interner);
                    }
                }
                // A predicate may contain a write (`if (x = f)`); widen post-join.
                let pspan = ast.get(predicate).span();
                widen_flow_writes(writes_within(writes, pspan).iter(), pspan, env, interner);
                self.land_indexed_stored(
                    ast, indexed, id, if_span, rebinds, mutations, stored, env, interner,
                );
            }
            Node::Definition { span, body, .. } => {
                // Independent scope: fresh local env, inherited suppression
                // flag. The self KIND + owner mirror
                // `self_type_for_method_body` / `self_type_for_class_body`:
                // `def self.x`, defs under a `class <<` frame, and
                // `class <<` / class / module body statements are
                // singleton-side; a receiver-bearing `def` or an
                // unnameable context keeps no modelled self (rigor-rs#368).
                let (qual, kind) = match self.call_self(ast, *span) {
                    crate::dead::CallSelf::Singleton(q) => (q, DefKind::Singleton),
                    crate::dead::CallSelf::Instance(q) => (q, DefKind::Instance),
                    crate::dead::CallSelf::Unmodelled => (String::new(), DefKind::Instance),
                };
                let body = body.clone();
                let mut fresh = TypeEnv::new();
                self.flow_eval_scope(
                    ast, &body, &mut fresh, in_loop_or_block,
                    if qual.is_empty() { None } else { Some(qual.as_str()) },
                    kind, writes, rebinds, mutations, indexed, interner, out,
                );
            }
            Node::ClassDef { body, name, .. } | Node::ModuleDef { body, name, .. } => {
                // Independent scope: fresh local env, inherited suppression flag.
                // Extend the lexical self-qualified name so a nested class/module's
                // implicit-self calls resolve against the right owner. A
                // class/module body statement's `self` IS the class object —
                // `self_type_for_class_body` → `Singleton[path]` — so the
                // body-level kind is `Singleton` (a `def` re-derives its own
                // kind from its lexical position via `call_self`).
                let (body, child_qual) = (body.clone(), qualify_self(self_qual, name));
                let mut fresh = TypeEnv::new();
                self.flow_eval_scope(
                    ast, &body, &mut fresh, in_loop_or_block, Some(&child_qual), DefKind::Singleton, writes, rebinds, mutations, indexed, interner, out,
                );
            }
            // A `begin`/`rescue` DOES get its bodies evaluated on the
            // reference — `collect_rescue_chain_results` sub-evals each
            // clause — so their predicate snapshots record (that is what
            // makes `raise if helper` warn inside an arm). The continuation
            // join is still the flat decline: every write in the span widens
            // (rigor-rs#368 only repositions which writes REACH a use —
            // `local_reach`'s `dead_positions` — not this widening).
            Node::BeginRescue {
                main_body,
                clauses,
                ensure_body,
                span: begin_span,
                ..
            } => {
                let (main_body, clauses, ensure_body, begin_span) =
                    (main_body.clone(), clauses.clone(), ensure_body.clone(), *begin_span);
                let error_info = (!clauses.is_empty()).then(|| Self::error_info(env));
                if !in_loop_or_block {
                    let mut scratch = env.clone();
                    self.flow_eval_scope(
                        ast, &main_body, &mut scratch, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                    );
                    // Upstream #1837 (rigor #1231): with no `retry` aimed at
                    // this `begin`, each arm reads a local the protected body
                    // writes as `Dynamic[top]` (`widen_clause_entry`;
                    // `rescue_writes` is nil under a retry edge, for EVERY arm).
                    let body_region = match (main_body.first(), main_body.last()) {
                        (Some(&f), Some(&l)) => Some((ast.get(f).span().0, ast.get(l).span().1)),
                        _ => None,
                    };
                    // Spans of the retrying clauses — see the sibling
                    // widening below (`absorb_retry_rebinds`).
                    let has_retry = self
                        .def_local_marks(ast)
                        .has_exit_within(begin_span, &[crate::def_local_marks::ExitKind::Retry]);
                    let retry_spans: Vec<(usize, usize)> = if has_retry {
                        clauses
                            .iter()
                            .filter(|c| self.clause_retries(ast, c.span))
                            .map(|c| c.span)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let forgotten = if clauses.is_empty() {
                        Vec::new()
                    } else {
                        self.rescue_entry_forgets(ast, id, env, interner)
                    };
                    let mut arm_envs = Vec::with_capacity(clauses.len());
                    for c in &clauses {
                        // The arm's entry scope is the `begin`'s ENTRY scope —
                        // the exception may fire before ANY try statement runs,
                        // so try-body writes never flow in — and since v0.4.3
                        // (#1837) each name the body writes reads untyped there
                        // (`timed = nil; begin; timed = true; rescue; if timed`
                        // warned FALSEY up to v0.4.2, silent since). A `retry` inside
                        // the arm re-runs the `begin`, carrying the arm's own
                        // writes back round — widened, since the re-entry order
                        // is not the straight line (`retried = false; begin;
                        // rescue; return if retried; retried = true; retry` is
                        // silent on the oracle). The carrier spans the WHOLE
                        // `begin`, not just the arm: `retry` re-runs the try
                        // body before the clause executes again, so try-body
                        // writes carry round too (`attempts += 1` under
                        // `begin` then `retry if attempts < MAX` —
                        // gitlab-foss `migrator.rb#with_retry`,
                        // `source_internal_user_finder.rb#fetch_ghost_user`).
                        let mut cenv = env.clone();
                        Self::widen_names(&mut cenv, &forgotten, interner);
                        Self::decline_rescue_last_line(c, &mut cenv, interner);
                        for (name, ty) in self.error_info_entry_binds(ast, c, interner) {
                            cenv.insert(Rc::from(name.as_str()), ty);
                        }
                        if self.clause_retries(ast, c.span) {
                            widen_flow_writes(rebinds.iter(), begin_span, &mut cenv, interner);
                        }
                        // Under a retry edge the clause-entry widening
                        // (`rescue_writes`) holds for EVERY arm, not just
                        // the retrying one — a sibling can re-enter the
                        // `begin` through the retry too, so `ok = false;
                        // begin; ok = true; rescue A; retry; rescue B; if ok`
                        // stays silent on the oracle (rigor-rs#468).
                        if let Some(region) = body_region {
                            widen_clause_entry(rebinds, region, &indexed.scope_spans, &mut cenv, interner);
                        }
                        if !has_retry {
                            pin_floor_clause_env(ast, &main_body, &c.body, &mut cenv, interner);
                        }
                        // …and a NON-retry sibling additionally reads the
                        // retrying arm's own writes as `Dynamic` — the
                        // reference's `absorb_retry_rebinds` feeds each
                        // `edge.retry_scopes` back into the shared `begin`
                        // env (`ok = false; begin; rescue A; ok = true;
                        // retry; rescue B; if ok` is silent on the oracle).
                        if !self.clause_retries(ast, c.span) {
                            for rs in &retry_spans {
                                widen_flow_writes(rebinds.iter(), *rs, &mut cenv, interner);
                            }
                        }
                        self.flow_eval_scope(
                            ast, &c.body, &mut cenv, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                        );
                        arm_envs.push(cenv);
                    }
                    // `ensure` runs on EVERY exit path — its entry env is
                    // the oracle's `exit_scope`:
                    // `reduce_scopes_with_nil_injection([primary_scope,
                    // *live_rescues])` (`statement_evaluator.rb:1331`) — the
                    // post-try env joined with every LIVE arm's exit env, so
                    // a write from any one path widens rather than folds
                    // (probed: `r = nil; begin; r = true; rescue; ensure;
                    // if r` is SILENT on the oracle; so are the
                    // rescue-arm-only and unbound variants). A terminating
                    // arm drops from `live_rescues` — its writes never reach
                    // `ensure` (`rescue; q = 1; raise; ensure; Float(q).w` is
                    // silent on the oracle; `q = 1; … rescue; q = 2; raise;
                    // ensure; if q` warns TRUTHY — the post-try `q` survives
                    // alone). With NO live arm (and with no clause at all)
                    // `exit_scope` IS the post-try env — `begin; r = true;
                    // ensure; if r` warns TRUTHY.
                    let mut eenv = {
                        let mut live = clauses
                            .iter()
                            .zip(arm_envs.iter())
                            .filter(|(c, _)| {
                                !self.arm_exits(ast, &c.body, &mut Vec::new())
                            })
                            .map(|(_, e)| e);
                        match live.next() {
                            None => scratch,
                            Some(first) => {
                                let mut j = join_flow_envs(&scratch, first, interner);
                                for cenv in live {
                                    j = join_flow_envs(&j, cenv, interner);
                                }
                                j
                            }
                        }
                    };
                    // Upstream #1837 (rigor #1231 / #1457): the `ensure`
                    // clause reads each local the body, its `else` or a rescue
                    // arm writes as `Dynamic[top]` — the region is everything
                    // ahead of the `ensure` statements (a method-level
                    // `ensure` included: its `begin` is the `def` body). The
                    // env past the `begin` is not this one, so the widening
                    // stays inside the clause.
                    if let Some(&first) = ensure_body.first() {
                        let region = (begin_span.0, ast.get(first).span().0);
                        widen_clause_entry(rebinds, region, &indexed.scope_spans, &mut eenv, interner);
                    }
                    self.flow_eval_scope(
                        ast, &ensure_body, &mut eenv, in_loop_or_block, self_qual, self_kind, writes, rebinds, mutations, indexed, interner, out,
                    );
                }
                let span = ast.get(id).span();
                let stored =
                    self.stored_slot_writes(ast, indexed, id, span, env, interner);
                widen_flow_writes(writes_within(writes, span).iter(), span, env, interner);
                self.land_indexed_stored(
                    ast, indexed, id, span, rebinds, mutations, stored, env, interner,
                );
                if let Some(saved) = error_info {
                    Self::restore_error_info(env, saved);
                }
            }
            // A `while`/`until`/`for` loop: the same flat widen as `other`,
            // then the ADR-56 slice-B rebind fixpoint — see
            // [`Self::loop_rebind_fixpoint`]. A `begin … end while`, a `for`,
            // or a body holding `break`/`next`/`redo`/`retry` keeps the plain
            // widen (the replay arm declines the same shapes).
            Node::Loop { predicate, body, kind, .. } => {
                use crate::def_local_marks::ExitKind as K;
                let (predicate, body, kind) = (*predicate, body.clone(), *kind);
                let span = ast.get(id).span();
                let marks = self.def_local_marks(ast);
                let jumps =
                    marks.has_exit_within(span, &[K::Break, K::Next, K::Redo, K::Retry]);
                let once = matches!(
                    kind,
                    rigor_parse::LoopKind::While { begin_modifier: true }
                        | rigor_parse::LoopKind::Until { begin_modifier: true }
                );
                // The continuation reads the entry env — running it after
                // `widen_flow_writes` would overlay already-declined names
                // and always answer "converged". Overlay the continuation
                // AFTER the flat widen so a body write to a non-suspect name
                // survives, and a stabilizing self-op does not shed a
                // sibling pin (rigor-rs#638).
                let cont = if !(jumps || once || matches!(kind, rigor_parse::LoopKind::For)) {
                    self.loop_continuation(ast, env, predicate, kind, &body, interner)
                } else if !matches!(kind, rigor_parse::LoopKind::For) {
                    // rigor-rs#639 — the join stays declined for a
                    // jump/`begin…end while` body, but the structural cap
                    // check still runs (a static scan needs no replay).
                    self.loop_cap_widening(ast, env, &body, interner)
                        .map(|(tracked, suspect)| LoopContinuation::Structural(tracked, suspect))
                } else {
                    None
                };
                let stored =
                    self.stored_slot_writes(ast, indexed, id, span, env, interner);
                widen_flow_writes(writes_within(writes, span).iter(), span, env, interner);
                self.land_indexed_stored(
                    ast, indexed, id, span, rebinds, mutations, stored, env, interner,
                );
                match cont {
                    Some(LoopContinuation::Fixpoint(bindings)) => {
                        for (n, ty) in bindings {
                            env.insert(Rc::from(n.as_str()), ty);
                        }
                    }
                    Some(LoopContinuation::Structural(tracked, suspect)) => {
                        self.apply_loop_cap_widen(env, &tracked, &suspect, interner);
                    }
                    None => {}
                }
                self.widen_loop_exits_within(ast, span, env, interner);
            }
            // Loop / case / logical / call(+block) / any other node:
            // widen every local written in the span, do not descend for snapshots.
            // A `while`/`until` also widens the predicate locals its exit
            // edge changes (upstream #1359 — `while q; end; if q` is not
            // always-truthy on the reference).
            other => {
                let span = other.span();
                let stored =
                    self.stored_slot_writes(ast, indexed, id, span, env, interner);
                widen_flow_writes(writes_within(writes, span).iter(), span, env, interner);
                self.land_indexed_stored(
                    ast, indexed, id, span, rebinds, mutations, stored, env, interner,
                );
                self.widen_loop_exits_within(ast, span, env, interner);
            }
        }
    }

    /// The recorded flow type for an `if`/`unless`/ternary predicate. Tries the
    /// ADR-0038 interprocedural literal-tail fold on an IMPLICIT-SELF predicate
    /// call first (resolved against the enclosing class `self_qual`/`self_kind`) —
    /// this is the one fold that needs the self context `type_of` lacks — then
    /// falls back to the ordinary `type_of` (which itself folds a `Const.method`
    /// predicate via `type_call`'s tier 4c). Producing a `Type::Constant` here is
    /// what makes `flow.always-truthy-condition` fire.
    fn flow_predicate_type(
        &self,
        ast: &LoweredAst,
        predicate: NodeId,
        env: &TypeEnv,
        self_qual: Option<&str>,
        self_kind: DefKind,
        interner: &mut Interner,
    ) -> TypeId {
        // `l && r` / `l || r`: `type_of`'s own `Logical` arm (rigor-rs#864)
        // gives the RESULT type, but it types each operand flat — the
        // oracle's `scope.evaluate` (`expression_typer.rb:
        // type_of_and_or`) narrows the RIGHT operand by the left's edge,
        // which can settle the answer a flat union cannot: an elided
        // edge contributes its operand (`a = "x"; b = nil; if a && b` →
        // `Constant[nil]`: falsey `"x"` is `Bot` so the result is `b`'s),
        // a live left edge unions its surviving fragment with `r`'s type
        // (`u = ENV["K"]; if u && false` → `u | false` — NOT a Constant,
        // so the oracle stays silent there). Computing the union — not a
        // minted `bool` — is what keeps `check_always_truthy` firing
        // exactly on the oracle's rows. `r` is typed against the
        // UN-narrowed env here: the true port of `evaluate` would narrow
        // it by the left edge, a precision this slice leaves to
        // `type_of`'s own `Logical` coverage.
        if let Node::Logical { left, right, is_and, .. } = ast.get(predicate) {
            let lt = self.type_of(ast, *left, env, interner);
            let rt = self.type_of(ast, *right, env, interner);
            // The left edge's certainty: env type first, then the reach-fold
            // (`q = "x"; q.is_a?(Integer) || r` — `type_of` leaves the guard
            // call untyped but `expr_scalar` pins it `false`, so the result
            // IS `r`'s, exactly as the oracle's `eval_with_edges` reads the
            // pinned scope).
            let lc = (if self.optimistic_call_cause(ast, *left).is_some() {
                None
            } else {
                self.predicate_certainty(lt, interner)
            })
            .or_else(|| {
                self.expr_scalar(ast, *left, &mut Vec::new())
                    .map(|s| !matches!(s, Scalar::Nil | Scalar::Bool(false)))
            });
            let res = match (lc, *is_and) {
                // Left edge is certain: the result is the decided operand —
                // `&&` on always-falsey keeps `l`, on always-truthy is `r`.
                (Some(false), true) | (Some(true), false) => lt,
                (Some(true), true) | (Some(false), false) => rt,
                // Both edges live: `falsey(l) | r` / `truthy(l) | r`.
                (None, true) => {
                    let fragment = self.narrow_falsey(lt, interner);
                    self.union_members(vec![fragment, rt], interner)
                }
                (None, false) => {
                    let fragment = self.narrow_truthy(lt, interner);
                    self.union_members(vec![fragment, rt], interner)
                }
            };
            return res;
        }
        if let Node::Call {
            receiver,
            method,
            args,
            block_body,
            args_literal_empty_double_splat_tail,
            args_unknown_correspondence,
            ..
        } = ast.get(predicate)
        {
            let implicit_receiver = receiver.is_none();
            let explicit_self_receiver = receiver
                .is_some_and(|r| self.explicit_self_modelled_span(ast, r).is_some());
            if (implicit_receiver || (explicit_self_receiver && self_qual.is_some()))
                && block_body.is_empty()
            {
                let (method, args) = (method.clone(), args.clone());
                let arg_count = crate::source_index::positional_arg_count(
                    *args_literal_empty_double_splat_tail,
                    *args_unknown_correspondence,
                    args.len(),
                );
                if let Some(q) = self_qual {
                    let arg_classes = self.rbs_arg_classes(ast, &args, env, interner);
                    let arg_shapes = self.rbs_arg_shapes(ast, &args, env, interner);
                    let arg_refs: Option<Vec<&str>> =
                        arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
                    let arg_binding_permitted =
                        self.arg_binding_permitted(q, &method, self_kind);
                    if let Some(answer) = self.source.implicit_self_answer_for_call(
                        self.index,
                        q,
                        self_kind,
                        &method,
                        arg_count,
                        false,
                        arg_refs.as_deref(),
                        arg_shapes.as_deref(),
                        arg_binding_permitted,
                    ) {
                        return match answer {
                            crate::source_index::ImplicitSelfAnswer::Literal(scalar) => {
                                interner.intern(Type::Constant(scalar))
                            }
                            crate::source_index::ImplicitSelfAnswer::Rbs(ret) => {
                                self.intern_rbs_concrete_return(ret, interner)
                            }
                        };
                    }
                }
                // rigor-rs#368 — a same-file TOPLEVEL `def helper = true`
                // folds `helper` the same way (the `definer`-keyed table
                // never sees it — `walk_fold_defs` harvests class/module
                // children only). Explicit `self.helper` never binds a
                // top-level `def` (#1403), so only the implicit spelling
                // takes this fold. The overridable degrade is applied inside
                // `file_def_literal`. Only this CALL shape may reach-fold:
                // locals/comparisons take the env answer — a reach-pin past
                // a mutator (`upcased.upcase!`) or a block-carried binding
                // would fold a predicate the oracle does not (fixture 111's
                // `if upcased == "ab"`).
                if implicit_receiver {
                    if let Some(scalar) =
                        self.file_def_literal(ast, &method, ast.get(predicate).span(), &mut Vec::new())
                    {
                        return interner.intern(Type::Constant(scalar));
                    }
                }
            }
        }
        self.type_of(ast, predicate, env, interner)
    }

    /// Bind a single statement into `env` if it is a local or sigilled
    /// write; recurse through a `Statements` wrapper. Other statements have no
    /// binding effect.
    ///
    /// A write recovered under a CROSSED block/lambda binds the closure's own
    /// local, not the enclosing one it shadows — `super { |o| o = 1 }` must not
    /// rebind the outer `o` (rigor-rs#137). [`LoweredAst::closure_bound_names`]
    /// carries exactly that bound set on the recovered child.
    fn bind_statement(&self, ast: &LoweredAst, id: NodeId, env: &mut TypeEnv, interner: &mut Interner) {
        // A write lowered inside a position whose post-scope the reference
        // DISCARDS (`Recovered::blocked` — a `when`/`in` condition under a
        // rescue modifier, a dead arm, a `super`/`yield` operand under a
        // wrapper) binds nothing: `x = (case v when (q = 1; Integer) then
        // 1 end) rescue nil` leaves `q` unbound and preserves an earlier
        // binding (rigor-rs#357 — the recovered sibling of the `Inert`
        // carrier arm below).
        if ast.in_blocked_carrier(ast.get(id).span()) {
            return;
        }
        let last_line_sequenced = Self::last_line_sequenced(ast.get(id));
        if !last_line_sequenced {
            self.forget_last_line_reader(ast, id, env, interner);
        }
        match ast.get(id) {
            // `@x = v` / `@@c = v` / `$g = v`: the reference's scope
            // carries each sigilled kind in its own binding map
            // (`Scope#ivar` / `#cvar` / `#global`,
            // `expression_typer.rb:702-723`), and every sigilled read
            // resolves through the same map — the port's env has always
            // keyed sigilled names, so binding the write here lights the
            // read side up (`def m; @i = 1; @i; end` reads `1`,
            // rigor-rs#548; `@x = 1 || 2; @x.zzz` fires `for 1`,
            // rigor-rs#891). A write at a position its statement does
            // not run unconditionally declines through the callers: the
            // replay's arm joins drop a binding one arm holds
            // (`join_arm_writes_bound`'s sigilled absent rule), and the
            // check binder widens the stale binding
            // (`bind_check_statement_effects`'s sigilled pre-step).
            Node::InstanceVariableWrite { name, value, .. } | Node::VariableWrite { name, value, .. } => {
                let (name, value) = (name.clone(), *value);
                let ty = self.type_of(ast, value, env, interner);
                env.insert(Rc::from(name.as_str()), ty);
            }
            // `@x += v` / `$g ||= v` / `@@c &&= v` — a sigilled op/and/or
            // write the binder cannot fold: whatever earlier binding the
            // name holds is now STALE (the reference folds `1 + 1` to
            // `2`; the port declines), so the name widens rather than
            // leak the pre-write value (rigor-rs#891).
            Node::UnmodeledWrite { ivar_write: Some(w), .. } => {
                let name = w.name.clone();
                env.insert(Rc::from(name.as_str()), interner.untyped());
            }
            Node::LocalVariableWrite { name, value, .. } => {
                if ast.closure_bound_names(id).contains(name) {
                    return;
                }
                let (name, value) = (name.clone(), *value);
                let ty = self.type_of(ast, value, env, interner);
                let match_pattern = if matches!(ast.get(value), Node::Call { .. }) {
                    self.match_call_pattern_node(ast, value, env, interner)
                } else {
                    None
                };
                drop_indexed_narrowings(env, &name);
                crate::match_facts::drop_local(env, &name);
                if let Some((source, extended)) = match_pattern {
                    if let Some(analysis) = crate::regex_groups::analyze(&source, extended) {
                        if analysis.count.is_some() {
                            crate::match_facts::set_facts(
                                env,
                                &name,
                                &analysis,
                                interner.untyped(),
                            );
                        }
                    }
                }
                env.insert(Rc::from(name.as_str()), ty);
            }
            Node::MultiWrite { targets, value, .. } => {
                let (targets, value) = (targets.clone(), *value);
                let bound = ast.closure_bound_names(id);
                let rhs = self.type_of(ast, value, env, interner);
                for (name, ty) in self.bind_multi_targets(&targets, rhs, interner) {
                    if bound.contains(&name) {
                        continue;
                    }
                    drop_indexed_narrowings(env, &name);
                    crate::match_facts::drop_local(env, &name);
                    env.insert(Rc::from(name.as_str()), ty);
                }
            }
            // A write under `defined?` / `END` / `BEGIN` / `super` / `yield`
            // never reaches the scope on the reference (rigor-rs#153), so the
            // flat env does not bind it either (`type-of` on the later read
            // says the earlier type, as the reference does). A recovery
            // carrier is still bound as before: this env has no widening.
            Node::Statements { kind: StatementsKind::Inert, .. } => {}
            Node::Statements { body, .. } => {
                for s in body.clone() {
                    self.bind_statement(ast, s, env, interner);
                }
            }
            // `x <op>= v` — binds the fold of its entry binding and `v`, the
            // same memberwise answer `replay_one`'s arm gives (`x += 3` on
            // `x = 1` is `4`; `x <<= 20000` is the widened `Nominal[Integer]`,
            // rigor-rs#694). Reached from `bind_check_statement`'s live-arm
            // replay — a folded `if true; x += 3; end` writes `4` on the
            // oracle, not the pre-change unconditional widen.
            Node::LocalVariableOpWrite { name, value, op, .. } => {
                if ast.closure_bound_names(id).contains(name) {
                    return;
                }
                let (name, value, op) = (name.clone(), *value, op.clone());
                let v_ty = self.type_of(ast, value, env, interner);
                let new_ty = match env.get(name.as_str()).copied() {
                    Some(entry) => self.op_write_result(ast, id, entry, &op, value, v_ty, env, interner),
                    None => interner.untyped(),
                };
                drop_indexed_narrowings(env, &name);
                crate::match_facts::drop_local(env, &name);
                env.insert(Rc::from(name.as_str()), new_ty);
            }
            // `h[k] op= v` — a compound index write binds no LOCAL name, but a
            // write nested in its operands (`h[:a] ||= (y = 5)`) binds as it
            // did under the old recovered carrier this replaces.
            Node::IndexWrite {
                receiver,
                indices,
                value,
                ..
            } => {
                let children: Vec<NodeId> = receiver
                    .iter()
                    .chain(indices.iter())
                    .chain(std::iter::once(value))
                    .copied()
                    .collect();
                for c in children {
                    self.bind_statement(ast, c, env, interner);
                }
            }
            // `recv.attr op= v` — a compound ATTRIBUTE write binds no local
            // itself; nested writes in its operands (`h.default ||= (x = 1)`)
            // bind as they did under the recovered carrier (rigor-rs#343).
            Node::If { predicate, .. } => {
                // rigor-rs#451 — an `if`/`unless` whose predicate narrows a
                // local joins the arms' edge types on the reference, so the
                // post-`if` name is `Dynamic` unless BOTH edges keep the
                // carrier (`if h.empty?; end; h.frob` is silent there; this
                // binder's plain answer, `Array`, is the FP). A decided
                // predicate is the folded `if` the dead-arm machinery owns
                // — it narrows nothing.
                if self.known_polarity(ast, env, *predicate, interner).is_none() {
                    for (subject, _) in self.subjects_within(ast, *predicate) {
                        let crate::loop_edges::Subject::Local(name) = &subject else {
                            continue;
                        };
                        let ty = env
                            .get(name.as_str())
                            .copied()
                            .unwrap_or_else(|| interner.untyped());
                        if matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                            continue;
                        }
                        let t = self.subject_edge(
                            ast,
                            *predicate,
                            &subject,
                            ty,
                            true,
                            false,
                            interner,
                        );
                        let f = self.subject_edge(
                            ast,
                            *predicate,
                            &subject,
                            ty,
                            false,
                            false,
                            interner,
                        );
                        if t == crate::loop_edges::Edge::Other
                            || f == crate::loop_edges::Edge::Other
                        {
                            let u = interner.untyped();
                            env.insert(Rc::from(name.as_str()), u);
                        }
                    }
                }
            }
            Node::AttrWrite {
                receiver, value, ..
            } => {
                let children: Vec<NodeId> = receiver
                    .iter()
                    .chain(std::iter::once(value))
                    .copied()
                    .collect();
                for c in children {
                    self.bind_statement(ast, c, env, interner);
                }
            }
            _ => {}
        }
        if last_line_sequenced {
            self.forget_last_line_reader(ast, id, env, interner);
        }
    }
}

/// A loop body's live write site, for [`Typer::loop_cap_widening`]. `value`
/// is the RHS node — a `None` site is a write the port cannot read the value
/// of (pattern binds, `for` indices), which can never prove convergence.
struct LoopCapSite {
    target: String,
    span: rigor_parse::Span,
    value: Option<rigor_parse::Span>,
    value_node: Option<NodeId>,
    compound: bool,
    unmodeled: bool,
    /// A `LocalVariableWrite` / `InstanceVariableWrite` — whose compound
    /// verdict `self_compound` re-derives per operand (rigor-rs#683). Op-write
    /// and masgn sites keep the scan's `compound`.
    plain: bool,
    /// A `LocalVariableOpWrite` — `x += v` / `x ||= v` / `x &&= v` — or an
    /// ivar op/and/or write (rigor-rs#639). Its RHS is an IMPLICIT self-read,
    /// so it can never cut a later read off the pass-entry binding.
    op: bool,
}

/// Whether `s` is a top-level body write that always runs — the `dominates`
/// predicate [`Typer::loop_cap_widening`]'s assumption-read and overlay
/// walks share.
fn loop_write_dominates(ast: &LoweredAst, body: &[NodeId], s: &LoopCapSite) -> bool {
    !s.op
        && body.iter().any(|b| {
            let bn = ast.get(*b);
            matches!(
                bn,
                Node::LocalVariableWrite { .. }
                    | Node::InstanceVariableWrite { .. }
                    | Node::MultiWrite { .. }
                    | Node::UnmodeledWrite { .. }
            ) && bn.span() == s.span
        })
}

/// Names written inside a `begin`/`rescue` construct that the live-arm
/// replay cannot bind or manage exactly — the conservative floor
/// [`Typer::bind_live_begin_rescue`] widens in the entry every arm clones
/// (rigor-rs#965 review). A write is MANAGED when it is a direct write
/// statement in one of the replayed sequences (through transparent
/// carriers), a clause's `=> e` reference (bound exactly in the arm), or
/// anywhere inside a statement-level control-flow construct the replay
/// delegates whole (an `if`/`case`/loop/nested `begin` — their own handlers
/// widen and join the writes in their spans). Everything else — a callee
/// argument floor keyed at a whole-call span, a named capture, a write in
/// a `Range` or call operand, a pattern bind, a write inside a block the
/// call may never run — keeps no precise binding, because no replay arm
/// ever rebinds it. The span-keyed `effects` table is supplemented
/// structurally: a heredoc interpolation write escapes the construct's
/// byte span, and the table never holds it.
#[allow(clippy::too_many_arguments)]
fn unmanaged_begin_writes(
    ast: &LoweredAst,
    id: NodeId,
    main_body: &[NodeId],
    clauses: &[rigor_parse::RescueClause],
    body: &[NodeId],
    ensure_body: &[NodeId],
    has_else: bool,
    effects: &FlowEffects,
    dead: &crate::dead::DeadPositions,
    bspan: rigor_parse::Span,
) -> Vec<String> {
    // The replayed sequences: the protected body, the `else` clause's
    // slice of the flat body, each rescue clause body, the ensure body.
    let mut sequences: Vec<&[NodeId]> = Vec::with_capacity(clauses.len() + 3);
    sequences.push(main_body);
    if has_else {
        let clause_ids: usize = clauses
            .iter()
            .map(|c| c.exceptions.len() + c.body.len())
            .sum();
        sequences.push(&body[main_body.len() + clause_ids..body.len() - ensure_body.len()]);
    }
    for clause in clauses {
        sequences.push(&clause.body);
    }
    if !ensure_body.is_empty() {
        sequences.push(ensure_body);
    }
    let mut managed: Vec<rigor_parse::Span> = Vec::new();
    let mut exact: HashSet<usize> = HashSet::new();
    for stmts in sequences {
        replay_write_map(ast, stmts, &mut managed, &mut exact);
    }
    // A clause's `=> e` reference rebind is keyed at the clause's own
    // span; the arm replay binds it exactly (`rescue_binding`).
    for clause in clauses {
        if clause.bound_name.is_some() {
            exact.insert(clause.span.0);
        }
    }
    let mut out: Vec<String> = Vec::new();
    let push = |out: &mut Vec<String>, name: &str| {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    };
    for (wspan, name) in effects.rebinds_within(bspan) {
        if !dead.write_reaches(ast, *wspan, (bspan.1, bspan.1)) {
            continue;
        }
        if exact.contains(&wspan.0) {
            continue;
        }
        if managed
            .iter()
            .any(|m| m.0 <= wspan.0 && wspan.1 <= m.1)
        {
            continue;
        }
        push(&mut out, name);
    }
    // The structural supplement: a write node inside the construct whose
    // byte span escapes it (a heredoc interpolation body) never enters the
    // span-keyed table. It sits in an operand position virtually by
    // construction, so it is always unmanaged.
    let mut stack = vec![id];
    while let Some(nid) = stack.pop() {
        let node = ast.get(nid);
        if nid != id
            && matches!(node, Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. })
        {
            continue;
        }
        let mut note = |span: rigor_parse::Span, name: &str| {
            if (span.0 < bspan.0 || span.1 > bspan.1) && !exact.contains(&span.0) {
                push(&mut out, name);
            }
        };
        match node {
            Node::LocalVariableWrite { name, span, .. }
            | Node::LocalVariableOpWrite { name, span, .. }
            | Node::InstanceVariableWrite { name, span, .. }
            | Node::VariableWrite { name, span, .. } => note(*span, name),
            Node::MultiWrite { targets, span, .. } => {
                for (name, _) in targets.bound_names() {
                    note(*span, &name);
                }
            }
            Node::UnmodeledWrite { span, names, ivar_write, .. } => {
                for name in names {
                    note(*span, name);
                }
                if let Some(w) = ivar_write {
                    note(*span, &w.name);
                }
            }
            _ => {}
        }
        node_child_ids(node, &mut stack);
        if let Node::Range { left, right, .. } = node {
            stack.extend(left.iter().copied());
            stack.extend(right.iter().copied());
        }
    }
    out
}

/// One replayed sequence's contribution to [`unmanaged_begin_writes`]'
/// map: statement-level control-flow constructs the replay delegates
/// whole land in `managed` (every write inside one is the delegate's
/// concern), direct write statements land their start in `exact`, and
/// transparent carriers (a sequence, a clause-less `begin`) recurse.
/// Inert carriers never run — nothing inside them writes. Operand
/// positions need no walking at all: a write in one is unmanaged by
/// exclusion.
fn replay_write_map(
    ast: &LoweredAst,
    stmts: &[NodeId],
    managed: &mut Vec<rigor_parse::Span>,
    exact: &mut HashSet<usize>,
) {
    for &s in stmts {
        match ast.get(s) {
            Node::If { span, .. } | Node::Case { span, .. } | Node::Loop { span, .. } => {
                managed.push(*span)
            }
            Node::BeginRescue { clauses, span, .. } if !clauses.is_empty() => {
                managed.push(*span)
            }
            Node::BeginRescue { body, .. } => {
                replay_write_map(ast, &body.clone(), managed, exact)
            }
            Node::Statements { body, kind, .. } => {
                if !matches!(kind, StatementsKind::Inert) {
                    replay_write_map(ast, &body.clone(), managed, exact)
                }
            }
            Node::LocalVariableWrite { span, .. }
            | Node::LocalVariableOpWrite { span, .. }
            | Node::MultiWrite { span, .. }
            | Node::VariableWrite { span, .. }
            | Node::InstanceVariableWrite { span, .. }
            | Node::ConstantWrite { span, .. } => {
                exact.insert(span.0);
            }
            _ => {}
        }
    }
}

/// `(write span, name)` pairs for every write inside statement `root`'s
/// OPERAND positions — a call receiver/argument, an interpolation part, a
/// write's value — which evaluate with the statement but the replay's
/// `bind_statement` cannot reach positionally. The walk is structural
/// rather than span-keyed: a heredoc interpolation body escapes its
/// statement's byte span (rigor-rs#965). The transparent half mirrors the
/// positions `bind_statement`/`bind_live_arm_stmts` recurse into — a write
/// there binds exactly and needs no widening; everything else is an
/// operand. Control-flow constructs the replay delegates whole
/// (`if`/`case`/loop/a real `begin`/`rescue`) manage their own writes, so
/// neither half descends them. Nested `def`/`class`/`module` bodies are
/// another scope and inert carriers never run — neither counts as a write
/// of the statement.
fn nested_operand_writes(
    ast: &LoweredAst,
    root: rigor_parse::NodeId,
) -> Vec<(rigor_parse::Span, String)> {
    let mut out = Vec::new();
    transparent_operand_writes(ast, root, &mut out);
    out
}

fn transparent_operand_writes(
    ast: &LoweredAst,
    id: rigor_parse::NodeId,
    out: &mut Vec<(rigor_parse::Span, String)>,
) {
    match ast.get(id) {
        // Self-managing control flow — the replay handles their writes
        // through its own joins.
        Node::If { .. } | Node::Case { .. } | Node::Loop { .. } => {}
        Node::BeginRescue { clauses, .. } if !clauses.is_empty() => {}
        Node::BeginRescue { body, .. } => {
            for &s in body.clone().iter() {
                transparent_operand_writes(ast, s, out);
            }
        }
        Node::Statements { kind: StatementsKind::Inert, .. } => {}
        Node::Statements { body, .. } => {
            for &s in body.clone().iter() {
                transparent_operand_writes(ast, s, out);
            }
        }
        // A write the replay binds exactly — but its VALUE is an operand
        // position `bind_statement` never descends.
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::ConstantWrite { value, .. }
        | Node::MultiWrite { value, .. } => opaque_operand_writes(ast, *value, out),
        // `bind_statement` recurses the operands of the store forms, so a
        // direct write inside one binds exactly like the store's own.
        Node::IndexWrite { receiver, indices, value, .. } => {
            for c in receiver
                .iter()
                .chain(indices.iter())
                .chain(std::iter::once(value))
                .copied()
            {
                transparent_operand_writes(ast, c, out);
            }
        }
        Node::AttrWrite { receiver, value, .. } => {
            for c in receiver.iter().chain(std::iter::once(value)).copied() {
                transparent_operand_writes(ast, c, out);
            }
        }
        // Every other node — a call, an interpolated string, a logical —
        // is an operand position: `bind_statement` binds nothing inside it.
        _ => opaque_operand_writes(ast, id, out),
    }
}

fn opaque_operand_writes(
    ast: &LoweredAst,
    id: rigor_parse::NodeId,
    out: &mut Vec<(rigor_parse::Span, String)>,
) {
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        match ast.get(id) {
            // Another scope, and writes that never run.
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => continue,
            Node::Statements { kind: StatementsKind::Inert, .. } => continue,
            Node::LocalVariableWrite { name, span, .. }
            | Node::LocalVariableOpWrite { name, span, .. }
            | Node::InstanceVariableWrite { name, span, .. }
            | Node::VariableWrite { name, span, .. } => {
                out.push((*span, name.clone()));
            }
            Node::MultiWrite { targets, span, .. } => {
                for (name, _) in targets.bound_names() {
                    out.push((*span, name));
                }
            }
            Node::UnmodeledWrite { span, names, ivar_write, .. } => {
                for name in names {
                    out.push((*span, name.clone()));
                }
                if let Some(w) = ivar_write {
                    out.push((*span, w.name.clone()));
                }
            }
            _ => {}
        }
        node_child_ids(ast.get(id), &mut stack);
    }
}

/// Half-open span containment.
fn within_span(site: rigor_parse::Span, outer: rigor_parse::Span) -> bool {
    outer.0 <= site.0 && site.1 <= outer.1
}

/// One edge of [`Typer::flow_children`]: how certain the child's own position
/// is to evaluate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlowEdge {
    /// Always evaluates in position (a receiver, a positional argument, a
    /// sequence statement, an `if`/`case` predicate, a write's value).
    Uncond,
    /// May not evaluate (a `&&`/`||` right operand, a branch body, a loop
    /// body, a rescue/else/ensure clause, a `case`/`when` arm, a `&expr`
    /// block-pass operand the port cannot prove ran).
    Cond,
    /// A scope that captures the whole env rather than evaluating inline —
    /// a literal block body, a lambda, a `def`/`class`/`module` body.
    Barrier,
}

/// The flags one node carries in [`PathMarks`] — what each `path_*`
/// predicate's edge walk would have derived for the path from the replay
/// root to the node.
#[derive(Clone, Copy)]
struct PathFlags {
    /// [`Typer::path_unconditional`]: every edge on the path `Uncond`.
    uncond: bool,
    /// [`Typer::path_operand_evaluated`]: every edge `Uncond`, or out of a
    /// `Recovered`/`Jump` carrier.
    operand: bool,
    /// [`Typer::path_content_writeback`]: some edge on the path a content
    /// write-back boundary (`Barrier`, or a `while`/`until` body child).
    writeback: bool,
    /// rigor-rs#943 — some node on the path above (the root included) is a
    /// `rescue` MODIFIER carrier ([`LoweredAst::is_rescue_modifier`]).
    rescued: bool,
}

/// rigor-rs#658 — one DFS's worth of `path_*` answers for a replay `root`,
/// keyed by node span. The mutator replay asks the three predicates once
/// per contained mutation from the same root; the recursive walks shared
/// their path prefixes, so a `v.push(1)` × N chain went cubic. A `wspan`
/// that is no node's own span (a `for`/multi-write index target, an
/// operand write inside a larger node) has no entry — the caller falls
/// back to the recursive walk, keeping the off-child rules verbatim.
#[derive(Default)]
pub(crate) struct PathMarks {
    by_span: HashMap<rigor_parse::Span, PathFlags>,
}

impl PathMarks {
    /// [`Typer::path_unconditional`]'s answer when `wspan` is some node's
    /// own span; `None` when no node carries it.
    fn uncond(&self, wspan: rigor_parse::Span) -> Option<bool> {
        self.by_span.get(&wspan).map(|f| f.uncond)
    }

    /// [`Typer::path_operand_evaluated`]'s answer, like [`Self::uncond`].
    fn operand(&self, wspan: rigor_parse::Span) -> Option<bool> {
        self.by_span.get(&wspan).map(|f| f.operand)
    }

    /// [`Typer::path_content_writeback`]'s answer, like [`Self::uncond`].
    fn writeback(&self, wspan: rigor_parse::Span) -> Option<bool> {
        self.by_span.get(&wspan).map(|f| f.writeback)
    }

    /// Whether `wspan` sits under a `rescue` modifier carrier on the path
    /// from the root, like [`Self::uncond`].
    fn rescued(&self, wspan: rigor_parse::Span) -> Option<bool> {
        self.by_span.get(&wspan).map(|f| f.rescued)
    }
}

/// The flat-env effect tables one statement's replay consults —
/// [`toplevel_rebinds`] and [`toplevel_mutations`] — with a start-sorted
/// position index for span slicing (rigor-rs#424). Every consumer of a
/// statement's effects keeps only the entries INSIDE the statement's own
/// span, so the per-statement work used to be an O(effects) scan to find a
/// handful of in-span candidates — quadratic on a flat generated file
/// (`x_i = 1 if y` × N). `within` slices the sorted index to the span's
/// start range instead: O(log effects + in-span), original order inside.
pub(crate) struct FlowEffects {
    /// [`toplevel_rebinds`]: every top-level local write `(span, name)`.
    pub(crate) rebinds: Vec<(rigor_parse::Span, String)>,
    /// [`toplevel_mutations`]: every `local.<mutator>` call
    /// `(call span, name, method, drop_key)`.
    pub(crate) mutations: Vec<(rigor_parse::Span, String, String, Option<ShapeKey>)>,
    /// Discarded designator rebinds for statement-exit replay only. The raw
    /// table still feeds read-site replay, including `ClauseWidening` for
    /// `ensure`, which counts writes syntactically.
    designator_rebinds: std::collections::HashSet<rigor_parse::Span>,
    /// Positions into `rebinds`, sorted by span start (stable — the
    /// tables' own order inside an equal start).
    rebind_starts: Vec<u32>,
    /// Positions into `mutations`, same rule.
    mutation_starts: Vec<u32>,
}

impl FlowEffects {
    pub(crate) fn new(
        rebinds: Vec<(rigor_parse::Span, String)>,
        mutations: Vec<(rigor_parse::Span, String, String, Option<ShapeKey>)>,
        designator_rebinds: std::collections::HashSet<rigor_parse::Span>,
    ) -> Self {
        let mut rebind_starts: Vec<u32> = (0..rebinds.len() as u32).collect();
        rebind_starts.sort_by_key(|&i| rebinds[i as usize].0 .0);
        let mut mutation_starts: Vec<u32> = (0..mutations.len() as u32).collect();
        mutation_starts.sort_by_key(|&i| mutations[i as usize].0 .0);
        FlowEffects { rebinds, mutations, designator_rebinds, rebind_starts, mutation_starts }
    }

    /// The positions of `table`'s span-keyed entries whose START falls in
    /// `span`, IN `table` ORDER — the table's arena order is post-order
    /// (children lower before parents), and consumers like
    /// `apply_mutation_effects` sequences effects by it, so
    /// the slice's indices are sorted back into table order rather than
    /// yielded start-sorted (an outer mutator must not run before the
    /// `h[k] ||= v` nested inside it). The `w.1 <= span.1` half of
    /// containment is still per-candidate (a span never properly crosses
    /// a boundary, but the callers' predicates are kept verbatim).
    fn within<'a, T: 'a>(
        table: &'a [T],
        starts: &'a [u32],
        span: rigor_parse::Span,
        at: impl Fn(&'a T) -> rigor_parse::Span + 'a,
    ) -> impl Iterator<Item = &'a T> {
        let lo = starts.partition_point(|&i| at(&table[i as usize]).0 < span.0);
        let hi = starts.partition_point(|&i| at(&table[i as usize]).0 <= span.1);
        let mut order = starts[lo..hi].to_vec();
        order.sort_unstable();
        order.into_iter().map(move |i| &table[i as usize])
    }

    /// `rebinds` entries starting inside `span` (`w.0 <= span.1` — the end
    /// check is the caller's), excluding a designator assignment's rebind
    /// when replaying the continuation of an enclosing statement.
    pub(crate) fn rebinds_within(
        &self,
        span: rigor_parse::Span,
    ) -> impl Iterator<Item = &(rigor_parse::Span, String)> {
        Self::within(&self.rebinds, &self.rebind_starts, span, |r| r.0)
            .filter(move |(w, _)| *w == span || !self.designator_rebinds.contains(w))
    }

    /// `mutations` entries starting inside `span`, same rule.
    pub(crate) fn mutations_within(
        &self,
        span: rigor_parse::Span,
    ) -> impl Iterator<Item = &(rigor_parse::Span, String, String, Option<ShapeKey>)> {
        Self::within(&self.mutations, &self.mutation_starts, span, |m| m.0)
    }
}

/// ADR-0047 S8 (#1146): the evaluator's converged per-node scopes plus the
/// lookup data [`Typer::check_env_at`] needs to read loop-carried locals
/// from the threaded-`Scope` table instead of the legacy loop overlays.
/// This is the consumer switch the slice exists for: the evaluator is the
/// single port of `StatementEvaluator`'s loop machine, so a binding whose
/// type depends on loop control flow is read from its table rather than
/// re-derived per consumer.
pub(crate) struct LoopScopes {
    /// The evaluator walk whose per-node entry scopes the splices read
    /// (loop machine on, and exception machine on when S10's switch is
    /// enabled). Shared with every other consumer through the Typer memo.
    evaluation: std::rc::Rc<crate::evaluator::Evaluation>,
    /// `(span, node)` per table entry, sorted by span start — the
    /// innermost-container lookup [`Self::scope_at`] scans.
    spans: Vec<(rigor_parse::Span, NodeId)>,
    /// Loop-carried names: locals/ivars written inside a loop predicate or
    /// body (a `for` index included), written inside a `Kernel#loop` block,
    /// or assigned by a write whose value subtree contains a loop. Names a
    /// non-`Kernel#loop` closure also writes are excluded: captured write-back
    /// is S12 machinery the evaluator does not run for those blocks, so the
    /// legacy floor is the more truthful answer there.
    names: std::collections::HashSet<String>,
    /// Locals the alias/held floor may floor (closure captures, container
    /// elements, frame-call scopes): the evaluator's pre-floor binding must
    /// not override a floored legacy binding at the splice.
    held_names: std::collections::HashSet<String>,
    /// `(branch span, name)` of every local `ExitedArmLocals.bind` bound in
    /// the evaluator (`Evaluation.exited_locals`), so the def-body splice can
    /// serve the hoisted `nil` / `arm_type | nil` binding.
    exited_locals: Vec<(rigor_parse::Span, String)>,
    /// S11c (#1151): the mutation-content names inside `names` — served at
    /// splice sites only when the evaluator binding carries content evidence
    /// ([`crate::Typer::content_evidenced`]). Empty when the switch is off or
    /// the mutation-content gate did not extend `names`.
    mutation_names: std::collections::HashSet<String>,
    /// S11c (#1151): the mutation-content names keyed by the innermost
    /// method `def` holding the write (the same spans
    /// `method_body_spans` collects). The `def`-body check-env splice serves
    /// only the names the SITE'S OWN method mutates — a name another method
    /// in the file mutates belongs to that method's local scope, and
    /// serving it here would move every def-body env master left empty
    /// (fixture 90's chain-guard collapse).
    mutation_names_by_def:
        std::collections::HashMap<rigor_parse::Span, std::collections::HashSet<String>>,
    /// Locals the Phase 2.5 floors touch (a statement `yield`'s bare locals,
    /// a direct callee-floor argument, an opaque receiver) and locals derived
    /// from them, keyed by the innermost `def` span. The evaluator floors
    /// them to their class, so the def-body check-env splice serves them
    /// despite the nominal bar.
    floor_names_by_def:
        std::collections::HashMap<rigor_parse::Span, std::collections::HashSet<String>>,
    /// Exception-carried names: locals/ivars/cvars/globals a real
    /// begin/rescue/ensure or rescue modifier writes or mutates, plus the
    /// error-info/last-line slots exception evaluation restores. These are
    /// the only bindings S10 lets the Scope table override; unrelated names
    /// remain with the legacy replay and its side tables.
    exception_names: std::collections::HashSet<String>,
    /// S11a (#1149): roots that carry an `h[k] ||= v` record anywhere in the
    /// file. For these the `check_env_at` splice drops the legacy flat-env
    /// records and re-materializes the evaluator `Scope`'s side table, so the
    /// legacy `IndexedFlow` replay no longer decides `[]` reads for a root the
    /// evaluator modeled. Empty when the switch is off or the file has none.
    indexed_roots: std::collections::HashSet<String>,
    /// S13 (#1155): local/sigilled names whose binding is produced by a
    /// multi-write, compound write, or write/mutation evaluated as an
    /// expression operand.
    binder_names: std::collections::HashSet<String>,
    /// The S13 binder names whose Scope type comes from an in-place mutation;
    /// these retain S11c's content-evidence gate at the check-env splice.
    binder_mutation_names: std::collections::HashSet<String>,
    /// Spans of the real exception constructs. A site inside one, or after
    /// one in program order, reads the exception-carried names from Scope.
    exception_spans: Vec<rigor_parse::Span>,
    exception_barriers: Vec<rigor_parse::Span>,
    /// Names written inside a non-`Kernel#loop` closure anywhere in the
    /// file. The evaluator does not run closure write-back (S12), so when
    /// one is also exception-carried the splice declines it rather than
    /// trusting either the unentered Scope or the stale replay.
    closure_written: std::collections::HashSet<String>,
    /// Globals written anywhere inside a `def`. The evaluator does not yet
    /// port `GlobalWriterReach`, so a call after an exception construct can
    /// reach that writer and invalidate the joined Scope binding. Keeping
    /// the legacy answer for exactly those globals is conservative and
    /// narrow; ordinary globals still use Scope.
    def_written_globals: std::collections::HashSet<String>,
    /// Non-`Kernel#loop` block/lambda body spans. The evaluator does not
    /// evaluate those interiors (S12), so a use site inside one must not
    /// read a propagated scope as though it were exact.
    closure_spans: Vec<rigor_parse::Span>,
    /// Spans of every loop / `Kernel#loop` block in the file.
    loop_spans: Vec<rigor_parse::Span>,
    /// Whether the S11b (#1150) frame-local-specials splice is active for
    /// this file — the syntactic census found a writer or reader of `$_`
    /// or the match globals.
    specials: bool,
}

/// Names whose values the S13 Scope evaluator owns: multi-target bindings,
/// compound writes, and local writes or mutations threaded through an
/// expression's operands. Plain statement-position local writes remain on
/// the legacy path unless one of these constructs makes their result an
/// operand value.
fn scope_binder_names(ast: &LoweredAst, effects: &FlowEffects) -> HashSet<String> {
    fn add_target(target: &rigor_parse::MultiTarget, names: &mut HashSet<String>) {
        match target {
            rigor_parse::MultiTarget::Local { name, .. }
            | rigor_parse::MultiTarget::Ivar { name, .. }
            | rigor_parse::MultiTarget::ClassVariable { name, .. }
            | rigor_parse::MultiTarget::GlobalVariable { name, .. } => {
                names.insert(name.clone());
            }
            rigor_parse::MultiTarget::Nested(targets) => {
                for target in &targets.lefts {
                    add_target(target, names);
                }
                if let Some(target) = targets.rest.as_deref() {
                    add_target(target, names);
                }
                for target in &targets.rights {
                    add_target(target, names);
                }
            }
            rigor_parse::MultiTarget::Index { receivers, .. } => {
                names.extend(receivers.iter().cloned());
            }
            rigor_parse::MultiTarget::Ignored { .. }
            | rigor_parse::MultiTarget::CallTarget { .. } => {}
        }
    }

    fn local_receiver(ast: &LoweredAst, receiver: NodeId, names: &mut HashSet<String>) {
        if let Node::LocalVariableRead { name, .. } = ast.get(receiver) {
            names.insert(name.clone());
        }
    }

    fn reads_match_derived(
        ast: &LoweredAst,
        id: NodeId,
        match_locals: &HashSet<String>,
    ) -> bool {
        match ast.get(id) {
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } | Node::Lambda { .. } => false,
            Node::VariableRead { name, .. } => crate::scope::is_match_data_global(name),
            Node::Call {
                receiver,
                method,
                args,
                has_block: false,
                ..
            } => {
                if method == "last_match" {
                    return true;
                }
                if method == "match"
                    && (receiver.is_some_and(|r| matches!(ast.get(r), Node::RegexpLit { .. }))
                        || args.iter().any(|&a| matches!(ast.get(a), Node::RegexpLit { .. })))
                {
                    return true;
                }
                if method == "[]" {
                    if let Some(Node::LocalVariableRead { name, .. }) =
                        receiver.and_then(|r| Some(ast.get(r)))
                    {
                        if match_locals.contains(name) {
                            return true;
                        }
                    }
                }
                receiver
                    .is_some_and(|r| reads_match_derived(ast, r, match_locals))
                    || args
                        .iter()
                        .any(|&a| reads_match_derived(ast, a, match_locals))
            }
            Node::LocalVariableRead { .. } => false,
            shaped => crate::evaluator::children_of(shaped)
                .into_iter()
                .any(|child| reads_match_derived(ast, child, match_locals)),
        }
    }

    // Index-write receivers are already governed by the legacy indexed-flow
    // splice; treating them as S13 binders would overwrite its `[]=` widening.
    let index_writes: HashSet<_> = ast
        .iter()
        .filter_map(|(_, node)| match node {
            Node::IndexWrite { span, .. } => Some(*span),
            _ => None,
        })
        .collect();
    let match_locals: HashSet<String> = ast
        .iter()
        .filter_map(|(_, node)| match node {
            Node::LocalVariableWrite { name, value, .. }
                if matches!(
                    ast.get(*value),
                    Node::Call {
                        receiver,
                        method,
                        args,
                        has_block: false,
                        ..
                    } if method == "match"
                        && (receiver.is_some_and(|r| matches!(ast.get(r), Node::RegexpLit { .. }))
                            || args.iter().any(|&a| matches!(ast.get(a), Node::RegexpLit { .. })))
                ) =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect();
    let mut names = HashSet::new();
    for (id, node) in ast.iter() {
        match node {
            Node::LocalVariableOpWrite { name, value, .. } => {
                names.insert(name.clone());
                // `y ||= (x = v)` threads `x` on Scope. The target itself is
                // already a binder; the RHS write is not, unless collected here.
                names.extend(crate::narrowing::check_env_operand_locals(ast, *value));
            }
            Node::IndexWrite { indices, value, .. } => {
                // Operand writes (`h[(x = …)] ||= (x = …)`), not the receiver.
                // The receiver root stays on the indexed-flow splice above.
                for operand in indices.iter().copied().chain(std::iter::once(*value)) {
                    names.extend(crate::narrowing::check_env_operand_locals(ast, operand));
                }
            }
            Node::MultiWrite { targets, .. } => {
                for target in &targets.lefts {
                    add_target(target, &mut names);
                }
                if let Some(target) = targets.rest.as_deref() {
                    add_target(target, &mut names);
                }
                for target in &targets.rights {
                    add_target(target, &mut names);
                }
            }
            Node::UnmodeledWrite {
                names: written,
                ivar_write,
                ..
            } => {
                // A sigilled operator target stays on the legacy stale-binding
                // widen; retain only independent writes under its carrier.
                names.extend(
                    written
                        .iter()
                        .filter(|name| {
                            ivar_write
                                .as_ref()
                                .is_none_or(|write| &write.name != *name)
                        })
                        .cloned(),
                );
                // `@y ||= (x = v)` / `@y ||= begin; x = v; end` bind `x` on
                // Scope. The value is not a structural child `written_variables`
                // descends, so collect it explicitly. The sigilled target is
                // still excluded above.
                if let Some(write) = ivar_write {
                    names.extend(crate::narrowing::check_env_operand_locals(
                        ast,
                        write.value,
                    ));
                }
            }
            Node::AttrWrite { receiver: Some(receiver), .. } => {
                local_receiver(ast, *receiver, &mut names);
            }
            Node::LocalVariableWrite { name, value, .. } => {
                let value_span = ast.get(*value).span();
                if !crate::narrowing::written_variables(ast, *value).is_empty()
                    || effects.mutations.iter().any(|(span, _, _, _)| {
                        value_span.0 <= span.0 && span.1 <= value_span.1
                    })
                    || reads_match_derived(ast, *value, &match_locals)
                {
                    names.insert(name.clone());
                }
            }
            Node::Call { .. }
            | Node::ArrayLit { .. }
            | Node::HashLit { .. }
            | Node::Range { .. }
            | Node::InterpolatedString { .. }
            | Node::InterpolatedSymbol { .. } => {
                names.extend(crate::narrowing::written_variables(ast, id));
                let span = node.span();
                names.extend(
                    effects
                        .mutations
                        .iter()
                        .filter(|(write_span, _, _, _)| {
                            span.0 <= write_span.0
                                && write_span.1 <= span.1
                                && !index_writes.contains(write_span)
                        })
                        .map(|(_, name, _, _)| name.clone()),
                );
            }
            _ => {}
        }
    }
    names
}

/// Whether `site` is inside or downstream of a top-level exception
/// construct.
fn exception_site_reaches(
    spans: &[rigor_parse::Span],
    barriers: &[rigor_parse::Span],
    site: rigor_parse::Span,
) -> bool {
    if barriers
        .iter()
        .any(|&(s, e)| s <= site.0 && site.1 <= e)
    {
        return false;
    }
    spans
        .iter()
        .any(|&(s, e)| (s <= site.0 && site.1 <= e) || e <= site.0)
}

#[derive(Default)]
struct RetryDerivedOrders {
    fresh: HashMap<String, Vec<usize>>,
    derived: HashMap<String, Vec<usize>>,
}

fn retry_read_names(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
    match ast.get(node) {
        Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
        Node::Definition { singleton_operand, .. } => {
            if let Some(operand) = singleton_operand {
                retry_read_names(ast, *operand, out);
            }
        }
        Node::LocalVariableRead { name, .. } | Node::VariableRead { name, .. } => {
            out.insert(name.clone());
        }
        shaped => {
            for child in crate::evaluator::children_of(shaped) {
                retry_read_names(ast, child, out);
            }
        }
    }
}

// Whether this expression's RESULT object is freshly constructed even
// when its evaluation contains an edge-derived write. `d = [d = c]`
// does not make `d` itself the edge object: the array is allocated again
// on every pass, and the evaluator can carry its widened element type.
// The same holds for a sequence ending in a fresh literal (`d = (d = c;
// [2])`). A call result (`c.first`, `c.dup`) is not fresh evidence.
fn retry_fresh_literal_result(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::ArrayLit { .. }
        | Node::HashLit { .. }
        | Node::StringLit { .. }
        | Node::SymbolLit { .. }
        | Node::IntegerLit { .. }
        | Node::FloatLit { .. }
        | Node::NilLit { .. }
        | Node::TrueLit { .. }
        | Node::FalseLit { .. } => true,
        Node::Statements { body, .. } => body
            .last()
            .is_some_and(|tail| retry_fresh_literal_result(ast, *tail)),
        // Parentheses reuse the BeginRescue carrier in the lowering. With no
        // rescue/else/ensure arms they are a transparent sequence, so their
        // value is their tail's value.
        Node::BeginRescue {
            main_body,
            ensure_body,
            has_else: false,
            clauses,
            ..
        } if clauses.is_empty() && ensure_body.is_empty() => main_body
            .last()
            .is_some_and(|tail| retry_fresh_literal_result(ast, *tail)),
        Node::LocalVariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::VariableWrite { value, .. } => retry_fresh_literal_result(ast, *value),
        _ => false,
    }
}

/// The fresh/derived write order table for one retrying begin, computed
/// once per file. A fresh overwriting write (`d = [0]`) keeps its answer
/// only until the next write derived from a name the edge mutates (`d = c`):
/// on the re-entered pass that derived write reads the widened object again,
/// so the earlier fresh value is not a fixed point.
fn collect_retry_derived_orders(
    ast: &LoweredAst,
    effects: &FlowEffects,
    indexed: &IndexedFlow,
    retry_span: rigor_parse::Span,
) -> RetryDerivedOrders {
    let mut edge_names: HashSet<String> = effects
        .mutations
        .iter()
        .filter(|(span, ..)| retry_span.0 <= span.0 && span.1 <= retry_span.1)
        .map(|(_, name, ..)| name.clone())
        .collect();
    edge_names.extend(
        indexed
            .alias_mutations
            .iter()
            .filter(|mutation| retry_span.0 <= mutation.span.0 && mutation.span.1 <= retry_span.1)
            .map(|mutation| mutation.name.clone()),
    );
    if edge_names.is_empty() {
        return RetryDerivedOrders::default();
    }

    let mut writes = Vec::new();
    for (_, node) in ast.iter() {
        let (span, name, value, plain) = match node {
            Node::LocalVariableWrite { span, name, value, .. }
            | Node::InstanceVariableWrite { span, name, value, .. }
            | Node::VariableWrite { span, name, value, .. } => (*span, name, *value, true),
            Node::LocalVariableOpWrite { span, name, value, .. } => {
                (*span, name, *value, false)
            }
            _ => continue,
        };
        if retry_span.0 <= span.0 && span.1 <= retry_span.1 {
            writes.push((span, name.clone(), value, plain));
        }
    }
    // Writes complete in RHS-then-target order. A nested `d = c` inside
    // `d = [d = c]` therefore precedes the outer fresh write even though
    // the outer write's span starts first.
    let ifs: Vec<(rigor_parse::Span, rigor_parse::Span)> = ast
        .iter()
        .filter_map(|(_, node)| match node {
            Node::If { span, predicate, .. } if retry_span.0 <= span.0 && span.1 <= retry_span.1 => {
                Some((*span, ast.get(*predicate).span()))
            }
            _ => None,
        })
        .collect();
    let mut ordered_writes = Vec::with_capacity(writes.len());
    for (span, name, value, plain) in writes {
        // A write in an `if` arm runs after the predicate even when the
        // modifier form spells the arm before it (`d = [2] if (d = c)`).
        // Use the enclosing conditional's end as that write's order key.
        let mut order = span.1;
        for (if_span, predicate_span) in &ifs {
            if if_span.0 <= span.0
                && span.1 <= if_span.1
                && !(predicate_span.0 <= span.0 && span.1 <= predicate_span.1)
            {
                order = order.max(if_span.1);
            }
        }
        ordered_writes.push((order, name, value, plain));
    }
    ordered_writes.sort_by_key(|(order, ..)| *order);

    let mut out = RetryDerivedOrders::default();
    for (order, name, value, plain) in ordered_writes {
        let mut reads = HashSet::new();
        retry_read_names(ast, value, &mut reads);
        let fresh_result = retry_fresh_literal_result(ast, value);
        let is_derived = !fresh_result && reads.iter().any(|read| edge_names.contains(read));
        if is_derived {
            edge_names.insert(name.clone());
            out.derived.entry(name).or_default().push(order);
        } else if plain && !reads.contains(&name) {
            out.fresh.entry(name).or_default().push(order);
        }
    }
    out
}

/// Names whose read at `site` must decline under the retry edge's
/// kill/derived-write rule. A read before the derived write keeps the
/// precise scope, which is the statement-sequence half of the reference's
/// kill rule.
fn retry_derived_declines(flow: &CheckFlow, site: rigor_parse::Span) -> HashSet<String> {
    let mut declined = HashSet::new();
    for &retry_span in &flow.retrying_spans {
        if !(retry_span.0 <= site.0 && site.1 <= retry_span.1) && retry_span.1 > site.0 {
            continue;
        }
        let Some(orders) = flow.retry_derived_orders.get(&retry_span) else {
            continue;
        };
        for (name, derived_starts) in &orders.derived {
            let Some(fresh_starts) = orders.fresh.get(name) else {
                continue;
            };
            let latest_derived = derived_starts
                .iter()
                .copied()
                .filter(|start| *start < site.0)
                .max();
            let latest_fresh = fresh_starts
                .iter()
                .copied()
                .filter(|start| *start < site.0)
                .max();
            if matches!((latest_fresh, latest_derived), (Some(fresh), Some(derived)) if fresh < derived) {
                declined.insert(name.clone());
            }
        }
    }
    declined
}

impl LoopScopes {
    /// The innermost table entry whose span contains `site`. Entries are
    /// sorted by start and a parent's span never begins after its child's,
    /// so scanning backward from the greatest start ≤ `site.0` finds the
    /// innermost container first; anything earlier is a disjoint sibling.
    fn scope_at(&self, site: rigor_parse::Span) -> Option<(&crate::Scope, NodeId)> {
        let idx = self.spans.partition_point(|(s, _)| s.0 <= site.0);
        for (span, id) in self.spans[..idx].iter().rev() {
            if span.1 >= site.1 {
                return self
                    .evaluation
                    .table
                    .get(*id)
                    .map(|scope| (scope, *id));
            }
        }
        None
    }

    /// A recorded node strictly inside `closure` that contains `site`.
    /// The Call that owns the block also contains `site` but is the creation
    /// scope, not the block-entry scope; S12 only splices when the evaluator
    /// actually entered the body.
    fn scope_inside_closure(
        &self,
        site: rigor_parse::Span,
        closure: rigor_parse::Span,
    ) -> Option<&crate::Scope> {
        let idx = self.spans.partition_point(|(s, _)| s.0 <= site.0);
        for (span, id) in self.spans[..idx].iter().rev() {
            let inside_closure = closure.0 < span.0 && span.1 <= closure.1;
            if inside_closure && span.1 >= site.1 {
                return self.evaluation.table.get(*id);
            }
        }
        None
    }
}

/// The loop-consumer census behind [`LoopScopes`]. `carried` and
/// `closure_spans` feed the splice; `has_loops` lets a loop-free file skip
/// the evaluation entirely.
struct LoopCensus {
    carried: std::collections::HashSet<String>,
    closure_written: std::collections::HashSet<String>,
    closure_spans: Vec<rigor_parse::Span>,
    def_written_globals: std::collections::HashSet<String>,
    has_loops: bool,
}

/// The exception-consumer census behind [`LoopScopes`]. A name enters only
/// through an effect the evaluator's begin/rescue walk can see: a write or
/// receiver mutation inside a real exception construct, the non-local
/// reference a rescue clause binds, or one of the error-info slots the walk
/// restores. Sites inside a construct, and sites program-order after one,
/// read those names from the Scope table.
struct ExceptionCensus {
    names: std::collections::HashSet<String>,
    spans: Vec<rigor_parse::Span>,
    /// Independent scopes (def/class/module/closure). A byte-order-after
    /// exception construct does not reach across one of these boundaries.
    barriers: Vec<rigor_parse::Span>,
}

/// Whether this node is exception flow the evaluator models, rather than a
/// reused `BeginRescue` carrier (`else`/`when`/`in`/`parens`) or a plain
/// `begin … end` with no rescue/ensure/else arm.
fn real_exception_construct(ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        Node::BeginRescue {
            clauses,
            ensure_body,
            has_else,
            ..
        } => !clauses.is_empty() || !ensure_body.is_empty() || *has_else,
        Node::Statements {
            kind: StatementsKind::Recovered,
            ..
        } => ast.is_rescue_modifier(id),
        _ => false,
    }
}

/// S11c (#1151): per enclosing `def` body, the local names a
/// STATEMENT-POSITION shape mutator or index write mutates, in the body
/// lists the evaluator walks — program, def / class / module bodies,
/// `if`/`case` arms, loop bodies, rescue arms and ensure.
/// `toplevel_mutations` skips def bodies, which is why the def-body
/// content-join rows (#781) never reached the splice.
///
/// Only statement positions count, and the names are keyed to the INNERMOST
/// `def` holding the write (`CaseConditionWrite`'s own discipline: a site in
/// a different local scope reads a different local) — fixture 90's
/// `control_pop` (`h.pop`) must not put `h` into every other method body's
/// env, where master's empty method-body env is what the S3a3 chain-guard
/// collapse reads. The evaluator does not evaluate operand interiors or
/// closure bodies — the legacy replay owns those writes
/// (`puts(*[h[k] &&= v])`, `xs.each { out << x }`), and splicing the
/// evaluator's un-updated binding there would be stale precision (the
/// #357 rescue-modifier operand row fired exactly so). `Recovered`
/// carriers (rescue-modifier bodies) are joined positions the exception
/// machinery owns; `Inert` bodies never run, so neither descends.
fn mutation_content_census(ast: &LoweredAst) -> (HashSet<String>, std::collections::HashMap<rigor_parse::Span, HashSet<String>>) {
    let mut names = HashSet::new();
    let mut by_def = std::collections::HashMap::new();
    collect_statement_mutations(ast, ast.root(), None, &mut names, &mut by_def);
    absorb_element_read_paths(ast, &mut names, &mut by_def);
    absorb_alias_floor_names(ast, &mut names, &mut by_def);
    (names, by_def)
}

/// S11d (#1152): every shape-mutator whose receiver is an element-read
/// chain (`a.first << 1`, `x&.foo(a[0] << 2)`). Statement-position named
/// mutators are already in `collect_statement_mutations`; operand interiors
/// are not, and #993's safe-nav argument is exactly such an interior. The
/// names join the mutation-content splice so the evaluator binding
/// overwrites the legacy `apply_element_read` rebuild. Keyed to the
/// innermost `def` the same way named mutations are.
fn absorb_element_read_paths(
    ast: &LoweredAst,
    names: &mut HashSet<String>,
    by_def: &mut std::collections::HashMap<rigor_parse::Span, HashSet<String>>,
) {
    if !crate::evaluator::ELEMENT_READ_SWITCH_DEFAULT {
        return;
    }
    let defs = crate::method_body_spans(ast);
    for (_, node) in ast.iter() {
        let Node::Call { span, .. } = node else {
            continue;
        };
        let Some((name, _)) = ast.element_read_path(*span) else {
            continue;
        };
        names.insert(name.to_string());
        if let Some(def) = defs
            .iter()
            .copied()
            .filter(|d| d.0 <= span.0 && span.1 <= d.1)
            .min_by_key(|d| d.1.saturating_sub(d.0))
        {
            by_def.entry(def).or_default().insert(name.to_string());
        }
    }
}

/// S11e (#1153): locals the alias floor may rebind — every copy-link
/// reach of a shape mutator (`g = f; f << 2` floors `g`; `g = f;
/// f[0] << 2` floors `g` as PART). Statement-position receivers are
/// already in `collect_statement_mutations`; the copies are not, and
/// without them the splice would serve the evaluator's unfloored alias
/// over the legacy `floor_alias_linked` answer (or leave a floored
/// alias unspliced). Mixed receivers (`non_floorable`) and sigilled
/// names stay out: the copy-link slice does not floor those, and an
/// ivar splice would invent a binding the evaluator never wrote.
fn absorb_alias_floor_names(
    ast: &LoweredAst,
    names: &mut HashSet<String>,
    by_def: &mut std::collections::HashMap<rigor_parse::Span, HashSet<String>>,
) {
    if !crate::evaluator::ALIAS_FLOOR_SWITCH_DEFAULT {
        return;
    }
    let indexed = crate::flow_writes::collect_indexed_flow(ast);
    let defs = crate::method_body_spans(ast);
    let mut add = |name: &str, span: rigor_parse::Span| {
        if name.starts_with('@') || name.starts_with('$') {
            return;
        }
        names.insert(name.to_string());
        if let Some(def) = defs
            .iter()
            .copied()
            .filter(|d| d.0 <= span.0 && span.1 <= d.1)
            .min_by_key(|d| d.1.saturating_sub(d.0))
        {
            by_def.entry(def).or_default().insert(name.to_string());
        }
    };
    for m in &indexed.alias_mutations {
        if indexed.non_floorable.contains(&m.span) {
            continue;
        }
        for other in crate::flow_writes::alias_reach_memo(ast, &indexed, &m.name, m.span).iter() {
            add(other, m.span);
        }
    }
    if crate::evaluator::ELEMENT_READ_SWITCH_DEFAULT {
        for m in &indexed.element_reads {
            for other in crate::flow_writes::alias_reach_memo(ast, &indexed, &m.name, m.span).iter()
            {
                add(other, m.span);
            }
        }
    }
}

fn collect_statement_mutations(
    ast: &LoweredAst,
    node: NodeId,
    def: Option<rigor_parse::Span>,
    names: &mut HashSet<String>,
    by_def: &mut std::collections::HashMap<rigor_parse::Span, HashSet<String>>,
) {
    fn stmt_list(
        ast: &LoweredAst,
        list: &[NodeId],
        def: Option<rigor_parse::Span>,
        names: &mut HashSet<String>,
        by_def: &mut std::collections::HashMap<rigor_parse::Span, HashSet<String>>,
    ) {
        for &stmt in list {
            match ast.get(stmt) {
                Node::Call {
                    receiver: Some(receiver),
                    method,
                    ..
                } => {
                    let effective = literal_send_target(ast, ast.get(stmt))
                        .unwrap_or_else(|| method.clone());
                    if is_shape_mutator(&effective) {
                        if let Some(name) = crate::evaluator::root_local_name(ast, *receiver) {
                            if let Some(def) = def {
                                by_def.entry(def).or_default().insert(name);
                            } else {
                                names.insert(name);
                            }
                        }
                    }
                }
                Node::IndexWrite {
                    receiver: Some(receiver),
                    ..
                } => {
                    if let Some(name) = crate::evaluator::root_local_name(ast, *receiver) {
                        if let Some(def) = def {
                            by_def.entry(def).or_default().insert(name);
                        } else {
                            names.insert(name);
                        }
                    }
                }
                _ => {}
            }
            collect_statement_mutations(ast, stmt, def, names, by_def);
        }
    }
    let mut child_def = def;
    match ast.get(node) {
        Node::Program { body, .. } => stmt_list(ast, body, def, names, by_def),
        Node::Statements {
            body,
            kind: StatementsKind::Sequence,
            ..
        } => stmt_list(ast, body, def, names, by_def),
        // A method body keys its own mutations (the same spans
        // `method_body_spans` collects: a `class << X` singleton body and a
        // class/module body are fresh scopes no `in_method_body` site reads,
        // so their mutations stay in the flat set only).
        Node::Definition {
            body,
            is_singleton_class: false,
            span,
            ..
        } => {
            child_def = Some(*span);
            stmt_list(ast, body, child_def, names, by_def);
        }
        Node::Definition { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. } => {
            child_def = None;
            stmt_list(ast, body, child_def, names, by_def);
        }
        Node::If {
            then_body,
            else_body,
            ..
        } => {
            stmt_list(ast, then_body, child_def, names, by_def);
            stmt_list(ast, else_body, child_def, names, by_def);
        }
        Node::Case {
            branches,
            else_body,
            ..
        } => {
            stmt_list(ast, else_body, child_def, names, by_def);
            stmt_list(ast, branches, child_def, names, by_def);
        }
        Node::When { body, .. } => stmt_list(ast, body, child_def, names, by_def),
        Node::Loop { body, .. } => stmt_list(ast, body, child_def, names, by_def),
        Node::BeginRescue {
            body,
            ensure_body,
            clauses,
            ..
        } => {
            stmt_list(ast, body, child_def, names, by_def);
            stmt_list(ast, ensure_body, child_def, names, by_def);
            for clause in clauses {
                stmt_list(ast, &clause.body, child_def, names, by_def);
            }
        }
        _ => {}
    }
}

/// S11b (#1150): whether any code in the file writes or reads the
/// frame-local specials the evaluator owns — a `=~`/`!~` call with a regexp
/// literal operand (the match-edge writer), a `when` condition that is one
/// (`apply_when_regex_globals`), the `MatchWriteNode` carrier, a `$_` or
/// `$~`-family write, or a `gets`-family call (a `LastLine.predicate_scopes`
/// reader). Cheap and syntactic; it only decides whether the evaluator
/// table is worth building for a file that has no loop, exception or
/// indexed write.
fn special_globals_census(ast: &LoweredAst) -> bool {
    ast.iter().any(|(id, node)| match node {
        Node::Call {
            receiver,
            method,
            args,
            ..
        } => {
            matches!(method.as_str(), "gets" | "readline" | "foreach")
                || ((method == "=~" || method == "!~")
                    && (receiver.is_some_and(|r| matches!(ast.get(r), Node::RegexpLit { .. }))
                        || args.iter().any(|&a| matches!(ast.get(a), Node::RegexpLit { .. }))))
        }
        Node::When { conditions, .. } => conditions
            .iter()
            .any(|&c| matches!(ast.get(c), Node::RegexpLit { .. })),
        Node::VariableWrite { name, .. } => {
            name == "$_"
                || matches!(name.as_str(), "$!" | "$@" | "$?")
                || crate::scope::is_match_data_global(name)
        }
        Node::Statements {
            kind: StatementsKind::Recovered,
            ..
        } => crate::match_rebinding::match_write_call(ast, id).is_some(),
        _ => false,
    })
}

/// Build [`ExceptionCensus`]. `rebinds` and `mutations` are the evaluator's
/// flowable censuses; `sigilled` is the top-level sigilled-write census.
/// Exception constructs inside a `def`/class/module body or a closure belong
/// to that body/closure's own (still unported) evaluation, not to the
/// top-level continuation splice.
fn exception_census(
    ast: &LoweredAst,
    rebinds: &[(rigor_parse::Span, String)],
    mutations: &[(rigor_parse::Span, String)],
    sigilled: &[(rigor_parse::Span, String)],
    closure_spans: &[rigor_parse::Span],
) -> ExceptionCensus {
    let within = |inner: rigor_parse::Span, outer: rigor_parse::Span| {
        outer.0 <= inner.0 && inner.1 <= outer.1
    };
    let mut independent: Vec<rigor_parse::Span> = closure_spans.to_vec();
    independent.extend(ast.iter().filter_map(|(_, node)| match node {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
            Some(node.span())
        }
        _ => None,
    }));

    let mut exception_nodes = Vec::new();
    for (id, node) in ast.iter() {
        if !real_exception_construct(ast, id) {
            continue;
        }
        let span = node.span();
        if independent.iter().any(|outer| within(span, *outer)) {
            continue;
        }
        exception_nodes.push((id, span));
    }

    let mut names = std::collections::HashSet::new();
    for (_, ex) in &exception_nodes {
        for (span, name) in rebinds.iter().chain(mutations).chain(sigilled) {
            if within(*span, *ex) {
                names.insert(name.clone());
            }
        }
    }
    // `rescue => e` only creates a slot the splice needs when the reference
    // is non-local (`@e`/`@@e`/`$e`): local references are visible only in
    // the arm and never reach the legacy flat env as a stale post-construct
    // binding. The error-info/last-line slots are restored by every modeled
    // exception construct, so their names join the census whenever one
    // exists at top level.
    if !exception_nodes.is_empty() {
        for name in ["$!", "$@", "$?", "$_"] {
            names.insert(name.to_string());
        }
    }
    for (id, _) in &exception_nodes {
        if let Node::BeginRescue { clauses, .. } = ast.get(*id) {
            for clause in clauses {
                if let Some(name) = clause.bound_name.as_deref() {
                    if name.starts_with('@') || name.starts_with('$') {
                        names.insert(name.to_string());
                    }
                }
            }
        }
    }
    ExceptionCensus {
        names,
        spans: exception_nodes.into_iter().map(|(_, span)| span).collect(),
        barriers: independent,
    }
}

/// Whether this call is the `Kernel#loop` invocation seam the evaluator
/// models: `loop`/`Kernel.loop`/`self.loop` with a literal block.
fn kernel_loop_block_call(ast: &LoweredAst, node: &Node) -> bool {
    match node {
        Node::Call {
            receiver,
            method,
            args,
            block_span,
            ..
        } => {
            method == "loop"
                && args.is_empty()
                && block_span.is_some()
                && crate::evaluator::kernel_loop_receiver_node(ast, *receiver)
        }
        _ => false,
    }
}

/// Walk the whole file once for [`LoopCensus`]. Writes count as loop-carried
/// only where the evaluator's loop machine can see them: inside a loop
/// predicate/body, inside a `Kernel#loop` block, or on a write whose value
/// itself contains a loop. `def` bodies are independent scopes their own
/// readers own; non-`Kernel#loop` closures are capture machinery (S12), so
/// every name written inside one anywhere — nested loops included — is
/// subtracted from the census at the end.
fn loop_census(ast: &LoweredAst) -> LoopCensus {
    use rigor_parse::Node as N;
    fn visit(ast: &LoweredAst, id: NodeId, in_loop: bool, census: &mut LoopCensus) -> bool {
        let mut subtree_has_loop = false;
        let node = ast.get(id);
        // Records one write target: inside a loop it is loop-carried; a write
        // whose own value holds a loop is too (`x = loop { break }` — its
        // binding downstream is the loop machine's answer, not the legacy
        // expression typer's).
        let note_write = |census: &mut LoopCensus, name: &str, has_loop: bool| {
            if in_loop || has_loop {
                census.carried.insert(name.to_string());
            }
        };
        match node {
            N::Loop {
                predicate,
                body,
                index,
                index_target,
                ..
            } => {
                census.has_loops = true;
                subtree_has_loop = true;
                // `index` names the raw target spellings, including `s[0]`-style
                // element stores. Those do not rebind the local — they mutate
                // through `[]=` — so they are indexed-narrowing side-table
                // territory (S11a), not loop-carried bindings. Only the plain
                // local targets of `index_target` belong to the census.
                let _ = index;
                if let Some(target) = index_target {
                    let mut bound = Vec::new();
                    target.collect_bound_names(&mut bound);
                    for (name, _) in bound {
                        census.carried.insert(name);
                    }
                }
                if let Some(p) = predicate {
                    visit(ast, *p, true, census);
                }
                for &stmt in body {
                    visit(ast, stmt, true, census);
                }
            }
            N::LocalVariableWrite { name, value, .. }
            | N::LocalVariableOpWrite { name, value, .. }
            | N::VariableWrite { name, value, .. }
            | N::InstanceVariableWrite { name, value, .. } => {
                let inner = visit(ast, *value, in_loop, census);
                note_write(census, name, inner);
            }
            N::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                let mut inner = visit(ast, *value, in_loop, census);
                for &target_expr in target_exprs {
                    inner |= visit(ast, target_expr, in_loop, census);
                }
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                for (name, _) in bound {
                    note_write(census, &name, inner);
                }
                let mut non_locals = Vec::new();
                targets.collect_non_local_names(&mut non_locals);
                for (name, _) in non_locals {
                    note_write(census, &name, inner);
                }
            }
            N::UnmodeledWrite {
                names, ivar_write, ..
            } => {
                if in_loop {
                    census.carried.extend(names.iter().cloned());
                    if let Some(write) = ivar_write {
                        census.carried.insert(write.name.clone());
                    }
                }
                for child in crate::evaluator::children_of(node) {
                    visit(ast, child, in_loop, census);
                }
            }
            // A `def` body is an independent local scope; `check_env_at` never
            // serves its interior, so its writes are irrelevant to the census.
            N::Definition { .. } => {}
            N::Lambda { span, body, .. } => {
                census.closure_spans.push(*span);
                for &stmt in body {
                    collect_closure_writes(ast, stmt, &mut census.closure_written);
                }
            }
            N::Call {
                receiver,
                args,
                block_body,
                block_span,
                ..
            } => {
                for part in receiver.iter().chain(args.iter()) {
                    visit(ast, *part, in_loop, census);
                }
                if kernel_loop_block_call(ast, node) {
                    census.has_loops = true;
                    subtree_has_loop = true;
                    for &stmt in block_body {
                        visit(ast, stmt, true, census);
                    }
                } else {
                    if let Some(bs) = block_span {
                        if !block_body.is_empty() {
                            census.closure_spans.push(*bs);
                        }
                    }
                    for &stmt in block_body {
                        collect_closure_writes(ast, stmt, &mut census.closure_written);
                    }
                }
            }
            // A name merely READ inside a loop is census-relevant too: the
            // legacy loop overlays widen predicate/body reads they cannot
            // model (`x = 1; while x < 10; break; end; x.frob` reads
            // `Dynamic[top]` there while the evaluator keeps the oracle's
            // `1`), and an unreadable write never corrupts what was never
            // written.
            N::LocalVariableRead { name, .. } | N::VariableRead { name, .. } => {
                if in_loop {
                    census.carried.insert(name.clone());
                }
            }
            shaped => {
                for child in crate::evaluator::children_of(shaped) {
                    if visit(ast, child, in_loop, census) {
                        subtree_has_loop = true;
                    }
                }
            }
        }
        subtree_has_loop
    }

    /// Every write inside a closure body, at any depth, is capture
    /// write-back territory the evaluator declines for non-`Kernel#loop`
    /// blocks. Nested loops and defs do not change that: the name's outer
    /// binding is exactly what the legacy floor already declines.
    fn collect_closure_writes(ast: &LoweredAst, id: NodeId, out: &mut std::collections::HashSet<String>) {
        let node = ast.get(id);
        match node {
            N::Definition { .. } => {}
            N::LocalVariableWrite { name, value, .. }
            | N::LocalVariableOpWrite { name, value, .. }
            | N::VariableWrite { name, value, .. }
            | N::InstanceVariableWrite { name, value, .. } => {
                out.insert(name.clone());
                collect_closure_writes(ast, *value, out);
            }
            N::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                out.extend(bound.into_iter().map(|(name, _)| name));
                let mut non_locals = Vec::new();
                targets.collect_non_local_names(&mut non_locals);
                out.extend(non_locals.into_iter().map(|(name, _)| name));
                collect_closure_writes(ast, *value, out);
                for &target_expr in target_exprs {
                    collect_closure_writes(ast, target_expr, out);
                }
            }
            N::UnmodeledWrite {
                names, ivar_write, ..
            } => {
                out.extend(names.iter().cloned());
                if let Some(write) = ivar_write {
                    out.insert(write.name.clone());
                }
                for child in crate::evaluator::children_of(node) {
                    collect_closure_writes(ast, child, out);
                }
            }
            shaped => {
                for child in crate::evaluator::children_of(shaped) {
                    collect_closure_writes(ast, child, out);
                }
            }
        }
    }

    let mut census = LoopCensus {
        carried: std::collections::HashSet::new(),
        closure_written: std::collections::HashSet::new(),
        closure_spans: Vec::new(),
        def_written_globals: std::collections::HashSet::new(),
        has_loops: false,
    };
    visit(ast, ast.root(), false, &mut census);
    for (_, node) in ast.iter() {
        if let N::Definition { body, .. } = node {
            for &stmt in body {
                collect_global_writes_in_def(ast, stmt, &mut census.def_written_globals);
            }
        }
    }
    census.carried.retain(|name| !census.closure_written.contains(name));
    census
}

/// Every global write inside a method body, without trying to decide whether
/// a particular call reaches that method. This is deliberately broader than
/// `GlobalWriterReach`: until that resolver is ported, over-declining exactly
/// those globals is the zero-FP side.
fn collect_global_writes_in_def(
    ast: &LoweredAst,
    id: NodeId,
    out: &mut std::collections::HashSet<String>,
) {
    let node = ast.get(id);
    match node {
        Node::VariableWrite { name, .. } if name.starts_with('$') => {
            out.insert(name.clone());
        }
        Node::UnmodeledWrite { names, .. } => {
            out.extend(names.iter().filter(|name| name.starts_with('$')).cloned());
        }
        _ => {}
    }
    for child in crate::evaluator::children_of(node) {
        collect_global_writes_in_def(ast, child, out);
    }
}

/// Whether `ty` is a single immutable scalar constant (`1`, `:s`, `true`,
/// `nil`, …). Strings, arrays and hashes are deliberately absent: Ruby can
/// mutate those in place, so their constant pin is falsifiable evidence.
fn immutable_scalar_constant(interner: &Interner, ty: TypeId) -> bool {
    matches!(
        interner.get(ty),
        Type::Constant(
            rigor_types::Scalar::Int(_)
                | rigor_types::Scalar::BigInt(_)
                | rigor_types::Scalar::Float(_)
                | rigor_types::Scalar::Sym(_)
                | rigor_types::Scalar::Bool(_)
                | rigor_types::Scalar::Nil
        )
    )
}

/// The flat check env plus the data [`Typer::check_env_at`] needs to
/// reconstruct the scope a use site was ENTERED from — the port of the
/// reference's per-node scope index (`OperandWalk`, upstream rigor#1310 /
/// rigor-rs#136). `boundaries` records the env before each top-level
/// statement; `rebinds`/`mutations` are the span-keyed effects the ordered
/// replay applies inside it.
impl CheckFlow {
    /// S11c (#1151): the check env a `def` body site reads. Method interiors
    /// used to get an empty env (`ScopedEnv::at`), so a mutated collection
    /// rendered as a bare class via `check_collection_call`. When the
    /// mutation-content switch is on, the evaluator's content-joined locals
    /// are served instead — ONLY the names the site's OWN method mutates
    /// (`mutation_names_by_def`, `CaseConditionWrite`'s innermost-def
    /// discipline): a name a different method of the file mutates belongs
    /// to that method's local scope, and serving it here would move every
    /// def-body env master left empty (fixture 90's S3a3 chain-guard
    /// collapse). `None` keeps the empty env.
    pub fn method_body_mutation_env(
        &self,
        site: rigor_parse::Span,
        def: Option<rigor_parse::Span>,
        interner: &Interner,
    ) -> Option<TypeEnv> {
        if !crate::evaluator::MUTATION_CONTENT_SWITCH_DEFAULT
            && !crate::evaluator::ELEMENT_READ_SWITCH_DEFAULT
            && !crate::evaluator::ALIAS_FLOOR_SWITCH_DEFAULT
        {
            return None;
        }
        let scopes = self.loop_scopes.as_ref()?;
        let def = def?;
        let names = scopes.mutation_names_by_def.get(&def)?;
        let (scope, _) = scopes.scope_at(site)?;
        let mut env = TypeEnv::new();
        for name in names {
            if name.starts_with('@') || name.starts_with('$') || name.starts_with("@@") {
                continue;
            }
            if scopes.closure_written.contains(name) {
                continue;
            }
            let Some(ty) = scope.local(name) else {
                continue;
            };
            if scope.local_declined(name) {
                continue;
            }
            // S11c (#1151): serve only content-evidenced bindings. A bare
            // nominal can be the port's call-typed mint of a seed the
            // reference declines (`Kernel#Array(<untyped>)`), and serving
            // it at a `def`-body site unmasks that pre-existing divergence
            // as a fresh undefined-method (`dev_info_client.rb`'s
            // `.presence` in the standing set); the site keeps the legacy
            // env exactly as on master.
            if !crate::Typer::content_evidenced(interner, ty) {
                continue;
            }
            env.insert(std::rc::Rc::from(name.as_str()), ty);
        }
        (!env.is_empty()).then_some(env)
    }

    /// S12 (#1154): the check env a `def` body site reads from the evaluator
    /// table. Method interiors used to get an empty env (`ScopedEnv::at`);
    /// serving the recorded locals closes #688 (`w = 1; w.zz` inside `def`).
    /// Mutation-content names still go through the content-evidenced filter
    /// so a bare nominal mint cannot unmask a pre-existing typing divergence.
    /// `None` keeps the empty env.
    pub fn method_body_env(
        &self,
        site: rigor_parse::Span,
        def: Option<rigor_parse::Span>,
        interner: &Interner,
    ) -> Option<TypeEnv> {
        if !crate::evaluator::BLOCK_CLOSURES_SWITCH_DEFAULT {
            return self.method_body_mutation_env(site, def, interner);
        }
        let scopes = self.loop_scopes.as_ref()?;
        let def = def?;
        let (scope, node) = scopes.scope_at(site)?;
        // #3884: a site inside a deferred Call-with-block reads the widened
        // block-entry scope recorded on the call node; the call's own
        // receiver/arguments/method token keep the creation scope.
        let scope = scopes
            .evaluation
            .table
            .deferred_block(node)
            .filter(|(block_span, _)| block_span.0 <= site.0 && site.1 <= block_span.1)
            .map(|(_, scope)| scope)
            .unwrap_or(scope);
        let in_loop_site = scopes
            .loop_spans
            .iter()
            .any(|&(start, end)| start <= site.0 && site.1 <= end);
        let mut env = TypeEnv::new();
        for (name, ty) in scope.local_entries() {
            if name.starts_with('@') || name.starts_with('$') || name.starts_with("@@") {
                continue;
            }
            if scope.local_declined(&name) {
                continue;
            }
            // Issue #3118 / #4091 — a local an exited branch arm alone binds
            // reads `nil` (or `arm_type | nil` for a `bot`-typed helper) on
            // the surviving path; the def-body splice normally drops `nil`
            // constants, so serve an exited-arm binding explicitly.
            let exited_here = crate::exited_arm_locals::is_nil_or_nil_union(interner, ty)
                && scopes.exited_locals.iter().any(|(branch_span, exited_name)| {
                    exited_name == &name
                        && def.0 <= branch_span.0
                        && branch_span.1 <= def.1
                        && branch_span.1 <= site.0
                });
            if exited_here {
                env.insert(std::rc::Rc::from(name.as_str()), ty);
                continue;
            }
            let mutation_name = scopes
                .mutation_names_by_def
                .get(&def)
                .is_some_and(|names| names.contains(&name));
            let floor_name = scopes
                .floor_names_by_def
                .get(&def)
                .is_some_and(|names| names.contains(&name));
            if !mutation_name && !floor_name && scopes.names.contains(&name) && !in_loop_site {
                continue;
            }
            if floor_name {
                // The Phase 2.5 floors keep the class: serve their result
                // (and locals derived from it) despite the nominal bar.
                if let rigor_types::Type::Constant(
                    rigor_types::Scalar::Nil | rigor_types::Scalar::Bool(false),
                ) = interner.get(ty)
                {
                    continue;
                }
            } else if mutation_name {
                if !crate::Typer::content_evidenced(interner, ty) {
                    continue;
                }
            } else {
                match interner.get(ty) {
                    // `nil` / `false` at a later `x.m if x` is a dead call
                    // the empty env left untyped (silent). Serving the
                    // constant makes `success` fire for nil (net-ssh).
                    rigor_types::Type::Constant(
                        rigor_types::Scalar::Nil | rigor_types::Scalar::Bool(false),
                    ) => continue,
                    rigor_types::Type::Constant(_) | rigor_types::Type::Tuple(_) => {}
                    rigor_types::Type::Union(members)
                        if in_loop_site
                            && members
                                .iter()
                                .all(|&m| matches!(interner.get(m), rigor_types::Type::Constant(_))) => {}
                    _ => continue,
                }
            }
            env.insert(std::rc::Rc::from(name.as_str()), ty);
        }
        // S13: an ivar multi-target (`@a, b = 1, 2` inside `def`) binds on
        // Scope, but the local loop above never reads ivar slots. Publish
        // only binder-owned precise constants — the same bar as def-body
        // locals — so a conditional write the join drops stays absent.
        if crate::evaluator::SCOPE_BINDERS_SWITCH_DEFAULT {
            for (name, ty) in scope.ivar_entries() {
                if !scopes.binder_names.contains(&name) && !in_loop_site {
                    continue;
                }
                match interner.get(ty) {
                    rigor_types::Type::Constant(
                        rigor_types::Scalar::Nil | rigor_types::Scalar::Bool(false),
                    ) => continue,
                    rigor_types::Type::Constant(_) | rigor_types::Type::Tuple(_) => {}
                    rigor_types::Type::Union(members)
                        if in_loop_site
                            && members
                                .iter()
                                .all(|&m| matches!(interner.get(m), rigor_types::Type::Constant(_))) => {}
                    _ => continue,
                }
                env.insert(std::rc::Rc::from(name.as_str()), ty);
            }
        }
        (!env.is_empty()).then_some(env)
    }

    /// S12: locals at a site the evaluator actually entered as a block/lambda
    /// body. `None` when the site is not inside a literal closure, or the
    /// evaluator did not enter it (`super { }`, an unentered operand).
    pub fn entered_closure_env(&self, site: rigor_parse::Span) -> Option<TypeEnv> {
        if !crate::evaluator::BLOCK_CLOSURES_SWITCH_DEFAULT {
            return None;
        }
        let scopes = self.loop_scopes.as_ref()?;
        let &(cs, ce) = scopes
            .closure_spans
            .iter()
            .find(|&&(s, e)| s < site.0 && site.1 <= e)?;
        let scope = scopes.scope_inside_closure(site, (cs, ce))?;
        let mut env = TypeEnv::new();
        for (name, ty) in scope.local_entries() {
            if scope.local_declined(&name) {
                continue;
            }
            env.insert(std::rc::Rc::from(name.as_str()), ty);
        }
        (!env.is_empty()).then_some(env)
    }

    /// The evaluator scope S10 makes authoritative at `site` when the site is
    /// inside or downstream of a modeled exception construct. `None` means
    /// the legacy walkers still own the position (no exception construct, no
    /// recorded scope, or a closure interior whose write-back is S12).
    pub fn exception_scope_at(&self, site: rigor_parse::Span) -> Option<&crate::Scope> {
        let scopes = self.loop_scopes.as_ref()?;
        if scopes
            .closure_spans
            .iter()
            .any(|&(s, e)| s < site.0 && site.1 <= e)
        {
            return None;
        }
        let exception_site = exception_site_reaches(
            &scopes.exception_spans,
            &scopes.exception_barriers,
            site,
        );
        if !exception_site {
            return None;
        }
        scopes.scope_at(site).map(|(scope, _)| scope)
    }

    /// Whether `name` is one of the exception-carried bindings the Scope
    /// table may override at an exception-affected site.
    pub fn exception_carries(&self, name: &str) -> bool {
        self.loop_scopes
            .as_ref()
            .is_some_and(|scopes| scopes.exception_names.contains(name))
    }

    /// Whether `name` became exception-carried only through a closure write
    /// whose write-back the evaluator does not yet model.
    pub fn exception_closure_written(&self, name: &str) -> bool {
        self.loop_scopes
            .as_ref()
            .is_some_and(|scopes| scopes.closure_written.contains(name))
    }
}

pub struct CheckFlow {
    /// The end-of-file flat env — [`Typer::build_toplevel_check_env`]'s
    /// whole answer, and the fallback for sites inside a barrier scope or
    /// outside every recorded statement.
    pub env: TypeEnv,
    /// `(top-level statement index, env before it)` — a CHECKPOINT every
    /// `boundary_stride` statements, not every one: `check_env_at` replays
    /// `bind_check_statement` over the (bounded) gap instead of storing an
    /// env per statement — N full env clones were O(N²) time AND memory on
    /// a flat generated file (rigor-rs#424). Empty unless the file has any
    /// recorded effect at all. Index 0 (the empty env) is always stored
    /// when the table is non-empty.
    boundaries: Vec<(usize, TypeEnv)>,
    /// Every top-level `(statement, span)` in program order — the
    /// `check_env_at` containing-statement lookup (binary search) and the
    /// replay range between a checkpoint and a queried statement.
    boundary_stmts: Vec<(NodeId, rigor_parse::Span)>,
    /// The statements between consecutive `boundaries` entries — the
    /// replay bound.
    boundary_stride: usize,
    /// The flat-env effect tables ([`FlowEffects`]).
    effects: FlowEffects,
    /// [`closure_mutations`]: every `h.attr op= v` a literal block/lambda
    /// body's own scope evaluates — `(body owner node, write span, receiver
    /// name)` — replayed only for a site inside that body (rigor-rs#366).
    closure_mutations: Vec<(NodeId, rigor_parse::Span, String)>,
    /// rigor-rs#492 — every node that escapes its own parent's span below a
    /// boundary statement (a heredoc interpolation body: the `#{…}` parts
    /// sit under the `<<~EOS` opener line's end), with its statement index
    /// and the containment chain back to it. See [`EscapedBody`].
    escaped: Vec<EscapedBody>,
    /// [`collect_indexed_flow`]: the indexed-narrowing side table
    /// (rigor-rs#325) — `operand` `h[k] ||= v` records, their spans, and
    /// element-mutator calls.
    indexed: IndexedFlow,
    /// rigor-rs#368 — the file's provably-dead positions (folded
    /// `if`/`unless` arms and terminating `rescue` arms); `check_env_at`
    /// floors a dead arm's predicate subjects to `Bot` and `entry_descend`
    /// skips a dead arm's internal effects — the reference never evaluates
    /// the arm (`live_branch_for_if` / `live_rescues`). Shared with the
    /// `Typer`'s `dead_cache` entry — `Rc` so neither clones the set.
    dead: std::rc::Rc<crate::dead::DeadPositions>,
    /// Upstream #1359 — every `while`/`until` loop whose predicate reads a
    /// local, with the data [`Typer::loop_edge_overlay`] needs.
    loops: Vec<LoopEdges>,
    /// Every `if`/`unless` whose predicate reads a local — the per-edge
    /// narrowing an inside-arm or post-`if` site reads (rigor-rs#451).
    ifs: Vec<IfEdges>,
    /// rigor-rs#405 — every class guard whose local holds an indexed
    /// record, for [`Typer::record_guard_overlay`].
    record_guards: Vec<crate::record_guards::RecordGuard>,
    /// Every retrying `begin`'s span. Interior sites reconstruct from
    /// the pre-begin env (PR #1040 review).
    retrying_spans: Vec<rigor_parse::Span>,
    /// Per-retrying-begin fresh/derived write order tables. Computed once:
    /// answering the same question per call site would otherwise multiply
    /// the exception splice by the file's node count.
    retry_derived_orders: HashMap<rigor_parse::Span, RetryDerivedOrders>,
    /// Top-level statements that may run a plain last-line reader. Their
    /// continuation effect (`$_` forgotten) is invisible to the write
    /// tables, so they force positional replay exactly as a later rebind
    /// does.
    reader_spans: Vec<rigor_parse::Span>,
    /// ADR-0047 S8/S10: the evaluator's converged scopes for the
    /// loop/exception-carried-name splices. `None` when the file has neither
    /// construct (the splice could never change an answer) or both switches
    /// are off.
    loop_scopes: Option<LoopScopes>,
}

/// One span-escaped node for [`Typer::check_env_at`] (rigor-rs#492).
struct EscapedBody {
    /// The escaped node's span — a site inside it takes this entry's chain.
    span: rigor_parse::Span,
    /// The [`CheckFlow::boundary_stmts`] index the chain hangs from.
    stmt_idx: usize,
    /// `[boundary statement, …, the escaped node]` — the containment chain
    /// [`Typer::entry_descend`] would have walked had the spans nested.
    chain: Vec<NodeId>,
}

/// [`CheckFlow::escaped`]: the `(span, chain)` of every child that lies
/// outside its parent's span below a boundary statement.
fn collect_escaped(
    ast: &LoweredAst,
    id: NodeId,
    parent_span: rigor_parse::Span,
    stmt_idx: usize,
    chain: &mut Vec<NodeId>,
    out: &mut Vec<EscapedBody>,
) {
    let mut children = Vec::new();
    node_child_ids(ast.get(id), &mut children);
    for child in children {
        let span = ast.get(child).span();
        chain.push(child);
        if span.0 < parent_span.0 || parent_span.1 < span.1 {
            out.push(EscapedBody { span, stmt_idx, chain: chain.clone() });
        }
        collect_escaped(ast, child, span, stmt_idx, chain, out);
        chain.pop();
    }
}

/// One `while`/`until` loop for [`Typer::loop_edge_overlay`].
struct LoopEdges {
    id: NodeId,
    span: rigor_parse::Span,
    body: Option<rigor_parse::Span>,
    /// The innermost `def` around the loop — a site outside it reads a
    /// different local scope.
    def: Option<rigor_parse::Span>,
    /// The innermost block / `->` body around the loop: its exit edge
    /// narrows that closure's scope only.
    closure: Option<rigor_parse::Span>,
    /// `(predicate local, first write of it after the loop)`.
    locals: Vec<(String, Option<usize>)>,
}

/// What [`Typer::collect_loop_edges`] and [`Typer::collect_if_edges`] look
/// up per construct, indexed once per file instead of scanned per construct
/// (rigor-rs#1107): per name, every flow write's start, sorted, and the
/// method-body and closure spans as containment forests.
struct EdgeScopes {
    writes: HashMap<String, Vec<usize>>,
    defs: crate::span_index::SpanForest,
    closures: crate::span_index::SpanForest,
}

impl EdgeScopes {
    fn new(ast: &LoweredAst) -> EdgeScopes {
        let mut writes: HashMap<String, Vec<usize>> = HashMap::new();
        for (w, n) in collect_flow_writes(ast) {
            writes.entry(n).or_default().push(w.0);
        }
        for starts in writes.values_mut() {
            starts.sort_unstable();
        }
        EdgeScopes {
            writes,
            defs: crate::span_index::SpanForest::new(crate::method_body_spans(ast)),
            closures: crate::span_index::SpanForest::new(
                ast.iter().filter_map(|(_, n)| crate::loop_edges::closure_extent(n)).collect(),
            ),
        }
    }

    /// The first flow write of `name` starting at or after `end`.
    fn next_write(&self, name: &str, end: usize) -> Option<usize> {
        let starts = self.writes.get(name)?;
        starts.get(starts.partition_point(|&w| w < end)).copied()
    }
}

/// One `if`/`unless` for [`Typer::if_edge_overlay`].
struct IfEdges {
    predicate: NodeId,
    span: rigor_parse::Span,
    /// `then_body`'s hull / `else_body`'s hull — a site inside one reads its
    /// edge's narrowed locals.
    then_hull: Option<rigor_parse::Span>,
    else_hull: Option<rigor_parse::Span>,
    is_unless: bool,
    def: Option<rigor_parse::Span>,
    closure: Option<rigor_parse::Span>,
    /// `(predicate local, first write of it inside or after the if)` — a
    /// later binding the overlay must not cover.
    locals: Vec<(String, Option<usize>)>,
}
