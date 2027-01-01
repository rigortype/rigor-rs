//! Port of `Rigor::Inference::ClauseContentFloor` at v0.5.1
//! (`lib/rigor/inference/clause_content_floor.rb`, issues #3340/#1257,
//! upstream #3992).
//!
//! ADR-139 R2 (`Scope#at_raise_edge`) keeps a binding that is the identical
//! type object at every raise source. An operand call applies no effect to
//! the scope, so a body that mutates a local's content in place leaves the
//! identical object at every source; this scan supplements R2 until #1257
//! gives an operand call its effects. It takes a local's CONTENT, never its
//! binding: a moved name already reads `Dynamic[top]` by R2.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rigor_parse::{LoweredAst, MultiTarget, MultiTargets, Node, NodeId};
use rigor_types::{Interner, Type, TypeId};

use crate::flow_writes::{IndexedFlow, MUTATOR_METHODS, opaque_receiver_locals, receiver_alias_locals};
use crate::mutation_content::VALUE_PRESERVING_MUTATORS;
use crate::raise_sources::all_children;
use crate::scope::Scope;
use crate::Typer;

#[derive(Clone, Debug)]
enum ContentSiteKind {
    /// A call to a shape mutator on a receiver rooted at the local.
    Call,
    /// A compound index write through `[]=`.
    IndexWrite,
    /// A callee that content-mutates a parameter the local is passed to.
    CalleeStore,
}

#[derive(Clone, Debug)]
struct ContentSite {
    node: NodeId,
    kind: ContentSiteKind,
}

impl ContentSite {
    fn method<'a>(&self, ast: &'a LoweredAst) -> &'a str {
        match self.kind {
            ContentSiteKind::Call => match ast.get(self.node) {
                Node::Call { method, .. } => method.as_str(),
                _ => "",
            },
            ContentSiteKind::IndexWrite | ContentSiteKind::CalleeStore => "[]=",
        }
    }
}

/// `ClauseContentFloor.enter` (`clause_content_floor.rb:38`): `scope`, the
/// entry of a clause reached by raising from `body`, past what `body` may
/// have done to the objects its locals hold.
pub(crate) fn enter(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    indexed: &IndexedFlow,
    callee_floors: &[(rigor_parse::Span, String)],
    scope: &Scope,
    body: &[NodeId],
) -> Scope {
    if body.is_empty() || scope.local_entries().is_empty() {
        return scope.clone();
    }
    let mut acc = scope.clone();
    if may_touch_capture(ast, body, scope) {
        let sites = loop_content_mutations(ast, body, scope, callee_floors);
        let mut names: Vec<String> = sites.keys().cloned().collect();
        names.sort();
        for name in names {
            let Some(current) = acc.local(&name) else {
                continue;
            };
            let name_sites = &sites[&name];
            let new_ty = past_any_prefix(
                ast,
                typer,
                interner,
                indexed,
                current,
                name_sites,
                body,
                &name,
            );
            acc = acc.with_mutated_local(&name, new_ty);
        }
    }
    if !acc
        .local_entries()
        .iter()
        .any(|(name, ty)| acc.local(name).is_some() && typer.literal_shape(interner, *ty))
    {
        return acc;
    }
    floor_reached(ast, typer, interner, &acc, body)
}

/// The mutation sites under `body` whose reads name a local `scope` binds.
fn loop_content_mutations(
    ast: &LoweredAst,
    body: &[NodeId],
    scope: &Scope,
    callee_floors: &[(rigor_parse::Span, String)],
) -> BTreeMap<String, Vec<ContentSite>> {
    let aliases = local_aliases(ast, body);
    let mut sites: BTreeMap<String, Vec<ContentSite>> = BTreeMap::new();
    let mut seen: HashMap<(String, NodeId), ()> = HashMap::new();
    let shadowed = HashSet::new();
    for &stmt in body {
        scan_sites(
            ast,
            stmt,
            &shadowed,
            scope,
            callee_floors,
            &aliases,
            &mut sites,
            &mut seen,
        );
    }
    for list in sites.values_mut() {
        list.sort_by_key(|site| ast.get(site.node).span().0);
    }
    sites
}

#[allow(clippy::too_many_arguments)]
fn scan_sites(
    ast: &LoweredAst,
    node: NodeId,
    shadowed: &HashSet<String>,
    scope: &Scope,
    callee_floors: &[(rigor_parse::Span, String)],
    aliases: &HashMap<String, Vec<String>>,
    sites: &mut BTreeMap<String, Vec<ContentSite>>,
    seen: &mut HashMap<(String, NodeId), ()>,
) {
    let add_site = |name: &str,
                    site: &ContentSite,
                    sites: &mut BTreeMap<String, Vec<ContentSite>>,
                    seen: &mut HashMap<(String, NodeId), ()>| {
        if shadowed.contains(name) || scope.local(name).is_none() {
            return;
        }
        if seen.insert((name.to_string(), site.node), ()).is_none() {
            sites.entry(name.to_string()).or_default().push(site.clone());
        }
    };
    let add_with_aliases = |reads: &[String],
                            site: &ContentSite,
                            sites: &mut BTreeMap<String, Vec<ContentSite>>,
                            seen: &mut HashMap<(String, NodeId), ()>| {
        let mut queue: Vec<String> = reads.to_vec();
        let mut visited: HashSet<String> = HashSet::new();
        while let Some(name) = queue.pop() {
            if !visited.insert(name.clone()) {
                continue;
            }
            add_site(&name, site, sites, seen);
            if let Some(next) = aliases.get(&name) {
                for target in next {
                    if !visited.contains(target) {
                        queue.push(target.clone());
                    }
                }
            }
        }
    };

    match ast.get(node) {
        Node::Definition {
            receiver_expr,
            singleton_operand,
            ..
        } => {
            if let Some(expr) = receiver_expr {
                scan_sites(ast, *expr, shadowed, scope, callee_floors, aliases, sites, seen);
            }
            if let Some(expr) = singleton_operand {
                scan_sites(ast, *expr, shadowed, scope, callee_floors, aliases, sites, seen);
            }
            return;
        }
        Node::ClassDef {
            superclass_expr, ..
        } => {
            if let Some(expr) = superclass_expr {
                scan_sites(ast, *expr, shadowed, scope, callee_floors, aliases, sites, seen);
            }
            return;
        }
        Node::ModuleDef { .. } => return,
        Node::Lambda { body, locals, .. } => {
            let mut inner = shadowed.clone();
            inner.extend(locals.iter().cloned());
            for &child in body {
                scan_sites(ast, child, &inner, scope, callee_floors, aliases, sites, seen);
            }
            return;
        }
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            block_span,
            block_locals,
            block_params,
            block_param_defaults,
            span,
            ..
        } => {
            if let Some(receiver) = receiver {
                if !matches!(ast.get(*receiver), Node::SelfExpr { .. })
                    && MUTATOR_METHODS.contains(&method.as_str())
                {
                    let site = ContentSite {
                        node,
                        kind: ContentSiteKind::Call,
                    };
                    let reads = site_reads(ast, node, *receiver);
                    add_with_aliases(&reads, &site, sites, seen);
                }
                scan_sites(ast, *receiver, shadowed, scope, callee_floors, aliases, sites, seen);
            }
            for &arg in args {
                scan_sites(ast, arg, shadowed, scope, callee_floors, aliases, sites, seen);
            }
            // A callee that content-mutates a local argument it receives.
            for (call_span, name) in callee_floors {
                if call_span == span {
                    let site = ContentSite {
                        node,
                        kind: ContentSiteKind::CalleeStore,
                    };
                    add_site(name, &site, sites, seen);
                }
            }
            if block_span.is_some() {
                let mut inner = shadowed.clone();
                inner.extend(block_locals.iter().cloned());
                inner.extend(block_params.iter().map(|(name, _)| name.clone()));
                for &default in block_param_defaults {
                    scan_sites(ast, default, &inner, scope, callee_floors, aliases, sites, seen);
                }
                for &child in block_body {
                    scan_sites(ast, child, &inner, scope, callee_floors, aliases, sites, seen);
                }
            } else {
                for &child in block_body {
                    scan_sites(ast, child, shadowed, scope, callee_floors, aliases, sites, seen);
                }
            }
            return;
        }
        Node::IndexWrite {
            receiver: Some(receiver),
            ..
        } => {
            let site = ContentSite {
                node,
                kind: ContentSiteKind::IndexWrite,
            };
            let reads = site_reads(ast, node, *receiver);
            add_with_aliases(&reads, &site, sites, seen);
        }
        _ => {}
    }
    for child in all_children(ast, node) {
        scan_sites(ast, child, shadowed, scope, callee_floors, aliases, sites, seen);
    }
}

fn site_reads(ast: &LoweredAst, node: NodeId, receiver: NodeId) -> Vec<String> {
    let span = ast.get(node).span();
    if let Some((root, steps)) = ast.element_read_path(span) {
        if !steps.is_empty() {
            return vec![root.to_string()];
        }
    }
    let mut names = Vec::new();
    let _ = receiver_alias_locals(ast, receiver, &mut names);
    names
}

/// `{ name => [candidate local, ...] }` for local-to-local copies under
/// `body` (`CapturedLocals.local_aliases`).
fn local_aliases(ast: &LoweredAst, body: &[NodeId]) -> HashMap<String, Vec<String>> {
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    fn visit(ast: &LoweredAst, node: NodeId, aliases: &mut HashMap<String, Vec<String>>) {
        if let Node::LocalVariableWrite { name, value, .. }
        | Node::LocalVariableOpWrite { name, value, .. } = ast.get(node) {
            let mut candidates = Vec::new();
            let _ = receiver_alias_locals(ast, *value, &mut candidates);
            if !candidates.is_empty() {
                aliases.entry(name.clone()).or_default().extend(candidates);
            }
        }
        for child in all_children(ast, node) {
            visit(ast, child, aliases);
        }
    }
    for &stmt in body {
        visit(ast, stmt, &mut aliases);
    }
    aliases
}

/// `ClauseContentFloor.past_any_prefix` (`clause_content_floor.rb:56`).
#[allow(clippy::too_many_arguments)]
fn past_any_prefix(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    indexed: &IndexedFlow,
    ty: TypeId,
    sites: &[ContentSite],
    body: &[NodeId],
    name: &str,
) -> TypeId {
    if matches!(interner.get(ty), Type::HashShape(_, _)) && only_removed(ast, body, name, sites) {
        if let Some(first) = sites.first() {
            if let Some(shape) = removed_keys_shape(interner, ty, first.method(ast)) {
                return shape;
            }
        }
    }
    let mut widened = ty;
    for site in sites {
        if let Some(next) = widen_site(ast, typer, interner, indexed, widened, site) {
            widened = next;
        }
    }
    if typer.value_pinned_collection(interner, widened) {
        typer.gradual_content(interner, widened)
    } else {
        widened
    }
}

fn removed_keys_shape(interner: &mut Interner, ty: TypeId, method: &str) -> Option<TypeId> {
    let Type::HashShape(members, open) = interner.get(ty).clone() else {
        return None;
    };
    if !VALUE_PRESERVING_MUTATORS.contains(&method) {
        return None;
    }
    let members = members
        .into_iter()
        .map(|mut member| {
            member.optional = true;
            member
        })
        .collect();
    Some(interner.intern(Type::HashShape(members, open)))
}

fn widen_site(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    indexed: &IndexedFlow,
    ty: TypeId,
    site: &ContentSite,
) -> Option<TypeId> {
    if matches!(site.kind, ContentSiteKind::CalleeStore) {
        return Some(content_floor(typer, interner, ty));
    }
    let span = ast.get(site.node).span();
    let method = site.method(ast).to_string();
    let arg_types = match site.kind {
        ContentSiteKind::Call => typer.unknown_store_arg_types(
            ast,
            indexed,
            span,
            &method,
            interner,
        ),
        ContentSiteKind::IndexWrite => match ast.get(site.node) {
            Node::IndexWrite { indices, .. } => {
                let mut args = vec![Some(interner.untyped()); indices.len()];
                args.push(Some(interner.untyped()));
                args
            }
            _ => vec![Some(interner.untyped()), Some(interner.untyped())],
        },
        ContentSiteKind::CalleeStore => unreachable!(),
    };
    if let Some((_, steps)) = ast.element_read_path(span) {
        if !steps.is_empty() {
            let steps = steps.to_vec();
            return typer.widen_through_path(ty, &steps, &method, &arg_types, interner);
        }
    }
    typer.widen_store(interner, ty, &method, &arg_types)
}

/// `UnknownStoreWidening.content_floor`: member-wise bare carrier floor.
fn content_floor(typer: &Typer<'_>, interner: &mut Interner, ty: TypeId) -> TypeId {
    if let Type::Union(members) = interner.get(ty).clone() {
        let mapped: Vec<TypeId> = members
            .iter()
            .map(|&member| content_floor(typer, interner, member))
            .collect();
        return typer.content_union(interner, &mapped);
    }
    typer
        .callee_argument_floor(interner, ty, false)
        .unwrap_or(ty)
}

/// `ClauseContentFloor.only_removed?` (`clause_content_floor.rb:69`).
fn only_removed(ast: &LoweredAst, body: &[NodeId], name: &str, sites: &[ContentSite]) -> bool {
    sites.iter().all(|site| own_remover(ast, site, name))
        && body.iter().map(|&stmt| mentions_of(ast, stmt, name)).sum::<usize>() == sites.len()
}

fn own_remover(ast: &LoweredAst, site: &ContentSite, name: &str) -> bool {
    if !matches!(site.kind, ContentSiteKind::Call) {
        return false;
    }
    let Node::Call {
        receiver: Some(receiver),
        method,
        has_block: false,
        ..
    } = ast.get(site.node)
    else {
        return false;
    };
    VALUE_PRESERVING_MUTATORS.contains(&method.as_str())
        && matches!(ast.get(*receiver), Node::LocalVariableRead { name: read, .. } if read == name)
}

/// How many times `node` reads or writes the local `name`, at any depth.
fn mentions_of(ast: &LoweredAst, node: NodeId, name: &str) -> usize {
    let mut count = 0;
    match ast.get(node) {
        Node::LocalVariableRead { name: n, .. }
        | Node::LocalVariableWrite { name: n, .. }
        | Node::LocalVariableOpWrite { name: n, .. } => {
            if n == name {
                count += 1;
            }
        }
        Node::MultiWrite { targets, .. } => {
            count += targets_mentions(targets, name);
        }
        Node::UnmodeledWrite { names, .. } => {
            count += names.iter().filter(|n| n.as_str() == name).count();
        }
        Node::Loop {
            index,
            index_target,
            ..
        } => {
            count += index.iter().filter(|(n, _)| n == name).count();
            if let Some(target) = index_target {
                count += target_mentions(target, name);
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if clause.bound_name.as_deref() == Some(name) {
                    count += 1;
                }
            }
        }
        _ => {}
    }
    for child in all_children(ast, node) {
        count += mentions_of(ast, child, name);
    }
    count
}

fn target_mentions(target: &MultiTarget, name: &str) -> usize {
    match target {
        MultiTarget::Local { name: n, .. } => usize::from(n == name),
        MultiTarget::Nested(nested) => targets_mentions(nested, name),
        _ => 0,
    }
}

fn targets_mentions(targets: &MultiTargets, name: &str) -> usize {
    targets
        .lefts
        .iter()
        .chain(targets.rest.as_deref())
        .chain(targets.rights.iter())
        .map(|target| target_mentions(target, name))
        .sum()
}

/// `OpaqueMutation.floor_reached` (`opaque_mutation.rb:85`).
fn floor_reached(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    interner: &mut Interner,
    scope: &Scope,
    body: &[NodeId],
) -> Scope {
    let mut reads: BTreeSet<String> = BTreeSet::new();
    for &stmt in body {
        collect_reached_reads(ast, stmt, &mut reads);
    }
    let mut acc = scope.clone();
    for name in reads {
        let Some(current) = acc.local(&name) else {
            continue;
        };
        let Some(floored) = typer.callee_floor(interner, current) else {
            continue;
        };
        if floored != current {
            acc = acc.with_mutated_local(&name, floored);
        }
    }
    acc
}

fn collect_reached_reads(ast: &LoweredAst, node: NodeId, reads: &mut BTreeSet<String>) {
    if matches!(ast.get(node), Node::Definition { .. }) {
        return;
    }
    if let Some(hand) = ast.hand_off(node) {
        if hand.kind == rigor_parse::HandOffKind::Yield {
            for arg in &hand.args {
                if !arg.copied {
                    if let Node::LocalVariableRead { name, .. } = ast.get(arg.node) {
                        reads.insert(name.clone());
                    }
                }
            }
        }
    }
    if let Node::Call {
        receiver,
        block_body,
        block_span: None,
        has_block: true,
        ..
    } = ast.get(node)
    {
        // A symbol block over a literal Array (`[xs].each(&:clear)`).
        if let Some(mutator) = symbol_proc_mutator(ast, node) {
            let _ = mutator;
            if let Some(receiver) = receiver {
                if let Node::ArrayLit { elements, .. } = ast.get(*receiver) {
                    for &element in elements {
                        let mut names = Vec::new();
                        let _ = receiver_alias_locals(ast, element, &mut names);
                        reads.extend(names);
                    }
                }
            }
        }
        let _ = block_body;
    }
    if let Node::Call { .. } = ast.get(node) {
        let mut names = opaque_receiver_locals(ast, ast.get(node));
        reads.extend(names.drain(..));
    }
    for child in all_children(ast, node) {
        collect_reached_reads(ast, child, reads);
    }
}

fn symbol_proc_mutator(ast: &LoweredAst, node: NodeId) -> Option<String> {
    let Node::Call {
        block_body,
        block_span: None,
        has_block: true,
        ..
    } = ast.get(node)
    else {
        return None;
    };
    let [only] = block_body.as_slice() else {
        return None;
    };
    match ast.get(*only) {
        Node::SymbolLit { value, .. } if MUTATOR_METHODS.contains(&value.as_str()) => {
            Some(value.clone())
        }
        _ => None,
    }
}

/// `CapturedLocals.may_touch_capture?` (`captured_locals.rb:338`): false when
/// `body` certainly holds nothing the content scan could collect.
fn may_touch_capture(ast: &LoweredAst, body: &[NodeId], scope: &Scope) -> bool {
    fn touch(ast: &LoweredAst, node: NodeId, scope: &Scope) -> bool {
        match ast.get(node) {
            Node::LocalVariableWrite { name, .. }
            | Node::LocalVariableOpWrite { name, .. } => {
                return scope.local(name).is_some();
            }
            Node::MultiWrite { targets, .. } => {
                let bound = targets.bound_names();
                if bound.iter().any(|(name, _)| scope.local(name).is_some()) {
                    return true;
                }
            }
            Node::UnmodeledWrite { names, ivar_write, .. } => {
                if ivar_write.is_some() {
                    return true;
                }
                if names.iter().any(|name| scope.local(name).is_some()) {
                    return true;
                }
            }
            Node::VariableWrite { .. } | Node::InstanceVariableWrite { .. } => return true,
            Node::IndexWrite { .. } => return true,
            Node::Loop { index, .. } => {
                if index.iter().any(|(name, _)| scope.local(name).is_some()) {
                    return true;
                }
            }
            Node::Call {
                receiver,
                method,
                args,
                ..
            } => {
                if receiver.is_some() && MUTATOR_METHODS.contains(&method.as_str()) {
                    return true;
                }
                if method == "instance_variable_set"
                    && !args.is_empty()
                    && (receiver.is_none()
                        || matches!(receiver, Some(r) if matches!(ast.get(*r), Node::SelfExpr { .. })))
                {
                    return true;
                }
                if (receiver.is_none()
                    || matches!(receiver, Some(r) if matches!(ast.get(*r), Node::SelfExpr { .. })))
                    && args.iter().any(|&arg| {
                        matches!(ast.get(arg), Node::LocalVariableRead { name, .. } if scope.local(name).is_some())
                    })
                {
                    return true;
                }
            }
            _ => {}
        }
        all_children(ast, node)
            .into_iter()
            .any(|child| touch(ast, child, scope))
    }
    body.iter().any(|&stmt| touch(ast, stmt, scope))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow_writes::{collect_indexed_flow, direct_argument_floor_writes};
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    fn floor_after(defs: &str, prelude: &str, body_src: &str, name: &str) -> (String, Type) {
        let src = format!("{defs}\n{prelude}\n{body_src}\n");
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = crate::SourceIndex::build(&ast, &index);
        let typer = Typer::with_source(&index, &source);
        let mut interner = Interner::new();
        let body_of = |src: &str| -> usize {
            let a = lower(&parse(src.as_bytes()));
            match a.get(a.root()) {
                Node::Program { body, .. } => body.len(),
                _ => 0,
            }
        };
        let defs_len = body_of(defs);
        let prelude_len = body_of(prelude);
        let program = match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => Vec::new(),
        };
        let seed = Scope::new(&interner);
        let dummy = std::rc::Rc::new(std::cell::RefCell::new(
            crate::raise_sources::collector(&ast, &[], &seed),
        ));
        let prelude_nodes = program[defs_len..defs_len + prelude_len].to_vec();
        let scope = if prelude_nodes.is_empty() {
            seed
        } else {
            crate::evaluator::evaluate_body_with_collector(
                &ast,
                &typer,
                &mut interner,
                &prelude_nodes,
                &seed,
                &dummy,
            )
            .1
        };
        let body = program[defs_len + prelude_len..].to_vec();
        let indexed = collect_indexed_flow(&ast);
        let callee_floors = direct_argument_floor_writes(&ast, typer.source());
        let entered = enter(
            &ast,
            &typer,
            &mut interner,
            &indexed,
            &callee_floors,
            &scope,
            &body,
        );
        let ty = entered.local(name).expect("local bound");
        let _ = &source;
        let described = render(&interner, &index, ty);
        (described, interner.get(ty).clone())
    }

    fn render(interner: &Interner, index: &CoreIndex, ty: TypeId) -> String {
        match interner.get(ty) {
            Type::Dynamic(_) => "Dynamic[top]".to_string(),
            Type::Constant(rigor_types::Scalar::Str(s)) => format!("{s:?}"),
            Type::Constant(rigor_types::Scalar::Int(i)) => i.to_string(),
            Type::Tuple(elems) => {
                if elems.is_empty() {
                    "[]".to_string()
                } else {
                    let parts: Vec<String> = elems
                        .iter()
                        .map(|&e| render(interner, index, e))
                        .collect();
                    format!("[{}]", parts.join(", "))
                }
            }
            Type::Nominal { class, args } => {
                let name = index.class_name_for_id(*class).unwrap_or("?");
                if args.is_empty() {
                    name.to_string()
                } else {
                    let parts: Vec<String> = args
                        .iter()
                        .map(|&a| render(interner, index, a))
                        .collect();
                    format!("{name}[{}]", parts.join(", "))
                }
            }
            Type::HashShape(members, _) => {
                let parts: Vec<String> = members
                    .iter()
                    .map(|m| {
                        let key = format!("{:?}", m.key);
                        let value = render(interner, index, m.value);
                        if m.optional {
                            format!("?{key}: {value}")
                        } else {
                            format!("{key}: {value}")
                        }
                    })
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
            other => format!("{other:?}"),
        }
    }

    const HELPERS: &str = "def work(*args) = Integer(args.last)\ndef fill!(xs) = xs << 'x'\ndef note!(buf) = buf << 'zz'\ndef peek(xs) = xs.size\n";

    #[test]
    fn operand_content_mutation_floors_a_literal_shape() {
        for call in [
            "work(fill!(xs), s)",
            "work(s, k: fill!(xs))",
            "work(*fill!(xs), s)",
            "[fill!(xs)]",
            "{ k: fill!(xs) }",
            "\"#{fill!(xs)}\"",
            "yield(fill!(xs))",
            "raise ArgumentError, fill!(xs).to_s",
            "a, b = fill!(xs), 1",
            "work(xs.instance_eval { push(\"x\") }, s)",
            "work(xs.send(:push, \"x\"), s)",
            "work(xs.method(:push).call(\"x\"), s)",
        ] {
            let (described, _) = floor_after(
                HELPERS,
                "xs = []",
                &format!("{call}\nInteger(s)"),
                "xs",
            );
            assert_eq!(described, "Array[Dynamic[top]]", "{call}");
        }
    }

    #[test]
    fn opaque_mutation_and_symbol_block_floor_content() {
        let (described, _) = floor_after(
            HELPERS,
            "xs = [1]",
            "work([xs].each(&:clear), s)",
            "xs",
        );
        assert_eq!(described, "Array[Dynamic[top]]");
        let (described, _) = floor_after(HELPERS, "xs = []", "work((yield xs), s)", "xs");
        assert_eq!(described, "Array[Dynamic[top]]");
        let (described, _) = floor_after(
            HELPERS,
            "buf = +\"abc\"",
            "work(note!(buf), s)",
            "buf",
        );
        assert_eq!(described, "String");
    }

    #[test]
    fn a_nested_def_does_not_floor_the_outer_local() {
        let (described, _) = floor_after(
            "",
            "xs = []",
            "def helper(xs) = xs.send(:push, 1)",
            "xs",
        );
        assert_eq!(described, "[]");
    }

    #[test]
    fn a_control_without_a_mutation_keeps_the_shape() {
        let (described, _) = floor_after(HELPERS, "xs = []", "work(peek(xs), s)", "xs");
        assert_eq!(described, "[]");
    }

    #[test]
    fn a_closed_hash_only_removed_from_keeps_its_keys_optional() {
        let (_, ty) = floor_after("", "h = { a: 1 }", "h.delete(:a)", "h");
        let Type::HashShape(members, _) = ty else {
            panic!("expected a hash shape, got {ty:?}");
        };
        assert_eq!(members.len(), 1);
        assert!(members[0].optional);
        let (_, ty) = floor_after("", "h = { a: 1 }", "h.delete(:a)\nh[:b] = 2", "h");
        assert!(matches!(ty, Type::Nominal { .. }), "{ty:?}");
    }

    #[test]
    fn an_empty_or_untouched_body_is_unchanged() {
        let (described, _) = floor_after(HELPERS, "xs = []", "Integer(s)", "xs");
        assert_eq!(described, "[]");
    }
}
