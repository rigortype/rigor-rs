//! CLI (ADR-0015): present the reference's full command surface; commands not
//! yet implemented in this phase report a clear message with a distinct exit
//! code, never a cryptic "unknown command".
//!
//! The tracer-bullet slice wires `rigor check <file...>` end to end: read ->
//! parse (ADR-0003) -> lower (ADR-0012) -> run rules (ADR-0005/0030) -> print.
//!
//! Per-file panic isolation (ADR-0016): each file's parse+lower+analyze is
//! wrapped in `std::panic::catch_unwind`. A panic skips the file but emits a
//! synthetic `internal-error` diagnostic for it and continues — the run never
//! aborts due to one file's bug or malformed input.
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process::ExitCode;

use rayon::prelude::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower_with_key, parse_bounded, FileKey};
use rigor_rules::{analyze_with_source_and_folder, catalog, Diagnostic, Severity};
use rigor_types::Interner;

mod cli_text;
use cli_text::{CliText, PathSink, PathText, RawText};
mod config;
use config::Config;
mod annotate;
mod coverage;
mod bundler;
mod bleeding_edge;
mod config_audit;
mod conformance_gate;
mod diff;
mod triage;
mod type_display;
mod ci_detector;
mod diagnostic_formats;
use diagnostic_formats::Rendered;
mod baseline;
mod psych_doc;
use baseline::{Baseline, Bucket, DriftStatus, MatchMode, DEFAULT_BASELINE_PATH};
mod optparse;
use optparse::{Item, Value};
mod docs;
mod doctor;
mod effects;
mod explain;
mod init;
mod json_document;
mod lsp;
mod mcp;
mod outline;
mod plugins_cmd;
mod pre_eval;
mod rbs_collection;
mod ruby_mode;
mod severity;
mod sidecar;
mod sig_gen;
mod threads;
mod type_of;

/// The reference's full subcommand surface (ADR-0015).
const COMMANDS: &[&str] = &[
    "check", "annotate", "type-of", "trace", "type-scan", "explain", "diff",
    "sig-gen", "baseline", "triage", "coverage", "plugins", "plugin", "lsp",
    "mcp", "skill", "docs", "init", "doctor", "version", "show-bleedingedge",
    "effects", "unused", "describe", "playground", "upgrade", "lens",
];

/// The reference's `Catalogue.help_text` (v0.4.7 `lib/rigor/cli/catalogue.rb`), verbatim — the
/// text `rigor`, `rigor help`, `rigor -h` and `rigor --help` print to stdout
/// and the tail of the `Unknown command:` stderr surface.
const TOP_HELP: &str = "\
Usage: rigor <command> [options]

Commands:
  check              Analyze Ruby source files
  init               Create a starter .rigor.yml
  annotate           Print FILE with each line's last-expression type
  type-of            Print inferred types at FILE:LINE[:COL] positions
  lens               Map a file's declarations with their types and provenance (experimental)
  trace              Replay how the engine typed FILE as a terminal animation
  type-scan          Report Scope#type_of coverage across PATHs
  effects            Report each method's effect labels, and the committed effect snapshot (effects update/check/diff/explain)
  explain            Print the description of one or all CheckRules
  diff               Compare current diagnostics to a saved `rigor check --format=json` result
  baseline           Manage the baseline file (baseline generate/regenerate/dump/drift/prune)
  sig-gen            Emit RBS skeletons inferred from .rb sources
  lsp                Run the Rigor Language Server (LSP) over stdio
  mcp                Run the Rigor MCP server over stdio
  triage             Summarise diagnostics: distribution, hotspots, hints
  coverage           Report type-precision coverage (precise vs Dynamic ratio)
  unused             Report unreferenced classes, modules and constants as removal candidates
  plugins            Report activation status of every configured plugin
  plugin             Browse bundled plugin source as worked examples (plugin <name>, plugin --list)
  playground         Start the browser playground (requires rigor-playground gem)
  describe           Recommend the next skill for this project (alias for `skill describe`)
  skill              Recommend the next skill + list/print bundled Agent Skills (skill describe, skill <name>)
  docs               Print the bundled docs offline (docs <name>, docs --list)
  show-bleedingedge  Show the bleeding-edge overlay + what your config adopts
  doctor             Classify setup problems vs clean run with routed next actions
  upgrade            Migration command skeleton (queued)
  help               Print this help, or a command's help (help <command>, help --format=json)
  version            Print the Rigor version

Run `rigor help <command>` (or `rigor <command> --help`) for a command's options.
Run `rigor describe` for the next step on this project, or `rigor help --format=json` for the full surface.
";

fn main() -> ExitCode {
    // rigor-rs#431 (ADR-0045): the command thread reserves its stack before
    // the rayon pool, so a host that caps total reservations cannot leave
    // the command on a smaller stack than master's 8 MiB main thread.
    threads::run_command_thread(run_command_with_pool)
}

/// The reference's `EXIT_INTERNAL_ERROR` (`rigor/cli.rb`, #609): a run
/// rigor could not start or finish. Distinct from 1 (findings) and 64
/// (usage), so a CI step can tell "rigor could not start" from "rigor
/// found findings" (rigor-rs#678).
const EXIT_INTERNAL_ERROR: u8 = 70;

/// The command thread's entry: claim the analysis stack, then the pool.
fn run_command_with_pool() -> ExitCode {
    let args: Vec<CliText> = optparse::argv_text().into_iter().skip(1).collect();
    if needs_analysis_pool(&args) {
        if !threads::configure_global_pool() {
            return ExitCode::from(EXIT_INTERNAL_ERROR);
        }
    } else {
        threads::disable_global_pool();
    }
    dispatch(&args)
}

/// `true` when the command may run analysis and so needs the rayon pool
/// built first. The help and version surfaces print static text and never
/// touch rayon, so they skip the pool build: on a host too starved to
/// spawn even one 2 MiB worker they still answer instead of exiting 70
/// (rigor-rs#678). The skip is fail-closed — [`threads::disable_global_pool`]
/// poisons the one-shot registry, so a skipped path that reached rayon
/// would panic rather than build rayon's default pool on std's small
/// worker stacks (2 MiB, or `RUST_MIN_STACK`), the #412 regression. Every
/// other command keeps the pool-first ordering. `help <cmd>` re-dispatches
/// `<cmd> --help`, which returns from the command's option parser before
/// any rayon call (`tests/static_commands_no_pool.rs` pins this for every
/// catalogue command).
fn needs_analysis_pool(args: &[CliText]) -> bool {
    !matches!(
        args.first().map(CliText::as_str),
        None | Some("-h" | "--help" | "help" | "version" | "--version" | "-v" | "-V" | "upgrade")
    )
}

/// `CLI#run` + `CLI#dispatch` over the full argv (`help <command>` re-enters
/// with `[command, "--help"]`). `check`, `help`, and the unknown-command path
/// keep the byte-preserving argv; the other subcommands still consume lossy
/// `String` argv (recorded as out of scope for #1453).
fn dispatch(args: &[CliText]) -> ExitCode {
    let lossy: Vec<String> = args.iter().map(|a| a.as_str().to_string()).collect();
    match args.first().map(CliText::as_str) {
        // `CLI#run`: no command, `help`, `-h`, `--help` → the command list on
        // STDOUT, exit 0.
        None | Some("-h" | "--help") => {
            print!("{TOP_HELP}");
            ExitCode::SUCCESS
        }
        Some("help") => cmd_help(&args[1..]),
        // `version` / `-v` / `--version` — print `rigor <version>` and exit 0
        // (`rigor #{Rigor::VERSION}` upstream); `-h`/`--help` anywhere after
        // it prints `Usage: rigor version` instead (v0.4.7 `run_version`).
        // `-V` is the conventional Rust short flag; accepted alongside the
        // reference's `-v`.
        Some("version" | "--version" | "-v" | "-V") => {
            if lossy[1..].iter().any(|a| a == "-h" || a == "--help") {
                println!("Usage: rigor version");
            } else {
                println!("rigor {}", env!("CARGO_PKG_VERSION"));
            }
            ExitCode::SUCCESS
        }
        Some("check") => cmd_check(&args[1..]),
        Some("baseline") => cmd_baseline(&lossy[1..]),
        Some("type-of") => type_of::cmd_type_of(&lossy[1..]),
        Some("diff") => diff::cmd_diff(&lossy[1..]),
        Some("triage") => triage::cmd_triage(&lossy[1..]),
        Some("annotate") => annotate::cmd_annotate(&lossy[1..]),
        Some("sig-gen") => sig_gen::cmd_sig_gen(&lossy[1..]),
        Some("explain") => explain::cmd_explain(&lossy[1..]),
        Some("init") => init::cmd_init(&lossy[1..]),
        Some("doctor") => doctor::cmd_doctor(&lossy[1..]),
        Some("show-bleedingedge") => bleeding_edge::cmd_show_bleedingedge(&lossy[1..]),
        Some("plugins") => plugins_cmd::cmd_plugins(&lossy[1..]),
        Some("docs") => docs::cmd_docs(&lossy[1..]),
        Some("lsp") => lsp::cmd_lsp(&lossy[1..]),
        Some("mcp") => mcp::cmd_mcp(&lossy[1..]),
        Some("coverage") => coverage::cmd_coverage(&lossy[1..]),
        // ADR-0043 slice 2 — the effect-summary REPORT. Observational: it
        // shares no state with `check` and consults no inference.
        Some("effects") => effects::cmd_effects(&lossy[1..]),
        // Commands upstream owns an OptionParser table for but the port does
        // not implement: parse argv against the reference's table first — an
        // unknown flag is `invalid option:` + 64 and `--help` prints the
        // reference surface — before the deferred stub reports itself.
        Some("trace") => cmd_deferred("trace", &TRACE_PARSER, &lossy[1..]),
        Some("type-scan") => cmd_deferred("type-scan", &TYPE_SCAN_PARSER, &lossy[1..]),
        Some("unused") => cmd_unused(&lossy[1..]),
        Some("lens") => cmd_lens_deferred(&lossy[1..]),
        // `run_upgrade`: ignores argv entirely — prints the queued notice and
        // exits 0 upstream.
        Some("upgrade") => {
            // v0.4.7 `UpgradeCommand::USAGE` on `-h`/`--help` anywhere.
            if lossy[1..].iter().any(|a| a == "-h" || a == "--help") {
                println!("Usage: rigor upgrade [options]");
                return ExitCode::SUCCESS;
            }
            println!("rigor upgrade: No migration target available yet (ADR-50 WD7, queued).");
            println!("Current version: {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        // `run_playground`: the separate `rigor-playground` gem can never load
        // for a standalone binary — the reference's LoadError surface.
        Some("playground") => {
            eprintln!("rigor playground requires the rigor-playground gem.");
            eprintln!("Install it with: gem install rigor-playground");
            ExitCode::from(64)
        }
        // Manual-dispatch commands (no OptionParser upstream): reproduce the
        // reference's grammar-level errors — an unrecognised argv.first is a
        // subcommand / doc-name error, never a deferred stub and never a path.
        Some("plugin") => cmd_plugin_deferred(&lossy[1..]),
        Some("skill") => cmd_skill_deferred(&lossy[1..]),
        Some("describe") => cmd_describe_deferred(&lossy[1..]),
        Some(cmd) if COMMANDS.contains(&cmd) => {
            eprintln!("rigor-rs: `{cmd}` is recognized but not yet implemented in this phase");
            ExitCode::from(2)
        }
        // `CLI#dispatch`'s unknown-command path: the message and the full help
        // text on STDERR, exit 64 (`EXIT_USAGE`). The command token is echoed
        // as raw argv bytes (upstream #3483: `argv_text` keeps a non-UTF-8
        // command as binary; `"Unknown command: #{command}"` interpolates it
        // verbatim). DidYouMean runs over the lossy view, which gives the same
        // match for the measured raw-byte rows (`chec\xff` → `check`).
        Some(other) => {
            let other_cli = args.first().expect("matched Some");
            let mut out = RawText::from_str("Unknown command: ");
            out.push_cli(other_cli);
            out.push_str("\n");
            // v0.4.7 (#2512): the nearest catalogue name, when there is one.
            if let Some(nearest) = optparse::spell_checker_correct(CATALOGUE_NAMES, other).first() {
                out.push_str(&format!("Did you mean `rigor {nearest}`?\n"));
            }
            out.push_str(TOP_HELP);
            out.write_stderr();
            ExitCode::from(64)
        }
    }
}

/// `Catalogue.names` — every dispatched command in `rigor help` order
/// (`SUMMARIES.keys - BUILTINS + BUILTINS`), the `Did you mean` dictionary.
const CATALOGUE_NAMES: &[&str] = &[
    "check", "init", "annotate", "type-of", "lens", "trace", "type-scan", "effects", "explain",
    "diff", "baseline", "sig-gen", "lsp", "mcp", "triage", "coverage", "unused", "plugins",
    "plugin", "playground", "describe", "skill", "docs", "show-bleedingedge", "doctor",
    "upgrade", "help", "version",
];

const HELP_PARSER: optparse::OptParser = optparse::OptParser::new(
    "Usage: rigor help [--format=text|json] [<command>]",
    &[optparse::Switch::new(
        "format",
        &[("format", false)],
        optparse::ArgStyle::Required,
        optparse::ValueKind::Exact(&["text", "json"]),
        "--format",
        "=FORMAT",
        &["Output format: text (default) or json"],
    )],
);

/// v0.4.7 `CLI#run_help`: `rigor help [--format=text|json] [<command>]`.
/// `-h`/`--help` anywhere prints the command list; the options parse with
/// `order!` (the asked-about command's flags are never parsed here);
/// `help <command>` behaves as `rigor <command> --help`; a second word, or an
/// unknown command, is a usage error (exit 64).
fn cmd_help(args: &[CliText]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{TOP_HELP}");
        return ExitCode::SUCCESS;
    }
    let items = match HELP_PARSER.parse_order_cli(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut json = false;
    let mut topics: Vec<&CliText> = Vec::new();
    for item in &items {
        match item {
            Item::Opt { key: "format", value: Some(v), .. } => json = v.as_str() == "json",
            Item::Positional(p) => topics.push(p),
            _ => {}
        }
    }
    if json {
        if !topics.is_empty() {
            eprintln!("rigor help --format=json takes no command; it prints every command");
            return ExitCode::from(64);
        }
        // The `Catalogue.document` is built by reading every command's
        // OptionParser; the port does not carry it.
        eprintln!("rigor: help --format=json is not supported by rigor-rs");
        return ExitCode::from(64);
    }
    let Some((&topic, rest)) = topics.split_first() else {
        print!("{TOP_HELP}");
        return ExitCode::SUCCESS;
    };
    let extra: Vec<&CliText> = rest.iter().copied().filter(|w| !w.starts_with('-')).collect();
    if !extra.is_empty() {
        let mut out = RawText::from_str("rigor help takes one command, got: ");
        out.push_cli(topic);
        for w in extra {
            out.push_str(" ");
            out.push_cli(w);
        }
        out.push_str("\n");
        out.write_stderr();
        return ExitCode::from(64);
    }
    match topic.as_str() {
        "help" => {
            print!("{}", HELP_PARSER.help());
            ExitCode::SUCCESS
        }
        "version" => {
            println!("Usage: rigor version");
            ExitCode::SUCCESS
        }
        t if CATALOGUE_NAMES.contains(&t) => {
            let argv = vec![CliText::from_str(t), CliText::from_str("--help")];
            dispatch(&argv)
        }
        _ => {
            let mut out = RawText::from_str("Unknown command: ");
            out.push_cli(topic);
            out.push_str("\n");
            out.push_str(TOP_HELP);
            out.write_stderr();
            ExitCode::from(64)
        }
    }
}

/// `rigor check [--format text|json] <path...>` — analyze each file or directory
/// (a directory expands to its `**/*.rb`, ADR-0040) and print
/// its diagnostics. Exit 1 if any ERROR-severity diagnostic is found (a
/// warning-only run exits 0, ADR-0040), 64 on a usage error (ADR-0030 exit codes).
/// The `check` switch table — `parse_check_options`' `opts.on` calls in
/// declaration order (reference `cli/check_command.rb`), which feeds
/// abbreviation resolution, `Did you mean?` and `--help`. `--ruby`/`--no-ruby`
/// are rigor-rs-only (ADR-0036): registered last and `hidden` so upstream
/// help/completion/candidate output stays byte-identical while they keep
/// parsing (`--ruby=MODE` and `--ruby MODE`).
const CHECK_SWITCHES: &[optparse::Switch] = &[
    optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
    optparse::Switch::new("format", &[("format", false)], optparse::ArgStyle::Required, optparse::ValueKind::Exact(&["text", "json", "sarif", "github", "gitlab", "checkstyle", "junit", "teamcity"]), "--format", "=FORMAT", &["Output format: text, json, sarif, github, gitlab, checkstyle, junit, teamcity"]),
    optparse::Switch::new("explain", &[("explain", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--explain", "", &["Surface fail-soft fallback events as :info diagnostics"]),
    optparse::Switch::new("cache-stats", &[("cache-stats", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--cache-stats", "", &["Print on-disk cache inventory at end of run"]),
    optparse::Switch::new("coverage", &[("coverage", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--coverage", "", &["Add a type-precision coverage block (an extra precision pass over the analyzed files)"]),
    optparse::Switch::new("clear-cache", &[("clear-cache", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--clear-cache", "", &["Remove the .rigor/cache directory before running"]),
    optparse::Switch::new("no-cache", &[("no-cache", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--no-cache", "", &["Disable the persistent cache for this run (with --incremental: no snapshot is read or written)"]),
    optparse::Switch::new("stats", &[("stats", false), ("no-stats", true)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--[no-]stats", "", &["Print run summary (files, classes, memory, wall time) to stderr (default: on)"]),
    optparse::Switch::new("workers", &[("workers", false)], optparse::ArgStyle::Required, optparse::ValueKind::Int, "--workers", "=N", &["Dispatch per-file analysis across N Ractor workers (default: 0; sequential)"]),
    optparse::Switch::new("tmp-file", &[("tmp-file", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--tmp-file", "=PATH", &["Editor mode: read source bytes from PATH instead of --instead-of (paired)"]),
    optparse::Switch::new("instead-of", &[("instead-of", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--instead-of", "=PATH", &["Editor mode: the logical project path the buffer represents (paired with --tmp-file)"]),
    optparse::Switch::new("baseline", &[("baseline", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--baseline", "=PATH", &["load baseline from PATH (overrides .rigor.yml `baseline:`)"]),
    optparse::Switch::new("no-baseline", &[("no-baseline", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--no-baseline", "", &["ignore any configured baseline for this run"]),
    optparse::Switch::new("baseline-strict", &[("baseline-strict", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--baseline-strict", "", &["fail the run on any baseline drift (CI gate)"]),
    optparse::Switch::new("fail-on", &[("fail-on", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--fail-on", "=SEVERITY", &["exit non-zero on a diagnostic at or above SEVERITY: error (default), warning, or info"]),
    optparse::Switch::new("treat-all-as-inline-rbs", &[("treat-all-as-inline-rbs", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--treat-all-as-inline-rbs", "", &["force-load rigor-rbs-inline with require_magic_comment: false"]),
    optparse::Switch::new("verify-incremental", &[("verify-incremental", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--verify-incremental", "", &["assert incremental analysis matches a full run, then exit"]),
    optparse::Switch::new("verify-incremental-edits", &[("verify-incremental-edits", false)], optparse::ArgStyle::Required, optparse::ValueKind::Int, "--verify-incremental-edits", "=N", &["with --verify-incremental, also replay edits (empty, class/module skeleton, up to 2 one-statement drops) on N files"]),
    optparse::Switch::new("incremental", &[("incremental", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--incremental", "", &["re-analyze only files changed since the last run (cross-process cache)"]),
    optparse::Switch::new("no-ci-detect", &[("no-ci-detect", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--no-ci-detect", "", &["do not auto-emit CI-native output when a CI environment is detected"]),
    optparse::Switch::new("bleeding-edge", &[("bleeding-edge", false)], optparse::ArgStyle::Optional, optparse::ValueKind::Raw, "--bleeding-edge", "=[LIST]", &["adopt the bleeding-edge overlay for this run (all features, or a comma-separated feature-id list)"]),
    optparse::Switch::new("no-bleeding-edge", &[("no-bleeding-edge", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--no-bleeding-edge", "", &["ignore any configured bleeding_edge: selection for this run"]),
    optparse::Switch::new("no-tolerated-effects", &[("no-tolerated-effects", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--no-tolerated-effects", "", &["check effect envelopes as if effects.tolerated: were empty"]),
    // rigor-rs-only (ADR-0036): not in the reference table, so hidden from
    // `--help` / completion / `Did you mean?` — still parseable.
    optparse::Switch::hidden("ruby", &[("ruby", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw),
    optparse::Switch::hidden("no-ruby", &[("no-ruby", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw),
];

const CHECK_PARSER: optparse::OptParser =
    optparse::OptParser::new("Usage: rigor check [options] [paths]", CHECK_SWITCHES);

/// The `rigor: <flag> is not supported by rigor-rs` surface for reference-only
/// flags the port cannot reproduce — `ParseError`-shaped (stderr, exit 64) but
/// the message names the port gap, not a parser failure.
fn check_unsupported(flag: &str) -> ExitCode {
    eprintln!("rigor: {flag} is not supported by rigor-rs");
    ExitCode::from(64)
}

// ---------------------------------------------------------------------------
// Deferred commands (ADR-0015): real commands upstream, unimplemented here.
// Their OptionParser tables still run — parse errors surface identically
// (`invalid option:` + 64, abbreviations, `--`, POSIXLY_CORRECT) and `--help`
// prints the reference's table — before the stub's exit-2 message.
// ---------------------------------------------------------------------------

const TRACE_PARSER: optparse::OptParser = optparse::OptParser::new(
    "Usage: rigor trace [options] FILE",
    &[
        optparse::Switch::new("format", &[("format", false)], optparse::ArgStyle::Required, optparse::ValueKind::Exact(&["text", "json"]), "--format", "=FORMAT", &["Output format: text (animation) or json (raw event stream)"]),
        optparse::Switch::new("delay", &[("delay", false)], optparse::ArgStyle::Required, optparse::ValueKind::Float, "--delay", "=SECONDS", &["Autoplay with SECONDS between frames (default: step on key press)"]),
        optparse::Switch::new("line", &[("line", false)], optparse::ArgStyle::Required, optparse::ValueKind::Int, "--line", "=N", &["Only replay events whose source range starts on line N"]),
        optparse::Switch::new("verbose", &[("verbose", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--verbose", "", &["Include every expression enter/result frame"]),
        optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
    ],
);

const TYPE_SCAN_PARSER: optparse::OptParser = optparse::OptParser::new(
    "Usage: rigor type-scan [options] PATH...",
    &[
        optparse::Switch::new("format", &[("format", false)], optparse::ArgStyle::Required, optparse::ValueKind::Exact(&["text", "json"]), "--format", "=FORMAT", &["Output format: text or json"]),
        optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
        optparse::Switch::new("limit", &[("limit", false)], optparse::ArgStyle::Required, optparse::ValueKind::Int, "--limit", "=N", &["Max example events to print (text only)"]),
        optparse::Switch::new("show-recognized", &[("show-recognized", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--show-recognized", "", &["Include classes with 0 unrecognized in the table"]),
        optparse::Switch::new("threshold", &[("threshold", false)], optparse::ArgStyle::Required, optparse::ValueKind::Float, "--threshold", "=RATIO", &["Exit non-zero when unrecognized/visits > RATIO"]),
    ],
);

const UNUSED_PARSER: optparse::OptParser = optparse::OptParser::new(
    "Usage: rigor unused [options] [paths]",
    &[
        optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
        optparse::Switch::new("format", &[("format", false)], optparse::ArgStyle::Required, optparse::ValueKind::Exact(&["text", "json"]), "--format", "=FORMAT", &["Output format: text (default) or json"]),
        optparse::Switch::new("entry-point", &[("entry-point", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--entry-point", "=GLOB", &["Treat declarations in files matching GLOB as roots (repeatable)"]),
        optparse::Switch::new("limit", &[("limit", false)], optparse::ArgStyle::Required, optparse::ValueKind::Int, "--limit", "=N", &["Print at most N candidates (default: all)"]),
        optparse::Switch::new("incremental", &[("incremental", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--incremental", "", &["(unsupported)"]),
    ],
);

/// Parse `args` against the deferred command's reference table, then report
/// the command as unimplemented. Parse exits (--help, invalid option) are
/// honoured first.
fn cmd_deferred(name: &str, parser: &optparse::OptParser, args: &[String]) -> ExitCode {
    match parser.parse(args).items_or_exit() {
        Ok(_) => {
            eprintln!("rigor-rs: `{name}` is recognized but not yet implemented in this phase");
            ExitCode::from(2)
        }
        Err(code) => code,
    }
}

/// `rigor lens` — deferred, but a well-formed invocation still mirrors the
/// reference's lockfile parses on stderr (the incremental session fingerprint
/// parses twice, the `rbs.coverage` pass once, and the environment build once
/// when the configured paths yield a Ruby file) so malformed-lockfile warning
/// counts stay in step until the command itself lands.
///
/// `LensCommand#parse_options` / `Request.read` failures that the reference
/// raises before any lockfile read (`--config` missing, an unreadable claims
/// request) return that exit instead of warning and then reporting the stub.
fn cmd_lens_deferred(args: &[String]) -> ExitCode {
    if let Some(code) = emit_lens_lockfile_warnings(args) {
        return code;
    }
    eprintln!("rigor-rs: `lens` is recognized but not yet implemented in this phase");
    ExitCode::from(2)
}

const LENS_USAGE: &str =
    "Usage: rigor lens [--format=text|json] [--claims=REQUEST] [--config=PATH] [--workers=N] FILE...";

/// `Some(code)` when the reference exits before a lockfile read. `None` when
/// the stub should continue (warnings, if any, already emitted).
fn emit_lens_lockfile_warnings(args: &[String]) -> Option<ExitCode> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return None;
    }
    let mut config_path: Option<String> = None;
    let mut format = "text";
    let mut workers: Option<i64> = None;
    let mut claims: Option<String> = None;
    let mut positionals = 0usize;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positionals += args.len() - i - 1;
            break;
        }
        if let Some(value) = arg.strip_prefix("--config=") {
            config_path = Some(value.to_string());
        } else if arg == "--config" {
            i += 1;
            let value = args.get(i)?;
            config_path = Some(value.clone());
        } else if let Some(value) = arg.strip_prefix("--format=") {
            if !matches!(value, "text" | "json") {
                return None;
            }
            format = value;
        } else if arg == "--format" {
            i += 1;
            let value = args.get(i)?;
            if !matches!(value.as_str(), "text" | "json") {
                return None;
            }
            format = value;
        } else if let Some(value) = arg.strip_prefix("--workers=") {
            let Ok(n) = value.parse::<i64>() else { return None };
            workers = Some(n);
        } else if arg == "--workers" {
            i += 1;
            let value = args.get(i)?;
            let Ok(n) = value.parse::<i64>() else { return None };
            workers = Some(n);
        } else if let Some(value) = arg.strip_prefix("--claims=") {
            if value.is_empty() {
                return None;
            }
            claims = Some(value.to_string());
        } else if arg == "--claims" {
            i += 1;
            let value = args.get(i)?;
            claims = Some(value.clone());
        } else if arg.starts_with('-') {
            return None;
        } else {
            positionals += 1;
        }
        i += 1;
    }
    // `CLI::Options.config_path`, raised from `parse_options` before the
    // empty-argv check and before `Request.read`.
    if let Some(path) = config_path.as_deref() {
        if let Err(code) = crate::config::checked_config_path(path) {
            return Some(code);
        }
    }
    if positionals == 0 || (claims.is_some() && format != "json") {
        return None;
    }
    // `Lens::Claims::Request.read`'s `SystemCallError` rescue, before
    // `Lens::Run` (and so before the lockfile read).
    if let Some(path) = claims.as_deref() {
        if let Some(message) = claims_request_missing(path) {
            eprintln!("rigor lens: cannot read claims request: {message}");
            eprintln!("{LENS_USAGE}");
            return Some(ExitCode::from(64));
        }
    }
    let Ok(cfg) = Config::load(config_path.as_deref().map(Path::new)) else {
        return None;
    };
    // Two fingerprint parses + the coverage parse, plus the environment parse
    // when the configured paths yield a file (and one per positive worker).
    let mut count = 3 + usize::from(reference_has_ruby_files(&cfg, &[]));
    if workers.is_some_and(|n| n > 0) {
        count += 1;
    }
    for _ in 0..count {
        let _ = crate::bundler::locked_gems(&cfg.bundler, Path::new("."));
    }
    None
}

/// `File.binread` `Errno::ENOENT` as Ruby prints it (`@ rb_sysopen`). Other
/// read failures stay on the stub path — only the missing-file contract is
/// pinned here.
fn claims_request_missing(path: &str) -> Option<String> {
    match std::fs::File::open(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Some(format!("No such file or directory @ rb_sysopen - {path}"))
        }
        _ => None,
    }
}

/// `rigor unused` — deferred, with the reference's one semantic refusal kept:
/// `--incremental` is a usage error upstream even though the command's run
/// body is unported.
fn cmd_unused(args: &[String]) -> ExitCode {
    let items = match UNUSED_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    if items
        .iter()
        .any(|i| matches!(i, Item::Opt { key: "incremental", .. }))
    {
        // `usage_error` in UnusedCommand — verbatim message, exit 64.
        eprintln!(
            "rigor unused does not support --incremental: reachability is only sound over a \
             whole-project run, so an incremental pass would report constants as unused merely \
             because the files that reference them were served from cache. Re-run without \
             --incremental."
        );
        return ExitCode::from(64);
    }
    eprintln!("rigor-rs: `unused` is recognized but not yet implemented in this phase");
    ExitCode::from(2)
}

/// `PluginCommand::USAGE` (v0.4.7, ADR-126 WD4 grammar) — verbatim;
/// `--help`/`help` print it on stdout.
const PLUGIN_USAGE: &str = r#"Usage: rigor plugin [<name>] [--path <name>] [--list] [--root]

Browse the plugins bundled in the rigortype toolchain (worked
examples for authoring your own). For the activation status of
the plugins in your .rigor.yml, use `rigor plugins` (plural).

  rigor plugin                List bundled + example plugins
  rigor plugin <name>         Print <name>'s main lib source, with a header
  rigor plugin --path <name>  Print the absolute directory path of <name>
  rigor plugin --list         List bundled + example plugins
  rigor plugin --root         Print the gem root + key subdirectories

Examples:
  rigor plugin
  rigor plugin rigor-activesupport-core-ext
  rigor plugin --path rigor-activerecord
  rigor plugin --root
"#;

/// `SkillCommand::USAGE` — verbatim; `--help`/`help` print it on stdout.
const SKILL_USAGE: &str = r#"Usage: rigor skill [<name>] [--full <name>] [--path <name>] [--list] [--describe]

With no argument, lists the bundled skills.

  rigor skill                List bundled skills
  rigor skill <name>         Print the SKILL.md body for <name> (with a header)
  rigor skill --full <name>  Print the SKILL.md body AND its references/ inline
                             (the complete, version-current procedure in one call)
  rigor skill --path <name>  Print the absolute path of the SKILL.md file for <name>
  rigor skill --list         List bundled skills (name + absolute path)
  rigor skill --describe     Report project state + recommend the next skill to run
                             (presence-only probe — never runs `rigor check`)
  rigor skill describe --deep
                             Same, but run `rigor check` first and route the
                             recommendation on its result (slow; writes the cache)

Examples:
  rigor skill
  rigor skill rigor-project-init
  rigor skill --full rigor-baseline-reduce
  rigor skill --path rigor-baseline-reduce
  rigor skill --describe        (also: rigor describe)
  rigor skill describe --deep   (also: rigor describe --deep)
"#;

/// `rigor plugin` (v0.4.7 `PluginCommand#run`) — deferred bodies, faithful
/// grammar. `-h`/`--help` anywhere prints USAGE; the pre-ADR-126 verbs
/// (`list`, `path <name>`, `print <name>`, `root`) print a deprecation notice
/// on stderr and then behave as before; otherwise the flags `--path NAME`,
/// `--list`, `--root` parse (a parse error is the message + USAGE, exit 64)
/// and the positional slot is always a plugin name.
fn cmd_plugin_deferred(args: &[String]) -> ExitCode {
    const DEFERRED: &str = "rigor-rs: `plugin` is recognized but not yet implemented in this phase";
    const PLUGIN_PARSER: optparse::OptParser = optparse::OptParser::new(
        "Usage: rigor plugin [<name>] [--path <name>] [--list] [--root]",
        &[
            optparse::Switch::new("path", &[("path", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--path", " NAME", &["Print the absolute directory path of a plugin"]),
            optparse::Switch::new("list", &[("list", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--list", "", &["List bundled + example plugins"]),
            optparse::Switch::new("root", &[("root", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--root", "", &["Print the gem root + key subdirectories"]),
        ],
    );
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{PLUGIN_USAGE}");
        return ExitCode::SUCCESS;
    }
    // `run_path` / `run_print` once the name slot is resolved.
    let named = |verb: &str, name: Option<&str>| -> ExitCode {
        match name {
            None => {
                eprintln!("`{verb}` requires a plugin name");
                eprint!("{PLUGIN_USAGE}");
                ExitCode::from(64)
            }
            Some(name) if plugin_name_known(name) => {
                eprintln!("{DEFERRED}");
                ExitCode::from(2)
            }
            // `name_error` — "Unknown plugin: X" + the list pointer, exit 1.
            Some(name) => {
                eprintln!("Unknown plugin: {name}");
                eprintln!("Run `rigor plugin --list` to see the bundled plugins.");
                ExitCode::from(1)
            }
        }
    };
    let verb = args.first().map(String::as_str);
    if verb == Some("help") {
        print!("{PLUGIN_USAGE}");
        return ExitCode::SUCCESS;
    }
    let items = match PLUGIN_PARSER.parse(args).items_or_exit_usage(PLUGIN_USAGE) {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut path: Option<String> = None;
    let (mut list, mut root) = (false, false);
    let mut names: Vec<String> = Vec::new();
    for item in items {
        match item {
            Item::Positional(p) => names.push(p.as_str().to_string()),
            Item::Opt { key: "path", value, .. } => path = value.map(|v| v.as_str().to_string()),
            Item::Opt { key: "list", .. } => list = true,
            Item::Opt { key: "root", .. } => root = true,
            Item::Opt { .. } => unreachable!("the switch table is closed"),
        }
    }
    if let Some(p) = path {
        return named("path", Some(&p));
    }
    if root || list {
        eprintln!("{DEFERRED}");
        return ExitCode::from(2);
    }
    match names.first() {
        None => {
            eprintln!("{DEFERRED}");
            ExitCode::from(2)
        }
        Some(name) => named("print", Some(name)),
    }
}

/// `PluginCommand#find` over the reference's bundled `plugins/` + `examples/`
/// trees: a name resolves on an exact match or with the conventional `rigor-`
/// prefix dropped from either side. The plugin bodies are deferred; this list
/// exists only so the unknown-plugin error surface matches the reference.
fn plugin_name_known(name: &str) -> bool {
    let stripped = name.strip_prefix("rigor-").unwrap_or(name);
    BUNDLED_PLUGIN_NAMES
        .iter()
        .any(|p| p.strip_prefix("rigor-").unwrap_or(p) == stripped)
}

/// `discover(PLUGINS_ROOT) + discover(EXAMPLES_ROOT)` at the pinned ref —
/// production plugins first, then the tutorial examples.
/// `bundled_name_tables_match_the_pinned_reference` keeps this in sync with
/// the submodule across pin bumps (issue #376).
const BUNDLED_PLUGIN_NAMES: &[&str] = &[
    "rigor-ac-library-rb",
    "rigor-actioncable",
    "rigor-actionmailer",
    "rigor-actionpack",
    "rigor-active-model-serializers",
    "rigor-activejob",
    "rigor-activerecord",
    "rigor-activestorage",
    "rigor-activesupport-core-ext",
    "rigor-alba",
    "rigor-devise",
    "rigor-dry-monads",
    "rigor-dry-schema",
    "rigor-dry-struct",
    "rigor-dry-types",
    "rigor-dry-validation",
    "rigor-ethon",
    "rigor-factorybot",
    "rigor-ffi",
    "rigor-ffi-rzmq",
    "rigor-grape",
    "rigor-graphql",
    "rigor-hanami",
    "rigor-mangrove",
    "rigor-minitest",
    "rigor-pundit",
    "rigor-rails",
    "rigor-rails-i18n",
    "rigor-rails-routes",
    "rigor-railties",
    "rigor-rbnacl",
    "rigor-rbs-inline",
    "rigor-rspec",
    "rigor-rspec-rails",
    "rigor-sassc",
    "rigor-shoulda-matchers",
    "rigor-sidekiq",
    "rigor-sinatra",
    "rigor-sorbet",
    "rigor-statesman",
    "rigor-typelizer",
    "rigor-typescript-utility-types",
    "rigor-deprecations",
    "rigor-lisp-eval",
    "rigor-pattern",
    "rigor-routes",
    "rigor-units",
    "rigor-web",
];

/// `rigor skill` — deferred. `SkillCommand#run` is manual dispatch like
/// `docs`: argv[0] is a skill *name* unless it is one of the grammar words, so
/// an unrecognised token is `name_error` ("Unknown skill: X" + list, exit 1).
/// `--full`/`--path`/`--print` then shift argv[1] as the name — dashed tokens
/// included: a missing name is `usage_error` (message differs per flag,
/// exit 64). `describe`/`--describe` routes to `run_describe`, which refuses
/// any trailing token as `unknown option for \`describe\`: X` (usage_error,
/// exit 64).
fn cmd_skill_deferred(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        None | Some("--list") => {
            eprintln!("rigor-rs: `skill` is recognized but not yet implemented in this phase");
            ExitCode::from(2)
        }
        Some("-h" | "--help" | "help") => {
            print!("{SKILL_USAGE}");
            ExitCode::SUCCESS
        }
        Some("describe" | "--describe") => {
            cmd_describe_args(&args[1..], "Usage: rigor skill describe [--deep]")
        }
        Some(flag @ ("--full" | "--path" | "--print")) => {
            // `usage_error` — each flag names itself except `--print`, which
            // shares `run_print`'s positional-slot message.
            let missing = match flag {
                "--full" => "`--full` requires a skill name",
                "--path" => "`--path` requires a skill name",
                _ => "a skill name is required",
            };
            match args.get(1).map(String::as_str) {
                None => {
                    eprintln!("{missing}");
                    eprint!("{SKILL_USAGE}");
                    ExitCode::from(64)
                }
                Some(name) => cmd_skill_named(name),
            }
        }
        Some(name) => cmd_skill_named(name),
    }
}

/// The resolved-name slot shared by `run_print`/`run_path`/`run_full`: a
/// bundled skill's body is deferred; anything else is `name_error` —
/// "Unknown skill: X" + the bundled-skill list, exit 1.
fn cmd_skill_named(name: &str) -> ExitCode {
    if BUNDLED_SKILL_NAMES.contains(&name) {
        // `run_print` on a real skill — the SKILL.md bodies are the
        // deferred content, not the name resolution.
        eprintln!("rigor-rs: `skill` is recognized but not yet implemented in this phase");
        return ExitCode::from(2);
    }
    // The skills corpus itself is deferred (SKILL.md bodies aren't
    // shipped), but the name list is stable upstream data, so the
    // error surface stays byte-identical.
    eprintln!("Unknown skill: {name}");
    eprintln!("Available skills (try `rigor skill --list`):");
    for s in BUNDLED_SKILL_NAMES {
        eprintln!("  {s}");
    }
    ExitCode::from(1)
}

/// `SkillCommand#discover_skills` over the reference's bundled `skills/` tree —
/// the names `name_error` prints, in directory order. The SKILL.md bodies are
/// not shipped in the standalone build; this list exists only so the unknown-
/// skill error surface matches the reference byte-for-byte.
/// `bundled_name_tables_match_the_pinned_reference` keeps this in sync with
/// the submodule across pin bumps (issue #376).
const BUNDLED_SKILL_NAMES: &[&str] = &[
    "rigor-ask",
    "rigor-baseline-reduce",
    "rigor-ci-setup",
    "rigor-doctor",
    "rigor-editor-setup",
    "rigor-mcp-setup",
    "rigor-monkeypatch-resolve",
    "rigor-next-steps",
    "rigor-plugin-author",
    "rigor-plugin-review",
    "rigor-plugin-tune",
    "rigor-project-init",
    "rigor-protection-uplift",
    "rigor-rbs-contract",
    "rigor-rbs-setup",
    "rigor-type-oracle",
    "rigor-unused-adjudicate",
    "rigor-upgrade",
];

/// `rigor describe` — `run_describe` upstream wraps `skill describe`: argv
/// becomes `["describe", *argv]`.
fn cmd_describe_deferred(args: &[String]) -> ExitCode {
    cmd_describe_args(args, "Usage: rigor describe [--deep]")
}

/// `SkillCommand#run_describe` argument handling: `--deep` tokens are deleted,
/// then any remaining argv is a usage error; an empty remainder is the
/// (unported) describe run itself.
fn cmd_describe_args(args: &[String], usage: &str) -> ExitCode {
    // v0.4.7 `run_describe(usage)` / `print_describe_usage`: `-h`/`--help`
    // anywhere prints the usage line, exit 0.
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{usage}");
        return ExitCode::SUCCESS;
    }
    let rest: Vec<&String> = args.iter().filter(|a| a.as_str() != "--deep").collect();
    if let Some(unknown) = rest.first() {
        eprintln!("unknown option for `describe`: {unknown}");
        eprint!("{SKILL_USAGE}");
        return ExitCode::from(64);
    }
    eprintln!("rigor-rs: `describe` is recognized but not yet implemented in this phase");
    ExitCode::from(2)
}

/// `rigor check [--format text|json] <path...>` — analyze each file or directory
/// (a directory expands to its `**/*.rb`, ADR-0040) and print
/// its diagnostics. Exit 1 if any ERROR-severity diagnostic is found (a
/// warning-only run exits 0, ADR-0040), 64 on a usage error (ADR-0030 exit codes).
fn cmd_check(args: &[CliText]) -> ExitCode {
    // The run-stats `Wall time:` line — the reference's wall clock starts at
    // the run's start (`Runner#run`), the closest port seam.
    let wall_start = std::time::Instant::now();
    let items = match CHECK_PARSER.parse_cli(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };

    // `--format` is validated at parse time (`Options.add_format`, #2502):
    // only the exact members of the switch's list reach here.
    let mut format = String::from("text");
    let mut files: Vec<CliText> = Vec::new();
    let mut explicit_config: Option<CliText> = None;
    // ADR-22 baseline resolution (mirrors the reference's precedence in
    // `apply_baseline_filter`): `--no-baseline` (Off) > `--baseline PATH`
    // (Path) > `.rigor.yml`'s `baseline:` (Unset → config).
    let mut baseline_arg = BaselineArg::Unset;
    // ADR-0036 coverage-posture axis (CLI layer). `--ruby` and `--no-ruby` are
    // mutually exclusive; the effective mode is resolved (CLI > env > config >
    // default `require`) after config load.
    let mut ruby_cli: Option<ruby_mode::RubyMode> = None;
    let mut no_ruby_flag = false;
    // ADR-22 slice 5 — the `--baseline-strict` CI gate.
    let mut baseline_strict = false;
    // ADR-50 WD2 — the `--bleeding-edge[=LIST]` / `--no-bleeding-edge` CLI
    // mirror of the `bleeding_edge:` config key.
    let mut bleeding_edge_cli: Option<config::BleedingEdgeSelector> = None;
    // Issue #812 — `--fail-on=SEVERITY` (`:error` default). Stored raw;
    // `valid_fail_on_option?` validates it post-parse, before config load.
    let mut fail_on: Option<CliText> = None;
    // ADR-51 WD7 — `--no-ci-detect` (the reference default is on).
    let mut ci_detect = true;
    // Editor mode (reference-only): collected for the upstream pairing check,
    // then rejected — the port has no buffer-binding path.
    let mut tmp_file: Option<CliText> = None;
    let mut instead_of: Option<CliText> = None;
    // Whether `--workers` was given — the env-var fallback's gate.
    let mut workers_cli = false;
    // `--stats` (the default) / `--no-stats` — whether the run-stats summary
    // prints to stderr after the run (rigor-rs#502).
    let mut run_stats = true;
    // The first unsupported flag in argv order, reported after the semantic
    // validations the reference runs post-parse.
    let mut unsupported: Option<&'static str> = None;

    for item in &items {
        match item {
            Item::Positional(p) => files.push(p.clone()),
            Item::Opt { key, negated, value } => match *key {
                "config" => match crate::config::checked_config_path_cli(
                    value.as_ref().unwrap().as_cli_text().unwrap(),
                ) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                "format" => format = value.as_ref().unwrap().as_str().to_string(),
                // Accepted no-ops — the semantics trivially hold for a port
                // with no persistent cache.
                "no-cache" | "clear-cache" => {}
                "stats" => run_stats = !negated,
                // Sequential-only: the worker pool is a performance axis with
                // identical output, so the (Integer-validated) value is a
                // no-op — but its presence suppresses the
                // `RIGOR_RACTOR_WORKERS` read (`resolve_workers`: flag wins).
                "workers" => workers_cli = true,
                "tmp-file" => {
                    tmp_file = Some(value.as_ref().unwrap().as_cli_text().unwrap().clone())
                }
                "instead-of" => {
                    instead_of = Some(value.as_ref().unwrap().as_cli_text().unwrap().clone())
                }
                "baseline" => {
                    baseline_arg = BaselineArg::Path(value.as_ref().unwrap().as_str().to_string())
                }
                "no-baseline" => baseline_arg = BaselineArg::Off,
                "baseline-strict" => baseline_strict = true,
                "fail-on" => {
                    fail_on = Some(value.as_ref().unwrap().as_cli_text().unwrap().downcase())
                }
                // Reference-only features the port cannot reproduce — rejected
                // below, after the validations the reference runs first.
                "explain" | "cache-stats" | "coverage" | "treat-all-as-inline-rbs"
                | "verify-incremental" | "verify-incremental-edits" | "incremental"
                | "no-tolerated-effects" => {
                    if unsupported.is_none() {
                        unsupported = Some(*key);
                    }
                }
                "no-ci-detect" => ci_detect = false,
                "bleeding-edge" => {
                    bleeding_edge_cli = Some(match value {
                        // A bare `--bleeding-edge` (optional argument absent)
                        // adopts the whole overlay — the reference's
                        // `value.nil? || <list>` fold.
                        None => config::BleedingEdgeSelector::All { except: Vec::new() },
                        Some(Value::Str(list)) => config::BleedingEdgeSelector::List(
                            // `--bleeding-edge=` (empty) is `[]` upstream —
                            // "adopt only these ids" with none listed — NOT
                            // the bare-flag `true`. `List([])` activates
                            // nothing, matching.
                            list.split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect(),
                        ),
                        _ => unreachable!("Raw-valued switch"),
                    });
                }
                "no-bleeding-edge" => {
                    bleeding_edge_cli = Some(config::BleedingEdgeSelector::None);
                }
                "ruby" => {
                    ruby_cli = Some(ruby_mode::parse_value(value.as_ref().unwrap().as_str()))
                }
                "no-ruby" => no_ruby_flag = true,
                _ => unreachable!("the switch table is closed"),
            },
        }
    }

    // `--fail-on` is validated post-parse — BEFORE the buffer-binding check and
    // config load, exactly where `valid_fail_on_option?` sits in `run`. The
    // value is echoed with its raw argv bytes (the reference's `:sym`
    // interpolation keeps a binary string's bytes).
    let fail_on = match fail_on.as_ref().map(CliText::as_str) {
        None => Severity::Error,
        Some("error") => Severity::Error,
        Some("warning") => Severity::Warning,
        Some("info") => Severity::Info,
        Some(_) => {
            let mut msg = RawText::from_str("rigor: invalid --fail-on value: ");
            msg.push_cli(fail_on.as_ref().expect("matched Some"));
            msg.push_str(" (expected error, warning, or info)\n");
            msg.write_stderr();
            return ExitCode::from(64);
        }
    };

    // `Options.resolve_buffer_binding`: the pair must appear together; an
    // existing-but-unsupported pair is the port gap the reference never
    // reaches.
    match (tmp_file.is_some(), instead_of.is_some()) {
        (true, false) | (false, true) => {
            eprintln!("--tmp-file and --instead-of must appear together");
            return ExitCode::from(64);
        }
        (true, true) => {
            let tmp = tmp_file.as_ref().expect("tmp_file is Some");
            if !tmp.as_path().is_file() {
                let mut msg = RawText::from_str("--tmp-file ");
                msg.push_str(&tmp.ruby_inspect());
                msg.push_str(": no such file or not readable\n");
                msg.write_stderr();
                return ExitCode::from(64);
            }
            return check_unsupported("--tmp-file/--instead-of");
        }
        (false, false) => {}
    }

    if let Some(flag) = unsupported {
        return check_unsupported(&format!("--{flag}"));
    }

    // ADR-0036 same-layer mutual exclusion: `--ruby` and `--no-ruby` together is
    // a usage error, redundant or not.
    if ruby_cli.is_some() && no_ruby_flag {
        eprintln!("rigor check: --ruby and --no-ruby are mutually exclusive (specify at most one)");
        return ExitCode::from(64);
    }
    let ruby_cli = ruby_cli.or(no_ruby_flag.then_some(ruby_mode::RubyMode::Off));

    // Load `.rigor.yml` (explicit `--config` path, else `.rigor.yml` →
    // `.rigor.dist.yml` cwd discovery). Config ONLY suppresses/scopes
    // diagnostics; it never changes analysis. A config the reference's
    // `Configuration.load` dies on (bad YAML, a non-mapping document, an
    // `includes:` miss or cycle) is fatal here too — `rigor: <msg>` +
    // exit 64 (the `rescue ConfigurationError` surface). An absent file
    // uses the defaults, so the differential harness — which runs from a
    // directory with no `.rigor.yml` — is unaffected.
    let cfg = match Config::load(explicit_config.as_ref().map(CliText::as_path)) {
        Ok(c) => c,
        Err(f) => return f.report(),
    };

    // Config audit (reference `warn_unresolved_config`): surface configured
    // values that silently resolve to nothing — a typo'd `signature_paths:` dir
    // (which would manufacture hundreds of false `undefined-method`s), an inert
    // `disable:` rule token, a missing explicit `rbs_collection.lockfile`. Emitted
    // to stderr as `rigor: <message>` before analysis; the stdout diagnostic
    // stream is untouched (0-FP / harness-safe — the harness runs configless).
    // `project_root` is the process cwd, the base config discovery resolves against.
    config_audit::emit(&cfg, Path::new("."));

    // `CheckRunnerFactory.resolve_workers`: `--workers` wins outright, so the
    // env is only read when no flag was given. Upstream a non-`Integer()`
    // `RIGOR_RACTOR_WORKERS` dies on an uncaught `ArgumentError` (backtrace,
    // exit 1); the port surfaces the same rejection as a usage error instead —
    // `rigor: <msg>` + exit 64, and NO analysis rows (issue #157).
    if !workers_cli {
        if let Some(v) = std::env::var_os("RIGOR_RACTOR_WORKERS") {
            // `env_value && !env_value.empty?` upstream — an EMPTY value is
            // unset, not invalid (falls through to `parallel.workers`).
            let ok = v.is_empty()
                || v.to_str()
                    .is_some_and(|s| config::ruby_integer(s).is_some());
            if !ok {
                eprintln!(
                    "rigor: invalid RIGOR_RACTOR_WORKERS value: {v:?} (expected an Integer literal)"
                );
                return ExitCode::from(64);
            }
        }
    }

    // ADR-50 WD2 — the effective bleeding-edge selection: CLI flag > config.
    // Threaded into `analyze_files`, where it feeds the severity-resolution
    // pipeline (ADR-8 "Severity profile"): user `severity_overrides:` >
    // bleeding-edge overrides > `severity_profile:` table > authored.
    let bleeding_edge =
        bleeding_edge_cli.unwrap_or_else(|| cfg.bleeding_edge_selector());

    // ADR-0036 coverage posture (ADR-0008 sidecar). Resolve the mode, then bring
    // up the Ruby sidecar accordingly: `require`/`<path>` MUST have it (exit 69 on
    // failure — full fidelity was demanded and cannot be delivered); `auto` uses
    // it when reachable and otherwise discloses + degrades to the sound subset;
    // `off` never spawns it. A wired folder lets `sidecar_foldable` literal calls
    // resolve to `Constant` (full fidelity); its absence is the sound subset.
    let sidecar_folder = match build_sidecar_folder(&cfg, ruby_cli) {
        Ok(f) => f,
        Err(code) => return code,
    };
    let folder_ref =
        sidecar_folder.as_ref().map(|f| f as &(dyn rigor_infer::RubyFolder + Sync));

    // ADR-0040 — the scan roots: explicit path args when given (verbatim —
    // `rigor check .` expands `./x.rb` spellings, which is why a `.`-led
    // `exclude:` like `**/*.rb` can never match them upstream), else the
    // config `paths:` in the reference's stored spelling — DECLARED entries
    // absolutized (`resolve_paths_in`), the `["lib"]` default verbatim.
    let file_refs: Vec<&CliText> = files.iter().collect();
    let file_refs_lossy: Vec<&str> = files.iter().map(CliText::as_str).collect();
    let config_path_strings: Vec<String>;
    let config_paths: Vec<CliText>;
    let config_path_refs: Vec<&CliText>;
    let roots: &[&CliText] = if files.is_empty() {
        config_path_strings = effective_config_paths(&cfg);
        config_paths = config_path_strings.iter().map(|s| CliText::from_str(s)).collect();
        config_path_refs = config_paths.iter().collect();
        &config_path_refs
    } else {
        &file_refs
    };

    // `Runner#validate_target_ruby` — the FIRST thing `run_analysis` does, so
    // a format-valid `target_ruby:` this Prism build rejects returns a lone
    // run-level `configuration-error` row: no path expansion, no plugin
    // loading, no analysis, no expansion errors (issue #157). The row bypasses
    // `disable:` and the severity pipeline the same way it does upstream (the
    // early return renders `Result.diagnostics` verbatim); it still flows
    // through the baseline filter and `fail_on` below like any result.
    let (mut findings, had_io_error, expanded_owned, path_errors, run_stats_data) =
        match cfg.target_ruby_failure()
    {
        Some(message) => (
            vec![Finding::run_level(
                0,
                ".rigor.yml".to_string(),
                Diagnostic {
                    rule_id: "configuration-error",
                    start_offset: 0,
                    end_offset: 0,
                    message,
                    severity: Severity::Error,
                    source_family: "builtin",
                    receiver_type: None,
                    receiver_classes: None,

                    method_name: None,
                    project_definition_site: None,
                },
            )],
            false,
            Vec::new(),
            Vec::new(),
            // No stats: the reference's `validate_target_ruby` early-return
            // never builds a `RunStats` (measured — a `configuration-error`
            // run prints no summary block, rigor-rs#502).
            None,
        ),
        None => {
            // Upstream v0.4.7 (#2517): a `core_root:` that cannot serve as a
            // core stops the run as a configuration error (`rigor: <msg>`,
            // exit 64) instead of analysing against the embedded core.
            if let Err(message) = cfg.validate_core_root() {
                eprintln!("rigor: {message}");
                return ExitCode::from(64);
            }
            // Expand roots into their `**/*.rb` files and collect bad-path
            // errors, matching the reference's `expand_paths`:
            // directory-expanded entries matching `BUILTIN_EXCLUDES +
            // exclude:` are pruned HERE (`reject_excluded` + `File.fnmatch?`
            // with no flags); explicit `.rb` file roots are kept verbatim
            // even when they match `exclude:` (issue #201 — the analyzed set
            // IS the rejected expansion; there is no second per-file gate).
            let excludes = exclude_set(&cfg);
            let (expanded_owned, path_errors): (Vec<CliText>, Vec<PathError>) =
                expand_check_paths_excluding(roots, &excludes);
            let expanded: Vec<&CliText> = expanded_owned.iter().collect();

            // Run the analysis pipeline (config `disable:` + inline `#
            // rigor:disable` applied; `exclude:` already settled by the
            // expansion). Shared with `baseline generate`.
            // Issue #129 (ADR-0044 § "Environment-parity gate"): the CLI half
            // of the gate — every flag one the port parses exactly as the
            // reference does, the config path the file the reference reads,
            // no baseline in effect (the reference regroups its output by
            // (file, rule) bin under one, and matches paths the port renders
            // differently).
            let ref_has_files = reference_has_ruby_files(&cfg, &file_refs_lossy)
                && conformance_gate::check_args_ok(&items)
                && conformance_gate::config_path_ok(
                    explicit_config.as_ref().map(CliText::as_str).unwrap_or(".rigor.yml"),
                )
                && resolve_baseline_path(&baseline_arg, &cfg).is_none()
                && conformance_gate::process_env_ok(
                    std::env::var_os("POSIXLY_CORRECT").as_deref(),
                    std::env::var_os("RIGOR_RACTOR_WORKERS").as_deref(),
                );
            let (findings, had_io_error, (rbs_total, rbs_project)) = analyze_files_no_cache(
                &expanded,
                // `None` on the `paths:` fallback ⇒ `paths ==
                // configuration.paths` ⇒ the reference never widens discovery
                // for a bare `check`.
                if files.is_empty() {
                    None
                } else {
                    Some(file_refs.as_slice())
                },
                &cfg,
                "check",
                folder_ref,
                &bleeding_edge,
                ref_has_files,
            );
            // The reference's stats build forces the RBS environment at
            // end-of-run; a run that analyzed ZERO files never built it, so
            // its snapshot is empty — `RBS classes available: 0` + the loud
            // empty-env WARNING (measured: `check nonexist.rb` and a
            // `paths:`-less run). An analyzed file present ⇒ real counts.
            let stats = if expanded_owned.is_empty() {
                Some((expanded_owned.len(), 0, 0))
            } else {
                Some((expanded_owned.len(), rbs_total, rbs_project))
            };
            (findings, had_io_error, expanded_owned, path_errors, stats)
        }
    };

    // ADR-22 slice 5 — snapshot the RAW (pre-baseline-filter) findings for the
    // `--baseline-strict` audit. The reference audits `raw_result.diagnostics`
    // (BEFORE `apply_baseline_filter`), so the gate sees deficit drift a bucket
    // would otherwise silence. Only snapshot when the flag is set; a clone
    // avoids threading a borrow through the mutate-in-place filter below.
    let raw_findings: Findings =
        if baseline_strict { findings.clone() } else { Vec::new() };

    // ADR-22 — baseline filter, applied LAST (after inline `# rigor:disable`
    // and config `disable:`, per reference WD6). With no resolved baseline this
    // is a no-op, so the no-baseline path stays byte-identical (harness-gated).
    if let Some(path) = resolve_baseline_path(&baseline_arg, &cfg) {
        findings = match apply_baseline(findings, &path) {
            Ok(f) => f,
            Err(code) => return code,
        };
    }

    // ADR-0040 — inject bad-path diagnostics AFTER the baseline filter (they are
    // not code findings and must never be baseline-suppressed). Severity follows
    // the reference: warn-and-skip when SOME files were analyzed, else error.
    prepend_path_errors(&mut findings, &path_errors, !expanded_owned.is_empty());

    // `write_result`'s `case format` — an unknown value raises
    // `OptionParser::InvalidArgument` HERE (after the run, instead of any
    // output), which `dispatch`'s `rescue ParseError` renders as
    // `invalid argument: unsupported format: X` on stderr, exit 64.
    match format.as_str() {
        "text" => print_text(&findings),
        "json" => print_json(&findings),
        "github" => print_github(&findings),
        "sarif" => print_rendered(&findings, diagnostic_formats::render_sarif),
        "gitlab" => print_rendered(&findings, diagnostic_formats::render_gitlab),
        "checkstyle" => print_checkstyle(&findings),
        "junit" => print_junit(&findings),
        "teamcity" => print_teamcity(&findings),
        _ => {
            eprintln!("invalid argument: unsupported format: {format}");
            return ExitCode::from(64);
        }
    }

    // CI auto-detection (ADR-51 WD7): only augments the default human (`text`)
    // output — an explicit `--format` means the caller is in control and is left
    // untouched. For a first-class stdout-native CI (GitHub Actions / TeamCity)
    // the platform's annotations are emitted on top of the text output; for
    // GitLab (native but artifact-based) and the reviewdog-routed CIs a one-line
    // hint goes to stderr, but only when there are diagnostics so a clean run
    // stays quiet. `RIGOR_CI_DETECT=0`/`false`/`no`/`off` or `--no-ci-detect`
    // disables it (and so the differential harness, which runs without those
    // CI vars, is never affected).
    if ci_detect && format == "text" {
        emit_ci_detected_output(&findings);
    }

    // `--stats` (default on): the reference's `write_run_stats` — the summary
    // block goes to STDERR after the result + CI output, in every format, and
    // only when the run actually analyzed (a `validate_target_ruby`
    // early-return produced no `RunStats`). `--no-stats` suppresses it.
    if run_stats {
        if let Some((target_files, rbs_total, rbs_project)) = run_stats_data {
            write_run_stats(
                target_files,
                rbs_total,
                rbs_project,
                wall_start.elapsed().as_secs_f64(),
            );
        }
    }

    // ADR-0040 — exit 1 iff there is a genuine read I/O error OR any run-failing
    // finding (see `finding_fails_run`); a warning-only run — including a
    // warn-and-skip bad path alongside analyzed files — exits 0.
    let normal_fail =
        had_io_error || findings.iter().any(|f| finding_fails_run(&f.diag));

    // Issue #812 — `--fail-on=SEVERITY` (the reference's `fail_on_violation?`):
    // a diagnostic at or above the threshold — over the SAME baseline-filtered
    // list the output used — fails the run. `:error` is a no-op over
    // `normal_fail`'s severity half.
    let fail_on_hit = findings
        .iter()
        .any(|f| severity_rank(f.diag.severity) >= severity_rank(fail_on));

    // ADR-22 slice 5 — the `--baseline-strict` gate runs LAST (after all normal
    // stdout diagnostics + stderr stats/silenced lines) so its report is the
    // final thing emitted, and OR's onto the exit code. It must run and print
    // even when `normal_fail` is already true (informational output + a flat OR;
    // no distinct exit code).
    let strict_violation = if baseline_strict {
        match baseline_strict_violation(&raw_findings, &cfg, &baseline_arg) {
            Ok(v) => v,
            Err(code) => return code,
        }
    } else {
        false
    };

    if normal_fail || strict_violation || fail_on_hit {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `check`'s `--stats` summary — the reference's `Analysis::RunStats#format`
/// (rigor-rs#502). Written to STDERR after `write_result` so it never
/// interleaves with the stdout diagnostic stream; every output format prints
/// it (the JSON envelope's `stats` member is a separate, unported shape —
/// ADR-0040's out-of-scope note). `rbs_total == 0` prints the reference's
/// empty-environment WARNING block; the `Gem source-walk` group never prints
/// (the port has no `dependencies.source_inference` walk, so its count is
/// always 0).
fn write_run_stats(
    target_files: usize,
    rbs_total: usize,
    rbs_project: usize,
    wall_seconds: f64,
) {
    eprintln!();
    eprintln!("Check targets");
    eprintln!("  Ruby source files: {target_files}");
    eprintln!("Type universe (symbol discovery; not analyzed for diagnostics)");
    eprintln!("  RBS classes available: {rbs_total}");
    if rbs_total == 0 {
        eprintln!("  WARNING: the RBS environment is empty — it failed to build or loaded no");
        eprintln!("           signatures, so type coverage is severely limited (most diagnostics");
        eprintln!("           and coverage cannot fire). Usually a duplicate declaration in");
        eprintln!("           `signature_paths:` — fix it and re-run; the rigor-doctor skill helps.");
    } else {
        // `rbs_attribution_available` — the reference's caveat covers
        // Marshal-cached environments whose decl paths read "<cached>"; the
        // port has no persistent RBS cache, so attribution is always real.
        eprintln!("    project sig/:        {rbs_project}");
        eprintln!("    bundled (core+stdlib+gems): {}", rbs_total - rbs_project);
    }
    eprintln!("Process");
    eprintln!("  Wall time:   {wall_seconds:.2}s");
    eprintln!("  Memory peak: {}", format_rss_bytes(peak_rss_bytes()));
}

/// The reference's `RunStats.peak_rss_bytes`: `/proc/self/status`'s `VmHWM:`
/// (the kernel's peak-RSS high-water mark) on Linux; `ps -o rss= -p <pid>`
/// (CURRENT RSS — the closest proxy) elsewhere. `None` when neither route
/// answers → the formatter prints `unavailable`.
fn peak_rss_bytes() -> Option<u64> {
    match std::fs::read_to_string("/proc/self/status") {
        Ok(status) => {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmHWM:") {
                    if let Some(tok) = rest
                        .split_whitespace()
                        .find(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
                    {
                        return tok.parse::<u64>().ok().map(|kb| kb * 1024);
                    }
                }
            }
            None
        }
        Err(_) => {
            let out = std::process::Command::new("ps")
                .args(["-o", "rss=", "-p", &std::process::id().to_string()])
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                text.parse::<u64>().ok().map(|kb| kb * 1024)
            }
        }
    }
}

/// The reference `RunStats#format_bytes`: B/KB/MB/GB/TB, `%.1f`, unit
/// suffix; `unavailable` for `None`.
fn format_rss_bytes(bytes: Option<u64>) -> String {
    let Some(mut size) = bytes.map(|b| b as f64) else {
        return "unavailable".to_string();
    };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut index = 0;
    while size >= 1024.0 && index < UNITS.len() - 1 {
        size /= 1024.0;
        index += 1;
    }
    format!("{size:.1} {}", UNITS[index])
}

/// Issue #812 — the `FAIL_ON_RANK` order: `info` (0) < `warning` (1) <
/// `error` (2).
fn severity_rank(s: Severity) -> u8 {
    match s {
        Severity::Info => 0,
        Severity::Warning => 1,
        Severity::Error => 2,
    }
}

/// ADR-22 slice 5 — the `--baseline-strict` CI gate predicate. Audits the RAW
/// (pre-baseline-filter) findings against the resolved baseline and, on ANY
/// drift (`status != Within` — over, cleared, OR reducible), prints a report to
/// stderr and returns `true` (fail the run). Returns `false` (with an
/// appropriate stderr note, or silently) in every "nothing to gate" case. The
/// caller guards on the flag; this is only invoked when `--baseline-strict` is
/// set.
///
/// Faithful to the reference `baseline_strict_violation?`:
/// - no resolved baseline path → `... nothing to gate.` note, `false`.
/// - an ABSENT file → `Baseline::load` yields an empty baseline → `false`
///   SILENTLY (no message).
/// - a malformed file (`LoadError`) → `... gate skipped` note, `false`. This is
///   a SECOND, independent load — `apply_baseline` already loaded+warned
///   `... (continuing without baseline)`, and BOTH messages must appear in a run
///   with a malformed file, so we deliberately do not dedupe.
fn baseline_strict_violation(
    raw_findings: &[Finding],
    cfg: &Config,
    baseline_arg: &BaselineArg,
) -> Result<bool, ExitCode> {
    let Some(path) = resolve_baseline_path(baseline_arg, cfg) else {
        eprintln!("rigor: --baseline-strict given but no baseline is active; nothing to gate.");
        return Ok(false);
    };
    let baseline = match Baseline::load(Path::new(&path)) {
        Ok(b) => b,
        // Uncaught upstream (`Psych::DisallowedClass` etc.) — the run dies
        // with the exception, exit 1, as in `apply_baseline`.
        Err(e) if e.is_fatal() => {
            eprintln!("rigor: {e}");
            return Err(ExitCode::from(1));
        }
        Err(e) => {
            eprintln!("rigor: baseline load failed: {e} (--baseline-strict gate skipped)");
            return Ok(false);
        }
    };
    // An absent file loads as empty → nothing to gate, silently.
    if baseline.is_empty() {
        return Ok(false);
    }

    let cwd = std::env::current_dir().ok();
    let entries: Vec<(String, &Diagnostic)> = raw_findings
        .iter()
        .map(|f| (relative_path(&f.path, cwd.as_deref()), &f.diag))
        .collect();

    let rows = baseline.audit(&entries);
    let drifted: Vec<&baseline::DriftRow> =
        rows.iter().filter(|r| r.status != DriftStatus::Within).collect();
    if drifted.is_empty() {
        return Ok(false);
    }

    // `report_strict_drift` either prints the whole report or dies mid-way
    // (the `sort_by` crash on mixed-typed keys) — `Err` is the exit-1 crash.
    if report_strict_drift(&drifted, &path).is_err() {
        return Err(ExitCode::from(1));
    }
    Ok(true)
}

/// Print the `--baseline-strict` drift report to stderr (reference
/// `report_strict_drift`). Rows are sorted by `(bucket.file, bucket.rule)`; the
/// row format matches `baseline drift`'s EXCEPT for the trailing `, {status}`
/// inside the parens (verified byte-for-byte against the oracle). `delta_str`
/// is `+N` for positive delta, else Ruby's `Integer#to_s` (`0`, `-N`);
/// `status` renders as the lowercase status word (`over`/`cleared`/`reducible`).
/// `Err` is the upstream `sort_by` crash on incomparable keys — the header
/// has already printed by then.
fn report_strict_drift(drifted: &[&baseline::DriftRow], path: &str) -> Result<(), ()> {
    match format_strict_drift(drifted, path) {
        Ok(text) => {
            eprint!("{text}");
            Ok(())
        }
        Err(header) => {
            eprint!("{header}");
            eprintln!("rigor: ArgumentError: comparison of Array with Array failed");
            Err(())
        }
    }
}

/// Render the strict-drift report as one trailing-newline-terminated block, so
/// the exact bytes are unit-testable. `eprint!`ed verbatim by
/// `report_strict_drift`. `Err(header)` is the upstream `sort_by` crash —
/// `Enumerable#sort_by` dies `comparison of Array with Array failed` on a
/// mixed-type `[file, rule]` set — with the already-printed header.
fn format_strict_drift(drifted: &[&baseline::DriftRow], path: &str) -> Result<String, String> {
    let mut out = String::new();
    out.push_str(&format!(
        "rigor: --baseline-strict — {} bucket(s) drifted from {path}:\n",
        drifted.len()
    ));
    let rows: Vec<&&baseline::DriftRow> = drifted.iter().collect();
    let rows = match baseline::ruby_sort(rows, |a, b| {
        baseline::ruby_pair_cmp(
            (&a.bucket.file, &a.bucket.rule),
            (&b.bucket.file, &b.bucket.rule),
        )
    }) {
        Ok(r) => r,
        Err(()) => return Err(out),
    };
    for row in rows {
        out.push_str(&format!(
            "  {}  [{}]  {} → {}  (Δ{}, {})\n",
            row.bucket.file,
            row.bucket.rule,
            row.bucket.count,
            row.actual,
            strict_delta_str(row.delta),
            drift_status_word(row.status),
        ));
    }
    out.push_str("rigor: run `rigor baseline regenerate` to refresh the baseline.\n");
    Ok(out)
}

/// Ruby's `delta.positive? ? "+#{delta}" : delta.to_s` — `+N` for positive,
/// else the bare integer (`0`, `-N`).
fn strict_delta_str(delta: i64) -> String {
    match delta.cmp(&0) {
        std::cmp::Ordering::Greater => format!("+{delta}"),
        _ => delta.to_string(),
    }
}

/// The lowercase status word the strict report prints — the Ruby symbol's `to_s`
/// (`:over` → `over`). `Within` never reaches the report (drifted-only), but is
/// mapped for totality.
fn drift_status_word(status: DriftStatus) -> &'static str {
    match status {
        DriftStatus::Over => "over",
        DriftStatus::Cleared => "cleared",
        DriftStatus::Reducible => "reducible",
        DriftStatus::Within => "within",
    }
}

/// Whether a finding fails the `check` run (exit 1). ERROR severity matches the
/// reference's `error_count > 0`. The synthetic `internal-error` finding also
/// fails the run DESPITE being info-severity: its severity is info only to keep
/// it out of the differential harness's error/warning parity gate (see
/// [`internal_error_diag`]) — but a run whose analysis PANICKED must never exit 0
/// (the 2026-07-06 audit's regression: the error-severity-driven exit code would
/// otherwise silently green-light a crashed file in CI).
fn finding_fails_run(d: &Diagnostic) -> bool {
    d.severity == Severity::Error || d.rule_id == "internal-error"
}

/// The analysis pipeline shared by `check` and `baseline generate`: read +
/// parse + lower every file (project pass), then analyze each against the
/// shared project source, applying config `exclude:`/`disable:` and inline
/// `(findings, had_io_error, (rbs_total, rbs_project_sig))` — the counts
/// feed the `check` run-stats summary (rigor-rs#502).
type AnalysisOutcome = (Findings, bool, (usize, usize));

/// `# rigor:disable` suppression. Returns [`AnalysisOutcome`] with
/// findings in input order. The baseline filter is NOT applied here — that is
/// the LAST stage, applied only by `check` (reference WD6). `verb` labels the
/// command in error messages (`check` / `baseline`).
/// Resolve the coverage-posture mode (ADR-0036) and bring up the Ruby sidecar
/// folder (ADR-0008) accordingly. `Ok(Some)` = full fidelity; `Ok(None)` = the
/// sound subset (`off`, or `auto` with no reachable sidecar); `Err(code)` = a
/// usage error (64, conflicting env) or the require-but-unavailable hard error
/// (69) — the caller returns it as its exit code. Shared by `check` and
/// `baseline generate` so a baseline records exactly what `check` witnesses.
fn build_sidecar_folder(
    cfg: &Config,
    cli_ruby: Option<ruby_mode::RubyMode>,
) -> Result<Option<sidecar::SidecarFolder>, ExitCode> {
    let ruby = ruby_mode::resolve(cli_ruby, cfg.ruby_config_value(), ruby_mode::RubyMode::Require)
        .map_err(|e| {
            eprintln!("rigor: {e}");
            ExitCode::from(64)
        })?;
    match &ruby {
        ruby_mode::RubyMode::Off => Ok(None),
        mode => {
            let bin = sidecar::ruby_bin_for(mode).expect("a non-off mode names a ruby binary");
            match sidecar::Sidecar::spawn(&bin) {
                Ok(sc) => Ok(Some(sidecar::SidecarFolder::new(sc))),
                Err(e) => {
                    if matches!(mode, ruby_mode::RubyMode::Require | ruby_mode::RubyMode::Path(_)) {
                        eprintln!("rigor: full-fidelity Ruby sidecar required but unavailable — {e}.");
                        eprintln!("  Pass --ruby=off (or set RIGOR_NO_RUBY=1) to run the Ruby-free sound subset.");
                        return Err(ExitCode::from(69));
                    }
                    // `auto`: disclose the reduced posture and run the sound subset.
                    eprintln!(
                        "rigor: Ruby sidecar unavailable ({e}) — running the sound subset (coverage posture: subset)."
                    );
                    Ok(None)
                }
            }
        }
    }
}

/// A CLI path argument that could not be turned into an analyzable `.rb` file.
struct PathError {
    path: CliText,
    /// `true` — the path does not exist; `false` — it exists but is not a `.rb`
    /// file (a directory is expanded, never a `PathError`).
    not_found: bool,
}

/// The config `paths:` in the spelling the reference's `Configuration`
/// actually stores (`resolve_path_key!`): a DECLARED entry was
/// `File.expand_path(entry, config_dir)`'d at load time (issue #158) — an
/// ABSOLUTE string with `.`/`..` folded lexically (a cwd `.rigor.yml`
/// expands against the cwd itself). Since v0.4.3 (#1576) `exclude:` sees a
/// relative pattern against the path relative to the config directory
/// ([`config::ExcludeSet`]), so `lib/ext.rb` excludes a declared `paths:`
/// file as it does a relative argument. The `["lib"]` DEFAULT is not in the
/// file, so it stays exactly as written (cwd-relative).
pub(crate) fn effective_config_paths(cfg: &Config) -> Vec<String> {
    cfg.paths.clone()
}

/// Expand raw `check`/`baseline` path arguments into the concrete `.rb` files
/// to analyze plus any bad-path errors — a faithful port of the reference's
/// `Runner#expand_paths` (`PathExpansion#call`, ADR-0040):
/// - a DIRECTORY → its `**/*.rb` (recursive; hidden dirs and symlinked dirs
///   skipped; `.gitignore` ignored), each directory's hits sorted and
///   concatenated in arg order — THEN `reject_excluded`: every directory hit
///   matching `excludes` is dropped.
/// - a FILE ending in `.rb` → kept as-is (`accept_as_ruby_file?` never
///   consults `exclude_patterns` — an explicit `check lib/ext.rb` analyzes
///   `ext.rb` even when `exclude: [lib/ext.rb]`).
/// - an existing non-`.rb` file → a `PathError { not_found: false }`.
/// - a missing path → a `PathError { not_found: true }`.
///
/// `excludes` is `Configuration#exclude_patterns` (`BUILTIN_EXCLUDES +
/// exclude:`) bound to the exclude base ([`config::ExcludeSet`]: since v0.4.3
/// a relative pattern sees the path relative to the config directory, so the
/// absolute configured `paths:` and a relative argument exclude alike),
/// matched with `File.fnmatch?` and NO flags — `*` spans `/`, so
/// `*zz.rb` matches `lib/zz.rb`, but consecutive `*`s collapse so
/// `a/**/b` does NOT match `a/b` (unlike the retired `glob::Pattern` per-file
/// gate — see issue #201). There is no second exclusion stage: this
/// expansion IS the analyzed set.
pub(crate) fn expand_check_paths_excluding<P: AsRef<Path>, Q: PathSink>(
    raw: &[P],
    excludes: &config::ExcludeSet,
) -> (Vec<Q>, Vec<PathError>) {
    let mut files = Vec::new();
    let mut errors = Vec::new();
    for p in raw {
        let path = p.as_ref();
        if path.is_dir() {
            let mut in_dir: Vec<Q> = Vec::new();
            collect_rb_files(path, &mut in_dir);
            excludes.retain_unexcluded(&mut in_dir);
            files.extend(in_dir);
        } else if path.is_file() && path.to_string_lossy().ends_with(".rb") {
            files.push(Q::from_path_buf(path.to_path_buf()));
        } else if path.exists() {
            errors.push(PathError {
                path: CliText::from_os(path.as_os_str().to_os_string()),
                not_found: false,
            });
        } else {
            errors.push(PathError {
                path: CliText::from_os(path.as_os_str().to_os_string()),
                not_found: true,
            });
        }
    }
    (files, errors)
}

/// `Configuration#exclude_patterns` — `BUILTIN_EXCLUDES + exclude:` — the
/// one list `expand_paths`' `reject_excluded` applies to directory
/// expansions.
pub(crate) fn exclude_patterns(cfg: &Config) -> Vec<String> {
    conformance_gate::BUILTIN_EXCLUDES
        .iter()
        .map(|s| (*s).to_string())
        .chain(cfg.exclude.iter().cloned())
        .collect()
}

/// [`exclude_patterns`] bound to `Configuration#exclude_base` (v0.4.3,
/// #1576): the config file's directory, or the working directory when no
/// config file was read. Relative path arguments are spelled from the
/// working directory.
pub(crate) fn exclude_set(cfg: &Config) -> config::ExcludeSet {
    exclude_set_at(cfg, Path::new("."))
}

/// [`exclude_set`] for paths spelled from `root` (the LSP's project root: `.`
/// in production, an absolute directory in tests).
pub(crate) fn exclude_set_at(cfg: &Config, root: &Path) -> config::ExcludeSet {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let spelled_from = cwd.join(root);
    let base = cfg.config_base_dir().map_or_else(|| spelled_from.clone(), Path::to_path_buf);
    config::ExcludeSet::new(&exclude_patterns(cfg), &base, &spelled_from)
}

/// Recursively collect `*.rb` entries under `dir`, mirroring Ruby's
/// `Dir.glob("**/*.rb")` exactly (probed): each directory's entries are visited
/// in byte-sorted NAME order and a directory is descended depth-first at its
/// entry position (so `foo/ext.rb` precedes `foo.rb`: the entry `foo` sorts
/// before `foo.rb`); SKIP hidden entries (name starting with `.`); do NOT
/// traverse symlinked DIRECTORIES (`**` does not follow them).
///
/// `Dir.glob` matches entries by NAME without statting the leaf, so the walk
/// includes every non-hidden entry matching `*.rb` — a real directory named
/// `d.rb` (also descended, after the directory entry itself), a symlink to a
/// directory, a dangling symlink, a symlink loop (issue #1215). Their
/// read failures are reported by stage 1 as the reference's ruleless error
/// rows. On a case-insensitive volume Ruby folds case, so `U.RB` matches too;
/// [`rb_name_matches`] probes the volume rather than hard-coding the OS.
/// Unreadable directories are silently skipped. Callers must NOT re-sort the
/// result: that restores the whole-path byte order issue #1127 fixed.
pub(crate) fn collect_rb_files<Q: PathSink>(dir: &Path, out: &mut Vec<Q>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> =
        entries.flatten().map(|entry| (entry.file_name(), entry)).collect();
    // Ruby `Dir.glob` sorts each directory's entries by name bytes (`String#<=>`).
    entries.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));
    for (name, entry) in entries {
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let child = entry.path();
        // `Dir.glob` yields a matching entry by NAME before descending it: a
        // directory named `d.rb` is both yielded and traversed.
        if rb_name_matches(dir, &name, &child) {
            out.push(Q::from_path_buf(child.clone()));
        }
        if ft.is_dir() {
            collect_rb_files(&child, out);
        }
    }
}

/// Whether `name` in `dir` matches the `*.rb` leaf of `Dir.glob("**/*.rb")`.
/// Ruby's glob matches case-insensitively on a case-insensitive volume
/// (`U.RB` matches on macOS APFS, never on Linux). Probe the volume by asking
/// whether the lower-cased spelling resolves to the same directory entry
/// (`symlink_metadata`, so a symlink, directory or dangling link is compared
/// as itself) — the same test as `rigor_index::rbs::rbs_name_matches`.
fn rb_name_matches(dir: &Path, name: &str, path: &Path) -> bool {
    if name.ends_with(".rb") {
        return true;
    }
    let n = name.len();
    if n <= 3 || !name.is_char_boundary(n - 3) {
        return false;
    }
    let (stem, ext) = name.split_at(n - 3);
    if !ext.eq_ignore_ascii_case(".rb") {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::symlink_metadata(path);
        let b = std::fs::symlink_metadata(dir.join(format!("{stem}.rb")));
        matches!((a, b), (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, stem, path);
        cfg!(windows)
    }
}

/// Splice bad-path diagnostics into `findings` (ADR-0040): severity is
/// `warning` (` (skipped)`) when SOME files were found, else `error` — the
/// reference's "a bad path among valid ones warns; a bad path leaving nothing
/// to do errors, so a lone typo is not silently masked". Emitted with a
/// synthetic `rule_id` (rigor-rs's `Diagnostic.rule_id` is non-optional; the
/// reference uses `null`). They are `expansion.errors` upstream — the LAST of
/// the run-level rows — so they land after any leading `pre-eval.*` rows
/// `analyze_files` emitted but still ahead of every per-file finding.
fn prepend_path_errors(
    findings: &mut Findings,
    errors: &[PathError],
    any_files: bool,
) {
    if errors.is_empty() {
        return;
    }
    let severity = if any_files { Severity::Warning } else { Severity::Error };
    let suffix = if any_files { " (skipped)" } else { "" };
    let injected: Findings = errors
        .iter()
        .map(|e| {
            let (rule, base): (&'static str, &str) = if e.not_found {
                ("path.not-found", "no such file or directory")
            } else {
                ("path.not-ruby", "not a Ruby file (expected `.rb` or a directory)")
            };
            let diag = Diagnostic {
                rule_id: rule,
                start_offset: 0,
                end_offset: 0,
                message: format!("{base}{suffix}"),
                severity,
                source_family: "builtin",
                receiver_type: None,
                receiver_classes: None,

                method_name: None,
                project_definition_site: None,
            };
            Finding::run_level(0, e.path.clone(), diag)
        })
        .collect();
    // The leading run-level span is `plugin_loader.*` rows then `pre-eval.*`
    // rows (upstream `pre_file_diagnostics` order — `expansion.errors` come
    // last); the `plugin.<id>.*` emitted rows are NOT leading (they follow
    // the per-file stream).
    let n_run = findings
        .iter()
        .take_while(|f| {
            f.diag.rule_id.starts_with("plugin_loader.") || f.diag.rule_id.starts_with("pre-eval.")
        })
        .count();
    let tail = findings.split_off(n_run);
    findings.extend(injected);
    findings.extend(tail);
}

/// `DiagnosticAggregator#pre_eval_diagnostics` (the not-found stream,
/// ADR-17 slice 1) — a run-level `:error` row for each member of the
/// EXPANDED `pre_eval:` stream that is not a FILE on disk (the reference's
/// `File.file?` — a directory earns the row too). The reference expands
/// every entry at CONFIG LOAD (`Configuration#expand_pre_eval_entries`:
/// `Dir.glob` / `RootedGlob.glob`, sorted, `.uniq`) and runs `File.file?`
/// over that list, so a glob whose matches include a directory earns a row
/// naming that match (#345), a glob that matches nothing earns none, and a
/// literal — or rooted-literal (#1956) — entry is the single match for
/// itself. The port re-expands per entry here
/// (`pre_eval::expand_entry_for_rows`) with SUBSET glob semantics: a match
/// the reference's `Dir.glob` does not also produce would be an FP row, the
/// wrong side of `check`'s zero-FP bar, so a brace group or malformed
/// pattern whose match set the port cannot reproduce earns no row either
/// (declining, never an FP).
///
/// Run-level, not per-file: upstream these lead `pre_file_diagnostics` —
/// AHEAD of the `expansion.errors` rows `prepend_path_errors` splices in
/// (which is why that fn skips leading `pre-eval.*` entries) — and since
/// v0.4.3 (#1892) the `disable:` list reaches them through
/// `filter_suppressed` (exact id or `pre-eval` token; `disable: [all]`
/// leaves the row standing), while `severity_overrides:` /
/// `severity_profile:` DO re-stamp them (`SeverityStamp.apply` covers the
/// whole stream). The `path:` is the literal ".rigor.yml" upstream even
/// under `--config` or a `.rigor.dist.yml` discovery — the aggregator
/// hard-codes it.
fn pre_eval_not_found_rows(
    cfg: &Config,
    profile: severity::Profile,
    user_overrides: &[(String, severity::ResolvedSeverity)],
    bleeding_overrides: &[(&str, severity::ResolvedSeverity)],
) -> Findings {
    if cfg.pre_eval.is_empty()
        || rigor_rules::config_disables_pre_eval(&cfg.disable, "pre-eval.file-not-found")
    {
        return Vec::new();
    }
    // #1892/#1948: the `disable:` list reaches these rows — the exact id,
    // the `pre-eval` family token, or (since v0.4.4) `all`
    // (`config_disables_pre_eval`).
    let sev = match severity::resolve(
        "pre-eval.file-not-found",
        severity::ResolvedSeverity::Error,
        profile,
        user_overrides,
        bleeding_overrides,
        "pre-eval.file-not-found",
        None,
    ) {
        severity::ResolvedSeverity::Off => return Vec::new(),
        severity::ResolvedSeverity::Error => Severity::Error,
        severity::ResolvedSeverity::Warning => Severity::Warning,
        severity::ResolvedSeverity::Info => Severity::Info,
    };
    // The expanded stream's `.uniq` (`expand_pre_eval_entries`): a match two
    // entries produce — a glob and the same path spelled literally — earns
    // ONE row, at its first occurrence.
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut rows: Findings = Vec::new();
    for entry in &cfg.pre_eval {
        // `None` — a brace group or malformed pattern whose match set the
        // port cannot reproduce: the entry earns no row (declining).
        let Some(matches) = pre_eval::expand_entry_for_rows(entry) else {
            continue;
        };
        for path in matches {
            if !seen.insert(path.clone()) || std::path::Path::new(&path).is_file() {
                continue;
            }
            rows.push(Finding::run_level(
                0,
                ".rigor.yml".to_string(),
                Diagnostic {
                    rule_id: "pre-eval.file-not-found",
                    start_offset: 0,
                    end_offset: 0,
                    // `{path.inspect}` upstream — `{:?}` renders the same
                    // double-quoted string for a path.
                    message: format!(
                        "pre_eval entry not found: {path:?}. \
                         Pre-evaluation requires the file to exist on disk; \
                         remove the entry or create the file before \
                         re-running analysis."
                    ),
                    severity: sev,
                    source_family: "builtin",
                    receiver_type: None,
                    receiver_classes: None,

                    method_name: None,
                    project_definition_site: None,
                },
            ));
        }
    }
    rows
}

/// Issue #287: collect the failing RBS class names this file's
/// constant-receiver calls demand. The reference records demand inside
/// `RbsLoader#instance_definition` / `#singleton_definition`; the narrow,
/// certain port witness is syntactic: a static constant receiver of any call
/// (`Sub.new`, `Sub.make`, even a call to an undeclared class method) types
/// the class object and therefore builds the singleton definition. Bare
/// constant reads, `is_a?(Sub)` arguments and `Sub::X` paths are not calls on
/// the class object and deliberately do not count.
///
/// Lexical nesting is honoured for the simple resolution shapes (`Sub` inside
/// `module Ns` can name `Ns::Sub`); anything ambiguous simply does not join
/// the demanded set, which is the safe coverage-loss side.
fn definition_build_demanded_in_file(
    ast: &rigor_parse::LoweredAst,
    failing: &std::collections::HashSet<&'static str>,
    index: &CoreIndex,
    ruby_defined_leaves: &std::collections::HashSet<String>,
) -> std::collections::BTreeSet<&'static str> {
    use rigor_parse::Node;

    if failing.is_empty() {
        return std::collections::BTreeSet::new();
    }
    let scopes = rigor_infer::lexical_scopes(ast);
    let rbs_knows = |name: &str| {
        index.knows_qualified_class(name) || index.knows_class(name) || index.constant_type(name).is_some()
    };
    let resolve_failing = |written: &str, prefix: &[String]| -> Option<&'static str> {
        // Innermost lexical scope outward, then the root spelling.
        // `lexical_scopes` entries are `Module.nesting` segments; a segment may
        // itself contain `::` (`class A::B`), which joining preserves.
        for depth in (0..=prefix.len()).rev() {
            let candidate = if depth == 0 {
                written.to_string()
            } else {
                format!("{}::{written}", prefix[..depth].join("::"))
            };
            let Some(&hit) = failing.get(candidate.as_str()) else {
                continue;
            };
            if depth == prefix.len() {
                return Some(hit);
            }
            // An OUTER-scope hit stands only when no nearer constant can
            // shadow the head segment: `module M; class Sub; end; Sub.new; end`
            // calls `M::Sub`, not the failing `::Sub`. Any Ruby definition of
            // the head anywhere in the project, or a nearer RBS name, declines.
            let head = written.split("::").next().unwrap_or(written);
            if ruby_defined_leaves.contains(head) {
                return None;
            }
            for nearer in depth + 1..=prefix.len() {
                if rbs_knows(&format!("{}::{head}", prefix[..nearer].join("::"))) {
                    return None;
                }
            }
            return Some(hit);
        }
        None
    };
    let prefix_at = |span: rigor_parse::Span| -> &[String] {
        scopes
            .iter()
            .filter(|(s, _)| s.0 <= span.0 && span.1 <= s.1)
            .min_by_key(|(s, _)| s.1 - s.0)
            .map(|(_, prefix)| prefix.as_slice())
            .unwrap_or(&[])
    };
    let mut out = std::collections::BTreeSet::new();
    for (_, node) in ast.iter() {
        let Node::Call { receiver: Some(recv), span: call_span, .. } = node else {
            continue;
        };
        let recv_node = ast.get(*recv);
        let Node::ConstantRead { name, dynamic_base, rooted, .. } = recv_node else {
            // rigor-rs#1320: a literal receiver types to its class, so a call
            // on it demands that class's instance definition on the reference
            // (`1.zork` demands `Integer`).
            let lit = match recv_node {
                Node::IntegerLit { .. } => "Integer",
                Node::FloatLit { .. } => "Float",
                Node::StringLit { .. } | Node::InterpolatedString { .. } => "String",
                Node::SymbolLit { .. } | Node::InterpolatedSymbol { .. } => "Symbol",
                Node::RegexpLit { .. } => "Regexp",
                Node::RationalLit { .. } => "Rational",
                Node::ImaginaryLit { .. } => "Complex",
                Node::NilLit { .. } => "NilClass",
                Node::TrueLit { .. } => "TrueClass",
                Node::FalseLit { .. } => "FalseClass",
                Node::ArrayLit { .. } => "Array",
                Node::HashLit { .. } => "Hash",
                Node::Range { .. } => "Range",
                _ => continue,
            };
            if let Some(&hit) = failing.get(lit) {
                out.insert(hit);
            }
            continue;
        };
        if *dynamic_base || name.is_empty() {
            continue;
        }
        let written = name.strip_prefix("::").unwrap_or(name);
        if *rooted {
            if let Some(&hit) = failing.get(written) {
                out.insert(hit);
            }
            continue;
        }
        if let Some(hit) = resolve_failing(written, prefix_at(*call_span)) {
            out.insert(hit);
        }
    }

    // A Ruby class body with a method-bearing member demands the class's
    // instance definition upstream even without a `.new` call: typing the
    // method/attribute definition binds `self`. A bare reopening does not.
    // Only direct body members count; a nested class's methods are not the
    // outer class's surface.
    for (_, node) in ast.iter() {
        let Node::ClassDef { name, rooted, self_anchored, body, span, .. } = node else {
            continue;
        };
        if *self_anchored || name.is_empty() {
            continue;
        }
        let member_demands = body.iter().any(|&child| match ast.get(child) {
            Node::Definition { .. } => true,
            Node::Call { receiver: None, method, .. }
                if matches!(method.as_str(), "attr_reader" | "attr_writer" | "attr_accessor") =>
            {
                true
            }
            // `private def x` / `public def x` wrap the definition in one
            // direct visibility call.
            Node::Call { receiver: None, method, args, .. }
                if matches!(method.as_str(), "private" | "public" | "protected" | "module_function") =>
            {
                args.iter().any(|&arg| matches!(ast.get(arg), Node::Definition { .. }))
            }
            _ => false,
        });
        if !member_demands {
            continue;
        }
        let written = name.strip_prefix("::").unwrap_or(name);
        if *rooted {
            if let Some(&hit) = failing.get(written) {
                out.insert(hit);
            }
            continue;
        }
        // `class Name` opens (or creates) the constant under the enclosing
        // cref only; it never resolves lexically outward, so
        // `module Outer; class Sub` is `Outer::Sub` even when `::Sub` fails.
        // A compound header (`class A::B`) resolves `A` lexically; decline it.
        if written.contains("::") {
            continue;
        }
        // The class's own lexical scope includes the class itself; the cref
        // is one nesting level outward.
        let prefix = prefix_at(*span);
        let outer = &prefix[..prefix.len().saturating_sub(1)];
        let qualified = if outer.is_empty() {
            written.to_string()
        } else {
            format!("{}::{written}", outer.join("::"))
        };
        if let Some(&hit) = failing.get(qualified.as_str()) {
            out.insert(hit);
        }
    }
    out
}

/// `files`: the expanded `.rb` file list to ANALYZE (one work item per entry,
/// duplicates kept). `argv_roots`: the path arguments as the user wrote them,
/// or `None` when the run's roots came from the config `paths:` fallback —
/// the reference's `widen_discovery_to_project?` gate (`paths !=
/// configuration.paths`) is then unconditionally false and discovery never
/// widens beyond the analyzed set (bare `check`, and `baseline` without
/// positionals — the reference's baseline always analyzes `paths:`).
fn analyze_files<P: PathText>(
    files: &[P],
    argv_roots: Option<&[P]>,
    cfg: &Config,
    verb: &str,
    folder: Option<&(dyn rigor_infer::RubyFolder + Sync)>,
    bleeding_edge: &config::BleedingEdgeSelector,
    ref_has_files: bool,
) -> AnalysisOutcome {
    analyze_files_impl(
        files,
        argv_roots,
        cfg,
        verb,
        folder,
        bleeding_edge,
        ref_has_files,
        true,
    )
}

/// [`analyze_files`] for `check`, which models the reference's `--no-cache`
/// run (the port has no persistent result cache): with no analysable files the
/// reference skips the environment build, so only the `rbs.coverage` parse of
/// the lockfile remains. The cacheable runner path (`diff`, `triage`,
/// `baseline`) builds the environment even over an empty file set and parses
/// twice.
fn analyze_files_no_cache<P: PathText>(
    files: &[P],
    argv_roots: Option<&[P]>,
    cfg: &Config,
    verb: &str,
    folder: Option<&(dyn rigor_infer::RubyFolder + Sync)>,
    bleeding_edge: &config::BleedingEdgeSelector,
    ref_has_files: bool,
) -> AnalysisOutcome {
    analyze_files_impl(
        files,
        argv_roots,
        cfg,
        verb,
        folder,
        bleeding_edge,
        ref_has_files,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn analyze_files_impl<P: PathText>(
    files: &[P],
    argv_roots: Option<&[P]>,
    cfg: &Config,
    verb: &str,
    folder: Option<&(dyn rigor_infer::RubyFolder + Sync)>,
    bleeding_edge: &config::BleedingEdgeSelector,
    ref_has_files: bool,
    cached_runner: bool,
) -> AnalysisOutcome {
    let file_texts: Vec<CliText> = files.iter().map(PathText::to_cli_text).collect();
    let argv_texts: Option<Vec<CliText>> =
        argv_roots.map(|roots| roots.iter().map(PathText::to_cli_text).collect());
    let files: &[CliText] = &file_texts;
    let argv_roots: Option<&[CliText]> = argv_texts.as_deref();
    let disable_matcher = cfg.disable_matcher();
    // ADR-8 "Severity profile" — the resolution inputs, computed once: the
    // configured profile, the user's per-rule/family overrides, and the merged
    // overrides of the ACTIVE bleeding-edge features (reference
    // `Configuration#bleeding_edge_severity_overrides`).
    let profile = cfg.severity_profile();
    let user_overrides = cfg.severity_overrides();
    let bleeding_overrides = bleeding_edge::severity_overrides_for(bleeding_edge);
    // Issue #2545 — the catalogue ids that cannot report in this run, for
    // `suppression.unused`'s token filter.
    let inactive_suppression_rules = severity::inactive_suppression_rules(cfg);
    // The reference's memoised rule-activation gate (`runner.rb`): the
    // `static.value-use.void` collector runs only when the rule's RESOLVED
    // severity is not `:off` — authored `:warning`, every shipped profile
    // `:off`, promoted by the `use-of-void-value` feature OR a user
    // `severity_overrides:` entry (the override alone resurrects it there,
    // and must here too). `disable:` still filters downstream as usual.
    let void_rule_active = severity::resolve(
        rigor_rules::STATIC_VALUE_USE_VOID,
        severity::ResolvedSeverity::Warning,
        profile,
        &user_overrides,
        &bleeding_overrides,
        rigor_rules::STATIC_VALUE_USE_VOID,
        None,
    ) != severity::ResolvedSeverity::Off;
    // ADR-25 — config-gated plugins. With no `plugins:` in `.rigor.yml` this is
    // byte-identical to `CoreIndex::new()` (empty list ⇒ default no-config path),
    // so the differential harness + default corpus run are unaffected. A named,
    // bundled plugin (e.g. `activesupport-core-ext`) reopens core classes with
    // its RBS selectors, suppressing the direct calls and enabling chained
    // witnesses — matching the reference, which loads plugins only from config.
    // Optional stage-timing breakdown (§9, "performance prototype" positioning).
    // `RIGOR_TIMING` (any value) prints a one-line per-stage breakdown to stderr
    // — invisible by default, so the differential harness (which never sets it)
    // and the byte-exact output are unaffected. `Instant::now()` is cheap; the
    // markers are unconditional but only formatted/emitted under the env gate.
    // The stage-1 line is further split into its `parse+lower` and `harvest`
    // components (issue #104) — those PER-FILE clock reads happen inside the
    // rayon closure and are therefore gated on this flag, not unconditional.
    // See `Stage1Times` for what each reported field means.
    let timing = std::env::var_os("RIGOR_TIMING").is_some();
    let t_start = std::time::Instant::now();

    // ADR-72: the effective plugin set = config `plugins:` + `Gemfile.lock`-gated
    // auto-detected overlays (bundler.auto_detect). Empty-Gemfile.lock projects
    // (incl. the config-less differential harness) get exactly the activating
    // `plugins:` entries. Issue #157: the resolution ALSO carries the loader's
    // run-level rows — `plugin_loader.load-error` for every entry whose
    // require/id/dup/config check fails (they lead the whole stream upstream,
    // ahead of `pre-eval.*`) — plus the plugins' own emitted rows (which land
    // after the per-file stream) and any stderr lines (`rigor-rbs-inline`'s
    // missing-`rbs/inline` warning).
    let root = std::path::Path::new(".");
    let plugin_resolution = cfg.plugin_resolution(root);
    for line in &plugin_resolution.stderr {
        eprintln!("{line}");
    }
    let (configured_plugins, overlay_plugins) = if files.is_empty() && !cached_runner {
        // The reference's uncached run skips the environment build with no
        // files; its one remaining lockfile parse is the coverage pass below.
        cfg.effective_plugin_sets_quiet(root)
    } else {
        cfg.effective_plugin_sets(root)
    };
    // The dependency dirs (bundle gem `sig/`, issue #171; rbs-collection gem
    // dirs) ride apart from `signature_paths:` so the `conforms-to` scan can
    // tell them apart (issue #129); every rule reads both.
    let core_root = cfg.validate_core_root().ok().flatten();
    let resolution_clean = plugin_resolution.load_errors.is_empty()
        && plugin_resolution.stderr.is_empty()
        && plugin_resolution.activated.len()
            == cfg.plugin_entries().iter().filter(|e| e.enabled).count();
    // Whether the reference's RBS load set is provably the one the port
    // models: no extra `libraries:`, no bundler/collection/includes surface,
    // no `core_root`, a clean plugin resolution and exact signature paths.
    // The `use` quarantine and its run-level row decline otherwise (a wildcard
    // namespace a library the port does not load would resolve upstream must
    // never be quarantined here).
    let rbs_env_exact = ref_has_files
        && cfg.target_ruby_supported()
        && cfg.pre_eval.is_empty()
        && core_root.is_none()
        && conformance_gate::lockfile_ok(root)
        && !root.join("rbs_collection.lock.yaml").exists()
        && cfg.collection_signature_dirs(root).is_empty()
        && !["libraries", "bundler", "includes", "rbs_collection", "dependencies"]
            .iter()
            .any(|k| cfg.declares_key(k))
        && !conformance_gate::bundle_sources_present(root, std::env::var_os("HOME").as_deref())
        && resolution_clean
        && cfg.explicit_signature_paths().is_none_or(|entries| {
            entries
                .iter()
                .all(|e| conformance_gate::signature_entry_ok(e, cfg.config_base_dir()))
        });
    let index = CoreIndex::for_project_overlays_gated(
        &configured_plugins,
        &overlay_plugins,
        &cfg.signature_dirs(),
        &cfg.dependency_signature_dirs(root),
        core_root.as_deref(),
        rbs_env_exact,
    );
    let t_index = std::time::Instant::now();
    // Each entry: a [`Finding`] (input-order key, path, line, column, diagnostic).
    let mut findings: Findings = Vec::new();
    let mut had_io_error = false;

    // PROJECT PASS (ADR-0023 cross-file): parse+lower+HARVEST every file first,
    // MERGE the harvests into ONE project-wide SourceIndex, then analyze each
    // file against it. Stages 1 (parse+lower+harvest) and 3 (analyze) are
    // file-INDEPENDENT and run on a rayon pool (§9, ADR-0006/0028); stage 2 (the
    // merge) is the serial barrier between them. Per-file panic isolation
    // (ADR-0016) is preserved at both parallel stages — each closure
    // `catch_unwind`s its own file.
    //
    // Determinism (the parity keystone): each parallel stage collects its
    // outcomes IN INPUT ORDER (`par_iter().map().collect()` preserves the source
    // order into the result Vec), and side effects — the stderr lines and the
    // findings pushes — are replayed by a SEQUENTIAL drain of that ordered Vec.
    // So the stderr stream, the findings order, and the final `sort_by_key` are
    // all byte-identical to the old serial loop; the pool is invisible in output.
    // The harvests inherit that contract: they are frozen before the merge
    // starts and merged in the SAME input order, which is normative (issue #92
    // — `SourceIndex::merge` must never sort).
    struct Prepared {
        order: usize,
        path: CliText,
        source: String,
        ast: rigor_parse::LoweredAst,
        comments: Vec<(usize, usize, String)>,
    }

    /// Per-file stage-1 component costs, for the `RIGOR_TIMING` split of the
    /// `stage1(parse+lower+harvest)` label into its two halves (issue #104).
    ///
    /// **What is measured, and why it is reported the way it is.** Stage 1 runs
    /// on rayon, so a per-file duration is CPU time on one worker, NOT wall
    /// time — summing them across 4 675 files yields a number several times
    /// larger than the stage's own wall clock, and quoting that sum as "what a
    /// harvest cache would save" would be wrong by exactly the parallel speedup.
    /// The line therefore reports three different things and labels them as
    /// such: the **summed** per-file harvest CPU (`harvest-cpu`), the **single
    /// worst** file's harvest (`harvest-cpu-max`, a floor on any wall
    /// contribution — one file's harvest cannot be split across threads), and
    /// the **amortized wall estimate** `harvest-cpu / threads`
    /// (`harvest-wall-amortized`), which is a MODEL — it assumes the harvest
    /// work distributes as evenly over the pool as the rest of stage 1 does.
    /// `stage1-ex-harvest` is stage 1's measured wall minus that estimate.
    /// A true marginal wall cost needs an A/B against a build that does the
    /// harvest a different number of times; the model is the honest in-process
    /// approximation, not a substitute for it.
    ///
    /// Excluded / unreadable / unparseable files produce no `Prepared`, so they
    /// contribute to neither sum — which is the right domain, since those files
    /// have no harvest for a cache to serve either.
    #[derive(Clone, Copy, Default)]
    struct Stage1Times {
        /// Read + ERB sniff + parse + lower, i.e. everything a cache hit must
        /// still pay (the AST is required by merge M3 and by stage 3).
        parse_lower: std::time::Duration,
        /// `SourceIndex::harvest` alone — the one call a per-file harvest cache
        /// could skip.
        harvest: std::time::Duration,
    }

    // STAGE 1 (file-parallel): read + parse + lower + harvest. A closure never
    // mutates shared state — it returns a self-contained outcome that the serial
    // drain below turns into the same eprintln / push the serial loop did.
    enum Stage1 {
        Excluded,
        IncompleteDiscovery,
        /// The lowered file plus its per-file [`rigor_infer::Harvest`], kept
        /// side by side so the serial drain can fill the two index-aligned Vecs.
        /// The harvest is BOXED to keep this variant close to the others in size
        /// (`clippy::large_enum_variant`); one allocation per file, in parallel.
        /// The third field is the `RIGOR_TIMING` component split (all-zero when
        /// the env gate is unset).
        Prepared(Prepared, Box<rigor_infer::Harvest>, Stage1Times),
        /// A discovery-ONLY file (upstream #684): parsed, lowered and
        /// harvested into the project index, but never analyzed — it
        /// contributes no findings.
        Discovery {
            path: CliText,
            ast: rigor_parse::LoweredAst,
            harvest: Box<rigor_infer::Harvest>,
            times: Stage1Times,
        },
        /// A file whose read failed with an OS error (directory `*.rb`,
        /// dangling symlink, symlink loop, permission denied): the reference
        /// folds these into the per-file diagnostic stream as ruleless error
        /// rows at 1:1 (issue #1215).
        ReadError { order: usize, path: CliText, diag: Diagnostic },
        /// A read failure with no OS errno (invalid UTF-8, ...): keep the
        /// pre-existing stderr-only path.
        IoError { path: CliText, msg: String },
        /// A file Prism could not parse: NOT analysed (see the guard below),
        /// but its parse errors are reported, one diagnostic per raw Prism
        /// error. The source rides along so the serial drain can resolve each
        /// byte offset to a line/column exactly as every other finding does.
        ParseErrors { order: usize, path: CliText, source: String, diags: Vec<Diagnostic> },
        Panic { order: usize, path: CliText, msg: String },
        /// Nested past the depth bound (rigor-rs#412): skipped the way a
        /// panicked file is (the `internal-error` finding, no harvest), but
        /// worded as the deliberate refusal it is.
        TooDeep { order: usize, path: CliText, msg: String },
    }

    /// The two outcomes of the panic-isolated parse+lower closure: a file that
    /// parsed (and is lowered), or one that did not (and carries its parse
    /// errors instead). Replaces the earlier `Option`, whose `None` conflated
    /// "unparseable" with "nothing to report".
    enum Lowered {
        Parsed(rigor_parse::LoweredAst, Vec<(usize, usize, String)>),
        Unparseable(Vec<Diagnostic>),
        /// Nested past the depth bound (rigor-rs#412): see `Stage1::TooDeep`.
        TooDeep(String),
    }

    /// One stage-1 work item: `order`/`analyze` mark the analyzed files
    /// (keyed by their position in `files`); `analyze == false` items are
    /// discovery-only.
    struct WorkItem {
        order: usize,
        path: CliText,
        analyze: bool,
    }

    // Upstream #684 — `widen_discovery_to_project?` /
    // `project_discovery_expansion`: when the run targets an explicit file
    // list, the cross-file DISCOVERY pass still walks
    // `expand_paths(configuration.paths | argv)` — `rigor check a.rb`
    // sees `class String; attr_accessor :zz` in an unlisted `lib/ext.rb`,
    // so a project-declared method suppresses identically whether or not
    // its file was named.
    //
    // The ANALYZED side is the argv expansion VERBATIM — one work item per
    // `files` entry, each with its own `order` slot, exactly as the
    // reference's `expand_paths(argv)` keeps duplicates: `check a.rb a.rb`
    // analyzes twice, and an argv file that also sits under `paths:` still
    // reports at its argv position (`check lib lib/a.rb` → a,b,c,a).
    //
    // The widening gate is the reference's, verbatim:
    // `widened.files.size > expansion.files.size`, where `widened` expands
    // the ROOT-LEVEL union `configuration.paths | argv`. Repeated argv
    // strings dedup out of the union, so `check a.rb a.rb`'s widened set
    // ([lib…, a.rb]) is the same size as its expansion and discovery does
    // NOT widen — oracle-visible: the `Foo` decl in `lib/` stays unseen and
    // `Foo.new.bar.upcase` goes silent where a single `check a.rb` (widened
    // strictly larger) resolves `bar` and fires on `Integer#upcase`. And
    // `argv_roots == None` — the `paths:` fallback (bare `check`, bare
    // `baseline`) — means `paths == configuration.paths` upstream, which is
    // `widen_discovery_to_project?` false: no discovery items at all.
    //
    // Files the widened expansion adds BEYOND the analyzed set are appended
    // as discovery-only items: parsed + lowered + harvested into the
    // project index but producing no findings (the reference's discovery is
    // a parse pass, not an analysis).
    // rigor-rs#185 — the expanded `configuration.paths | argv` set in the
    // reference's walk order, `None` for a run without path arguments. Read
    // after the merge to resolve which file first defines each `(owner,
    // method)` slot.
    let mut widened_discovery: Option<Vec<CliText>> = None;
    let analyzed_paths: std::collections::HashSet<&CliText> = files.iter().collect();
    let mut worklist: Vec<WorkItem> = Vec::with_capacity(files.len());
    for (i, p) in files.iter().enumerate() {
        worklist.push(WorkItem {
            order: i,
            path: p.clone(),
            analyze: true,
        });
    }
    if let Some(argv_roots) = argv_roots {
        // `configuration.paths | paths` — a ROOT-level ORDERED-SET union: the
        // receiver's own repeats dedup out too (`paths: [lib, lib]` and the
        // `File.expand_path`-identical `[./lib, lib/]` are ONE root upstream),
        // and so do repeat argv strings.
        let mut union_roots: Vec<CliText> = Vec::new();
        for root in effective_config_paths(cfg)
            .into_iter()
            .map(CliText::from_string)
            .chain(argv_roots.iter().cloned())
        {
            if !union_roots.contains(&root) {
                union_roots.push(root);
            }
        }
        let union_root_refs: Vec<&CliText> = union_roots.iter().collect();
        // Both sides of `widened.files.size > expansion.files.size` are the
        // post-`reject_excluded` expansions — the same exclusion-aware
        // expansion `files` itself came through, so a directory hit matching
        // `BUILTIN_EXCLUDES + exclude:` (exact `File.fnmatch?`, no flags)
        // never counts and never becomes a discovery item. The `expansion`
        // side re-expands `argv_roots` rather than reading `files.len()`
        // because exclusion needs the dir-vs-file provenance only the roots
        // carry. Expansion errors on the discovery side are dropped, exactly
        // as `project_discovery_expansion` only reads `widened[:files]`.
        let excludes = exclude_set(cfg);
        let widened_files: Vec<CliText> =
            expand_check_paths_excluding(&union_root_refs, &excludes).0;
        let expanded_files: Vec<CliText> =
            expand_check_paths_excluding(argv_roots, &excludes).0;
        widened_discovery = Some(widened_files.clone());
        if widened_files.len() > expanded_files.len() {
            for path in widened_files {
                if analyzed_paths.contains(&path) {
                    continue;
                }
                worklist.push(WorkItem {
                    order: usize::MAX,
                    path,
                    analyze: false,
                });
            }
        }
    }

    let stage1: Vec<Stage1> = worklist
        .par_iter()
        .map(|item| {
            let order = item.order;
            let path = &item.path;
            // `RIGOR_TIMING` component split: the clock is read ONLY under the
            // env gate, so an unset `RIGOR_TIMING` costs one already-hot
            // predicted branch per file and zero clock reads — the same
            // "invisible by default" contract the stage markers have.
            let t_file = timing.then(std::time::Instant::now);
            // No `exclude:` check here — exclusion is settled by
            // `expand_check_paths_excluding` before this worklist exists:
            // analyzed items arrive already past `reject_excluded` (directory
            // entries) or verbatim (explicit `.rb` roots the reference never
            // filters), and discovery items came through the same filtered
            // expansion. Re-matching patterns per-file here is how the old
            // `glob::Pattern` gate dropped `a/**/b`-adjacent and explicit
            // `exclude:`d roots the reference analyzes (issue #201).
            let source = match std::fs::read_to_string(path.as_path()) {
                Ok(s) => s,
                Err(e) => {
                    // A discovery-only file contributes nothing on a read
                    // failure — no finding, no stderr line.
                    return if item.analyze {
                        match read_error_diagnostic(path.as_str(), &e) {
                            Some(diag) => Stage1::ReadError {
                                order,
                                path: path.clone(),
                                diag,
                            },
                            None => Stage1::IoError {
                                path: path.clone(),
                                msg: e.to_string(),
                            },
                        }
                    } else {
                        Stage1::IncompleteDiscovery
                    };
                }
            };
            // Skip ERB templates (`.rb` generator templates using `<%= … %>`):
            // Prism's error recovery yields a garbage AST the structural rules
            // over-fire on. Matches the reference's ErbTemplateDetector (real-
            // corpus FP audit: jbuilder/redmine generator templates).
            if rigor_parse::looks_like_erb_template(source.as_bytes()) {
                return Stage1::Excluded;
            }
            let source_bytes = source.as_bytes().to_vec();
            let lowered = panic::catch_unwind(AssertUnwindSafe(|| {
                // The depth bound comes first, before any walker and before
                // the parse-error branch, so a refused tree is never walked,
                // nor dropped on this stack (rigor-rs#412).
                let result = match parse_bounded(&source_bytes) {
                    Ok(result) => result,
                    Err(too_deep) => return Lowered::TooDeep(too_deep.message()),
                };
                // A file Prism could not parse is analysed by NEITHER tool. The
                // reference's `analyze_file_body` returns its parse diagnostics
                // and never reaches `ScopeIndexer.index`, so every semantic rule
                // is off for that file; Prism's error recovery invents bindings
                // (`def f int a, int b` recovers as a body referencing a
                // never-bound `b`) that the rules then over-fire on. Skipping
                // the file entirely — index included, matching the reference's
                // dependency walker — is the FP-safe match. rigor-rs emits no
                // parse diagnostics of its own, so the file falls silent: a
                // coverage gap against the reference's `rule: null` errors, not
                // a false positive.
                //
                // The REPORTING half is separable from that skip, and is
                // ported: the reference's `analyze_file_body` returns
                // `parse_diagnostics(path, parse_result)` here — one
                // `error`-severity, `rule: nil` diagnostic per raw Prism error,
                // 1:1, no filtering and no dedupe — and rigor-rs now does too.
                // Without them `rigor check` answered `[]` and exited 0 on a
                // file it could not read, which a CI gate reads as clean.
                if result.errors().next().is_some() {
                    return Lowered::Unparseable(parse_diagnostics(&result));
                }
                // Issue #102: the AST carries the file's CANONICAL-path identity,
                // which is what the per-file constant gate compares. `check`
                // lowers each discovered path exactly once, so this is the same
                // partition the old per-`lower()` counter drew — but it is now a
                // property of the FILE, so a re-lowering (the LSP) and a
                // persisted harvest agree with it too.
                // Comments read the AST's line index (rigor-rs#642) so this
                // path does not scan the file a second time.
                let ast = lower_with_key(&result, FileKey::for_path(path.as_path()));
                let comments = rigor_parse::comment_lines(&result, &source_bytes, ast.line_index());
                Lowered::Parsed(ast, comments)
            }));
            match lowered {
                // A discovery-only file that cannot be parsed contributes no
                // harvest and no findings — the reference's discovery pass
                // likewise only consumes parsed sources.
                Ok(Lowered::Unparseable(diags)) if item.analyze => Stage1::ParseErrors {
                    order,
                    path: path.clone(),
                    source,
                    diags,
                },
                Ok(Lowered::Unparseable(_)) => Stage1::IncompleteDiscovery,
                Ok(Lowered::Parsed(ast, comments)) => {
                    // Issue #92: the per-file HARVEST — everything the project
                    // index derives from this file's AST + the already-frozen
                    // `CoreIndex` (ADR-0028 freezes it before any worker starts).
                    // It reads no other file and no accumulated index state, so
                    // it belongs here, in the parallel stage, and leaves stage 2
                    // with only the genuinely cross-file joins.
                    //
                    // Deliberately OUTSIDE the `catch_unwind` above: a harvest
                    // panic propagates out of the pool exactly as a
                    // `build_project` panic used to propagate out of stage 2,
                    // rather than silently degrading the file to an
                    // internal-error diagnostic and dropping it from the index.
                    let t_harvest = timing.then(std::time::Instant::now);
                    let harvest = Box::new(rigor_infer::SourceIndex::harvest(&ast, &index));
                    let times = Stage1Times {
                        parse_lower: match (t_file, t_harvest) {
                            (Some(a), Some(b)) => b - a,
                            _ => std::time::Duration::ZERO,
                        },
                        harvest: t_harvest.map_or(std::time::Duration::ZERO, |t| t.elapsed()),
                    };
                    if item.analyze {
                        Stage1::Prepared(
                            Prepared { order, path: path.clone(), source, ast, comments },
                            harvest,
                            times,
                        )
                    } else {
                        Stage1::Discovery {
                            path: path.clone(),
                            ast,
                            harvest,
                            times,
                        }
                    }
                }
                // A discovery-only file that panics the lowerer contributes
                // nothing — the same silent skip as an unparseable one.
                Err(panic_val) if item.analyze => Stage1::Panic {
                    order,
                    path: path.clone(),
                    msg: panic_message(&panic_val),
                },
                Err(_) => Stage1::IncompleteDiscovery,
                // Past the depth bound: like a panicked file, a discovery-only
                // one contributes nothing.
                Ok(Lowered::TooDeep(msg)) if item.analyze => {
                    Stage1::TooDeep { order, path: path.clone(), msg }
                }
                Ok(Lowered::TooDeep(_)) => Stage1::IncompleteDiscovery,
            }
        })
        .collect();

    // Drain stage-1 outcomes in input order: deterministic stderr + findings.
    // `prepared` and `harvests` stay INDEX-ALIGNED — both are pushed here, in
    // input order, and nothing reorders either afterwards.
    let mut prepared: Vec<Prepared> = Vec::new();
    // Discovery-only ASTs (upstream #684), kept alive through the stage-2
    // merge; `harvests` stays in WORKLIST order (argv files first, then the
    // config-`paths:` extras), so `merge_entries[i]` says which vec
    // `harvests[i]`'s AST lives in.
    let mut discovery_asts: Vec<rigor_parse::LoweredAst> = Vec::new();
    // Index-aligned with `discovery_asts`: the path each was read from.
    let mut discovery_paths: Vec<CliText> = Vec::new();
    enum MergeAst {
        Prepared(usize),
        Discovery(usize),
    }
    let mut merge_entries: Vec<MergeAst> = Vec::new();
    let mut harvests: Vec<rigor_infer::Harvest> = Vec::new();
    // `RIGOR_TIMING` accumulators — folded into the drain that already runs, so
    // the split costs no extra pass and nothing inside the parallel region.
    let mut pl_cpu = std::time::Duration::ZERO;
    let mut hv_cpu = std::time::Duration::ZERO;
    let mut hv_cpu_max = std::time::Duration::ZERO;
    let mut incomplete_discovery = false;
    for outcome in stage1 {
        incomplete_discovery |= !matches!(
            outcome,
            Stage1::Excluded | Stage1::Prepared(..) | Stage1::Discovery { .. }
        );
        match outcome {
            Stage1::Excluded | Stage1::IncompleteDiscovery => {}
            Stage1::Prepared(p, h, t) => {
                pl_cpu += t.parse_lower;
                hv_cpu += t.harvest;
                hv_cpu_max = hv_cpu_max.max(t.harvest);
                prepared.push(p);
                harvests.push(*h);
                merge_entries.push(MergeAst::Prepared(prepared.len() - 1));
            }
            Stage1::Discovery { path, ast, harvest, times } => {
                pl_cpu += times.parse_lower;
                hv_cpu += times.harvest;
                hv_cpu_max = hv_cpu_max.max(times.harvest);
                discovery_paths.push(path);
                discovery_asts.push(ast);
                harvests.push(*harvest);
                merge_entries.push(MergeAst::Discovery(discovery_asts.len() - 1));
            }
            Stage1::ParseErrors { order, path, source, diags } => {
                // Pushed straight into `findings`, bypassing stage 3 — which is
                // exactly what the reference does. Its `analyze_file_body`
                // RETURNS `parse_diagnostics` before any rule runs, and both
                // downstream filters short-circuit on a nil rule anyway:
                // `SeverityStamp.stamp` ("return diagnostic if
                // diagnostic.rule.nil?") and `filter_suppressed` ("Diagnostics
                // with `rule == nil` … are NEVER suppressed — they represent
                // failures the user cannot silence away"). So a parse error is
                // not re-stamped by `severity_profile:`, not silenced by
                // `disable:`, and not silenced by a `# rigor:disable` marker.
                let lines = rigor_parse::LineIndex::new(source.as_bytes());
                for diag in diags {
                    let (line, column) = lines.line_col(diag.start_offset);
                    findings.push(Finding { order, path: path.clone(), line, column, diag });
                }
            }
            Stage1::ReadError { order, path, diag } => {
                findings.push(Finding::run_level(order, path, diag));
            }
            Stage1::IoError { path, msg } => {
                let mut line = RawText::from_str("rigor ");
                line.push_str(verb);
                line.push_str(": cannot read ");
                line.push_cli(&path);
                line.push_str(&format!(": {msg}\n"));
                line.write_stderr();
                had_io_error = true;
            }
            Stage1::Panic { order, path, msg } => {
                eprintln!("{}", internal_panic_line(verb, path.as_str(), &msg));
                findings.push(Finding::run_level(order, path, internal_error_diag(msg)));
            }
            Stage1::TooDeep { order, path, msg } => {
                eprintln!("{}", depth_skip_line(verb, path.as_str(), &msg));
                findings.push(Finding::run_level(order, path, depth_refusal_diag(msg)));
            }
        }
    }

    let t_stage1 = std::time::Instant::now();

    // STAGE 2 (serial barrier): MERGE the per-file harvests into ONE
    // project-wide source index. This is the cross-file join — it must see every
    // file's harvest, and it still takes the ASTs because two merge-resident
    // passes walk them (tier-4b return typing and the interprocedural literal
    // fold; issue #92 §5). The pairing is positional in WORKLIST order:
    // `harvests[i]` was harvested from the AST `merge_entries[i]` names (a
    // `prepared` entry for analyzed files, a `discovery_asts` entry for the
    // discovery-only ones).
    let mut harvests_iter = harvests.into_iter();
    let files: Vec<(rigor_infer::Harvest, &rigor_parse::LoweredAst)> = merge_entries
        .iter()
        .map(|entry| {
            let harvest = harvests_iter.next().expect("merge_entries is harvest-aligned");
            let ast = match entry {
                MergeAst::Prepared(i) => &prepared[*i].ast,
                MergeAst::Discovery(i) => &discovery_asts[*i],
            };
            (harvest, ast)
        })
        .collect();
    let mut project_source =
        rigor_infer::SourceIndex::merge_with_pre_eval(&files, &index, pre_eval::load(&cfg.pre_eval));
    project_source.set_pre_eval_declared(!cfg.pre_eval.is_empty());
    {
        // rigor-rs#185 — `merge_discovered_defs`'s first-seen `"path:line"`
        // follows the DISCOVERY walk, not the merge's worklist order (argv
        // files first): a widened run walks `configuration.paths | argv`
        // expanded, spelling an analysed file as its argument
        // (`discovery_files`, whose `to_h` keeps the LAST spelling of a
        // repeated file) and a configured one as its absolute path; an
        // unwidened run walks the analysed expansion, each file once under
        // its first spelling (`once_each`). Files compare by
        // `File.absolute_path`, and so does the widening decision
        // (`project_discovery_expansion`: the deduplicated widened set must
        // outnumber the deduplicated analysed one, #1556).
        let cwd = std::env::current_dir().unwrap_or_default();
        let absolute = |p: &CliText| config::lexical_absolute(p.as_path(), &cwd);
        let mut merged: std::collections::HashMap<std::path::PathBuf, usize> =
            std::collections::HashMap::new();
        for (i, entry) in merge_entries.iter().enumerate() {
            let path = match entry {
                MergeAst::Prepared(j) => &prepared[*j].path,
                MergeAst::Discovery(j) => &discovery_paths[*j],
            };
            merged.entry(absolute(path)).or_insert(i);
        }
        // The analysed expansion, in argument order (the worklist's analysed
        // items are `files` verbatim; `files` itself is shadowed by the merge
        // input above).
        let analysed: Vec<&CliText> =
            worklist.iter().filter(|w| w.analyze).map(|w| &w.path).collect();
        let mut seen = std::collections::HashSet::new();
        let mut order: Vec<(usize, &CliText)> = Vec::new();
        let distinct = |paths: &mut dyn Iterator<Item = &CliText>| {
            paths.map(absolute).collect::<std::collections::HashSet<_>>().len()
        };
        let widened = widened_discovery.as_ref().filter(|w| {
            distinct(&mut w.iter()) > distinct(&mut analysed.iter().copied())
        });
        match widened {
            Some(widened) => {
                let spelling: std::collections::HashMap<std::path::PathBuf, &CliText> =
                    analysed.iter().map(|p| (absolute(p), *p)).collect();
                for p in widened {
                    let abs = absolute(p);
                    if !seen.insert(abs.clone()) {
                        continue;
                    }
                    if let Some(&i) = merged.get(&abs) {
                        order.push((i, spelling.get(&abs).copied().unwrap_or(p)));
                    }
                }
            }
            None => {
                for &p in &analysed {
                    let abs = absolute(p);
                    if !seen.insert(abs.clone()) {
                        continue;
                    }
                    if let Some(&i) = merged.get(&abs) {
                        order.push((i, p));
                    }
                }
            }
        }
        project_source.resolve_def_sources(
            order.into_iter().map(|(i, p)| (i, p.as_str())),
        );
    }
    if incomplete_discovery {
        project_source.mark_constant_census_incomplete();
    }
    // `libraries: [prime]` activates a gated vendored feature the same as a
    // source `require "prime"` — `RequiredFeatures.tokens(features,
    // configured_libraries)` (rigor-rs#463).
    for lib in cfg.libraries() {
        if rigor_parse::GATED_FEATURES.contains(&lib.as_str()) {
            project_source.add_required_feature(lib);
        }
    }
    let t_stage2 = std::time::Instant::now();

    // STAGE 3 (file-parallel): analyze each file against the shared, now-frozen
    // `index` + `project_source` (read-only, `Sync`) with a FRESH per-file
    // `Interner`. Each closure produces its file's post-suppression findings —
    // and, on a panic, the synthetic internal-error finding plus a DEFERRED
    // stderr line — all order-keyed, so the serial drain replays them in order.
    struct Stage3 {
        findings: Findings,
        /// `(path, msg)` for a panic's deferred (in-order) stderr line.
        panic: Option<(CliText, String)>,
        /// Issue #287: failing RBS classes this file's constant-receiver calls
        /// certainly caused the reference to build.
        definition_demanded: std::collections::BTreeSet<&'static str>,
    }
    let definition_failing: std::collections::HashSet<&'static str> = index
        .definition_build_facts()
        .failures
        .keys()
        .copied()
        .collect();
    // The last segment of every constant the project's Ruby defines (class /
    // module headers and constant writes): a nearer definition can shadow a
    // failing class's outer-scope resolution.
    let ruby_defined_leaves: std::collections::HashSet<String> = if definition_failing.is_empty() {
        std::collections::HashSet::new()
    } else {
        let leaf = |n: &str| n.rsplit("::").next().unwrap_or(n).to_string();
        let mut leaves = std::collections::HashSet::new();
        for p in &prepared {
            for (_, node) in p.ast.iter() {
                match node {
                    rigor_parse::Node::ClassDef { name, .. } | rigor_parse::Node::ModuleDef { name, .. } => {
                        leaves.insert(leaf(name));
                    }
                    _ => {}
                }
            }
            for w in p.ast.const_writes() {
                leaves.insert(leaf(&w.name));
            }
        }
        leaves
    };
    let stage3: Vec<Stage3> = prepared
        .par_iter()
        .map(|p| {
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                let mut interner = Interner::new();
                let mut diags = analyze_with_source_and_folder(
                    &p.ast, &mut interner, &index, &project_source, folder,
                );
                // `flow.shadowed-rescue-clause` (v0.3.0): its own pass over the
                // begin/rescue clause chains, needing the raw source text (RAW
                // exception slices + earlier-clause line numbers). Produced BEFORE
                // suppression / `disable:` filtering, exactly like the call rules.
                diags.extend(rigor_rules::shadowed_rescue_diagnostics(
                    &p.ast, &index, &project_source, &p.source,
                ));
                // `static.value-use.void` (ADR-100) — behind the
                // `use-of-void-value` bleeding-edge feature; produced BEFORE
                // suppression filtering like every check rule.
                if void_rule_active {
                    diags.extend(rigor_rules::void_value_use_diagnostics(
                        &p.ast,
                        &mut interner,
                        &index,
                        &project_source,
                    ));
                }
                // rigor-rs#328 — the reference emits each file's diagnostics
                // grouped by RULE STAGE (the converged walk's rows, then each
                // collector's in `COLLECTOR_DIAGNOSTIC_BUILDERS` order), not
                // positionally. `analyze_*` returns its stages in that order;
                // a stable sort by `emission_stage` slots the caller-side rows
                // (`static.value-use.void`, `flow.shadowed-rescue-clause`)
                // into theirs.
                diags.sort_by_key(|d| rigor_rules::emission_stage(d.rule_id));
                // ADR-47 WD5 (upstream #627) — the dead arm of a decidable
                // version guard reports nothing: it cannot run on the Ruby being
                // checked with, so a diagnostic there is a false positive.
                // Applied AFTER every type/flow rule and BEFORE `suppression.*`
                // joins the list (which stays reportable inside a dead arm).
                let demanded = definition_build_demanded_in_file(
                    &p.ast,
                    &definition_failing,
                    &index,
                    &ruby_defined_leaves,
                );
                // Issue #2545 — every row produced for the file BEFORE the
                // dead-arm filter (and the marker rows below) is what a marker
                // is credited with.
                let produced: Vec<(usize, &'static str)> = {
                    let lines = p.ast.line_index();
                    diags
                        .iter()
                        .map(|diag| (lines.line(diag.start_offset), diag.rule_id))
                        .collect()
                };
                (
                    rigor_rules::filter_dead_version_guard_arms(diags, &p.ast),
                    demanded,
                    produced,
                )
            }));
            match result {
                Ok((mut diags, definition_demanded, mut produced)) => {
                    // Suppression-marker surveillance (`suppression.unknown-rule` /
                    // `suppression.empty`) is produced into the SAME list BEFORE
                    // `filter_suppressed`, so a marker can suppress its own complaint.
                    let marker_rows = rigor_rules::suppression_marker_diagnostics(&p.comments);
                    {
                        let lines = p.ast.line_index();
                        for row in &marker_rows {
                            produced.push((lines.line(row.start_offset), row.rule_id));
                        }
                    }
                    diags.extend(marker_rows);
                    // The AST's line index (rigor-rs#642 / #636): every offset
                    // below resolves by binary search, not by an O(prefix) walk
                    // per diagnostic, and without a second file scan.
                    let lines = p.ast.line_index();
                    let with_lines: Vec<(usize, Diagnostic)> = diags
                        .into_iter()
                        .map(|diag| (lines.line(diag.start_offset), diag))
                        .collect();
                    let mut kept = rigor_rules::filter_suppressed(with_lines, &p.comments);
                    // Issue #2545 — `suppression.unused` is joined AFTER the
                    // filter, which a blanket token must not reach.
                    let unused = rigor_rules::unused_suppression_diagnostics_for_file(
                        &p.ast,
                        &p.comments,
                        &produced,
                        Some(&inactive_suppression_rules),
                    );
                    kept.extend(
                        unused
                            .into_iter()
                            .map(|diag| (lines.line(diag.start_offset), diag)),
                    );
                    let mut local = Vec::new();
                    for (_line, mut diag) in kept {
                        // Config `disable:` — drop diagnostics whose rule matches the
                        // expanded disable set (the internal-error sentinel never matches).
                        if disable_matcher.suppresses(diag.rule_id) {
                            continue;
                        }
                        // SeverityStamp (reference `severity_stamp.rb`, ADR-8
                        // "Severity profile"): re-stamp from the profile +
                        // overrides and DROP a `:off` resolution. The
                        // internal-error sentinel bypasses (the reference's
                        // `rule.nil?` short-circuit — a per-file panic must
                        // never be silenced by configuration). The stamp input
                        // is the emitted severity; every catalogued rule is in
                        // all three profile tables, so the authored-fallback
                        // arm is only ever consulted for ids outside them.
                        if diag.rule_id != "internal-error" {
                            let current = match diag.severity {
                                rigor_rules::Severity::Error => severity::ResolvedSeverity::Error,
                                rigor_rules::Severity::Warning => {
                                    severity::ResolvedSeverity::Warning
                                }
                                rigor_rules::Severity::Info => severity::ResolvedSeverity::Info,
                            };
                            match severity::resolve(
                                diag.rule_id,
                                current,
                                profile,
                                &user_overrides,
                                &bleeding_overrides,
                                diag.rule_id,
                                None,
                            ) {
                                severity::ResolvedSeverity::Off => continue,
                                severity::ResolvedSeverity::Error => {
                                    diag.severity = rigor_rules::Severity::Error;
                                }
                                severity::ResolvedSeverity::Warning => {
                                    diag.severity = rigor_rules::Severity::Warning;
                                }
                                severity::ResolvedSeverity::Info => {
                                    diag.severity = rigor_rules::Severity::Info;
                                }
                            }
                        }
                        let (line, column) = lines.line_col(diag.start_offset);
                        local.push(Finding {
                            order: p.order,
                            path: p.path.clone(),
                            line,
                            column,
                            diag,
                        });
                    }
                    Stage3 { findings: local, panic: None, definition_demanded }
                }
                Err(panic_val) => {
                    let msg = panic_message(&panic_val);
                    let finding = Finding::run_level(
                        p.order,
                        p.path.clone(),
                        internal_error_diag(msg.clone()),
                    );
                    Stage3 {
                        findings: vec![finding],
                        panic: Some((p.path.clone(), msg)),
                        definition_demanded: std::collections::BTreeSet::new(),
                    }
                }
            }
        })
        .collect();

    // Drain stage-3 outcomes in input order: deterministic stderr + findings.
    let mut definition_demanded = std::collections::BTreeSet::new();
    let mut definition_stage_panicked = false;
    for s3 in stage3 {
        if let Some((path, msg)) = &s3.panic {
            eprintln!("{}", internal_panic_line(verb, path.as_str(), msg));
            definition_stage_panicked = true;
        }
        definition_demanded.extend(s3.definition_demanded);
        findings.extend(s3.findings);
    }

    let t_stage3 = std::time::Instant::now();

    // Restore input order (stage-1 panics and stage-3 findings interleave by order).
    findings.sort_by_key(|f| f.order);

    // The leading run-level span, in upstream `pre_file_diagnostics` order:
    // `plugin_loader.load-error` rows FIRST, then the `pre-eval.*` stream
    // (`pre_eval_not_found_rows`), then (streams the port does not carry)
    // and finally `expansion.errors` — which `prepend_path_errors` splices
    // in after the leading run-level rows. `SeverityStamp` DOES cover
    // load-error rows upstream — a `severity_overrides:` key resolves them by
    // qualified id (`plugin_loader.load-error`), bare rule (`load-error`) or
    // family — while `disable:` never reaches them (the `plugin_loader`
    // family fails `plugin_row_disabled?`'s `plugin.` prefix test). What the
    // earlier oracle probe actually showed — `plugin_loader: "off"` leaves
    // the row at :error — is a MISS under those keys, not an exemption
    // (`plugin_loader` is a source family, not a key the row answers to).
    let mut run_rows: Findings = plugin_resolution
        .load_errors
        .iter()
        .filter_map(|row| {
            let stamped = stamp_plugin_row(row, profile, &user_overrides, &bleeding_overrides)?;
            Some(Finding::run_level(
                0,
                ".rigor.yml".to_string(),
                Diagnostic {
                    rule_id: row.rule_id,
                    start_offset: 0,
                    end_offset: 0,
                    message: row.message.clone(),
                    severity: stamped,
                    source_family: row.source_family,
                    receiver_type: None,
                    receiver_classes: None,

                    method_name: None,
                    project_definition_site: None,
                },
            ))
        })
        .collect();

    run_rows.extend(pre_eval_not_found_rows(
        cfg,
        profile,
        &user_overrides,
        &bleeding_overrides,
    ));
    run_rows.append(&mut findings);
    findings = run_rows;

    // `plugin_run_emission_diagnostics` upstream — the plugins' own
    // run-scoped rows land AFTER the per-file stream (and before the
    // `conforms-to` rows): `plugin.<id>.load-error` file-probe disclosures.
    // v0.4.4 (#1953): `SeverityStamp` drops a plugin row whose qualified id
    // or `plugin.<id>` family is in `disable:` — never a bare id or `all`
    // (`rigor_rules::config_disables_plugin_row`). The stamp itself reaches
    // them too (#1985): a `severity_overrides:` key resolves by the qualified
    // id (`plugin.<id>.<rule>`), then the `plugin.<id>` family — never the
    // bare rule or a family wildcard (`stamp_plugin_row`).
    for row in plugin_resolution.emitted.iter().filter(|row| {
        !rigor_rules::config_disables_plugin_row(&cfg.disable, row.source_family, row.rule_id)
    }) {
        let Some(stamped) = stamp_plugin_row(row, profile, &user_overrides, &bleeding_overrides)
        else {
            continue;
        };
        findings.push(Finding::run_level(
            0,
            ".rigor.yml".to_string(),
            Diagnostic {
                rule_id: row.rule_id,
                start_offset: 0,
                end_offset: 0,
                message: row.message.clone(),
                severity: stamped,
                source_family: row.source_family,
                receiver_type: None,
                receiver_classes: None,

                method_name: None,
                project_definition_site: None,
            },
        ));
    }

    // Upstream #3837/#3860 — one run-level `rbs.coverage.quarantined-signature`
    // row, emitted when the project has a project signature root
    // (`project_signature_roots`: explicit `signature_paths:` or the
    // auto-discovered `sig/`) and the RBS environment is provably exact.
    // Positioned before `definition-build-failed` and the `conforms-to` rows,
    // matching the reference's row order.
    let project_sig_roots = cfg.has_project_signature_roots(
        &std::env::current_dir().unwrap_or_default(),
    );
    if verb == "check" && rbs_env_exact && project_sig_roots {
        if let Some(row) = cfg.config_display_path().and_then(|display| {
            quarantined_signature_row(
                &index,
                display,
                profile,
                &user_overrides,
                &bleeding_overrides,
            )
        }) {
            findings.push(row);
        }
    }

    // Issue #287 — one post-analysis `rbs.coverage.definition-build-failed`
    // row. The row is emitted only when the exact demanded set is provable:
    // every port-known failure must be one the index reconstructed exactly,
    // the run must be free of partial-file analysis, and no failing class may
    // be mentioned in a Ruby/RBS position that could have demanded it through
    // a path the narrow constant-receiver witness does not model. Those
    // vetoes decline coverage in the flow-typed and class-body shapes; they
    // keep a partial class list from ever masquerading as the reference row.
    if verb == "check" {
        let facts = index.definition_build_facts();
        let mut possible_unwitnessed = false;
        for class in facts.failures.keys() {
            if definition_demanded.contains(class) {
                continue;
            }
            let leaf = class.rsplit("::").next().unwrap_or(class);
            if prepared.iter().any(|p| text_mentions_word(&p.source, leaf)) {
                possible_unwitnessed = true;
                break;
            }
            match sig_value_position_mentions(&cfg.signature_dirs(), leaf) {
                Some(true) | None => {
                    possible_unwitnessed = true;
                    break;
                }
                Some(false) => {}
            }
        }
        let environment_exact = ref_has_files
            && !incomplete_discovery
            && !definition_stage_panicked
            && cfg.pre_eval.is_empty()
            && core_root.is_none()
            && cfg.target_ruby_supported()
            && conformance_gate::lockfile_ok(root)
            && !root.join("rbs_collection.lock.yaml").exists()
            && cfg.collection_signature_dirs(root).is_empty()
            // Keys that feed the reference's RBS environment beyond `sig/`
            // (`project_environment.rb`, `run_cache_key.rb`) decline the row.
            && !["libraries", "bundler", "includes", "rbs_collection", "dependencies"]
                .iter()
                .any(|k| cfg.declares_key(k))
            && !conformance_gate::bundle_sources_present(
                root,
                std::env::var_os("HOME").as_deref(),
            )
            && resolution_clean;
        if environment_exact && !possible_unwitnessed {
            if let Some(row) = cfg.config_display_path().and_then(|display| definition_build_row(
                &index,
                display,
                &definition_demanded,
                profile,
                &user_overrides,
                &bleeding_overrides,
            )) {
                findings.push(row);
            }
        }
    }

    // Issue #129 — the `rigor:v1:conforms-to` rows. Run-level, not per-file:
    // the reference appends them AFTER the per-file stream, positioned at the
    // annotation in the project `.rbs`, re-stamped by the severity profile but
    // NOT filtered by `disable:` (its `disable:` filter only sees per-file rows;
    // oracle-measured, `disable: [all]` leaves both rows standing).
    // Round 5: the scan runs for `check` ONLY. `diff`, `triage` and the
    // `baseline` subcommands have their own option parsers upstream that the
    // gate does not model, so they never carry a conformance row.
    if verb == "check" && conformance_scan_active(cfg, root, ref_has_files) {
        findings.extend(conformance_rows(&index, profile, &user_overrides, &bleeding_overrides));
    }

    if timing {
        let t_end = std::time::Instant::now();
        let threads = rayon::current_num_threads();
        // See `Stage1Times`: `*-cpu` fields are SUMS of per-file worker time,
        // `harvest-wall-amortized` is `harvest-cpu / threads` (a model), and
        // `stage1-ex-harvest` is stage 1's measured wall minus that model.
        let hv_wall = hv_cpu / u32::try_from(threads.max(1)).unwrap_or(1);
        eprintln!(
            "rigor timing: index-load={:.3?} stage1(parse+lower+harvest)={:.3?} \
             stage1.parse+lower-cpu={:.3?} stage1.harvest-cpu={:.3?} \
             stage1.harvest-cpu-max={:.3?} stage1.harvest-wall-amortized={:.3?} \
             stage1-ex-harvest={:.3?} \
             stage2(merge)={:.3?} stage3(analyze)={:.3?} sort={:.3?} \
             total={:.3?} files={} threads={}",
            t_index - t_start,
            t_stage1 - t_index,
            pl_cpu,
            hv_cpu,
            hv_cpu_max,
            hv_wall,
            (t_stage1 - t_index).saturating_sub(hv_wall),
            t_stage2 - t_stage1,
            t_stage3 - t_stage2,
            t_end - t_stage3,
            t_end - t_start,
            prepared.len(),
            threads,
        );
    }
    (findings, had_io_error, index.class_decl_counts())
}

/// Issue #129: whether the reference's run over these positional roots (none
/// = the config's `paths:`, default `lib`) has a Ruby file at all — see
/// [`conformance_gate::reference_has_ruby_files`].
pub(crate) fn reference_has_ruby_files(cfg: &Config, positional: &[&str]) -> bool {
    conformance_gate::reference_has_ruby_files(
        positional,
        cfg.paths_explicitly_declared().then_some(cfg.paths.as_slice()),
        cfg.config_base_dir(),
        &cfg.exclude,
    )
}

/// Whether the reference's `Analysis::PathExpansion.configured_files` is
/// non-empty: a non-directory entry is kept verbatim (even a missing path),
/// while a directory entry contributes only its non-excluded `**/*.rb` files.
pub(crate) fn reference_configured_files_nonempty(cfg: &Config) -> bool {
    let excludes = exclude_set(cfg);
    cfg.paths.iter().any(|entry| {
        let path = Path::new(entry);
        if !path.is_dir() {
            return true;
        }
        let mut files: Vec<String> = Vec::new();
        collect_rb_files(path, &mut files);
        files.iter().any(|f| !excludes.excludes(f))
    })
}

/// Issue #129 — whether the `conforms-to` scan runs at all. The reference gates
/// it on the project CONFIGURING `signature_paths:` (`project_signature_paths?`:
/// non-nil and non-empty — a defaulted `sig/` is loaded but not scanned), and
/// rigor-rs additionally stands down whenever the reference's RBS environment
/// may hold a source rigor-rs does not load: a declaration that source makes
/// could resolve the interface ("not loaded" would then be a false positive)
/// or give the class a member (`libraries: [json]` reopens `Object`). Those are
/// `libraries:`, the bundler gem-`sig/` walk (`bundler:` / `.bundle/config` /
/// `vendor/bundle`), an unbundled plugin, and `includes:` (whose merged keys
/// rigor-rs does not read). It also stands down on a `target_ruby:` the
/// reference may reject: that run emits no row but its own error.
///
/// Round 3 (ADR-0044 § "Environment-parity gate") adds the clauses that prove
/// the reference runs in the environment the port models: the reference has
/// at least one Ruby file (else it builds no environment), the config text
/// is one it provably loads and reads the same way, every signature path is
/// the directory it reads, no rbs collection (its skip list is not
/// modelled), and a `Gemfile.lock` the port parses whole. The per-file
/// clauses (parse, NUL, `use`, `resolve-type-names`) are index-side.
fn conformance_scan_active(cfg: &Config, root: &Path, ref_has_files: bool) -> bool {
    let Some(entries) = cfg.explicit_signature_paths().filter(|e| !e.is_empty()) else {
        return false;
    };
    if !ref_has_files || !cfg.parity_text_ok() || !cfg.target_ruby_supported() {
        return false;
    }
    if !entries
        .iter()
        .all(|e| conformance_gate::signature_entry_ok(e, cfg.config_base_dir()))
    {
        return false;
    }
    if !conformance_gate::lockfile_ok(root)
        || root.join("rbs_collection.lock.yaml").exists()
        || !cfg.collection_signature_dirs(root).is_empty()
    {
        return false;
    }
    if ["libraries", "bundler", "includes"].iter().any(|k| cfg.declares_key(k)) {
        return false;
    }
    if conformance_gate::bundle_sources_present(root, std::env::var_os("HOME").as_deref()) {
        return false;
    }
    // Every enabled `plugins:` entry must activate a port-bundled plugin
    // cleanly — a load-error/emitted row or an unemulated activation means
    // the reference's environment diverges from the port's index (issue
    // #157: entries are gem names now; a bare manifest id is a load error).
    let resolution = cfg.plugin_resolution(root);
    resolution.load_errors.is_empty()
        && resolution.stderr.is_empty()
        && resolution.activated.len()
            == cfg
                .plugin_entries()
                .iter()
                .filter(|e| e.enabled)
                .count()
}

/// Issue #287: whether a byte slice contains `word` as a whole Ruby/RBS
/// identifier-ish token. ASCII word boundaries suffice for class names; a
/// comment or string hit is intentionally possible-demand (the decline side).
fn text_mentions_word(text: &str, word: &str) -> bool {
    let worded = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    text.as_bytes().windows(word.len()).enumerate().any(|(i, w)| {
        w == word.as_bytes()
            && (i == 0 || !worded(text.as_bytes()[i - 1]))
            && (i + w.len() == text.len() || !worded(text.as_bytes()[i + w.len()]))
    })
}

/// Whether the project signatures mention `leaf` in a position that can make
/// the reference demand the class through a typed value (`-> Sub`, `X: Sub`,
/// a type argument, …). Header and mixin lines are internal ancestor-building
/// demand upstream, so they do not count; anything unrecognized is treated as
/// a mention, which only ever declines the run-level row.
fn sig_value_position_mentions(sig_dirs: &[std::path::PathBuf], leaf: &str) -> Option<bool> {
    for dir in sig_dirs {
        let pattern = dir.join("**/*.rbs");
        let entries = glob::glob(pattern.to_str()?).ok()?;
        for entry in entries {
            let path = entry.ok()?;
            let text = std::fs::read_to_string(path).ok()?;
            for line in text.lines() {
                let trimmed = line.trim_start();
                let internal_header = ["class ", "module ", "interface ", "type "]
                    .iter()
                    .any(|prefix| trimmed.starts_with(prefix))
                    || ["include ", "prepend ", "extend "]
                        .iter()
                        .any(|prefix| trimmed.starts_with(prefix));
                if !internal_header && text_mentions_word(trimmed, leaf) {
                    return Some(true);
                }
            }
        }
    }
    Some(false)
}

/// The reference's `sampled` helper: first five items, then `and N more`.
fn sampled_list(items: &[String]) -> String {
    if items.len() <= 5 {
        return items.join(", ");
    }
    format!("{}, and {} more", items[..5].join(", "), items.len() - 5)
}

/// Strip the current working directory prefix the way the reference's
/// `signature_source_label` does. Files outside the cwd stay absolute.
fn definition_file_label(file: &str) -> String {
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(cwd) = cwd.to_str() {
            let prefix = format!("{cwd}/");
            if let Some(rest) = file.strip_prefix(&prefix) {
                return rest.to_string();
            }
        }
    }
    file.to_string()
}

/// The `definition_build_advice` sentence, verbatim at the pin. Only the
/// missing-superclass and superclass-mismatch shapes have bespoke advice at
/// v0.4.8; every other error class falls through to the generic duplicate
/// sentence (including `NoSelfTypeFoundError` and `InheritModuleError`).
fn definition_build_advice(
    error_class: &str,
    member: Option<&str>,
    unresolved: Option<&rigor_index::UnresolvedTypeDetail>,
) -> String {
    if let Some(detail) = unresolved {
        let position = detail
            .location
            .as_deref()
            .map(|loc| format!(" at `{loc}`"))
            .unwrap_or_default();
        if let Some(hint) = detail.refinement_hint.as_deref() {
            return format!(
                "`{}`{position} does not name a type RBS can resolve; it is the start of the Rigor \
                 refinement `{hint}`, which is not valid in an RBS type position. Write it as \
                 an `%a{{rigor:v1:param: name is {hint}}}` (or `return:` / `assert`) annotation \
                 alongside the plain RBS type instead — see docs/manual/16-rbs-extended-annotations.md — \
                 to restore type coverage.",
                detail.token
            );
        }
        return format!(
            "One signature source names `{}`{position}, which is not a type RBS can resolve; fix \
             the typo, or if it names a class, confirm it is loaded (`rbs validate`) to restore type \
             coverage.",
            detail.token
        );
    }
    match (error_class, member) {
        ("RBS::NoSuperclassFoundError", Some(member)) => {
            let missing = member.strip_prefix("::").unwrap_or(member);
            format!(
                "`{missing}` is named as a superclass, but no loaded signature declares it; \
                 declare it in your `sig/` (or load the library that does through `libraries:`), \
                 or re-run `rigor sig-gen` if the signature was generated, to restore type coverage."
            )
        }
        ("RBS::SuperclassMismatchError", _) => {
            "Two declarations of the class name different superclasses; make them name the same \
             one, or leave the superclass off every declaration but one (a reopening needs none), \
             to restore type coverage."
                .to_string()
        }
        ("RBS::GenericParameterMismatchError", _) => {
            "Two signature sources declare the class with a different number of type parameters; \
             make the declarations agree (`rbs validate`) to restore type coverage."
                .to_string()
        }
        _ => {
            "Two signature sources declare the same member; remove the duplicate declaration \
             (`rbs validate`) to restore type coverage."
                .to_string()
        }
    }
}

/// Upstream #3837/#3860: build the one run-level
/// `rbs.coverage.quarantined-signature` row with #3860's text and the
/// auto-discovered-`sig/` gate (`project_signature_roots`).
/// Declines when the quarantine list is empty or not provably complete (an
/// unreadable signature file, a NUL byte, or `resolve-type-names`). The
/// severity honours `severity_overrides:` and the
/// `reject-unparseable-signatures` bleeding-edge feature; `disable:` does not
/// reach a run-level row.
fn quarantined_signature_row(
    index: &CoreIndex,
    config_display_path: String,
    profile: severity::Profile,
    user_overrides: &[(String, severity::ResolvedSeverity)],
    bleeding_overrides: &[(&str, severity::ResolvedSeverity)],
) -> Option<Finding> {
    const RULE: &str = "rbs.coverage.quarantined-signature";
    let quarantined = index.quarantined_signatures();
    if quarantined.is_empty() || index.quarantine_incomplete() {
        return None;
    }
    let sample_size = 5;
    let sample: Vec<String> = quarantined
        .iter()
        .take(sample_size)
        .map(|entry| definition_file_label(entry.path))
        .collect();
    let suffix = if quarantined.len() > sample_size {
        format!(", and {} more", quarantined.len() - sample_size)
    } else {
        String::new()
    };
    let message = format!(
        "{} project RBS file(s) (under `signature_paths:` or the auto-discovered `sig/`) were \
         SKIPPED (unparseable, or duplicated against bundled RBS): {}{}. The rest of your RBS \
         environment still loaded, but the types those files declare are absent — calls into \
         them read `Dynamic[top]`, so this run is quieter than it should be, not cleaner. Fix \
         the parse error(s) or remove the conflicting declaration(s) (`rbs validate`) to \
         restore that coverage.",
        quarantined.len(),
        sample.join(", "),
        suffix
    );
    let resolved = severity::resolve(
        RULE,
        severity::ResolvedSeverity::Warning,
        profile,
        user_overrides,
        bleeding_overrides,
        RULE,
        None,
    );
    let severity = match resolved {
        severity::ResolvedSeverity::Off => return None,
        severity::ResolvedSeverity::Error => rigor_rules::Severity::Error,
        severity::ResolvedSeverity::Warning => rigor_rules::Severity::Warning,
        severity::ResolvedSeverity::Info => rigor_rules::Severity::Info,
    };
    Some(Finding::run_level(
        usize::MAX,
        config_display_path,
        Diagnostic {
            rule_id: RULE,
            start_offset: 0,
            end_offset: 0,
            message,
            severity,
            source_family: "builtin",
            receiver_type: None,
            receiver_classes: None,
            method_name: None,
            project_definition_site: None,
        },
    ))
}

/// Build the one run-level `rbs.coverage.definition-build-failed` row. The
/// caller supplies the classes syntactically demanded by analyzed files; this
/// function owns only message assembly and severity stamping.
fn definition_build_row(
    index: &CoreIndex,
    config_display_path: String,
    demanded: &std::collections::BTreeSet<&'static str>,
    profile: severity::Profile,
    user_overrides: &[(String, severity::ResolvedSeverity)],
    bleeding_overrides: &[(&str, severity::ResolvedSeverity)],
) -> Option<Finding> {
    const RULE: &str = "rbs.coverage.definition-build-failed";
    let facts = index.definition_build_facts();
    if demanded.is_empty() || !facts.unclassified.is_empty() {
        return None;
    }
    let mut details = Vec::new();
    for class in demanded {
        details.push(facts.failures.get(class)?.clone());
    }
    let classes: Vec<String> = demanded.iter().map(|c| (*c).to_string()).collect();
    let first = details.first()?;
    let mut files = std::collections::BTreeSet::new();
    for detail in &details {
        for file in &detail.files {
            files.insert(definition_file_label(file));
        }
    }
    let files: Vec<String> = files.into_iter().collect();
    let mut message = format!(
        "{} RBS class definition(s) failed to build: {}. First failure: {}",
        classes.len(),
        sampled_list(&classes),
        first.error_class
    );
    if let Some(member) = first.member {
        message.push_str(&format!(" on `{member}`"));
    }
    message.push('.');
    if !files.is_empty() {
        message.push_str(&format!(
            " Conflicting signature file(s): {}.",
            sampled_list(&files)
        ));
    }
    message.push_str(
        " Rigor still treats each class as KNOWN, so calls into it — real methods and typos alike \
         — silently read `Dynamic[top]` instead of resolving, and this run is quieter than it \
         should be rather than cleaner. ",
    );
    message.push_str(&definition_build_advice(
        first.error_class,
        first.member,
        first.unresolved.as_ref(),
    ));

    let resolved = severity::resolve(
        RULE,
        severity::ResolvedSeverity::Warning,
        profile,
        user_overrides,
        bleeding_overrides,
        RULE,
        None,
    );
    let severity = match resolved {
        severity::ResolvedSeverity::Off => return None,
        severity::ResolvedSeverity::Error => rigor_rules::Severity::Error,
        severity::ResolvedSeverity::Warning => rigor_rules::Severity::Warning,
        severity::ResolvedSeverity::Info => rigor_rules::Severity::Info,
    };
    Some(Finding::run_level(
        usize::MAX,
        config_display_path,
        Diagnostic {
            rule_id: RULE,
            start_offset: 0,
            end_offset: 0,
            message,
            severity,
            source_family: "builtin",
            receiver_type: None,
            receiver_classes: None,
            method_name: None,
            project_definition_site: None,
        },
    ))
}

/// Issue #129 — the scan's findings as `(order, path, (line, column),
/// diagnostic)` rows: the annotation's byte offset is resolved against the
/// `.rbs` text here, like every other row's against its file. Authored
/// `:warning`, re-stamped by the severity profile (`strict` makes the
/// unsatisfied row an error), dropped when it resolves `:off`.
fn conformance_rows(
    index: &CoreIndex,
    profile: severity::Profile,
    user_overrides: &[(String, severity::ResolvedSeverity)],
    bleeding_overrides: &[(&str, severity::ResolvedSeverity)],
) -> Findings {
    let mut rows = Vec::new();
    for f in index.conformance_findings() {
        let resolved = severity::resolve(
            f.rule_id(),
            severity::ResolvedSeverity::Warning,
            profile,
            user_overrides,
            bleeding_overrides,
            f.rule_id(),
            None,
        );
        let severity = match resolved {
            severity::ResolvedSeverity::Off => continue,
            severity::ResolvedSeverity::Error => rigor_rules::Severity::Error,
            severity::ResolvedSeverity::Warning => rigor_rules::Severity::Warning,
            severity::ResolvedSeverity::Info => rigor_rules::Severity::Info,
        };
        // The bytes the index parsed — a re-read could see a file changed
        // since, and position the row against other text.
        let Some(source) = index.conformance_source(f.file) else {
            continue;
        };
        // RBS reports the annotation's column in CHARACTERS (Unicode scalar
        // values: oracle-measured with 2-, 3- and 4-byte characters and a
        // combining mark before it), where `line_col` counts bytes. The row
        // stores the character column, while the diagnostic keeps honest
        // offsets — the position is resolved once, here.
        let diag = Diagnostic {
            rule_id: f.rule_id(),
            start_offset: f.start_offset,
            end_offset: f.end_offset,
            message: f.message(),
            severity,
            source_family: "builtin",
            receiver_type: None,
            receiver_classes: None,

            method_name: None,
            project_definition_site: None,
        };
        let (line, column) = line_char_col(source, f.start_offset);
        rows.push(Finding {
            order: usize::MAX,
            path: CliText::from_str(f.file),
            line,
            column,
            diag,
        });
    }
    rows
}

/// `(line, column)` of `offset` with the column counted in CHARACTERS — the
/// unit RBS reports for `%a{…}` annotations — rather than [`line_col`]'s
/// bytes. `delta` is a within-line difference, so the subtraction can never
/// cross a line break (or underflow the 1-based column).
fn line_char_col(source: &str, offset: usize) -> (usize, usize) {
    let (line, column) = line_col(source, offset);
    (line, column - char_column_delta(source, offset))
}

/// Bytes minus characters between the start of `offset`'s line and `offset`
/// (0 on an ASCII line or an offset off a character boundary).
fn char_column_delta(source: &str, offset: usize) -> usize {
    let Some(before) = source.get(..offset) else {
        return 0;
    };
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    line.len() - line.chars().count()
}

// ---------------------------------------------------------------------------
// `rigor baseline` subcommand (ADR-22)
// ---------------------------------------------------------------------------

/// `rigor baseline <subcommand>` — record/inspect the suppression baseline.
///
/// Subcommands (mirroring the reference's surface where cheap):
/// - `generate [--match-mode rule|message] [--output PATH] [--force] <file...>`
///   — write a fresh baseline from a `check` run over the given files.
/// - `dump [--baseline PATH]` — print the contents of an existing baseline.
///
/// `regenerate`/`drift`/`prune` from the reference are NOT yet implemented in
/// this phase (they depend on `configuration.paths`, which rigor-rs's CLI does
/// not yet model); a clear message + exit 2 is reported for them.
/// `BaselineCommand#help`'s heredoc, verbatim — stdout for
/// `rigor baseline`/`--help`, stderr tail for the unknown-subcommand error.
const BASELINE_HELP: &str = "\
Usage: rigor baseline <subcommand> [options]

Subcommands:
  generate    Write a fresh baseline file from a `rigor check` run.
  regenerate  Rewrite the baseline unconditionally (post-fix refresh).
  dump        Print the contents of an existing baseline.
  drift       Compare baseline vs current diagnostics (reduction / regression hints).
  prune       Drop cleared buckets (`actual == 0`) from the baseline.

Run `rigor baseline <subcommand> --help` for subcommand options.
";

fn cmd_baseline(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        None | Some("help") | Some("-h") | Some("--help") => {
            print!("{BASELINE_HELP}");
            ExitCode::SUCCESS
        }
        Some("generate") => baseline_generate(&args[1..]),
        Some("regenerate") => baseline_regenerate(&args[1..]),
        Some("dump") => baseline_dump(&args[1..]),
        Some("drift") => baseline_drift(&args[1..]),
        Some("prune") => baseline_prune(&args[1..]),
        Some(other) => {
            // `run`'s else: `subcommand.inspect` — the Ruby double-quoted
            // spelling Rust's `{:?}` reproduces for ordinary words.
            eprintln!("Unknown baseline subcommand: {other:?}");
            // v0.4.7 (#2512): the nearest subcommand, when there is one.
            let subs = ["generate", "regenerate", "dump", "drift", "prune"];
            if let Some(nearest) = optparse::spell_checker_correct(&subs, other).first() {
                eprintln!("Did you mean `rigor baseline {nearest}`?");
            }
            eprint!("{BASELINE_HELP}");
            ExitCode::from(64)
        }
    }
}

/// One findings row — see [`Findings`]. Named fields, not the old
/// `(order, path, (line, column), diagnostic)` tuple: a bare `usize` order
/// key next to a `(usize, usize)` position was a silent transpose hazard.
#[derive(Clone, Debug)]
struct Finding {
    /// Input-order sort key — consulted ONCE, by `findings.sort_by_key`
    /// (stable, so equal keys keep insertion order) to interleave the
    /// stage-1 and stage-3 per-file rows by the file's worklist index. Rows
    /// produced after that sort carry documentary values: `0` on the
    /// leading run-level span (prepended), `usize::MAX` on the trailing
    /// `rigor:v1:conforms-to` rows (appended).
    order: usize,
    path: CliText,
    /// 1-based line, resolved ONCE where the row is produced — stage 3 and
    /// the parse-error drain read a [`rigor_parse::LineIndex`] per file;
    /// run- and path-level rows carry `1` (see [`Finding::run_level`]).
    line: usize,
    /// 1-based column, resolved alongside `line`.
    column: usize,
    diag: Diagnostic,
}

impl Finding {
    /// A positionless row — run-level (`plugin_loader.*`, `pre-eval.*`,
    /// `expansion.errors`, the `configuration-error` early return),
    /// path-level, or a file's panic/depth-refusal sentinel — printed at
    /// `1:1`. `order` is the file's own index for the sentinel rows so they
    /// sort back beside that file's findings; for the run-level rows — made
    /// after the sort, then prepended/appended — any value would do, so
    /// `0`/`usize::MAX` document the intent.
    fn run_level<P: Into<CliText>>(order: usize, path: P, diag: Diagnostic) -> Self {
        Self { order, path: path.into(), line: 1, column: 1, diag }
    }
}

/// A run's findings. The position is resolved ONCE where the row is produced
/// (run- and path-level rows carry `1:1`): the row used to lug a full clone
/// of the file's source so the renderers could re-walk it per row —
/// O(diagnostics × file bytes) in both memory and time, rigor-rs#636's
/// 160 s / ~49 GB footprint on a 60k-diagnostic file.
type Findings = Vec<Finding>;

/// The baseline subcommand switch tables — `parse_generate_options` /
/// `parse_dump_options` / `parse_drift_options` / `parse_prune_options` in
/// `cli/baseline_command.rb`, declaration order. `regenerate` shares
/// generate's table minus `--force`.
const BASELINE_GENERATE_SWITCHES: &[optparse::Switch] = &[
    optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
    optparse::Switch::new("output", &[("output", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--output", "=PATH", &["Write baseline to PATH (default: .rigor-baseline.yml)"]),
    optparse::Switch::new("match-mode", &[("match-mode", false)], optparse::ArgStyle::Required, optparse::ValueKind::Choice(&["rule", "message"]), "--match-mode", "=MODE", &["Row form: rule (default) or message"]),
    optparse::Switch::new("force", &[("force", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--force", "", &["Overwrite an existing baseline file"]),
];
const BASELINE_REGENERATE_SWITCHES: &[optparse::Switch] = &[
    optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
    optparse::Switch::new("output", &[("output", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--output", "=PATH", &["Write baseline to PATH (default: .rigor-baseline.yml)"]),
    optparse::Switch::new("match-mode", &[("match-mode", false)], optparse::ArgStyle::Required, optparse::ValueKind::Choice(&["rule", "message"]), "--match-mode", "=MODE", &["Row form: rule (default) or message"]),
];
const BASELINE_DUMP_SWITCHES: &[optparse::Switch] = &[
    optparse::Switch::new("baseline", &[("baseline", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--baseline", "=PATH", &["Path to the baseline file (default: .rigor-baseline.yml)"]),
    optparse::Switch::new("format", &[("format", false)], optparse::ArgStyle::Required, optparse::ValueKind::Exact(&["text", "json"]), "--format", "=FORMAT", &["Output format: text (default) or json"]),
    optparse::Switch::new("rule", &[("rule", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--rule", "=RULE", &["Filter rows by exact rule id"]),
    optparse::Switch::new("file", &[("file", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--file", "=GLOB", &["Filter rows by File.fnmatch? glob"]),
];
const BASELINE_DRIFT_SWITCHES: &[optparse::Switch] = &[
    optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
    optparse::Switch::new("baseline", &[("baseline", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--baseline", "=PATH", &["Path to the baseline file (default: .rigor-baseline.yml)"]),
    optparse::Switch::new("only", &[("only", false)], optparse::ArgStyle::Required, optparse::ValueKind::Choice(&["within", "over", "cleared", "reducible"]), "--only", "=STATUS", &["Show only buckets with the given status (within|over|cleared|reducible)"]),
];
const BASELINE_PRUNE_SWITCHES: &[optparse::Switch] = &[
    optparse::Switch::new("config", &[("config", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
    optparse::Switch::new("baseline", &[("baseline", false)], optparse::ArgStyle::Required, optparse::ValueKind::Raw, "--baseline", "=PATH", &["Path to the baseline file (default: .rigor-baseline.yml)"]),
    optparse::Switch::new("dry-run", &[("dry-run", false)], optparse::ArgStyle::Flag, optparse::ValueKind::Raw, "--dry-run", "", &["Show what would be dropped without writing the file"]),
];

const BASELINE_GENERATE_PARSER: optparse::OptParser =
    optparse::OptParser::new("Usage: rigor baseline generate [options]", BASELINE_GENERATE_SWITCHES);
const BASELINE_REGENERATE_PARSER: optparse::OptParser =
    optparse::OptParser::new("Usage: rigor baseline regenerate [options]", BASELINE_REGENERATE_SWITCHES);
const BASELINE_DUMP_PARSER: optparse::OptParser =
    optparse::OptParser::new("Usage: rigor baseline dump [options]", BASELINE_DUMP_SWITCHES);
const BASELINE_DRIFT_PARSER: optparse::OptParser =
    optparse::OptParser::new("Usage: rigor baseline drift [options]", BASELINE_DRIFT_SWITCHES);
const BASELINE_PRUNE_PARSER: optparse::OptParser =
    optparse::OptParser::new("Usage: rigor baseline prune [options]", BASELINE_PRUNE_SWITCHES);

/// Shared analysis path for generate/regenerate/drift/prune: load config,
/// build the sidecar folder, resolve roots, analyze, and return the findings
/// paired with their project-root-relative path (the baseline matcher key).
///
/// `roots`: positional path args (empty → config `paths:`). generate/regenerate
/// and (since ADR-22-followup) drift/prune pass their positionals — a deliberate
/// rigor-rs extension over the reference, which always analyzes config `paths:`.
/// A caller that passes an empty slice still falls back to config `paths:`, so
/// the no-positional invocation stays reference-faithful.
///
/// The returned `bool` is `scope_undeclared`: `true` when there is NO explicit
/// analysis scope — no positional roots were passed AND `.rigor.yml` did not
/// declare `paths:` (so the run falls back to the implicit `["lib"]` default).
/// drift/prune use it to refuse a scope-less audit against a non-empty baseline
/// (which would silently misjudge every out-of-`lib` bucket as cleared);
/// generate/regenerate ignore it (writing a `lib`-scoped baseline is fine).
///
/// The returned `Vec<String>` is the paths of the bad-path expansion
/// diagnostics — `expand_paths` errors the reference puts in the run's
/// `diagnostics` list (`rule: nil`). They never carry a rule, so they are not
/// in `findings` and never land in a baseline bucket; v0.4.7's
/// `report_unbaselineable` (#2442/#2463) lists them with the other ruleless
/// diagnostics.
///
/// Returns `Err(code)` if the sidecar folder fails to build.
fn baseline_analysis(
    explicit_config: Option<&str>,
    roots: &[&str],
    verb: &'static str,
) -> Result<(Config, Findings, bool, Vec<String>), ExitCode> {
    let cfg = Config::load(explicit_config.map(Path::new)).map_err(|f| f.report())?;
    let sidecar_folder = build_sidecar_folder(&cfg, None)?;
    let folder_ref =
        sidecar_folder.as_ref().map(|f| f as &(dyn rigor_infer::RubyFolder + Sync));

    // "No positional roots AND no declared `paths:`" — the reference's default
    // `["lib"]` is a fallback, not a user-declared scope.
    let scope_undeclared = roots.is_empty() && !cfg.paths_explicitly_declared();
    let roots_given = !roots.is_empty();

    let config_path_strings: Vec<String>;
    let config_paths: Vec<&str>;
    let roots: &[&str] = if roots.is_empty() {
        // `runner.run(configuration.paths)` — declared `paths:` arrive
        // absolutized upstream (`resolve_paths_in`), so the exclusion match
        // and the rendered diagnostic path see the absolute spelling.
        config_path_strings = effective_config_paths(&cfg);
        config_paths = config_path_strings.iter().map(String::as_str).collect();
        &config_paths
    } else {
        roots
    };
    let ref_has_files = reference_has_ruby_files(&cfg, if roots_given { roots } else { &[] });
    // The reference's baseline generation runs `runner.run(paths)`, which
    // expands through the same `PathExpansion` as `check` —
    // `reject_excluded` on directory entries, `.rb` file roots verbatim.
    let (expanded_owned, path_errors): (Vec<String>, Vec<PathError>) =
        expand_check_paths_excluding(roots, &exclude_set(&cfg));
    let expanded: Vec<&str> = expanded_owned.iter().map(String::as_str).collect();
    let (findings, _had_io_error, _rbs) = analyze_files(
        &expanded,
        // `None` when the roots are the config `paths:` fallback — the
        // reference's baseline always analyzes `paths:` and never widens.
        if roots_given { Some(roots) } else { None },
        &cfg,
        verb,
        folder_ref,
        &cfg.bleeding_edge_selector(),
        ref_has_files,
    );
    Ok((
        cfg,
        findings,
        scope_undeclared,
        path_errors.into_iter().map(|e| e.path.into_string()).collect(),
    ))
}

/// Relativize findings against cwd, as the baseline matcher keys on
/// project-root-relative paths (the reference's `Dir.pwd`).
fn baseline_entries(
    findings: &[Finding],
) -> Vec<(String, &Diagnostic)> {
    let cwd = std::env::current_dir().ok();
    findings
        .iter()
        .map(|f| (relative_path(&f.path, cwd.as_deref()), &f.diag))
        .collect()
}

/// Load a baseline for drift/prune, enforcing the reference's strict existence
/// + parse contract (unlike `Baseline::load`, a missing file is an error here).
///
/// `Err(ExitCode::from(64))` on missing/malformed; the message is on stderr.
fn load_baseline_strict(path: &str) -> Result<Baseline, ExitCode> {
    if !Path::new(path).exists() {
        eprintln!("rigor: baseline file not found: {path}");
        return Err(ExitCode::from(64));
    }
    Baseline::load(Path::new(path)).map_err(|e| {
        if e.is_fatal() {
            // An uncaught `Psych::DisallowedClass`/`ArgumentError` upstream —
            // exit 1, not the rescued-LoadError exit 64.
            eprintln!("rigor: {e}");
            ExitCode::from(1)
        } else {
            eprintln!("rigor: baseline load failed: {e}");
            ExitCode::from(64)
        }
    })
}

/// `rigor baseline generate` — run `check` over the files and write a baseline.
fn baseline_generate(args: &[String]) -> ExitCode {
    let items = match BASELINE_GENERATE_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut files: Vec<String> = Vec::new();
    let mut output = DEFAULT_BASELINE_PATH.to_string();
    let mut mode = MatchMode::Rule;
    let mut force = false;
    let mut explicit_config: Option<String> = None;
    for item in items {
        match item {
            // Refused below (v0.4.7 #2575): the baseline always covers the
            // configured `paths:`.
            Item::Positional(p) => files.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                "output" => output = value.unwrap().as_str().to_string(),
                // `Choice` already canonicalized/validated the value.
                "match-mode" => {
                    mode = if value.unwrap().as_str() == "message" {
                        MatchMode::Message
                    } else {
                        MatchMode::Rule
                    }
                }
                "force" => force = true,
                _ => unreachable!("the switch table is closed"),
            },
        }
    }
    if !files.is_empty() {
        return baseline_positional_error("generate", &files);
    }
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();

    if Path::new(&output).exists() && !force {
        eprintln!(
            "rigor: {output} already exists. Re-run with --force to overwrite, \
             or use `rigor baseline regenerate`."
        );
        return ExitCode::from(64);
    }

    write_baseline(explicit_config.as_deref(), &file_refs, &output, mode, "wrote baseline to")
}

/// `rigor baseline regenerate` — `generate --force` with a different success
/// verb: unconditional overwrite (no existence check, no `--force` flag — its
/// table lacks `force`, so `--force` is `invalid option: --force`). Roots
/// follow the same rigor-rs generate-parity extension (positionals-if-given
/// else config `paths:`); the reference always analyzes config `paths:`.
fn baseline_regenerate(args: &[String]) -> ExitCode {
    let items = match BASELINE_REGENERATE_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut files: Vec<String> = Vec::new();
    let mut output = DEFAULT_BASELINE_PATH.to_string();
    let mut mode = MatchMode::Rule;
    let mut explicit_config: Option<String> = None;
    for item in items {
        match item {
            Item::Positional(p) => files.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                "output" => output = value.unwrap().as_str().to_string(),
                "match-mode" => {
                    mode = if value.unwrap().as_str() == "message" {
                        MatchMode::Message
                    } else {
                        MatchMode::Rule
                    }
                }
                _ => unreachable!("the switch table is closed"),
            },
        }
    }
    if !files.is_empty() {
        return baseline_positional_error("regenerate", &files);
    }
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();

    write_baseline(explicit_config.as_deref(), &file_refs, &output, mode, "regenerated baseline")
}

/// v0.4.7 `positional_paths_error` (#2466/#2577/#2575): the baseline covers
/// the configured `paths:`, never positional arguments — every subcommand
/// refuses them after option parsing, exit 64.
fn baseline_positional_error(subcommand: &str, args: &[String]) -> ExitCode {
    let hint = match subcommand {
        "dump" => "dump reads the baseline file, so pass none: use --file=GLOB to filter rows or \
                   --baseline=PATH to pick a file"
            .to_string(),
        "drift" | "prune" => format!("{subcommand} audits the configured `paths:`, so pass none"),
        _ => "the baseline is generated from the configured `paths:`, so pass none".to_string(),
    };
    let quoted: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
    eprintln!(
        "rigor baseline {subcommand}: unexpected argument(s) {}; {hint}",
        quoted.join(" ")
    );
    ExitCode::from(64)
}

/// v0.4.7 `MAX_UNBASELINEABLE_FILES`.
const MAX_UNBASELINEABLE_FILES: usize = 10;

/// v0.4.7 `report_unbaselineable` (#2442/#2463): the diagnostics with no rule
/// (parse, path or internal errors) never enter the file; say how many and
/// list their files (relative to cwd, unique, sorted, at most 10).
fn report_unbaselineable(no_rule_paths: &[String]) {
    if no_rule_paths.is_empty() {
        return;
    }
    let cwd = std::env::current_dir().ok();
    let mut files: Vec<String> =
        no_rule_paths.iter().map(|p| relative_path(p, cwd.as_deref())).collect();
    files.sort();
    files.dedup();
    let listing = if files.is_empty() { "" } else { ":" };
    eprintln!(
        "rigor: {} diagnostic(s) have no rule (parse, path or internal errors) in {} file(s) and \
         cannot be baselined; fix them, or remove or exclude the files{listing}",
        no_rule_paths.len(),
        files.len()
    );
    for f in files.iter().take(MAX_UNBASELINEABLE_FILES) {
        eprintln!("  {f}");
    }
    if files.len() > MAX_UNBASELINEABLE_FILES {
        eprintln!("  ... and {} more file(s)", files.len() - MAX_UNBASELINEABLE_FILES);
    }
}

/// Shared generate/regenerate writer: analyze, build the baseline, write it, and
/// emit the stderr summary + the `note` line when `.rigor.yml` lacks
/// `baseline:`. `verb` differs (`wrote baseline to` vs `regenerated baseline`).
fn write_baseline(
    explicit_config: Option<&str>,
    files: &[&str],
    output: &str,
    mode: MatchMode,
    verb: &str,
) -> ExitCode {
    // Same coverage posture as `check` (ADR-0008/0036) so the baseline records
    // exactly what `check` witnesses. IMPORTANT (reference parity): the baseline
    // records the UNFILTERED set — `analyze_files` never applies an existing
    // baseline, so the new file records live diagnostics, not the post-baseline
    // (empty) surface.
    // generate/regenerate ignore `analysis_set_empty`: an empty resolved set
    // legitimately writes an empty baseline (nothing to record).
    let (cfg, findings, _analysis_set_empty, path_error_paths) =
        match baseline_analysis(explicit_config, files, "baseline") {
            Ok(v) => v,
            Err(code) => return code,
        };
    let entries = baseline_entries(&findings);
    let baseline = Baseline::from_diagnostics(&entries, mode);
    if let Err(e) = std::fs::write(output, baseline.to_yaml()) {
        eprintln!("rigor baseline: cannot write {output}: {e}");
        return ExitCode::from(1);
    }
    let mode_str = match mode {
        MatchMode::Rule => "rule",
        MatchMode::Message => "message",
    };
    // v0.4.7 (#2442/#2463): `covering` sums the buckets' counts — the keyed
    // diagnostics only; the ruleless ones (path-expansion errors, parse
    // errors) are reported separately by `report_unbaselineable`.
    let mut no_rule_paths: Vec<String> = path_error_paths;
    no_rule_paths.extend(
        findings
            .iter()
            .filter(|f| f.diag.qualified_rule().is_none())
            .map(|f| f.path.as_str().to_string()),
    );
    let covered = entries.len() - findings.iter().filter(|f| f.diag.qualified_rule().is_none()).count();
    eprintln!(
        "rigor: {verb} {output} ({} bucket(s) covering {covered} diagnostic(s); match-mode: {mode_str})",
        baseline.size(),
    );
    report_unbaselineable(&no_rule_paths);
    if cfg.baseline_path().is_none() {
        // The reference names the config file actually read — the explicit
        // `--config` path when given, else `Configuration.discover`'s winner
        // (`.rigor.yml` before `.rigor.dist.yml`), else the bare name.
        let config_label = explicit_config.map(str::to_string).or_else(|| {
            Config::discover().map(|p| p.display().to_string())
        });
        let config_label = config_label.as_deref().unwrap_or(".rigor.yml");
        eprintln!(
            "rigor: note — `{config_label}` does not declare `baseline:`; \
             add `baseline: {output}` to activate the suppression."
        );
    }
    ExitCode::SUCCESS
}

/// `rigor baseline dump` — print an existing baseline's rows, honouring
/// `--format` (`text`|`json`), `--rule` (exact) and `--file` (`File.fnmatch?`
/// glob — `conformance_gate::fnmatch`, the no-flags port) filters.
fn baseline_dump(args: &[String]) -> ExitCode {
    let items = match BASELINE_DUMP_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut path = DEFAULT_BASELINE_PATH.to_string();
    let mut format = String::from("text");
    let mut rule: Option<String> = None;
    let mut file_glob: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    for item in items {
        match item {
            Item::Positional(p) => positionals.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "baseline" => path = value.unwrap().as_str().to_string(),
                "format" => format = value.unwrap().as_str().to_string(),
                "rule" => rule = Some(value.unwrap().as_str().to_string()),
                "file" => file_glob = Some(value.unwrap().as_str().to_string()),
                _ => unreachable!("the switch table is closed"),
            },
        }
    }
    if !positionals.is_empty() {
        return baseline_positional_error("dump", &positionals);
    }
    let baseline = match load_baseline_strict(&path) {
        Ok(b) => b,
        Err(code) => return code,
    };
    // `filter_dump_rows`: exact rule match, `File.fnmatch?`-no-flags file
    // glob — a non-String `file` under `--file` dies `TypeError` upstream
    // (`File.fnmatch?(g, 5)`), an uncaught exit-1 crash.
    let mut rows: Vec<&Bucket> = Vec::new();
    for b in baseline.buckets() {
        if let Some(r) = &rule {
            if b.rule.as_str() != Some(r.as_str()) {
                continue;
            }
        }
        if let Some(g) = &file_glob {
            match b.file.as_str() {
                None => {
                    eprintln!(
                        "rigor: TypeError: no implicit conversion of {} into String",
                        b.file.class_name()
                    );
                    return ExitCode::from(1);
                }
                Some(f) if !conformance_gate::fnmatch(g, f) => continue,
                Some(_) => {}
            }
        }
        rows.push(b);
    }
    if format == "json" {
        // `JSON.pretty_generate` refuses non-finite numbers — a
        // `.nan`/`.inf` typed key dies `JSON::GeneratorError` upstream
        // (uncaught, exit 1) before any output.
        for b in &rows {
            for key in [&b.file, &b.rule] {
                if let baseline::KeyScalar::Float(t) = key {
                    if matches!(t.as_str(), "NaN" | "Infinity" | "-Infinity") {
                        eprintln!("rigor: JSON::GeneratorError: {t} not allowed in JSON");
                        return ExitCode::from(1);
                    }
                }
            }
        }
        println!("{}", dump_json(&rows));
    } else {
        return dump_text(&rows);
    }
    ExitCode::SUCCESS
}

/// `dump_text`: empty → `(no baseline rows matching the supplied filters)`;
/// else group by rule (first-seen order, most buckets first — `group_by` +
/// `sort_by -group.size`, stable), buckets by `[-count, file]`, a blank line
/// between groups, then the `Total:` line over the FILTERED rows.
fn dump_text(rows: &[&Bucket]) -> ExitCode {
    if rows.is_empty() {
        println!("(no baseline rows matching the supplied filters)");
        return ExitCode::SUCCESS;
    }
    let mut groups: Vec<(&baseline::KeyScalar, Vec<&Bucket>)> = Vec::new();
    for b in rows {
        if let Some(g) = groups.iter_mut().find(|(r, _)| **r == b.rule) {
            g.1.push(b);
        } else {
            groups.push((&b.rule, vec![b]));
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.1.len()));
    let mut occurrences = 0usize;
    for (rule, group) in &groups {
        let total: usize = group.iter().map(|b| b.count).sum();
        occurrences += total;
        println!("{rule}  ({} bucket(s), {total} occurrence(s))", group.len());
        // `sort_by [-count, file]` — the `file` element is a typed key; a
        // mixed-type comparison dies `comparison of Array with Array
        // failed` upstream (uncaught, exit 1 — earlier groups have already
        // printed, matching this loop's progress).
        let sorted = match baseline::ruby_sort(group.clone(), |a, b| match b.count.cmp(&a.count) {
            std::cmp::Ordering::Equal => baseline::ruby_scalar_cmp(&a.file, &b.file),
            ord => Some(ord),
        }) {
            Ok(s) => s,
            Err(()) => {
                eprintln!("rigor: ArgumentError: comparison of Array with Array failed");
                return ExitCode::from(1);
            }
        };
        for bucket in sorted {
            match &bucket.message {
                Some(m) => println!("  {}: {}  ~/{m}/", bucket.file, bucket.count),
                None => println!("  {}: {}", bucket.file, bucket.count),
            }
        }
        println!();
    }
    println!("Total: {} bucket(s), {occurrences} occurrence(s)", rows.len());
    ExitCode::SUCCESS
}

/// `dump_to_json` + `JSON.pretty_generate` — the `{"version":…,"ignored":[…]}`
/// document at two-space indent. `message` rides `message_regex.source` — the
/// stored bucket `message` IS that source (it round-trips byte-for-byte).
fn dump_json(rows: &[&Bucket]) -> String {
    let mut out = String::from("{\n  \"version\": ");
    out.push_str(&baseline::CURRENT_VERSION.to_string());
    out.push_str(",\n  \"ignored\": ");
    if rows.is_empty() {
        out.push_str("[]\n}");
        return out;
    }
    out.push_str("[\n");
    for (i, b) in rows.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str(&format!("      \"file\": {},\n", b.file.json()));
        out.push_str(&format!("      \"rule\": {},\n", b.rule.json()));
        out.push_str(&format!("      \"count\": {}", b.count));
        if let Some(m) = &b.message {
            out.push_str(&format!(",\n      \"message\": {}", json_string(m)));
        }
        out.push_str("\n    }");
        if i + 1 < rows.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n}");
    out
}

/// `rigor baseline drift` — audit current diagnostics against the baseline and
/// report per-bucket drift. Informational: exit 0 whether or not drift is
/// found; exit 64 only for usage / missing / malformed baseline.
fn baseline_drift(args: &[String]) -> ExitCode {
    let items = match BASELINE_DRIFT_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut path = DEFAULT_BASELINE_PATH.to_string();
    let mut only: Option<DriftStatus> = None;
    let mut explicit_config: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    for item in items {
        match item {
            // Refused below (v0.4.7 #2575): the baseline always covers the
            // configured `paths:`.
            Item::Positional(p) => files.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                "baseline" => path = value.unwrap().as_str().to_string(),
                "only" => {
                    only = Some(match value.unwrap().as_str() {
                        "within" => DriftStatus::Within,
                        "over" => DriftStatus::Over,
                        "cleared" => DriftStatus::Cleared,
                        "reducible" => DriftStatus::Reducible,
                        _ => unreachable!("Choice canonicalizes"),
                    });
                }
                _ => unreachable!("the switch table is closed"),
            },
        }
    }
    if !files.is_empty() {
        return baseline_positional_error("drift", &files);
    }
    let explicit_config = explicit_config.as_deref();
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();

    let baseline = match load_baseline_strict(&path) {
        Ok(b) => b,
        Err(code) => return code,
    };
    // Positionals-if-given, else config `paths:` (the reference-faithful path).
    let findings = match baseline_analysis(explicit_config, &file_refs, "baseline") {
        Ok((_cfg, f, scope_undeclared, _path_errors)) => {
            // Guard the scope-less audit: with no declared analysis scope, every
            // bucket outside the implicit `lib` default would falsely read as
            // "cleared". Refuse rather than mislead.
            if scope_undeclared && !baseline.is_empty() {
                eprintln!(
                    "rigor: baseline drift: nothing to analyze — pass a path \
                     (e.g. `rigor baseline drift .`) or declare `paths:` in .rigor.yml"
                );
                return ExitCode::from(64);
            }
            f
        }
        Err(code) => return code,
    };
    let entries = baseline_entries(&findings);
    let rows = baseline.audit(&entries);

    // Display filter: default = delta != 0; --only = status == S.
    let shown: Vec<&baseline::DriftRow> = match only {
        None => rows.iter().filter(|r| r.delta != 0).collect(),
        Some(s) => rows.iter().filter(|r| r.status == s).collect(),
    };

    if shown.is_empty() {
        println!("No drift detected.");
        return ExitCode::SUCCESS;
    }

    println!("Drift report against {path}:");
    println!();
    for status in [DriftStatus::Over, DriftStatus::Cleared, DriftStatus::Reducible, DriftStatus::Within] {
        let group: Vec<&&baseline::DriftRow> =
            shown.iter().filter(|r| r.status == status).collect();
        if group.is_empty() {
            continue;
        }
        // The section header prints BEFORE `group.sort_by [file, rule]`
        // upstream (`report_drift_rows`) — a mixed-typed key set dies the
        // `comparison of Array with Array failed` crash after it.
        println!("{}", drift_section_header(status, group.len()));
        let group = match baseline::ruby_sort(group, |a, b| {
            baseline::ruby_pair_cmp(
                (&a.bucket.file, &a.bucket.rule),
                (&b.bucket.file, &b.bucket.rule),
            )
        }) {
            Ok(g) => g,
            Err(()) => {
                eprintln!("rigor: ArgumentError: comparison of Array with Array failed");
                return ExitCode::from(1);
            }
        };
        for row in group {
            let delta_str = match row.delta.cmp(&0) {
                std::cmp::Ordering::Greater => format!("+{}", row.delta),
                _ => row.delta.to_string(),
            };
            println!(
                "  {}  [{}]  {} → {}  (Δ{delta_str})",
                row.bucket.file, row.bucket.rule, row.bucket.count, row.actual
            );
        }
        println!();
    }
    ExitCode::SUCCESS
}

fn drift_section_header(status: DriftStatus, n: usize) -> String {
    match status {
        DriftStatus::Over => {
            format!("## Over threshold ({n}) — bucket exceeded; check the regular diagnostic output.")
        }
        DriftStatus::Cleared => {
            format!("## Cleared ({n}) — `rigor baseline prune` can drop these.")
        }
        DriftStatus::Reducible => {
            format!("## Reducible ({n}) — tightening opportunity; run `rigor baseline regenerate`.")
        }
        DriftStatus::Within => format!("## Within threshold ({n})"),
    }
}

/// `rigor baseline prune` — drop cleared buckets (`actual == 0`) from the
/// baseline. Same missing/malformed handling as drift (exit 64).
fn baseline_prune(args: &[String]) -> ExitCode {
    let items = match BASELINE_PRUNE_PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut path = DEFAULT_BASELINE_PATH.to_string();
    let mut dry_run = false;
    let mut explicit_config: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    for item in items {
        match item {
            // Refused below (v0.4.7 #2575): the baseline always covers the
            // configured `paths:`.
            Item::Positional(p) => files.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                "baseline" => path = value.unwrap().as_str().to_string(),
                "dry-run" => dry_run = true,
                _ => unreachable!("the switch table is closed"),
            },
        }
    }
    if !files.is_empty() {
        return baseline_positional_error("prune", &files);
    }
    let explicit_config = explicit_config.as_deref();
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();

    let baseline = match load_baseline_strict(&path) {
        Ok(b) => b,
        Err(code) => return code,
    };
    // Positionals-if-given, else config `paths:` (the reference-faithful path).
    let findings = match baseline_analysis(explicit_config, &file_refs, "baseline") {
        Ok((_cfg, f, scope_undeclared, _path_errors)) => {
            // Guard the scope-less audit: with no declared analysis scope, every
            // cleared-looking bucket outside the implicit `lib` default would be
            // dropped — emptying a live baseline. Refuse.
            if scope_undeclared && !baseline.is_empty() {
                eprintln!(
                    "rigor: baseline prune: nothing to analyze — pass a path \
                     (e.g. `rigor baseline prune .`) or declare `paths:` in .rigor.yml"
                );
                return ExitCode::from(64);
            }
            f
        }
        Err(code) => return code,
    };
    let entries = baseline_entries(&findings);
    let rows = baseline.audit(&entries);

    let cleared: Vec<&baseline::DriftRow> = rows
        .iter()
        .filter(|r| r.status == DriftStatus::Cleared)
        .collect();
    if cleared.is_empty() {
        println!("No cleared buckets to prune.");
        return ExitCode::SUCCESS;
    }
    // The header prints before `cleared.sort_by [file, rule]` upstream
    // (`announce_prune`) — a mixed-typed key set dies the `comparison of
    // Array with Array failed` crash after it.
    println!("{} bucket(s) to prune from {path}:", cleared.len());
    let cleared = match baseline::ruby_sort(cleared, |a, b| {
        baseline::ruby_pair_cmp(
            (&a.bucket.file, &a.bucket.rule),
            (&b.bucket.file, &b.bucket.rule),
        )
    }) {
        Ok(c) => c,
        Err(()) => {
            eprintln!("rigor: ArgumentError: comparison of Array with Array failed");
            return ExitCode::from(1);
        }
    };
    for row in &cleared {
        println!("  - {}  [{}]  (was: {})", row.bucket.file, row.bucket.rule, row.bucket.count);
    }

    if dry_run {
        return ExitCode::SUCCESS;
    }

    let remove: Vec<&Bucket> = cleared.iter().map(|r| r.bucket).collect();
    let n = remove.len();
    let pruned = baseline.without(&remove);
    if let Err(e) = std::fs::write(&path, pruned.to_yaml()) {
        eprintln!("rigor baseline prune: cannot write {path}: {e}");
        return ExitCode::from(1);
    }
    eprintln!("rigor: pruned {n} bucket(s); baseline now has {} entries.", pruned.size());
    ExitCode::SUCCESS
}

// ---------------------------------------------------------------------------
// Baseline integration (ADR-22)
// ---------------------------------------------------------------------------

/// CLI baseline state for `check`, resolved against config in
/// `resolve_baseline_path` (reference `apply_baseline_filter` precedence).
enum BaselineArg {
    /// No `--baseline`/`--no-baseline` flag — fall through to `.rigor.yml`.
    Unset,
    /// `--baseline PATH` — overrides config.
    Path(String),
    /// `--no-baseline` — ignore any configured baseline for this run.
    Off,
}

/// Resolve the effective baseline path: `--no-baseline` wins (None),
/// then `--baseline PATH`, then `.rigor.yml`'s `baseline:` key.
fn resolve_baseline_path(arg: &BaselineArg, cfg: &Config) -> Option<String> {
    match arg {
        BaselineArg::Off => None,
        BaselineArg::Path(p) => Some(p.clone()),
        BaselineArg::Unset => cfg.baseline_path(),
    }
}

/// Apply the baseline filter to the sorted findings. Loads the baseline; on a
/// load error reports to stderr and continues WITHOUT a baseline (graceful
/// degradation, matching the reference's "continuing without baseline"). The
/// matcher keys each diagnostic on its project-root-relative path, exactly as
/// the reference normalizes `diag.path` against `Dir.pwd`.
fn apply_baseline(findings: Findings, path: &str) -> Result<Findings, ExitCode> {
    let baseline = match Baseline::load(Path::new(path)) {
        Ok(b) => b,
        // A `Baseline::LoadError` warns and runs unfiltered; an uncaught
        // exception upstream (`Psych::DisallowedClass` on a Date/`!ruby/*`
        // scalar, `Float()`'s `ArgumentError` — issue #326) kills the run
        // like the reference: `rigor: <Class>: <message>`, exit 1.
        Err(e) if e.is_fatal() => {
            eprintln!("rigor: {e}");
            return Err(ExitCode::from(1));
        }
        Err(e) => {
            eprintln!("rigor: baseline load failed: {e} (continuing without baseline)");
            return Ok(findings);
        }
    };
    if baseline.is_empty() {
        return Ok(findings);
    }

    // Pair each finding with its relative path; internal-error diagnostics
    // (no rule the baseline can address — they have no catalog entry) bypass
    // the filter and always surface, like the reference's `unkeyable` set.
    let cwd = std::env::current_dir().ok();
    let entries: Vec<(String, &Diagnostic)> = findings
        .iter()
        .map(|f| (relative_path(&f.path, cwd.as_deref()), &f.diag))
        .collect();

    let (surfaced_idx, silenced) = baseline.filter(&entries);
    if silenced > 0 {
        eprintln!("rigor: {silenced} diagnostic(s) silenced by baseline {path}");
    }

    // Keep only the surfaced indices IN THE FILTER'S ORDER — the reference
    // regroups output by (file, rule) bin under a non-empty baseline
    // (`Baseline#filter` returns the regrouped diagnostics themselves).
    let mut slots: Vec<Option<Finding>> = findings.into_iter().map(Some).collect();
    Ok(surfaced_idx
        .into_iter()
        .map(|i| slots[i].take().expect("baseline filter returns each index at most once"))
        .collect())
}

/// Normalize a path to project-root-relative (against cwd), matching the
/// reference's `Pathname#relative_path_from(Dir.pwd)` — including a path
/// OUTSIDE the root, which relativizes through `..` segments (`check
/// /abs/sibling/o.rb` from `/proj` records `../sibling/o.rb`). Both sides are
/// `cleanpath`ed first, so `./` and `a/../` spellings fold. The reference's
/// `ArgumentError` fallbacks — mixed absolute/relative, or a `..` left over in
/// the base — return the original spelling unchanged, as does an unknown cwd.
fn relative_path(path: &str, cwd: Option<&Path>) -> String {
    let Some(cwd) = cwd else { return path.to_string() };
    let (dest_abs, dest) = cleanpath_components(path);
    let (base_abs, base) = cleanpath_components(&cwd.to_string_lossy());
    if dest_abs != base_abs {
        return path.to_string();
    }
    let common = dest.iter().zip(&base).take_while(|(d, b)| d == b).count();
    let base_rest = &base[common..];
    if base_rest.iter().any(|c| c == "..") {
        return path.to_string();
    }
    let mut parts: Vec<&str> = vec![".."; base_rest.len()];
    parts.extend(dest[common..].iter().map(String::as_str));
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// `Pathname#cleanpath` on components: drop `.` and empty segments, fold `..`
/// into the previous component. A `..` that reaches the root of an ABSOLUTE
/// path is dropped (`/a/../../b` → `/b`); a relative path keeps its leading
/// `..`s (`a/../../b` → `../b`). Returns `(absolute?, components)`.
fn cleanpath_components(path: &str) -> (bool, Vec<String>) {
    let abs = path.starts_with('/');
    let mut out: Vec<String> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => match out.last() {
                Some(last) if last != ".." => {
                    out.pop();
                }
                None if abs => {}
                _ => out.push("..".to_string()),
            },
            s => out.push(s.to_string()),
        }
    }
    (abs, out)
}

// ---------------------------------------------------------------------------
// Output formatters
// ---------------------------------------------------------------------------

/// `--format text`: the reference's `write_text_result` — `Diagnostic#to_s`
/// rows plus the `No diagnostics` / `N error(s) in M file(s)` summary, all on
/// stdout (see [`diagnostic_formats::render_text`]).
fn print_text(findings: &[Finding]) {
    if !findings.iter().any(|f| f.path.is_lossy()) {
        print!("{}", diagnostic_formats::render_text(&to_rendered(findings)));
        return;
    }
    // A non-UTF-8 path must be echoed as its raw bytes (upstream #3483): the
    // reference's `Diagnostic#to_s` interpolates the binary path directly.
    let mut out = RawText::new();
    for f in findings {
        out.push_cli(&f.path);
        out.push_str(&format!(
            ":{}:{}: {}: {}",
            f.line,
            f.column,
            f.diag.severity.as_str(),
            f.diag.message
        ));
        if let Some(rule) = displayed_rule(&f.diag) {
            out.push_str(&format!(" [{rule}]"));
        }
        out.push_str("\n");
    }
    let errors: Vec<&Finding> =
        findings.iter().filter(|f| f.diag.severity == Severity::Error).collect();
    if errors.is_empty() {
        if findings.is_empty() {
            out.push_str("No diagnostics\n");
        }
    } else {
        let mut files: Vec<&CliText> = Vec::new();
        for f in &errors {
            if !files.contains(&&f.path) {
                files.push(&f.path);
            }
        }
        out.push_str(&format!(
            "\n{} error(s) in {} file(s)\n",
            errors.len(),
            files.len()
        ));
    }
    out.write_stdout();
}

/// JSON format: a flat array of objects matching the reference's field
/// set and order (ADR-0030):
///
///   path, line, column, severity, rule, source_family, message,
///   [receiver_type,] [method_name,]          ← omit-when-nil
///   [evidence_tier,] [documentation_url]     ← from RuleCatalog, omit unknown
///
/// `path/line/column/rule` are always present; the harness reads these.
/// Hand-rolled (no serde dependency) — the field set is small and fixed.
fn print_json(findings: &[Finding]) {
    println!("{}", json_document(findings));
}

/// The `--format json` payload as a string. Split out of [`print_json`] so a
/// test can assert on the exact bytes rather than re-implementing the writer.
fn json_document(findings: &[Finding]) -> String {
    let mut buf = String::from("[");
    for (idx, f) in findings.iter().enumerate() {
        if idx > 0 {
            buf.push(',');
        }
        buf.push('{');
        // Mandatory fields — always present. The path is the lossy UTF-8 view:
        // the reference's `JSON.pretty_generate` raises `JSON::GeneratorError`
        // on a non-UTF-8 path (upstream #3483); rigor-rs adjudicates safely
        // (valid JSON, U+FFFD in the path field, no crash) — see ADR-0011.
        push_kv_str(&mut buf, "path", f.path.as_str(), true);
        push_kv_num(&mut buf, "line", f.line);
        push_kv_num(&mut buf, "column", f.column);
        push_kv_str(&mut buf, "severity", f.diag.severity.as_str(), false);
        // A ruleless diagnostic (a parse error) serialises as JSON `null`, the
        // reference's `"rule" => rule` with `rule` nil — NOT `""`, which is a
        // different `(rule, line, column)` key for `harness/lib.rb`'s `DiagKey`
        // and would score the row as a gap AND an unregistered extra at once.
        match f.diag.qualified_rule() {
            Some(rule) => push_kv_str(&mut buf, "rule", json_rule_name(&f.diag, rule), false),
            None => push_kv_raw(&mut buf, "rule", "null"),
        }
        push_kv_str(&mut buf, "source_family", f.diag.source_family, false);
        push_kv_str(&mut buf, "message", &f.diag.message, false);

        // Optional call-dispatch fields — omit when None.
        if let Some(rt) = &f.diag.receiver_type {
            push_kv_str(&mut buf, "receiver_type", rt, false);
        }
        if let Some(mn) = &f.diag.method_name {
            push_kv_str(&mut buf, "method_name", mn, false);
        }
        if let Some(site) = &f.diag.project_definition_site {
            push_kv_str(&mut buf, "project_definition_site", site, false);
        }

        // Per-rule catalogue fields — omit for unknown rules (e.g. internal-error).
        if let Some(entry) = catalog(f.diag.rule_id) {
            push_kv_str(&mut buf, "evidence_tier", entry.evidence_tier, false);
            push_kv_str(&mut buf, "documentation_url", entry.documentation_url, false);
        }

        buf.push('}');
    }
    buf.push(']');
    buf
}

/// `SeverityStamp.stamp` for a `plugin_loader.*` / `plugin.<id>.*` run-level
/// row (rigor-rs#825): resolves the row's severity under the profile +
/// overrides, `None` when the resolution is `:off` and the row drops out of
/// the stream. The port's `rule_id` is the QUALIFIED id, so `rule` is the
/// short id minus the `<source_family>.` prefix (`plugin_loader.load-error`
/// → `load-error`), `qualified_rule` is `rule_id` itself, and
/// `plugin_family` is the `plugin.<id>` family — `None` for `plugin_loader`
/// (a source family, not a `plugin.` one; `SeverityStamp.plugin_family`'s
/// prefix test). A `plugin.<id>` row then answers only to its qualified id
/// or `plugin.<id>` — never its bare `load-error` or a family wildcard —
/// while a `plugin_loader` row answers qualified → bare → family.
fn stamp_plugin_row(
    row: &config::PluginLoadRow,
    profile: severity::Profile,
    user_overrides: &[(String, severity::ResolvedSeverity)],
    bleeding_overrides: &[(&str, severity::ResolvedSeverity)],
) -> Option<rigor_rules::Severity> {
    let bare = row
        .rule_id
        .strip_prefix(row.source_family)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(row.rule_id);
    let plugin_family = row
        .source_family
        .starts_with("plugin.")
        .then_some(row.source_family);
    let authored = match row.severity {
        rigor_rules::Severity::Error => severity::ResolvedSeverity::Error,
        rigor_rules::Severity::Warning => severity::ResolvedSeverity::Warning,
        rigor_rules::Severity::Info => severity::ResolvedSeverity::Info,
    };
    match severity::resolve(
        bare,
        authored,
        profile,
        user_overrides,
        bleeding_overrides,
        row.rule_id,
        plugin_family,
    ) {
        severity::ResolvedSeverity::Off => None,
        severity::ResolvedSeverity::Error => Some(rigor_rules::Severity::Error),
        severity::ResolvedSeverity::Warning => Some(rigor_rules::Severity::Warning),
        severity::ResolvedSeverity::Info => Some(rigor_rules::Severity::Info),
    }
}

/// The reference's `Diagnostic#rule` is the SHORT rule id — for a
/// non-`builtin` family it is the qualified id minus its `source_family.`
/// prefix (`plugin_loader.load-error` → `load-error`), while `builtin` rows
/// carry no prefix and pass through (`configuration-error`,
/// `pre-eval.file-not-found`).
fn json_rule_name<'a>(diag: &Diagnostic, qualified: &'a str) -> &'a str {
    if diag.source_family == "builtin" {
        return qualified;
    }
    qualified
        .strip_prefix(diag.source_family)
        .and_then(|s| s.strip_prefix('.'))
        .unwrap_or(qualified)
}

/// Flatten findings into `Rendered` rows (projecting each stored 1-based
/// line/column) for the CI formatters, then print the rendered document. Mirrors
/// the reference's `write_result` for the `DiagnosticFormats` cases: an empty
/// render (github / teamcity with no diagnostics) prints nothing; otherwise the
/// document is printed with a trailing newline (`@out.puts(output) unless
/// output.empty?`).
fn print_rendered(
    findings: &[Finding],
    render: fn(&[Rendered]) -> String,
) {
    let rows = to_rendered(findings);
    let output = render(&rows);
    if !output.is_empty() {
        println!("{output}");
    }
}

/// Byte-echoing CI formats (upstream #3483): a non-UTF-8 path is emitted as
/// its raw bytes, with the format's documented escapes applied; valid UTF-8
/// runs keep using the pinned String renderers.
fn has_lossy_path(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.path.is_lossy())
}

fn print_github(findings: &[Finding]) {
    if !has_lossy_path(findings) {
        print_rendered(findings, diagnostic_formats::render_github);
        return;
    }
    let mut out = RawText::new();
    for (i, f) in findings.iter().enumerate() {
        if i > 0 {
            out.push_str("\n");
        }
        let level = match f.diag.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "notice",
        };
        out.push_str(&format!("::{level} file="));
        out.push_bytes(&diagnostic_formats::gh_escape_prop_bytes(f.path.bytes()));
        out.push_str(&format!(",line={},col={}", f.line, f.column));
        if let Some(rule) = displayed_rule(&f.diag) {
            out.push_str(",title=");
            out.push_str(&diagnostic_formats::gh_escape_prop(rule));
        }
        out.push_str("::");
        out.push_str(&diagnostic_formats::gh_escape_data(&f.diag.message));
    }
    if !out.is_empty() {
        out.push_str("\n");
        out.write_stdout();
    }
}

fn print_checkstyle(findings: &[Finding]) {
    if !has_lossy_path(findings) {
        print_rendered(findings, diagnostic_formats::render_checkstyle);
        return;
    }
    let mut groups: Vec<(Vec<u8>, Vec<&Finding>)> = Vec::new();
    for f in findings {
        let key = f.path.bytes().to_vec();
        if let Some(group) = groups.iter_mut().find(|(p, _)| *p == key) {
            group.1.push(f);
        } else {
            groups.push((key, vec![f]));
        }
    }
    let mut out = RawText::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<checkstyle>\n");
    for (path, group) in groups {
        out.push_str("  <file name=\"");
        out.push_bytes(&diagnostic_formats::xml_escape_bytes(&path));
        out.push_str("\">\n");
        for f in group {
            out.push_str(&format!(
                "    <error line=\"{}\" column=\"{}\" severity=\"{}\" message=\"{}\"",
                f.line,
                f.column,
                f.diag.severity.as_str(),
                diagnostic_formats::xml_escape(&f.diag.message),
            ));
            if let Some(rule) = displayed_rule(&f.diag) {
                out.push_str(&format!(
                    " source=\"{}\"",
                    diagnostic_formats::xml_escape(rule)
                ));
            }
            out.push_str(" />\n");
        }
        out.push_str("  </file>\n");
    }
    out.push_str("</checkstyle>\n");
    out.write_stdout();
}

fn print_junit(findings: &[Finding]) {
    if !has_lossy_path(findings) {
        print_rendered(findings, diagnostic_formats::render_junit);
        return;
    }
    let mut out = RawText::new();
    out.push_str(&format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"rigor\" tests=\"{}\" failures=\"{}\">\n",
        findings.len(),
        findings.len()
    ));
    for f in findings {
        let mut name = f.path.bytes().to_vec();
        name.extend_from_slice(format!(":{}:{}", f.line, f.column).as_bytes());
        out.push_str("  <testcase name=\"");
        out.push_bytes(&diagnostic_formats::xml_escape_bytes(&name));
        out.push_str("\" classname=\"");
        out.push_str(&diagnostic_formats::xml_escape(
            displayed_rule(&f.diag).unwrap_or("rigor"),
        ));
        out.push_str("\">\n    <failure type=\"");
        out.push_str(f.diag.severity.as_str());
        out.push_str("\" message=\"");
        out.push_str(&diagnostic_formats::xml_escape(&f.diag.message));
        out.push_str("\" />\n  </testcase>\n");
    }
    out.push_str("</testsuite>\n");
    out.write_stdout();
}

fn print_teamcity(findings: &[Finding]) {
    if !has_lossy_path(findings) {
        print_rendered(findings, diagnostic_formats::render_teamcity);
        return;
    }
    let mut out = RawText::new();
    out.push_str(
        "##teamcity[inspectionType id='rigor' name='rigor' category='rigor' description='Rigor inspection']",
    );
    for f in findings {
        let text = match displayed_rule(&f.diag) {
            Some(rule) => format!("{} [{}]", f.diag.message, rule),
            None => f.diag.message.clone(),
        };
        let sev = match f.diag.severity {
            Severity::Error => "ERROR",
            Severity::Warning => "WARNING",
            Severity::Info => "INFO",
        };
        out.push_str("\n##teamcity[inspection typeId='rigor' message='");
        out.push_str(&diagnostic_formats::teamcity_escape(&text));
        out.push_str("' file='");
        out.push_bytes(&diagnostic_formats::teamcity_escape_bytes(f.path.bytes()));
        out.push_str(&format!("' line='{}' SEVERITY='{sev}']", f.line));
    }
    out.push_str("\n");
    out.write_stdout();
}

/// Project each finding's stored 1-based (line, column) — resolved once at
/// production ([`rigor_parse::LineIndex::line_col`]) — into the fields the CI formatters read.
/// `rule_id` is rigor-rs's qualified rule (the `builtin` family is kept bare
/// in `rule_id`).
fn to_rendered(findings: &[Finding]) -> Vec<Rendered<'_>> {
    findings
        .iter()
        .map(|f| Rendered {
            path: f.path.as_str(),
            line: f.line,
            column: f.column,
            severity: f.diag.severity,
            rule_id: displayed_rule(&f.diag),
            message: &f.diag.message,
        })
        .collect()
}

/// The rule id a diagnostic displays: the reference's path-expansion errors
/// carry `rule: nil` (no bracket, no `title=`/`source=`), while rigor-rs keeps
/// a synthetic internal id (ADR-0040) — hide it from the rendered outputs so
/// the visible row matches the reference.
fn displayed_rule(diag: &Diagnostic) -> Option<&'static str> {
    match diag.rule_id {
        "path.not-found" | "path.not-ruby" => None,
        _ => diag.qualified_rule(),
    }
}

/// CI auto-detection augmentation (ADR-51 WD7), called only for `--format text`.
/// For a stdout-native CI (GitHub Actions → `github`, TeamCity → `teamcity`) the
/// platform's annotations are emitted on top of the human output; for GitLab
/// (artifact-based) and reviewdog-routed CIs a one-line hint goes to stderr when
/// there are diagnostics. No-op when no CI is detected or detection is disabled.
fn emit_ci_detected_output(findings: &[Finding]) {
    let Some(platform) = ci_detector::detect() else {
        return;
    };
    match platform.tier {
        ci_detector::Tier::NativeStdout => {
            // Render in the platform's native stdout format on top of the text.
            // Route through the same byte-preserving writers as an explicit
            // `--format`: a non-UTF-8 path must stay raw in the auto-emitted
            // annotation too (upstream #3483).
            match platform.format {
                Some("github") => print_github(findings),
                Some("teamcity") => print_teamcity(findings),
                _ => {}
            }
        }
        ci_detector::Tier::NativeArtifact | ci_detector::Tier::Reviewdog => {
            if !findings.is_empty() {
                eprintln!("{}", ci_detected_hint(&platform));
            }
        }
    }
}

/// The stderr hint for a CI rigor can't auto-emit to stdout (GitLab artifact /
/// reviewdog-routed), mirroring the reference's `ci_detected_hint`.
fn ci_detected_hint(platform: &ci_detector::Platform) -> String {
    let tail = "see `rigor skill rigor-ci-setup`";
    match platform.tier {
        ci_detector::Tier::NativeArtifact => format!(
            "rigor: {} detected — for the inline report run \
             `rigor check --format {}` and publish it as the platform's report artifact ({tail}).",
            platform.name,
            platform.format.unwrap_or("gitlab"),
        ),
        _ => format!(
            "rigor: {} detected — Rigor has no native format for it; pipe \
             `rigor check --format checkstyle` through reviewdog, or use `--format junit` ({tail}).",
            platform.name,
        ),
    }
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Push `,"key":value_str` (or just `"key":value_str` when `first`).
/// `raw_number`: caller controls whether to quote the value.
fn push_kv_str(buf: &mut String, key: &str, value: &str, first: bool) {
    if !first {
        buf.push(',');
    }
    buf.push_str(&json_string(key));
    buf.push(':');
    buf.push_str(&json_string(value));
}

/// Append `,"key":<raw>` with `raw` spliced in as a JSON *literal*, not a
/// string. Used for the `null` a ruleless diagnostic's `rule` field carries.
fn push_kv_raw(buf: &mut String, key: &str, raw: &str) {
    buf.push(',');
    buf.push_str(&json_string(key));
    buf.push(':');
    buf.push_str(raw);
}

fn push_kv_num(buf: &mut String, key: &str, value: usize) {
    buf.push(',');
    buf.push_str(&json_string(key));
    buf.push(':');
    buf.push_str(&value.to_string());
}

// ---------------------------------------------------------------------------
// Utilities
// ---------------------------------------------------------------------------

/// Compute 1-based (line, column) from a UTF-8 byte offset into `source`.
/// Columns are counted in BYTES within the line, which is the reference's unit:
/// it reports `Prism::Location#start_column + 1`, and Prism's `start_column` is a
/// byte index into the line (`reference/rigor/lib/rigor/source/node_locator.rb`
/// documents the same convention for the inverse mapping). Counting Unicode
/// scalars instead shifted every column right of a multi-byte character, which on
/// real corpora reported the same diagnostic at a different column than the
/// reference — a parity break on 8 of the 24 survey FP candidates.
fn line_col(source: &str, byte_offset: usize) -> (usize, usize) {
    rigor_parse::LineIndex::new(source.as_bytes()).line_col(byte_offset)
}

/// The crash frame the reference appends to a non-ENOENT per-file read error
/// (`CrashSignature.check_rule_message` -> `crash_frame`, the first
/// `lib/rigor/` backtrace frame relativized). Pinned to reference v0.4.8
/// `Runner#parse_source`'s `Prism.parse_file` call; update on a pin bump if
/// the line moves (the parity harness compares the full message tuple).
const REFERENCE_READ_CRASH_FRAME: &str =
    "lib/rigor/analysis/runner.rb:2561:in 'Prism.parse_file'";

/// A per-file read failure as the reference reports it (`Runner#analyze_file_body`):
/// `Errno::ENOENT` is rescued separately and carries `e.message` verbatim
/// (`No such file or directory - <path>`); every other OS error folds into
/// `CrashSignature.check_rule_message` (`internal analyzer error: Errno::<NAME>:
/// <strerror> - <path> (<frame>)`). Both are ruleless `error` rows at 1:1.
/// `None` for errors without an OS errno (e.g. invalid UTF-8), which keep the
/// pre-existing stderr path.
fn read_error_diagnostic(path: &str, err: &std::io::Error) -> Option<Diagnostic> {
    let raw = err.raw_os_error()?;
    let class = ruby_errno_class(err)?;
    let full = err.to_string();
    let suffix = format!(" (os error {raw})");
    let base = full.strip_suffix(&suffix).unwrap_or(&full);
    let message = if class == "ENOENT" {
        format!("{base} - {path}")
    } else {
        format!(
            "internal analyzer error: Errno::{class}: {base} - {path} ({REFERENCE_READ_CRASH_FRAME})"
        )
    };
    Some(Diagnostic {
        rule_id: rigor_rules::NO_RULE,
        start_offset: 0,
        end_offset: 0,
        message,
        severity: Severity::Error,
        source_family: "builtin",
        receiver_type: None,
        receiver_classes: None,

        method_name: None,
        project_definition_site: None,
    })
}

/// The Ruby `Errno` class name for a Rust OS error (the subset a read can
/// raise; `None` for an errno the reference would name differently rather than
/// guessing a class).
#[cfg(unix)]
fn ruby_errno_class(err: &std::io::Error) -> Option<&'static str> {
    match err.raw_os_error()? {
        libc::ENOENT => Some("ENOENT"),
        libc::EISDIR => Some("EISDIR"),
        libc::ELOOP => Some("ELOOP"),
        libc::EACCES => Some("EACCES"),
        libc::EPERM => Some("EPERM"),
        libc::ENOTDIR => Some("ENOTDIR"),
        libc::EINVAL => Some("EINVAL"),
        libc::EIO => Some("EIO"),
        libc::ENAMETOOLONG => Some("ENAMETOOLONG"),
        _ => None,
    }
}

#[cfg(not(unix))]
fn ruby_errno_class(err: &std::io::Error) -> Option<&'static str> {
    match err.kind() {
        std::io::ErrorKind::NotFound => Some("ENOENT"),
        std::io::ErrorKind::PermissionDenied => Some("EACCES"),
        std::io::ErrorKind::IsADirectory => Some("EISDIR"),
        std::io::ErrorKind::NotADirectory => Some("ENOTDIR"),
        _ => None,
    }
}

/// One diagnostic per raw Prism parse ERROR, in Prism's own order.
///
/// Ports the reference's `Runner#parse_diagnostics`:
///
/// ```ruby
/// parse_result.errors.map do |error|
///   location = error.location
///   Diagnostic.new(path: path, line: location.start_line,
///                  column: location.start_column + 1,
///                  message: error.message, severity: :error)
/// end
/// ```
///
/// So: **1:1 with `errors`, no filtering and no dedupe** — two errors on one
/// line stay two rows; `severity: :error`; `rule` defaulted, i.e. `nil`, here
/// [`rigor_rules::NO_RULE`]; the message verbatim from Prism. `warnings` are
/// NOT reported (the reference never reads them here — measured, not assumed).
/// The location travels as the byte offsets it already is: `line_col` resolves
/// them to Prism's `start_line` / `start_column + 1`, because it counts BYTES
/// from the line start and adds one, which is exactly Prism's column.
fn parse_diagnostics(result: &rigor_parse::ruby_prism::ParseResult<'_>) -> Vec<Diagnostic> {
    result
        .errors()
        .map(|error| {
            let location = error.location();
            Diagnostic {
                rule_id: rigor_rules::NO_RULE,
                start_offset: location.start_offset(),
                end_offset: location.end_offset(),
                message: error.message().to_string(),
                severity: Severity::Error,
                source_family: "builtin",
                receiver_type: None,
                receiver_classes: None,

                method_name: None,
                project_definition_site: None,
            }
        })
        .collect()
}

/// Build the synthetic `internal-error` diagnostic emitted when a file panics
/// during parse/lower/analyze (ADR-0016 never-crash). `:info`, never `:error`:
/// it is a rigor-rs-specific out-of-band signal with no reference counterpart, so
/// info-severity excludes it from the differential harness's error/warning parity
/// gate — a crashed file never counts as a false positive.
fn internal_error_diag(msg: String) -> Diagnostic {
    internal_error_finding(format!("internal error while analysing file: {msg}"))
}

/// The `internal-error` finding for a file refused by the depth bound
/// (rigor-rs#412, ADR-0045): the same rule, severity and failing exit as a
/// panicked file, but carrying the refusal's own message, since nothing
/// panicked.
fn depth_refusal_diag(msg: String) -> Diagnostic {
    internal_error_finding(msg)
}

fn internal_error_finding(message: String) -> Diagnostic {
    Diagnostic {
        rule_id: "internal-error",
        start_offset: 0,
        end_offset: 0,
        message,
        severity: Severity::Info,
        source_family: "builtin",
        receiver_type: None,
        receiver_classes: None,

        method_name: None,
        project_definition_site: None,
    }
}

/// The stderr line for a file whose analysis panicked (ADR-0016).
fn internal_panic_line(verb: &str, path: &str, msg: &str) -> String {
    format!("rigor {verb}: internal panic on {path}: {msg}")
}

/// The stderr line for a file refused by the depth bound (rigor-rs#412).
fn depth_skip_line(verb: &str, path: &str, msg: &str) -> String {
    format!("rigor {verb}: skipped {path}: {msg}")
}

/// Extract a human-readable description from a panic payload.
fn panic_message(payload: &dyn std::any::Any) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Minimal JSON string escaper for the small, ASCII-ish strings we emit.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Tests for the additive CI output formats (github / sarif).
// ---------------------------------------------------------------------------
#[cfg(test)]
mod analysis_stack_audit;
#[cfg(test)]
mod tests;
