//! Port of `Rigor::Inference::RaiseSources` at v0.5.1 (ADR-139 E1/E2,
//! `lib/rigor/inference/raise_sources.rb`, upstream #3806/#3992).
//!
//! A raise source is the body entry, the scope every node of the body's frame
//! is entered with, each statement's post-scope, and the body exit. The frame
//! walk maps each node of the lowered AST to its block view (`RaiseView`):
//! barrier nodes contribute only their header, stored blocks are skipped, and
//! a literal block's body carries the block's declared locals and the chains
//! the outermost enclosing block writes.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::{LoweredAst, MultiTarget, MultiTargets, Node, NodeId, StatementsKind};

use crate::control_flow_edges::{EdgeKind, edges};
use crate::evaluator::children_of;
use crate::flow_writes::MUTATOR_METHODS;
use crate::scope::{ChainReceiverKind, Scope};
use crate::LocalKey as Name;

/// The variable kind of a binding or chain root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BindingField {
    Locals,
    Ivars,
    Cvars,
    Globals,
}

impl BindingField {
    /// The `silent?` variable kind (`:local`, `:ivar`, `:cvar`, `:global`).
    pub(crate) fn var_kind(self) -> VarKind {
        match self {
            Self::Locals => VarKind::Local,
            Self::Ivars => VarKind::Ivar,
            Self::Cvars => VarKind::Cvar,
            Self::Globals => VarKind::Global,
        }
    }
}

/// The variable kind `RaiseSources::Collector#silent?` dispatches on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum VarKind {
    Local,
    Ivar,
    Cvar,
    Global,
}

/// One syntactic chain write a block's view records.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChainWrite {
    Root(ChainReceiverKind, Name),
    Attr(ChainReceiverKind, Name, Name),
    AttrOr(ChainReceiverKind, Name, Name),
    Index(ChainReceiverKind, Name),
    IndexOr(ChainReceiverKind, Name),
}

/// The view of a node inside a block: the names the enclosing blocks declare,
/// and the chains the outermost enclosing block writes.
#[derive(Clone, Debug)]
pub(crate) struct RaiseView {
    pub(crate) locals: HashSet<Name>,
    pub(crate) writes: HashSet<ChainWrite>,
}

impl RaiseView {
    fn has_root(&self, kind: ChainReceiverKind, name: &str) -> bool {
        self.writes
            .contains(&ChainWrite::Root(kind, Name::from(name)))
    }

    fn has_attr(&self, kind: ChainReceiverKind, name: &str, method: &str) -> bool {
        self.writes
            .contains(&ChainWrite::Attr(kind, Name::from(name), Name::from(method)))
    }

    fn has_attr_or(&self, kind: ChainReceiverKind, name: &str, method: &str) -> bool {
        self.writes
            .contains(&ChainWrite::AttrOr(kind, Name::from(name), Name::from(method)))
    }

    fn has_index(&self, kind: ChainReceiverKind, name: &str) -> bool {
        self.writes
            .contains(&ChainWrite::Index(kind, Name::from(name)))
    }

    fn has_index_or(&self, kind: ChainReceiverKind, name: &str) -> bool {
        self.writes
            .contains(&ChainWrite::IndexOr(kind, Name::from(name)))
    }
}

/// The sources one evaluation of a `begin` body records, in order.
#[derive(Debug)]
pub(crate) struct Collector {
    pub(crate) frame: HashMap<NodeId, Option<Rc<RaiseView>>>,
    pub(crate) entry: Scope,
    pub(crate) scopes: Vec<Scope>,
    pub(crate) views: Vec<Option<Rc<RaiseView>>>,
}

impl Collector {
    /// Records `scope` as the source entered at `node` when `node` is in the
    /// frame and the last source is not the identical scope under the identical
    /// view. Returns whether it recorded.
    pub(crate) fn record(&mut self, node: NodeId, scope: &Scope) -> bool {
        let Some(view) = self.frame.get(&node) else {
            return false;
        };
        if let (Some(last), Some(last_view)) = (self.scopes.last(), self.views.last()) {
            let same_view = match (last_view, view.as_ref()) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => false,
            };
            if last.same_object(scope) && same_view {
                return false;
            }
        }
        self.scopes.push(scope.clone());
        self.views.push(view.clone());
        true
    }

    /// Records the body's exit, `scope`, under a nil view.
    pub(crate) fn push(&mut self, scope: &Scope) {
        if let (Some(last), Some(last_view)) = (self.scopes.last(), self.views.last()) {
            if last.same_object(scope) && last_view.is_none() {
                return;
            }
        }
        self.scopes.push(scope.clone());
        self.views.push(None);
    }

    pub(crate) fn sources(&self) -> impl Iterator<Item = (&Scope, Option<&Rc<RaiseView>>)> {
        self.scopes
            .iter()
            .zip(self.views.iter().map(Option::as_ref))
    }

    /// Whether the source `scope` under `view` says nothing of the variable:
    /// a local the enclosing blocks declare, or an instance variable of a
    /// block that runs, or may run, on another `self`.
    pub(crate) fn silent(
        &self,
        kind: VarKind,
        name: &str,
        scope: &Scope,
        view: Option<&Rc<RaiseView>>,
    ) -> bool {
        let Some(view) = view else {
            return false;
        };
        match kind {
            VarKind::Local => view.locals.contains(name),
            VarKind::Ivar => {
                scope.opaque_block_self() || scope.self_type() != self.entry.self_type()
            }
            VarKind::Cvar | VarKind::Global => false,
        }
    }

    /// Whether a source inside a block abstains on a fact keyed on the
    /// receiver `(kind, name)` (and `method` for a chain fact), for `ty`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn abstains(
        &self,
        scope: &Scope,
        view: Option<&Rc<RaiseView>>,
        kind: ChainReceiverKind,
        name: &str,
        method: Option<&str>,
        table: FactTable,
        ty: rigor_types::TypeId,
        typer: Option<&crate::Typer<'_>>,
        interner: &rigor_types::Interner,
    ) -> bool {
        let Some(view) = view else {
            return false;
        };
        let var_kind = match kind {
            ChainReceiverKind::Local => VarKind::Local,
            ChainReceiverKind::Ivar => VarKind::Ivar,
        };
        if self.silent(var_kind, name, scope, Some(view)) {
            return true;
        }
        if view.has_root(kind, name) {
            return false;
        }
        match table {
            FactTable::Chain => {
                let method = method.unwrap_or_default();
                if view.has_attr(kind, name, method) {
                    return false;
                }
                !view.has_attr_or(kind, name, method)
                    || crate::narrowing::narrow_falsey_is_bottom(typer, interner, ty)
            }
            FactTable::Indexed => {
                if view.has_index(kind, name) {
                    return false;
                }
                !view.has_index_or(kind, name)
                    || crate::narrowing::narrow_falsey_is_bottom(typer, interner, ty)
            }
        }
    }
}

/// The fact table a `fact_identical?` query reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FactTable {
    Indexed,
    Chain,
}

/// The node classes `ControlFlowEdges::edges` gives only a `frame` or only a
/// `deferred` edge (derived from the Phase 1.5 node table).
pub(crate) fn is_barrier(node: &Node) -> bool {
    matches!(edges(node), [EdgeKind::Frame] | [EdgeKind::Deferred])
}

/// The part of a barrier node that runs where it is written: a `class`'s
/// superclass, a `class <<`'s object, a `def`'s receiver.
pub(crate) fn header(ast: &LoweredAst, node: NodeId) -> Option<NodeId> {
    match ast.get(node) {
        Node::ClassDef { superclass_expr, .. } => *superclass_expr,
        Node::Definition {
            is_singleton_class,
            singleton_operand,
            receiver_expr,
            ..
        } => {
            if *is_singleton_class {
                *singleton_operand
            } else {
                *receiver_expr
            }
        }
        _ => None,
    }
}

/// The frame of `statements`: every node of the body's own frame and its
/// literal blocks mapped to its view (nil in the body's own frame).
pub(crate) fn frame(
    ast: &LoweredAst,
    statements: &[NodeId],
) -> HashMap<NodeId, Option<Rc<RaiseView>>> {
    let mut map = HashMap::new();
    for &stmt in statements {
        walk(ast, stmt, None, &mut map);
    }
    map
}

/// The frame of a single root node (used by the `.frame` spec's Program row).
pub(crate) fn frame_node(ast: &LoweredAst, node: NodeId) -> HashMap<NodeId, Option<Rc<RaiseView>>> {
    let mut map = HashMap::new();
    if is_barrier_program(ast.get(node)) {
        return map;
    }
    walk(ast, node, None, &mut map);
    map
}

fn is_barrier_program(node: &Node) -> bool {
    matches!(node, Node::Program { .. })
}

fn walk(
    ast: &LoweredAst,
    node: NodeId,
    view: Option<&Rc<RaiseView>>,
    map: &mut HashMap<NodeId, Option<Rc<RaiseView>>>,
) {
    if is_barrier(ast.get(node)) {
        if let Some(run_here) = header(ast, node) {
            walk(ast, run_here, view, map);
        }
        return;
    }
    match ast.get(node) {
        Node::Call {
            receiver,
            args,
            block_body,
            block_span,
            block_locals,
            block_param_defaults,
            ..
        } => {
            map.insert(node, view.cloned());
            if let Some(receiver) = receiver {
                walk(ast, *receiver, view, map);
            }
            for &arg in args {
                walk(ast, arg, view, map);
            }
            if block_span.is_some() {
                if crate::match_rebinding::stores_block(ast, node) {
                    return;
                }
                let writes = match view {
                    Some(view) => view.writes.clone(),
                    None => block_writes(ast, block_param_defaults, block_body),
                };
                let mut locals = match view {
                    Some(view) => view.locals.clone(),
                    None => HashSet::new(),
                };
                locals.extend(block_locals.iter().map(|name| Name::from(name.as_str())));
                let block_view = Rc::new(RaiseView { locals, writes });
                for &default in block_param_defaults {
                    walk(ast, default, Some(&block_view), map);
                }
                for &child in block_body {
                    walk(ast, child, Some(&block_view), map);
                }
            } else {
                // `block_body` here is a `&expr` block-pass operand.
                for &child in block_body {
                    walk(ast, child, view, map);
                }
            }
        }
        shaped => {
            map.insert(node, view.cloned());
            for child in children_of(shaped) {
                walk(ast, child, view, map);
            }
        }
    }
}

/// The chains the block body writes, at any depth short of a barrier or a
/// stored block.
fn block_writes(
    ast: &LoweredAst,
    block_param_defaults: &[NodeId],
    block_body: &[NodeId],
) -> HashSet<ChainWrite> {
    let mut writes = HashSet::new();
    for &node in block_param_defaults.iter().chain(block_body.iter()) {
        collect_block_writes(ast, node, &mut writes);
    }
    writes
}

fn collect_block_writes(ast: &LoweredAst, node: NodeId, writes: &mut HashSet<ChainWrite>) {
    if is_barrier(ast.get(node)) {
        return;
    }
    chain_writes_of(ast, node, writes);
    match ast.get(node) {
        Node::Call {
            receiver,
            args,
            block_body,
            block_span,
            block_param_defaults,
            ..
        } => {
            if let Some(receiver) = receiver {
                collect_block_writes(ast, *receiver, writes);
            }
            for &arg in args {
                collect_block_writes(ast, arg, writes);
            }
            if block_span.is_some() {
                if crate::match_rebinding::stores_block(ast, node) {
                    return;
                }
                for &default in block_param_defaults {
                    collect_block_writes(ast, default, writes);
                }
            }
            for &child in block_body {
                collect_block_writes(ast, child, writes);
            }
        }
        shaped => {
            for child in children_of(shaped) {
                collect_block_writes(ast, child, writes);
            }
        }
    }
}

fn is_attr_writer(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    let Some(last) = name.chars().last() else {
        return false;
    };
    last == '='
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '=')
        && name.matches('=').count() == 1
}

fn stable_root(ast: &LoweredAst, receiver: NodeId) -> Option<(ChainReceiverKind, String)> {
    match ast.get(receiver) {
        Node::LocalVariableRead { name, .. } => Some((ChainReceiverKind::Local, name.clone())),
        Node::VariableRead { name, .. } if name.starts_with('@') && !name.starts_with("@@") => {
            Some((ChainReceiverKind::Ivar, name.clone()))
        }
        _ => None,
    }
}

fn chain_writes_of(ast: &LoweredAst, node: NodeId, out: &mut HashSet<ChainWrite>) {
    match ast.get(node) {
        Node::LocalVariableWrite { name, .. } | Node::LocalVariableOpWrite { name, .. } => {
            out.insert(ChainWrite::Root(
                ChainReceiverKind::Local,
                Name::from(name.as_str()),
            ));
        }
        Node::InstanceVariableWrite { name, .. } => {
            out.insert(ChainWrite::Root(
                ChainReceiverKind::Ivar,
                Name::from(name.as_str()),
            ));
        }
        Node::UnmodeledWrite { names, ivar_write, .. } => {
            for name in names {
                out.insert(ChainWrite::Root(
                    ChainReceiverKind::Local,
                    Name::from(name.as_str()),
                ));
            }
            if let Some(write) = ivar_write {
                out.insert(ChainWrite::Root(
                    ChainReceiverKind::Ivar,
                    Name::from(write.name.as_str()),
                ));
            }
        }
        Node::MultiWrite { targets, .. } => {
            collect_target_writes(targets, out);
        }
        Node::Loop {
            index,
            index_target,
            index_writes,
            ..
        } => {
            for (name, _) in index {
                out.insert(ChainWrite::Root(
                    ChainReceiverKind::Local,
                    Name::from(name.as_str()),
                ));
            }
            if let Some(target) = index_target {
                collect_multi_target_writes(target, out);
            }
            for (name, _, _) in index_writes {
                out.insert(ChainWrite::Index(
                    ChainReceiverKind::Local,
                    Name::from(name.as_str()),
                ));
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if let Some(name) = &clause.bound_name {
                    out.insert(ChainWrite::Root(
                        ChainReceiverKind::Local,
                        Name::from(name.as_str()),
                    ));
                }
                if let rigor_parse::RescueReference::Ivar(name) = &clause.reference {
                    out.insert(ChainWrite::Root(
                        ChainReceiverKind::Ivar,
                        Name::from(name.as_str()),
                    ));
                }
                for (name, _, _) in &clause.index_writes {
                    out.insert(ChainWrite::Index(
                        ChainReceiverKind::Local,
                        Name::from(name.as_str()),
                    ));
                }
            }
        }
        Node::AttrWrite {
            receiver: Some(receiver),
            read_name,
            compound,
            ..
        } => {
            if let Some((kind, root)) = stable_root(ast, *receiver) {
                let write = match compound {
                    rigor_parse::Compound::Or => {
                        ChainWrite::AttrOr(kind, Name::from(root), Name::from(read_name.as_str()))
                    }
                    _ => {
                        ChainWrite::Attr(kind, Name::from(root), Name::from(read_name.as_str()))
                    }
                };
                out.insert(write);
            }
        }
        Node::IndexWrite {
            receiver: Some(receiver),
            compound,
            ..
        } => {
            if let Some((kind, root)) = stable_root(ast, *receiver) {
                let write = match compound {
                    rigor_parse::Compound::Or => {
                        ChainWrite::IndexOr(kind, Name::from(root))
                    }
                    _ => ChainWrite::Index(kind, Name::from(root)),
                };
                out.insert(write);
            }
        }
        Node::Call {
            receiver: Some(receiver),
            method,
            ..
        } => {
            if let Some((kind, root)) = stable_root(ast, *receiver) {
                if method == "[]=" || MUTATOR_METHODS.contains(&method.as_str()) {
                    out.insert(ChainWrite::Index(kind, Name::from(root)));
                } else if is_attr_writer(method) {
                    let reader = method.strip_suffix('=').unwrap_or(method);
                    out.insert(ChainWrite::Attr(
                        kind,
                        Name::from(root),
                        Name::from(reader),
                    ));
                }
            }
        }
        _ => {}
    }
}

fn collect_target_writes(targets: &MultiTargets, out: &mut HashSet<ChainWrite>) {
    for target in &targets.lefts {
        collect_multi_target_writes(target, out);
    }
    if let Some(rest) = targets.rest.as_deref() {
        collect_multi_target_writes(rest, out);
    }
    for target in &targets.rights {
        collect_multi_target_writes(target, out);
    }
}

fn collect_multi_target_writes(target: &MultiTarget, out: &mut HashSet<ChainWrite>) {
    match target {
        MultiTarget::Local { name, .. } => {
            out.insert(ChainWrite::Root(
                ChainReceiverKind::Local,
                Name::from(name.as_str()),
            ));
        }
        MultiTarget::Ivar { name, .. } => {
            out.insert(ChainWrite::Root(
                ChainReceiverKind::Ivar,
                Name::from(name.as_str()),
            ));
        }
        MultiTarget::Nested(nested) => collect_target_writes(nested, out),
        MultiTarget::Index { receivers, .. } => {
            for name in receivers {
                out.insert(ChainWrite::Index(
                    ChainReceiverKind::Local,
                    Name::from(name.as_str()),
                ));
            }
        }
        MultiTarget::CallTarget {
            receiver: Some((name, _)),
            method,
            ..
        } => {
            let reader = method.strip_suffix('=').unwrap_or(method);
            out.insert(ChainWrite::Attr(
                ChainReceiverKind::Local,
                Name::from(name.as_str()),
                Name::from(reader),
            ));
        }
        MultiTarget::Ignored { .. }
        | MultiTarget::ClassVariable { .. }
        | MultiTarget::GlobalVariable { .. }
        | MultiTarget::CallTarget { receiver: None, .. } => {}
    }
}

/// The collector of one `begin` body's raise sources.
pub(crate) fn collector(
    ast: &LoweredAst,
    statements: &[NodeId],
    entry: &Scope,
) -> Collector {
    Collector {
        frame: frame(ast, statements),
        entry: entry.clone(),
        scopes: vec![entry.clone()],
        views: vec![None],
    }
}

/// Every structural child of `node` including block-parameter defaults and
/// barrier headers (used by the content floor's mention census).
pub(crate) fn all_children(ast: &LoweredAst, node: NodeId) -> Vec<NodeId> {
    match ast.get(node) {
        Node::Call {
            receiver,
            args,
            block_body,
            block_param_defaults,
            ..
        } => receiver
            .iter()
            .copied()
            .chain(args.iter().copied())
            .chain(block_param_defaults.iter().copied())
            .chain(block_body.iter().copied())
            .collect(),
        Node::Definition {
            singleton_operand,
            receiver_expr,
            param_defaults,
            body,
            ..
        } => singleton_operand
            .iter()
            .copied()
            .chain(receiver_expr.iter().copied())
            .chain(param_defaults.iter().copied())
            .chain(body.iter().copied())
            .collect(),
        Node::ClassDef {
            superclass_expr,
            body,
            ..
        } => superclass_expr
            .iter()
            .copied()
            .chain(body.iter().copied())
            .collect(),
        shaped => children_of(shaped),
    }
}

/// A single-node body helper for the `Collector` tests.
pub(crate) fn frame_for_statements(
    ast: &LoweredAst,
    statements: &[NodeId],
) -> HashMap<NodeId, Option<Rc<RaiseView>>> {
    frame(ast, statements)
}

/// Keeps the `StatementsKind` import used (the carrier's kind is read by the
/// frame walk's callers, not here).
const _: fn(StatementsKind) = |_| {};

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_parse::{lower, parse};
    use rigor_types::Interner;

    fn ast_of(src: &str) -> LoweredAst {
        lower(&parse(src.as_bytes()))
    }

    fn body_of(ast: &LoweredAst) -> Vec<NodeId> {
        match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => Vec::new(),
        }
    }

    fn nodes_of(ast: &LoweredAst, root: NodeId) -> Vec<NodeId> {
        let mut out = vec![root];
        for child in all_children(ast, root) {
            out.extend(nodes_of(ast, child));
        }
        out
    }

    fn call_named(ast: &LoweredAst, root: NodeId, name: &str) -> NodeId {
        nodes_of(ast, root)
            .into_iter()
            .find(|&id| matches!(ast.get(id), Node::Call { method, .. } if method == name))
            .unwrap_or_else(|| panic!("missing call {name}"))
    }

    #[test]
    fn f1_statement_of_body_frame_has_nil_view() {
        let ast = ast_of("work\n[1].each { |i| y }\n");
        let body = body_of(&ast);
        let map = frame(&ast, &body);
        let work = call_named(&ast, body[0], "work");
        assert!(map.contains_key(&work));
        assert!(map.get(&work).unwrap().is_none());
    }

    #[test]
    fn f2_block_statement_carries_parameters_and_first_assigned_locals() {
        let ast = ast_of("[1].each { |i| z = 1; y }\n");
        let body = body_of(&ast);
        let map = frame(&ast, &body);
        let y = call_named(&ast, body[0], "y");
        let view = map.get(&y).unwrap().as_ref().expect("block view");
        assert!(view.locals.contains("i"));
        assert!(view.locals.contains("z"));
        assert!(!view.locals.contains("y"));
    }

    #[test]
    fn f3_nested_block_carries_both_blocks_names() {
        let ast = ast_of("[1].each { |i| [2].each { |j| y } }\n");
        let body = body_of(&ast);
        let map = frame(&ast, &body);
        let y = call_named(&ast, body[0], "y");
        let view = map.get(&y).unwrap().as_ref().expect("block view");
        assert!(view.locals.contains("i"));
        assert!(view.locals.contains("j"));
    }

    #[test]
    fn f4_barriers_leave_out_body_nodes_but_keep_headers() {
        for (src, label) in [
            ("work\ndef m\n  y\nend\n", "def"),
            ("work\nclass K\n  y\nend\n", "class"),
            ("work\nmodule M\n  y\nend\n", "module"),
            ("work\n-> { y }\n", "lambda"),
        ] {
            let ast = ast_of(src);
            let body = body_of(&ast);
            let map = frame(&ast, &body);
            let work = call_named(&ast, body[0], "work");
            assert!(map.contains_key(&work), "{label}");
            let y = call_named(&ast, body[1], "y");
            assert!(!map.contains_key(&y), "{label} body skipped");
        }
        // Headers run where they are written.
        for (src, label) in [
            ("class K < h\n  y\nend\n", "class superclass"),
            ("class << h\n  y\nend\n", "singleton class object"),
            ("def h.m(a = y) = y\n", "def receiver"),
        ] {
            let ast = ast_of(src);
            let body = body_of(&ast);
            let map = frame(&ast, &body);
            let barrier = body[0];
            let header = header(&ast, barrier).unwrap_or_else(|| panic!("{label} header"));
            assert!(map.contains_key(&header), "{label}");
            let y = call_named(&ast, barrier, "y");
            assert!(!map.contains_key(&y), "{label} body skipped");
        }
    }

    #[test]
    fn f4_program_frame_is_empty() {
        let ast = ast_of("y\n");
        assert!(frame_node(&ast, ast.root()).is_empty());
    }

    #[test]
    fn f5_stored_blocks_keep_the_call_and_leave_out_the_block() {
        for src in [
            "lambda { y }\n",
            "proc { y }\n",
            "define_method(:m) { y }\n",
            "Thread.new { y }\n",
        ] {
            let ast = ast_of(src);
            let body = body_of(&ast);
            let map = frame(&ast, &body);
            assert!(map.contains_key(&body[0]), "{src}");
            let y = call_named(&ast, body[0], "y");
            assert!(!map.contains_key(&y), "{src}");
        }
    }

    #[test]
    fn block_writes_record_root_attr_and_index_writes() {
        let ast = ast_of("o = nil\nh = nil\n[1].each { |y| o.r = 2; o&.r ||= 'z'; h[:a] = 1; h[:b] ||= 2; x = 1; @i = 2 }\n");
        let body = body_of(&ast);
        let map = frame(&ast, &body);
        let mut writes = HashSet::new();
        let call = body[2];
        if let Node::Call { block_body, block_param_defaults, .. } = ast.get(call) {
            writes = block_writes(&ast, block_param_defaults, block_body);
        }
        let _ = map;
        assert!(writes.contains(&ChainWrite::Root(ChainReceiverKind::Local, "x".into())));
        assert!(writes.contains(&ChainWrite::Root(ChainReceiverKind::Ivar, "@i".into())));
        assert!(writes.contains(&ChainWrite::Index(ChainReceiverKind::Local, "h".into())));
        assert!(writes.contains(&ChainWrite::IndexOr(ChainReceiverKind::Local, "h".into())));
        assert!(writes.contains(&ChainWrite::Attr(
            ChainReceiverKind::Local,
            "o".into(),
            "r".into()
        )));
        assert!(writes.contains(&ChainWrite::AttrOr(
            ChainReceiverKind::Local,
            "o".into(),
            "r".into()
        )));
    }

    #[test]
    fn collector_dedups_identical_scope_under_identical_view_and_moves_names() {
        let ast = ast_of("x = 1\n");
        let body = body_of(&ast);
        let mut interner = Interner::new();
        let one = interner.int(1);
        let two = interner.int(2);
        let entry = Scope::new(&interner).with_local("x", one);
        let mut c = collector(&ast, &body, &entry);
        // The seeded entry source de-dups against the same object.
        assert!(!c.record(body[0], &entry));
        let changed = entry.with_local("x", two);
        assert!(c.record(body[0], &changed));
        assert!(!c.record(body[0], &changed));
        c.push(&changed);
        assert_eq!(c.scopes.len(), 2);
        assert_eq!(c.moved_names(BindingField::Locals), vec![Name::from("x")]);
        // A block view that declares `x` silences the name.
        let view = Rc::new(RaiseView {
            locals: HashSet::from([Name::from("x")]),
            writes: HashSet::new(),
        });
        let mut c2 = Collector {
            frame: HashMap::from([(body[0], Some(Rc::clone(&view)))]),
            entry: entry.clone(),
            scopes: vec![entry.clone()],
            views: vec![None],
        };
        assert!(c2.record(body[0], &changed));
        assert!(c2.moved_names(BindingField::Locals).is_empty());
    }
}
