//! Exception-edge machinery for the ADR-0047 shadow evaluator (F1 S9).
//!
//! This module holds the syntax/data half of the reference's begin/rescue
//! algorithm: retry-edge discovery, primary-body raise frames, clause-write
//! widening censuses, and the small scope transforms shared by the evaluator.
//! Evaluation itself lives in `evaluator.rs`, where the type lattice and the
//! per-node scope table are threaded.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::{JumpKind, LoweredAst, Node, NodeId, Span, StatementsKind};
use rigor_types::{Interner, Type, TypeId};

use crate::evaluator::children_of;
use crate::raise_sources::Collector;
use crate::scope::Scope;

/// What one pass over a `begin` whose rescue chain retries collects
/// (`RetryEdge` in statement_evaluator.rb:3110). `frame` is the set of nodes
/// whose post-statement scopes are raise points; `body_writes` is the
/// local/ivar write census the widening uses to keep body-assigned names
/// dynamic rather than falsely introduced.
#[derive(Debug)]
pub(crate) struct RetryEdge {
    pub(crate) retries: HashSet<NodeId>,
    /// Lowered rescue-clause spans (`RescueClause::span`) that hold a retry.
    /// Prism identity is unavailable in the arena, and the builder truncates
    /// each clause span before its sibling, so the span is a stable key.
    pub(crate) retrying_arms: HashSet<Span>,
    /// The root statement ids of every retrying rescue arm, for the
    /// `RetrySlotWidening.arms_may_move?` local-receiver scan.
    pub(crate) retrying_arm_nodes: Vec<NodeId>,
    pub(crate) frame: HashSet<NodeId>,
    pub(crate) body_writes: HashSet<String>,
    pub(crate) raise_scopes: Vec<Scope>,
    pub(crate) retry_scopes: Vec<Scope>,
}

impl RetryEdge {
    pub(crate) fn fresh(edge: &Rc<RefCell<Self>>) -> Rc<RefCell<Self>> {
        let edge = edge.borrow();
        Rc::new(RefCell::new(Self {
            retries: edge.retries.clone(),
            retrying_arms: edge.retrying_arms.clone(),
            retrying_arm_nodes: edge.retrying_arm_nodes.clone(),
            frame: edge.frame.clone(),
            body_writes: edge.body_writes.clone(),
            raise_scopes: Vec::new(),
            retry_scopes: Vec::new(),
        }))
    }

    pub(crate) fn merged(
        first: &Rc<RefCell<Self>>,
        second: &Rc<RefCell<Self>>,
    ) -> Rc<RefCell<Self>> {
        let merged = Self::fresh(first);
        {
            let mut out = merged.borrow_mut();
            out.raise_scopes = first.borrow().raise_scopes.clone();
            out.retry_scopes = first.borrow().retry_scopes.clone();
            out.raise_scopes
                .extend(second.borrow().raise_scopes.iter().cloned());
            out.retry_scopes
                .extend(second.borrow().retry_scopes.iter().cloned());
        }
        merged
    }
}

/// One active raise-point frame (`with_raise_frame`): a retry edge, which
/// carries every rebind a retry can re-enter with, or a
/// `RaiseSources::Collector`, which `Scope#at_raise_edge` folds.
#[derive(Clone)]
pub(crate) enum RaiseFrame {
    Retry(Rc<RefCell<RetryEdge>>),
    Collector(Rc<RefCell<Collector>>),
}

impl RaiseFrame {
    fn retry_edge(&self) -> Option<Rc<RefCell<RetryEdge>>> {
        match self {
            Self::Retry(edge) => Some(Rc::clone(edge)),
            Self::Collector(_) => None,
        }
    }
}

/// Record `scope` as a raise point of `stmt` in every active frame that owns
/// the node (`record_raise_points`, statement_evaluator.rb:3255): a retry
/// edge's frame and a collector's frame both record the statement post-scope.
pub(crate) fn record_raise_points(frames: &[RaiseFrame], stmt: NodeId, scope: &Scope) {
    for frame in frames {
        match frame {
            RaiseFrame::Retry(edge) => {
                if edge.borrow().frame.contains(&stmt) {
                    edge.borrow_mut().raise_scopes.push(scope.clone());
                }
            }
            RaiseFrame::Collector(collector) => {
                collector.borrow_mut().record(stmt, scope);
            }
        }
    }
}

/// Record `scope` as the scope `node` is entered with in every active
/// collector (`record_raise_source`, statement_evaluator.rb:3336).
pub(crate) fn record_raise_source(frames: &[RaiseFrame], node: NodeId, scope: &Scope) {
    for frame in frames {
        if let RaiseFrame::Collector(collector) = frame {
            collector.borrow_mut().record(node, scope);
        }
    }
}

/// Record the entry scope of a reached retry node in every active retry edge
/// (`retry_scope_recorder`, statement_evaluator.rb:3269).
pub(crate) fn record_retry_scope(frames: &[RaiseFrame], node: NodeId, scope: &Scope) {
    for frame in frames {
        if let Some(edge) = frame.retry_edge() {
            if edge.borrow().retries.contains(&node) {
                edge.borrow_mut().retry_scopes.push(scope.clone());
            }
        }
    }
}

/// `retry_edge_for` (statement_evaluator.rb:3157), or `None` when no retry in
/// the rescue chain targets this begin.
pub(crate) fn retry_edge_for(
    ast: &LoweredAst,
    main_body: &[NodeId],
    clauses: &[rigor_parse::RescueClause],
) -> Option<Rc<RefCell<RetryEdge>>> {
    let mut retries = HashSet::new();
    let mut retrying_arms = HashSet::new();
    let mut retrying_arm_nodes = Vec::new();
    for clause in clauses {
        let mut found = HashSet::new();
        for &stmt in &clause.body {
            collect_retries(ast, stmt, &mut found);
        }
        if !found.is_empty() {
            retries.extend(found);
            retrying_arms.insert(clause.span);
            retrying_arm_nodes.extend(clause.body.iter().copied());
        }
    }
    if retries.is_empty() {
        return None;
    }

    let mut frame = HashSet::new();
    let mut body_writes = HashSet::new();
    for &stmt in main_body {
        walk_primary_frame(ast, stmt, true, &mut frame, &mut body_writes);
    }
    Some(Rc::new(RefCell::new(RetryEdge {
        retries,
        retrying_arms,
        retrying_arm_nodes,
        frame,
        body_writes,
        raise_scopes: Vec::new(),
        retry_scopes: Vec::new(),
    })))
}

/// `collect_retries` (statement_evaluator.rb:3168). A nested rescue clause
/// and a rescue modifier fallback own their own retries; lexical scope
/// boundaries and literal block bodies cannot carry one for this begin.
fn collect_retries(ast: &LoweredAst, node: NodeId, found: &mut HashSet<NodeId>) {
    match ast.get(node) {
        Node::Definition { .. }
        | Node::ClassDef { .. }
        | Node::ModuleDef { .. }
        | Node::Lambda { .. } => {
            return;
        }
        Node::Statements {
            kind: StatementsKind::Jump(JumpKind::Retry),
            ..
        }
        | Node::Other {
            jump: Some(JumpKind::Retry),
            ..
        } => {
            found.insert(node);
            return;
        }
        Node::Call { receiver, args, .. } => {
            // A call's literal block is a scope nesting boundary. The block's
            // effects on this frame are visible in the call statement's
            // post-scope, but a retry inside it cannot target this begin.
            for child in receiver.iter().copied().chain(args.iter().copied()) {
                collect_retries(ast, child, found);
            }
            return;
        }
        Node::BeginRescue {
            main_body,
            body,
            ensure_body,
            clauses,
            ..
        } if !clauses.is_empty() => {
            // The reference's explicit `Prism::RescueNode` stop: a nested
            // begin's protected body and else/ensure are walked, its rescue
            // clauses are not. The arena keeps the flat body, so reconstruct
            // the non-rescue suffix by exclusion rather than walking `body`.
            for &child in main_body.iter().chain(ensure_body.iter()) {
                collect_retries(ast, child, found);
            }
            let mut covered: HashSet<NodeId> = main_body.iter().copied().collect();
            covered.extend(ensure_body.iter().copied());
            for clause in clauses {
                covered.extend(clause.exceptions.iter().copied());
                covered.extend(clause.body.iter().copied());
            }
            for child in body
                .iter()
                .copied()
                .filter(|child| !covered.contains(child))
            {
                collect_retries(ast, child, found);
            }
            return;
        }
        Node::Statements {
            kind: StatementsKind::Recovered,
            body,
            ..
        } if ast.is_rescue_modifier(node) => {
            // In `expr rescue fallback`, a retry in `expr` retries the
            // enclosing begin; one in `fallback` retries the modifier's own
            // expression (Ruby 4.0.5), never the outer begin.
            for &child in body {
                if !ast.in_rescue_modifier_fallback(ast.get(child).span()) {
                    collect_retries(ast, child, found);
                }
            }
            return;
        }
        _ => {}
    }
    for child in children_of(ast.get(node)) {
        collect_retries(ast, child, found);
    }
}

/// `walk_primary_frame` (statement_evaluator.rb:3190). Nodes in blocks and
/// lambdas are outside the primary frame (their locals can shadow), while
/// their writes still count: a block may rebind an outer local. Defs and
/// class/module bodies run nothing here.
pub(crate) fn walk_primary_frame(
    ast: &LoweredAst,
    node: NodeId,
    in_frame: bool,
    frame: &mut HashSet<NodeId>,
    writes: &mut HashSet<String>,
) {
    match ast.get(node) {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => return,
        _ => {}
    }
    let node_in_frame = in_frame && !matches!(ast.get(node), Node::Lambda { .. });
    if node_in_frame {
        frame.insert(node);
    }
    collect_retry_write_name(ast.get(node), writes);

    match ast.get(node) {
        Node::Call {
            receiver,
            args,
            block_body,
            ..
        } => {
            for child in receiver.iter().copied().chain(args.iter().copied()) {
                walk_primary_frame(ast, child, node_in_frame, frame, writes);
            }
            for &child in block_body {
                walk_primary_frame(ast, child, false, frame, writes);
            }
        }
        Node::Lambda { body, .. } => {
            for &child in body {
                walk_primary_frame(ast, child, false, frame, writes);
            }
        }
        shaped => {
            for child in children_of(shaped) {
                walk_primary_frame(ast, child, node_in_frame, frame, writes);
            }
        }
    }
}

fn collect_retry_write_name(node: &Node, writes: &mut HashSet<String>) {
    let mut insert = |name: &str| {
        if retry_kind_name(name) {
            writes.insert(name.to_string());
        }
    };
    match node {
        Node::LocalVariableWrite { name, .. }
        | Node::LocalVariableOpWrite { name, .. }
        | Node::InstanceVariableWrite { name, .. } => insert(name),
        Node::MultiWrite { targets, .. } => {
            let mut bound = Vec::new();
            targets.collect_bound_names(&mut bound);
            for (name, _) in bound {
                insert(&name);
            }
        }
        Node::UnmodeledWrite {
            names, ivar_write, ..
        } => {
            for name in names {
                insert(name);
            }
            if let Some(write) = ivar_write {
                insert(&write.name);
            }
        }
        Node::Loop { index, .. } => {
            for (name, _) in index {
                insert(name);
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if let Some(name) = &clause.bound_name {
                    insert(name);
                }
                if let rigor_parse::RescueReference::Ivar(name) = &clause.reference {
                    insert(name);
                }
            }
        }
        _ => {}
    }
}

/// The reference's `RETRY_KIND_TABLES`: retry widening carries locals and
/// instance variables only. Names in the port already carry their sigils;
/// class variables/globals are therefore excluded by their prefix.
pub(crate) fn retry_kind_name(name: &str) -> bool {
    !name.starts_with('$') && !name.starts_with("@@") && !name.contains('\u{1f}')
}

/// The `ClauseWidening::Writes` census: every write, and the names written
/// more than once. Only locals and instance variables participate.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClauseWrites {
    pub(crate) names: HashSet<String>,
    pub(crate) repeated: HashSet<String>,
    counts: HashMap<String, usize>,
}

impl ClauseWrites {
    pub(crate) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// `ClauseWidening.writes` over lowered statement lists. Nested defs and
/// class/module bodies are scope boundaries; blocks are not, because a block
/// may rebind an outer local.
impl ClauseWrites {
    /// One extra write of `name` the lowered tree does not carry as a node —
    /// a rescue clause's `=>` reference target, which the reference census
    /// sees because Prism's RescueNode holds the target node.
    pub(crate) fn count_write(&mut self, name: &str) {
        self.names.insert(name.to_string());
        *self.counts.entry(name.to_string()).or_insert(0) += 1;
    }

    /// Recompute the repeated-write set after [`Self::count_write`] additions.
    pub(crate) fn finish(&mut self) {
        self.repeated = self
            .counts
            .iter()
            .filter_map(|(name, count)| (*count > 1).then_some(name.clone()))
            .collect();
    }
}

pub(crate) fn clause_writes(ast: &LoweredAst, sources: &[NodeId]) -> ClauseWrites {
    let mut writes = ClauseWrites::default();
    for &source in sources {
        count_clause_writes(ast, source, &mut writes);
    }
    writes.finish();
    writes
}

fn count_clause_writes(ast: &LoweredAst, node: NodeId, writes: &mut ClauseWrites) {
    if matches!(
        ast.get(node),
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }
    ) {
        return;
    }
    let mut mark = |name: &str| {
        if name.starts_with("@@") || name.starts_with('$') {
            return;
        }
        *writes.counts.entry(name.to_string()).or_insert(0) += 1;
        writes.names.insert(name.to_string());
    };
    match ast.get(node) {
        Node::LocalVariableWrite { name, .. }
        | Node::LocalVariableOpWrite { name, .. }
        | Node::InstanceVariableWrite { name, .. } => mark(name),
        Node::MultiWrite { targets, .. } => {
            let mut bound = Vec::new();
            targets.collect_bound_names(&mut bound);
            for (name, _) in bound {
                mark(&name);
            }
        }
        Node::UnmodeledWrite {
            names, ivar_write, ..
        } => {
            for name in names {
                mark(name);
            }
            if let Some(write) = ivar_write {
                mark(&write.name);
            }
        }
        Node::Loop { index, .. } => {
            for (name, _) in index {
                mark(name);
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if let Some(name) = &clause.bound_name {
                    mark(name);
                }
                if let rigor_parse::RescueReference::Ivar(name) = &clause.reference {
                    mark(name);
                }
            }
        }
        _ => {}
    }
    for child in children_of(ast.get(node)) {
        count_clause_writes(ast, child, writes);
    }
}

/// `ClauseWidening.widen`: rebind to `Dynamic[top]` every entry-bound local
/// or ivar the clause mentions, plus every name the source clauses write
/// more than once. Returns `None` when no binding changes.
pub(crate) fn widen_clause_entry(
    ast: &LoweredAst,
    scope: &Scope,
    writes: Option<&ClauseWrites>,
    clause: &[NodeId],
    interner: &mut Interner,
) -> Option<Scope> {
    let writes = writes?;
    if writes.is_empty() {
        return None;
    }
    let names = widened_clause_names(ast, writes, clause);

    let untyped = interner.untyped();
    let mut out = scope.clone();
    let mut changed = false;
    for name in names {
        if name.starts_with('@') && !name.starts_with("@@") {
            if let Some(current) = out.ivar(&name) {
                if !is_untyped(interner, current) {
                    out = out.with_ivar(&name, untyped).without_ivar_guard(&name);
                    changed = true;
                }
            }
        } else if !name.starts_with('$') && !name.starts_with("@@") {
            if let Some(current) = out.local(&name) {
                if !is_untyped(interner, current) {
                    out = out.with_local(&name, untyped);
                    changed = true;
                }
            }
        }
    }
    changed.then_some(out)
}

/// The names `ClauseWidening.widen` picks for `clause` against `writes`:
/// every repeated write plus every name the clause mentions.
pub(crate) fn widened_clause_names(
    ast: &LoweredAst,
    writes: &ClauseWrites,
    clause: &[NodeId],
) -> HashSet<String> {
    let mut names = writes.repeated.clone();
    for &node in clause {
        collect_mentions(ast, node, &writes.names, &mut names);
    }
    names
}

fn collect_mentions(
    ast: &LoweredAst,
    node: NodeId,
    among: &HashSet<String>,
    found: &mut HashSet<String>,
) {
    if matches!(
        ast.get(node),
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }
    ) {
        return;
    }
    let mut mention = |name: &str| {
        if among.contains(name) {
            found.insert(name.to_string());
        }
    };
    match ast.get(node) {
        Node::LocalVariableRead { name, .. } => mention(name),
        Node::VariableRead { name, .. } if name.starts_with('@') && !name.starts_with("@@") => {
            mention(name);
        }
        Node::LocalVariableWrite { name, .. }
        | Node::LocalVariableOpWrite { name, .. }
        | Node::InstanceVariableWrite { name, .. } => mention(name),
        Node::MultiWrite { targets, .. } => {
            let mut bound = Vec::new();
            targets.collect_bound_names(&mut bound);
            for (name, _) in bound {
                mention(&name);
            }
        }
        Node::UnmodeledWrite {
            names, ivar_write, ..
        } => {
            for name in names {
                mention(name);
            }
            if let Some(write) = ivar_write {
                mention(&write.name);
            }
        }
        Node::Loop { index, .. } => {
            for (name, _) in index {
                mention(name);
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if let Some(name) = &clause.bound_name {
                    mention(name);
                }
                if let rigor_parse::RescueReference::Ivar(name) = &clause.reference {
                    mention(name);
                }
            }
        }
        _ => {}
    }
    for child in children_of(ast.get(node)) {
        collect_mentions(ast, child, among, found);
    }
}

pub(crate) fn is_untyped(interner: &Interner, ty: TypeId) -> bool {
    match interner.get(ty) {
        Type::Dynamic(facet) => *facet == interner.top(),
        _ => false,
    }
}

/// `ErrorInfo.restore`: after a begin/rescue or modifier exits, `$!` and
/// `$@` are exactly what the construct's entry scope bound (possibly absent).
pub(crate) fn restore_error_info(scope: &Scope, entry: &Scope) -> Scope {
    if scope.global("$!") == entry.global("$!") && scope.global("$@") == entry.global("$@") {
        return scope.clone();
    }
    let mut out = scope.forget_error_info();
    for name in ["$!", "$@"] {
        if let Some(ty) = entry.global(name) {
            out = out.with_global(name, ty);
        }
    }
    out
}

/// Conservative lowered-AST analogue of `GuardRebinding.may_rebind?`. The
/// full callee-ownership lattice is outside S9; any call is treated as
/// potentially foreign here. That only drops guard precision at a rescue
/// entry — never invents a narrower fact.
pub(crate) fn may_rebind_guards(ast: &LoweredAst, body: &[NodeId]) -> bool {
    fn scan(ast: &LoweredAst, node: NodeId) -> bool {
        match ast.get(node) {
            Node::Definition { .. } | Node::Lambda { .. } => return false,
            Node::Call { .. }
            | Node::ConstantWrite { .. }
            | Node::VariableWrite { .. }
            | Node::InstanceVariableWrite { .. }
            | Node::UnmodeledWrite { .. } => return true,
            _ => {}
        }
        children_of(ast.get(node))
            .into_iter()
            .any(|child| scan(ast, child))
    }
    body.iter().any(|&stmt| scan(ast, stmt))
}
