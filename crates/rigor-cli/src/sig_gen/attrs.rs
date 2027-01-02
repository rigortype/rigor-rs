//! `attr_reader` / `attr_writer` / `attr_accessor` candidates (reference
//! `Generator#collect_attr_candidates` / `#build_attr_candidate`).
//!
//! The reference builds one candidate per accessor from the class's
//! flow-insensitive instance-variable accumulator (`Scope#class_ivars_for`):
//!
//! - an ivar with no write (or an untyped/`Dynamic` write, which includes the
//!   `Dynamic[top]` an `attr_writer` / `attr_accessor` declaration itself
//!   contributes) is a `sig.skipped.untyped-return` skip — counted by
//!   `report_skipped` and listed in `--format=json`;
//! - a typed ivar yields a `new_method` / `tighter_return` (or an equivalent
//!   row the renderer drops), rendered in the long `def` form.
//!
//! Only the per-file class-ivar accumulator the reference's pre-pass builds is
//! modelled here: direct `@x = value` writes inside `def` bodies (typed with no
//! local bindings, as the reference pre-pass does) plus the `Dynamic[top]` an
//! `attr_writer` / `attr_accessor` contributes. A write shape the simple
//! accumulator cannot type confidently marks the ivar uncertain, and its
//! accessor rows are dropped rather than skipped (never a skip the reference
//! does not make).

use super::sig_env::Lookup;
use super::*;
use rigor_infer::SourceIndex;
use rigor_parse::constant_path::{declaration_prefix_of, LoweredConstantPath};
use rigor_parse::{MultiTarget, MultiTargets};
use rigor_types::Algebra;

/// Collect the file's attr candidates, in the reference's walk order: source
/// order over every class / module body, skipping `def` bodies and
/// `class << ...` bodies.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect(
    ast: &LoweredAst,
    path: &str,
    layouts: &MetaLayouts,
    index: &CoreIndex,
    typer: &Typer,
    fqns: &std::collections::HashSet<String>,
    sig_env: &SigEnv,
    interner: &mut Interner,
) -> Vec<Candidate> {
    let mut ivars = IvarTypes::default();
    let empty = TypeEnv::new();
    collect_scope_ivars(
        ast,
        ast.root(),
        &[],
        None,
        layouts,
        typer,
        &empty,
        &mut ivars,
        interner,
    );
    let mut out = Vec::new();
    let mut ctx = AttrCtx {
        ast,
        path,
        layouts,
        index,
        source: typer.source(),
        fqns,
        sig_env,
        ivars: &ivars,
        interner,
        out: &mut out,
    };
    walk_attrs(&mut ctx, ast.root(), &[], false, false);
    out
}

/// Per-class instance-variable types, keyed by class FQN and then the ivar
/// spelling including `@`.
#[derive(Default)]
struct IvarTypes {
    by_class: HashMap<String, HashMap<String, TypeId>>,
    /// `(class, ivar)` written through a shape the simple accumulator does not
    /// model (compound / multiple / reflective writes): its accessor rows are
    /// dropped, never guessed into a skip.
    uncertain: HashSet<(String, String)>,
}

impl IvarTypes {
    fn accumulate(&mut self, class_name: &str, ivar: &str, ty: TypeId, interner: &mut Interner) {
        let per_class = self.by_class.entry(class_name.to_string()).or_default();
        let joined = match per_class.get(ivar).copied() {
            Some(existing) => Algebra::join(interner, existing, ty),
            None => ty,
        };
        per_class.insert(ivar.to_string(), joined);
    }

    fn mark_uncertain(&mut self, class_name: &str, ivar: &str) {
        self.uncertain.insert((class_name.to_string(), ivar.to_string()));
    }

    fn get(&self, class_name: &str, ivar: &str) -> Option<TypeId> {
        self.by_class.get(class_name).and_then(|m| m.get(ivar).copied())
    }

    fn is_uncertain(&self, class_name: &str, ivar: &str) -> bool {
        self.uncertain.contains(&(class_name.to_string(), ivar.to_string()))
    }
}

/// Reference `ClassIvarIndex.walk_class_ivars` over the class / module bodies:
/// descend namespaces, collect each `def` body's `@ivar = value` writes into
/// that class's accumulator, and record the `Dynamic[top]` an `attr_writer` /
/// `attr_accessor` macro contributes.
#[allow(clippy::too_many_arguments)]
fn collect_scope_ivars(
    ast: &LoweredAst,
    id: NodeId,
    prefix: &[String],
    class_name: Option<&str>,
    layouts: &MetaLayouts,
    typer: &Typer,
    env: &TypeEnv,
    ivars: &mut IvarTypes,
    interner: &mut Interner,
) {
    match ast.get(id) {
        Node::ClassDef { name, rooted, self_anchored, body, .. }
        | Node::ModuleDef { name, rooted, self_anchored, body, .. } => {
            let child = declaration_prefix_of(
                prefix,
                LoweredConstantPath {
                    name,
                    rooted: *rooted,
                    self_anchored: *self_anchored,
                    dynamic_base: *self_anchored,
                },
            )
            .unwrap_or_else(|| prefix.to_vec());
            let class = child.join("::");
            for &c in body {
                collect_scope_ivars(
                    ast,
                    c,
                    &child,
                    Some(&class),
                    layouts,
                    typer,
                    env,
                    ivars,
                    interner,
                );
            }
            return;
        }
        // `class << ...` defines on the class object; its `def` bodies write
        // the class object's ivars, not the instance's (reference `def_owner: []`).
        Node::Definition { is_singleton_class: true, .. } => return,
        Node::Definition { body, receiver_def_name, .. } => {
            if let Some(class) = class_name {
                // `def Obj.x` writes another object's ivars; only implicit-self
                // and `def self.x` definitions belong to this class.
                if receiver_def_name.is_none() {
                    for &stmt in body {
                        collect_def_writes(ast, stmt, class, typer, env, ivars, interner);
                    }
                }
            }
            return;
        }
        Node::ConstantWrite { name, value, .. }
            if layouts.get(&qualify_join(prefix, name)).is_some() =>
        {
            if let Node::Call { block_body, .. } = ast.get(*value) {
                let mut child = prefix.to_vec();
                child.push(name.clone());
                let class = qualify_join(prefix, name);
                for &c in block_body {
                    collect_scope_ivars(
                        ast,
                        c,
                        &child,
                        Some(&class),
                        layouts,
                        typer,
                        env,
                        ivars,
                        interner,
                    );
                }
            }
            return;
        }
        Node::Call { receiver, method, args, .. } => {
            if let Some(class) = class_name {
                if matches!(method.as_str(), "attr_writer" | "attr_accessor")
                    && receiver.is_none_or(|r| matches!(ast.get(r), Node::SelfExpr { .. }))
                {
                    for &arg in args {
                        if let Some(name) = literal_name(ast, arg) {
                            let untyped = interner.untyped();
                            ivars.accumulate(class, &format!("@{name}"), untyped, interner);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    for child in children(ast, id) {
        collect_scope_ivars(
            ast,
            child,
            prefix,
            class_name,
            layouts,
            typer,
            env,
            ivars,
            interner,
        );
    }
}

/// Reference `ClassIvarIndex.gather_ivar_writes` over one `def` body: record
/// every plain `@x = value` write (typing the rvalue with no local bindings,
/// as the reference pre-pass does), and mark the shapes it does not model as
/// uncertain. Nested `def` / `class` / `module` bodies are barriers.
fn collect_def_writes(
    ast: &LoweredAst,
    id: NodeId,
    class_name: &str,
    typer: &Typer,
    env: &TypeEnv,
    ivars: &mut IvarTypes,
    interner: &mut Interner,
) {
    match ast.get(id) {
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => return,
        Node::InstanceVariableWrite { name, value, .. } => {
            let ty = typer.type_of(ast, *value, env, interner);
            ivars.accumulate(class_name, name, ty, interner);
        }
        Node::MultiWrite { targets, .. } => {
            let mut names = Vec::new();
            collect_multi_target_ivars(targets, &mut names);
            for name in names {
                ivars.mark_uncertain(class_name, &name);
            }
        }
        Node::UnmodeledWrite { ivar_write: Some(write), .. } => {
            ivars.mark_uncertain(class_name, &write.name);
        }
        Node::Call { receiver, method, args, .. } => {
            // Reflective `instance_variable_set(:@x, v)` / dynamic-name writes:
            // the reference's accumulator sees them, this simple one declines.
            let self_receiver =
                receiver.is_none_or(|r| matches!(ast.get(r), Node::SelfExpr { .. }));
            if self_receiver && method == "instance_variable_set" {
                if let Some(&first) = args.first() {
                    if let Some(name) = literal_name(ast, first) {
                        ivars.mark_uncertain(class_name, &format!("@{name}"));
                    } else {
                        ivars.mark_uncertain(class_name, "*");
                    }
                }
            }
        }
        _ => {}
    }
    for child in children(ast, id) {
        collect_def_writes(ast, child, class_name, typer, env, ivars, interner);
    }
}

fn collect_multi_target_ivars(targets: &MultiTargets, out: &mut Vec<String>) {
    for t in targets.lefts.iter().chain(targets.rest.as_deref()).chain(targets.rights.iter()) {
        collect_multi_target(t, out);
    }
}

fn collect_multi_target(target: &MultiTarget, out: &mut Vec<String>) {
    match target {
        MultiTarget::Ivar { name, .. } => out.push(name.clone()),
        MultiTarget::Nested(nested) => collect_multi_target_ivars(nested, out),
        _ => {}
    }
}

struct AttrCtx<'a> {
    ast: &'a LoweredAst,
    path: &'a str,
    layouts: &'a MetaLayouts,
    index: &'a CoreIndex,
    source: &'a SourceIndex,
    fqns: &'a std::collections::HashSet<String>,
    sig_env: &'a SigEnv,
    ivars: &'a IvarTypes,
    interner: &'a mut Interner,
    out: &'a mut Vec<Candidate>,
}

/// Reference `walk_attr_calls`: descend every class / module body, skip
/// `def` bodies and `class <<` bodies, and collect each `attr_*` call.
fn walk_attrs(
    ctx: &mut AttrCtx<'_>,
    id: NodeId,
    prefix: &[String],
    in_singleton_class: bool,
    in_module: bool,
) {
    match ctx.ast.get(id) {
        Node::ClassDef { name, rooted, self_anchored, body, .. }
        | Node::ModuleDef { name, rooted, self_anchored, body, .. } => {
            let child = declaration_prefix_of(
                prefix,
                LoweredConstantPath {
                    name,
                    rooted: *rooted,
                    self_anchored: *self_anchored,
                    dynamic_base: *self_anchored,
                },
            )
            .unwrap_or_else(|| prefix.to_vec());
            let child_in_module = matches!(ctx.ast.get(id), Node::ModuleDef { .. });
            for &c in body {
                walk_attrs(ctx, c, &child, false, child_in_module);
            }
            return;
        }
        Node::Definition { is_singleton_class: true, body, .. } => {
            for &c in body {
                walk_attrs(ctx, c, prefix, true, in_module);
            }
            return;
        }
        Node::Definition { .. } => return,
        Node::ConstantWrite { name, value, .. }
            if ctx.layouts.get(&qualify_join(prefix, name)).is_some() =>
        {
            if let Node::Call { block_body, .. } = ctx.ast.get(*value) {
                let mut child = prefix.to_vec();
                child.push(name.clone());
                for &c in block_body {
                    walk_attrs(ctx, c, &child, false, in_module);
                }
            }
            return;
        }
        Node::Call {
            receiver,
            method,
            args,
            block_span,
            span,
            ..
        } => {
            let self_receiver = receiver
                .is_none_or(|r| matches!(ctx.ast.get(r), Node::SelfExpr { .. }));
            let skipped_block_call = (method == "class_methods"
                && receiver.is_none()
                && block_span.is_some())
                || (method == "refine" && self_receiver && block_span.is_some() && in_module);
            if skipped_block_call {
                return;
            }
            if !prefix.is_empty()
                && !in_singleton_class
                && matches!(method.as_str(), "attr_reader" | "attr_writer" | "attr_accessor")
            {
                let class_name = prefix.join("::");
                let names: Vec<String> =
                    args.iter().filter_map(|&a| literal_name(ctx.ast, a)).collect();
                for attr_name in names {
                    let variants: &[bool] = match method.as_str() {
                        "attr_reader" => &[true],
                        "attr_writer" => &[false],
                        _ => &[true, false],
                    };
                    for &reader in variants {
                        let method_name = if reader {
                            attr_name.clone()
                        } else {
                            format!("{attr_name}=")
                        };
                        push_attr_candidate(
                            ctx,
                            &class_name,
                            &attr_name,
                            &method_name,
                            reader,
                            span.0,
                        );
                    }
                }
            }
        }
        _ => {}
    }
    for child in children(ctx.ast, id) {
        walk_attrs(ctx, child, prefix, in_singleton_class, in_module);
    }
}

fn push_attr_candidate(
    ctx: &mut AttrCtx<'_>,
    class_name: &str,
    attr_name: &str,
    method_name: &str,
    reader: bool,
    offset: usize,
) {
    let ivar = format!("@{attr_name}");
    if ctx.ivars.is_uncertain(class_name, &ivar)
        || ctx.ivars.is_uncertain(class_name, "*")
    {
        return;
    }
    let skipped = |ctx: &AttrCtx<'_>| Candidate {
        file: ctx.path.to_string(),
        class_name: class_name.to_string(),
        method_name: method_name.to_string(),
        kind: "instance",
        rbs: String::new(),
        inferred_return: String::new(),
        classification: "skipped",
        declared_return_rbs: None,
        declared_rbs: None,
        decl_header: String::new(),
        skip_reason: Some(SKIP_UNTYPED_RETURN),
        definer: Some((offset, false)),
    };
    let Some(ty) = ctx.ivars.get(class_name, &ivar) else {
        ctx.out.push(skipped(ctx));
        return;
    };
    if dynamic_top(ctx.interner, ty) {
        ctx.out.push(skipped(ctx));
        return;
    }
    let Some((members, erased)) = render_attr_type(ctx, class_name, ty) else {
        // A type shape this simple renderer declines: no row (coverage loss).
        return;
    };
    if erased == "untyped" {
        ctx.out.push(skipped(ctx));
        return;
    }
    let wrapped = paren_wrap_union(&erased);
    let rbs = if reader {
        format!("def {method_name}: () -> {wrapped}")
    } else {
        format!("def {method_name}: ({erased}) -> {wrapped}")
    };
    let (classification, declared_return_rbs) =
        match ctx.sig_env.lookup(ctx.index, class_name, method_name, false) {
            Lookup::NotDeclared => ("new_method", None),
            Lookup::Declared(None) => return,
            Lookup::Declared(Some(decl)) => {
                if decl == erased || !attr_tighter(ctx, &decl, &members) {
                    return;
                }
                ("tighter_return", Some(decl))
            }
        };
    ctx.out.push(Candidate {
        file: ctx.path.to_string(),
        class_name: class_name.to_string(),
        method_name: method_name.to_string(),
        kind: "instance",
        rbs,
        inferred_return: erased,
        classification,
        declared_return_rbs,
        declared_rbs: None,
        decl_header: String::new(),
        skip_reason: None,
        definer: Some((offset, false)),
    });
}

fn dynamic_top(interner: &Interner, ty: TypeId) -> bool {
    match interner.get(ty) {
        Type::Top | Type::Dynamic(_) => true,
        Type::Union(ms) => ms
            .iter()
            .any(|&m| matches!(interner.get(m), Type::Top | Type::Dynamic(_))),
        _ => false,
    }
}

/// Flatten, describe-sort, dedupe and erase an attribute's ivar type (the
/// reference `elaborated_rbs` + union sort). `None` declines a member whose
/// erased spelling this renderer cannot guarantee matches the reference.
fn render_attr_type(
    ctx: &AttrCtx<'_>,
    class_name: &str,
    ty: TypeId,
) -> Option<(Vec<TypeId>, String)> {
    let mut members = Vec::new();
    Algebra::flatten_union_members(ctx.interner, &[ty], &mut members);
    if members.iter().any(|&m| dynamic_top(ctx.interner, m)) {
        return None;
    }
    members.sort_by_key(|&m| {
        describe_qualified(
            ctx.interner,
            ctx.index,
            ctx.source,
            m,
            class_name,
            ctx.fqns,
        )
    });
    let mut seen = Vec::new();
    members.retain(|&m| {
        if seen.contains(&m) {
            false
        } else {
            seen.push(m);
            true
        }
    });
    let mut erased_members: Vec<String> = Vec::new();
    for &m in &members {
        let e = erase_qualified(
            ctx.interner,
            ctx.index,
            ctx.source,
            m,
            class_name,
            ctx.fqns,
        );
        if e == "untyped" || is_bare_generic_name(&e) {
            return None;
        }
        if e.contains("untyped") && !is_nominal_untyped_args(&e) {
            return None;
        }
        if !erased_members.contains(&e) {
            erased_members.push(e);
        }
    }
    if erased_members.is_empty() {
        return None;
    }
    let erased = erased_members.join(" | ");
    Some((members, erased))
}

/// Reference `attr_compare_against_declared`'s `tighter?` for the resolved
/// declared return class `decl` (a single bare concrete class from `SigEnv`).
fn attr_tighter(ctx: &AttrCtx<'_>, decl: &str, members: &[TypeId]) -> bool {
    if decl == "untyped" || members.is_empty() {
        return false;
    }
    if matches!(
        decl,
        "Array" | "Hash" | "Set" | "Range" | "Enumerable" | "Enumerator" | "Enumerator::Lazy"
    ) && members
        .iter()
        .any(|&m| matches!(ctx.interner.get(m), Type::Tuple(_) | Type::HashShape(_, _)))
    {
        return false;
    }
    members.iter().all(|&m| {
        let Some(class) = ctx.index.class_name_of(ctx.interner, m) else {
            return false;
        };
        class == decl
            || ctx
                .index
                .ancestor_names(class)
                .is_some_and(|chain| chain.contains(&decl))
    })
}

/// Literal Symbol / String argument name (reference `Source::Literals.symbol_or_string`).
pub(super) fn literal_name(ast: &LoweredAst, id: NodeId) -> Option<String> {
    match ast.get(id) {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => Some(value.clone()),
        _ => None,
    }
}

/// All lowered child `NodeId`s of `id`, in source order (the port of Prism's
/// `rigor_each_child` for the lowered arena).
fn children(ast: &LoweredAst, id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    match ast.get(id) {
        Node::Program { body, .. }
        | Node::Statements { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. } => out.extend_from_slice(body),
        Node::Definition {
            singleton_operand,
            receiver_expr,
            param_defaults,
            body,
            ..
        } => {
            out.extend(singleton_operand.iter().copied());
            out.extend(receiver_expr.iter().copied());
            out.extend_from_slice(param_defaults);
            out.extend_from_slice(body);
        }
        Node::Lambda { body, param_defaults, .. } => {
            out.extend_from_slice(param_defaults);
            out.extend_from_slice(body);
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => out.push(*value),
        Node::MultiWrite { value, target_exprs, .. } => {
            out.push(*value);
            out.extend_from_slice(target_exprs);
        }
        Node::IndexWrite { receiver, indices, value, .. } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(indices);
            out.push(*value);
        }
        Node::AttrWrite { receiver, value, .. } => {
            out.extend(receiver.iter().copied());
            out.push(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            out.extend_from_slice(parts);
        }
        Node::Call { receiver, args, block_body, block_param_defaults, .. } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(args);
            out.extend_from_slice(block_body);
            out.extend_from_slice(block_param_defaults);
        }
        Node::If { predicate, then_body, else_body, .. } => {
            out.push(*predicate);
            out.extend_from_slice(then_body);
            out.extend_from_slice(else_body);
        }
        Node::Case { predicate, branches, else_body, .. } => {
            out.extend(predicate.iter().copied());
            out.extend_from_slice(branches);
            out.extend_from_slice(else_body);
        }
        Node::When { conditions, body, .. } => {
            out.extend_from_slice(conditions);
            out.extend_from_slice(body);
        }
        Node::Loop { predicate, body, .. } => {
            out.extend(predicate.iter().copied());
            out.extend_from_slice(body);
        }
        Node::BeginRescue { body, .. } => out.extend_from_slice(body),
        Node::Logical { left, right, .. } => {
            out.push(*left);
            out.push(*right);
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            out.extend_from_slice(elements);
        }
        Node::Range { left, right, .. } => {
            out.extend(left.iter().copied());
            out.extend(right.iter().copied());
        }
        Node::Return { values, .. } => out.extend_from_slice(values),
        Node::UnmodeledWrite { ivar_write: Some(write), .. } => out.push(write.value),
        Node::Alias { new_name, old_name, .. } => {
            out.push(*new_name);
            out.push(*old_name);
        }
        _ => {}
    }
    out
}
