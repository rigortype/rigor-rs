//! `rigor diff <baseline.json> [paths...]` — a faithful port of the reference's
//! `DiffCommand` (`lib/rigor/cli/diff_command.rb`).
//!
//! Compares the current `rigor check` diagnostics against a saved baseline JSON
//! (the output of a previous `rigor check --format=json` run) and prints the
//! delta:
//!
//! - **new** — diagnostics in the current run not in the baseline (typically a
//!   regression introduced in this PR).
//! - **fixed** — diagnostics in the baseline that no longer appear (progress).
//!
//! Matching identity is the tuple `(path, line, column, rule, source_family,
//! message)`; an edit that moves a diagnostic to a new line surfaces as one
//! fixed + one new pair. Exit code is `1` when any new diagnostic appears, `0`
//! otherwise — so a PR that adds errors fails CI while legacy errors recorded in
//! the baseline do not.
//!
//! This is a lighter-weight sibling of the ADR-22 baseline system: `diff` needs
//! no `.rigor-baseline.yml` bookkeeping — just two JSON snapshots — and is the
//! natural fit for a "compare against `main`'s output" CI gate.
//!
//! The current run is analyzed in the Ruby-free SOUND SUBSET (no sidecar folder):
//! per ADR-0037 the diagnostic set is identical full-vs-subset on every measured
//! corpus (folds fire only on rare pinned literals), so `diff` stays a
//! deterministic, dependency-free delta tool rather than engaging the sidecar /
//! exit-69 machinery that a default `check` would.

use std::path::Path;
use std::process::ExitCode;

use rigor_rules::{catalog, Diagnostic};
use serde_json::{json, Value};

use crate::optparse::{ArgStyle, Item, OptParser, Switch, ValueKind};

const USAGE: &str = "Usage: rigor diff [options] <rigor-check.json> [paths...]";

/// `parse_options`' table, `opts.on` order (issue #155): `--format` is a
/// `%w[text json]` list — prefix completion (`--format=j` → json) and a
/// non-member is `invalid argument:`. `--current`/`--config` are raw paths.
const DIFF_SWITCHES: &[Switch] = &[
    Switch::new(
        "format",
        &[("format", false)],
        ArgStyle::Required,
        ValueKind::Exact(&["text", "json"]),
        "--format",
        "=FORMAT",
        &["Output format (text | json). Default: text."],
    ),
    Switch::new(
        "current",
        &[("current", false)],
        ArgStyle::Required,
        ValueKind::Raw,
        "--current",
        "=PATH",
        &["Compare to the saved current JSON instead of running `rigor check`."],
    ),
    Switch::new(
        "config",
        &[("config", false)],
        ArgStyle::Required,
        ValueKind::Raw,
        "--config",
        "=PATH",
        &["Path to .rigor.yml. Forwarded to the implicit `rigor check` run."],
    ),
];
const DIFF_PARSER: OptParser = OptParser::new(USAGE, DIFF_SWITCHES);

/// The identity fields (reference `KEY_FIELDS`). Two diagnostics are "the same"
/// iff these six field values match.
const KEY_FIELDS: [&str; 6] =
    ["path", "line", "column", "rule", "source_family", "message"];

/// `rigor diff [--format text|json] [--current PATH] [--config PATH]
/// <baseline.json> [paths...]`.
pub fn cmd_diff(args: &[String]) -> ExitCode {
    let items = match DIFF_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    // `Choice` delivers the canonical entry — only `"text"` / `"json"` reach
    // the fold.
    let mut format = String::from("text");
    let mut current_path: Option<String> = None;
    let mut explicit_config: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    for item in items {
        match item {
            Item::Positional(p) => positionals.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "format" => format = value.unwrap().as_str().to_string(),
                "current" => current_path = Some(value.unwrap().as_str().to_string()),
                "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                _ => unreachable!("the switch table is closed"),
            },
        }
    }

    // `@argv.shift` — the first positional is the baseline path; the rest are
    // the check roots.
    let Some((baseline_path, paths)) = positionals.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(64);
    };
    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();

    let baseline = load_diagnostics(baseline_path);
    let current = match current_path {
        Some(p) => load_diagnostics(&p),
        None => match run_current(explicit_config.as_deref(), &path_refs) {
            Ok(c) => Some(c),
            Err(code) => return code,
        },
    };
    // Reference `DiffCommand#run` loads the baseline, then still runs the
    // implicit check for the current diagnostics before rejecting a missing /
    // invalid baseline.
    let (Some(baseline), Some(current)) = (baseline, current) else {
        return ExitCode::from(64);
    };

    let diff = compute_diff(&baseline, &current);
    match format.as_str() {
        "json" => write_diff_json(&diff, baseline_path, baseline.len(), current.len()),
        _ => write_diff_text(&diff, baseline_path, baseline.len(), current.len()),
    }

    if diff.new.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// The delta: diagnostics gained (`new`) and resolved (`fixed`), each a full JSON
/// diagnostic object (so `--format json` echoes every field, not just identity).
struct Diff {
    new: Vec<Value>,
    fixed: Vec<Value>,
}

/// Load a diagnostics array from a JSON file. Accepts both shapes a `rigor check
/// --format json` run can produce across tools: a bare array (rigor-rs) or an
/// object carrying a `"diagnostics"` array (the reference). Returns `None` (after
/// a stderr message) on a missing file or invalid JSON — the caller exits 64.
fn load_diagnostics(path: &str) -> Option<Vec<Value>> {
    if !Path::new(path).is_file() {
        eprintln!("Baseline file not found: {path}");
        return None;
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("Cannot read {path}: {e}");
            return None;
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Some(
            map.get("diagnostics")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        ),
        Ok(Value::Array(arr)) => Some(arr),
        Ok(_) => Some(Vec::new()),
        Err(e) => {
            eprintln!("Invalid JSON in {path}: {e}");
            None
        }
    }
}

/// Run `rigor check` over the paths (or the config `paths:` when none given) and
/// return the diagnostics as JSON objects field-identical to `check --format
/// json`, so a rigor-rs-produced baseline matches by identity. A config the
/// reference dies on propagates the same `rigor:` line + exit status.
fn run_current(
    explicit_config: Option<&str>,
    paths: &[&str],
) -> Result<Vec<Value>, ExitCode> {
    let cfg = match crate::Config::load(explicit_config.map(Path::new)) {
        Ok(c) => c,
        Err(f) => return Err(f.report()),
    };

    let config_path_strings: Vec<String>;
    let config_paths: Vec<&str>;
    let roots: &[&str] = if paths.is_empty() {
        // `runner.run(configuration.paths)` — declared `paths:` are
        // absolutized upstream, and the exclusion match runs on that
        // spelling.
        config_path_strings = crate::effective_config_paths(&cfg);
        config_paths = config_path_strings.iter().map(String::as_str).collect();
        &config_paths
    } else {
        paths
    };

    // Same exclusion-aware expansion `check` runs (`runner.run` →
    // `expand_paths` → `reject_excluded` upstream): directory entries past
    // `BUILTIN_EXCLUDES + exclude:`, explicit `.rb` roots verbatim.
    let (expanded_owned, _path_errors) =
        crate::expand_check_paths_excluding(roots, &crate::exclude_set(&cfg));
    let expanded: Vec<&str> = expanded_owned.iter().map(String::as_str).collect();
    // Sound subset (folder = None): diagnostic-identical to full fidelity per
    // ADR-0037, and keeps `diff` Ruby-free / hard-error-free.
    let (findings, _io, _rbs) = crate::analyze_files(
        &expanded,
        // `None` on the `paths:` fallback — same no-widening rule as
        // `check` (`paths == configuration.paths` upstream).
        if paths.is_empty() { None } else { Some(paths) },
        &cfg,
        "diff",
        None,
        &cfg.bleeding_edge_selector(),
        crate::reference_has_ruby_files(&cfg, paths),
    );

    Ok(findings
        .iter()
        .map(|f| diagnostic_value(&f.path, (f.line, f.column), &f.diag))
        .collect())
}

/// Build one diagnostic JSON object with the same fields (and omit-when-none
/// rules) as `crate::print_json`, so identity + full-object echo are stable
/// against a rigor-rs `check --format json` baseline. `(line, column)` rides
/// the findings row — resolved once at production, not re-walked here.
fn diagnostic_value(path: &str, (line, col): (usize, usize), diag: &Diagnostic) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("path".into(), json!(path));
    map.insert("line".into(), json!(line));
    map.insert("column".into(), json!(col));
    map.insert("severity".into(), json!(diag.severity.as_str()));
    // `json!(None::<&str>)` is `null` — the same shape `check --format json`
    // gives a ruleless diagnostic, so a `rigor diff` against a reference
    // `--format json` baseline compares like against like.
    map.insert("rule".into(), json!(diag.qualified_rule()));
    map.insert("source_family".into(), json!(diag.source_family));
    map.insert("message".into(), json!(diag.message));
    if let Some(rt) = &diag.receiver_type {
        map.insert("receiver_type".into(), json!(rt));
    }
    if let Some(mn) = &diag.method_name {
        map.insert("method_name".into(), json!(mn));
    }
    if let Some(entry) = catalog(diag.rule_id) {
        map.insert("evidence_tier".into(), json!(entry.evidence_tier));
        map.insert("documentation_url".into(), json!(entry.documentation_url));
    }
    Value::Object(map)
}

fn compute_diff(baseline: &[Value], current: &[Value]) -> Diff {
    let baseline_keys: std::collections::HashSet<_> =
        baseline.iter().map(identity_for).collect();
    let current_keys: std::collections::HashSet<_> =
        current.iter().map(identity_for).collect();

    let new = current
        .iter()
        .filter(|d| !baseline_keys.contains(&identity_for(d)))
        .cloned()
        .collect();
    let fixed = baseline
        .iter()
        .filter(|d| !current_keys.contains(&identity_for(d)))
        .cloned()
        .collect();
    Diff { new, fixed }
}

/// The identity tuple for a diagnostic — the six [`KEY_FIELDS`], each rendered to
/// its canonical JSON text (an absent field ⇒ `null`), so numbers and strings
/// compare by value regardless of source shape.
fn identity_for(diagnostic: &Value) -> Vec<String> {
    KEY_FIELDS
        .iter()
        .map(|k| diagnostic.get(*k).unwrap_or(&Value::Null).to_string())
        .collect()
}

fn write_diff_text(diff: &Diff, baseline_path: &str, baseline_count: usize, current_count: usize) {
    println!(
        "# diff against {baseline_path} ({baseline_count} baseline / {current_count} current)"
    );
    for d in &diff.new {
        println!("+ NEW   {}", render_diagnostic(d));
    }
    for d in &diff.fixed {
        println!("- FIXED {}", render_diagnostic(d));
    }
    println!();
    println!("{} new, {} fixed", diff.new.len(), diff.fixed.len());
}

fn write_diff_json(diff: &Diff, baseline_path: &str, baseline_count: usize, current_count: usize) {
    let payload = json!({
        "baseline": baseline_path,
        "baseline_count": baseline_count,
        "current_count": current_count,
        "new": diff.new,
        "fixed": diff.fixed,
    });
    // serde_json (no `preserve_order` feature) sorts object keys alphabetically,
    // so both the top-level keys and each echoed diagnostic's keys differ in ORDER
    // from the reference's insertion order (`new`/`fixed`; `path`/`line`/…). The
    // delta is machine-readable and JSON key order is not significant, so this is
    // left as-is rather than flipping the crate-wide `preserve_order` feature
    // (which would perturb the `explain`/`sarif` JSON) or hand-building the tree.
    println!(
        "{}",
        crate::json_document::stamp_pretty(&serde_json::to_string_pretty(&payload).unwrap(), None)
    );
}

/// `path:line:column [qualified_rule] message` (reference `render_diagnostic`).
fn render_diagnostic(d: &Value) -> String {
    let rule = qualified_rule_for(d);
    format!(
        "{}:{}:{} [{}] {}",
        plain(d.get("path")),
        plain(d.get("line")),
        plain(d.get("column")),
        rule,
        plain(d.get("message")),
    )
}

/// The rule id qualified by its `source_family` (reference `qualified_rule_for`):
/// a `builtin` / empty / absent family renders the bare rule, else `family.rule`.
fn qualified_rule_for(d: &Value) -> String {
    let rule = plain(d.get("rule"));
    let family = plain(d.get("source_family"));
    if family.is_empty() || family == "builtin" {
        rule
    } else {
        format!("{family}.{rule}")
    }
}

/// A JSON scalar as plain text: a string unquoted, a number as its digits, and
/// null / absent as the empty string.
fn plain(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(path: &str, line: i64, rule: &str, msg: &str) -> Value {
        json!({
            "path": path, "line": line, "column": 1,
            "severity": "error", "rule": rule,
            "source_family": "builtin", "message": msg,
        })
    }

    #[test]
    fn new_and_fixed_partition() {
        let baseline = vec![
            diag("a.rb", 1, "call.undefined-method", "old"),
            diag("b.rb", 2, "call.wrong-arity", "kept"),
        ];
        let current = vec![
            diag("b.rb", 2, "call.wrong-arity", "kept"),
            diag("c.rb", 3, "call.undefined-method", "fresh"),
        ];
        let diff = compute_diff(&baseline, &current);
        assert_eq!(diff.new.len(), 1);
        assert_eq!(plain(diff.new[0].get("path")), "c.rb");
        assert_eq!(diff.fixed.len(), 1);
        assert_eq!(plain(diff.fixed[0].get("path")), "a.rb");
    }

    #[test]
    fn identical_runs_have_no_delta() {
        let d = vec![diag("a.rb", 1, "call.undefined-method", "x")];
        let diff = compute_diff(&d, &d);
        assert!(diff.new.is_empty());
        assert!(diff.fixed.is_empty());
    }

    #[test]
    fn moved_line_is_one_fixed_and_one_new() {
        // Same diagnostic at a different line ⇒ fixed(old) + new(current).
        let baseline = vec![diag("a.rb", 1, "call.undefined-method", "x")];
        let current = vec![diag("a.rb", 5, "call.undefined-method", "x")];
        let diff = compute_diff(&baseline, &current);
        assert_eq!(diff.new.len(), 1);
        assert_eq!(diff.fixed.len(), 1);
    }

    #[test]
    fn qualified_rule_respects_family() {
        assert_eq!(qualified_rule_for(&diag("a", 1, "call.x", "m")), "call.x");
        let plugin = json!({"rule": "custom", "source_family": "rails"});
        assert_eq!(qualified_rule_for(&plugin), "rails.custom");
        let empty = json!({"rule": "call.x", "source_family": ""});
        assert_eq!(qualified_rule_for(&empty), "call.x");
    }

    #[test]
    fn load_diagnostics_accepts_bare_array_and_object() {
        let dir = std::env::temp_dir().join(format!("rigor_diff_load_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let arr = dir.join("arr.json");
        std::fs::write(&arr, r#"[{"path":"a.rb","line":1}]"#).unwrap();
        assert_eq!(load_diagnostics(arr.to_str().unwrap()).unwrap().len(), 1);

        let obj = dir.join("obj.json");
        std::fs::write(&obj, r#"{"diagnostics":[{"path":"a.rb"},{"path":"b.rb"}]}"#).unwrap();
        assert_eq!(load_diagnostics(obj.to_str().unwrap()).unwrap().len(), 2);

        // Missing file ⇒ None.
        assert!(load_diagnostics(dir.join("nope.json").to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
