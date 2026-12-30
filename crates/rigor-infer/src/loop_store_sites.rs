//! `reference/rigor/lib/rigor/inference/loop_store_sites.rb` (`LoopStoreSites`).
//!
//! Issue #3337 / #1457 — the scope a `while` / `until` loop's content join
//! types each store's arguments in. The join's own scope, `post_loop`, reads a
//! local the loop rebinds at its continuation binding: the join of the
//! pre-loop binding and the body's EXIT binding. A local first assigned in the
//! body carries the `nil` its zero-iteration seed gives it, though the store
//! never ran on that path, and a local rebound after the store carries a value
//! the store never held.
//!
//! `Evaluator#evaluate` leaves the scope it enters each store site with in a
//! `Pass`'s table while the loop's rebind fixpoint runs, and
//! [`Sites::argument_scopes`] overlays each rebound local's binding there on
//! `post_loop`. No body pass is added.
//!
//! The binding at the store REPLACES the continuation binding only where
//! every execution of the store is known to follow an assignment of the local
//! in the same iteration ([`Sites::assigned`]). Everywhere else it is JOINED
//! with the continuation binding, so the answer holds every class the
//! continuation binding holds.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rigor_parse::ast::{RefineOnlyKind, RefineOnlyScope};
use rigor_parse::{LoweredAst, LoopKind, Node, NodeId, Span};
use rigor_types::TypeId;

use crate::Scope;

/// One store site's identity. A lowered AST node keeps its [`NodeId`]; an
/// index target a multi-assign, `for` or `rescue` lowers as a table entry (no
/// arena node) is keyed by its span and receiver name. The reference keys
/// both by Prism node identity; the span key can never be reached by the
/// evaluator's entry recording, exactly as the reference's `IndexTargetNode`
/// never enters `StatementEvaluator#evaluate` as a statement node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SiteId {
    Node(NodeId),
    Span(Span, String),
}

/// A body's stores. `stores` is `(name, [site, ...])` for every content
/// mutation whose receiver is a local, which the join reads. `assigned` is
/// `site => [name, ...]` for the sites the overlay may type: the locals each
/// one is reached with freshly assigned (`LoopStoreSites.assigned_before`). A
/// site that is not a key keeps the join's own scope (`overlaid?`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Sites {
    pub(crate) stores: Vec<(String, Vec<SiteId>)>,
    pub(crate) assigned: HashMap<SiteId, Vec<String>>,
}

impl Sites {
    pub(crate) fn has_assigned(&self) -> bool {
        !self.assigned.is_empty()
    }

    fn push_store(&mut self, name: String, site: SiteId) {
        if let Some((_, sites)) = self.stores.iter_mut().find(|(n, _)| *n == name) {
            sites.push(site);
        } else {
            self.stores.push((name, vec![site]));
        }
    }
}


/// The shared identity-keyed table of each overlaid store site's scope. A
/// loop nested in another loop's body shares the outer table: every site the
/// inner loop overlays is one the outer loop overlays too, and the outer join
/// reads what the inner loop leaves there.
pub(crate) type SiteTable = Rc<RefCell<HashMap<SiteId, Option<Scope>>>>;

/// What the rebind fixpoint's passes leave: `scopes`, the identity-keyed
/// table of each overlaid store site's scope, and `entry`, a copy of the
/// assumption the last pass ran from.
pub(crate) struct Pass {
    assigned: Vec<SiteId>,
    pub(crate) scopes: SiteTable,
    pub(crate) entry: HashMap<String, TypeId>,
}

impl Pass {
    /// `shared` is an enclosing loop's table, or `None`.
    pub(crate) fn new(sites: &Sites, shared: Option<&SiteTable>) -> Self {
        let scopes = match shared {
            Some(table) => table.clone(),
            None => Rc::new(RefCell::new(HashMap::new())),
        };
        Self {
            assigned: sites.assigned.keys().cloned().collect(),
            scopes,
            entry: HashMap::new(),
        }
    }

    /// Starts a fixpoint pass from `bindings`: a site the pass does not
    /// reach has no scope afterwards.
    pub(crate) fn start(&mut self, bindings: &HashMap<String, TypeId>) {
        self.entry = bindings.clone();
        let mut table = self.scopes.borrow_mut();
        for site in &self.assigned {
            table.insert(site.clone(), None);
        }
    }
}

/// `LoopStoreSites::SETTLING_LOOPS`: a nested loop of the seam's own kind,
/// whose rebind fixpoint settles the locals it rebinds. A `for` body has no
/// rebind fixpoint.
fn is_settling_loop(ast: &LoweredAst, id: NodeId) -> bool {
    matches!(
        ast.get(id),
        Node::Loop {
            kind: LoopKind::While { .. } | LoopKind::Until { .. },
            ..
        }
    )
}

/// A construct `JumpTargets.boundary?` names: a nested block, lambda, def,
/// loop, or class body. A block or lambda runs at another time than the
/// statement walk reaches it, or more often; a method, class or module body
/// has locals of its own.
fn is_boundary(ast: &LoweredAst, anc: &Anc<'_>) -> bool {
    match anc {
        Anc::Block => true,
        Anc::Node(id) => matches!(
            ast.get(*id),
            Node::Definition { .. }
                | Node::ClassDef { .. }
                | Node::ModuleDef { .. }
                | Node::Lambda { .. }
                | Node::Loop { .. }
        ),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
enum Anc<'a> {
    Node(NodeId),
    List(&'a [NodeId]),
    Block,
    RescueClause,
    EnsureClause,
    RescueModifier,
}

fn is_clause_ancestor(anc: &Anc<'_>) -> bool {
    matches!(
        anc,
        Anc::RescueClause | Anc::EnsureClause | Anc::RescueModifier
    )
}

/// True when a store under `ancestors` (the loop body first) runs when the
/// statement walk reaches it, once per iteration of the loops it is nested
/// in, and from the scope that walk holds on every path.
fn overlaid(ast: &LoweredAst, ancestors: &[Anc<'_>]) -> bool {
    !ancestors.iter().any(|ancestor| {
        is_clause_ancestor(ancestor)
            || (is_boundary(ast, ancestor) && !matches!(ancestor, Anc::Node(id) if is_settling_loop(ast, *id)))
    })
}

/// True when a store under `ancestors` is in a `begin` with a rescue or
/// `ensure` clause. Its body runs again on `retry`, after its own later
/// statements, so no assignment is one the store is known to follow.
fn guarded(ast: &LoweredAst, ancestors: &[Anc<'_>]) -> bool {
    ancestors.iter().any(|ancestor| match ancestor {
        Anc::Node(id) => matches!(
            ast.get(*id),
            Node::BeginRescue {
                clauses,
                ensure_body,
                ..
            } if !clauses.is_empty() || !ensure_body.is_empty()
        ),
        _ => false,
    })
}

/// The locals every execution of `site` follows an assignment of, in the same
/// iteration: those a plain `name = value` statement assigns earlier in a
/// statement list on the way down to the site. A conditional write, a
/// multiple assignment and a write nested in an expression do not count.
fn assigned_before(ast: &LoweredAst, site: &SiteId, ancestors: &[Anc<'_>]) -> Vec<String> {
    if guarded(ast, ancestors) {
        return Vec::new();
    }
    let mut names = Vec::new();
    for (depth, ancestor) in ancestors.iter().enumerate() {
        let Anc::List(body) = ancestor else {
            continue;
        };
        let on_path = ancestors.get(depth + 1).and_then(|a| match a {
            Anc::Node(id) => Some(*id),
            _ => None,
        });
        for &statement in *body {
            let stop = match (&on_path, site) {
                (Some(id), _) => statement == *id,
                (None, SiteId::Node(id)) => statement == *id,
                (None, SiteId::Span(..)) => false,
            };
            if stop {
                break;
            }
            if let Node::LocalVariableWrite { name, .. } = ast.get(statement) {
                names.push(name.clone());
            }
        }
    }
    names
}

/// `content_mutation_target(node) { |_r| true }` on the lowered arena: a
/// content-mutator call or an index-write node whose receiver is a bare local
/// read.
fn content_mutation_target(ast: &LoweredAst, node: &Node) -> Option<String> {
    let receiver = match node {
        Node::Call {
            receiver: Some(receiver),
            method,
            ..
        } if crate::is_content_mutator(method) => *receiver,
        Node::IndexWrite {
            receiver: Some(receiver),
            ..
        } => *receiver,
        _ => return None,
    };
    match ast.get(receiver) {
        Node::LocalVariableRead { name, .. } => Some(name.clone()),
        _ => None,
    }
}

fn record_site(
    ast: &LoweredAst,
    sites: &mut Sites,
    name: String,
    site: SiteId,
    ancestors: &[Anc<'_>],
) {
    sites.push_store(name, site.clone());
    if overlaid(ast, ancestors) {
        let names = assigned_before(ast, &site, ancestors);
        sites.assigned.insert(site, names);
    }
}

/// The [`Sites`] of a loop body: every content mutation whose receiver is a
/// local, which the loop content join reads.
pub(crate) fn scan(ast: &LoweredAst, statements: &[NodeId]) -> Sites {
    let mut sites = Sites::default();
    let mut ancestors: Vec<Anc<'_>> = Vec::new();
    visit_list(ast, statements, &mut ancestors, &mut sites);
    sites
}

fn visit_list<'a>(
    ast: &'a LoweredAst,
    body: &'a [NodeId],
    ancestors: &mut Vec<Anc<'a>>,
    sites: &mut Sites,
) {
    ancestors.push(Anc::List(body));
    for &stmt in body {
        visit_node(ast, stmt, ancestors, sites);
    }
    ancestors.pop();
}

fn visit_expr<'a>(
    ast: &'a LoweredAst,
    node: NodeId,
    ancestors: &mut Vec<Anc<'a>>,
    sites: &mut Sites,
) {
    visit_node(ast, node, ancestors, sites);
}

fn visit_node<'a>(
    ast: &'a LoweredAst,
    id: NodeId,
    ancestors: &mut Vec<Anc<'a>>,
    sites: &mut Sites,
) {
    let shaped = ast.get(id);
    if let Some(name) = content_mutation_target(ast, shaped) {
        record_site(ast, sites, name, SiteId::Node(id), ancestors);
    }

    // Synthetic index targets a multi-assign, `for` or `rescue` lowers as a
    // table entry rather than an arena node. The reference's IndexTargetNode
    // is a child of the construct, so its ancestors include the construct.
    match shaped {
        Node::MultiWrite { targets, .. } => {
            let index_writes = targets.index_writes();
            if !index_writes.is_empty() {
                ancestors.push(Anc::Node(id));
                for (name, span, _) in index_writes {
                    record_site(
                        ast,
                        sites,
                        name.clone(),
                        SiteId::Span(span, name),
                        ancestors,
                    );
                }
                ancestors.pop();
            }
        }
        Node::Loop {
            index_writes,
            kind: LoopKind::For,
            ..
        } => {
            if !index_writes.is_empty() {
                ancestors.push(Anc::Node(id));
                for (name, span, _) in index_writes {
                    record_site(
                        ast,
                        sites,
                        name.clone(),
                        SiteId::Span(*span, name.clone()),
                        ancestors,
                    );
                }
                ancestors.pop();
            }
        }
        _ => {}
    }

    match shaped {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            let rescue_modifier = matches!(shaped, Node::Statements { .. })
                && ast.is_rescue_modifier(id);
            ancestors.push(Anc::Node(id));
            if rescue_modifier {
                ancestors.push(Anc::RescueModifier);
            }
            visit_list(ast, body, ancestors, sites);
            if rescue_modifier {
                ancestors.pop();
            }
            ancestors.pop();
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => {
            ancestors.push(Anc::Node(id));
            visit_expr(ast, *value, ancestors, sites);
            ancestors.pop();
        }
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => {
            ancestors.push(Anc::Node(id));
            visit_expr(ast, write.value, ancestors, sites);
            ancestors.pop();
        }
        Node::MultiWrite {
            value,
            target_exprs,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            visit_expr(ast, *value, ancestors, sites);
            for &expr in target_exprs {
                visit_expr(ast, expr, ancestors, sites);
            }
            ancestors.pop();
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            for child in receiver.iter().copied().chain(indices.iter().copied()) {
                visit_expr(ast, child, ancestors, sites);
            }
            visit_expr(ast, *value, ancestors, sites);
            ancestors.pop();
        }
        Node::AttrWrite {
            receiver, value, ..
        } => {
            ancestors.push(Anc::Node(id));
            if let Some(receiver) = receiver {
                visit_expr(ast, *receiver, ancestors, sites);
            }
            visit_expr(ast, *value, ancestors, sites);
            ancestors.pop();
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            ancestors.push(Anc::Node(id));
            for &part in parts {
                visit_expr(ast, part, ancestors, sites);
            }
            ancestors.pop();
        }
        Node::Call {
            receiver,
            args,
            block_param_defaults,
            block_body,
            block_span,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            if let Some(receiver) = receiver {
                visit_expr(ast, *receiver, ancestors, sites);
            }
            for &arg in args {
                visit_expr(ast, arg, ancestors, sites);
            }
            if block_span.is_some() {
                ancestors.push(Anc::Block);
            }
            for &default in block_param_defaults {
                visit_expr(ast, default, ancestors, sites);
            }
            if block_span.is_some() {
                visit_list(ast, block_body, ancestors, sites);
                ancestors.pop();
            } else {
                for &expr in block_body {
                    visit_expr(ast, expr, ancestors, sites);
                }
            }
            ancestors.pop();
        }
        Node::Definition {
            singleton_operand,
            receiver_expr,
            param_defaults,
            body,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            if let Some(receiver) = receiver_expr {
                visit_expr(ast, *receiver, ancestors, sites);
            }
            if let Some(operand) = singleton_operand {
                visit_expr(ast, *operand, ancestors, sites);
            }
            for &default in param_defaults {
                visit_expr(ast, default, ancestors, sites);
            }
            visit_list(ast, body, ancestors, sites);
            ancestors.pop();
        }
        Node::ClassDef {
            superclass_expr,
            body,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            if let Some(expr) = superclass_expr {
                visit_expr(ast, *expr, ancestors, sites);
            }
            visit_list(ast, body, ancestors, sites);
            ancestors.pop();
        }
        Node::ModuleDef { body, .. } => {
            ancestors.push(Anc::Node(id));
            visit_list(ast, body, ancestors, sites);
            ancestors.pop();
        }
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            visit_expr(ast, *predicate, ancestors, sites);
            visit_list(ast, then_body, ancestors, sites);
            visit_list(ast, else_body, ancestors, sites);
            ancestors.pop();
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            if let Some(predicate) = predicate {
                visit_expr(ast, *predicate, ancestors, sites);
            }
            for &branch in branches {
                visit_expr(ast, branch, ancestors, sites);
            }
            visit_list(ast, else_body, ancestors, sites);
            ancestors.pop();
        }
        Node::When {
            conditions, body, ..
        } => {
            ancestors.push(Anc::Node(id));
            for &condition in conditions {
                visit_expr(ast, condition, ancestors, sites);
            }
            visit_list(ast, body, ancestors, sites);
            ancestors.pop();
        }
        Node::Loop {
            predicate, body, ..
        } => {
            ancestors.push(Anc::Node(id));
            if let Some(predicate) = predicate {
                visit_expr(ast, *predicate, ancestors, sites);
            }
            visit_list(ast, body, ancestors, sites);
            ancestors.pop();
        }
        Node::BeginRescue {
            body,
            main_body,
            ensure_body,
            has_else: _,
            clauses,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            visit_list(ast, main_body, ancestors, sites);
            let clause_len: usize = clauses
                .iter()
                .map(|clause| clause.exceptions.len() + clause.body.len())
                .sum();
            let else_start = main_body.len() + clause_len;
            let else_end = body.len().saturating_sub(ensure_body.len());
            for clause in clauses {
                ancestors.push(Anc::RescueClause);
                for (name, span, _) in &clause.index_writes {
                    record_site(
                        ast,
                        sites,
                        name.clone(),
                        SiteId::Span(*span, name.clone()),
                        ancestors,
                    );
                }
                for &exception in &clause.exceptions {
                    visit_expr(ast, exception, ancestors, sites);
                }
                visit_list(ast, &clause.body, ancestors, sites);
                ancestors.pop();
            }
            if else_start < else_end && else_end <= body.len() {
                visit_list(ast, &body[else_start..else_end], ancestors, sites);
            }
            if !ensure_body.is_empty() {
                ancestors.push(Anc::EnsureClause);
                visit_list(ast, ensure_body, ancestors, sites);
                ancestors.pop();
            }
            ancestors.pop();
        }
        Node::Lambda {
            body,
            param_defaults,
            ..
        } => {
            ancestors.push(Anc::Node(id));
            for &default in param_defaults {
                visit_expr(ast, default, ancestors, sites);
            }
            visit_list(ast, body, ancestors, sites);
            ancestors.pop();
        }
        shaped => {
            let children = node_children(shaped);
            if !children.is_empty() {
                ancestors.push(Anc::Node(id));
                for child in children {
                    visit_expr(ast, child, ancestors, sites);
                }
                ancestors.pop();
            }
        }
    }
}

/// `Source::NodeWalker`'s child traversal over the lowered arena: every
/// child-bearing field Prism's `compact_child_nodes` exposes, including the
/// parameter defaults and class/singleton headers `evaluator::children_of`
/// omits. `scan` keeps its structured ancestor walk; the flat walkers
/// (`closure_written`, `lookup_mutated_methods`, `local_rewrites`) use this.
fn node_children(node: &Node) -> Vec<NodeId> {
    let mut out = Vec::new();
    match node {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            out.extend(body.iter().copied());
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => out.push(*value),
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => out.push(write.value),
        Node::MultiWrite {
            value,
            target_exprs,
            ..
        } => {
            out.push(*value);
            out.extend(target_exprs.iter().copied());
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            if let Some(receiver) = receiver {
                out.push(*receiver);
            }
            out.extend(indices.iter().copied());
            out.push(*value);
        }
        Node::AttrWrite {
            receiver, value, ..
        } => {
            if let Some(receiver) = receiver {
                out.push(*receiver);
            }
            out.push(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            out.extend(parts.iter().copied());
        }
        Node::Call {
            receiver,
            args,
            block_param_defaults,
            block_body,
            ..
        } => {
            if let Some(receiver) = receiver {
                out.push(*receiver);
            }
            out.extend(args.iter().copied());
            out.extend(block_param_defaults.iter().copied());
            out.extend(block_body.iter().copied());
        }
        Node::Definition {
            singleton_operand,
            receiver_expr,
            param_defaults,
            body,
            ..
        } => {
            if let Some(receiver) = receiver_expr {
                out.push(*receiver);
            }
            if let Some(operand) = singleton_operand {
                out.push(*operand);
            }
            out.extend(param_defaults.iter().copied());
            out.extend(body.iter().copied());
        }
        Node::ClassDef {
            superclass_expr,
            body,
            ..
        } => {
            if let Some(expr) = superclass_expr {
                out.push(*expr);
            }
            out.extend(body.iter().copied());
        }
        Node::ModuleDef { body, .. } => out.extend(body.iter().copied()),
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            out.push(*predicate);
            out.extend(then_body.iter().copied());
            out.extend(else_body.iter().copied());
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            if let Some(predicate) = predicate {
                out.push(*predicate);
            }
            out.extend(branches.iter().copied());
            out.extend(else_body.iter().copied());
        }
        Node::When {
            conditions, body, ..
        } => {
            out.extend(conditions.iter().copied());
            out.extend(body.iter().copied());
        }
        Node::Loop {
            predicate, body, ..
        } => {
            if let Some(predicate) = predicate {
                out.push(*predicate);
            }
            out.extend(body.iter().copied());
        }
        Node::BeginRescue { body, .. } => out.extend(body.iter().copied()),
        Node::Lambda {
            param_defaults,
            body,
            ..
        } => {
            out.extend(param_defaults.iter().copied());
            out.extend(body.iter().copied());
        }
        Node::Logical { left, right, .. } => {
            out.push(*left);
            out.push(*right);
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            out.extend(elements.iter().copied());
        }
        Node::Range { left, right, .. } => {
            if let Some(left) = left {
                out.push(*left);
            }
            if let Some(right) = right {
                out.push(*right);
            }
        }
        Node::Return { values, .. } => out.extend(values.iter().copied()),
        Node::Alias {
            new_name, old_name, ..
        } => {
            out.push(*new_name);
            out.push(*old_name);
        }
        Node::RefineOnly { kind, .. } => match kind {
            RefineOnlyKind::InterpolatedString { parts } => out.extend(parts.iter().copied()),
            RefineOnlyKind::Children { body } => out.extend(body.iter().copied()),
            RefineOnlyKind::Hash { elements, .. } => out.extend(elements.iter().copied()),
            RefineOnlyKind::Call {
                receiver,
                args,
                block_param_defaults,
                block_body,
                ..
            } => {
                if let Some(receiver) = receiver {
                    out.push(*receiver);
                }
                out.extend(args.iter().copied());
                out.extend(block_param_defaults.iter().copied());
                out.extend(block_body.iter().copied());
            }
            RefineOnlyKind::Scope {
                operand,
                body,
                param_defaults,
                ..
            } => {
                if let Some(operand) = operand {
                    out.push(*operand);
                }
                out.extend(param_defaults.iter().copied());
                out.extend(body.iter().copied());
            }
            RefineOnlyKind::LocalWrite { value, .. } => {
                if let Some(value) = value {
                    out.push(*value);
                }
            }
            RefineOnlyKind::Symbol { .. }
            | RefineOnlyKind::StringLit { .. }
            | RefineOnlyKind::Constant { .. }
            | RefineOnlyKind::SelfExpr
            | RefineOnlyKind::Other => {}
        },
        _ => {}
    }
    out
}

/// The locals a block or lambda writes anywhere in the frame `scope` runs in
/// — a method body with its parameters, or a class, module or file body:
/// every local write whose `depth` is positive, which is one that reaches a
/// variable of an enclosing scope. Such a closure may run between an
/// assignment and a store that follows it, and the walk does not model the
/// write at the call, so no assignment of such a local is one a store is
/// known to follow. `None` when the frame carries no frame, or when the frame
/// holds a call that can write any local by name.
pub(crate) fn closure_written<'a>(
    ast: &'a LoweredAst,
    frame_body: &'a [NodeId],
    frame_parameters: &'a [NodeId],
) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    let mut scopes: Vec<&'a [String]> = Vec::new();
    for &stmt in frame_body {
        visit_closure_write_node(ast, stmt, &mut scopes, &mut names)?;
    }
    if !frame_parameters.is_empty() {
        let mut scopes: Vec<&'a [String]> = Vec::new();
        for &param in frame_parameters {
            visit_closure_write_node(ast, param, &mut scopes, &mut names)?;
        }
    }
    Some(names)
}

fn reflective_write(node: &Node) -> bool {
    let method = match node {
        Node::Call { method, .. } => method.as_str(),
        Node::RefineOnly {
            kind: RefineOnlyKind::Call { method, .. },
            ..
        } => method.as_str(),
        _ => return false,
    };
    matches!(method, "binding" | "eval" | "local_variable_set")
        || matches!(method, "instance_eval" | "class_eval" | "module_eval")
}

fn record_closure_name(scopes: &[&[String]], names: &mut Vec<String>, name: &str) {
    let Some(top) = scopes.last() else {
        return;
    };
    if !top.iter().any(|n| n == name) && !names.iter().any(|n| n == name) {
        names.push(name.to_string());
    }
}

fn visit_closure_write_node<'a>(
    ast: &'a LoweredAst,
    id: NodeId,
    scopes: &mut Vec<&'a [String]>,
    names: &mut Vec<String>,
) -> Option<()> {
    let shaped = ast.get(id);
    if reflective_write(shaped) {
        return None;
    }
    match shaped {
        Node::Call {
            receiver,
            args,
            block_param_defaults,
            block_body,
            block_span,
            block_locals,
            ..
        } => {
            if let Some(receiver) = receiver {
                visit_closure_write_node(ast, *receiver, scopes, names)?;
            }
            for &arg in args {
                visit_closure_write_node(ast, arg, scopes, names)?;
            }
            if block_span.is_some() {
                scopes.push(block_locals.as_slice());
            }
            for &default in block_param_defaults {
                visit_closure_write_node(ast, default, scopes, names)?;
            }
            for &stmt in block_body {
                visit_closure_write_node(ast, stmt, scopes, names)?;
            }
            if block_span.is_some() {
                scopes.pop();
            }
            return Some(());
        }
        Node::Lambda {
            body,
            param_defaults,
            locals,
            ..
        } => {
            scopes.push(locals.as_slice());
            for &default in param_defaults {
                visit_closure_write_node(ast, default, scopes, names)?;
            }
            for &stmt in body {
                visit_closure_write_node(ast, stmt, scopes, names)?;
            }
            scopes.pop();
            return Some(());
        }
        Node::RefineOnly { kind, .. } => match kind {
            RefineOnlyKind::Call {
                receiver,
                args,
                block_param_defaults,
                block_body,
                block_span,
                block_locals,
                ..
            } => {
                if let Some(receiver) = receiver {
                    visit_closure_write_node(ast, *receiver, scopes, names)?;
                }
                for &arg in args {
                    visit_closure_write_node(ast, arg, scopes, names)?;
                }
                if block_span.is_some() {
                    scopes.push(block_locals.as_slice());
                }
                for &default in block_param_defaults {
                    visit_closure_write_node(ast, default, scopes, names)?;
                }
                for &stmt in block_body {
                    visit_closure_write_node(ast, stmt, scopes, names)?;
                }
                if block_span.is_some() {
                    scopes.pop();
                }
                return Some(());
            }
            RefineOnlyKind::Scope {
                scope,
                operand,
                body,
                param_defaults,
                locals,
            } => {
                if let Some(operand) = operand {
                    visit_closure_write_node(ast, *operand, scopes, names)?;
                }
                let lambda = matches!(scope, RefineOnlyScope::Lambda);
                if lambda {
                    scopes.push(locals.as_slice());
                }
                for &default in param_defaults {
                    visit_closure_write_node(ast, default, scopes, names)?;
                }
                for &stmt in body {
                    visit_closure_write_node(ast, stmt, scopes, names)?;
                }
                if lambda {
                    scopes.pop();
                }
                return Some(());
            }
            RefineOnlyKind::LocalWrite { name, value } => {
                record_closure_name(scopes, names, name);
                if let Some(value) = value {
                    visit_closure_write_node(ast, *value, scopes, names)?;
                }
                return Some(());
            }
            _ => {}
        },
        Node::LocalVariableWrite { name, value, .. }
        | Node::LocalVariableOpWrite { name, value, .. } => {
            record_closure_name(scopes, names, name);
            visit_closure_write_node(ast, *value, scopes, names)?;
            return Some(());
        }
        Node::MultiWrite {
            targets,
            value,
            target_exprs,
            ..
        } => {
            for (name, _) in targets.bound_names() {
                record_closure_name(scopes, names, &name);
            }
            visit_closure_write_node(ast, *value, scopes, names)?;
            for &expr in target_exprs {
                visit_closure_write_node(ast, expr, scopes, names)?;
            }
            return Some(());
        }
        Node::UnmodeledWrite { names: written, .. } => {
            for name in written {
                if !name.starts_with('@') && !name.starts_with('$') {
                    record_closure_name(scopes, names, name);
                }
            }
        }
        Node::Loop { index, .. } => {
            for (name, _) in index {
                record_closure_name(scopes, names, name);
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if let Some(name) = &clause.bound_name {
                    record_closure_name(scopes, names, name);
                }
            }
        }
        _ => {}
    }
    for child in node_children(shaped) {
        visit_closure_write_node(ast, child, scopes, names)?;
    }
    Some(())
}

/// `StatementEvaluator#lookup_mutated_seed`'s loop half: the seed widened
/// through every `HashLookupMutation` call the body makes on `name` at the
/// loop's own scope (not inside a closure that binds the name, and not under
/// a `def`).
pub(crate) fn lookup_mutated_methods(
    ast: &LoweredAst,
    body: &[NodeId],
    name: &str,
) -> Vec<String> {
    fn visit<'a>(
        ast: &'a LoweredAst,
        id: NodeId,
        name: &str,
        bound: &mut Vec<&'a [String]>,
        in_def: bool,
        out: &mut Vec<String>,
    ) {
        let shaped = ast.get(id);
        match shaped {
            Node::Call {
                receiver,
                method,
                args,
                block_param_defaults,
                block_body,
                block_span,
                block_locals,
                ..
            } => {
                if let Some(receiver) = receiver {
                    if !in_def
                        && crate::HASH_LOOKUP_MUTATORS.contains(&method.as_str())
                        && !bound
                            .iter()
                            .any(|scope| scope.iter().any(|n| n == name))
                        && matches!(
                            ast.get(*receiver),
                            Node::LocalVariableRead { name: n, .. } if n == name
                        )
                    {
                        out.push(method.clone());
                    }
                    visit(ast, *receiver, name, bound, in_def, out);
                }
                for &arg in args {
                    visit(ast, arg, name, bound, in_def, out);
                }
                if block_span.is_some() {
                    bound.push(block_locals.as_slice());
                }
                for &default in block_param_defaults {
                    visit(ast, default, name, bound, in_def, out);
                }
                for &stmt in block_body {
                    visit(ast, stmt, name, bound, in_def, out);
                }
                if block_span.is_some() {
                    bound.pop();
                }
                return;
            }
            Node::Lambda {
                body,
                param_defaults,
                locals,
                ..
            } => {
                bound.push(locals.as_slice());
                for &default in param_defaults {
                    visit(ast, default, name, bound, in_def, out);
                }
                for &stmt in body {
                    visit(ast, stmt, name, bound, in_def, out);
                }
                bound.pop();
                return;
            }
            Node::Definition {
                singleton_operand,
                receiver_expr,
                param_defaults,
                body,
                is_singleton_class,
                ..
            } => {
                let inner_def = in_def || !*is_singleton_class;
                if let Some(receiver) = receiver_expr {
                    visit(ast, *receiver, name, bound, inner_def, out);
                }
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, name, bound, in_def, out);
                }
                for &default in param_defaults {
                    visit(ast, default, name, bound, inner_def, out);
                }
                for &stmt in body {
                    visit(ast, stmt, name, bound, inner_def, out);
                }
                return;
            }
            _ => {}
        }
        for child in node_children(shaped) {
            visit(ast, child, name, bound, in_def, out);
        }
    }
    let mut bound = Vec::new();
    let mut out = Vec::new();
    for &stmt in body {
        visit(ast, stmt, name, &mut bound, false, &mut out);
    }
    out
}

/// `StatementEvaluator#local_rewrites(statements) { true }`: the
/// `RewriteMutation` names the body calls on each local.
pub(crate) fn local_rewrites(ast: &LoweredAst, body: &[NodeId]) -> Vec<(String, Vec<String>)> {
    fn visit(ast: &LoweredAst, id: NodeId, out: &mut Vec<(String, Vec<String>)>) {
        let shaped = ast.get(id);
        if let Node::Call {
            receiver: Some(receiver),
            method,
            ..
        } = shaped
            && is_rewriter(method)
            && let Node::LocalVariableRead { name, .. } = ast.get(*receiver)
        {
            if let Some((_, methods)) = out.iter_mut().find(|(n, _)| n == name) {
                methods.push(method.clone());
            } else {
                out.push((name.clone(), vec![method.clone()]));
            }
        }
        for child in node_children(shaped) {
            visit(ast, child, out);
        }
    }
    let mut out = Vec::new();
    for &stmt in body {
        visit(ast, stmt, &mut out);
    }
    out
}

fn is_rewriter(method: &str) -> bool {
    matches!(
        method,
        "map!"
            | "collect!"
            | "flatten!"
            | "replace"
            | "transform_keys!"
            | "transform_values!"
            | "fill"
            | "merge!"
            | "update"
    )
}
