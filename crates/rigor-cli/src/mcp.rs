//! `rigor mcp` (§12, ADR-0029) — a read-only Model Context Protocol server over
//! stdio, so an AI agent can analyse Ruby with rigor as a tool.
//!
//! Transport: MCP stdio = newline-delimited JSON-RPC 2.0 (one message per line,
//! no embedded newlines) — simpler than LSP's `Content-Length` framing, so this
//! is hand-rolled on `serde_json` (already a dep) with no async runtime and no
//! new dependency, keeping the single binary self-contained + offline.
//!
//! Tools (all READ-ONLY, all operating on source passed in the call — the server
//! never reads or writes the filesystem):
//! - `check`    — analyse Ruby source, return the diagnostics (the `check` path).
//! - `type_of`  — the inferred type of the expression at a 1-based line/column.
//! - `explain`  — look up the rule catalogue.
//! - `outline`  — the structural outline (classes / modules / methods).
//! - `triage`   — the structured diagnostic triage (distribution / selectors /
//!   hotspots / summary / hints) of the source (ADR-23).
//! - `annotate` — rigor's inferred type for every source line (`{ line => type }`).
//!
//! Like the LSP server, the RBS environment + config are built ONCE at startup
//! and reused; every tool call is a single-file parse+lower+analyze. Panic
//! isolation (ADR-0016): a tool that trips the parser returns an `isError` result,
//! never crashing the server.

use std::io::{self, BufRead, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;

use serde_json::{json, Value};

use rigor_index::CoreIndex;
use rigor_infer::{SourceIndex, Typer};
use rigor_parse::{comment_lines, lower, parse_bounded, LineIndex};
use rigor_rules::{
    analyze_with_source, catalog, filter_suppressed, shadowed_rescue_diagnostics,
    suppression_marker_diagnostics, Diagnostic,
    SuppressSet,
};
use rigor_types::Interner;

use crate::config::Config;

/// The protocol version advertised when the client sends none (a recent stable
/// MCP revision). When the client sends one, the server echoes it back (the most
/// compatible response — the client then decides whether to proceed).
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// `rigor mcp` — run the stdio MCP server. Only `stdio` transport is
/// supported (ADR-0029); `--config` sets the session-level default config path.
/// Returns exit 0 on a clean EOF shutdown, 1 on an IO error, 64 on a usage
/// error.
pub fn cmd_mcp(args: &[String]) -> ExitCode {
    const USAGE: &str = "Usage: rigor mcp [options]";
    // Reference `McpCommand#parse_options` — like `lsp`, its `rescue
    // ParseError` appends the USAGE line.
    use crate::optparse::{ArgStyle, OptParser, Switch, ValueKind};
    const SWITCHES: &[Switch] = &[
        Switch::new("transport", &[("transport", false)], ArgStyle::Required, ValueKind::Raw, "--transport", "=NAME", &["Transport (default: stdio; only stdio is supported in v1)"]),
        Switch::new("config", &[("config", false)], ArgStyle::Required, ValueKind::Raw, "--config", "=PATH", &["Session-level default config path (individual tool calls may override)"]),
        // Upstream #3425 (v0.4.9). The port's server has no Skills
        // extension (ADR-0029: its MCP surface is its own design), so the
        // switch is accepted and changes nothing.
        Switch::new("no-skills", &[("no-skills", false)], ArgStyle::Flag, ValueKind::Raw, "--no-skills", "", &["Do not serve the bundled skills over the MCP Skills extension"]),
    ];
    const PARSER: OptParser = OptParser::new(USAGE, SWITCHES);

    let items = match PARSER.parse(args).items_or_exit_usage(USAGE) {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut transport = String::from("stdio");
    let mut explicit_config: Option<String> = None;
    for item in items {
        let crate::optparse::Item::Opt { key, value, .. } = item else {
            continue;
        };
        match key {
            "transport" => transport = value.unwrap().as_str().to_string(),
            "config" => explicit_config = Some(value.unwrap().as_str().to_string()),
            "no-skills" => {}
            _ => unreachable!("the switch table is closed"),
        }
    }
    if transport != "stdio" {
        eprintln!(
            "rigor mcp: unsupported transport: {transport:?} (only `stdio` is supported in v1)"
        );
        return ExitCode::from(64);
    }
    match run_stdio(explicit_config.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rigor mcp: {e}");
            ExitCode::from(1)
        }
    }
}

/// The session-stable context: the RBS index + config-derived suppression set,
/// built once at startup and reused for every tool call.
struct ServerContext {
    index: CoreIndex,
    disable: SuppressSet,
    /// Issue #2545 — the catalogue ids that cannot report in this session,
    /// for `suppression.unused`'s token filter.
    inactive_rules: std::collections::HashSet<String>,
    /// ADR-17 — the session config's `pre_eval:` registry, as `check` builds it.
    pre_eval: Option<std::sync::Arc<rigor_infer::PreEvalPatches>>,
}

/// The stdio read/dispatch/respond loop. Reads one JSON-RPC message per line;
/// responds to requests (those with an `id`), silently accepts notifications.
fn run_stdio(config_path: Option<&str>) -> Result<(), String> {
    // `MCP::Server.new(config_path:)` — the session default, upstream's
    // `--config` (auto-discovery when absent).
    let cfg = Config::load(config_path.map(std::path::Path::new))
        .map_err(|f| format!("rigor: {}", f.message))?;
    // Upstream v0.4.7 (#2517): a `core_root:` that cannot serve as a core is a
    // configuration error, as in `check`; a valid one replaces the embedded core.
    let core_root = cfg.validate_core_root().map_err(|m| format!("rigor: {m}"))?;
    let root = std::path::Path::new(".");
    let (configured, overlays) = cfg.effective_plugin_sets(root);
    let ctx = ServerContext {
        index: CoreIndex::for_project_overlays(
            &configured,
            &overlays,
            &cfg.signature_dirs(),
            &cfg.dependency_signature_dirs(root),
            core_root.as_deref(),
        ),
        disable: cfg.disable_matcher(),
        inactive_rules: crate::severity::inactive_suppression_rules(&cfg),
        pre_eval: crate::pre_eval::load(&cfg.pre_eval),
    };

    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue, // ignore an unparseable line (robustness).
        };
        // A notification (no `id`) gets no response.
        let Some(id) = msg.get("id").cloned() else { continue };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        let response = match dispatch(&ctx, method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            }
        };
        let line = serde_json::to_string(&response).map_err(|e| e.to_string())?;
        writeln!(stdout, "{line}").map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Dispatch a request method to its handler. `Ok(result)` becomes a JSON-RPC
/// `result`; `Err((code, message))` a JSON-RPC `error` (protocol-level).
fn dispatch(ctx: &ServerContext, method: &str, params: &Value) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(initialize_result(params)),
        // Handshake completion + keepalive — succeed with an empty result.
        "notifications/initialized" | "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_catalog() })),
        "tools/call" => Ok(tools_call(ctx, params)),
        // JSON-RPC "method not found".
        _ => Err((-32601, format!("method not found: {method}"))),
    }
}

/// The `initialize` result: echo the client's protocol version (most compatible),
/// advertise the `tools` capability, and identify the server.
fn initialize_result(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "rigor-rs", "version": env!("CARGO_PKG_VERSION") },
    })
}

/// The tool catalogue (name + description + JSON-Schema input) returned by
/// `tools/list`.
fn tool_catalog() -> Value {
    json!([
        {
            "name": "check",
            "description": "Analyze Ruby source with rigor's inference-first static analysis and \
                            return the diagnostics (undefined methods, wrong arity, flow issues, …). \
                            Sound-subset: it never reports a diagnostic it cannot prove.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "The Ruby source code to analyze." },
                    "path": { "type": "string", "description": "Optional filename for the report (display only)." }
                },
                "required": ["source"]
            }
        },
        {
            "name": "type_of",
            "description": "Report rigor's inferred type of the Ruby expression at a 1-based \
                            line/column in the given source.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "The Ruby source code." },
                    "line": { "type": "integer", "description": "1-based line number." },
                    "column": { "type": "integer", "description": "1-based column number." }
                },
                "required": ["source", "line", "column"]
            }
        },
        {
            "name": "explain",
            "description": "Look up rigor's rule catalogue. With no `rule`, returns the id + \
                            summary of every rule. With a `rule` (canonical id, legacy alias, or \
                            family token like `flow`), returns that rule's full metadata (summary, \
                            fires-when, suppression, severity, docs URL).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rule": { "type": "string", "description": "Rule id / alias / family token (optional)." }
                },
                "required": []
            }
        },
        {
            "name": "outline",
            "description": "Return the structural outline of Ruby source — a nested tree of its \
                            classes, modules, and methods with 1-based line ranges.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "The Ruby source code." }
                },
                "required": ["source"]
            }
        },
        {
            "name": "triage",
            "description": "Analyze Ruby source and return a structured triage of the diagnostics \
                            (ADR-23): a rule-id distribution, a class/method selectors axis, per-file \
                            hotspots, a severity summary, and heuristic hints — the aggregate stats an \
                            agent uses to prioritise instead of reading the raw per-line list.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "The Ruby source code to analyze." },
                    "path": { "type": "string", "description": "Optional filename for the report (display only)." }
                },
                "required": ["source"]
            }
        },
        {
            "name": "annotate",
            "description": "Return rigor's inferred type for every source line as a `{ line => type }` \
                            map (the xmpfilter `#=> <type>` view) — a quick way to see what the engine \
                            infers throughout a file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "The Ruby source code." }
                },
                "required": ["source"]
            }
        },
        {
            "name": "coverage",
            "description": "Report type-precision coverage: the ratio of expressions Rigor types as \
                            Constant / Nominal / shaped / refined (precise) vs Dynamic or top (opaque). \
                            Returns JSON. Useful for measuring the impact of adding new fold rules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Files or directories to scan (required)"
                    },
                    "config": { "type": "string", "description": "Path to .rigor.yml (optional)" }
                },
                "required": ["paths"]
            }
        },
        {
            "name": "sig_gen",
            "description": "Generate RBS skeleton signatures inferred from Ruby source FILES (read-only, \
                            like `sig-gen --print --format=json`). Returns a JSON report of candidates \
                            with their classification (new-method / tighter-return) and inferred return \
                            type. Takes file/dir PATHS (not inline source), resolved on the server's \
                            filesystem.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Files or directories to generate signatures for (defaults to the \
                                        configured `paths:`)."
                    },
                    "config": { "type": "string", "description": "Path to .rigor.yml (optional)." }
                }
            }
        }
    ])
}

/// Handle `tools/call`: route to the named tool. A tool-level failure (bad args,
/// unknown tool, analysis panic) is reported as an `isError` result — visible to
/// the model — rather than a protocol error, per the MCP convention.
fn tools_call(ctx: &ServerContext, params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let outcome = match name {
        "check" => tool_check(ctx, &args),
        "type_of" => tool_type_of(ctx, &args),
        "explain" => tool_explain(&args),
        "outline" => tool_outline(&args),
        "triage" => tool_triage(ctx, &args),
        "annotate" => tool_annotate(ctx, &args),
        "sig_gen" => tool_sig_gen(&args),
        "coverage" => tool_coverage(&args),
        other => Err(format!("unknown tool: {other}")),
    };
    match outcome {
        Ok(text) => json!({ "content": [{ "type": "text", "text": text }], "isError": false }),
        Err(msg) => json!({ "content": [{ "type": "text", "text": msg }], "isError": true }),
    }
}

/// The `check` tool: run the analysis pipeline on the source and return the
/// diagnostics as a pretty JSON array (the same field set as `rigor check
/// --format json`, keyed for agent consumption).
fn tool_check(ctx: &ServerContext, args: &Value) -> Result<String, String> {
    let source = args.get("source").and_then(Value::as_str).ok_or("missing `source` string")?;
    let path = args.get("path").and_then(Value::as_str).unwrap_or("<mcp>");

    let bytes = source.as_bytes().to_vec();
    let analysed = panic::catch_unwind(AssertUnwindSafe(|| {
        // Past the depth bound (rigor-rs#412) the tool fails with the refusal.
        let result = match parse_bounded(&bytes) {
            Ok(parsed) => parsed,
            Err(too_deep) => return Err(too_deep.message()),
        };
        let ast = lower(&result);
        let comments = comment_lines(&result, &bytes, ast.line_index());
        let src = SourceIndex::build_with_pre_eval(&ast, &ctx.index, ctx.pre_eval.clone());
        let mut interner = Interner::new();
        let mut diags = analyze_with_source(&ast, &mut interner, &ctx.index, &src);
        diags.extend(shadowed_rescue_diagnostics(&ast, &ctx.index, &src, source));
        // rigor-rs#328 — same stage ordering as `check`'s stage 3: the appended
        // `flow.shadowed-rescue-clause` rows slot in by `emission_stage`.
        diags.sort_by_key(|d| rigor_rules::emission_stage(d.rule_id));
        let mut produced: Vec<(usize, &'static str)> = {
            let lines = ast.line_index();
            diags.iter().map(|d| (lines.line(d.start_offset), d.rule_id)).collect()
        };
        // ADR-47 WD5 — dead version-guard arms, before `suppression.*` joins.
        let mut diags = rigor_rules::filter_dead_version_guard_arms(diags, &ast);
        let marker_rows = suppression_marker_diagnostics(&comments);
        {
            let lines = ast.line_index();
            for row in &marker_rows {
                produced.push((lines.line(row.start_offset), row.rule_id));
            }
        }
        diags.extend(marker_rows);
        let unused = rigor_rules::unused_suppression_diagnostics_for_file(
            &ast,
            &comments,
            &produced,
            Some(&ctx.inactive_rules),
        );
        Ok((diags, comments, unused, ast.share_line_index()))
    }))
    .map_err(|_| "internal error: analysis panicked on this source".to_string())??;

    let (diags, comments, unused, lines) = analysed;
    let with_lines: Vec<(usize, Diagnostic)> =
        diags.into_iter().map(|d| (lines.line(d.start_offset), d)).collect();
    let mut kept = filter_suppressed(with_lines, &comments);
    kept.extend(unused.into_iter().map(|d| (lines.line(d.start_offset), d)));

    let items: Vec<Value> = kept
        .into_iter()
        .filter(|(_, d)| !ctx.disable.suppresses(d.rule_id))
        .map(|(_, d)| {
            let (line, column) = lines.line_col(d.start_offset);
            let mut obj = json!({
                "path": path,
                "line": line,
                "column": column,
                "severity": d.severity.as_str(),
                "rule": d.rule_id,
                "message": d.message,
            });
            if let Some(entry) = catalog(d.rule_id) {
                obj["documentation_url"] = json!(entry.documentation_url);
            }
            obj
        })
        .collect();

    let report = json!({ "diagnostics": items, "count": items.len() });
    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
}

/// The `triage` tool: analyze the source, then return the structured triage
/// report (distribution / selectors / hotspots / summary / hints) as JSON. Runs
/// the SAME suppression + disable filter as `check` before aggregating.
fn tool_triage(ctx: &ServerContext, args: &Value) -> Result<String, String> {
    let source = args.get("source").and_then(Value::as_str).ok_or("missing `source` string")?;
    let path = args.get("path").and_then(Value::as_str).unwrap_or("<mcp>");

    let bytes = source.as_bytes().to_vec();
    let analysed = panic::catch_unwind(AssertUnwindSafe(|| {
        // Past the depth bound (rigor-rs#412) the tool fails with the refusal.
        let result = match parse_bounded(&bytes) {
            Ok(parsed) => parsed,
            Err(too_deep) => return Err(too_deep.message()),
        };
        let ast = lower(&result);
        let comments = comment_lines(&result, &bytes, ast.line_index());
        let src = SourceIndex::build_with_pre_eval(&ast, &ctx.index, ctx.pre_eval.clone());
        let mut interner = Interner::new();
        let mut diags = analyze_with_source(&ast, &mut interner, &ctx.index, &src);
        diags.extend(shadowed_rescue_diagnostics(&ast, &ctx.index, &src, source));
        // rigor-rs#328 — same stage ordering as `check`'s stage 3: the appended
        // `flow.shadowed-rescue-clause` rows slot in by `emission_stage`.
        diags.sort_by_key(|d| rigor_rules::emission_stage(d.rule_id));
        let mut produced: Vec<(usize, &'static str)> = {
            let lines = ast.line_index();
            diags.iter().map(|d| (lines.line(d.start_offset), d.rule_id)).collect()
        };
        // ADR-47 WD5 — dead version-guard arms, before `suppression.*` joins.
        let mut diags = rigor_rules::filter_dead_version_guard_arms(diags, &ast);
        let marker_rows = suppression_marker_diagnostics(&comments);
        {
            let lines = ast.line_index();
            for row in &marker_rows {
                produced.push((lines.line(row.start_offset), row.rule_id));
            }
        }
        diags.extend(marker_rows);
        let unused = rigor_rules::unused_suppression_diagnostics_for_file(
            &ast,
            &comments,
            &produced,
            Some(&ctx.inactive_rules),
        );
        Ok((diags, comments, unused, ast.share_line_index()))
    }))
    .map_err(|_| "internal error: analysis panicked on this source".to_string())??;

    let (diags, comments, unused, lines) = analysed;
    let with_lines: Vec<(usize, Diagnostic)> =
        diags.into_iter().map(|d| (lines.line(d.start_offset), d)).collect();
    let mut kept_pairs = filter_suppressed(with_lines, &comments);
    kept_pairs.extend(unused.into_iter().map(|d| (lines.line(d.start_offset), d)));
    let kept: Vec<Diagnostic> = kept_pairs
        .into_iter()
        .filter(|(_, d)| !ctx.disable.suppresses(d.rule_id))
        .map(|(_, d)| d)
        .collect();
    let pairs: Vec<(&str, &Diagnostic)> = kept.iter().map(|d| (path, d)).collect();
    Ok(crate::triage::report_json_for(&pairs, 10, false))
}

/// The `annotate` tool: return the `{ line => type }` map for the source.
fn tool_annotate(ctx: &ServerContext, args: &Value) -> Result<String, String> {
    let source = args.get("source").and_then(Value::as_str).ok_or("missing `source` string")?;
    panic::catch_unwind(AssertUnwindSafe(|| crate::annotate::annotations_json(&ctx.index, source)))
        .map_err(|_| "internal error: annotation panicked on this source".to_string())?
}

/// The `sig_gen` tool: generate RBS-skeleton candidates for the given FILE paths
/// (read-only, `sig-gen --print --format=json`), returning the `{ "candidates":
/// [...] }` JSON. Unlike the source-string tools this reads files from the
/// server's filesystem (reference `rigor_sig_gen` takes `paths`). Panic-isolated.
fn tool_sig_gen(args: &Value) -> Result<String, String> {
    let paths: Vec<String> = args
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let config = args.get("config").and_then(Value::as_str).map(std::path::Path::new);
    panic::catch_unwind(AssertUnwindSafe(|| crate::sig_gen::mcp_report_json(&path_refs, config)))
        .map_err(|_| "internal error: sig-gen panicked".to_string())
}

/// The `coverage` tool: the type-precision coverage report for the given FILE
/// paths (read-only; reference `rigor_coverage` shells `coverage --format=json`).
/// Output is byte-identical to the CLI's `coverage --format=json`. Like
/// `sig_gen`, it reads files from the server's filesystem. Panic-isolated.
fn tool_coverage(args: &Value) -> Result<String, String> {
    let paths: Vec<String> = args
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let config = args.get("config").and_then(Value::as_str).map(std::path::Path::new);
    panic::catch_unwind(AssertUnwindSafe(|| crate::coverage::mcp_coverage_json(&paths, config)))
        .map_err(|_| "internal error: coverage scan panicked".to_string())?
}

/// The `type_of` tool: type the deepest expression at a 1-based (line, column).
fn tool_type_of(ctx: &ServerContext, args: &Value) -> Result<String, String> {
    let source = args.get("source").and_then(Value::as_str).ok_or("missing `source` string")?;
    let line = args.get("line").and_then(Value::as_u64).ok_or("missing `line` integer")? as usize;
    let column =
        args.get("column").and_then(Value::as_u64).ok_or("missing `column` integer")? as usize;

    let offset = crate::type_of::position_to_offset(source, line, column)?;
    let rendered = panic::catch_unwind(AssertUnwindSafe(|| {
        // Past the depth bound (rigor-rs#412) the tool fails with the refusal.
        let parsed = match parse_bounded(source.as_bytes()) {
            Ok(parsed) => parsed,
            Err(too_deep) => return Err(too_deep.message()),
        };
        let ast = lower(&parsed);
        let Some(node_id) = crate::type_of::locate_node(&ast, offset) else {
            return Ok(None);
        };
        let src = SourceIndex::build_with_pre_eval(&ast, &ctx.index, ctx.pre_eval.clone());
        let typer = Typer::with_source(&ctx.index, &src);
        let mut interner = Interner::new();
        let env = typer.build_toplevel_env(&ast, &mut interner);
        let ty = typer.type_of(&ast, node_id, &env, &mut interner);
        let node = ast.get(node_id);
        Ok(Some((
            crate::type_of::node_kind(node).to_string(),
            crate::type_of::render_type(&interner, &ctx.index, &src, ty),
        )))
    }))
    .map_err(|_| "internal error: typing panicked on this source".to_string())??;

    let (node, ty) = rendered.ok_or_else(|| {
        format!("no expression found at line {line}, column {column}")
    })?;
    let report = json!({ "line": line, "column": column, "node": node, "type": ty });
    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
}

/// The `explain` tool: look up the rule catalogue (all rules, or one rule's full
/// metadata by id / alias / family token). Reuses the `explain` command's table.
fn tool_explain(args: &Value) -> Result<String, String> {
    let query = args.get("rule").and_then(Value::as_str);
    let v = crate::explain::explain_json(query)?;
    serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
}

/// The `outline` tool: the nested class/module/method structure of the source,
/// with 1-based line ranges. Reuses the shared outline builder (the same one the
/// LSP `documentSymbol` handler uses).
fn tool_outline(args: &Value) -> Result<String, String> {
    let source = args.get("source").and_then(Value::as_str).ok_or("missing `source` string")?;
    let analysed = panic::catch_unwind(AssertUnwindSafe(|| {
        // Past the depth bound (rigor-rs#412) the tool fails with the refusal.
        let parsed = match parse_bounded(source.as_bytes()) {
            Ok(parsed) => parsed,
            Err(too_deep) => return Err(too_deep.message()),
        };
        let ast = lower(&parsed);
        Ok((crate::outline::build(&ast), ast.share_line_index()))
    }))
    .map_err(|_| "internal error: parsing panicked on this source".to_string())??;

    let (syms, lines) = analysed;
    let tree: Vec<Value> = syms.iter().map(|s| outline_json(s, &lines)).collect();
    let report = json!({ "outline": tree, "count": syms.len() });
    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
}

/// Adapt a shared outline node into JSON with 1-based line ranges.
fn outline_json(s: &crate::outline::SymNode, lines: &LineIndex) -> Value {
    let start_line = lines.line(s.full.0);
    let end_line = lines.line(s.full.1);
    let mut obj = json!({
        "name": s.name,
        "kind": s.kind.label(),
        "startLine": start_line,
        "endLine": end_line,
    });
    if !s.children.is_empty() {
        obj["children"] = Value::Array(s.children.iter().map(|c| outline_json(c, lines)).collect());
    }
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ServerContext {
        ServerContext {
            index: CoreIndex::new(),
            disable: Config::default().disable_matcher(),
            inactive_rules: std::collections::HashSet::new(),
            pre_eval: None,
        }
    }

    #[test]
    fn initialize_echoes_protocol_and_names_server() {
        let r = initialize_result(&json!({ "protocolVersion": "2024-11-05" }));
        assert_eq!(r["protocolVersion"], "2024-11-05");
        assert_eq!(r["serverInfo"]["name"], "rigor-rs");
        assert!(r["capabilities"]["tools"].is_object());
    }

    #[test]
    fn initialize_defaults_protocol_when_absent() {
        let r = initialize_result(&json!({}));
        assert_eq!(r["protocolVersion"], DEFAULT_PROTOCOL_VERSION);
    }

    #[test]
    fn tools_list_advertises_the_tools() {
        let tools = tool_catalog();
        let names: Vec<&str> =
            tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"check"));
        assert!(names.contains(&"type_of"));
        assert!(names.contains(&"explain"));
        assert!(names.contains(&"triage"));
        assert!(names.contains(&"annotate"));
        assert!(names.contains(&"sig_gen"));
        assert!(names.contains(&"coverage"));
        // Every tool declares an object inputSchema.
        for t in tools.as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        // The source-consuming tools declare a `source` property.
        for t in tools.as_array().unwrap() {
            if matches!(t["name"].as_str(), Some("check") | Some("type_of")) {
                assert!(t["inputSchema"]["properties"]["source"].is_object());
            }
        }
    }

    #[test]
    fn check_tool_reports_a_typo() {
        let out = tools_call(&ctx(), &json!({
            "name": "check",
            "arguments": { "source": "x = \"hi\"\nx.lenght\n" }
        }));
        assert_eq!(out["isError"], false);
        let text = out["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["diagnostics"][0]["rule"], "call.undefined-method");
        assert_eq!(parsed["diagnostics"][0]["line"], 2);
    }

    #[test]
    fn triage_tool_returns_structured_report() {
        let out = tools_call(&ctx(), &json!({
            "name": "triage",
            "arguments": { "source": "\"x\".frist\n", "path": "t.rb" }
        }));
        assert_eq!(out["isError"], false);
        let text = out["content"][0]["text"].as_str().unwrap();
        let report: Value = serde_json::from_str(text).unwrap();
        assert_eq!(report["summary"]["total"], 1);
        assert_eq!(report["selectors"][0]["receiver"], "String");
        assert_eq!(report["selectors"][0]["method"], "frist");
    }

    #[test]
    fn annotate_tool_returns_line_types() {
        let out = tools_call(&ctx(), &json!({
            "name": "annotate",
            "arguments": { "source": "x = [1, 2].first\n" }
        }));
        assert_eq!(out["isError"], false);
        let text = out["content"][0]["text"].as_str().unwrap();
        let ann: Value = serde_json::from_str(text).unwrap();
        // The Tuple-projection fold gives `[1, 2].first` → `1`.
        assert_eq!(ann["annotations"]["1"], "1");
    }

    #[test]
    fn sig_gen_tool_returns_candidates_for_a_file() {
        let dir = std::env::temp_dir().join(format!("rigor_mcp_siggen_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("g.rb");
        std::fs::write(&file, "class Greeter\n  def greeting\n    \"hi\"\n  end\nend\n").unwrap();
        let out = tools_call(&ctx(), &json!({
            "name": "sig_gen",
            "arguments": { "paths": [file.to_str().unwrap()] }
        }));
        assert_eq!(out["isError"], false);
        let text = out["content"][0]["text"].as_str().unwrap();
        let report: Value = serde_json::from_str(text).unwrap();
        assert_eq!(report["candidates"][0]["class"], "Greeter");
        assert_eq!(report["candidates"][0]["method"], "greeting");
        assert_eq!(report["candidates"][0]["rbs"], "def greeting: () -> \"hi\"");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_tool_respects_inline_suppression() {
        let out = tools_call(&ctx(), &json!({
            "name": "check",
            "arguments": { "source": "x = \"hi\"\nx.lenght # rigor:disable undefined-method\n" }
        }));
        let text = out["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["count"], 0);
    }

    #[test]
    fn type_of_tool_reports_type() {
        let out = tools_call(&ctx(), &json!({
            "name": "type_of",
            "arguments": { "source": "n = 42\n", "line": 1, "column": 5 }
        }));
        assert_eq!(out["isError"], false);
        let text = out["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["type"], "42");
        assert_eq!(parsed["node"], "IntegerLit");
    }

    #[test]
    fn explain_tool_lists_all_rules_with_no_arg() {
        let out = tools_call(&ctx(), &json!({ "name": "explain", "arguments": {} }));
        assert_eq!(out["isError"], false);
        let parsed: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(parsed["count"].as_u64().unwrap() > 5);
        let ids: Vec<&str> =
            parsed["rules"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert!(ids.contains(&"call.undefined-method"));
    }

    #[test]
    fn explain_tool_returns_full_metadata_for_a_rule() {
        // A legacy alias resolves to the canonical rule with full fields.
        let out = tools_call(&ctx(), &json!({
            "name": "explain", "arguments": { "rule": "undefined-method" }
        }));
        assert_eq!(out["isError"], false);
        let parsed: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["count"], 1);
        let r = &parsed["rules"][0];
        assert_eq!(r["id"], "call.undefined-method");
        assert!(r["fires_when"].is_array());
        assert!(r["documentation_url"].as_str().unwrap().contains("call-undefined-method"));
    }

    #[test]
    fn explain_tool_unknown_rule_is_an_error() {
        let out = tools_call(&ctx(), &json!({
            "name": "explain", "arguments": { "rule": "no-such-rule" }
        }));
        assert_eq!(out["isError"], true);
    }

    #[test]
    fn outline_tool_returns_nested_structure() {
        let src = "class Foo\n  def bar\n  end\nend\nmodule M\nend\n";
        let out = tools_call(&ctx(), &json!({ "name": "outline", "arguments": { "source": src } }));
        assert_eq!(out["isError"], false);
        let parsed: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["count"], 2);
        let foo = parsed["outline"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "Foo")
            .unwrap();
        assert_eq!(foo["kind"], "class");
        assert_eq!(foo["startLine"], 1);
        assert_eq!(foo["children"][0]["name"], "bar");
        assert_eq!(foo["children"][0]["kind"], "method");
    }

    #[test]
    fn unknown_tool_is_an_error_result() {
        let out = tools_call(&ctx(), &json!({ "name": "nope", "arguments": {} }));
        assert_eq!(out["isError"], true);
        assert!(out["content"][0]["text"].as_str().unwrap().contains("unknown tool"));
    }

    #[test]
    fn check_tool_missing_source_is_an_error() {
        let out = tools_call(&ctx(), &json!({ "name": "check", "arguments": {} }));
        assert_eq!(out["isError"], true);
    }

    #[test]
    fn dispatch_unknown_method_is_jsonrpc_error() {
        let e = dispatch(&ctx(), "frobnicate", &Value::Null).unwrap_err();
        assert_eq!(e.0, -32601);
    }

    #[test]
    fn coverage_tool_reports_the_precision_summary() {
        // A file whose 4 expressions split 3 constant / 1 dynamic_top (the same
        // shape as harness fixture 01).
        let dir = std::env::temp_dir().join(format!("rigor-mcp-cov-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.rb");
        std::fs::write(&file, "s = \"Hello\"\ns.lenght\n").unwrap();

        let out = tools_call(
            &ctx(),
            &json!({ "name": "coverage", "arguments": { "paths": [file.to_str().unwrap()] } }),
        );
        assert_eq!(out["isError"], false);
        let text = out["content"][0]["text"].as_str().unwrap();
        let report: Value = serde_json::from_str(text).unwrap();
        assert_eq!(report["summary"]["expressions_typed"], 4);
        assert_eq!(report["by_tier"]["constant"]["count"], 3);
        assert_eq!(report["by_tier"]["dynamic_top"]["count"], 1);
        // Byte-identity with the CLI `--format=json` path: the tool IS the CLI
        // renderer over the same scan.
        let cli = crate::coverage::mcp_coverage_json(
            &[file.to_str().unwrap().to_string()],
            None,
        )
        .unwrap();
        assert_eq!(text, cli);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn coverage_tool_bad_path_is_an_error() {
        let out = tools_call(
            &ctx(),
            &json!({ "name": "coverage", "arguments": { "paths": ["/nonexistent/xyz.rb"] } }),
        );
        assert_eq!(out["isError"], true);
        assert!(out["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("/nonexistent/xyz.rb:1:1: error: no such file or directory"));
    }
}
