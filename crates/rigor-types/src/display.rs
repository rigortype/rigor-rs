//! Best-effort human-readable rendering of a carrier.
//!
//! `describe(TypeId)` matches the reference spelling where known (the
//! analyzer-internal `Constant[3]` convention, `Dynamic[top]`, `T | nil`,
//! `(1..10)` for ranges). Display MAY render a normalized type more readably
//! (e.g. `bool` for `true | false`) but MUST NOT change type identity
//! (normalization.md §"Interaction with display").

use std::borrow::Cow;
#[cfg(test)]
use std::collections::{HashMap, HashSet};

use crate::algebra::is_bool_pair;
use crate::interner::Interner;
use crate::ruby_print::{ruby_printable, ruby_symbol_printable, ruby_unicode_escape};
use crate::ty::{
    ClassId, FloatRangeScalar, RangeScalar, RefinementId, Scalar, ShapeKey, ShapeMember, Type,
    TypeId,
};

/// The user-facing type display — a faithful port of the reference's
/// `Type#describe(:short)` (`lib/rigor/type/*.rb`).
///
/// Distinct from [`describe`], which is the analyzer-INTERNAL display
/// (`Constant[3]`, `Class<id>`, `Tuple[...]`) and cannot resolve class names.
/// This resolves class names (via `resolve`) and matches the reference's
/// user-facing spelling exactly: a `Nominal` renders its class name (`String`,
/// `Array[Integer]`), a `Constant` renders Ruby's `inspect` (`3`, `"hi"`,
/// `:sym`), a `Tuple` renders value-pinned (`[1, 2, 3]`), an optional union
/// renders `T?`, an integer range renders `int<…>` / its alias.
///
/// The shared renderer for every user-facing surface (`check` receiver messages,
/// `type-of`, `triage` selectors) so they speak one reference-faithful type
/// vocabulary. `resolve` maps a [`ClassId`] to its name (core RBS + project
/// `sig/`); a class it cannot name falls back to `Class<id>` (rare — an unknown
/// class is normally `Dynamic`, not a bare `Nominal`).
pub fn describe_named(
    i: &Interner,
    id: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
) -> String {
    render_stream(RenderKind::Named(resolve), i, id)
}

/// One node's `describe_named` string, given its children's rendered strings
/// (`at(child)` — see [`render_postorder`]).
#[cfg(test)]
fn named_node<'m>(
    i: &Interner,
    id: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
    at: &'m dyn Fn(TypeId) -> &'m str,
) -> String {
    match i.get(id) {
        Type::Top => "top".to_string(),
        Type::Bottom => "bot".to_string(),
        Type::Dynamic(facet) => format!("Dynamic[{}]", at(*facet)),

        Type::Nominal { class, args } => {
            let name = named_class(*class, resolve);
            if args.is_empty() {
                name
            } else {
                let inner: Vec<&str> = args.iter().map(|&a| at(a)).collect();
                format!("{name}[{}]", inner.join(", "))
            }
        }
        Type::Singleton(class) => format!("singleton({})", named_class(*class, resolve)),

        Type::Constant(s) => scalar_inspect(s),

        Type::Tuple(elems) => {
            if elems.is_empty() {
                "[]".to_string()
            } else {
                let inner: Vec<&str> = elems.iter().map(|&e| at(e)).collect();
                format!("[{}]", inner.join(", "))
            }
        }

        Type::HashShape(members, open) => {
            if members.is_empty() && !open {
                "{}".to_string()
            } else {
                let mut inner: Vec<String> = members
                    .iter()
                    .map(|m| {
                        let opt = if m.optional { "?" } else { "" };
                        let key = named_key_prefix(&m.key);
                        format!("{opt}{key} {}", at(m.value))
                    })
                    .collect();
                if *open {
                    inner.push("...".to_string());
                }
                format!("{{ {} }}", inner.join(", "))
            }
        }

        Type::IntegerRange { min, max } => named_integer_range(*min, *max),
        Type::FloatRange(r) => named_float_range(r),

        Type::Union(members) => named_union(i, members, at),

        Type::Difference { base, removed } => {
            difference_canonical_name(i, *base, *removed, resolve, at)
                .unwrap_or_else(|| format!("{} - {}", at(*base), at(*removed)))
        }
        Type::Intersection(members) => members
            .iter()
            .map(|&m| at(m))
            .collect::<Vec<_>>()
            .join(" & "),
        Type::Complement(inner) => format!("~{}", at(*inner)),

        // Refinement / App / DataInstance carry names/tables the reference
        // resolves through machinery rigor-rs has not ported; render the closest
        // faithful approximation rather than leaking an internal id.
        Type::Refined { base, refinement } => {
            // `Refined#describe`: a registered `(base, predicate)` pair prints
            // its canonical kebab name (`decimal-int-string`); an unregistered
            // pair erases to the base rather than guessing a `base & pred?`
            // spelling the port never mints.
            match i.get(*base) {
                Type::Nominal { class, .. } => resolve(*class)
                    .and_then(|n| RefinementId::canonical_name(&n, *refinement))
                    .map_or_else(|| at(*base).to_string(), str::to_string),
                _ => at(*base).to_string(),
            }
        }
        Type::App { .. } => "App".to_string(),
        Type::DataInstance { class, members } => {
            let inner: Vec<String> = members
                .iter()
                .map(|(name, ty)| format!("{name}: {}", at(*ty)))
                .collect();
            format!("{}({})", named_class(*class, resolve), inner.join(", "))
        }

        Type::Void => "void".to_string(),
        Type::SelfType => "self".to_string(),
        Type::Instance => "instance".to_string(),
        Type::ClassType => "class".to_string(),
    }
}

/// The subterm ids a node's `describe_named` string depends on — the edges of
/// the type DAG [`render_postorder`] walks for [`describe_named`].
#[cfg(test)]
fn named_children(ty: &Type, out: &mut Vec<TypeId>) {
    match ty {
        Type::Dynamic(f) | Type::Complement(f) => out.push(*f),
        Type::Nominal { args, .. } => out.extend_from_slice(args),
        Type::Tuple(elems) | Type::Union(elems) | Type::Intersection(elems) => {
            out.extend_from_slice(elems)
        }
        Type::HashShape(ms, _) => out.extend(ms.iter().map(|m| m.value)),
        Type::DataInstance { members, .. } => out.extend(members.iter().map(|(_, t)| *t)),
        Type::Difference { base, removed } => {
            out.push(*base);
            out.push(*removed);
        }
        Type::Refined { base, .. } => out.push(*base),
        _ => {}
    }
}

/// Post-order evaluation of a type renderer over the interned carrier DAG,
/// using an explicit work stack rather than call-stack recursion
/// (rigor-rs#427: a carrier can nest ~10⁶ levels deep on generated input,
/// where recursion overflows even the 256 MiB analysis stack).
///
/// `children` lists the subterm ids a node's string depends on; `combine`
/// renders one node from its children's already-rendered strings, looked up
/// through `at`. The result is byte-identical to naive recursion: a renderer
/// is a pure function of the carrier, so a memoized child equals the
/// re-descended value.
///
/// Memory stays O(live strings), like the recursion it replaces — NOT
/// O(all rendered strings), which would be quadratic on a chain. Pass 1
/// counts each reachable node's in-degree; pass 2 frees a child's string
/// when its last parent is combined. A DAG-shared child still renders once:
/// the `seen` set suppresses its repeat `Enter`s while its string outlives
/// every consumer.
#[cfg(test)]
fn render_postorder(
    i: &Interner,
    root: TypeId,
    mut children: impl FnMut(&Type, &mut Vec<TypeId>),
    combine: impl for<'m> Fn(&Interner, TypeId, &'m dyn Fn(TypeId) -> &'m str) -> String,
) -> String {
    enum Task {
        Enter(TypeId),
        Exit(TypeId),
    }
    // Tables sized by the REACHABLE set, not the whole arena — a call on a
    // shallow type must not pay O(interner.len()).
    let mut edges: Vec<TypeId> = Vec::new();

    // Pass 1: in-degree of every reachable node (every edge counts once per
    // parent, since each node is expanded once).
    let mut refs: HashMap<TypeId, u32> = HashMap::new();
    let mut seen: HashSet<TypeId> = HashSet::new();
    let mut todo = vec![root];
    seen.insert(root);
    while let Some(id) = todo.pop() {
        edges.clear();
        children(i.get(id), &mut edges);
        for &c in &edges {
            *refs.entry(c).or_insert(0) += 1;
            if seen.insert(c) {
                todo.push(c);
            }
        }
    }

    // Pass 2: post-order combine, freeing a child's string after its last
    // parent's Exit.
    let mut memo: HashMap<TypeId, String> = HashMap::new();
    seen.clear();
    let mut stack = vec![Task::Enter(root)];
    while let Some(task) = stack.pop() {
        match task {
            Task::Enter(id) => {
                if !seen.insert(id) {
                    continue;
                }
                stack.push(Task::Exit(id));
                edges.clear();
                children(i.get(id), &mut edges);
                for &c in &edges {
                    stack.push(Task::Enter(c));
                }
            }
            Task::Exit(id) => {
                // Every child id was Entered before this Exit, so its string
                // is in `memo` already.
                let at = |c: TypeId| -> &str {
                    memo.get(&c).expect("post-order renders children first")
                };
                let s = combine(i, id, &at);
                memo.insert(id, s);
                edges.clear();
                children(i.get(id), &mut edges);
                for &c in &edges {
                    if let Some(r) = refs.get_mut(&c) {
                        *r -= 1;
                        if *r == 0 {
                            memo.remove(&c);
                        }
                    }
                }
            }
        }
    }
    memo.remove(&root).expect("root renders last")
}

/// Which user-visible rendering [`render_stream`] is producing.
#[derive(Clone, Copy)]
enum RenderKind<'a> {
    Named(&'a dyn Fn(ClassId) -> Option<String>),
    Erase(&'a dyn Fn(ClassId) -> Option<String>),
    Internal,
}

/// One instruction of the streaming renderer. `Text` appends to the current
/// output sink; `Node` expands one carrier; `StartBuffer`/`EndBuffer` render
/// one child aside when a combiner genuinely needs the child's whole string
/// (union member ordering/deduplication, or an erased hash-value union).
enum RenderTask {
    Text(Cow<'static, str>),
    Node(TypeId),
    StartBuffer,
    EndBuffer,
    CombineNamedUnion { count: usize },
    CombineNamedBoolRest { count: usize },
    CombineEraseUnion { count: usize },
    CombineEraseHashValues { key_type: String, count: usize },
    CombineInternalUnion { count: usize },
}

/// Streaming post-order-free evaluation of a type renderer over the interned
/// carrier DAG. Simple concatenation nodes write their prefix before
/// descending and their suffix after the child, so a depth-D chain copies each
/// output byte once rather than once per ancestor (rigor-rs#650). The explicit
/// task stack keeps the call stack O(1) on the same deep carriers as
/// rigor-rs#427.
///
/// A union whose members must be sorted (or an erased union/hash bound whose
/// member strings must be deduplicated) still materialises those member
/// strings in temporary sinks. That copy is confined to the construct whose
/// semantics need the whole string; it does not re-copy the surrounding chain.
fn render_stream(kind: RenderKind<'_>, i: &Interner, root: TypeId) -> String {
    let mut sinks = vec![String::new()];
    let mut rendered_values: Vec<String> = Vec::new();
    let mut stack = vec![RenderTask::Node(root)];

    while let Some(task) = stack.pop() {
        match task {
            RenderTask::Text(text) => {
                current_sink(&mut sinks).push_str(&text);
            }
            RenderTask::Node(id) => expand_stream_node(kind, i, id, &mut stack),
            RenderTask::StartBuffer => sinks.push(String::new()),
            RenderTask::EndBuffer => {
                let rendered = sinks.pop().expect("EndBuffer has a render sink");
                rendered_values.push(rendered);
            }
            RenderTask::CombineNamedUnion { count }
            | RenderTask::CombineInternalUnion { count } => {
                let mut rendered = take_rendered(&mut rendered_values, count);
                rendered.sort();
                append_joined(current_sink(&mut sinks), &rendered, " | ");
            }
            RenderTask::CombineNamedBoolRest { count } => {
                let mut rendered = take_rendered(&mut rendered_values, count);
                rendered.sort();
                let sink = current_sink(&mut sinks);
                sink.push_str("bool");
                for part in &rendered {
                    sink.push_str(" | ");
                    sink.push_str(part);
                }
            }
            RenderTask::CombineEraseUnion { count } => {
                let rendered = take_rendered(&mut rendered_values, count);
                let sink = current_sink(&mut sinks);
                if rendered.iter().any(|part| part == "untyped") {
                    sink.push_str("untyped");
                } else {
                    sink.push_str(&uniq_join(rendered));
                }
            }
            RenderTask::CombineEraseHashValues { key_type, count } => {
                let rendered = take_rendered(&mut rendered_values, count);
                let value_type = if rendered.iter().any(|part| part == "untyped") {
                    "untyped".to_string()
                } else {
                    uniq_join(rendered)
                };
                let sink = current_sink(&mut sinks);
                sink.push_str("Hash[");
                sink.push_str(&key_type);
                sink.push_str(", ");
                sink.push_str(&value_type);
                sink.push(']');
            }
        }
    }

    debug_assert_eq!(sinks.len(), 1, "every render buffer is closed");
    debug_assert!(
        rendered_values.is_empty(),
        "every buffered child is combined"
    );
    sinks.pop().expect("the root render sink remains")
}

fn current_sink(sinks: &mut [String]) -> &mut String {
    sinks.last_mut().expect("a render sink is active")
}

fn take_rendered(values: &mut Vec<String>, count: usize) -> Vec<String> {
    let start = values
        .len()
        .checked_sub(count)
        .expect("buffered render count matches the value stack");
    values.drain(start..).collect()
}

fn append_joined(sink: &mut String, parts: &[String], separator: &str) {
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            sink.push_str(separator);
        }
        sink.push_str(part);
    }
}

fn push_text(stack: &mut Vec<RenderTask>, text: &'static str) {
    stack.push(RenderTask::Text(Cow::Borrowed(text)));
}

fn push_owned(stack: &mut Vec<RenderTask>, text: String) {
    stack.push(RenderTask::Text(Cow::Owned(text)));
}

/// Push `prefix child0 separator child1 … suffix` in execution order.
fn push_children_sequence(
    stack: &mut Vec<RenderTask>,
    prefix: Cow<'static, str>,
    children: &[TypeId],
    separator: &'static str,
    suffix: &'static str,
) {
    push_text(stack, suffix);
    for (index, &child) in children.iter().enumerate().rev() {
        stack.push(RenderTask::Node(child));
        if index > 0 {
            push_text(stack, separator);
        }
    }
    stack.push(RenderTask::Text(prefix));
}

/// Render each child into its own temporary sink, then run `combine`.
fn push_buffered_children(stack: &mut Vec<RenderTask>, children: &[TypeId], combine: RenderTask) {
    stack.push(combine);
    for &child in children.iter().rev() {
        stack.push(RenderTask::EndBuffer);
        stack.push(RenderTask::Node(child));
        stack.push(RenderTask::StartBuffer);
    }
}

fn expand_stream_node(kind: RenderKind<'_>, i: &Interner, id: TypeId, stack: &mut Vec<RenderTask>) {
    match kind {
        RenderKind::Named(resolve) => expand_named_stream_node(i, id, resolve, stack),
        RenderKind::Erase(resolve) => expand_erase_stream_node(i, id, resolve, stack),
        RenderKind::Internal => expand_internal_stream_node(i, id, stack),
    }
}

fn expand_named_stream_node(
    i: &Interner,
    id: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
    stack: &mut Vec<RenderTask>,
) {
    match i.get(id) {
        Type::Top => push_text(stack, "top"),
        Type::Bottom => push_text(stack, "bot"),
        Type::Dynamic(facet) => {
            push_text(stack, "]");
            stack.push(RenderTask::Node(*facet));
            push_text(stack, "Dynamic[");
        }
        Type::Nominal { class, args } => {
            let name = named_class(*class, resolve);
            if args.is_empty() {
                push_owned(stack, name);
            } else {
                push_children_sequence(stack, Cow::Owned(format!("{name}[")), args, ", ", "]");
            }
        }
        Type::Singleton(class) => {
            push_owned(
                stack,
                format!("singleton({})", named_class(*class, resolve)),
            );
        }
        Type::Constant(scalar) => push_owned(stack, scalar_inspect(scalar)),
        Type::Tuple(elements) => {
            push_children_sequence(stack, Cow::Borrowed("["), elements, ", ", "]");
        }
        Type::HashShape(members, open) => push_named_hash_shape(stack, members, *open),
        Type::IntegerRange { min, max } => {
            push_owned(stack, named_integer_range(*min, *max));
        }
        Type::FloatRange(r) => push_owned(stack, named_float_range(r)),
        Type::Union(members) => expand_named_union_stream(i, members, stack),
        Type::Difference { base, removed } => {
            expand_named_difference_stream(i, *base, *removed, resolve, stack);
        }
        Type::Intersection(members) => {
            push_children_sequence(stack, Cow::Borrowed(""), members, " & ", "");
        }
        Type::Complement(inner) => {
            // `~` is a prefix-only wrapper.
            stack.push(RenderTask::Node(*inner));
            push_text(stack, "~");
        }
        Type::Refined { base, refinement } => {
            let canonical = match i.get(*base) {
                Type::Nominal { class, .. } => resolve(*class)
                    .and_then(|name| RefinementId::canonical_name(&name, *refinement))
                    .map(str::to_string),
                _ => None,
            };
            if let Some(name) = canonical {
                push_owned(stack, name);
            } else {
                stack.push(RenderTask::Node(*base));
            }
        }
        Type::App { .. } => push_text(stack, "App"),
        Type::DataInstance { class, members } => {
            push_text(stack, ")");
            for (index, (name, ty)) in members.iter().enumerate().rev() {
                stack.push(RenderTask::Node(*ty));
                push_owned(stack, format!("{name}: "));
                if index > 0 {
                    push_text(stack, ", ");
                }
            }
            push_owned(stack, format!("{}(", named_class(*class, resolve)));
        }
        Type::Void => push_text(stack, "void"),
        Type::SelfType => push_text(stack, "self"),
        Type::Instance => push_text(stack, "instance"),
        Type::ClassType => push_text(stack, "class"),
    }
}

fn push_named_hash_shape(stack: &mut Vec<RenderTask>, members: &[ShapeMember], open: bool) {
    if members.is_empty() && !open {
        push_text(stack, "{}");
        return;
    }
    push_text(stack, " }");
    if open {
        push_text(stack, "...");
        if !members.is_empty() {
            push_text(stack, ", ");
        }
    }
    for (index, member) in members.iter().enumerate().rev() {
        stack.push(RenderTask::Node(member.value));
        let optional = if member.optional { "?" } else { "" };
        push_owned(
            stack,
            format!("{}{} ", optional, named_key_prefix(&member.key)),
        );
        if index > 0 {
            push_text(stack, ", ");
        }
    }
    push_text(stack, "{ ");
}

fn expand_named_union_stream(i: &Interner, members: &[TypeId], stack: &mut Vec<RenderTask>) {
    let is_nil = |id: TypeId| matches!(i.get(id), Type::Constant(Scalar::Nil));
    let is_bool_lit = |id: TypeId| matches!(i.get(id), Type::Constant(Scalar::Bool(_)));
    let has_true = members
        .iter()
        .any(|&m| matches!(i.get(m), Type::Constant(Scalar::Bool(true))));
    let has_false = members
        .iter()
        .any(|&m| matches!(i.get(m), Type::Constant(Scalar::Bool(false))));
    let bool_pair = has_true && has_false;

    let has_nil = members.iter().any(|&m| is_nil(m));
    let significant = members.iter().filter(|&&m| !is_nil(m)).count();
    let logical = significant as i64 - i64::from(bool_pair);

    if has_nil && logical == 1 {
        if bool_pair {
            push_text(stack, "bool?");
        } else {
            let member = *members.iter().find(|&&m| !is_nil(m)).unwrap();
            push_text(stack, "?");
            stack.push(RenderTask::Node(member));
        }
        return;
    }

    if bool_pair {
        let rest: Vec<TypeId> = members
            .iter()
            .copied()
            .filter(|&m| !is_bool_lit(m))
            .collect();
        if rest.is_empty() {
            push_text(stack, "bool");
        } else {
            let count = rest.len();
            push_buffered_children(stack, &rest, RenderTask::CombineNamedBoolRest { count });
        }
        return;
    }

    if members.len() == 1 {
        stack.push(RenderTask::Node(members[0]));
    } else {
        push_buffered_children(
            stack,
            members,
            RenderTask::CombineNamedUnion {
                count: members.len(),
            },
        );
    }
}

fn expand_named_difference_stream(
    i: &Interner,
    base: TypeId,
    removed: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
    stack: &mut Vec<RenderTask>,
) {
    let mut rendered_canonical = false;
    if let Type::Nominal { class, args } = i.get(base) {
        if let Some(name) = resolve(*class) {
            match name.as_str() {
                "String" if matches!(i.get(removed), Type::Constant(Scalar::Str(s)) if s.is_empty()) =>
                {
                    push_text(stack, "non-empty-string");
                    rendered_canonical = true;
                }
                "Integer" if matches!(i.get(removed), Type::Constant(Scalar::Int(0))) => {
                    push_text(stack, "non-zero-int");
                    rendered_canonical = true;
                }
                "Array" if matches!(i.get(removed), Type::Tuple(elements) if elements.is_empty()) =>
                {
                    if let Some(&element) = args.first() {
                        push_text(stack, "]");
                        stack.push(RenderTask::Node(element));
                        push_text(stack, "non-empty-array[");
                    } else {
                        push_text(stack, "non-empty-array");
                    }
                    rendered_canonical = true;
                }
                "Hash" if matches!(i.get(removed), Type::HashShape(members, false) if members.is_empty()) =>
                {
                    match (args.first(), args.get(1)) {
                        (Some(&key), Some(&value)) => {
                            push_text(stack, "]");
                            stack.push(RenderTask::Node(value));
                            push_text(stack, ", ");
                            stack.push(RenderTask::Node(key));
                            push_text(stack, "non-empty-hash[");
                        }
                        _ => push_text(stack, "non-empty-hash"),
                    }
                    rendered_canonical = true;
                }
                _ => {}
            }
        }
    }

    if !rendered_canonical {
        stack.push(RenderTask::Node(removed));
        push_text(stack, " - ");
        stack.push(RenderTask::Node(base));
    }
}

fn expand_erase_stream_node(
    i: &Interner,
    id: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
    stack: &mut Vec<RenderTask>,
) {
    match i.get(id) {
        Type::Top => push_text(stack, "top"),
        Type::Bottom => push_text(stack, "bot"),
        Type::Dynamic(_) | Type::Complement(_) | Type::App { .. } => {
            push_text(stack, "untyped");
        }
        Type::Nominal { class, args } => {
            let name = named_class(*class, resolve);
            if args.is_empty() {
                push_owned(stack, name);
            } else {
                push_children_sequence(stack, Cow::Owned(format!("{name}[")), args, ", ", "]");
            }
        }
        Type::Singleton(class) => {
            push_owned(
                stack,
                format!("singleton({})", named_class(*class, resolve)),
            );
        }
        Type::Constant(scalar) => push_owned(stack, scalar_erase(scalar)),
        Type::Tuple(elements) => {
            push_children_sequence(stack, Cow::Borrowed("["), elements, ", ", "]");
        }
        Type::HashShape(_, true) => push_text(stack, "Hash[top, top]"),
        Type::HashShape(members, false) => expand_erase_hash_shape_stream(i, members, resolve, stack),
        Type::IntegerRange { .. } => push_text(stack, "Integer"),
        Type::FloatRange(_) => push_text(stack, "Float"),
        Type::Union(members) => {
            if members.len() == 1 {
                stack.push(RenderTask::Node(members[0]));
            } else {
                push_buffered_children(
                    stack,
                    members,
                    RenderTask::CombineEraseUnion {
                        count: members.len(),
                    },
                );
            }
        }
        Type::Difference { base, .. } | Type::Refined { base, .. } => {
            stack.push(RenderTask::Node(*base));
        }
        Type::Intersection(members) => {
            if let Some(&first) = members.first() {
                stack.push(RenderTask::Node(first));
            } else {
                push_text(stack, "untyped");
            }
        }
        Type::DataInstance { class, .. } => {
            push_owned(stack, resolve(*class).unwrap_or_else(|| "Data".to_string()));
        }
        Type::Void => push_text(stack, "void"),
        Type::SelfType => push_text(stack, "self"),
        Type::Instance => push_text(stack, "instance"),
        Type::ClassType => push_text(stack, "class"),
    }
}

fn expand_erase_hash_shape_stream(
    i: &Interner,
    members: &[ShapeMember],
    resolve: &dyn Fn(ClassId) -> Option<String>,
    stack: &mut Vec<RenderTask>,
) {
    if members.is_empty() {
        push_text(stack, "{}");
        return;
    }

    if members.iter().all(|m| matches!(m.key, ShapeKey::Sym(_))) {
        push_text(stack, " }");
        for (index, member) in members.iter().enumerate().rev() {
            stack.push(RenderTask::Node(member.value));
            let ShapeKey::Sym(name) = &member.key else {
                unreachable!()
            };
            let key = if member.optional {
                format!("?{name}")
            } else {
                name.clone()
            };
            push_owned(stack, format!("{key}: "));
            if index > 0 {
                push_text(stack, ", ");
            }
        }
        push_text(stack, "{ ");
        return;
    }

    // The non-record erasure sorts the value types by their `describe(:short)`
    // string before erasing them (reference `HashShape#hash_erasure`). Only
    // this construct materialises display strings for ordering.
    let mut key_strings: Vec<String> = members
        .iter()
        .map(|m| shape_key_class_name(&m.key))
        .collect();
    key_strings.sort();
    let key_type = uniq_join(key_strings);

    let mut values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
    values.sort_by_key(|&value| describe_named(i, value, resolve));
    push_buffered_children(
        stack,
        &values,
        RenderTask::CombineEraseHashValues {
            key_type,
            count: values.len(),
        },
    );
}

fn expand_internal_stream_node(i: &Interner, id: TypeId, stack: &mut Vec<RenderTask>) {
    match i.get(id) {
        Type::Top => push_text(stack, "top"),
        Type::Bottom => push_text(stack, "bot"),
        Type::Dynamic(facet) => {
            push_text(stack, "]");
            stack.push(RenderTask::Node(*facet));
            push_text(stack, "Dynamic[");
        }
        Type::Nominal { class, args } => {
            if args.is_empty() {
                push_owned(stack, format!("Class<{}>", class.0));
            } else {
                push_children_sequence(
                    stack,
                    Cow::Owned(format!("Class<{}>[", class.0)),
                    args,
                    ", ",
                    "]",
                );
            }
        }
        Type::Singleton(class) => {
            push_owned(stack, format!("singleton(Class<{}>)", class.0));
        }
        Type::Constant(Scalar::Nil) => push_text(stack, "nil"),
        Type::Constant(value) => push_owned(stack, format!("Constant[{}]", scalar(value))),
        Type::Tuple(elements) => {
            push_children_sequence(stack, Cow::Borrowed("Tuple["), elements, ", ", "]");
        }
        Type::HashShape(members, open) => push_internal_hash_shape(stack, members, *open),
        Type::IntegerRange { min, max } => {
            let lo = min.map(|v| v.to_string()).unwrap_or_default();
            let hi = max.map(|v| v.to_string()).unwrap_or_default();
            push_owned(stack, format!("({lo}..{hi})"));
        }
        Type::FloatRange(r) => push_owned(stack, internal_float_range(r)),
        Type::Refined { base, refinement } => {
            push_owned(stack, format!("[refine #{}]", refinement.0));
            stack.push(RenderTask::Node(*base));
        }
        Type::Difference { base, removed } => {
            stack.push(RenderTask::Node(*removed));
            push_text(stack, " - ");
            stack.push(RenderTask::Node(*base));
        }
        Type::Intersection(members) => {
            push_children_sequence(stack, Cow::Borrowed(""), members, " & ", "");
        }
        Type::Complement(inner) => {
            stack.push(RenderTask::Node(*inner));
            push_text(stack, "~");
        }
        Type::App { uri, args } => {
            if args.is_empty() {
                push_owned(stack, format!("App[{}]", uri.0));
            } else {
                push_children_sequence(
                    stack,
                    Cow::Owned(format!("App[{}, ", uri.0)),
                    args,
                    ", ",
                    "]",
                );
            }
        }
        Type::DataInstance { class, members } => {
            push_text(stack, ")");
            for (index, (name, ty)) in members.iter().enumerate().rev() {
                stack.push(RenderTask::Node(*ty));
                push_owned(stack, format!("{name}: "));
                if index > 0 {
                    push_text(stack, ", ");
                }
            }
            push_owned(stack, format!("Data<{}>(", class.0));
        }
        Type::Void => push_text(stack, "void"),
        Type::SelfType => push_text(stack, "self"),
        Type::Instance => push_text(stack, "instance"),
        Type::ClassType => push_text(stack, "class"),
        Type::Union(members) => {
            if is_bool_pair(i, id) {
                push_text(stack, "bool");
            } else if members.len() == 1 {
                stack.push(RenderTask::Node(members[0]));
            } else {
                push_buffered_children(
                    stack,
                    members,
                    RenderTask::CombineInternalUnion {
                        count: members.len(),
                    },
                );
            }
        }
    }
}

fn push_internal_hash_shape(stack: &mut Vec<RenderTask>, members: &[ShapeMember], open: bool) {
    push_text(stack, "}");
    if open {
        push_text(stack, "...");
        if !members.is_empty() {
            push_text(stack, ", ");
        }
    }
    for (index, member) in members.iter().enumerate().rev() {
        stack.push(RenderTask::Node(member.value));
        let optional = if member.optional { "?" } else { "" };
        push_owned(stack, format!("{}{} => ", shape_key(&member.key), optional));
        if index > 0 {
            push_text(stack, ", ");
        }
    }
    push_text(stack, "{");
}

/// A class id's name, or the `Class<id>` fallback when `resolve` cannot name it.
fn named_class(class: ClassId, resolve: &dyn Fn(ClassId) -> Option<String>) -> String {
    resolve(class).unwrap_or_else(|| format!("Class<{}>", class.0))
}

/// The reference's `Type#erase_to_rbs` — a **valid-RBS erasure** of a carrier.
///
/// Distinct from [`describe_named`] (the human-facing display): erasure
/// generalizes the value-pins RBS cannot spell so the output is always
/// well-formed RBS — a non-primitive `Constant` erases to its class name
/// (`3.5` → `Float`), an `IntegerRange` to `Integer`, an open / non-symbol-keyed
/// `HashShape` to `Hash[K, V]`, and a `Dynamic` to `untyped`. Primitive
/// value-pins are PRESERVED (`3`, `"hi"`, `:sym`, `[1, 2, 3]`, `{ a: 1 }`) — the
/// erasure keeps the tuple / record spelling RBS *does* support. Unions dedup and
/// short-circuit to `untyped`, with NO `bool` / `T?` collapse (that is
/// display-only in `describe_named`).
///
/// This is the substrate `rigor sig-gen` will consume; it is surfaced today
/// through `type-of`'s `erased:` field. `resolve` maps a [`ClassId`] to its name
/// exactly as [`describe_named`] uses it (core RBS + project `sig/`).
pub fn erase_to_rbs_named(
    i: &Interner,
    id: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
) -> String {
    render_stream(RenderKind::Erase(resolve), i, id)
}

/// One node's `erase_to_rbs_named` string, given its children's erased strings
/// (`at(child)` — see [`render_postorder`]).
#[cfg(test)]
fn erase_node<'m>(
    i: &Interner,
    id: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
    at: &'m dyn Fn(TypeId) -> &'m str,
) -> String {
    match i.get(id) {
        Type::Top => "top".to_string(),
        Type::Bottom => "bot".to_string(),
        // Any dynamic-origin value erases to `untyped` (its class name is unknown).
        Type::Dynamic(_) => "untyped".to_string(),

        Type::Nominal { class, args } => {
            let name = named_class(*class, resolve);
            if args.is_empty() {
                name
            } else {
                let inner: Vec<&str> = args.iter().map(|&a| at(a)).collect();
                format!("{name}[{}]", inner.join(", "))
            }
        }
        Type::Singleton(class) => format!("singleton({})", named_class(*class, resolve)),

        Type::Constant(s) => scalar_erase(s),

        Type::Tuple(elems) => {
            if elems.is_empty() {
                "[]".to_string()
            } else {
                let inner: Vec<&str> = elems.iter().map(|&e| at(e)).collect();
                format!("[{}]", inner.join(", "))
            }
        }

        Type::HashShape(_, true) => "Hash[top, top]".to_string(),
        Type::HashShape(members, false) => erase_hash_shape(i, members, resolve, at),

        // A refined integer range generalizes to the nominal `Integer` (the RBS
        // has no `int<lo, hi>` spelling).
        Type::IntegerRange { .. } => "Integer".to_string(),
        Type::FloatRange(_) => "Float".to_string(),

        Type::Union(members) => erase_union(members, at),

        // A difference erases through its base; an intersection through its first
        // member (reference `Difference` / `Intersection#erase_to_rbs`).
        Type::Difference { base, .. } => at(*base).to_string(),
        Type::Intersection(members) => members
            .first()
            .map(|&m| at(m).to_string())
            .unwrap_or_else(|| "untyped".to_string()),
        Type::Refined { base, .. } => at(*base).to_string(),

        // Carriers with no faithful RBS spelling in this port erase conservatively
        // to `untyped` — always sound (it widens, never narrows).
        Type::Complement(_) | Type::App { .. } => "untyped".to_string(),

        // reference `DataInstance#erase_to_rbs` → the class name, or `Data` when
        // the class is anonymous / unresolved.
        Type::DataInstance { class, .. } => resolve(*class).unwrap_or_else(|| "Data".to_string()),

        // Valid RBS keyword carriers render literally.
        Type::Void => "void".to_string(),
        Type::SelfType => "self".to_string(),
        Type::Instance => "instance".to_string(),
        Type::ClassType => "class".to_string(),
    }
}

/// The subterm ids a node's `erase_to_rbs_named` string depends on — fewer
/// than [`named_children`]: a `Dynamic` facet, a `Complement`/`App` payload,
/// `DataInstance` members and a `removed` difference side all erase without
/// being rendered, and an `Intersection` renders only its first member.
#[cfg(test)]
fn erase_children(ty: &Type, out: &mut Vec<TypeId>) {
    match ty {
        Type::Nominal { args, .. } => out.extend_from_slice(args),
        Type::Tuple(elems) | Type::Union(elems) => out.extend_from_slice(elems),
        Type::HashShape(ms, _) => out.extend(ms.iter().map(|m| m.value)),
        Type::Intersection(ms) => out.extend(ms.first()),
        Type::Difference { base, .. } | Type::Refined { base, .. } => out.push(*base),
        _ => {}
    }
}

/// A `Constant` scalar erased to valid RBS (reference `Constant#erase_to_rbs`):
/// `true`/`false`/`nil` and integers keep their literal spelling; a symbol / string
/// keeps its `inspect` form; every OTHER constant (here, only a `Float`)
/// generalizes to its class name — the reference's `else value.class.name` branch.
fn scalar_erase(s: &Scalar) -> String {
    match s {
        Scalar::Bool(true) => "true".to_string(),
        Scalar::Bool(false) => "false".to_string(),
        Scalar::Nil => "nil".to_string(),
        Scalar::Int(n) => n.to_string(),
        Scalar::BigInt(digits) => digits.clone(),
        Scalar::Str(v) => ruby_inspect_dq(v),
        Scalar::BrokenStr(b) => ruby_inspect_bytes(b),
        Scalar::Sym(v) => symbol_inspect(v),
        Scalar::Float(_) => "Float".to_string(),
        // Reference `Constant#erase_to_rbs`: `Range[<endpoint classes>]` or
        // `Range[untyped]` when neither endpoint is present.
        Scalar::Range(r) => format!("Range[{}]", range_element_rbs(r)),
        Scalar::Regexp(_) => "Regexp".to_string(),
        Scalar::Opaque(o) => o.class.to_string(),
    }
}

/// The element bound `Constant#erase_to_rbs` spells for a Range constant:
/// the distinct endpoint classes sorted by name, or `untyped` when the range
/// has no endpoint.
pub fn range_element_rbs(r: &RangeScalar) -> String {
    let class_of = |s: &Scalar| match s {
        Scalar::Int(_) | Scalar::BigInt(_) => "Integer",
        Scalar::Float(_) => "Float",
        Scalar::Str(_) | Scalar::BrokenStr(_) => "String",
        _ => "untyped",
    };
    let mut classes: Vec<&str> = [r.begin(), r.end()]
        .into_iter()
        .flatten()
        .map(class_of)
        .filter(|c| *c != "untyped")
        .collect();
    classes.sort_unstable();
    classes.dedup();
    if classes.is_empty() {
        "untyped".to_string()
    } else {
        classes.join(" | ")
    }
}

/// A static `Range` as Ruby's `Range#inspect` spells it (`1..3`, `1...3`,
/// `"a".."c"`, `1..`, `..3`). Missing endpoints print empty, matching Ruby.
pub fn range_inspect(r: &RangeScalar) -> String {
    let mut out = String::new();
    if let Some(begin) = r.begin() {
        out.push_str(&scalar_inspect(begin));
    }
    out.push_str(if r.exclude_end() { "..." } else { ".." });
    if let Some(end) = r.end() {
        out.push_str(&scalar_inspect(end));
    }
    out
}

/// A static `Range` as Ruby's `Range#to_s` spells it: endpoints via `to_s`
/// (strings unquoted), missing endpoints empty (`1..`, `..3`, `"a..c"`).
pub fn range_to_s(r: &RangeScalar) -> String {
    let endpoint_to_s = |s: &Scalar| -> String {
        match s {
            Scalar::Int(v) => v.to_string(),
            Scalar::BigInt(digits) => digits.clone(),
            Scalar::Str(v) => v.clone(),
            Scalar::BrokenStr(b) => String::from_utf8_lossy(b).into_owned(),
            Scalar::Float(f) => named_float(*f),
            Scalar::Sym(v) => v.clone(),
            Scalar::Bool(b) => b.to_string(),
            Scalar::Nil => String::new(),
            Scalar::Range(inner) => range_to_s(inner),
            Scalar::Regexp(r) => r.inspect(),
            Scalar::Opaque(o) => o.repr.clone(),
        }
    };
    let mut out = String::new();
    if let Some(begin) = r.begin() {
        out.push_str(&endpoint_to_s(begin));
    }
    out.push_str(if r.exclude_end() { "..." } else { ".." });
    if let Some(end) = r.end() {
        out.push_str(&endpoint_to_s(end));
    }
    out
}

/// A union erased (reference `Union#erase_to_rbs`): each member erased, the whole
/// short-circuiting to `untyped` if any member is `untyped`, else the members
/// deduped (first-occurrence order, Ruby `Array#uniq`) and joined with ` | `.
/// No `bool` / `T?` collapse — those are display-only.
#[cfg(test)]
fn erase_union<'m>(members: &[TypeId], at: &'m dyn Fn(TypeId) -> &'m str) -> String {
    let erased: Vec<String> = members.iter().map(|&m| at(m).to_string()).collect();
    if erased.iter().any(|e| e == "untyped") {
        return "untyped".to_string();
    }
    uniq_join(erased)
}

/// A closed `HashShape` erased (reference `HashShape#erase_to_rbs`): an empty
/// shape erases to `{}`; a shape with any non-symbol key generalizes to
/// `Hash[K, V]` (RBS record keys must be symbols); an all-symbol shape keeps
/// the record spelling `{ key: T, ?opt: T }`. The open-shape arm is handled
/// before this helper and erases to the reference's `Hash[top, top]`.
#[cfg(test)]
fn erase_hash_shape<'m>(
    i: &Interner,
    members: &[ShapeMember],
    resolve: &dyn Fn(ClassId) -> Option<String>,
    at: &'m dyn Fn(TypeId) -> &'m str,
) -> String {
    if members.is_empty() {
        return "{}".to_string();
    }
    if !members.iter().all(|m| matches!(m.key, ShapeKey::Sym(_))) {
        return hash_erasure(i, members, resolve, at);
    }
    let rendered: Vec<String> = members
        .iter()
        .map(|m| {
            let ShapeKey::Sym(name) = &m.key else {
                unreachable!()
            };
            let key = if m.optional {
                format!("?{name}")
            } else {
                name.clone()
            };
            format!("{key}: {}", at(m.value))
        })
        .collect();
    format!("{{ {} }}", rendered.join(", "))
}

/// Generalize a non-symbol-keyed (or otherwise non-record) shape to a
/// `Hash[K, V]` bound: the key type is the union of each key's class, the value
/// type the union of the member values (reference `HashShape#hash_erasure`).
///
/// The reference builds `union(*key_types)` / `union(*pairs.values)`, and its
/// normalizer orders union members by `describe(:short)` (combinator.rb `sort_by
/// { |m| m.describe(:short) }`), so both the key and value member lists are
/// sorted by that display string before being erased — NOT by rigor-rs's own
/// tag/ClassId canonical order. We reproduce that here so the erased bound is
/// byte-identical to the oracle's (load-bearing for sig-gen output).
#[cfg(test)]
fn hash_erasure<'m>(
    i: &Interner,
    members: &[ShapeMember],
    resolve: &dyn Fn(ClassId) -> Option<String>,
    at: &'m dyn Fn(TypeId) -> &'m str,
) -> String {
    // Key bound: every key class's `describe(:short)` equals its erasure (a
    // nominal renders its name; the `true`/`false`/`nil` literals render
    // themselves), so sorting the erase strings reproduces the reference's
    // describe-sorted union member order; `uniq_join` then dedups.
    let mut key_strs: Vec<String> = members
        .iter()
        .map(|m| shape_key_class_name(&m.key))
        .collect();
    key_strs.sort();
    let key_type = uniq_join(key_strs);

    // Value bound: sort the value TYPES by their `describe(:short)` (the
    // reference's canonical union order), then erase each in that order; a single
    // `untyped` member collapses the whole union (reference `Union#erase_to_rbs`).
    let mut vals: Vec<TypeId> = members.iter().map(|m| m.value).collect();
    vals.sort_by_key(|&v| describe_named(i, v, resolve));
    let val_erased: Vec<String> = vals.iter().map(|&v| at(v).to_string()).collect();
    let value_type = if val_erased.iter().any(|e| e == "untyped") {
        "untyped".to_string()
    } else {
        uniq_join(val_erased)
    };
    format!("Hash[{key_type}, {value_type}]")
}

/// The RBS class name a shape key's value belongs to (reference
/// `hash_erasure_key_type`'s `nominal_of(key.class)`).
fn shape_key_class_name(k: &ShapeKey) -> String {
    match k {
        ShapeKey::Sym(_) => "Symbol".to_string(),
        ShapeKey::Str(_) | ShapeKey::BrokenStr(_) => "String".to_string(),
        ShapeKey::Int(_) | ShapeKey::BigInt(_) => "Integer".to_string(),
        ShapeKey::Float(_) => "Float".to_string(),
        // Reference `hash_erasure_key_type`: the `true` / `false` / `nil`
        // singletons keep their literal carrier (the constant IS the class's
        // whole value set, and RBS spells the literal), unlike Integer/Float
        // which widen to the class nominal.
        ShapeKey::Bool(true) => "true".to_string(),
        ShapeKey::Bool(false) => "false".to_string(),
        ShapeKey::Nil => "nil".to_string(),
        ShapeKey::Other => "untyped".to_string(),
    }
}

/// Join strings with ` | `, deduping in first-occurrence order (Ruby
/// `Array#uniq` semantics) — the shared spelling of an erased union.
fn uniq_join(items: Vec<String>) -> String {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|e| seen.insert(e.clone()))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// A `Constant` scalar as Ruby's `inspect` renders it (reference
/// `Constant#describe`): strings quoted, symbols colon-prefixed (`:foo`,
/// `:"a b"` — [`symbol_inspect`]), floats always with a decimal (`3.0`, not
/// `3`), a Bignum by its exact decimal spelling, everything else by its
/// natural spelling. Public so message renderers outside this module (e.g.
/// `rigor-rules`) spell a literal identically.
pub fn scalar_inspect(s: &Scalar) -> String {
    match s {
        Scalar::Str(v) => ruby_inspect_dq(v),
        Scalar::BrokenStr(b) => ruby_inspect_bytes(b),
        Scalar::Sym(v) => symbol_inspect(v),
        Scalar::Int(n) => n.to_string(),
        Scalar::BigInt(digits) => digits.clone(),
        Scalar::Float(f) => named_float(*f),
        Scalar::Bool(b) => b.to_string(),
        Scalar::Nil => "nil".to_string(),
        Scalar::Range(r) => range_inspect(r),
        Scalar::Regexp(r) => r.inspect(),
        Scalar::Opaque(o) => o.repr.clone(),
    }
}

/// Ruby `Symbol#inspect` (`rb_sym_inspect`): `:name` when the name is a valid
/// bare symbol spelling (`rb_str_symname_p` — an identifier/method name, a
/// `@`/`@@`/`$` variable name, or a spelled operator), else `:"escaped"` with
/// the double-quoted `inspect` escaping (rigor-rs#194 — `:"a b"`, not `:a b`).
fn symbol_inspect(name: &str) -> String {
    if bare_symname(name) {
        format!(":{name}")
    } else {
        format!(":{}", ruby_inspect_dq(name))
    }
}

/// The operator spellings Ruby's `rb_enc_symname_type` recognises as bare
/// symbol names — unary/binary operators plus `+@`, `-@`, `[]`, `[]=` and
/// backtick. Verified against `Symbol#inspect` on the pinned toolchain.
const OPERATOR_SYMNAMES: &[&str] = &[
    "+", "-", "*", "**", "/", "%", "==", "===", "=~", "!~", "!=", "<", "<=", "<=>", ">", ">=",
    "<<", ">>", "&", "|", "^", "~", "+@", "-@", "[]", "[]=", "`", "!",
];

/// One character that may appear inside a Ruby identifier (`is_identchar`).
/// On the PINNED Ruby (4.x) the check is encoding-aware: ANY printable
/// multi-byte char counts, not just alphanumerics — `:§`, `:١` and `:😀`
/// inspect bare (rigor-rs#493 item 3 review).
fn identchar(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && ruby_symbol_printable(c))
}

/// `is_global_name_punct`'s byte set (parse.y `SPECIAL_PUNCT`): the
/// single-character specials a `$` tail may be (`$$`, `$~`, `$'`, `$0`, `$,`
/// …). `0` is here rather than in the digit loop, so `:"$00"` quotes.
const GLOBAL_NAME_PUNCT: &[char] = &[
    '~', '*', '$', '?', '!', '@', '/', '\\', ';', ',', '.', '=', ':', '<', '>', '"', '&', '`',
    '\'', '+', '0',
];

/// `is_special_global_name` (symbol.c): the tail after `$` — one punct byte
/// (`$$`), `-` plus one identchar (`$-a`, `$-9`; `:"$-!"` and `:"$-ab"`
/// quote), or an all-digit tail (`$12`, `$5`). Checked before the identifier
/// path, mirroring the C order.
fn special_global_tail(tail: &str) -> bool {
    let mut chars = tail.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if GLOBAL_NAME_PUNCT.contains(&first) {
        return chars.next().is_none();
    }
    if first == '-' {
        return chars.next().is_some_and(identchar) && chars.next().is_none();
    }
    first.is_ascii_digit() && chars.all(|c| c.is_ascii_digit())
}

/// The identifier half of `rb_enc_symname_type`: a `_`/ASCII-alpha first char
/// then identchars — plus, for locals and constants only, one trailing
/// `?`/`!`/`=` sigil (`foo?`, `Foo=`). `$`/`@`/`@@` names reject all three
/// (`:"$foo?"`, `:"@x="` quote).
fn ident_tail(name: &str, allow_sigil: bool) -> bool {
    let mut chars = name.chars();
    // First char: `_`, an ASCII letter, or — encoding-aware on the pinned
    // Ruby — any printable multi-byte char (`:é`, `:١` inspect bare).
    if !chars.next().is_some_and(|c| {
        c == '_' || c.is_ascii_alphabetic() || (!c.is_ascii() && ruby_symbol_printable(c))
    }) {
        return false;
    }
    if chars.all(identchar) {
        return true;
    }
    if !allow_sigil {
        return false;
    }
    let Some(last) = name.chars().last() else {
        return false;
    };
    matches!(last, '?' | '!' | '=') && name[..name.len() - last.len_utf8()].chars().all(identchar)
}

/// The `rb_str_symname_p` half of [`symbol_inspect`]: whether `name` inspects
/// as `:name` without quotes.
fn bare_symname(name: &str) -> bool {
    if OPERATOR_SYMNAMES.contains(&name) {
        return true;
    }
    match name.chars().next() {
        // `$` — a `is_special_global_name` tail (`$$`, `$-a`, `$12`) or a
        // plain global identifier (`$foo`, `$_x`); sigils are never allowed.
        Some('$') => special_global_tail(&name[1..]) || ident_tail(&name[1..], false),
        // `@`/`@@` — an identifier tail, no sigils (`:"@x?"` quotes).
        Some('@') => ident_tail(name.strip_prefix("@@").unwrap_or(&name[1..]), false),
        // A local or constant name — one trailing `?`/`!`/`=` allowed.
        Some(_) => ident_tail(name, true),
        None => false,
    }
}

/// Ruby's double-quoted `inspect` escaping for a symbol name or string body —
/// on the PINNED Ruby (4.x), `rb_str_inspect` spells `"`, `\`, the named
/// escapes `\n` `\t` `\r` `\a` `\b` `\f` `\v` `\e`, and every OTHER
/// non-printable as `\uNNNN` (uppercase hex — `\u0000`, `\u007F`, `\u0085`,
/// `\u2028`), never `\xNN` or `\0`; above U+FFFF it spells `\u{XXXXX}`.
/// Plus the interpolation-guard `\#` before `{`/`@`/`$`. Non-ASCII PRINTABLE
/// characters are emitted raw (`"é"`), matching the same documented bound as
/// `rigor-parse`'s `ruby_inspect_string`.
fn ruby_inspect_dq(s: &str) -> String {
    ruby_inspect_units(s.chars().map(InspectUnit::Char), s.len())
}

/// Ruby `String#inspect` of a UTF-8 String whose bytes may be invalid
/// ([`Scalar::BrokenStr`]): `rb_str_inspect` walks with
/// `rb_enc_precise_mbclen`, prints each valid character as
/// [`ruby_inspect_dq`] does and each byte it cannot decode as `\xHH`
/// (uppercase hex, one per byte — a truncated `"\xE3\x81"` is two), so
/// `"\xFFa\u00e9"` inspects `"\xFFaé"` (rigor-rs#280).
pub fn ruby_inspect_bytes(b: &[u8]) -> String {
    let units = b.utf8_chunks().flat_map(|chunk| {
        chunk
            .valid()
            .chars()
            .map(InspectUnit::Char)
            .chain(chunk.invalid().iter().map(|&byte| InspectUnit::Byte(byte)))
    });
    ruby_inspect_units(units, b.len())
}

/// One step of `rb_str_inspect`'s walk: a decoded character, or a byte the
/// encoding cannot decode there.
#[derive(Clone, Copy)]
enum InspectUnit {
    Char(char),
    Byte(u8),
}

fn ruby_inspect_units(units: impl Iterator<Item = InspectUnit>, len: usize) -> String {
    let mut out = String::with_capacity(len + 2);
    out.push('"');
    let mut units = units.peekable();
    while let Some(unit) = units.next() {
        let c = match unit {
            InspectUnit::Char(c) => c,
            InspectUnit::Byte(byte) => {
                out.push_str(&format!("\\x{byte:02X}"));
                continue;
            }
        };
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\x0b' => out.push_str("\\v"),
            '\x1b' => out.push_str("\\e"),
            '#' => {
                if matches!(
                    units.peek(),
                    Some(InspectUnit::Char('{' | '@' | '$'))
                ) {
                    out.push('\\');
                }
                out.push('#');
            }
            c if !ruby_printable(c) => out.push_str(&ruby_unicode_escape(c)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Ruby `Float#inspect` always shows a decimal point (`3.0.inspect == "3.0"`),
/// unlike Rust's `3.0_f64.to_string() == "3"`.
fn named_float(f: f64) -> String {
    ruby_float_to_s(f)
}

/// Ruby `Float#to_s` / `Float#inspect` spelling: a decimal point is always
/// present (`3.0.to_s == "3.0"`, `3.14.to_s == "3.14"`); non-finite inputs
/// spell `NaN` / `±Infinity` as Ruby does. The scientific switch is CRuby's
/// `flo_to_s` rule over the shortest round-trip digits (`d.ddd` with decimal
/// exponent `E`): exponential when `E <= -5` (`1e-5` → `"1.0e-05"`) or when
/// `E >= 16` (`1e16` → `"1.0e+16"`), plus the integral corner at `E == 15` —
/// `1e15` and `1234567890123456.0` print `"...e+15"` while a value with real
/// fraction digits at the same magnitude stays decimal
/// (`1234567890123456.8`, `999999999999999.9`). The exponent comes from
/// `{:e}`'s shortest-round-trip digits, NOT `log10().floor()` — the latter
/// rounds `999999999999999.9` up to `1e15` and picks scientific wrongly.
/// Exposed for the Kernel `String()` / `sprintf` folds (`kernel_fold`), which
/// must reproduce Ruby's `to_s` byte-for-byte.
pub fn ruby_float_to_s(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f.is_sign_positive() {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if f == 0.0 {
        // Preserves `-0.0` (Ruby: `(-0.0).to_s == "-0.0"`).
        return format!("{f:.1}");
    }
    // `{:e}` is Rust's shortest-round-trip scientific ("1e20", "3.14e0",
    // "-9.999999999999999e14") — the same digits Ruby's dtoa emits, sign
    // included (`-1e20` must render `-1.0e+20`, not `1.0e+20`).
    let sci = format!("{f:e}");
    let Some((_, exp_str)) = sci.split_once('e') else {
        return f.to_string();
    };
    let exp10: i32 = exp_str.parse().unwrap_or(0);
    let use_exp = exp10 <= -5 || exp10 >= 16 || (exp10 == 15 && f == f.trunc());
    if !use_exp {
        if f == f.trunc() {
            format!("{f:.1}")
        } else {
            f.to_string()
        }
    } else {
        // Re-dress the shortest-round-trip mantissa as Ruby's: a decimal
        // point in the mantissa and a signed at-least-two-digit exponent.
        let Some((mant, _)) = sci.split_once('e') else {
            return sci;
        };
        let sign = if exp10 < 0 { "-" } else { "+" };
        let mantissa = if mant.contains('.') {
            mant.to_string()
        } else {
            format!("{mant}.0")
        };
        format!("{mantissa}e{sign}{:02}", exp10.abs())
    }
}

/// A HashShape key as the reference `render_key` renders it: a symbol bare
/// (keyword style `name:`), a string quoted.
fn named_key_prefix(k: &ShapeKey) -> String {
    // Reference `HashShape#key_prefix` (v0.4.7, #2449): an identifier
    // Symbol (`BARE_RECORD_KEY = /\A[A-Za-z_][A-Za-z0-9_]*[?!]?\z/`) is a bare
    // key with a colon (`a:`); any other Symbol is a quoted Symbol literal with
    // a fat arrow (`:"a-b" =>`); every other key, a String included, is its
    // `inspect` literal with a fat arrow (`"k" =>`, `1 =>`, `nil =>`).
    match k {
        ShapeKey::Sym(s) if is_bare_record_key(s) => format!("{s}:"),
        ShapeKey::Sym(s) => format!(":{} =>", ruby_inspect_dq(s)),
        ShapeKey::Str(s) => format!("{} =>", ruby_inspect_dq(s)),
        ShapeKey::BrokenStr(b) => format!("{} =>", ruby_inspect_bytes(b)),
        ShapeKey::Int(v) => format!("{v} =>"),
        ShapeKey::BigInt(digits) => format!("{digits} =>"),
        ShapeKey::Float(bits) => format!("{} =>", named_float(f64::from_bits(*bits))),
        ShapeKey::Bool(b) => format!("{b} =>"),
        ShapeKey::Nil => "nil =>".to_string(),
        ShapeKey::Other => "_ =>".to_string(),
    }
}

/// Reference `HashShape::BARE_RECORD_KEY`.
fn is_bare_record_key(s: &str) -> bool {
    let b = s.as_bytes();
    let Some((&first, rest)) = b.split_first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let rest = match rest.split_last() {
        Some((&last, init)) if last == b'?' || last == b'!' => init,
        _ => rest,
    };
    rest.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

/// A `FloatRange` as the reference renders it: the two canonical aliases,
/// else `Float[lo..hi]` with an infinite end elided where Ruby's literal can
/// (reference `FloatRange#describe` + `generic_description`).
fn named_float_range(r: &FloatRangeScalar) -> String {
    if r.min_value() == f64::NEG_INFINITY && r.canonical_max() == f64::INFINITY {
        return "non-nan-float".to_string();
    }
    if r.min_value() == -f64::MAX && r.canonical_max() == f64::MAX {
        return "finite-float".to_string();
    }
    let op = if r.exclude_end() { "..." } else { ".." };
    let lo = if r.min_value() == f64::NEG_INFINITY {
        String::new()
    } else {
        float_range_bound(r.min_value())
    };
    let hi = if r.max_value() == f64::INFINITY && !r.exclude_end() {
        String::new()
    } else {
        float_range_bound(r.max_value())
    };
    format!("Float[{lo}{op}{hi}]")
}

fn float_range_bound(value: f64) -> String {
    if value == f64::INFINITY {
        "Float::INFINITY".to_string()
    } else if value == f64::NEG_INFINITY {
        "-Float::INFINITY".to_string()
    } else if value == f64::MAX {
        "Float::MAX".to_string()
    } else if value == -f64::MAX {
        "-Float::MAX".to_string()
    } else {
        named_float(value)
    }
}

fn internal_float_range(r: &FloatRangeScalar) -> String {
    let op = if r.exclude_end() { "..." } else { ".." };
    format!("({}{}{})", named_float(r.min_value()), op, named_float(r.max_value()))
}

/// An `IntegerRange` as the reference renders it: a named alias for the five
/// canonical unbounded ranges, else `int<lo, hi>` with an open bound spelled
/// `min`/`max` (reference `ALIAS_NAMES` + `generic_description`).
fn named_integer_range(min: Option<i64>, max: Option<i64>) -> String {
    match (min, max) {
        (None, None) => "int".to_string(),
        (Some(1), None) => "positive-int".to_string(),
        (Some(0), None) => "non-negative-int".to_string(),
        (None, Some(-1)) => "negative-int".to_string(),
        (None, Some(0)) => "non-positive-int".to_string(),
        (lo, hi) => {
            let lo = lo.map_or_else(|| "min".to_string(), |v| v.to_string());
            let hi = hi.map_or_else(|| "max".to_string(), |v| v.to_string());
            format!("int<{lo}, {hi}>")
        }
    }
}

/// The `Difference#canonical_name` shorthand (`type/difference.rb`): when
/// `removed` is the *empty witness* of `base` (`Constant[""]` for String,
/// `Constant[0]` for Integer, `Tuple[]` for Array, `HashShape{}` for Hash),
/// the carrier prints its imported-built-in kebab name — `non-empty-string`,
/// `non-zero-int`, `non-empty-array[T]`, `non-empty-hash[K, V]` — with the
/// parameterised bases keeping their type-args in the canonical form.
/// Anything else is `None` so the caller renders `base - removed`.
#[cfg(test)]
fn difference_canonical_name<'m>(
    i: &Interner,
    base: TypeId,
    removed: TypeId,
    resolve: &dyn Fn(ClassId) -> Option<String>,
    at: &'m dyn Fn(TypeId) -> &'m str,
) -> Option<String> {
    let Type::Nominal { class, args } = i.get(base) else {
        return None;
    };
    let name = resolve(*class)?;
    match name.as_str() {
        "String" => matches!(i.get(removed), Type::Constant(Scalar::Str(s)) if s.is_empty())
            .then(|| "non-empty-string".to_string()),
        "Integer" => matches!(i.get(removed), Type::Constant(Scalar::Int(0)))
            .then(|| "non-zero-int".to_string()),
        "Array" => matches!(i.get(removed), Type::Tuple(elems) if elems.is_empty()).then(|| {
            match args.first() {
                Some(&elem) => format!("non-empty-array[{}]", at(elem)),
                None => "non-empty-array".to_string(),
            }
        }),
        "Hash" => matches!(i.get(removed), Type::HashShape(ms, false) if ms.is_empty()).then(|| {
            match (args.first(), args.get(1)) {
                (Some(&k), Some(&v)) => format!("non-empty-hash[{}, {}]", at(k), at(v)),
                _ => "non-empty-hash".to_string(),
            }
        }),
        _ => None,
    }
}

/// A union as the reference `Union#describe` renders it: an optional union
/// (`T | nil`, one logical non-nil member) collapses to `T?`; a `true | false`
/// pair collapses to `bool`; otherwise the members join with ` | `.
#[cfg(test)]
fn named_union<'m>(i: &Interner, members: &[TypeId], at: &'m dyn Fn(TypeId) -> &'m str) -> String {
    let is_nil = |id: TypeId| matches!(i.get(id), Type::Constant(Scalar::Nil));
    let is_bool_lit = |id: TypeId| matches!(i.get(id), Type::Constant(Scalar::Bool(_)));
    let has_true = members
        .iter()
        .any(|&m| matches!(i.get(m), Type::Constant(Scalar::Bool(true))));
    let has_false = members
        .iter()
        .any(|&m| matches!(i.get(m), Type::Constant(Scalar::Bool(false))));
    let bool_pair = has_true && has_false;

    let has_nil = members.iter().any(|&m| is_nil(m));
    let significant = members.iter().filter(|&&m| !is_nil(m)).count();
    let logical = significant as i64 - i64::from(bool_pair);

    if has_nil && logical == 1 {
        let inner = if bool_pair {
            "bool".to_string()
        } else {
            let m = *members.iter().find(|&&m| !is_nil(m)).unwrap();
            at(m).to_string()
        };
        return format!("{inner}?");
    }

    if bool_pair {
        // `bool` leads the rendering (the literal pair collapses); the rest
        // keep `sort_members`'s `describe(:short)` order, as below.
        let mut rest: Vec<String> = members
            .iter()
            .filter(|&&m| !is_bool_lit(m))
            .map(|&m| at(m).to_string())
            .collect();
        rest.sort();
        return std::iter::once("bool".to_string())
            .chain(rest)
            .collect::<Vec<_>>()
            .join(" | ");
    }

    // `Combinator.sort_members` (combinator.rb) orders a union's members by
    // `describe(:short)` at CONSTRUCTION — `Union#describe` just joins them.
    // The interner's canonical member order is structural, not rendered, so
    // reproduce the reference's order by sorting the rendered strings
    // (`"s" | 1`, not `1 | "s"`).
    let mut rendered: Vec<&str> = members.iter().map(|&m| at(m)).collect();
    rendered.sort();
    rendered.join(" | ")
}

/// Render `id` as a human-readable string.
pub fn describe(i: &Interner, id: TypeId) -> String {
    render_stream(RenderKind::Internal, i, id)
}

/// One node's `describe` string, given its children's rendered strings
/// (`at(child)` — see [`render_postorder`]).
#[cfg(test)]
fn describe_node<'m>(i: &Interner, id: TypeId, at: &'m dyn Fn(TypeId) -> &'m str) -> String {
    match i.get(id) {
        Type::Top => "top".to_string(),
        Type::Bottom => "bot".to_string(),

        // untyped == Dynamic[top] displays as `Dynamic[top]`. The internal
        // form still records provenance; this is display only.
        Type::Dynamic(facet) => format!("Dynamic[{}]", at(*facet)),

        Type::Nominal { class, args } => {
            // Skeleton: render the nominal as `Class<id>` since the class name
            // table lives elsewhere. // TODO(spec): resolve ClassId to its name
            // (Integer, String, ...) via the class index.
            if args.is_empty() {
                format!("Class<{}>", class.0)
            } else {
                let inner: Vec<&str> = args.iter().map(|&a| at(a)).collect();
                format!("Class<{}>[{}]", class.0, inner.join(", "))
            }
        }

        // The class object itself. Renders the raw ClassId since the class
        // name table lives elsewhere, mirroring `Nominal`'s `Class<id>` style.
        Type::Singleton(class) => format!("singleton(Class<{}>)", class.0),

        // The singleton `nil` is spelled bare (special-types.md prefers the
        // `nil` singleton over `NilClass`/`Constant[nil]`).
        Type::Constant(Scalar::Nil) => "nil".to_string(),
        Type::Constant(s) => format!("Constant[{}]", scalar(s)),

        Type::Tuple(elems) => {
            let inner: Vec<&str> = elems.iter().map(|&e| at(e)).collect();
            format!("Tuple[{}]", inner.join(", "))
        }

        Type::HashShape(members, open) => {
            let mut inner: Vec<String> = members
                .iter()
                .map(|m| {
                    let opt = if m.optional { "?" } else { "" };
                    format!("{}{} => {}", shape_key(&m.key), opt, at(m.value))
                })
                .collect();
            if *open {
                inner.push("...".to_string());
            }
            format!("{{{}}}", inner.join(", "))
        }

        // `(1..10)` style. Open bounds elide the endpoint.
        Type::IntegerRange { min, max } => {
            let lo = min.map(|v| v.to_string()).unwrap_or_default();
            let hi = max.map(|v| v.to_string()).unwrap_or_default();
            format!("({lo}..{hi})")
        }
        Type::FloatRange(r) => internal_float_range(r),

        Type::Refined { base, refinement } => {
            format!("{}[refine #{}]", at(*base), refinement.0)
        }

        Type::Difference { base, removed } => {
            format!("{} - {}", at(*base), at(*removed))
        }

        Type::Intersection(members) => {
            let inner: Vec<&str> = members.iter().map(|&m| at(m)).collect();
            inner.join(" & ")
        }

        Type::Complement(inner) => format!("~{}", at(*inner)),

        Type::App { uri, args } => {
            let inner: Vec<&str> = args.iter().map(|&a| at(a)).collect();
            if inner.is_empty() {
                format!("App[{}]", uri.0)
            } else {
                format!("App[{}, {}]", uri.0, inner.join(", "))
            }
        }

        Type::DataInstance { class, members } => {
            let inner: Vec<String> = members
                .iter()
                .map(|(name, ty)| format!("{}: {}", name, at(*ty)))
                .collect();
            format!("Data<{}>({})", class.0, inner.join(", "))
        }

        Type::Void => "void".to_string(),
        Type::SelfType => "self".to_string(),
        Type::Instance => "instance".to_string(),
        Type::ClassType => "class".to_string(),

        Type::Union(members) => {
            // Display-only collapse of `true | false` to `bool`. Identity is
            // unchanged (the union is still two members internally).
            if is_bool_pair(i, id) {
                return "bool".to_string();
            }
            // `Combinator.sort_members` order: members sorted by their
            // `describe(:short)` string at construction — `Union#describe`
            // joins them as-is. The interner's canonical order is structural,
            // so sort the rendered strings to reproduce it.
            let mut parts: Vec<&str> = members.iter().map(|&m| at(m)).collect();
            parts.sort();
            parts.join(" | ")
        }
    }
}

/// The subterm ids a node's `describe` string depends on — the same edges as
/// [`named_children`] plus `App` args (the internal render spells `App[uri,
/// args]` where the user-facing one prints `App`).
#[cfg(test)]
fn describe_children(ty: &Type, out: &mut Vec<TypeId>) {
    match ty {
        Type::App { args, .. } => out.extend_from_slice(args),
        _ => named_children(ty, out),
    }
}

fn is_nil(i: &Interner, id: TypeId) -> bool {
    matches!(i.get(id), Type::Constant(Scalar::Nil))
}

fn scalar(s: &Scalar) -> String {
    match s {
        Scalar::Int(v) => v.to_string(),
        Scalar::BigInt(digits) => digits.clone(),
        Scalar::Str(v) => ruby_inspect_dq(v),
        Scalar::BrokenStr(b) => ruby_inspect_bytes(b),
        Scalar::Sym(v) => symbol_inspect(v),
        Scalar::Bool(v) => v.to_string(),
        Scalar::Nil => "nil".to_string(),
        Scalar::Float(v) => v.to_string(),
        Scalar::Range(r) => range_inspect(r),
        Scalar::Regexp(r) => r.inspect(),
        Scalar::Opaque(o) => o.repr.clone(),
    }
}

fn shape_key(k: &ShapeKey) -> String {
    match k {
        ShapeKey::Sym(s) => symbol_inspect(s),
        ShapeKey::Str(s) => ruby_inspect_dq(s),
        ShapeKey::BrokenStr(b) => ruby_inspect_bytes(b),
        ShapeKey::Int(v) => v.to_string(),
        ShapeKey::BigInt(digits) => digits.clone(),
        ShapeKey::Float(bits) => named_float(f64::from_bits(*bits)),
        ShapeKey::Bool(b) => b.to_string(),
        ShapeKey::Nil => "nil".to_string(),
        ShapeKey::Other => "_".to_string(),
    }
}

#[cfg(test)]
mod named_tests {
    //! Tests for the reference-faithful [`describe_named`] display layer.
    use super::*;
    use crate::algebra::Algebra;
    use crate::ty::ShapeMember;

    fn resolver(class: ClassId) -> Option<String> {
        match class.0 {
            1 => Some("Integer".to_string()),
            2 => Some("String".to_string()),
            3 => Some("Array".to_string()),
            7 => Some("Time".to_string()),
            _ => None,
        }
    }

    fn nominal(i: &mut Interner, id: u32, args: Vec<TypeId>) -> TypeId {
        i.intern(Type::Nominal {
            class: ClassId(id),
            args,
        })
    }

    #[test]
    fn nominal_and_generic() {
        let mut i = Interner::new();
        let int = nominal(&mut i, 1, vec![]);
        assert_eq!(describe_named(&i, int, &resolver), "Integer");
        let arr = nominal(&mut i, 3, vec![int]);
        assert_eq!(describe_named(&i, arr, &resolver), "Array[Integer]");
        let unknown = nominal(&mut i, 99, vec![]);
        assert_eq!(describe_named(&i, unknown, &resolver), "Class<99>");
    }

    #[test]
    fn constants_use_ruby_inspect() {
        let mut i = Interner::new();
        let three = i.int(3);
        assert_eq!(describe_named(&i, three, &resolver), "3");
        let s = i.intern(Type::Constant(Scalar::Str("hi".to_string())));
        assert_eq!(describe_named(&i, s, &resolver), "\"hi\"");
        let sym = i.intern(Type::Constant(Scalar::Sym("foo".to_string())));
        assert_eq!(describe_named(&i, sym, &resolver), ":foo");
        let f = i.intern(Type::Constant(Scalar::Float(3.0)));
        assert_eq!(describe_named(&i, f, &resolver), "3.0");
        let nil = i.nil();
        assert_eq!(describe_named(&i, nil, &resolver), "nil");
    }

    #[test]
    fn quoted_symbols_and_bignum_constants() {
        let mut i = Interner::new();
        // rigor-rs#194 — `Symbol#inspect` quotes a name that cannot spell bare
        // (`:"a b"`), escapes like a double-quoted string, and keeps every
        // bare-able form unquoted (`:foo`, `:foo?`, `:[]`, `:$x`, `:@iv`).
        let quoted = i.intern(Type::Constant(Scalar::Sym("a b".to_string())));
        assert_eq!(describe_named(&i, quoted, &resolver), ":\"a b\"");
        let tup = i.intern(Type::Tuple(vec![quoted]));
        assert_eq!(describe_named(&i, tup, &resolver), "[:\"a b\"]");
        for (name, want) in [
            ("foo?", ":foo?"),
            ("Foo", ":Foo"),
            ("[]=", ":[]="),
            ("$x", ":$x"),
            ("@iv", ":@iv"),
            ("a=b", ":\"a=b\""),
            ("a\"b", ":\"a\\\"b\""),
        ] {
            let sym = i.intern(Type::Constant(Scalar::Sym(name.to_string())));
            assert_eq!(describe_named(&i, sym, &resolver), want, ":{name}");
        }
        // A Bignum renders its exact decimal spelling — `Integer#inspect`.
        let big = i.intern(Type::Constant(Scalar::BigInt(
            "99999999999999999999".to_string(),
        )));
        assert_eq!(describe_named(&i, big, &resolver), "99999999999999999999");
        let tup = i.intern(Type::Tuple(vec![big]));
        assert_eq!(describe_named(&i, tup, &resolver), "[99999999999999999999]");
        // …and erases to the same literal RBS spelling, like `Int`.
        assert_eq!(
            erase_to_rbs_named(&i, big, &resolver),
            "99999999999999999999"
        );
    }

    #[test]
    fn bare_symname_follows_the_cruby_grammar() {
        // rigor-rs#194 FINAL review — `rb_str_symname_p` only leaves a `$` name
        // bare when its tail is a `is_special_global_name` form (one punct
        // byte, `-` + one identchar, or all digits) or a plain global
        // identifier; every other `$` tail quotes (`:"$a=b"`, `:"$foo?"`,
        // `:"$-"`). Every row below is measured against `Symbol#inspect` on
        // the pinned toolchain.
        let mut i = Interner::new();
        for (name, want) in [
            // Locals/constants keep one trailing sigil.
            ("foo?", ":foo?"),
            ("foo!", ":foo!"),
            ("foo=", ":foo="),
            ("Foo?", ":Foo?"),
            ("_x", ":_x"),
            ("a=b", ":\"a=b\""),
            ("a==", ":\"a==\""),
            ("a?b", ":\"a?b\""),
            ("a!=", ":\"a!=\""),
            ("9lives", ":\"9lives\""),
            ("", ":\"\""),
            // Special-global forms stay bare.
            ("$x", ":$x"),
            ("$foo", ":$foo"),
            ("$_", ":$_"),
            ("$K", ":$K"),
            ("$a9", ":$a9"),
            ("$0", ":$0"),
            ("$5", ":$5"),
            ("$12", ":$12"),
            ("$$", ":$$"),
            ("$~", ":$~"),
            ("$&", ":$&"),
            ("$+", ":$+"),
            ("$!", ":$!"),
            ("$?", ":$?"),
            ("$,", ":$,"),
            ("$/", ":$/"),
            ("$;", ":$;"),
            ("$'", ":$'"),
            ("$`", ":$`"),
            ("$:", ":$:"),
            ("$.", ":$."),
            ("$<", ":$<"),
            ("$=", ":$="),
            ("$*", ":$*"),
            ("$@", ":$@"),
            ("$\"", ":$\""),
            ("$-a", ":$-a"),
            ("$-9", ":$-9"),
            // …everything else after `$` quotes.
            ("$9x", ":\"$9x\""),
            ("$0x", ":\"$0x\""),
            ("$00", ":\"$00\""),
            ("$-", ":\"$-\""),
            ("$-ab", ":\"$-ab\""),
            ("$-!", ":\"$-!\""),
            ("$a=b", ":\"$a=b\""),
            ("$foo?", ":\"$foo?\""),
            ("$a!", ":\"$a!\""),
            ("$@x", ":\"$@x\""),
            ("$", ":\"$\""),
            // `@`/`@@` names take an identifier tail, never a sigil.
            ("@iv", ":@iv"),
            ("@@cv", ":@@cv"),
            ("@_x", ":@_x"),
            ("@x?", ":\"@x?\""),
            ("@@x=", ":\"@@x=\""),
            ("@", ":\"@\""),
            ("@@", ":\"@@\""),
            ("@9x", ":\"@9x\""),
        ] {
            let sym = i.intern(Type::Constant(Scalar::Sym(name.to_string())));
            assert_eq!(describe_named(&i, sym, &resolver), want, ":{name}");
        }
    }

    #[test]
    fn tuple_is_value_pinned() {
        let mut i = Interner::new();
        let (a, b, c) = (i.int(1), i.int(2), i.int(3));
        let tup = i.intern(Type::Tuple(vec![a, b, c]));
        assert_eq!(describe_named(&i, tup, &resolver), "[1, 2, 3]");
        let empty = i.intern(Type::Tuple(vec![]));
        assert_eq!(describe_named(&i, empty, &resolver), "[]");
    }

    #[test]
    fn singleton_and_dynamic() {
        let mut i = Interner::new();
        let s = i.intern(Type::Singleton(ClassId(7)));
        assert_eq!(describe_named(&i, s, &resolver), "singleton(Time)");
        let u = i.untyped();
        assert_eq!(describe_named(&i, u, &resolver), "Dynamic[top]");
    }

    #[test]
    fn union_optional_and_bool() {
        let mut i = Interner::new();
        let string = nominal(&mut i, 2, vec![]);
        let nil = i.nil();
        let opt = Algebra::join(&mut i, string, nil);
        assert_eq!(describe_named(&i, opt, &resolver), "String?");
        let (t, f) = (i.true_(), i.false_());
        let b = Algebra::join(&mut i, t, f);
        assert_eq!(describe_named(&i, b, &resolver), "bool");
    }

    #[test]
    fn integer_range_aliases_and_generic() {
        let mut i = Interner::new();
        let pos = i.intern(Type::IntegerRange {
            min: Some(1),
            max: None,
        });
        assert_eq!(describe_named(&i, pos, &resolver), "positive-int");
        let open = i.intern(Type::IntegerRange {
            min: Some(5),
            max: None,
        });
        assert_eq!(describe_named(&i, open, &resolver), "int<5, max>");
        let bounded = i.intern(Type::IntegerRange {
            min: Some(1),
            max: Some(10),
        });
        assert_eq!(describe_named(&i, bounded, &resolver), "int<1, 10>");
    }

    #[test]
    fn hash_shape_keyword_style() {
        let mut i = Interner::new();
        let int = nominal(&mut i, 1, vec![]);
        let shape = i.intern(Type::HashShape(vec![
            ShapeMember {
                key: ShapeKey::Sym("name".to_string()),
                value: int,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Sym("age".to_string()),
                value: int,
                optional: true,
            },
        ], false));
        assert_eq!(
            describe_named(&i, shape, &resolver),
            "{ name: Integer, ?age: Integer }"
        );
    }

    #[test]
    fn open_hash_shape_describes_with_ellipsis() {
        let mut i = Interner::new();
        let one = i.int(1);
        let shape = i.intern(Type::HashShape(vec![ShapeMember {
            key: ShapeKey::Sym("a".to_string()),
            value: one,
            optional: false,
        }], true));
        assert_eq!(describe_named(&i, shape, &resolver), "{ a: 1, ... }");
        let empty_open = i.intern(Type::HashShape(vec![], true));
        assert_eq!(describe_named(&i, empty_open, &resolver), "{ ... }");
    }

    #[test]
    fn hash_shape_scalar_keys_use_hashrocket() {
        // An identifier Symbol keeps the colon form; a String or any other
        // scalar key renders its literal with the hashrocket, and a
        // non-identifier Symbol is a quoted Symbol literal (reference
        // `key_prefix`, #2449).
        let mut i = Interner::new();
        let (one, two, three) = (i.int(1), i.int(2), i.int(3));
        let sym = i.intern(Type::Constant(Scalar::Sym("v".to_string())));
        let shape = i.intern(Type::HashShape(vec![
            ShapeMember {
                key: ShapeKey::Sym("a".to_string()),
                value: one,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Str("k".to_string()),
                value: two,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Int(3),
                value: three,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::BigInt("18446744073709551616".to_string()),
                value: one,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Float(1.5f64.to_bits()),
                value: sym,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Bool(true),
                value: one,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Nil,
                value: two,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Sym("a-b".to_string()),
                value: one,
                optional: true,
            },
            ShapeMember {
                key: ShapeKey::Sym("ok?".to_string()),
                value: one,
                optional: false,
            },
        ], false));
        assert_eq!(
            describe_named(&i, shape, &resolver),
            "{ a: 1, \"k\" => 2, 3 => 3, 18446744073709551616 => 1, 1.5 => :v, true => 1, nil => 2, ?:\"a-b\" => 1, ok?: 1 }"
        );
    }
}

#[cfg(test)]
mod erase_tests {
    //! Tests for the reference-faithful [`erase_to_rbs_named`] valid-RBS erasure,
    //! on CONSTRUCTED carriers (independent of inference) so the substrate's
    //! per-variant behaviour is pinned directly.
    use super::*;
    use crate::algebra::Algebra;
    use crate::ty::ShapeMember;

    fn resolver(class: ClassId) -> Option<String> {
        match class.0 {
            1 => Some("Integer".to_string()),
            2 => Some("String".to_string()),
            3 => Some("Array".to_string()),
            7 => Some("Time".to_string()),
            _ => None,
        }
    }

    fn nominal(i: &mut Interner, id: u32, args: Vec<TypeId>) -> TypeId {
        i.intern(Type::Nominal {
            class: ClassId(id),
            args,
        })
    }

    #[test]
    fn nominal_generic_and_singleton() {
        let mut i = Interner::new();
        let int = nominal(&mut i, 1, vec![]);
        assert_eq!(erase_to_rbs_named(&i, int, &resolver), "Integer");
        let arr = nominal(&mut i, 3, vec![int]);
        assert_eq!(erase_to_rbs_named(&i, arr, &resolver), "Array[Integer]");
        let s = i.intern(Type::Singleton(ClassId(7)));
        assert_eq!(erase_to_rbs_named(&i, s, &resolver), "singleton(Time)");
    }

    #[test]
    fn constants_keep_primitives_but_generalize_float() {
        let mut i = Interner::new();
        let three = i.int(3);
        assert_eq!(erase_to_rbs_named(&i, three, &resolver), "3");
        let s = i.intern(Type::Constant(Scalar::Str("hi".to_string())));
        assert_eq!(erase_to_rbs_named(&i, s, &resolver), "\"hi\"");
        let sym = i.intern(Type::Constant(Scalar::Sym("foo".to_string())));
        assert_eq!(erase_to_rbs_named(&i, sym, &resolver), ":foo");
        // A Float value-pin has no RBS literal → generalizes to its class name.
        let f = i.intern(Type::Constant(Scalar::Float(3.5)));
        assert_eq!(erase_to_rbs_named(&i, f, &resolver), "Float");
        assert_eq!(erase_to_rbs_named(&i, i.true_(), &resolver), "true");
        assert_eq!(erase_to_rbs_named(&i, i.nil(), &resolver), "nil");
    }

    #[test]
    fn dynamic_and_integer_range_generalize() {
        let mut i = Interner::new();
        let dyn_top = i.untyped();
        assert_eq!(erase_to_rbs_named(&i, dyn_top, &resolver), "untyped");
        // An integer range has no `int<lo, hi>` RBS spelling → `Integer`.
        let r = i.intern(Type::IntegerRange {
            min: Some(1),
            max: Some(10),
        });
        assert_eq!(erase_to_rbs_named(&i, r, &resolver), "Integer");
        let open = i.intern(Type::IntegerRange {
            min: Some(1),
            max: None,
        });
        assert_eq!(erase_to_rbs_named(&i, open, &resolver), "Integer");
    }

    #[test]
    fn union_dedups_without_bool_or_optional_collapse() {
        let mut i = Interner::new();
        // `true | false` erases to the two literals joined by ` | ` (no `bool`
        // collapse — that is display-only). Order follows rigor-rs's canonical
        // union order (`false` sorts before `true`), not a reordering by erase.
        let (t, f) = (i.true_(), i.false_());
        let b = Algebra::join(&mut i, t, f);
        let bool_erased = erase_to_rbs_named(&i, b, &resolver);
        assert!(bool_erased.contains("true") && bool_erased.contains("false"));
        assert!(bool_erased.contains(" | ") && !bool_erased.contains("bool"));
        // `String | nil` keeps `nil` inline (no `T?` collapse).
        let string = nominal(&mut i, 2, vec![]);
        let nil = i.nil();
        let opt = Algebra::join(&mut i, string, nil);
        let erased = erase_to_rbs_named(&i, opt, &resolver);
        assert!(erased.contains("String") && erased.contains("nil") && erased.contains(" | "));
        assert!(!erased.contains('?'));
    }

    #[test]
    fn union_short_circuits_to_untyped() {
        let mut i = Interner::new();
        let string = nominal(&mut i, 2, vec![]);
        let dyn_ = i.untyped();
        let u = Algebra::join(&mut i, string, dyn_);
        // Any `untyped` member collapses the whole union (reference `Union#erase`).
        assert_eq!(erase_to_rbs_named(&i, u, &resolver), "untyped");
    }

    #[test]
    fn tuple_and_symbol_record_verbatim() {
        let mut i = Interner::new();
        let (a, b, c) = (i.int(1), i.int(2), i.int(3));
        let tup = i.intern(Type::Tuple(vec![a, b, c]));
        assert_eq!(erase_to_rbs_named(&i, tup, &resolver), "[1, 2, 3]");
        let empty_tup = i.intern(Type::Tuple(vec![]));
        assert_eq!(erase_to_rbs_named(&i, empty_tup, &resolver), "[]");

        let int = nominal(&mut i, 1, vec![]);
        let rec = i.intern(Type::HashShape(vec![
            ShapeMember {
                key: ShapeKey::Sym("name".to_string()),
                value: int,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Sym("age".to_string()),
                value: int,
                optional: true,
            },
        ], false));
        assert_eq!(
            erase_to_rbs_named(&i, rec, &resolver),
            "{ name: Integer, ?age: Integer }"
        );
        let empty_hash = i.intern(Type::HashShape(vec![], false));
        assert_eq!(erase_to_rbs_named(&i, empty_hash, &resolver), "{}");
    }

    #[test]
    fn open_hash_shape_erases_to_top_top_hash() {
        let mut i = Interner::new();
        let one = i.int(1);
        let shape = i.intern(Type::HashShape(vec![ShapeMember {
            key: ShapeKey::Sym("a".to_string()),
            value: one,
            optional: false,
        }], true));
        assert_eq!(erase_to_rbs_named(&i, shape, &resolver), "Hash[top, top]");
    }

    #[test]
    fn non_symbol_keyed_shape_generalizes_to_hash_bound() {
        let mut i = Interner::new();
        let two = i.int(2);
        // A string key cannot be an RBS record key → `Hash[String, 2]`.
        let str_keyed = i.intern(Type::HashShape(vec![ShapeMember {
            key: ShapeKey::Str("k".to_string()),
            value: two,
            optional: false,
        }], false));
        assert_eq!(
            erase_to_rbs_named(&i, str_keyed, &resolver),
            "Hash[String, 2]"
        );
    }

    #[test]
    fn scalar_keyed_shape_erases_key_union_sorted() {
        // Integer / Float keys widen to their class nominal; true / false / nil
        // keep their literal carrier. The key and value unions are ordered by
        // `describe(:short)` (the reference's `union` member order), NOT source
        // order — so `{ true => 1, false => 2, nil => 3 }` erases with the key
        // union `false | nil | true`.
        let mut i = Interner::new();
        let (one, two, three) = (i.int(1), i.int(2), i.int(3));
        let bool_nil = i.intern(Type::HashShape(vec![
            ShapeMember {
                key: ShapeKey::Bool(true),
                value: one,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Bool(false),
                value: two,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Nil,
                value: three,
                optional: false,
            },
        ], false));
        assert_eq!(
            erase_to_rbs_named(&i, bool_nil, &resolver),
            "Hash[false | nil | true, 1 | 2 | 3]"
        );

        // Integer + Float keys → `Float | Integer` (sorted); symbol values
        // `:i` / `:f` → `:f | :i` (sorted by describe).
        let si = i.intern(Type::Constant(Scalar::Sym("i".to_string())));
        let sf = i.intern(Type::Constant(Scalar::Sym("f".to_string())));
        let int_float = i.intern(Type::HashShape(vec![
            ShapeMember {
                key: ShapeKey::Int(1),
                value: si,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::BigInt("18446744073709551616".to_string()),
                value: si,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Float(1.0f64.to_bits()),
                value: sf,
                optional: false,
            },
        ], false));
        assert_eq!(
            erase_to_rbs_named(&i, int_float, &resolver),
            "Hash[Float | Integer, :f | :i]"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algebra::Algebra;

    #[test]
    fn describes_atomics_and_dynamic_top() {
        let mut i = Interner::new();
        let top = i.top();
        let untyped = i.untyped();
        assert_eq!(describe(&i, top), "top");
        assert_eq!(describe(&i, i.bottom()), "bot");
        assert_eq!(describe(&i, untyped), "Dynamic[top]");
    }

    #[test]
    fn describes_constant_and_range() {
        let mut i = Interner::new();
        let three = i.int(3);
        assert_eq!(describe(&i, three), "Constant[3]");
        let r = i.intern(Type::IntegerRange {
            min: Some(1),
            max: Some(10),
        });
        assert_eq!(describe(&i, r), "(1..10)");
    }

    #[test]
    fn literal_inspect_matches_pinned_ruby4() {
        // rigor-rs#493 item 3: on the pinned toolchain `inspect` spells
        // `\uNNNN` for unnamed non-printables (never `\0`/`\xNN`) and lets
        // a non-ASCII identifier symbol inspect bare.
        assert_eq!(ruby_inspect_dq("\u{0}"), "\"\\u0000\"");
        assert_eq!(ruby_inspect_dq("\u{7f}"), "\"\\u007F\"");
        assert_eq!(ruby_inspect_dq("\u{85}"), "\"\\u0085\"");
        assert_eq!(ruby_inspect_dq("\u{2028}"), "\"\\u2028\"");
        assert_eq!(ruby_inspect_dq("a\nb\tc"), "\"a\\nb\\tc\"");
        assert_eq!(symbol_inspect("é"), ":é");
        assert_eq!(symbol_inspect("café"), ":café");
        assert_eq!(symbol_inspect("a b"), ":\"a b\"");
    }

    #[test]
    fn true_false_displays_as_bool_but_keeps_identity() {
        let mut i = Interner::new();
        let t = i.true_();
        let f = i.false_();
        let u = Algebra::join(&mut i, t, f);
        assert_eq!(describe(&i, u), "bool");
        // Identity preserved: still a 2-member union carrier.
        assert!(matches!(i.get(u), Type::Union(ms) if ms.len() == 2));
    }

    #[test]
    fn singleton_renders_stable_and_distinct_from_nominal() {
        let mut i = Interner::new();
        let s = i.intern(Type::Singleton(crate::ty::ClassId(7)));
        // Stable spelling.
        assert_eq!(describe(&i, s), "singleton(Class<7>)");
        // Distinct from the Nominal (instance) rendering of the same class.
        let n = i.intern(Type::Nominal {
            class: crate::ty::ClassId(7),
            args: vec![],
        });
        assert_eq!(describe(&i, n), "Class<7>");
        assert_ne!(describe(&i, s), describe(&i, n));
    }

    #[test]
    fn optional_then_nil_renders_t_or_nil() {
        let mut i = Interner::new();
        let s = i.intern(Type::Nominal {
            class: crate::ty::ClassId(10),
            args: vec![],
        });
        let nil = i.nil();
        let u = Algebra::join(&mut i, s, nil);
        // nil floats to the end: `Class<10> | nil`.
        assert_eq!(describe(&i, u), "Class<10> | nil");
    }
}

#[cfg(test)]
mod depth_tests {
    //! rigor-rs#427: the renderers walk the interned carrier DAG with an
    //! explicit work stack, so a carrier nested far past any call-stack
    //! budget still renders — and renders byte-identically to the pre-change
    //! recursive functions (these pins double as that equivalence check on
    //! nested shapes).
    use super::*;
    use crate::algebra::Algebra;

    fn resolver(class: ClassId) -> Option<String> {
        match class.0 {
            1 => Some("Integer".to_string()),
            2 => Some("String".to_string()),
            3 => Some("Array".to_string()),
            4 => Some("Hash".to_string()),
            _ => None,
        }
    }

    /// `D` levels of `Tuple([…])` wrapped around `inner`.
    fn nest(i: &mut Interner, inner: TypeId, d: usize) -> TypeId {
        let mut t = inner;
        for _ in 0..d {
            t = i.intern(Type::Tuple(vec![t]));
        }
        t
    }

    #[test]
    fn nested_types_render_identically() {
        // Byte-pinned mixed nesting: every recursion edge the renderer takes
        // (Tuple / Nominal args / HashShape / Union / Difference / Complement
        // / Refined / DataInstance / Dynamic) appears at least once.
        let mut i = Interner::new();
        let int = i.int(1);
        let tup = nest(&mut i, int, 2); // [[1]]
        let arr = i.intern(Type::Nominal {
            class: ClassId(3),
            args: vec![tup],
        });
        assert_eq!(describe_named(&i, arr, &resolver), "Array[[[1]]]");
        assert_eq!(erase_to_rbs_named(&i, arr, &resolver), "Array[[[1]]]");
        assert_eq!(describe(&i, arr), "Class<3>[Tuple[Tuple[Constant[1]]]]");

        let shape = i.intern(Type::HashShape(vec![
            ShapeMember {
                key: ShapeKey::Sym("a".to_string()),
                value: arr,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Sym("b?".to_string()),
                value: int,
                optional: true,
            },
        ], false));
        assert_eq!(
            describe_named(&i, shape, &resolver),
            "{ a: Array[[[1]]], ?b?: 1 }"
        );

        let nil = i.nil();
        let opt_arr = Algebra::join(&mut i, arr, nil);
        assert_eq!(describe_named(&i, opt_arr, &resolver), "Array[[[1]]]?");

        let dyn_arr = i.intern(Type::Dynamic(arr));
        assert_eq!(
            describe_named(&i, dyn_arr, &resolver),
            "Dynamic[Array[[[1]]]]"
        );
        assert_eq!(erase_to_rbs_named(&i, dyn_arr, &resolver), "untyped");

        let complement = i.intern(Type::Complement(arr));
        assert_eq!(describe_named(&i, complement, &resolver), "~Array[[[1]]]");
        assert_eq!(
            describe(&i, complement),
            "~Class<3>[Tuple[Tuple[Constant[1]]]]"
        );

        let diff = i.intern(Type::Difference {
            base: arr,
            removed: int,
        });
        assert_eq!(describe_named(&i, diff, &resolver), "Array[[[1]]] - 1");
        // A difference erases through its base.
        assert_eq!(erase_to_rbs_named(&i, diff, &resolver), "Array[[[1]]]");

        let refined = i.intern(Type::Refined {
            base: arr,
            refinement: crate::ty::RefinementId(4),
        });
        assert_eq!(describe_named(&i, refined, &resolver), "Array[[[1]]]");
        assert_eq!(
            describe(&i, refined),
            "Class<3>[Tuple[Tuple[Constant[1]]]][refine #4]"
        );

        let data = i.intern(Type::DataInstance {
            class: ClassId(1),
            members: vec![("x".to_string(), int), ("ys".to_string(), arr)],
        });
        assert_eq!(
            describe_named(&i, data, &resolver),
            "Integer(x: 1, ys: Array[[[1]]])"
        );
        // A data instance erases to its class name.
        assert_eq!(erase_to_rbs_named(&i, data, &resolver), "Integer");
    }

    #[test]
    fn deep_tuple_chain_renders_without_stack_growth() {
        // Far deeper than any test-thread call stack could hold recursively
        // (~440 B/frame ⇒ ~20k frames per 8 MiB). The work stack keeps peak
        // call-stack usage O(1).
        // 50k levels still needs ~10–20 MB of call-stack frames recursively
        // — over every thread stack in play — while keeping the debug-build
        // test in the seconds range.
        const DEPTH: usize = 50_000;
        let mut i = Interner::new();
        let one = i.int(1);
        let t = nest(&mut i, one, DEPTH);

        let want_named = format!("{}1{}", "[".repeat(DEPTH), "]".repeat(DEPTH));
        assert_eq!(describe_named(&i, t, &resolver), want_named);
        assert_eq!(erase_to_rbs_named(&i, t, &resolver), want_named);
        let want_internal = format!("{}Constant[1]{}", "Tuple[".repeat(DEPTH), "]".repeat(DEPTH));
        assert_eq!(describe(&i, t), want_internal);
    }

    #[test]
    fn deep_dag_shared_subterms_render_once() {
        // `x = [x, x]` repeated builds a DAG: each node shares the previous
        // subterm twice. Streaming expansion stays linear in the output (the
        // STRING is still exponential, as both engines' outputs are; keep the
        // count tiny).
        const WIDTH: usize = 14;
        let mut i = Interner::new();
        let mut t = i.int(1);
        for _ in 0..WIDTH {
            t = i.intern(Type::Tuple(vec![t, t]));
        }
        let got = describe_named(&i, t, &resolver);
        // Depth 14 ⇒ 2¹⁴ leaves of `1` — assert on structure, not the megabytes.
        assert_eq!(got.matches('1').count(), 1 << WIDTH);
        assert!(got.starts_with('[') && got.ends_with(']'));
    }

    /// The #427 post-order renderer, retained as the byte-for-byte oracle the
    /// streaming renderer is differential-tested against on small carriers.
    fn oracle_named(i: &Interner, id: TypeId) -> String {
        render_postorder(i, id, named_children, |i, n, at| {
            named_node(i, n, &resolver, at)
        })
    }

    fn oracle_erase(i: &Interner, id: TypeId) -> String {
        render_postorder(i, id, erase_children, |i, n, at| {
            erase_node(i, n, &resolver, at)
        })
    }

    fn oracle_internal(i: &Interner, id: TypeId) -> String {
        render_postorder(i, id, describe_children, |i, n, at| describe_node(i, n, at))
    }

    #[test]
    fn streaming_matches_the_postorder_oracle_on_generated_carriers() {
        let mut i = Interner::new();
        let int = i.intern(Type::Nominal {
            class: ClassId(1),
            args: vec![],
        });
        let string = i.intern(Type::Nominal {
            class: ClassId(2),
            args: vec![],
        });
        let empty_tuple = i.intern(Type::Tuple(vec![]));
        let empty_shape = i.intern(Type::HashShape(vec![], false));
        let array = i.intern(Type::Nominal {
            class: ClassId(3),
            args: vec![int],
        });
        let hash = i.intern(Type::Nominal {
            class: ClassId(4),
            args: vec![string, int],
        });
        let mut pool = vec![
            i.top(),
            i.bottom(),
            i.nil(),
            i.true_(),
            i.false_(),
            i.int(1),
            i.intern(Type::Constant(Scalar::Str("s".to_string()))),
            i.intern(Type::Constant(Scalar::Sym("a b".to_string()))),
            i.intern(Type::Constant(Scalar::Float(1.5))),
            i.intern(Type::IntegerRange {
                min: Some(1),
                max: Some(9),
            }),
            int,
            string,
            empty_tuple,
            empty_shape,
            array,
            hash,
            i.intern(Type::Singleton(ClassId(2))),
        ];

        // The unparameterised canonical difference fits the post-order
        // oracle's child-edge table. The parameterised Array/Hash forms are
        // pinned separately below: the oracle itself exposed that they ask
        // `at()` for a grandchild (the base nominal's type argument), which
        // the post-order memo has already freed.
        let empty_string = i.intern(Type::Constant(Scalar::Str(String::new())));
        pool.push(i.intern(Type::Difference {
            base: string,
            removed: empty_string,
        }));

        let mut seed = 0x6500_2026_1130u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as usize
        };
        let keys = [
            ShapeKey::Sym("key".to_string()),
            ShapeKey::Str("s".to_string()),
            ShapeKey::Int(3),
            ShapeKey::Bool(true),
            ShapeKey::Nil,
        ];

        for step in 0..260 {
            let pick = |pool: &[TypeId], n: usize| pool[n % pool.len()];
            let ty = match next() % 13 {
                0 => Type::Dynamic(pick(&pool, next())),
                1 => {
                    let a = pick(&pool, next());
                    let b = pick(&pool, next());
                    Type::Nominal {
                        class: ClassId((next() % 5 + 1) as u32),
                        args: if step % 3 == 0 { vec![a, b] } else { vec![a] },
                    }
                }
                2 => {
                    let a = pick(&pool, next());
                    let b = pick(&pool, next());
                    Type::Tuple(if step % 4 == 0 { vec![a, b] } else { vec![a] })
                }
                3 => Type::HashShape(vec![
                    ShapeMember {
                        key: keys[next() % keys.len()].clone(),
                        value: pick(&pool, next()),
                        optional: step % 2 == 0,
                    },
                    ShapeMember {
                        key: keys[next() % keys.len()].clone(),
                        value: pick(&pool, next()),
                        optional: step % 3 == 0,
                    },
                ], false),
                4 => {
                    let a = pick(&pool, next());
                    let b = pick(&pool, next());
                    let c = pick(&pool, next());
                    Type::Union(if step % 5 == 0 {
                        vec![a, b, c]
                    } else {
                        vec![a, b]
                    })
                }
                5 => Type::Difference {
                    base: pick(&pool, next()),
                    removed: pick(&pool, next()),
                },
                6 => {
                    let a = pick(&pool, next());
                    let b = pick(&pool, next());
                    Type::Intersection(vec![a, b])
                }
                7 => Type::Complement(pick(&pool, next())),
                8 => Type::Refined {
                    base: pick(&pool, next()),
                    refinement: RefinementId((next() % 3) as u32),
                },
                9 => Type::App {
                    uri: crate::ty::HktUri(format!("hkt{}", next() % 3)),
                    args: vec![pick(&pool, next())],
                },
                10 => Type::DataInstance {
                    class: ClassId((next() % 5 + 1) as u32),
                    members: vec![
                        ("x".to_string(), pick(&pool, next())),
                        ("ys".to_string(), pick(&pool, next())),
                    ],
                },
                11 => Type::Dynamic(pick(&pool, next())),
                _ => Type::Union(vec![i.true_(), i.false_(), pick(&pool, next()), i.nil()]),
            };
            pool.push(i.intern(ty));
        }

        for &id in &pool {
            assert_eq!(
                describe_named(&i, id, &resolver),
                oracle_named(&i, id),
                "named {id:?}"
            );
            assert_eq!(
                erase_to_rbs_named(&i, id, &resolver),
                oracle_erase(&i, id),
                "erase {id:?}"
            );
            assert_eq!(describe(&i, id), oracle_internal(&i, id), "internal {id:?}");
        }

        let non_empty_array = i.intern(Type::Difference {
            base: array,
            removed: empty_tuple,
        });
        assert_eq!(
            describe_named(&i, non_empty_array, &resolver),
            "non-empty-array[Integer]"
        );
        let non_empty_hash = i.intern(Type::Difference {
            base: hash,
            removed: empty_shape,
        });
        assert_eq!(
            describe_named(&i, non_empty_hash, &resolver),
            "non-empty-hash[String, Integer]"
        );
    }
}

#[cfg(test)]
mod range_display_tests {
    use super::*;

    #[test]
    fn range_scalar_renders_inspect_to_s_and_rbs_erasure() {
        let r = |b: Option<Scalar>, e: Option<Scalar>, exclude| {
            RangeScalar::new(b, e, exclude).unwrap()
        };
        let plain = r(Some(Scalar::Int(1)), Some(Scalar::Int(3)), false);
        assert_eq!(scalar_inspect(&Scalar::Range(plain.clone())), "1..3");
        assert_eq!(range_to_s(&plain), "1..3");
        assert_eq!(range_element_rbs(&plain), "Integer");
        let mixed = r(Some(Scalar::Int(1)), Some(Scalar::Float(2.5)), true);
        assert_eq!(scalar_inspect(&Scalar::Range(mixed.clone())), "1...2.5");
        assert_eq!(range_element_rbs(&mixed), "Float | Integer");
        let strings = r(Some(Scalar::Str("a".into())), Some(Scalar::Str("c".into())), false);
        assert_eq!(scalar_inspect(&Scalar::Range(strings.clone())), "\"a\"..\"c\"");
        assert_eq!(range_to_s(&strings), "a..c");
        let endless = r(Some(Scalar::Int(1)), None, false);
        assert_eq!(scalar_inspect(&Scalar::Range(endless.clone())), "1..");
        assert_eq!(range_to_s(&endless), "1..");
        let beginless = r(None, Some(Scalar::Int(3)), false);
        assert_eq!(scalar_inspect(&Scalar::Range(beginless.clone())), "..3");
        let no_ends = r(None, None, false);
        assert_eq!(range_element_rbs(&no_ends), "untyped");
    }
}

#[cfg(test)]
mod broken_string_tests {
    //! rigor-rs#280: Ruby `String#inspect` of a broken-UTF-8 String.
    use super::*;

    #[test]
    fn inspects_each_undecodable_byte_as_uppercase_hex() {
        assert_eq!(ruby_inspect_bytes(&[0xFF]), "\"\\xFF\"");
        // A truncated multi-byte sequence is one `\x` per byte.
        assert_eq!(ruby_inspect_bytes(&[0xE3, 0x81]), "\"\\xE3\\x81\"");
        // Valid characters between print as `inspect` prints them.
        assert_eq!(ruby_inspect_bytes(&[0xFF, b'a', 0xC3, 0xA9, b'\n']), "\"\\xFFa\u{e9}\\n\"");
        // `#` is escaped only before a decoded `{`/`@`/`$`.
        assert_eq!(ruby_inspect_bytes(&[b'#', 0xFF, b'#', b'{']), "\"#\\xFF\\#{\"");
        assert_eq!(
            scalar_inspect(&Scalar::BrokenStr(vec![0xFF, 0xFE])),
            "\"\\xFF\\xFE\""
        );
        // A valid String still renders as before.
        assert_eq!(scalar_inspect(&Scalar::Str("e\u{301}".into())), "\"e\u{301}\"");
    }
}
