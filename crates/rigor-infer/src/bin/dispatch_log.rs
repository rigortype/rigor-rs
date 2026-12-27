//! Dev-only RFC §4.2 dispatch answer log.
//!
//! For every lowered [`Node::Call`] in each input file this prints one JSON
//! line: the call's anchor position (`line`/`col` on a byte where reference
//! `type-of` locates the `Call` node — the method-name token, or, when Prism
//! omits `message_loc`, the first byte of the call span no child covers), the
//! end of the call's span, the receiver's rendered type (`null` for an
//! implicit-self call),
//! and the typer's rendered answer at that call site. The answer is typed in the
//! same per-site environment `check` uses (top-level replay, entered closures,
//! `def` bodies) and rendered with the same `describe_named` spelling
//! `type-of` uses.
//!
//! Observational only: this binary is a dev probe beside `shadow_diff`, not on
//! the `check` path, and changes no inferred type. The port has no named
//! dispatch rung until D4a, so `rung` and `declined` are emitted as `null`.

use std::collections::HashSet;
use std::io::{self, Write};
use std::{env, fs, process};

use rigor_index::CoreIndex;
use rigor_infer::{
    closure_shadow_scopes, closure_widened_scopes, method_body_spans, CheckFlow, SourceIndex,
    Typer, TypeEnv,
};
use rigor_parse::{lower, parse_bounded, LineIndex, LoweredAst, Node, NodeId, Span};
use rigor_types::{Interner, TypeId};

fn main() {
    let mut paths = env::args().skip(1).collect::<Vec<_>>();
    if paths.is_empty() {
        let _ = writeln!(io::stderr(), "usage: dispatch_log FILE...");
        process::exit(2);
    }
    paths.sort();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut failed = false;
    for path in &paths {
        if let Err(error) = emit_file(path, &mut out) {
            let _ = writeln!(io::stderr(), "dispatch_log: {path}: {error}");
            failed = true;
        }
    }
    let _ = out.flush();
    if failed {
        process::exit(1);
    }
}

fn emit_file(path: &str, out: &mut impl Write) -> Result<(), String> {
    let source = fs::read(path).map_err(|error| error.to_string())?;
    let parsed = parse_bounded(&source).map_err(|error| error.message())?;
    let ast = lower(&parsed);
    let index = CoreIndex::new();
    let source_index = SourceIndex::build(&ast, &index);
    let typer = Typer::with_source(&index, &source_index);
    let mut interner = Interner::new();
    let flow = typer.build_toplevel_check_flow(&ast, &mut interner);
    let lines = LineIndex::new(&source);
    let method_bodies = method_body_spans(&ast);
    let mut closures = closure_shadow_scopes(&ast);
    closures.extend(closure_widened_scopes(&ast));
    let untyped = interner.untyped();

    let mut calls: Vec<(NodeId, Span, Span, Option<NodeId>)> = ast
        .iter()
        .filter_map(|(id, node)| match node {
            Node::Call { receiver, span, message_span, .. } => {
                Some((id, *span, *message_span, *receiver))
            }
            _ => None,
        })
        .collect();
    calls.sort_by_key(|&(_, span, message_span, _)| (span.0, span.1, message_span.0));

    for (id, span, message_span, receiver) in calls {
        // Env lookup keys on the span range (`site.0` and `site.1`), not on
        // one byte. Keep `message_span` for that — for a call operator it is
        // the whole call, which is the span `check` already uses. Only the
        // printed `line`/`col` moves, so `type-of` at the logged position
        // finds the call.
        let site = message_span;
        let anchor = log_column_offset(&ast, id, span, message_span);
        let env = site_env(
            &ast,
            &typer,
            &flow,
            &method_bodies,
            &closures,
            &mut interner,
            site,
            id,
            untyped,
        );
        let answer_ty = typer.type_of(&ast, id, &env, &mut interner);
        let answer = describe(&index, &source_index, &interner, answer_ty);
        let receiver_text = receiver.map(|recv| {
            let receiver_ty = typer.type_of(&ast, recv, &env, &mut interner);
            describe(&index, &source_index, &interner, receiver_ty)
        });
        let (line, col) = lines.line_col(anchor);
        let (end_line, end_col) = lines.line_col(span.1);
        let receiver_json = match receiver_text {
            Some(text) => json_string(&text),
            None => String::from("null"),
        };
        writeln!(
            out,
            "{{\"file\":{},\"line\":{},\"col\":{},\"end_line\":{},\"end_col\":{},\"receiver\":{},\"answer\":{},\"rung\":null,\"declined\":null}}",
            json_string(path),
            line,
            col,
            end_line,
            end_col,
            receiver_json,
            json_string(&answer),
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The env the check path serves at `site` (mirrors `rigor-rules`'s
/// `ScopedEnv::at` for the parts its public surface exposes: entered closure
/// overlays, `def`-body evaluator locals, top-level `check_env_at`, and the
/// closure shadow set).
#[allow(clippy::too_many_arguments)]
fn site_env(
    ast: &LoweredAst,
    typer: &Typer,
    flow: &CheckFlow,
    method_bodies: &[Span],
    closures: &[(HashSet<NodeId>, Vec<String>)],
    interner: &mut Interner,
    site: Span,
    id: NodeId,
    untyped: TypeId,
) -> TypeEnv {
    if let Some(overlay) = flow.entered_closure_env(site) {
        let mut env = typer.check_env_at(ast, flow, site, interner).into_owned();
        for (name, ty) in overlay {
            env.insert(name, ty);
        }
        return env;
    }
    if method_bodies.iter().any(|def| span_within(site, *def)) {
        let def = method_bodies
            .iter()
            .copied()
            .filter(|def| span_within(site, *def))
            .min_by_key(|def| def.1 - def.0);
        let mut env = flow.method_body_env(site, def, interner).unwrap_or_default();
        apply_closure_shadow(id, &mut env, closures, untyped);
        return env;
    }
    let mut env = typer.check_env_at(ast, flow, site, interner).into_owned();
    apply_closure_shadow(id, &mut env, closures, untyped);
    env
}

/// Byte the log reports as `line`/`col`.
///
/// Named calls keep `message_span.0` (the method-name token `type-of` already
/// locates: `"hi".upcase`, `puts`, `1 + 2`, `xs[0]`, `Object.new`,
/// `foo(\n  1\n)`). A call-operator form (`o.()`, `self.()`, `foo::()`,
/// `o&.()`, `(o).()`) has no `message_loc`. The parser copies the whole call
/// span into `message_span` (ADR-0002/0030 — that fallback is the diagnostic
/// anchor and must not move). Its start sits inside the receiver, so
/// reference `type-of` there returns the receiver, not the call.
///
/// Report the first byte of the call span that no lowered child covers. A
/// single-statement `(e)` is unwrapped, so the cover is the syntactic
/// `paren_span` when one was recorded — otherwise `(o).()` would anchor on
/// `(`, which `type-of` reads as a parentheses node.
fn log_column_offset(ast: &LoweredAst, id: NodeId, span: Span, message_span: Span) -> usize {
    let Node::Call { receiver, args, block_body, block_span, .. } = ast.get(id) else {
        return message_span.0;
    };
    let covers = |node: NodeId, byte: usize| {
        let (start, end) = ast.get(node).span();
        (start <= byte && byte < end)
            || ast.paren_span(node).is_some_and(|(start, end)| start <= byte && byte < end)
    };
    let covered = |byte: usize| {
        receiver.is_some_and(|node| covers(node, byte))
            || args.iter().any(|node| covers(*node, byte))
            || block_body.iter().any(|node| covers(*node, byte))
            || block_span.is_some_and(|(start, end)| start <= byte && byte < end)
    };
    if !covered(message_span.0) {
        return message_span.0;
    }
    (span.0..span.1).find(|&byte| !covered(byte)).unwrap_or(message_span.0)
}

fn span_within(inner: Span, outer: Span) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

fn apply_closure_shadow(
    id: NodeId,
    env: &mut TypeEnv,
    closures: &[(HashSet<NodeId>, Vec<String>)],
    untyped: TypeId,
) {
    for (descendants, bound) in closures {
        if !descendants.contains(&id) {
            continue;
        }
        for name in bound {
            if env.contains_key(name.as_str()) {
                env.insert(name.as_str().into(), untyped);
            }
        }
    }
}

fn describe(index: &CoreIndex, source: &SourceIndex, interner: &Interner, ty: TypeId) -> String {
    rigor_types::describe_named(interner, ty, &|class| {
        index
            .class_name_for_id(class)
            .map(str::to_string)
            .or_else(|| source.class_name_for_id(class).map(str::to_string))
    })
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}
