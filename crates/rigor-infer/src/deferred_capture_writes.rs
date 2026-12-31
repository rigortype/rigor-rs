//! `DeferredCaptureWrites` (upstream #3884, ADR-138 WD3 item 2): a closure
//! that may run later reads a captured local as it stands when the closure
//! runs, not when it is made. A deferred body enters with `Dynamic[top]` for
//! each captured local it reads that the enclosing frame body writes at or
//! after the closure's end, outside nested frames (a write in a nested
//! `def`/`class`/`module` is another frame's; a write inside a nested
//! closure is the same frame's). A local with no such write keeps its
//! creation-time binding, so an immediate iterator block and a closure with
//! no later write still read the captured value.
//!
//! Ported from `lib/rigor/inference/deferred_capture_writes.rb` (v0.5.1):
//! `entry`, `later_read_names`, `deferred?`, `memoised_last_writes`,
//! `frame_writes`, `last_writes`, `read_names`. The port has no
//! `DynamicOrigin` cause channel: widening uses `interner.untyped()`
//! (`Dynamic[top]`) only.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rigor_parse::object_effects_tables::{
    ARRAY_NON_ESCAPING, ENUMERABLE_NON_ESCAPING, HASH_NON_ESCAPING, IMMEDIATE_BLOCK_CALLS,
    INTEGER_NON_ESCAPING, IO_ITERATION, IO_SINGLETON_ITERATION, LAZY_NON_ESCAPING,
    OBJECT_NON_ESCAPING, RANGE_NON_ESCAPING,
};
use rigor_parse::{LoweredAst, Node, NodeId, Span};
use rigor_types::Interner;

use crate::evaluator::{ClosureEscape, classify_closure_escape};
use crate::narrowing::type_of_in_scope;
use crate::scope::Scope;
use crate::{TypeEnv, Typer};

/// `ClosureEscapeAnalyzer.iterator_name?` over the staged v0.5.1 catalogue:
/// every name in the `NON_ESCAPING` entries, minus `OBJECT_NON_ESCAPING`
/// (`tap`/`then`/`yield_self` run their block once).
pub(crate) fn iterator_name(method: &str) -> bool {
    !OBJECT_NON_ESCAPING.contains(&method)
        && (ENUMERABLE_NON_ESCAPING.contains(&method)
            || LAZY_NON_ESCAPING.contains(&method)
            || ARRAY_NON_ESCAPING.contains(&method)
            || HASH_NON_ESCAPING.contains(&method)
            || RANGE_NON_ESCAPING.contains(&method)
            || INTEGER_NON_ESCAPING.contains(&method)
            || IO_ITERATION.contains(&method)
            || IO_SINGLETON_ITERATION.contains(&method))
}

/// `RemoverHolderScan.deferred_block?`: true for a call that may keep its
/// block to run later — not a catalogued iterator and not an immediate
/// block call (`tap`/`then`/`yield_self`). `proc`, `lambda`, project calls,
/// and the deferred `chunk`/`slice_*`/`tally` family all answer true.
pub(crate) fn deferred_block(method: &str) -> bool {
    !(iterator_name(method) || IMMEDIATE_BLOCK_CALLS.contains(&method))
}

enum ReceiverEnv<'a> {
    Scope(&'a Scope),
    Env(&'a TypeEnv),
}

/// `DeferredCaptureWrites.entry` for a `Scope`-carrying path (the recorded
/// Lambda scope and `block_entry_scope`). Returns `Some(widened)` only when
/// the closure is deferred and the frame writes a local it reads at or after
/// the closure; otherwise `None` (the caller keeps its scope unchanged).
pub(crate) fn entry_scope(
    typer: &Typer<'_>,
    ast: &LoweredAst,
    scope: &Scope,
    closure: NodeId,
    interner: &mut Interner,
) -> Option<Scope> {
    if !is_deferred_candidate(ast, closure) {
        return None;
    }
    let body = scope.match_frame()?.body();
    let later = later_read_names(typer, ast, body, closure, |name| {
        scope.local(name).is_some()
    });
    if later.is_empty() || !deferred(typer, ast, interner, closure, ReceiverEnv::Scope(scope)) {
        return None;
    }
    let untyped = interner.untyped();
    let mut widened = scope.clone();
    for name in later {
        widened = widened.with_local(&name, untyped);
    }
    Some(widened)
}

/// `DeferredCaptureWrites.entry` for the legacy `TypeEnv` replay path
/// (`flow_eval.rs::closure_entry`). Returns the captured names to widen to
/// `Dynamic[top]` when the closure is deferred and the frame writes them at
/// or after the closure; `None` leaves the env unchanged.
pub(crate) fn entry_env_names(
    typer: &Typer<'_>,
    ast: &LoweredAst,
    env: &TypeEnv,
    frame_body: &[NodeId],
    closure: NodeId,
    interner: &mut Interner,
) -> Option<Vec<String>> {
    if !is_deferred_candidate(ast, closure) {
        return None;
    }
    let later = later_read_names(typer, ast, frame_body, closure, |name| {
        env.contains_key(name)
    });
    if later.is_empty() || !deferred(typer, ast, interner, closure, ReceiverEnv::Env(env)) {
        return None;
    }
    Some(later)
}

/// The frame body of the innermost `Program`/`Definition`/`ClassDef`/
/// `ModuleDef` containing `closure`, for the legacy path that has no
/// `MatchFrame` (the evaluator's scopes carry one). The owner table is built
/// once per AST and cached on the `Typer`.
pub(crate) fn enclosing_frame_body<'a>(
    typer: &Typer<'_>,
    ast: &'a LoweredAst,
    closure: NodeId,
) -> &'a [NodeId] {
    let uid = ast.uid() as usize;
    let mut cache = typer.deferred_frame_owners.borrow_mut();
    let owners = match &*cache {
        Some((key, owners)) if *key == uid => owners.clone(),
        _ => {
            let mut owners: Vec<(Span, NodeId)> = Vec::new();
            for (id, node) in ast.iter() {
                let span = match node {
                    Node::Program { span, .. }
                    | Node::Definition { span, .. }
                    | Node::ClassDef { span, .. }
                    | Node::ModuleDef { span, .. } => *span,
                    _ => continue,
                };
                owners.push((span, id));
            }
            let owners = Rc::new(owners);
            *cache = Some((uid, owners.clone()));
            owners
        }
    };
    drop(cache);
    let cspan = ast.get(closure).span();
    let owner = owners
        .iter()
        .filter(|(span, _)| span.0 <= cspan.0 && cspan.1 <= span.1)
        .min_by_key(|(span, _)| span.1 - span.0)
        .map(|(_, id)| *id)
        .unwrap_or_else(|| ast.root());
    frame_body_of(ast, owner).unwrap_or(&[])
}

fn frame_body_of(ast: &LoweredAst, owner: NodeId) -> Option<&[NodeId]> {
    match ast.get(owner) {
        Node::Program { body, .. }
        | Node::Definition { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. } => Some(body.as_slice()),
        _ => None,
    }
}

/// `DeferredCaptureWrites.entry`'s guard: a lambda literal, or a call with
/// a literal block (`Prism::BlockNode && CallNode`).
fn is_deferred_candidate(ast: &LoweredAst, closure: NodeId) -> bool {
    matches!(ast.get(closure), Node::Lambda { .. })
        || matches!(ast.get(closure), Node::Call { block_span: Some(_), .. })
}

/// `DeferredCaptureWrites.deferred?`: true for a lambda literal; true for a
/// block of a call that may keep it (`deferred_block?`); otherwise only for
/// a catalogued iterator name whose receiver does not prove `:non_escaping`
/// (a lazy enumerator's `map`, an untyped receiver).
fn deferred(
    typer: &Typer<'_>,
    ast: &LoweredAst,
    interner: &mut Interner,
    closure: NodeId,
    env: ReceiverEnv<'_>,
) -> bool {
    match ast.get(closure) {
        Node::Lambda { .. } => true,
        Node::Call {
            receiver,
            method,
            block_span: Some(_),
            ..
        } => {
            if !iterator_name(method) {
                return !IMMEDIATE_BLOCK_CALLS.contains(&method.as_str());
            }
            let Some(receiver) = receiver else {
                return true;
            };
            let receiver_type = match &env {
                ReceiverEnv::Scope(scope) => {
                    type_of_in_scope(ast, typer, *receiver, scope, interner)
                }
                ReceiverEnv::Env(env) => typer.type_of(ast, *receiver, env, interner),
            };
            classify_closure_escape(interner, typer, Some(receiver_type), method)
                != ClosureEscape::NonEscaping
        }
        _ => false,
    }
}

/// The locals `binds` holds that `closure` reads and its frame body writes in
/// a write ending at or after the closure's end.
fn later_read_names(
    typer: &Typer<'_>,
    ast: &LoweredAst,
    body: &[NodeId],
    closure: NodeId,
    binds: impl Fn(&str) -> bool,
) -> Vec<String> {
    if body.is_empty() {
        return Vec::new();
    }
    let last_writes = memoised_last_writes(typer, ast, body);
    if last_writes.is_empty() {
        return Vec::new();
    }
    let closure_end = ast.get(closure).span().1;
    let later: Vec<String> = last_writes
        .iter()
        .filter(|(name, offset)| **offset >= closure_end && binds(name.as_str()))
        .map(|(name, _)| name.clone())
        .collect();
    if later.is_empty() {
        return Vec::new();
    }
    let read = read_names_in_closure(ast, closure);
    later
        .into_iter()
        .filter(|name| read.contains(name))
        .collect()
}

/// `DeferredCaptureWrites.memoised_last_writes`: the per-local last write
/// end offset is a pure function of the frame body, memoized on the `Typer`
/// by `(AST uid, first body statement, body length)` — the first statement's
/// `NodeId` belongs to exactly one frame body, so the key is O(1) and no
/// per-closure body clone is made (rigor-rs#422).
fn memoised_last_writes(
    typer: &Typer<'_>,
    ast: &LoweredAst,
    body: &[NodeId],
) -> Rc<HashMap<String, usize>> {
    let key = (ast.uid() as usize, body.first().copied(), body.len());
    let mut cache = typer.deferred_capture_last_writes.borrow_mut();
    if let Some(found) = cache.get(&key) {
        return found.clone();
    }
    let found = Rc::new(frame_writes(ast, body));
    cache.insert(key, found.clone());
    found
}

fn frame_writes(ast: &LoweredAst, body: &[NodeId]) -> HashMap<String, usize> {
    let mut found = HashMap::new();
    for &stmt in body {
        last_writes(ast, stmt, &mut found);
    }
    found
}

fn record_write(found: &mut HashMap<String, usize>, name: &str, end: usize) {
    match found.get_mut(name) {
        Some(previous) => {
            if end > *previous {
                *previous = end;
            }
        }
        None => {
            found.insert(name.to_string(), end);
        }
    }
}

/// Each local `node` writes outside a nested frame, mapped to the latest end
/// offset of its writes. Closures (`Lambda` / `Call` blocks) are the same
/// frame and are descended.
fn last_writes(ast: &LoweredAst, id: NodeId, found: &mut HashMap<String, usize>) {
    let node = ast.get(id);
    if is_frame_node(node) {
        return;
    }
    match node {
        Node::LocalVariableWrite { name, span, .. }
        | Node::LocalVariableOpWrite { name, span, .. } => {
            record_write(found, name, span.1);
        }
        Node::MultiWrite { targets, .. } => {
            let mut bound = Vec::new();
            targets.collect_bound_names(&mut bound);
            for (name, span) in bound {
                record_write(found, &name, span.1);
            }
        }
        Node::BeginRescue { clauses, .. } => {
            for clause in clauses {
                if let Some(name) = &clause.bound_name {
                    let end = clause
                        .bound_name_span
                        .map_or(clause.span.0, |span| span.1);
                    record_write(found, name, end);
                }
            }
        }
        Node::Loop {
            index,
            index_target,
            ..
        } => {
            for (name, span) in index {
                record_write(found, name, span.1);
            }
            if let Some(target) = index_target {
                let mut bound = Vec::new();
                target.collect_bound_names(&mut bound);
                for (name, span) in bound {
                    record_write(found, &name, span.1);
                }
            }
        }
        Node::UnmodeledWrite { names, span, .. } => {
            for name in names {
                record_write(found, name, span.1);
            }
        }
        _ => {}
    }
    each_child(ast, node, |child| last_writes(ast, child, found));
}

/// `DeferredCaptureWrites.read_names`: the `LocalVariableRead` names
/// `closure` reads, skipping nested frames. For a call block only the block
/// body is read (the call's receiver/args are not the closure); for a lambda
/// its parameter defaults and body are.
fn read_names_in_closure(ast: &LoweredAst, closure: NodeId) -> HashSet<String> {
    let mut names = HashSet::new();
    match ast.get(closure) {
        Node::Lambda {
            body,
            param_defaults,
            ..
        } => {
            for &child in param_defaults.iter().chain(body.iter()) {
                read_walk(ast, child, &mut names);
            }
        }
        Node::Call { block_body, .. } => {
            for &stmt in block_body {
                read_walk(ast, stmt, &mut names);
            }
        }
        _ => {}
    }
    names
}

fn read_walk(ast: &LoweredAst, id: NodeId, names: &mut HashSet<String>) {
    let node = ast.get(id);
    if is_frame_node(node) {
        return;
    }
    if let Node::LocalVariableRead { name, .. } = node {
        names.insert(name.clone());
        return;
    }
    each_child(ast, node, |child| read_walk(ast, child, names));
}

/// `FRAME_NODES`: a body that runs in a frame of its own (`def`, singleton
/// class body, `class`, `module`); its locals are not the frame's.
fn is_frame_node(node: &Node) -> bool {
    matches!(
        node,
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }
    )
}

/// Structural children of a lowered node, in evaluation order. Mirrors the
/// reference's `rigor_each_child` for the shapes the arena carries (including
/// lambda parameter defaults and `UnmodeledWrite`'s sigilled value).
fn each_child(_ast: &LoweredAst, node: &Node, mut visit: impl FnMut(NodeId)) {
    match node {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                visit(child);
            }
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. }
        | Node::ConstantWrite { value, .. } => visit(*value),
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => visit(write.value),
        Node::UnmodeledWrite { .. } => {}
        Node::MultiWrite {
            value, target_exprs, ..
        } => {
            visit(*value);
            for &expr in target_exprs {
                visit(expr);
            }
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            if let Some(receiver) = receiver {
                visit(*receiver);
            }
            for &index in indices {
                visit(index);
            }
            visit(*value);
        }
        Node::AttrWrite {
            receiver, value, ..
        } => {
            if let Some(receiver) = receiver {
                visit(*receiver);
            }
            visit(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            for &part in parts {
                visit(part);
            }
        }
        Node::Call {
            receiver,
            args,
            block_body,
            ..
        } => {
            if let Some(receiver) = receiver {
                visit(*receiver);
            }
            for &arg in args {
                visit(arg);
            }
            for &stmt in block_body {
                visit(stmt);
            }
        }
        Node::Definition {
            singleton_operand,
            body,
            ..
        } => {
            if let Some(operand) = singleton_operand {
                visit(*operand);
            }
            for &stmt in body {
                visit(stmt);
            }
        }
        Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => {
            for &stmt in body {
                visit(stmt);
            }
        }
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            visit(*predicate);
            for &stmt in then_body {
                visit(stmt);
            }
            for &stmt in else_body {
                visit(stmt);
            }
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            if let Some(predicate) = predicate {
                visit(*predicate);
            }
            for &branch in branches {
                visit(branch);
            }
            for &stmt in else_body {
                visit(stmt);
            }
        }
        Node::When { conditions, body, .. } => {
            for &condition in conditions {
                visit(condition);
            }
            for &stmt in body {
                visit(stmt);
            }
        }
        Node::Loop {
            predicate, body, ..
        } => {
            if let Some(predicate) = predicate {
                visit(*predicate);
            }
            for &stmt in body {
                visit(stmt);
            }
        }
        Node::BeginRescue { body, .. } => {
            for &stmt in body {
                visit(stmt);
            }
        }
        Node::Lambda {
            body,
            param_defaults,
            ..
        } => {
            for &default in param_defaults {
                visit(default);
            }
            for &stmt in body {
                visit(stmt);
            }
        }
        Node::Logical { left, right, .. } => {
            visit(*left);
            visit(*right);
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            for &element in elements {
                visit(element);
            }
        }
        Node::Range { left, right, .. } => {
            if let Some(left) = left {
                visit(*left);
            }
            if let Some(right) = right {
                visit(*right);
            }
        }
        Node::Return { values, .. } => {
            for &value in values {
                visit(value);
            }
        }
        Node::Alias {
            new_name, old_name, ..
        } => {
            visit(*new_name);
            visit(*old_name);
        }
        _ => {}
    }
}

/// Widen `env`'s named locals to `Dynamic[top]` (dropping any flat indexed
/// narrowing rooted at the name), the legacy-env half of `entry`'s
/// `with_local(name, Dynamic[top])`.
pub(crate) fn widen_env(env: &mut TypeEnv, names: &[String], interner: &mut Interner) {
    let untyped = interner.untyped();
    for name in names {
        env.insert(Rc::from(name.as_str()), untyped);
        crate::flow_writes::drop_indexed_narrowings(env, name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceIndex;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    fn fixture(src: &str) -> (LoweredAst, Typer<'static>) {
        // Leak the index/source so the Typer borrows live for the test.
        let ast = lower(&parse(src.as_bytes()));
        let index: &'static CoreIndex = Box::leak(Box::new(CoreIndex::new()));
        let source: &'static SourceIndex =
            Box::leak(Box::new(SourceIndex::build(&ast, index)));
        let typer = Typer::with_source(index, source);
        (ast, typer)
    }

    #[test]
    fn iterator_names_follow_the_staged_v051_catalogue() {
        // Eager enumerable names (including map/select) are iterator names;
        // lazy `each`/`zip`/`find`/`each_with_index` stay iterator names too.
        assert!(iterator_name("each"));
        assert!(iterator_name("zip"));
        assert!(iterator_name("find"));
        assert!(iterator_name("each_with_index"));
        assert!(iterator_name("map"));
        assert!(iterator_name("select"));
        // The chunk family and tally are deferred, not iterator names.
        assert!(!iterator_name("chunk"));
        assert!(!iterator_name("chunk_while"));
        assert!(!iterator_name("slice_when"));
        assert!(!iterator_name("slice_before"));
        assert!(!iterator_name("slice_after"));
        assert!(!iterator_name("tally"));
        // tap/then/yield_self are immediate block calls, not iterators.
        assert!(!iterator_name("tap"));
        assert!(!iterator_name("then"));
        assert!(!iterator_name("yield_self"));
        assert!(deferred_block("proc"));
        assert!(deferred_block("lambda"));
        assert!(deferred_block("register"));
        assert!(deferred_block("chunk"));
        assert!(deferred_block("tally"));
        assert!(!deferred_block("each"));
        assert!(!deferred_block("map"));
        assert!(!deferred_block("tap"));
    }

    #[test]
    fn non_escaping_tables_match_v051_membership() {
        // Lazy chaining methods are deferred; lazy each/zip/find stay eager.
        assert!(!crate::evaluator::non_escaping_for("Enumerator::Lazy", "map"));
        assert!(!crate::evaluator::non_escaping_for("Enumerator::Lazy", "select"));
        assert!(crate::evaluator::non_escaping_for("Enumerator::Lazy", "each"));
        assert!(crate::evaluator::non_escaping_for("Enumerator::Lazy", "zip"));
        assert!(crate::evaluator::non_escaping_for("Enumerator::Lazy", "find"));
        assert!(crate::evaluator::non_escaping_for(
            "Enumerator::Lazy",
            "each_with_index"
        ));
        // The chunk family and tally are unknown for every enumerable core.
        for class in ["Array", "Hash", "Range", "Set", "Enumerator", "IO", "File", "StringIO"] {
            for method in [
                "chunk",
                "chunk_while",
                "slice_when",
                "slice_before",
                "slice_after",
                "tally",
            ] {
                assert!(
                    !crate::evaluator::non_escaping_for(class, method),
                    "{class}#{method} must be deferred"
                );
            }
        }
        // Eager iterators stay non-escaping.
        assert!(crate::evaluator::non_escaping_for("Array", "each"));
        assert!(crate::evaluator::non_escaping_for("Array", "map"));
        assert!(crate::evaluator::non_escaping_for("Array", "each_with_index"));
        assert!(crate::evaluator::non_escaping_for("IO", "each_line"));
        assert!(crate::evaluator::non_escaping_for("StringIO", "each"));
        assert!(crate::evaluator::non_escaping_for("Integer", "times"));
    }

    fn last_writes_of(src: &str, body_of: impl Fn(&LoweredAst) -> Vec<NodeId>) -> HashMap<String, usize> {
        let (ast, typer) = fixture(src);
        let body = body_of(&ast);
        memoised_last_writes(&typer, &ast, &body).as_ref().clone()
    }

    fn program_body(ast: &LoweredAst) -> Vec<NodeId> {
        match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => Vec::new(),
        }
    }

    fn def_body(ast: &LoweredAst) -> Vec<NodeId> {
        ast.iter()
            .filter_map(|(_, node)| match node {
                Node::Definition { body, span, .. } => Some((*span, body.clone())),
                _ => None,
            })
            .max_by_key(|(span, _)| span.1 - span.0)
            .map(|(_, body)| body)
            .unwrap_or_default()
    }

    #[test]
    fn last_writes_counts_lowered_write_forms_and_skips_nested_frames() {
        let writes = last_writes_of(
            "cb = 1\ncb, other = 1, 2\nbegin\n  raise\nrescue => e\n  e\nend\nfor i in [1]\n  i\nend\ndef inner\n  h = 2\nend\n",
            program_body,
        );
        assert!(writes.contains_key("cb"));
        assert!(writes.contains_key("other"));
        assert!(writes.contains_key("e"));
        assert!(writes.contains_key("i"));
        assert!(!writes.contains_key("h"), "nested def write is another frame");

        // Same-frame nested closure writes count; nested def writes do not.
        let writes = last_writes_of(
            "def m\n  h = 1\n  f = -> { h = \"x\" }\n  def inner\n    h = 3\n  end\nend\n",
            def_body,
        );
        assert!(writes.contains_key("h"));
    }

    #[test]
    fn later_read_names_uses_frame_writes_and_closure_reads() {
        let src = "def m\n  h = 1\n  f = -> { h.upcase }\n  h = \"s\"\n  g = -> { other.upcase }\nend\n";
        let (ast, typer) = fixture(src);
        let body = def_body(&ast);
        let lambda = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::Lambda { .. }).then_some(id))
            .unwrap();
        let later = later_read_names(&typer, &ast, &body, lambda, |name| name == "h");
        assert_eq!(later, vec!["h".to_string()]);

        // No later write: the closure keeps its creation-time binding.
        let src = "def m\n  h = 1\n  f = -> { h.upcase }\nend\n";
        let (ast, typer) = fixture(src);
        let body = def_body(&ast);
        let lambda = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::Lambda { .. }).then_some(id))
            .unwrap();
        assert!(later_read_names(&typer, &ast, &body, lambda, |_| true).is_empty());

        // A nested def write is another frame's: not a later write.
        let src = "def m\n  h = 1\n  f = -> { h.upcase }\n  def inner\n    h = \"s\"\n  end\nend\n";
        let (ast, typer) = fixture(src);
        let body = def_body(&ast);
        let lambda = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::Lambda { .. }).then_some(id))
            .unwrap();
        assert!(later_read_names(&typer, &ast, &body, lambda, |_| true).is_empty());
    }

    #[test]
    fn deferred_recognises_lambda_proc_immediate_and_iterator_timing() {
        let src = "def m\n  h = 1\n  f = -> { h.upcase }\n  g = proc { h.upcase }\n  1.tap { h }\n  [1].each { |x| x }\n  e = [1].lazy.map { |x| x }\nend\n";
        let (ast, typer) = fixture(src);
        let mut interner = Interner::new();
        let scope = Scope::new(&interner);
        let lambda = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::Lambda { .. }).then_some(id))
            .unwrap();
        assert!(deferred(
            &typer,
            &ast,
            &mut interner,
            lambda,
            ReceiverEnv::Scope(&scope)
        ));
        let block_call = |method: &str| {
            ast.iter()
                .find_map(|(id, node)| match node {
                    Node::Call {
                        method: m,
                        block_span: Some(_),
                        ..
                    } if m == method => Some(id),
                    _ => None,
                })
                .unwrap()
        };
        assert!(deferred(
            &typer,
            &ast,
            &mut interner,
            block_call("proc"),
            ReceiverEnv::Scope(&scope)
        ));
        // `tap` is an immediate block call.
        assert!(!deferred(
            &typer,
            &ast,
            &mut interner,
            block_call("tap"),
            ReceiverEnv::Scope(&scope)
        ));
        // Eager Array#each is non-escaping.
        assert!(!deferred(
            &typer,
            &ast,
            &mut interner,
            block_call("each"),
            ReceiverEnv::Scope(&scope)
        ));
        // A lazy receiver the port types `Dynamic` leaves `map` deferred.
        assert!(deferred(
            &typer,
            &ast,
            &mut interner,
            block_call("map"),
            ReceiverEnv::Scope(&scope)
        ));
    }

    #[test]
    fn entry_scope_widens_deferred_bodies_only() {
        let src = "def m\n  h = 1\n  f = -> { h.upcase }\n  h = \"s\"\nend\n";
        let (ast, typer) = fixture(src);
        let body = def_body(&ast);
        let lambda = ast
            .iter()
            .find_map(|(id, node)| matches!(node, Node::Lambda { .. }).then_some(id))
            .unwrap();
        let mut interner = Interner::new();
        let frame = crate::match_rebinding::MatchFrame::new(body);
        let scope = Scope::new(&interner)
            .with_match_frame(frame)
            .with_local("h", interner.intern(rigor_types::Type::Constant(rigor_types::Scalar::Int(1))));
        let widened = entry_scope(&typer, &ast, &scope, lambda, &mut interner).unwrap();
        assert!(matches!(
            interner.get(widened.local("h").unwrap()),
            rigor_types::Type::Dynamic(_)
        ));
        // The original scope (the frame continuation) is unchanged.
        assert!(matches!(
            interner.get(scope.local("h").unwrap()),
            rigor_types::Type::Constant(_)
        ));
    }
}
