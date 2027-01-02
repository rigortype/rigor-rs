//! The per-AST tables behind [`Typer::local_reach`] (rigor-rs#422).
//!
//! `local_reach` is re-entered for every write that can reach a read, up to
//! the `seen` cap, and every call used to repeat several whole-arena scans
//! that read nothing but the syntax tree: the scope-shape pass, the
//! [`unrecorded_closure`] boundary walk, [`unevaluated_case_clause_spans`],
//! the write collector (with an `in_inert_carrier` test per node) and, once
//! per candidate write, the `closure_bound_elsewhere` scan. On a generated
//! lexer with 324 writes of one local that was about 310 full scans per call.
//!
//! [`ReachIndex`] holds those answers, built once per `LoweredAst`
//! ([`Typer::reach_index`]) and shared by every reach query on it. It is exact
//! by construction: nothing here reads `seen`, the dead set or any memo, so
//! each table answers exactly what the per-call scan it replaced did. The
//! filters that depend on the READ (`dead.write_reaches`, the closure test
//! and the own-RHS containment) still run per call, in the original order.

mod block_fold;

pub(crate) use block_fold::{BlockFoldSites, FoldWrite};

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::{LoweredAst, Node, NodeId, Span};

use crate::dead::CallSelf;
use crate::reach::{
    edge_evaluates, has_non_local_target, proc_like_block, statement_sections,
    unevaluated_case_clause_spans, IvarScope,
};
use crate::span_index::SpanForest;
use crate::Typer;

/// `outer` contains `inner` — half-open byte spans, equal spans count.
fn contains(outer: Span, inner: Span) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

/// One write of a local, as [`Typer::local_reach`] collects them.
#[derive(Debug, Clone, Copy)]
pub(crate) enum LocalWrite {
    /// `x = v`.
    Plain(NodeId),
    /// `x op= v` — keeps the old value on some path, so it never cuts one off.
    Op(NodeId),
    /// `a, x = v` — the right-hand side.
    Multi(NodeId),
}

/// One node of the scope-shape pass, in arena order — the five node kinds
/// `local_reach`'s first loop matched. Arena order matters: the narrowest
/// `def` and the narrowest binder keep the FIRST of two equal-width spans.
pub(crate) enum ScopeNode {
    /// `Node::Definition` (`singleton_class`: a `class << x` frame).
    Def { span: Span, id: NodeId, singleton_class: bool },
    /// `Node::Lambda` (`->`).
    Lambda { span: Span },
    /// `Node::Loop`.
    Loop { span: Span },
    /// A `Node::BeginRescue` with at least one clause: its span and every
    /// clause's span (a retrying clause makes the `begin` a loop carrier).
    Rescue { span: Span, clauses: Vec<Span> },
    /// A block-bearing `Node::Call`: the block BODY's extent, whether the
    /// block is proc-like, and the names its parameters bind.
    Block { extent: Span, proc_like: bool, params: Vec<String> },
}

/// One lexical scope container (`def` / `class` / `module`) in start order,
/// with its parent in the same table. Ruby scopes nest or disjointly abut,
/// so a stabbing query walks this parent chain instead of scanning every
/// scope for every call site (rigor-rs#980).
struct ScopeContainer {
    span: Span,
    id: NodeId,
    parent: Option<usize>,
}

/// One node of the write collector that touches a given local, in arena
/// order, with every READ-INDEPENDENT filter already applied (the name, the
/// region, the inert / blocked carriers, the guard shape). What is left per
/// read is [`Typer::local_reach`]'s loop over these.
pub(crate) enum LocalEvent {
    /// A write of the local inside the region. Still per read:
    /// `dead.write_reaches`, the closure test and the own-RHS containment.
    Write { span: Span, value_span: Span, write: LocalWrite },
    /// A `for` index binding the local: its in-region index spans. Refuses
    /// (UNKNOWN) when any of them `write_reaches` the read.
    ForIndex(Vec<Span>),
    /// A `rescue => local` binding: the clause spans that bind it. Refuses
    /// (OPAQUE) when any of them `write_reaches` the read.
    RescueBinding(Vec<Span>),
    /// `local.is_a?(C)` / `kind_of?` / `instance_of?` with a constant class
    /// operand: stepped over under `skip_class_guards`, otherwise refuses.
    ExactGuard,
    /// Any other class guard on the local (a guard call, a `case` subject):
    /// refuses.
    Guard,
}

/// The write collector's cache key: `(region, skip_defs, local name)`.
type EventsKey = (Span, bool, String);

/// [`Typer::reach_index`]'s memo: the index with the `([`LoweredAst::uid`],
/// arena length)` identity it was built for.
pub(crate) type ReachIndexCache = Option<((usize, usize), Rc<ReachIndex>)>;

/// The per-AST tables. See the module docs.
pub(crate) struct ReachIndex {
    /// Span-sorted candidates for block jumps and per-element fold declines.
    pub(crate) block_folds: BlockFoldSites,
    /// The `if` / `unless` / `case` nodes outside every loop, retrying
    /// `begin` and `redo`-holding block of their frame
    /// (`ReentrantBranches.straight?`, upstream #4091).
    pub(crate) straight_branches: HashSet<NodeId>,
    /// [`unevaluated_case_clause_spans`] — computed once instead of per call.
    pub(crate) case_clauses: Vec<Span>,
    /// Every `def` span, in arena order.
    pub(crate) def_spans: Vec<Span>,
    /// Every `->` span, in arena order.
    pub(crate) lambda_spans: Vec<Span>,
    /// The scope-shape nodes, in arena order.
    pub(crate) scopes: Vec<ScopeNode>,
    /// Every span `local_reach` tests a `scopes` entry by for containing the
    /// read (a def / lambda / loop span, a rescue clause span, a block body
    /// extent), as a containment forest ...
    scope_forest: SpanForest,
    /// ... and, per forest entry, its `scopes` index (non-decreasing).
    scope_forest_owner: Vec<u32>,
    /// Per bound name, the extents of the closures that bind it — the node
    /// set of `closure_bound_elsewhere` and of the `floored` test:
    /// `Node::Lambda { span, locals }` and `Node::Call { block_span:
    /// Some(_), block_locals }`, in arena order.
    closures: HashMap<String, Vec<Span>>,
    /// Every closure extent with its bearing node — `Node::Lambda`'s own
    /// span and every `Node::Call`'s `block_span` — the candidate set
    /// [`unrecorded_closure`] picks the innermost container from (a
    /// whole-arena walk it used to pay per read span, rigor-rs#424).
    closure_extents: Vec<(Span, NodeId)>,
    /// [`unrecorded_closure`]'s outermost-unevaluated-ancestor answer per
    /// bearing closure node — shared by every read the closure holds.
    closure_boundaries: RefCell<HashMap<NodeId, Option<Span>>>,
    /// Per local name, the nodes the write collector can match for it, in
    /// arena order (see [`LocalEvent`]).
    by_name: HashMap<String, Vec<NodeId>>,
    /// Every node's start offset with its id, sorted — the range index of
    /// [`ReachIndex::nested_section_owner`].
    by_start: Vec<(usize, NodeId)>,
    /// [`ReachIndex::nested_section_owner`] per `(statement, read span)`.
    sections: RefCell<HashMap<(NodeId, Span), Option<NodeId>>>,
    /// Every multi-assignment with an unnameable (ivar, index, attribute,
    /// constant) target, in arena order — the ivar arm refuses on one.
    pub(crate) multi_nonlocal: Vec<Span>,
    /// Per ivar name, its `@x = …` writes `(span, value)`, in arena order.
    ivar_writes: HashMap<String, Vec<(Span, NodeId)>>,
    /// Every `class`/`module` span, in arena order.
    class_spans: Vec<Span>,
    /// Every `def` span with its name, in arena order.
    def_names: Vec<(Span, Option<String>)>,
    /// The names of the `def`s at file scope (no class/module/def around).
    toplevel_defs: HashSet<String>,
    /// Per name, the LAST (by start) file-scope bare `def` of it — the
    /// binding `def_exits` reads.
    last_toplevel_defs: HashMap<String, NodeId>,
    /// The lexical scope containers in start order (see [`ScopeContainer`]).
    scope_containers: Vec<ScopeContainer>,
    /// Exact duplicate scope spans make the old arena-order tie visible in
    /// `call_self`; keep the legacy scan there rather than guessing it.
    scope_chain_fallback: bool,
    /// Per method name, the file-scope definitions
    /// [`Typer::file_def_literal`] can fold, in arena order. Explicit-return
    /// filtering stays at the query site, exactly as the scan did.
    file_literal_defs: HashMap<String, Vec<NodeId>>,
    /// Every instance-method `def` name in the file (nesting included) — the
    /// Kernel-fold user-redefinition guard's scan as a set.
    defined_method_names: HashSet<String>,
    /// A literal `===` passed to `define_method` /
    /// `define_singleton_method` anywhere in the file — the ErrorInfo rescue
    /// veto's scan as a bit.
    defines_case_equality: bool,
    /// Literal block / lambda spans sorted by start, each paired with the
    /// maximum end up to it — the `inside_block` containment scan as a
    /// binary search.
    block_spans: Vec<(usize, usize)>,
    /// Literal block spans of calls that rebind `self` inside the block
    /// (`define_method`, `instance_eval`/`class_eval`/…, `refine`), sorted
    /// like `block_spans`. The port's `call_self` is syntax-only and does not
    /// model those block selves, so an explicit `self.` call inside one must
    /// not borrow the enclosing lexical self.
    self_rebinding_block_spans: Vec<(usize, usize)>,
    /// Meta-new block nodes (`BlockNode` span, owner). `call_self` dispatches
    /// a site inside the span on `owner`, not the enclosing class. The span is
    /// Prism's block location: parameters included, receiver and arguments
    /// not. These calls are deliberately absent from
    /// `self_rebinding_block_spans` — that list only declines explicit `self`.
    meta_new_bodies: Vec<(Span, String)>,
    /// Spans `call_self` is queried with for a self call whose method is a
    /// symbol member of the innermost unnamed `Struct.new` / `Data.define`.
    /// Those sites must not answer `Object` (a member shadows `Object#to_s`).
    struct_member_sites: HashSet<Span>,
    /// [`Typer::call_self`] per call site.
    call_selves: RefCell<HashMap<Span, CallSelf>>,
    /// [`LoweredAst::in_blocked_carrier`] per span.
    blocked: RefCell<HashMap<Span, bool>>,
    /// [`ReachIndex::class_ivar_scope`] per class region.
    ivar_scopes: RefCell<HashMap<Span, Rc<IvarScope>>>,
    /// [`unrecorded_closure`] per read span.
    unrecorded: RefCell<HashMap<Span, Option<(NodeId, Span)>>>,
    /// [`Typer::clause_retries`] per clause span.
    retries: RefCell<HashMap<Span, bool>>,
    /// The collector's events per `(region, skip_defs, local)`.
    events: RefCell<HashMap<EventsKey, Rc<[LocalEvent]>>>,
    /// Sorted start offsets of the nodes whose `type_of` can read `env` or
    /// mutable typer state — `LocalVariableRead` / `VariableRead` (`env.get`),
    /// `LocalVariableOpWrite` (its `def_scope` guard), `Node::Lambda` and
    /// every block-bearing `Node::Call` (`type_block_call` clones `env` and
    /// tests `env.contains_key` for captured names). A node whose span holds
    /// none of their starts has an env-independent `type_of`, so
    /// [`Typer::type_of`] may memoize it per (ast, dead set) — rigor-rs#424.
    env_sensitive_starts: Vec<usize>,
}

/// The class-guard methods the write collector refuses on.
fn is_guard_method(method: &str) -> bool {
    matches!(method, "is_a?" | "kind_of?" | "instance_of?" | "===")
}

/// The exact `root.is_a?(C)` shape `skip_class_guards` steps over.
fn is_exact_guard_method(method: &str) -> bool {
    matches!(method, "is_a?" | "kind_of?" | "instance_of?")
}

/// Build the lexical scope parent table. Input order is arena order; the
/// sort is only by interval position, so equal spans keep that order. Exact
/// duplicates are reported to the caller: `call_self`'s legacy stable sort
/// makes their relative order observable, and the tree does not reproduce it.
fn build_scope_containers(
    mut input: Vec<(Span, NodeId)>,
) -> (Vec<ScopeContainer>, HashMap<NodeId, usize>, bool) {
    input.sort_by_key(|&(span, _)| (span.0, Reverse(span.1)));
    let mut out: Vec<ScopeContainer> = Vec::new();
    let mut ids = HashMap::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut duplicates = false;
    for (span, id) in input {
        while stack
            .last()
            .is_some_and(|&top| !contains(out[top].span, span))
        {
            stack.pop();
        }
        let parent = stack.last().copied();
        if parent.is_some_and(|p| out[p].span == span) {
            duplicates = true;
        }
        let index = out.len();
        out.push(ScopeContainer { span, id, parent });
        ids.insert(id, index);
        stack.push(index);
    }
    (out, ids, duplicates)
}

/// `meta_new_rvalue`'s recognition, local so def filing stays untouched.
/// Direct `K = Class.new`, `K = K || Class.new`, and a `.freeze` tail.
fn meta_new_factory_call(ast: &LoweredAst, write_name: &str, mut value: NodeId) -> Option<NodeId> {
    if let Node::Logical {
        left,
        right,
        is_and: false,
        ..
    } = ast.get(value)
    {
        if let Node::ConstantRead {
            name,
            dynamic_base: false,
            self_anchored: false,
            ..
        } = ast.get(*left)
        {
            if name == write_name {
                value = *right;
            }
        }
    }
    loop {
        match ast.get(value) {
            Node::Call {
                receiver: Some(recv),
                method,
                args,
                block_body,
                ..
            } if method == "freeze" && args.is_empty() && block_body.is_empty() => {
                value = *recv;
            }
            _ => break,
        }
    }
    let Node::Call {
        receiver,
        method,
        block_span,
        ..
    } = ast.get(value)
    else {
        return None;
    };
    if block_span.is_some() && crate::source_index::is_meta_new_call(ast, *receiver, method) {
        Some(value)
    } else {
        None
    }
}

/// `qualify_vec(&lexical, name)` joined with `::` — the string `walk_defs`
/// files a constant-write meta-new under. `None` when that owner is empty
/// (`class <<`, a `self::` header): an empty qual never takes the Object
/// fallback, so the caller uses a per-call-site name instead.
fn meta_write_owner(
    ast: &LoweredAst,
    containers: &[ScopeContainer],
    write_span: Span,
    write_name: &str,
) -> Option<String> {
    let mut containing: Vec<&ScopeContainer> = containers
        .iter()
        .filter(|c| contains(c.span, write_span) && c.span != write_span)
        .collect();
    containing.sort_by_key(|c| (c.span.0, Reverse(c.span.1)));
    let mut lexical: Vec<String> = Vec::new();
    let mut singleton_cref = false;
    for c in containing {
        match ast.get(c.id) {
            Node::ClassDef {
                name,
                rooted,
                self_anchored,
                ..
            }
            | Node::ModuleDef {
                name,
                rooted,
                self_anchored,
                ..
            } => {
                if name.is_empty() {
                    continue;
                }
                // A `self::` header rides the rebound self. Guessing the
                // enclosing class here is the FP this index exists to avoid.
                if *self_anchored {
                    return None;
                }
                let nameable = *rooted || name.contains("::");
                if singleton_cref && !nameable {
                    continue;
                }
                if *rooted {
                    lexical = vec![name.trim_start_matches("::").to_string()];
                } else {
                    lexical.push(name.clone());
                }
                singleton_cref = false;
            }
            Node::Definition {
                is_singleton_class: true,
                singleton_operand,
                ..
            } => {
                if singleton_operand.is_some_and(|op| contains(ast.get(op).span(), write_span)) {
                    continue;
                }
                singleton_cref = true;
            }
            _ => {}
        }
    }
    if singleton_cref {
        return None;
    }
    let mut parts = lexical;
    parts.extend(write_name.split("::").map(str::to_string));
    let owner = parts.join("::");
    (!owner.is_empty()).then_some(owner)
}

type MetaNewBodies = (Vec<(Span, String)>, Vec<(Span, Vec<String>)>);

/// One entry per recognised factory block, plus the symbol-member lists of
/// unnamed `Struct.new` / `Data.define` calls.
///
/// A constant write names the class `walk_defs` files (`W::K`, not the
/// enclosing class and not leaf `K`). Every other block dispatches on
/// `Object`, except a self call whose name is a symbol member of that
/// unnamed `Struct` / `Data` (see [`struct_member_decline_sites`]).
///
/// A per-call-site name `rbs_known` rejects does not reach
/// `rbs_instance_answer_for_call`: `implicit_self_answer_for_call` returns
/// `None` for an unknown qual before that fallback, so `self.to_s` inside
/// `Class.new(StandardError)` would go silent. `Object` is the class that
/// fallback answers. `Class.new` / `Module.new` have no symbol members, so
/// they stay on `Object`. Defs stay filed on `<anonymous-meta>`.
fn resolve_meta_new_bodies(
    ast: &LoweredAst,
    containers: &[ScopeContainer],
    calls: &[(NodeId, Span, usize)],
    writes: &[(NodeId, String, Span)],
) -> MetaNewBodies {
    let mut named: HashMap<NodeId, String> = HashMap::new();
    for (call_id, write_name, write_span) in writes {
        if let Some(owner) = meta_write_owner(ast, containers, *write_span, write_name) {
            named.insert(*call_id, owner);
        }
    }
    let mut bodies: Vec<(Span, String)> = Vec::new();
    let mut member_blocks: Vec<(Span, Vec<String>)> = Vec::new();
    for (call_id, body, _start) in calls {
        let unnamed = !named.contains_key(call_id);
        let owner = named.remove(call_id).unwrap_or_else(|| "Object".to_string());
        if unnamed {
            let members = struct_data_symbol_members(ast, *call_id);
            if !members.is_empty() {
                member_blocks.push((*body, members));
            }
        }
        bodies.push((*body, owner));
    }
    bodies.sort_by_key(|(span, _)| (span.0, span.1 - span.0));
    (bodies, member_blocks)
}

/// Symbol arguments of an unnamed `Struct.new` / `Data.define`. A keyword
/// hash (`keyword_init: true`) is not a symbol argument, so it is not a
/// member. `Class.new` / `Module.new` return empty.
fn struct_data_symbol_members(ast: &LoweredAst, call_id: NodeId) -> Vec<String> {
    let Node::Call {
        receiver: Some(recv),
        method,
        args,
        ..
    } = ast.get(call_id)
    else {
        return Vec::new();
    };
    let Node::ConstantRead {
        name,
        dynamic_base: false,
        self_anchored: false,
        ..
    } = ast.get(*recv)
    else {
        return Vec::new();
    };
    let factory = (name == "Struct" && method == "new") || (name == "Data" && method == "define");
    if !factory {
        return Vec::new();
    }
    let mut members = Vec::new();
    for &arg in args {
        if let Node::SymbolLit { value, .. } = ast.get(arg) {
            if !members.iter().any(|m| m == value) {
                members.push(value.clone());
            }
        }
    }
    members
}

/// Query spans whose method is a symbol member of the innermost unnamed
/// `Struct.new` / `Data.define` that owns the site. A nested class/module,
/// or a narrower factory (`Class.new`, a named write), owns `self` instead.
fn struct_member_decline_sites(
    class_spans: &[Span],
    bodies: &[(Span, String)],
    member_blocks: &[(Span, Vec<String>)],
    queries: &[(Span, String)],
) -> HashSet<Span> {
    let mut out = HashSet::new();
    for (site, method) in queries {
        let mut best: Option<&(Span, String)> = None;
        for body in bodies {
            if !contains(body.0, *site) {
                continue;
            }
            let narrower = best.is_none_or(|prev| {
                let width = body.0.1 - body.0.0;
                let prev_width = prev.0.1 - prev.0.0;
                width < prev_width || (width == prev_width && body.0.0 > prev.0.0)
            });
            if narrower {
                best = Some(body);
            }
        }
        let Some(owner_body) = best else {
            continue;
        };
        if class_spans.iter().any(|span| {
            contains(owner_body.0, *span) && *span != owner_body.0 && contains(*span, *site)
        }) {
            continue;
        }
        let Some((_, members)) = member_blocks.iter().find(|(span, _)| *span == owner_body.0) else {
            continue;
        };
        if members.iter().any(|member| member == method) {
            out.insert(*site);
        }
    }
    out
}

impl ReachIndex {
    /// The `scopes` indices, ascending, of the entries one of whose tested
    /// spans (see `scope_forest`) contains `use_span`. Every other entry's
    /// arm in `local_reach`'s scope pass is a no-op for this read, so that
    /// pass may visit only these, in the same order (rigor-rs#1107: a scan
    /// of every scope per read was quadratic in a file of many methods).
    pub(crate) fn scopes_around(&self, use_span: Span) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .scope_forest
            .containing(use_span)
            .into_iter()
            .map(|i| self.scope_forest_owner[i as usize] as usize)
            .collect();
        out.dedup();
        out
    }

    /// One pass over the arena (plus [`unevaluated_case_clause_spans`]'s).
    fn build(ast: &LoweredAst) -> ReachIndex {
        let mut block_folds = BlockFoldSites::default();
        let mut def_spans = Vec::new();
        let mut lambda_spans = Vec::new();
        let mut multi_nonlocal = Vec::new();
        let mut ivar_writes: HashMap<String, Vec<(Span, NodeId)>> = HashMap::new();
        let mut class_spans = Vec::new();
        let mut def_names = Vec::new();
        let mut def_ids = Vec::new();
        let mut scopes = Vec::new();
        let mut closures: HashMap<String, Vec<Span>> = HashMap::new();
        let mut closure_extents: Vec<(Span, NodeId)> = Vec::new();
        let mut by_name: HashMap<String, Vec<NodeId>> = HashMap::new();
        let mut scope_input: Vec<(Span, NodeId)> = Vec::new();
        let mut defined_method_names: HashSet<String> = HashSet::new();
        let mut defines_case_equality = false;
        let mut env_sensitive_starts = Vec::new();
        let mut self_rebinding_blocks: Vec<Span> = Vec::new();
        // Factory calls and the constant writes that name one. Owners are
        // resolved from the scope parent table after this pass.
        let mut meta_calls: Vec<(NodeId, Span, usize)> = Vec::new();
        let mut meta_writes: Vec<(NodeId, String, Span)> = Vec::new();
        // `(query span, method)` for implicit-self calls and explicit `self.`
        // receivers. The query span is the one `call_self` is asked with.
        let mut self_queries: Vec<(Span, String)> = Vec::new();
        let mut note = |name: &str, id: NodeId| {
            let ids = by_name.entry(name.to_string()).or_default();
            if ids.last() != Some(&id) {
                ids.push(id);
            }
        };
        let local_read = |i: NodeId| match ast.get(i) {
            Node::LocalVariableRead { name, .. } => Some(name.as_str()),
            _ => None,
        };
        for (id, n) in ast.iter() {
            block_folds.record(id, n);
            match n {
                Node::LocalVariableRead { span, .. }
                | Node::VariableRead { span, .. }
                | Node::LocalVariableOpWrite { span, .. }
                | Node::Lambda { span, .. } => env_sensitive_starts.push(span.0),
                Node::Call {
                    span,
                    block_body,
                    block_span,
                    ..
                } if block_span.is_some() || !block_body.is_empty() => {
                    env_sensitive_starts.push(span.0);
                }
                // `Regexp.last_match` and `Regexp.last_match[key]` fold
                // through the frame's `$~` binding and group slots
                // (`RegexpFolding.fold_last_match` / `MatchDataFolding`), so
                // their answer reads `env` even when the receiver is a bare
                // `Regexp` constant.
                Node::Call { span, method, .. } if method == "last_match" => {
                    env_sensitive_starts.push(span.0);
                }
                _ => {}
            }
            match n {
                Node::Definition { span, name, is_singleton_class, .. } => {
                    def_spans.push(*span);
                    def_names.push((*span, name.clone()));
                    def_ids.push(id);
                    scope_input.push((*span, id));
                    if let Some(name) = name {
                        defined_method_names.insert(name.clone());
                    }
                    scopes.push(ScopeNode::Def {
                        span: *span,
                        id,
                        singleton_class: *is_singleton_class,
                    });
                }
                Node::ClassDef { span, .. } | Node::ModuleDef { span, .. } => {
                    class_spans.push(*span);
                    scope_input.push((*span, id));
                }
                Node::InstanceVariableWrite { name, value, span, .. } => {
                    ivar_writes.entry(name.clone()).or_default().push((*span, *value));
                }
                Node::Lambda { span, locals, .. } => {
                    lambda_spans.push(*span);
                    closure_extents.push((*span, id));
                    scopes.push(ScopeNode::Lambda { span: *span });
                    for l in locals {
                        closures.entry(l.clone()).or_default().push(*span);
                    }
                }
                Node::Loop { span, index, .. } => {
                    scopes.push(ScopeNode::Loop { span: *span });
                    for (name, _) in index {
                        note(name, id);
                    }
                }
                Node::BeginRescue { clauses, span, .. } => {
                    if !clauses.is_empty() {
                        scopes.push(ScopeNode::Rescue {
                            span: *span,
                            clauses: clauses.iter().map(|c| c.span).collect(),
                        });
                    }
                    for c in clauses {
                        if let Some(name) = c.bound_name.as_deref() {
                            note(name, id);
                        }
                    }
                }
                Node::LocalVariableWrite { name, .. } | Node::LocalVariableOpWrite { name, .. } => {
                    note(name, id);
                }
                Node::MultiWrite { targets, span, .. } => {
                    for (name, _) in targets.bound_names() {
                        note(&name, id);
                    }
                    if has_non_local_target(targets) {
                        multi_nonlocal.push(*span);
                    }
                }
                Node::Case { predicate: Some(p), .. } => {
                    if let Some(name) = local_read(*p) {
                        note(name, id);
                    }
                }
                Node::ConstantWrite { name, value, span, .. } => {
                    if let Some(call_id) = meta_new_factory_call(ast, name, *value) {
                        meta_writes.push((call_id, name.clone(), *span));
                    }
                }
                _ => {}
            }
            if let Node::Call {
                receiver,
                method,
                args,
                block_body,
                block_params,
                block_span,
                block_locals,
                ..
            } = n
            {
                if !block_body.is_empty() {
                    let lo = block_body.iter().map(|&b| ast.get(b).span().0).min();
                    let hi = block_body.iter().map(|&b| ast.get(b).span().1).max();
                    if let (Some(lo), Some(hi)) = (lo, hi) {
                        scopes.push(ScopeNode::Block {
                            extent: (lo, hi),
                            proc_like: proc_like_block(ast, *receiver, method),
                            params: block_params.iter().map(|(p, _)| p.clone()).collect(),
                        });
                    }
                }
                if let Some(b) = block_span {
                    closure_extents.push((*b, id));
                    if matches!(
                        method.as_str(),
                        "define_method"
                            | "define_singleton_method"
                            | "instance_eval"
                            | "instance_exec"
                            | "class_eval"
                            | "class_exec"
                            | "module_eval"
                            | "module_exec"
                            | "refine"
                    ) {
                        self_rebinding_blocks.push(*b);
                    }
                    // Not added to `self_rebinding_blocks`. Same matcher as
                    // `walk_defs`; the block node excludes receiver and args.
                    if crate::source_index::is_meta_new_call(ast, *receiver, method) {
                        meta_calls.push((id, *b, n.span().0));
                    }
                    for l in block_locals {
                        closures.entry(l.clone()).or_default().push(*b);
                    }
                }
                if matches!(method.as_str(), "define_method" | "define_singleton_method")
                    && args.first().is_some_and(|&arg| match ast.get(arg) {
                        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => value == "===",
                        _ => false,
                    })
                {
                    defines_case_equality = true;
                }
                if let Some(recv) = *receiver {
                    if let Node::SelfExpr { span } = ast.get(recv) {
                        self_queries.push((*span, method.clone()));
                    }
                } else {
                    self_queries.push((n.span(), method.clone()));
                }
                if is_guard_method(method) {
                    for name in receiver.iter().chain(args.iter()).filter_map(|&i| local_read(i)) {
                        note(name, id);
                    }
                }
            }
        }
        // A `def` is file-scope when no class, module or other `def` span
        // contains it (`toplevel_def_in_file`'s rule). The parent table
        // answers that in O(depth); exact duplicate spans fall back to the
        // original pairwise test because their tie is arena-order-visible.
        let containers: Vec<Span> = class_spans.iter().chain(def_spans.iter()).copied().collect();
        let (scope_containers, scope_ids, scope_chain_fallback) =
            build_scope_containers(scope_input);
        let file_scope = |span: Span, id: NodeId| {
            if scope_chain_fallback {
                !containers.iter().any(|&c| c != span && contains(c, span))
            } else {
                scope_ids
                    .get(&id)
                    .is_none_or(|&index| scope_containers[index].parent.is_none())
            }
        };
        let toplevel_defs: HashSet<String> = def_names
            .iter()
            .zip(&def_ids)
            .filter(|&((span, _), id)| file_scope(*span, *id))
            .filter_map(|((_, name), _)| name.clone())
            .collect();
        let mut last_toplevel_defs: HashMap<String, NodeId> = HashMap::new();
        for (&(span, ref name), &id) in def_names.iter().zip(&def_ids) {
            let Some(name) = name else { continue };
            if !file_scope(span, id) {
                continue;
            }
            let later = last_toplevel_defs
                .get(name)
                .is_none_or(|&prev| ast.get(prev).span().0 <= span.0);
            if later {
                last_toplevel_defs.insert(name.clone(), id);
            }
        }
        let mut file_literal_defs: HashMap<String, Vec<NodeId>> = HashMap::new();
        for &id in &def_ids {
            let Node::Definition {
                name,
                receiver_def_name,
                singleton_name: None,
                is_singleton_class: false,
                span,
                ..
            } = ast.get(id)
            else {
                continue;
            };
            if !file_scope(*span, id) {
                continue;
            }
            if let Some(method) = name.as_deref().or(receiver_def_name.as_deref()) {
                file_literal_defs
                    .entry(method.to_string())
                    .or_default()
                    .push(id);
            }
        }
        let mut block_span_input: Vec<Span> =
            closure_extents.iter().map(|(span, _)| *span).collect();
        block_span_input.sort_by_key(|span| span.0);
        let mut max_end = 0;
        let block_spans: Vec<(usize, usize)> = block_span_input
            .into_iter()
            .map(|span| {
                max_end = max_end.max(span.1);
                (span.0, max_end)
            })
            .collect();
        self_rebinding_blocks.sort_by_key(|span| span.0);
        let mut max_end = 0;
        let self_rebinding_block_spans: Vec<(usize, usize)> = self_rebinding_blocks
            .into_iter()
            .map(|span| {
                max_end = max_end.max(span.1);
                (span.0, max_end)
            })
            .collect();
        let (meta_new_bodies, struct_member_blocks) =
            resolve_meta_new_bodies(ast, &scope_containers, &meta_calls, &meta_writes);
        let struct_member_sites = struct_member_decline_sites(
            &class_spans,
            &meta_new_bodies,
            &struct_member_blocks,
            &self_queries,
        );
        let mut scope_forest_spans: Vec<Span> = Vec::new();
        let mut scope_forest_owner: Vec<u32> = Vec::new();
        for (i, s) in scopes.iter().enumerate() {
            let tested: &[Span] = match s {
                ScopeNode::Def { span, .. }
                | ScopeNode::Lambda { span }
                | ScopeNode::Loop { span } => std::slice::from_ref(span),
                ScopeNode::Rescue { clauses, .. } => clauses,
                ScopeNode::Block { extent, .. } => std::slice::from_ref(extent),
            };
            for &t in tested {
                scope_forest_spans.push(t);
                scope_forest_owner.push(i as u32);
            }
        }
        let scope_forest = SpanForest::new(scope_forest_spans);
        let mut by_start: Vec<(usize, NodeId)> =
            ast.iter().map(|(id, n)| (n.span().0, id)).collect();
        by_start.sort_unstable();
        env_sensitive_starts.sort_unstable();
        block_folds.sort();
        ReachIndex {
            block_folds,
            straight_branches: crate::exited_arm_locals::scan_straight_branches(ast),
            case_clauses: unevaluated_case_clause_spans(ast),
            by_start,
            sections: RefCell::new(HashMap::new()),
            multi_nonlocal,
            ivar_writes,
            class_spans,
            def_names,
            toplevel_defs,
            last_toplevel_defs,
            scope_containers,
            scope_chain_fallback,
            file_literal_defs,
            defined_method_names,
            defines_case_equality,
            block_spans,
            self_rebinding_block_spans,
            meta_new_bodies,
            struct_member_sites,
            call_selves: RefCell::new(HashMap::new()),
            blocked: RefCell::new(HashMap::new()),
            ivar_scopes: RefCell::new(HashMap::new()),
            def_spans,
            lambda_spans,
            scopes,
            scope_forest,
            scope_forest_owner,
            closures,
            closure_extents,
            closure_boundaries: RefCell::new(HashMap::new()),
            by_name,
            unrecorded: RefCell::new(HashMap::new()),
            retries: RefCell::new(HashMap::new()),
            events: RefCell::new(HashMap::new()),
            env_sensitive_starts,
        }
    }

    /// Whether `span` can hold an env-sensitive descendant — a local / ivar /
    /// cvar / gvar read, an `op=` local write, a lambda or a block call — so
    /// its `type_of` may depend on `env` or mutable typer state and must not
    /// memoize (rigor-rs#424). Mirrors [`LoweredAst::reads_local_within`]:
    /// the sensitive nodes' STARTS sort inside the containing node's span.
    pub(crate) fn env_sensitive_within(&self, (lo, hi): Span) -> bool {
        let i = self.env_sensitive_starts.partition_point(|&s| s < lo);
        self.env_sensitive_starts.get(i).is_some_and(|&s| s < hi)
    }

    /// Whether `span` sits inside a `when` condition / `in` pattern.
    pub(crate) fn in_case_clause(&self, span: Span) -> bool {
        self.case_clauses.iter().any(|&c| contains(c, span))
    }

    /// The extents of the closures that bind `name` (see `closures`).
    pub(crate) fn closures_binding(&self, name: &str) -> &[Span] {
        self.closures.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether `name` is bound by a literal block / `->` that contains `span`
    /// but NOT `use_span` — a parameter, `;`-local or body-introduced local
    /// (Prism's `BlockNode#locals`, which a captured outer local never joins).
    /// A write to it rebinds THAT closure's scope only, so it cannot reach a
    /// read outside the block: `xs.each { |x| x = 1 }` leaves a top-level `x`
    /// untouched, and `x` inside one `lambda`'s body is a different variable
    /// from `x` inside a sibling's. The write-collector of
    /// [`Typer::local_reach`] skips such writes, the cross-closure bleed that
    /// otherwise minted a precise value for a name the reference reads as
    /// `Dynamic[top]`.
    pub(crate) fn closure_bound_elsewhere(&self, span: Span, name: &str, use_span: Span) -> bool {
        self.closures_binding(name)
            .iter()
            .any(|&extent| contains(extent, span) && !contains(extent, use_span))
    }

    /// Whether a `def <name>` sits at file scope.
    pub(crate) fn toplevel_def(&self, name: &str) -> bool {
        self.toplevel_defs.contains(name)
    }

    /// The lexical `def`/`class`/`module` nodes containing `site`, innermost
    /// first — the ordered input of [`Typer::call_self_uncached`]. `None`
    /// means an exact-span tie needs the legacy arena scan.
    pub(crate) fn scope_chain(&self, site: Span) -> Option<Vec<NodeId>> {
        if self.scope_chain_fallback {
            return None;
        }
        let end = self
            .scope_containers
            .partition_point(|entry| entry.span.0 <= site.0);
        if end == 0 {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        let mut cursor = Some(end - 1);
        while let Some(index) = cursor {
            let entry = &self.scope_containers[index];
            if contains(entry.span, site) {
                out.push(entry.id);
            }
            cursor = entry.parent;
        }
        Some(out)
    }

    /// The file-scope definitions [`Typer::file_def_literal`] can fold for
    /// `name`, in the same arena order its scan produced.
    pub(crate) fn file_literal_def_candidates(&self, name: &str) -> &[NodeId] {
        self.file_literal_defs
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Whether the file has an instance-method `def name` anywhere — the
    /// Kernel-fold user-redefinition guard.
    pub(crate) fn defines_method_name(&self, name: &str) -> bool {
        self.defined_method_names.contains(name)
    }

    /// Whether a literal `===` is passed to `define_method` /
    /// `define_singleton_method` anywhere in the file.
    pub(crate) fn defines_case_equality(&self) -> bool {
        self.defines_case_equality
    }

    /// Whether `site` lies in any literal block / lambda span — exactly the
    /// existential scan [`crate::dead`] previously ran over the arena.
    pub(crate) fn inside_block_span(&self, site: Span) -> bool {
        let end = self.block_spans.partition_point(|&(start, _)| start <= site.0);
        end > 0 && self.block_spans[end - 1].1 >= site.1
    }

    /// Whether `site` is a self call whose method is a symbol member of the
    /// unnamed `Struct.new` / `Data.define` that owns that `self`. On the
    /// instance, `Object` must not answer the name (`:to_s` shadows
    /// `Object#to_s`). The class object still answers it; [`Typer::call_self`]
    /// applies the sentinel only to an instance `self`.
    pub(crate) fn struct_member_shadows_object(&self, site: Span) -> bool {
        self.struct_member_sites.contains(&site)
    }

    /// The innermost meta-new block containing `site`, and the class that
    /// block's `self` dispatches on. `None` outside every such block,
    /// including the factory call's receiver and arguments.
    pub(crate) fn meta_new_body(&self, site: Span) -> Option<(Span, &str)> {
        let mut best: Option<usize> = None;
        for (i, (span, _)) in self.meta_new_bodies.iter().enumerate() {
            if !contains(*span, site) {
                continue;
            }
            let narrower = best.is_none_or(|b| {
                let other = self.meta_new_bodies[b].0;
                let width = span.1 - span.0;
                let owidth = other.1 - other.0;
                width < owidth || (width == owidth && span.0 > other.0)
            });
            if narrower {
                best = Some(i);
            }
        }
        best.map(|i| {
            let (span, owner) = &self.meta_new_bodies[i];
            (*span, owner.as_str())
        })
    }

    /// Whether `site` lies in a block whose call rebinds `self`
    /// (`define_method`, `instance_eval`/`class_eval`/…, `refine`).
    pub(crate) fn inside_self_rebinding_block_span(&self, site: Span) -> bool {
        let end = self
            .self_rebinding_block_spans
            .partition_point(|&(start, _)| start <= site.0);
        end > 0 && self.self_rebinding_block_spans[end - 1].1 >= site.1
    }

    /// [`LoweredAst::in_blocked_carrier`] for `span`, memoized — the
    /// definite-assignment walk asks it per statement on every read's path.
    pub(crate) fn in_blocked_carrier(&self, ast: &LoweredAst, span: Span) -> bool {
        if let Some(&hit) = self.blocked.borrow().get(&span) {
            return hit;
        }
        let out = ast.in_blocked_carrier(span);
        self.blocked.borrow_mut().insert(span, out);
        out
    }

    /// The last (by start) file-scope bare `def name`, if any.
    pub(crate) fn last_toplevel_def(&self, name: &str) -> Option<NodeId> {
        self.last_toplevel_defs.get(name).copied()
    }

    /// [`Typer::call_self`] for `site`, memoized.
    pub(crate) fn call_self(&self, typer: &Typer<'_>, ast: &LoweredAst, site: Span) -> CallSelf {
        if let Some(hit) = self.call_selves.borrow().get(&site) {
            return hit.clone();
        }
        let out = typer.call_self_uncached(ast, site);
        self.call_selves.borrow_mut().insert(site, out.clone());
        out
    }

    /// The `@x = …` writes of ivar `name`, `(span, value)` in arena order.
    pub(crate) fn ivar_writes(&self, name: &str) -> &[(Span, NodeId)] {
        self.ivar_writes.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The class/module body that owns an ivar or cvar read at `use_span`, as a
    /// span plus the `def` spans inside it — the port of the reference's
    /// "qualified prefix" keying. The innermost enclosing `ClassDef`/`ModuleDef`
    /// wins, and a class NESTED inside it is a barrier (its ivars belong to its
    /// own class, row i9). With no enclosing class the region is the whole file,
    /// which is where a top-level `def`'s own `@x = …` still binds (row i6)
    /// while a top-level class-body write does not reach it (row t2).
    /// Memoized per region: `barriers` and `defs` depend only on it, so every
    /// read in one class body shares one entry (rigor-rs#438).
    pub(crate) fn class_ivar_scope(&self, ast: &LoweredAst, use_span: Span) -> Rc<IvarScope> {
        let mut region = ast.get(ast.root()).span();
        for &span in &self.class_spans {
            if contains(span, use_span) && span.1 - span.0 < region.1 - region.0 {
                region = span;
            }
        }
        if let Some(hit) = self.ivar_scopes.borrow().get(&region) {
            return hit.clone();
        }
        let barriers: Vec<Span> = self
            .class_spans
            .iter()
            .copied()
            .filter(|&c| contains(region, c) && c != region)
            .collect();
        let defs: Vec<(Span, Option<String>)> = self
            .def_names
            .iter()
            .filter(|(span, _)| contains(region, *span))
            .cloned()
            .collect();
        let out = Rc::new(IvarScope { region, barriers, defs });
        self.ivar_scopes.borrow_mut().insert(region, out.clone());
        out
    }

    /// The span of the innermost literal block or `->` body enclosing
    /// `use_span` when no scope-recording evaluation reaches that closure —
    /// issue #146's "operand position", memoized over the indexed closure
    /// set rather than two whole-arena walks per read (rigor-rs#424).
    ///
    /// The reference's scope index (`scope_indexer.rb`) records a type
    /// environment per node the statement evaluator ENTERS. A closure
    /// sitting in a position the evaluator only TYPES — an element of an
    /// array/hash/range literal or interpolation, a call's argument or
    /// receiver, a `Constant`'s right-hand side, a multi-assignment or
    /// index-write value, a `return`/`next`/`break` value, a `rescue`
    /// modifier — is never entered: `propagate` fills the unrecorded body
    /// with the PARENT scope, and `closure_scope` floors every name the
    /// closure itself binds to `Dynamic[top]`.
    pub(crate) fn unrecorded_closure(
        &self,
        ast: &LoweredAst,
        use_span: Span,
    ) -> Option<(NodeId, Span)> {
        if let Some(hit) = self.unrecorded.borrow().get(&use_span) {
            return *hit;
        }
        let contains = |s: Span, i: Span| s.0 <= i.0 && i.1 <= s.1;
        // The innermost closure extent holding the use — [`unrecorded_closure`]'s
        // first pass, on the closure table alone.
        let mut inner: Option<(Span, NodeId)> = None;
        for &(extent, id) in &self.closure_extents {
            if contains(extent, use_span)
                && inner.is_none_or(|(c, _)| extent.1 - extent.0 < c.1 - c.0)
            {
                inner = Some((extent, id));
            }
        }
        let out = inner.and_then(|(_, bearing)| {
            // Its outermost unentered ancestor — one arena walk per bearing
            // closure node, memoized: every read inside the closure asks
            // the same question.
            if let Some(hit) = self.closure_boundaries.borrow().get(&bearing) {
                return hit.map(|b| (bearing, b));
            }
            let bearing_span = ast.get(bearing).span();
            let mut boundary: Option<Span> = None;
            for (id, n) in ast.iter() {
                let span = n.span();
                if id == bearing
                    || !contains(span, bearing_span)
                    || edge_evaluates(ast, id, bearing_span)
                {
                    continue;
                }
                if boundary.is_none_or(|b| span.1 - span.0 > b.1 - b.0) {
                    boundary = Some(span);
                }
            }
            self.closure_boundaries
                .borrow_mut()
                .insert(bearing, boundary);
            boundary.map(|b| (bearing, b))
        });
        self.unrecorded.borrow_mut().insert(use_span, out);
        out
    }

    /// The node whose statement section holds `use_span` when statement
    /// `stmt` itself has none — `latest_definite_assignment`'s descent
    /// through an expression (`x = items.map { |v| t = 1; Float(t) }`, an
    /// `if` predicate's block). Among the nodes strictly inside `stmt`'s
    /// span that contain the read (outside a `when`/`in` extent and a
    /// blocked carrier), it is the WIDEST one with a section holding the
    /// read, the first in arena order among equal widths; `None` when there
    /// is none, or when any such node is a `->` (its writes never bind, rows
    /// r11/p13).
    ///
    /// That is exactly the arena-order scan it replaces (a later node only
    /// displaced the best one when strictly wider, and a `->` returned
    /// `None` wherever it sat), restricted through `by_start` to the nodes
    /// that can contain the read — every one starts between `stmt`'s start
    /// and the read's — and memoized per `(stmt, use_span)`.
    /// Every node whose span lies inside `span` (equal spans count), in
    /// start order — the `by_start` range scan, so a small span costs only
    /// the nodes it holds.
    pub(crate) fn nodes_within<'a>(
        &'a self,
        ast: &'a LoweredAst,
        span: Span,
    ) -> impl Iterator<Item = NodeId> + 'a {
        let lo = self.by_start.partition_point(|&(s, _)| s < span.0);
        let hi = self.by_start.partition_point(|&(s, _)| s < span.1.max(span.0 + 1));
        self.by_start[lo..hi.max(lo)]
            .iter()
            .map(|&(_, id)| id)
            .filter(move |&id| contains(span, ast.get(id).span()))
    }

    pub(crate) fn nested_section_owner(
        &self,
        ast: &LoweredAst,
        stmt: NodeId,
        use_span: Span,
    ) -> Option<NodeId> {
        if let Some(hit) = self.sections.borrow().get(&(stmt, use_span)) {
            return *hit;
        }
        let out = self.scan_nested_section_owner(ast, stmt, use_span);
        self.sections.borrow_mut().insert((stmt, use_span), out);
        out
    }

    fn scan_nested_section_owner(
        &self,
        ast: &LoweredAst,
        stmt: NodeId,
        use_span: Span,
    ) -> Option<NodeId> {
        let outer = ast.get(stmt).span();
        let holds = |b: &[NodeId]| b.iter().any(|&s| contains(ast.get(s).span(), use_span));
        let lo = self.by_start.partition_point(|&(s, _)| s < outer.0);
        let hi = self.by_start.partition_point(|&(s, _)| s <= use_span.0);
        let mut best: Option<(usize, NodeId)> = None;
        for &(_, id) in &self.by_start[lo..hi.max(lo)] {
            let n = ast.get(id);
            let sp = n.span();
            if id == stmt
                || !contains(outer, sp)
                || !contains(sp, use_span)
                || self.in_case_clause(sp)
                || ast.in_blocked_carrier(sp)
            {
                continue;
            }
            if matches!(n, Node::Lambda { .. }) {
                return None;
            }
            let width = sp.1 - sp.0;
            let better = best.is_none_or(|(bw, bid)| width > bw || (width == bw && id < bid));
            if better && statement_sections(ast, id).into_iter().any(holds) {
                best = Some((width, id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// [`Typer::clause_retries`] for `clause_span`, memoized.
    pub(crate) fn clause_retries(&self, typer: &Typer<'_>, ast: &LoweredAst, clause_span: Span) -> bool {
        if let Some(hit) = self.retries.borrow().get(&clause_span) {
            return *hit;
        }
        let out = typer.clause_retries(ast, clause_span);
        self.retries.borrow_mut().insert(clause_span, out);
        out
    }

    /// The write collector's events for `root` inside `region` — every node
    /// the per-call loop of [`Typer::local_reach`] used to match, in arena
    /// order, with the read-independent filters applied. `skip_defs` is the
    /// whole-file region's exclusion of `def` bodies.
    pub(crate) fn events(
        &self,
        ast: &LoweredAst,
        region: Span,
        skip_defs: bool,
        root: &str,
    ) -> Rc<[LocalEvent]> {
        let key = (region, skip_defs, root.to_string());
        if let Some(hit) = self.events.borrow().get(&key) {
            return hit.clone();
        }
        let out: Rc<[LocalEvent]> = self.collect_events(ast, region, skip_defs, root).into();
        self.events.borrow_mut().insert(key, out.clone());
        out
    }

    fn collect_events(
        &self,
        ast: &LoweredAst,
        region: Span,
        skip_defs: bool,
        root: &str,
    ) -> Vec<LocalEvent> {
        let in_region = |s: Span| {
            if !contains(region, s) || self.in_case_clause(s) || ast.in_blocked_carrier(s) {
                return false;
            }
            if self.lambda_spans.iter().any(|&l| contains(l, s)) {
                return false;
            }
            !(skip_defs && self.def_spans.iter().any(|&d| contains(d, s)))
        };
        // A guard is a narrowing, not a binding, so the `->` skip does not
        // apply to it — only the region does (see `local_reach`).
        let guards_here = |s: Span| {
            contains(region, s) && !self.in_case_clause(s) && !ast.in_blocked_carrier(s)
        };
        let reads_root = |i: NodeId| {
            matches!(ast.get(i), Node::LocalVariableRead { name, .. } if name == root)
        };
        let mut out = Vec::new();
        let Some(ids) = self.by_name.get(root) else {
            return out;
        };
        for &id in ids {
            let n = ast.get(id);
            // A write under `defined?` / `END` / `BEGIN` never runs in
            // sequence on the reference, so it contributes no value
            // (rigor-rs#153) — and the node is skipped for every arm.
            if ast.in_inert_carrier(n.span()) {
                continue;
            }
            match n {
                Node::LocalVariableWrite { name, value, span, .. } if name == root => {
                    if in_region(*span) {
                        out.push(LocalEvent::Write {
                            span: *span,
                            value_span: ast.get(*value).span(),
                            write: LocalWrite::Plain(*value),
                        });
                    }
                }
                Node::Loop { index, .. } => {
                    let spans: Vec<Span> = index
                        .iter()
                        .filter(|(n, s)| n == root && in_region(*s))
                        .map(|(_, s)| *s)
                        .collect();
                    if !spans.is_empty() {
                        out.push(LocalEvent::ForIndex(spans));
                    }
                }
                Node::LocalVariableOpWrite { name, value, span, .. }
                    if name == root && in_region(*span) =>
                {
                    out.push(LocalEvent::Write {
                        span: *span,
                        value_span: ast.get(*value).span(),
                        write: LocalWrite::Op(*value),
                    });
                }
                Node::MultiWrite { targets, value, span, .. }
                    if in_region(*span)
                        && targets.bound_names().iter().any(|(n, _)| n == root) =>
                {
                    out.push(LocalEvent::Write {
                        span: *span,
                        value_span: ast.get(*value).span(),
                        write: LocalWrite::Multi(*value),
                    });
                }
                Node::BeginRescue { clauses, span, .. } if in_region(*span) => {
                    let spans: Vec<Span> = clauses
                        .iter()
                        .filter(|c| c.bound_name.as_deref() == Some(root))
                        .map(|c| c.span)
                        .collect();
                    if !spans.is_empty() {
                        out.push(LocalEvent::RescueBinding(spans));
                    }
                }
                Node::Call { receiver, method, args, span, .. }
                    if guards_here(*span)
                        && is_guard_method(method)
                        && (receiver.is_some_and(reads_root)
                            || args.iter().copied().any(reads_root)) =>
                {
                    let exact = is_exact_guard_method(method)
                        && receiver.is_some_and(reads_root)
                        && matches!(args.as_slice(), [c] if matches!(ast.get(*c), Node::ConstantRead { .. }));
                    out.push(if exact { LocalEvent::ExactGuard } else { LocalEvent::Guard });
                }
                Node::Case { predicate, span, .. }
                    if guards_here(*span) && predicate.is_some_and(reads_root) =>
                {
                    out.push(LocalEvent::Guard);
                }
                _ => {}
            }
        }
        out
    }
}

impl<'i> Typer<'i> {
    /// The [`ReachIndex`] of `ast`, built on first use and memoized on the
    /// [`Typer`] per `ast` identity ([`LoweredAst::uid`], plus the arena
    /// length).
    pub(crate) fn reach_index(&self, ast: &LoweredAst) -> Rc<ReachIndex> {
        let key = (ast.uid() as usize, ast.len());
        if let Some((cached_key, idx)) = &*self.reach_index.borrow() {
            if *cached_key == key {
                return idx.clone();
            }
        }
        let idx = Rc::new(ReachIndex::build(ast));
        *self.reach_index.borrow_mut() = Some((key, idx.clone()));
        idx
    }
}
