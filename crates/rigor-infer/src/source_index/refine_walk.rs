//! The port of the reference's `RefineSelf` context walk
//! (`inference/refine_self.rb`) fused with the refine census' ownership
//! rules (`scope_indexer.rb` — `record_literal_target_refine` /
//! `record_deferred_refine` / `account_other_refine` /
//! `record_refine_block`, rigor-rs#446). For every `refine(T) { … }` call a
//! file holds, the walk answers:
//!
//! * which module it refines FOR — a module body (`refine` is a module's own
//!   method there), a `def self.x` or `def` inside that module's
//!   `class << self` (its own methods), or a keeps-self block under either,
//!   yields the module's name; a `def M.x` or `define_singleton_method`
//!   block yields the same module but with an unreadable target; an
//!   instance `def`, a `define_method` block, a `def <other>.x`, a lambda,
//!   a non-keeps-self block, an eval or `Module.new` body, or any of those
//!   inside a class yields the wildcard `*` the census records against every
//!   `using`; a class body, `class << x` or `Class.new`/`Struct.new`/
//!   `Data.define` body records nothing (a `refine` where `self` is a class
//!   is the class's own method, #1689); and a top-level `refine` records
//!   rows under `""`, which no `using` ever activates;
//! * what its BLOCK puts in effect (`record_refine_block`): the charged
//!   owner's names — `Some(module)` — over the block's span, or the
//!   wildcard `*` — `None` — for a context the walk cannot name (the
//!   wildcard name is opaque: the block declines every declined rule
//!   inside it). A `refine` nested under another `refine`'s block marks the
//!   outer body incomplete and records a wildcard-owned activation of its
//!   own — the census' `:nested`, never a table row.
//!
//! Every place the port cannot tell one context from the next records the
//! wildcard row — the census' own direction, and `check`'s safe side
//! (declining more, never less).

use std::collections::HashSet;

use rigor_parse::ast::{
    LoweredAst, Node, NodeId, RefineOnlyDefReceiver, RefineOnlyKind, RefineOnlyScope, Span,
};
use rigor_parse::object_effects_tables::REFINE_SELF_ITERATORS as KEEPS_SELF_METHODS;

use super::Refinement;

/// The refinement rows and activation regions one file contributes.
pub struct RefineScan {
    /// `module name -> its refinement rows` for the modules this file
    /// declares (own-method and targets-wildcard rows alike).
    pub(crate) rows: Vec<(String, Refinement)>,
    /// A `refine` sat in a context the walk cannot name — the census'
    /// `{*:{*:[*]}}` row, which makes every in-effect module opaque: every
    /// `using`/`refined` region in the project then declines every
    /// refinement-declined rule.
    pub(crate) global_wildcard: bool,
    /// `(block span, charged owner)` for every `refine … {}` that records a
    /// refine-block activation — `None` when the owner is the wildcard
    /// (the `*` name is opaque: everything inside the block declines).
    pub block_regions: Vec<(Span, Option<String>)>,
}

/// The wildcard owner name (`RefineCensus.wildcard` / `REFINEMENT_WILDCARD`).
const WILDCARD: &str = "*";

/// The walk's `self` context — the port of `RefineSelf::Context`'s relevant
/// fields. `census` is the port's walk state: calls inside a `def` body (or a
/// refine body) are charged by the reference's `census_scan` rather than the
/// module-body `walk_methods_and_def_nodes` (the two differ for a refine call
/// without a literal block).
#[derive(Clone)]
struct Ctx {
    kind: CtxKind,
    census: bool,
    /// The reference's `census_scan(..., refine_body: true)` flag: inside a
    /// canonical refine body a nested `refine` call is `:nested` (no row)
    /// rather than a targets-wildcard (rigor-rs#1356).
    refine_body: bool,
}

#[derive(Clone)]
enum CtxKind {
    /// File top level (`MAIN`): a `refine` here records under `""`.
    Top,
    /// A module's own body context — `here` is the module, its instance side
    /// is the wildcard: a `refine` here records real `T -> names` rows for
    /// the module when not inside a method body.
    Named(String),
    /// A named module's own singleton method body (`def self.x`, a `def`
    /// inside its `class << self`, or a keeps-self block under either):
    /// `here` is the module, `own_method` true, `deferred` true.
    NamedMethod(String),
    /// A context charged to `name` whose target the census cannot read:
    /// `def M.x`, a `define_singleton_method` block, or `define_method` in a
    /// module's `class << self` — the `{*:{*:[name]}}` row.
    WildNamed(String),
    /// A `class << self` body of `name` — `self` is the class object: a
    /// `refine` here is a DSL (records nothing), but its `def`s are the
    /// module's own methods.
    Singleton(String),
    /// The wildcard context (`here` and `literal` the wildcard).
    Wild,
    /// A class's own context — `class`, `Class.new`, `Struct.new`,
    /// `Data.define` bodies: a `refine` is a DSL, nothing (its `self` is a
    /// class, and `Class` undefines `refine`, so the call is the class's
    /// own method, #1689) — and so is every method inside it, whose `self`
    /// is a class or one of its instances, never a module the census could
    /// charge.
    Classy,
    /// A class context whose INSTANCE side is the wildcard — a
    /// `class X < Module` body: a `refine` directly here is still the DSL
    /// (nothing), but the methods inside run on an object the walk cannot
    /// name, so a `refine` in them charges the global wildcard.
    ClassyWild,
    /// A `class << <non-self>` body (or `class << self` under a wildcard
    /// context): `here` is the class, `literal` the wildcard, instance side
    /// the wildcard.
    SingletonWild,
    /// A top-level `class << self` body: `here` is the class, `literal` and
    /// instance side `MAIN`.
    SingletonTop,
    /// The refinement itself (`RefineSelf::REFINEMENT`): a `refine` call or
    /// `:refine` literal here is `:nested` (no row). Entered by a `def self.x`
    /// inside a refine body.
    Refinement,
}

impl Ctx {
    fn new(kind: CtxKind) -> Self {
        Self {
            kind,
            census: false,
            refine_body: false,
        }
    }

    fn at(kind: CtxKind, census: bool) -> Self {
        Self {
            kind,
            census,
            refine_body: false,
        }
    }

    fn with_refine_body(kind: CtxKind, census: bool, refine_body: bool) -> Self {
        Self {
            kind,
            census,
            refine_body,
        }
    }
}

// `RefineSelf::CORE_ITERATORS` — the core iteration methods whose block
// keeps the caller's `self` when the receiver is a literal this file holds
// (`refine_self.rb`), generated as `REFINE_SELF_ITERATORS`. The reference also
// keeps `self` for a literal-BOUND named receiver; the port cannot read that
// binding, so a named receiver declines to the wildcard context — the safe
// direction.

/// The calls whose block the walk cannot keep `self` through at all —
/// `SELF_REBINDING_EVAL_CALLS` + `INSTANCE_EVAL_CALLS`.
const EVAL_BLOCK_CALLS: &[&str] = &[
    "class_eval",
    "module_eval",
    "class_exec",
    "module_exec",
    "instance_eval",
    "instance_exec",
];

/// `RefineCensus::SEND_CALLS`.
const SEND_CALLS: &[&str] = &["send", "__send__", "public_send"];

/// `RefineCensus::NAMING_CALLS` — the other calls whose String argument may
/// hold `refine` as a method name.
const NAMING_CALLS: &[&str] = &[
    "method",
    "public_method",
    "singleton_method",
    "instance_method",
    "public_instance_method",
    "define_method",
    "define_singleton_method",
    "alias_method",
];

/// `ScopeIndexer::COMPARISON_OPERATORS` — a `:refine` symbol compared is
/// inert data, never a method name a call runs.
const COMPARISON_OPERATORS: &[&str] = &["==", "!=", "==="];

/// Scan `ast` for every `refine` call's census row and block region.
pub fn scan_refinements(ast: &LoweredAst) -> RefineScan {
    let mut scan = RefineScan {
        rows: Vec::new(),
        global_wildcard: false,
        block_regions: Vec::new(),
    };
    let mut prefix: Vec<String> = Vec::new();
    let mut seen: HashSet<NodeId> = HashSet::new();
    walk(
        ast,
        ast.root(),
        &Ctx::new(CtxKind::Top),
        &mut prefix,
        &mut scan,
        &mut seen,
    );
    scan
}

fn walk(
    ast: &LoweredAst,
    id: NodeId,
    ctx: &Ctx,
    prefix: &mut Vec<String>,
    scan: &mut RefineScan,
    seen: &mut HashSet<NodeId>,
) {
    match ast.get(id) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                walk(ast, child, ctx, prefix, scan, seen);
            }
        }
        Node::ModuleDef { name, body, .. } => {
            if name.is_empty() {
                let inner = Ctx::at(CtxKind::Wild, ctx.census);
                for &child in body {
                    walk(ast, child, &inner, prefix, scan, seen);
                }
                return;
            }
            let qualified = qualify_ctx(prefix, name);
            prefix.push(name.clone());
            let inner = Ctx::at(CtxKind::Named(qualified), ctx.census);
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
            prefix.pop();
        }
        Node::ClassDef {
            name,
            body,
            module_superclass,
            superclass_expr,
            ..
        } => {
            // A superclass expression runs where the `class` keyword is, and
            // the reference census scans it with the parent context
            // (rigor-rs#1356).
            if let Some(sc) = superclass_expr {
                let sc_ctx = Ctx::with_refine_body(ctx.kind.clone(), true, false);
                walk(ast, *sc, &sc_ctx, prefix, scan, seen);
            }
            let pushed = !name.is_empty();
            if pushed {
                prefix.push(name.clone());
            }
            let kind = if *module_superclass {
                CtxKind::ClassyWild
            } else {
                CtxKind::Classy
            };
            let inner = Ctx::at(kind, ctx.census);
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
            if pushed {
                prefix.pop();
            }
        }
        Node::Definition {
            is_singleton_class: true,
            singleton_operand,
            body,
            ..
        } => {
            // The `class << expr` operand runs in the enclosing context.
            if let Some(op) = singleton_operand {
                let op_ctx = Ctx::with_refine_body(ctx.kind.clone(), ctx.census, false);
                walk(ast, *op, &op_ctx, prefix, scan, seen);
            }
            let self_op = matches!(
                singleton_operand.map(|op| ast.get(op)),
                Some(Node::SelfExpr { .. })
                    | Some(Node::RefineOnly {
                        kind: RefineOnlyKind::SelfExpr,
                        ..
                    })
            );
            let inner_kind = if !self_op {
                CtxKind::SingletonWild
            } else {
                match &ctx.kind {
                    CtxKind::Named(owner) => CtxKind::Singleton(owner.clone()),
                    CtxKind::Classy
                    | CtxKind::ClassyWild
                    | CtxKind::Singleton(_)
                    | CtxKind::SingletonWild
                    | CtxKind::SingletonTop => CtxKind::Classy,
                    CtxKind::Top => CtxKind::SingletonTop,
                    CtxKind::Wild
                    | CtxKind::WildNamed(_)
                    | CtxKind::Refinement => CtxKind::SingletonWild,
                    CtxKind::NamedMethod(_) => CtxKind::SingletonWild,
                }
            };
            let inner = Ctx::at(inner_kind, ctx.census);
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        Node::Definition {
            name: Some(_),
            body,
            param_defaults,
            ..
        } => {
            let inner_kind = match &ctx.kind {
                CtxKind::Singleton(owner) if !ctx.refine_body => {
                    CtxKind::NamedMethod(owner.clone())
                }
                CtxKind::Classy => CtxKind::Classy,
                CtxKind::SingletonTop => CtxKind::Top,
                _ => CtxKind::Wild,
            };
            let inner = Ctx::at(inner_kind, true);
            for &d in param_defaults {
                walk(ast, d, &inner, prefix, scan, seen);
            }
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        Node::Definition {
            singleton_name: Some(_),
            body,
            param_defaults,
            ..
        } => {
            let inner_kind = match &ctx.kind {
                CtxKind::Named(_)
                | CtxKind::NamedMethod(_)
                | CtxKind::WildNamed(_)
                    if ctx.refine_body =>
                {
                    CtxKind::Refinement
                }
                CtxKind::Named(owner) => CtxKind::NamedMethod(owner.clone()),
                CtxKind::Singleton(_)
                | CtxKind::Classy
                | CtxKind::ClassyWild
                | CtxKind::SingletonWild
                | CtxKind::SingletonTop => CtxKind::Classy,
                CtxKind::Top => CtxKind::Top,
                CtxKind::Refinement => CtxKind::Refinement,
                _ => CtxKind::Wild,
            };
            let inner = Ctx::at(inner_kind, true);
            for &d in param_defaults {
                walk(ast, d, &inner, prefix, scan, seen);
            }
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        Node::Definition {
            receiver_def_name: Some(_),
            def_receiver_path,
            body,
            param_defaults,
            ..
        } => {
            let matches_owner = |owner: &str| {
                def_receiver_path.as_deref().is_some_and(|path| {
                    !path.contains("::") && owner.rsplit("::").next() == Some(path)
                })
            };
            let inner_kind = if ctx.refine_body {
                match &ctx.kind {
                    CtxKind::Named(owner)
                    | CtxKind::NamedMethod(owner)
                    | CtxKind::WildNamed(owner)
                        if matches_owner(owner) =>
                    {
                        CtxKind::Refinement
                    }
                    _ => CtxKind::Wild,
                }
            } else {
                match &ctx.kind {
                    CtxKind::Named(owner) if matches_owner(owner) => {
                        CtxKind::WildNamed(owner.clone())
                    }
                    _ => CtxKind::Wild,
                }
            };
            let inner = Ctx::at(inner_kind, true);
            for &d in param_defaults {
                walk(ast, d, &inner, prefix, scan, seen);
            }
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        Node::Lambda {
            body,
            param_defaults,
            ..
        } => {
            let inner = Ctx::with_refine_body(CtxKind::Wild, ctx.census, ctx.refine_body);
            for &d in param_defaults {
                walk(ast, d, &inner, prefix, scan, seen);
            }
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        Node::Call { .. } => {
            if let Some(parts) = call_parts(ast, id) {
                walk_call(ast, &parts, ctx, prefix, scan, seen);
            }
        }
        Node::RefineOnly { kind, .. } => match kind {
            RefineOnlyKind::Symbol { value } => {
                if value == "refine" && seen.insert(id) {
                    record_self_literal(scan, ctx);
                }
            }
            RefineOnlyKind::Children { body } => {
                for &child in body {
                    walk(ast, child, ctx, prefix, scan, seen);
                }
            }
            RefineOnlyKind::Hash {
                elements,
                assoc_keys,
            } => {
                for &key in assoc_keys {
                    seen.insert(key);
                }
                for &child in elements {
                    walk(ast, child, ctx, prefix, scan, seen);
                }
            }
            RefineOnlyKind::Call { .. } => {
                if let Some(parts) = call_parts(ast, id) {
                    walk_call(ast, &parts, ctx, prefix, scan, seen);
                }
            }
            RefineOnlyKind::Scope {
                scope,
                operand,
                body,
                param_defaults,
                ..
            } => {
                walk_refine_only_scope(
                    ast,
                    scope,
                    *operand,
                    body,
                    param_defaults,
                    ctx,
                    prefix,
                    scan,
                    seen,
                );
            }
            RefineOnlyKind::LocalWrite { value, .. } => {
                if let Some(value) = value {
                    walk(ast, *value, ctx, prefix, scan, seen);
                }
            }
            RefineOnlyKind::StringLit { .. }
            | RefineOnlyKind::InterpolatedString { .. }
            | RefineOnlyKind::Constant { .. }
            | RefineOnlyKind::SelfExpr
            | RefineOnlyKind::Undef { .. }
            | RefineOnlyKind::Other => {}
        },
        Node::HashLit {
            elements,
            assoc_keys,
            ..
        } => {
            for &key in assoc_keys {
                seen.insert(key);
            }
            for &child in elements {
                walk(ast, child, ctx, prefix, scan, seen);
            }
        }
        Node::SymbolLit { value, .. } if value == "refine" => {
            if seen.insert(id) {
                record_self_literal(scan, ctx);
            }
        }
        other => {
            let mut kids = Vec::new();
            child_ids(other, &mut kids);
            for child in kids {
                walk(ast, child, ctx, prefix, scan, seen);
            }
        }
    }
}

/// The call-shaped fields `walk` reads, shared by `Node::Call` and the
/// refine-scan-only call under a `defined?` operand.
struct CallParts<'a> {
    receiver: Option<NodeId>,
    method: &'a str,
    args: &'a [NodeId],
    has_block: bool,
    block_span: Option<Span>,
    block_body: &'a [NodeId],
    block_param_defaults: &'a [NodeId],
}

fn call_parts<'a>(ast: &'a LoweredAst, id: NodeId) -> Option<CallParts<'a>> {
    match ast.get(id) {
        Node::Call {
            receiver,
            method,
            args,
            has_block,
            block_span,
            block_body,
            block_param_defaults,
            ..
        } => Some(CallParts {
            receiver: *receiver,
            method: method.as_str(),
            args: args.as_slice(),
            has_block: *has_block,
            block_span: *block_span,
            block_body: block_body.as_slice(),
            block_param_defaults: block_param_defaults.as_slice(),
        }),
        Node::RefineOnly {
            kind:
                RefineOnlyKind::Call {
                    receiver,
                    method,
                    args,
                    block_body,
                    block_param_defaults,
                    has_block,
                    block_span,
                    ..
                },
            ..
        } => Some(CallParts {
            receiver: *receiver,
            method: method.as_str(),
            args: args.as_slice(),
            has_block: *has_block,
            block_span: *block_span,
            block_body: block_body.as_slice(),
            block_param_defaults: block_param_defaults.as_slice(),
        }),
        _ => None,
    }
}

fn walk_call(
    ast: &LoweredAst,
    p: &CallParts<'_>,
    ctx: &Ctx,
    prefix: &mut Vec<String>,
    scan: &mut RefineScan,
    seen: &mut HashSet<NodeId>,
) {
    scan_call_literals(ast, scan, seen, p, ctx, prefix);

    let self_call = matches!(
        p.receiver.map(|r| ast.get(r)),
        None | Some(Node::SelfExpr { .. })
            | Some(Node::RefineOnly {
                kind: RefineOnlyKind::SelfExpr,
                ..
            })
    );

    if p.method == "refine" && self_call && p.block_span.is_some() {
        let span = p.block_span.unwrap();
        walk_refine_literal_block(ast, p, span, ctx, prefix, scan, seen);
        return;
    }
    if p.method == "refine" && self_call && p.has_block {
        // A block-pass `refine(T, &b)`: the module-body walk's
        // `account_other_refine` treats a non-BlockNode block as `:raises` and
        // records nothing; the census accepts any non-nil block and charges a
        // targets-wildcard unless it is nested in a refine body
        // (rigor-rs#1346, #1356).
        if ctx.census && !ctx.refine_body && !matches!(ctx.kind, CtxKind::Refinement) {
            match &ctx.kind {
                CtxKind::Named(owner)
                | CtxKind::NamedMethod(owner)
                | CtxKind::WildNamed(owner) => record_targets_wildcard(scan, owner),
                CtxKind::Wild => scan.global_wildcard = true,
                _ => {}
            }
        }
        if let Some(recv) = p.receiver {
            walk(ast, recv, ctx, prefix, scan, seen);
        }
        for &arg in p.args {
            walk(ast, arg, ctx, prefix, scan, seen);
        }
        for &child in p.block_body {
            walk(ast, child, ctx, prefix, scan, seen);
        }
        return;
    }

    if let Some(recv) = p.receiver {
        walk(ast, recv, ctx, prefix, scan, seen);
    }
    for &arg in p.args {
        walk(ast, arg, ctx, prefix, scan, seen);
    }
    if p.block_span.is_some() {
        let mut block_ctx = block_context(ast, p.receiver, p.method, ctx);
        block_ctx.census = ctx.census;
        block_ctx.refine_body = ctx.refine_body;
        for &d in p.block_param_defaults {
            walk(ast, d, &block_ctx, prefix, scan, seen);
        }
        for &child in p.block_body {
            walk(ast, child, &block_ctx, prefix, scan, seen);
        }
    } else {
        for &child in p.block_body {
            walk(ast, child, ctx, prefix, scan, seen);
        }
    }
}

fn walk_refine_literal_block(
    ast: &LoweredAst,
    p: &CallParts<'_>,
    span: Span,
    ctx: &Ctx,
    prefix: &mut Vec<String>,
    scan: &mut RefineScan,
    seen: &mut HashSet<NodeId>,
) {
    let walk_inner = |ast: &LoweredAst,
                      inner: &Ctx,
                      prefix: &mut Vec<String>,
                      scan: &mut RefineScan,
                      seen: &mut HashSet<NodeId>| {
        for &d in p.block_param_defaults {
            walk(ast, d, inner, prefix, scan, seen);
        }
        for &child in p.block_body {
            walk(ast, child, inner, prefix, scan, seen);
        }
    };
    match &ctx.kind {
        CtxKind::Classy
        | CtxKind::ClassyWild
        | CtxKind::Singleton(_)
        | CtxKind::SingletonWild
        | CtxKind::SingletonTop => {
            // The class's own `refine` DSL: nothing records, nothing
            // activates; the body still scans for nested literals.
            let inner = Ctx::with_refine_body(ctx.kind.clone(), ctx.census, ctx.refine_body);
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        _ if ctx.refine_body || matches!(ctx.kind, CtxKind::Refinement) => {
            // `census_call`'s `:nested` arm: a self `refine` in a refine body
            // (or on the refinement itself) records no row; its block is still
            // an activation for the context's module and is scanned.
            let owner = match &ctx.kind {
                CtxKind::Named(owner)
                | CtxKind::NamedMethod(owner)
                | CtxKind::WildNamed(owner) => Some(owner.clone()),
                _ => None,
            };
            scan.block_regions.push((span, owner));
            let inner = refine_body_ctx(ctx);
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        CtxKind::Named(owner) if !ctx.census => {
            let readable = refine_target(ast, p.args).is_some();
            push_full_refine(ast, owner, p.args, p.block_body, span, scan);
            let inner = if readable {
                Ctx::with_refine_body(CtxKind::Named(owner.clone()), true, true)
            } else {
                Ctx::with_refine_body(CtxKind::Named(owner.clone()), false, false)
            };
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        CtxKind::NamedMethod(owner) => {
            if refine_target(ast, p.args).is_some() {
                push_full_refine(ast, owner, p.args, p.block_body, span, scan);
                let inner = Ctx::with_refine_body(CtxKind::Named(owner.clone()), true, true);
                walk_inner(ast, &inner, prefix, scan, seen);
            } else {
                // An own-method refine with an unreadable target charges the
                // targets-wildcard (rigor-rs#1356).
                record_targets_wildcard(scan, owner);
                scan.block_regions.push((span, Some(owner.clone())));
                let inner = Ctx::with_refine_body(CtxKind::Named(owner.clone()), true, false);
                walk_inner(ast, &inner, prefix, scan, seen);
            }
        }
        CtxKind::Named(owner) => {
            record_targets_wildcard(scan, owner);
            scan.block_regions.push((span, Some(owner.clone())));
            let inner = Ctx::with_refine_body(CtxKind::Named(owner.clone()), true, false);
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        CtxKind::WildNamed(owner) => {
            let readable = refine_target(ast, p.args).is_some();
            record_targets_wildcard(scan, owner);
            scan.block_regions.push((span, Some(owner.clone())));
            let inner = Ctx::with_refine_body(
                CtxKind::Named(owner.clone()),
                true,
                !ctx.census && readable,
            );
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        CtxKind::Wild => {
            scan.global_wildcard = true;
            scan.block_regions.push((span, None));
            let inner = Ctx::with_refine_body(CtxKind::Wild, true, !ctx.census);
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        CtxKind::Top => {
            scan.block_regions.push((span, None));
            let inner = Ctx::with_refine_body(CtxKind::Top, true, !ctx.census);
            walk_inner(ast, &inner, prefix, scan, seen);
        }
        CtxKind::Refinement => {
            scan.block_regions.push((span, None));
            let inner = refine_body_ctx(ctx);
            walk_inner(ast, &inner, prefix, scan, seen);
        }
    }
}

/// The context inside a refine block (`RefineSelf.refinement_body(parent)`),
/// mapped to the port's context kinds.
fn refine_body_ctx(ctx: &Ctx) -> Ctx {
    let kind = match &ctx.kind {
        CtxKind::Named(owner)
        | CtxKind::NamedMethod(owner)
        | CtxKind::WildNamed(owner) => CtxKind::Named(owner.clone()),
        CtxKind::Singleton(owner) => CtxKind::Singleton(owner.clone()),
        other => other.clone(),
    };
    Ctx::with_refine_body(kind, ctx.census, ctx.refine_body)
}

#[allow(clippy::too_many_arguments)]
fn walk_refine_only_scope(
    ast: &LoweredAst,
    scope: &RefineOnlyScope,
    operand: Option<NodeId>,
    body: &[NodeId],
    param_defaults: &[NodeId],
    ctx: &Ctx,
    prefix: &mut Vec<String>,
    scan: &mut RefineScan,
    seen: &mut HashSet<NodeId>,
) {
    match scope {
        RefineOnlyScope::Def { receiver, .. } => {
            let inner_kind = match receiver {
                RefineOnlyDefReceiver::Instance => match &ctx.kind {
                    CtxKind::Singleton(owner) if !ctx.refine_body => {
                        CtxKind::NamedMethod(owner.clone())
                    }
                    CtxKind::Classy => CtxKind::Classy,
                    CtxKind::SingletonTop => CtxKind::Top,
                    _ => CtxKind::Wild,
                },
                RefineOnlyDefReceiver::SelfReceiver => match &ctx.kind {
                    CtxKind::Named(_)
                    | CtxKind::NamedMethod(_)
                    | CtxKind::WildNamed(_)
                        if ctx.refine_body =>
                    {
                        CtxKind::Refinement
                    }
                    CtxKind::Named(owner) => CtxKind::NamedMethod(owner.clone()),
                    CtxKind::Singleton(_)
                    | CtxKind::Classy
                    | CtxKind::ClassyWild
                    | CtxKind::SingletonWild
                    | CtxKind::SingletonTop => CtxKind::Classy,
                    CtxKind::Top => CtxKind::Top,
                    CtxKind::Refinement => CtxKind::Refinement,
                    _ => CtxKind::Wild,
                },
                RefineOnlyDefReceiver::Other {
                    def_receiver_path, ..
                } => {
                    let matches_owner = |owner: &str| {
                        def_receiver_path.as_deref().is_some_and(|path| {
                            !path.contains("::") && owner.rsplit("::").next() == Some(path)
                        })
                    };
                    if ctx.refine_body {
                        match &ctx.kind {
                            CtxKind::Named(owner)
                            | CtxKind::NamedMethod(owner)
                            | CtxKind::WildNamed(owner)
                                if matches_owner(owner) =>
                            {
                                CtxKind::Refinement
                            }
                            _ => CtxKind::Wild,
                        }
                    } else {
                        match &ctx.kind {
                            CtxKind::Named(owner) if matches_owner(owner) => {
                                CtxKind::WildNamed(owner.clone())
                            }
                            _ => CtxKind::Wild,
                        }
                    }
                }
            };
            let inner = Ctx::at(inner_kind, true);
            for &d in param_defaults {
                walk(ast, d, &inner, prefix, scan, seen);
            }
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        RefineOnlyScope::Class { module_superclass } => {
            if let Some(sc) = operand {
                let sc_ctx = Ctx::with_refine_body(ctx.kind.clone(), true, false);
                walk(ast, sc, &sc_ctx, prefix, scan, seen);
            }
            let kind = if *module_superclass {
                CtxKind::ClassyWild
            } else {
                CtxKind::Classy
            };
            let inner = Ctx::at(kind, ctx.census);
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        RefineOnlyScope::Module { name } => {
            if name.is_empty() {
                let inner = Ctx::at(CtxKind::Wild, ctx.census);
                for &child in body {
                    walk(ast, child, &inner, prefix, scan, seen);
                }
            } else {
                let qualified = qualify_ctx(prefix, name);
                prefix.push(name.clone());
                let inner = Ctx::at(CtxKind::Named(qualified), ctx.census);
                for &child in body {
                    walk(ast, child, &inner, prefix, scan, seen);
                }
                prefix.pop();
            }
        }
        RefineOnlyScope::SingletonClass { of_self } => {
            if let Some(op) = operand {
                let op_ctx = Ctx::with_refine_body(ctx.kind.clone(), ctx.census, false);
                walk(ast, op, &op_ctx, prefix, scan, seen);
            }
            let inner_kind = if !*of_self {
                CtxKind::SingletonWild
            } else {
                match &ctx.kind {
                    CtxKind::Named(owner) => CtxKind::Singleton(owner.clone()),
                    CtxKind::Classy
                    | CtxKind::ClassyWild
                    | CtxKind::Singleton(_)
                    | CtxKind::SingletonWild
                    | CtxKind::SingletonTop => CtxKind::Classy,
                    CtxKind::Top => CtxKind::SingletonTop,
                    CtxKind::Wild
                    | CtxKind::WildNamed(_)
                    | CtxKind::Refinement => CtxKind::SingletonWild,
                    CtxKind::NamedMethod(_) => CtxKind::SingletonWild,
                }
            };
            let inner = Ctx::at(inner_kind, ctx.census);
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
        RefineOnlyScope::Lambda => {
            let inner = Ctx::with_refine_body(CtxKind::Wild, ctx.census, ctx.refine_body);
            for &d in param_defaults {
                walk(ast, d, &inner, prefix, scan, seen);
            }
            for &child in body {
                walk(ast, child, &inner, prefix, scan, seen);
            }
        }
    }
}

fn refine_target(ast: &LoweredAst, args: &[NodeId]) -> Option<String> {
    if args.len() != 1 {
        return None;
    }
    match args.first().map(|a| ast.get(*a)) {
        Some(Node::ConstantRead { name, .. }) => {
            Some(name.trim_start_matches(':').to_string())
        }
        Some(Node::RefineOnly {
            kind: RefineOnlyKind::Constant { name, .. },
            ..
        }) => Some(name.trim_start_matches(':').to_string()),
        _ => None,
    }
}

fn push_full_refine(
    ast: &LoweredAst,
    owner: &str,
    args: &[NodeId],
    block_body: &[NodeId],
    span: Span,
    scan: &mut RefineScan,
) {
    // `refine_target` reads exactly one argument — any other arity, or a
    // non-constant, is the class-wildcard row.
    let target = refine_target(ast, args);
    let (names, names_wildcard) = refine_body_names(ast, block_body);
    scan.rows.push((
        owner.to_string(),
        Refinement {
            target,
            names,
            names_wildcard,
        },
    ));
    scan.block_regions
        .push((span, Some(owner.to_string())));
}

/// `{"*" => {"*" => [owner]}}`: some `refine` of `owner` is unreadable.
fn record_targets_wildcard(scan: &mut RefineScan, owner: &str) {
    if owner == WILDCARD {
        scan.global_wildcard = true;
        return;
    }
    scan.rows.push((
        owner.to_string(),
        Refinement {
            target: None,
            names: Vec::new(),
            names_wildcard: true,
        },
    ));
}

/// A `:refine` literal charged to the walk's `self` (the reference's
/// `census_symbol` / `census_literal_argument` with `literal_target == :self`).
fn record_self_literal(scan: &mut RefineScan, ctx: &Ctx) {
    match &ctx.kind {
        // `context.literal == CLASS`: a literal on a plain class is data.
        CtxKind::Classy | CtxKind::ClassyWild | CtxKind::Refinement => {}
        CtxKind::Named(owner)
        | CtxKind::NamedMethod(owner)
        | CtxKind::WildNamed(owner)
        | CtxKind::Singleton(owner) => record_targets_wildcard(scan, owner),
        CtxKind::Top
        | CtxKind::Wild
        | CtxKind::SingletonWild
        | CtxKind::SingletonTop => scan.global_wildcard = true,
    }
}

#[derive(Clone, Copy)]
enum LitTarget {
    SelfCtx,
    Receiver,
    Unknown,
}

fn literal_target(self_receiver: bool, method: &str) -> LitTarget {
    if SEND_CALLS.contains(&method) || EVAL_BLOCK_CALLS.contains(&method) {
        if self_receiver {
            LitTarget::SelfCtx
        } else {
            LitTarget::Receiver
        }
    } else if method == "eval" {
        if self_receiver {
            LitTarget::SelfCtx
        } else {
            LitTarget::Unknown
        }
    } else {
        LitTarget::SelfCtx
    }
}

/// The reference's `census_literal_arguments`: inspect a call's arguments for
/// a `:refine` Symbol or (for send/eval/naming calls) a String holding the
/// word `refine`, and charge a targets-wildcard for the target it names.
fn scan_call_literals(
    ast: &LoweredAst,
    scan: &mut RefineScan,
    seen: &mut HashSet<NodeId>,
    p: &CallParts<'_>,
    ctx: &Ctx,
    prefix: &[String],
) {
    let receiver = p.receiver;
    let method = p.method;
    let args = p.args;
    if args.is_empty() {
        return;
    }
    if COMPARISON_OPERATORS.contains(&method) {
        // A compared `:refine` is inert data; the reference returns after
        // marking it seen.
        if let Some(&first) = args.first() {
            if is_refine_symbol(ast, first) {
                seen.insert(first);
            }
        }
        return;
    }
    let strings = method == "eval"
        || EVAL_BLOCK_CALLS.contains(&method)
        || SEND_CALLS.contains(&method)
        || NAMING_CALLS.contains(&method);
    if !strings && !args.iter().any(|&a| is_refine_symbol(ast, a)) {
        return;
    }
    let self_receiver = matches!(
        receiver.map(|r| ast.get(r)),
        None | Some(Node::SelfExpr { .. })
            | Some(Node::RefineOnly {
                kind: RefineOnlyKind::SelfExpr,
                ..
            })
    );
    let target = literal_target(self_receiver, method);
    for &arg in args {
        let matches = is_refine_symbol(ast, arg)
            || (strings && is_refine_string(ast, arg));
        if !matches || !seen.insert(arg) {
            continue;
        }
        match target {
            LitTarget::SelfCtx => record_self_literal(scan, ctx),
            LitTarget::Unknown => scan.global_wildcard = true,
            LitTarget::Receiver => {
                let owners = receiver
                    .map(|r| receiver_candidates(ast, r, prefix))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![WILDCARD.to_string()]);
                for owner in owners {
                    record_targets_wildcard(scan, &owner);
                }
            }
        }
    }
}

fn is_refine_symbol(ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        Node::SymbolLit { value, .. } => value == "refine",
        Node::RefineOnly {
            kind: RefineOnlyKind::Symbol { value },
            ..
        } => value == "refine",
        _ => false,
    }
}

/// `RefineCensus.refine_string?` — a String literal (or a heredoc's literal
/// part, or an interpolated string's literal part) holding the word `refine`.
fn is_refine_string(ast: &LoweredAst, id: NodeId) -> bool {
    match ast.get(id) {
        Node::StringLit { value, .. } => refine_word_in(value.as_bytes()),
        Node::RefineOnly {
            kind: RefineOnlyKind::StringLit { value },
            ..
        } => refine_word_in(value.as_bytes()),
        Node::InterpolatedString { parts, .. } => parts.iter().any(|&p| match ast.get(p) {
            Node::StringLit { value, .. } => refine_word_in(value.as_bytes()),
            Node::InterpolatedString { .. } => is_refine_string(ast, p),
            _ => false,
        }),
        Node::RefineOnly {
            kind: RefineOnlyKind::InterpolatedString { parts },
            ..
        } => parts.iter().any(|&p| match ast.get(p) {
            Node::RefineOnly {
                kind: RefineOnlyKind::StringLit { value },
                ..
            } => refine_word_in(value.as_bytes()),
            Node::RefineOnly {
                kind: RefineOnlyKind::InterpolatedString { .. },
                ..
            } => is_refine_string(ast, p),
            _ => false,
        }),
        _ => false,
    }
}

fn refine_word_in(bytes: &[u8]) -> bool {
    const WORD: &[u8] = b"refine";
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i + WORD.len() <= bytes.len() {
        if &bytes[i..i + WORD.len()] == WORD
            && (i == 0 || !is_word(bytes[i - 1]))
            && (i + WORD.len() == bytes.len() || !is_word(bytes[i + WORD.len()]))
        {
            return true;
        }
        i += 1;
    }
    false
}

/// `ScopeIndexer.constant_receiver_candidates` for the port's lexical prefix.
fn receiver_candidates(ast: &LoweredAst, id: NodeId, prefix: &[String]) -> Vec<String> {
    let (name, rooted, dynamic_base) = match ast.get(id) {
        Node::ConstantRead {
            name,
            rooted,
            dynamic_base,
            ..
        } => (name.as_ref(), *rooted, *dynamic_base),
        Node::RefineOnly {
            kind:
                RefineOnlyKind::Constant {
                    name,
                    rooted,
                    dynamic_base,
                    ..
                },
            ..
        } => (name.as_str(), *rooted, *dynamic_base),
        _ => return Vec::new(),
    };
    if dynamic_base {
        return Vec::new();
    }
    let written = name.trim_start_matches("::");
    if written.is_empty() {
        return Vec::new();
    }
    if rooted {
        return vec![written.to_string()];
    }
    let mut out = Vec::new();
    for i in (1..=prefix.len()).rev() {
        let mut parts = prefix[..i].to_vec();
        parts.push(written.to_string());
        out.push(parts.join("::"));
    }
    out.push(written.to_string());
    out
}

/// The context a call's block body runs in — `RefineSelf.block`'s
/// `keeps_self?` / `method_block?` / `meta_new_body` / `eval_body`
/// branches, with the port's unreadable cases declining to [`CtxKind::Wild`].
fn block_context(
    ast: &LoweredAst,
    receiver: Option<NodeId>,
    method: &str,
    ctx: &Ctx,
) -> Ctx {
    if method == "refine" {
        return refine_body_ctx(ctx);
    }
    let self_call = matches!(
        receiver.map(|r| ast.get(r)),
        None | Some(Node::SelfExpr { .. })
            | Some(Node::RefineOnly {
                kind: RefineOnlyKind::SelfExpr,
                ..
            })
    );
    if self_call {
        match method {
            "define_method" => {
                let kind = match &ctx.kind {
                    // `class << self`'s `define_method` charges the module
                    // (`runs_on` is its instance side) but the target is
                    // unreadable.
                    CtxKind::Singleton(owner) => CtxKind::WildNamed(owner.clone()),
                    // A class body's instance side is {CLASS}: the block is a
                    // method of the class, and a refine in it records nothing.
                    CtxKind::Classy => CtxKind::Classy,
                    CtxKind::SingletonTop => CtxKind::Top,
                    CtxKind::Refinement => CtxKind::Refinement,
                    // `class << x` / a `Module` subclass: the instance side is
                    // the wildcard, the method runs unnameable.
                    _ => CtxKind::Wild,
                };
                return Ctx::at(kind, ctx.census);
            }
            "define_singleton_method" => {
                let kind = match &ctx.kind {
                    CtxKind::Named(owner) => CtxKind::WildNamed(owner.clone()),
                    // The singleton side of every class context is {CLASS}: the
                    // block is a class method, and a refine in it records
                    // nothing.
                    CtxKind::Singleton(_)
                    | CtxKind::Classy
                    | CtxKind::ClassyWild
                    | CtxKind::SingletonWild
                    | CtxKind::SingletonTop => CtxKind::Classy,
                    CtxKind::Refinement => CtxKind::Refinement,
                    _ => CtxKind::Wild,
                };
                return Ctx::at(kind, ctx.census);
            }
            _ => {}
        }
    }
    if EVAL_BLOCK_CALLS.contains(&method) {
        // `M.class_eval { refine … }` charges `M` on the reference where
        // the receiver names a constant; the port reads the wildcard —
        // declining more, never less.
        return Ctx::at(CtxKind::Wild, ctx.census);
    }
    if let Some(recv) = receiver {
        if let Node::ConstantRead { name, .. } = ast.get(recv) {
            let last = name.rsplit("::").next().unwrap_or(name.as_str());
            match (last, method) {
                ("Module", "new") => return Ctx::at(CtxKind::Wild, ctx.census),
                ("Class", "new") | ("Struct", "new") | ("Data", "define") | ("Data", "new") => {
                    return Ctx::at(CtxKind::Classy, ctx.census);
                }
                _ => {}
            }
        }
    }
    // A core iterator's block on a literal receiver keeps `self`; every
    // other block — and every block at the top level — is the wildcard
    // context.
    match &ctx.kind {
        CtxKind::Top => Ctx::at(CtxKind::Wild, ctx.census),
        _ if KEEPS_SELF_METHODS.contains(&method)
            && receiver
                .map(|r| literal_node(ast.get(r)))
                .unwrap_or(false) =>
        {
            ctx.clone()
        }
        _ => Ctx::at(CtxKind::Wild, ctx.census),
    }
}

/// `RefineSelf::LITERALS` — the literal receivers a keeps-self block may
/// iterate.
fn literal_node(n: &Node) -> bool {
    matches!(
        n,
        Node::ArrayLit { .. }
            | Node::HashLit { .. }
            | Node::Range { .. }
            | Node::IntegerLit { .. }
            | Node::FloatLit { .. }
            | Node::StringLit { .. }
            | Node::InterpolatedString { .. }
            | Node::SymbolLit { .. }
    )
}

/// `RefineCensus.read_body` + `classify_call?` — the method names a
/// `refine` block defines: `def`s of every form (the census pushes
/// `node.name` for any `DefNode`), `alias`/`alias_method` new names,
/// `attr_*`, `define_method`/`define_singleton_method` literal names, and
/// `undef`/`remove_method`/`undef_method` literal names. Any other
/// self-call the census does not classify — or a nested `refine` — marks
/// the body incomplete, the reference's names-wildcard. Calls inside
/// `def`s, `define_method` blocks and `class_eval` bodies do not classify
/// (but their nested `refine`s still record regions).
fn refine_body_names(ast: &LoweredAst, body: &[NodeId]) -> (Vec<String>, bool) {
    let mut names: Vec<String> = Vec::new();
    let mut incomplete = false;
    let mut stack: Vec<NodeId> = body.to_vec();
    while let Some(id) = stack.pop() {
        match ast.get(id) {
            Node::Definition {
                name,
                singleton_name,
                receiver_def_name,
                is_singleton_class: false,
                ..
            } => {
                // `DefNode.name` — the method name for `def x`,
                // `def self.x` and `def M.x` alike.
                let def_name = name
                    .clone()
                    .or_else(|| singleton_name.clone())
                    .or_else(|| receiver_def_name.clone());
                if let Some(n) = def_name {
                    names.push(n);
                }
                // `RefineCensus.scan_body` returns at a `DefNode`: its body
                // defines nothing on the refined class.
            }
            Node::Definition {
                is_singleton_class: true,
                ..
            }
            | Node::ClassDef { .. }
            | Node::ModuleDef { .. } => {
                // Nested declarations open their own scope: `scan_body`
                // returns without reading anything inside.
            }
            Node::Alias { new_name, .. } => {
                if let Some(name) = literal_name(ast.get(*new_name)) {
                    names.push(name);
                }
            }
            Node::RefineOnly {
                kind:
                    RefineOnlyKind::Scope {
                        scope: RefineOnlyScope::Def { name, .. },
                        ..
                    },
                ..
            } => {
                names.push(name.clone());
            }
            Node::RefineOnly {
                kind:
                    RefineOnlyKind::Scope {
                        scope:
                            RefineOnlyScope::Class { .. }
                            | RefineOnlyScope::Module { .. }
                            | RefineOnlyScope::SingletonClass { .. },
                        ..
                    },
                ..
            } => {}
            Node::RefineOnly {
                kind:
                    RefineOnlyKind::Undef {
                        names: undef_names,
                        non_literal,
                    },
                ..
            } => {
                names.extend(undef_names.iter().cloned());
                if *non_literal {
                    incomplete = true;
                }
            }
            other => {
                let Some(p) = call_parts(ast, id) else {
                    let mut kids = Vec::new();
                    child_ids(other, &mut kids);
                    stack.extend_from_slice(&kids);
                    continue;
                };
                let self_call = matches!(
                    p.receiver.map(|r| ast.get(r)),
                    None | Some(Node::SelfExpr { .. })
                        | Some(Node::RefineOnly {
                            kind: RefineOnlyKind::SelfExpr,
                            ..
                        })
                );
                if self_call {
                    match p.method {
                        "refine" => {
                            // `:nested` — marks the outer body incomplete; its
                            // block is scanned by the census walk.
                            incomplete = true;
                            continue;
                        }
                        "alias_method" => {
                            if let Some(name) = p
                                .args
                                .first()
                                .and_then(|a| literal_name(ast.get(*a)))
                            {
                                names.push(name);
                            }
                        }
                        "attr" | "attr_reader" => {
                            for arg in p.args {
                                if let Some(name) = literal_name(ast.get(*arg)) {
                                    names.push(name.clone());
                                    if p.method == "attr" {
                                        names.push(format!("{name}="));
                                    }
                                }
                            }
                        }
                        "attr_writer" => {
                            for arg in p.args {
                                if let Some(name) = literal_name(ast.get(*arg)) {
                                    names.push(format!("{name}="));
                                }
                            }
                        }
                        "attr_accessor" => {
                            for arg in p.args {
                                if let Some(name) = literal_name(ast.get(*arg)) {
                                    names.push(name.clone());
                                    names.push(format!("{name}="));
                                }
                            }
                        }
                        "define_method" | "define_singleton_method" => {
                            if let Some(name) = p
                                .args
                                .first()
                                .and_then(|a| literal_name(ast.get(*a)))
                            {
                                names.push(name);
                            }
                        }
                        "undef_method" | "remove_method" => {
                            incomplete = true;
                        }
                        "private" | "public" | "protected" | "module_function"
                        | "target" | "using" | "namespace" => {}
                        "main" | "refinement" => {
                            incomplete = true;
                        }
                        _ => {
                            incomplete = true;
                        }
                    }
                }
                // Block bodies of `define_method` / eval calls do not
                // classify; every other block's calls do.
                if let Some(recv) = p.receiver {
                    stack.push(recv);
                }
                stack.extend_from_slice(p.args);
                match p.method {
                    "define_method" | "define_singleton_method" => {
                        scan_undefs_only(ast, p.block_body, &mut names, &mut incomplete);
                    }
                    "class_eval" | "module_eval" | "class_exec" | "module_exec" => {}
                    _ => {
                        stack.extend_from_slice(p.block_body);
                    }
                }
            }
        }
    }
    (names, incomplete)
}

/// Visit only keyword `undef` nodes in a `define_method` /
/// `define_singleton_method` block body. The census records their names
/// (`scan_body` handles `UndefNode` with no `classify` gate), while calls in
/// that body run on an instance of the refined class and never classify.
/// `def` / `class` / `module` / `class <<` return without reading inside.
fn scan_undefs_only(
    ast: &LoweredAst,
    roots: &[NodeId],
    names: &mut Vec<String>,
    incomplete: &mut bool,
) {
    let mut stack: Vec<NodeId> = roots.to_vec();
    while let Some(id) = stack.pop() {
        match ast.get(id) {
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
            Node::RefineOnly {
                kind:
                    RefineOnlyKind::Scope {
                        scope:
                            RefineOnlyScope::Def { .. }
                            | RefineOnlyScope::Class { .. }
                            | RefineOnlyScope::Module { .. }
                            | RefineOnlyScope::SingletonClass { .. },
                        ..
                    },
                ..
            } => {}
            Node::RefineOnly {
                kind:
                    RefineOnlyKind::Undef {
                        names: undef_names,
                        non_literal,
                    },
                ..
            } => {
                names.extend(undef_names.iter().cloned());
                if *non_literal {
                    *incomplete = true;
                }
            }
            other => {
                let mut kids = Vec::new();
                child_ids(other, &mut kids);
                stack.extend_from_slice(&kids);
            }
        }
    }
}

/// The literal name a `SymbolLit`/`StringLit` arg spells, like the
/// reference's `literal_method_name`.
fn literal_name(n: &Node) -> Option<String> {
    match n {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
            Some(value.clone())
        }
        Node::RefineOnly {
            kind: RefineOnlyKind::Symbol { value } | RefineOnlyKind::StringLit { value },
            ..
        } => Some(value.clone()),
        _ => None,
    }
}

fn qualify_ctx(prefix: &[String], name: &str) -> String {
    let mut parts: Vec<String> = prefix.to_vec();
    parts.extend(
        name.split("::")
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    );
    parts.join("::")
}

/// Every lowered child of `n` — mirrored from
/// `flow_writes::node_child_ids`. A variant missed here under-collects
/// `refine` sites: the wildcard row then never records and the port FIRES
/// where the reference declines — so this list is deliberately exhaustive
/// over [`Node`]'s `NodeId` fields.
pub(super) fn child_ids(n: &Node, out: &mut Vec<NodeId>) {
    match n {
        Node::Program { body, .. }
        | Node::Statements { body, .. }
        | Node::ModuleDef { body, .. } => out.extend_from_slice(body),
        Node::ClassDef {
            body,
            superclass_expr,
            ..
        } => {
            out.extend(superclass_expr.iter().copied());
            out.extend_from_slice(body);
        }
        Node::Definition {
            body,
            param_defaults,
            ..
        } => {
            out.extend_from_slice(param_defaults);
            out.extend_from_slice(body);
        }
        Node::Lambda {
            body,
            param_defaults,
            ..
        } => {
            out.extend_from_slice(param_defaults);
            out.extend_from_slice(body);
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => out.push(*value),
        Node::UnmodeledWrite {
            ivar_write: Some(w),
            ..
        } => out.push(w.value),
        Node::RefineOnly { kind, .. } => match kind {
            RefineOnlyKind::InterpolatedString { parts } => out.extend_from_slice(parts),
            RefineOnlyKind::Children { body } => out.extend_from_slice(body),
            RefineOnlyKind::Hash { elements, .. } => out.extend_from_slice(elements),
            RefineOnlyKind::Call {
                receiver,
                args,
                block_body,
                block_param_defaults,
                ..
            } => {
                out.extend(receiver.iter().copied());
                out.extend_from_slice(args);
                out.extend_from_slice(block_param_defaults);
                out.extend_from_slice(block_body);
            }
            RefineOnlyKind::Scope {
                operand,
                body,
                param_defaults,
                ..
            } => {
                out.extend(operand.iter().copied());
                out.extend_from_slice(param_defaults);
                out.extend_from_slice(body);
            }
            RefineOnlyKind::LocalWrite { value, .. } => {
                out.extend(value.iter().copied());
            }
            RefineOnlyKind::Symbol { .. }
            | RefineOnlyKind::StringLit { .. }
            | RefineOnlyKind::Constant { .. }
            | RefineOnlyKind::SelfExpr
            | RefineOnlyKind::Undef { .. }
            | RefineOnlyKind::Other => {}
        },
        Node::MultiWrite {
            value, target_exprs, ..
        } => {
            out.push(*value);
            out.extend_from_slice(target_exprs);
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(indices);
            out.push(*value);
        }
        Node::AttrWrite {
            receiver, value, ..
        } => {
            out.extend(receiver.iter().copied());
            out.push(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            out.extend_from_slice(parts);
        }
        Node::Call {
            receiver,
            args,
            block_body,
            block_param_defaults,
            ..
        } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(args);
            out.extend_from_slice(block_param_defaults);
            out.extend_from_slice(block_body);
        }
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            out.push(*predicate);
            out.extend_from_slice(then_body);
            out.extend_from_slice(else_body);
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            out.extend(predicate.iter().copied());
            out.extend_from_slice(branches);
            out.extend_from_slice(else_body);
        }
        Node::When {
            conditions, body, ..
        } => {
            out.extend_from_slice(conditions);
            out.extend_from_slice(body);
        }
        Node::Loop {
            predicate, body, ..
        } => {
            out.extend(predicate.iter().copied());
            out.extend_from_slice(body);
        }
        // `body` is the flat superset: the protected statements
        // (`main_body`), every rescue clause's exceptions and statements,
        // the `else` and the `ensure` all ride it. Descending the views as
        // well visited each section twice — ×2 per nesting level
        // (rigor-rs#963).
        Node::BeginRescue { body, .. } => out.extend_from_slice(body),
        Node::Logical { left, right, .. } => {
            out.push(*left);
            out.push(*right);
        }
        Node::ArrayLit { elements, .. } => out.extend_from_slice(elements),
        // `assoc_keys` is a subset of `elements`; list each child once.
        Node::HashLit { elements, .. } => out.extend_from_slice(elements),
        Node::Range { left, right, .. } => {
            out.extend(left.iter().copied());
            out.extend(right.iter().copied());
        }
        Node::Return { values, .. } => out.extend_from_slice(values),
        Node::Alias {
            new_name, old_name, ..
        } => {
            out.push(*new_name);
            out.push(*old_name);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_parse::{lower, parse};

    fn refine_row(src: &str) -> Refinement {
        let ast = lower(&parse(src.as_bytes()));
        let scan = scan_refinements(&ast);
        scan.rows
            .into_iter()
            .find(|(owner, row)| owner == "M" && row.target.as_deref() == Some("String"))
            .map(|(_, row)| row)
            .expect("refine row for M -> String")
    }

    #[test]
    fn keyword_undef_records_literal_name_without_wildcard() {
        let row = refine_row("module M\n  refine(String) { undef :nope10 }\nend\n");
        assert_eq!(row.names, vec!["nope10".to_string()]);
        assert!(!row.names_wildcard);
    }

    #[test]
    fn keyword_undef_multiple_literal_names_stay_complete() {
        let row = refine_row("module M\n  refine(String) { undef :a10, :b10 }\nend\n");
        assert_eq!(row.names, vec!["a10".to_string(), "b10".to_string()]);
        assert!(!row.names_wildcard);
    }

    #[test]
    fn keyword_undef_non_literal_wildcards() {
        let row = refine_row("module M\n  refine(String) { undef :\"n#{1}\" }\nend\n");
        assert!(row.names_wildcard);
    }

    #[test]
    fn class_visibility_self_calls_wildcard() {
        for call in [
            "private_class_method :xyz",
            "public_class_method :xyz",
            "private_class_method",
        ] {
            let row = refine_row(&format!(
                "module M\n  refine(String) {{ {call} }}\nend\n"
            ));
            assert!(row.names_wildcard, "{call}");
            assert!(!row.names.iter().any(|n| n == "xyz"), "{call}");
        }
    }

    #[test]
    fn readable_def_stays_complete() {
        let row = refine_row("module M\n  refine(String) { def foo; end }\nend\n");
        assert_eq!(row.names, vec!["foo".to_string()]);
        assert!(!row.names_wildcard);
    }

    #[test]
    fn undef_method_and_remove_method_wildcard() {
        for call in ["undef_method :nope10", "remove_method :nope10"] {
            let row = refine_row(&format!(
                "module M\n  refine(String) {{ {call} }}\nend\n"
            ));
            assert!(row.names_wildcard, "{call}");
        }
    }

    #[test]
    fn keyword_undef_inside_define_method_is_recorded() {
        let row = refine_row(
            "module M\n  refine(String) { define_method(:foo) { undef :nope10 } }\nend\n",
        );
        assert!(row.names.iter().any(|n| n == "nope10"));
        assert!(row.names.iter().any(|n| n == "foo"));
        assert!(!row.names_wildcard);
    }

    #[test]
    fn keyword_undef_inside_def_is_not_recorded() {
        let row = refine_row(
            "module M\n  refine(String) { def foo; undef :nope10; end }\nend\n",
        );
        assert_eq!(row.names, vec!["foo".to_string()]);
        assert!(!row.names_wildcard);
    }

    #[test]
    fn calls_inside_define_method_do_not_classify() {
        let row = refine_row(
            "module M\n  refine(String) { define_method(:foo) { private_class_method :xyz } }\nend\n",
        );
        assert_eq!(row.names, vec!["foo".to_string()]);
        assert!(!row.names_wildcard);
    }
}
