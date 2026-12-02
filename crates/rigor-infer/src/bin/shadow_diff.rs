//! Dev-only ADR-0047 S4 shadow-diff emitter.
//!
//! For every local read in each input file this prints one JSON line with the
//! legacy `check_env_at` type, the shadow evaluator's per-node-entry type, and
//! enough position data for `harness/shadow_diff.py` to add the oracle type.
//! It is not used by `check` and is deliberately not a production consumer of
//! the shadow table.

use std::{collections::BTreeMap, env, fs, process};

use rigor_index::CoreIndex;
use rigor_infer::{SourceIndex, Typer, evaluate_program, lexical_scopes};
use rigor_parse::{LoweredAst, Node, NodeId, lower, parse_bounded};
use rigor_types::{Interner, TypeId, describe_named};

fn main() {
    let mut paths = env::args().skip(1).collect::<Vec<_>>();
    if paths.is_empty() {
        eprintln!("usage: shadow_diff FILE...");
        process::exit(2);
    }
    paths.sort();
    let mut failed = false;
    for path in &paths {
        if let Err(error) = emit_file(path) {
            eprintln!("shadow_diff: {path}: {error}");
            failed = true;
        }
    }
    if failed {
        process::exit(1);
    }
}

fn emit_file(path: &str) -> Result<(), String> {
    let source = fs::read(path).map_err(|error| error.to_string())?;
    let parsed = parse_bounded(&source).map_err(|error| error.message())?;
    let ast = lower(&parsed);
    let index = CoreIndex::new();
    let source_index = SourceIndex::build(&ast, &index);
    let scopes = lexical_scopes(&ast);
    let typer = Typer::with_source(&index, &source_index).with_lexical_scopes(&scopes);
    let mut interner = Interner::new();

    let evaluation = evaluate_program(&ast, &typer, &mut interner);
    let flow = typer.build_toplevel_check_flow(&ast, &mut interner);

    for (node, name, span) in local_reads(&ast) {
        let (line, column) = line_col(&source, span.0);
        let legacy_env = typer.check_env_at(&ast, &flow, span, &mut interner);
        let legacy = typer.type_of(&ast, node, &legacy_env, &mut interner);
        let legacy_text = describe(&index, &source_index, &interner, legacy);

        let (shadow_text, recorded, shadow_declined) = match evaluation.table.get(node) {
            Some(scope) => {
                let env = scope.type_env();
                let shadow = typer.type_of(&ast, node, &env, &mut interner);
                (
                    describe(&index, &source_index, &interner, shadow),
                    true,
                    scope.declined(),
                )
            }
            None => (String::new(), false, false),
        };

        println!(
            "{{\"record_type\":\"read\",\"file\":{},\"line\":{},\"column\":{},\"name\":{},\"legacy\":{},\"shadow\":{},\"recorded\":{},\"shadow_declined\":{}}}",
            json_string(path),
            line,
            column,
            json_string(&name),
            json_string(&legacy_text),
            json_string(&shadow_text),
            recorded,
            shadow_declined
        );
    }

    let mut deferred: BTreeMap<&'static str, usize> = BTreeMap::new();
    for step in &evaluation.deferred {
        *deferred.entry(step.kind.label()).or_insert(0) += 1;
    }
    let counts = deferred
        .into_iter()
        .map(|(kind, count)| format!("{}:{}", json_string(kind), count))
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "{{\"record_type\":\"deferred\",\"file\":{},\"counts\":{{{}}}}}",
        json_string(path),
        counts
    );
    Ok(())
}

fn local_reads(ast: &LoweredAst) -> Vec<(NodeId, String, rigor_parse::Span)> {
    ast.iter()
        .filter_map(|(id, node)| match node {
            Node::LocalVariableRead { name, span } => Some((id, name.clone(), *span)),
            _ => None,
        })
        .collect()
}

/// The reference CLI's positions are 1-based, and Prism columns count bytes.
/// The shadow corpus is ASCII; multibyte positions remain a probe-harness
/// hazard rather than something this emitter silently reinterpreted.
fn line_col(source: &[u8], offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut line_start = 0usize;
    for (index, byte) in source.iter().enumerate().take(offset) {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    (line, offset - line_start + 1)
}

fn describe(
    index: &CoreIndex,
    source: &SourceIndex,
    interner: &Interner,
    ty: TypeId,
) -> String {
    describe_named(interner, ty, &|class| {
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
