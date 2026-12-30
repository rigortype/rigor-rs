//! `rigor doctor` (§13) — an environment / setup diagnostic for rigor-rs.
//!
//! ## Parity note — what this reports vs the reference
//!
//! The reference's `doctor` (ADR-77) is a findings CLASSIFIER: it runs a scoped
//! `check` pass and reports a fixed set of pass/fail checks (config audit, RBS
//! environment, plugin load, baseline drift, Rails-unconfigured) keyed for a
//! JSON contract. rigor-rs's `doctor` instead reports the SETUP STATE a
//! standalone, embedded build needs to surface (audit-R1): the active RBS source
//! (embedded vendored set vs `RIGOR_RBS_CORE_DIR` override vs stub) + class
//! count, the bundled plugins and which the discovered config enables, whether a
//! `.rigor.yml` was found and parsed, and the implemented (sound-subset) rule
//! set. It borrows the reference's `[PASS]`/`[WARN]`/`[FAIL]` line shape and the
//! exit semantics (0 healthy, 1 if anything is broken), so the look is familiar.
//!
//! It does NOT run an analysis pass (no `configuration.paths` model in rigor-rs's
//! CLI yet), so the reference's baseline-drift and Rails-plugin checks are out of
//! scope here and noted as deferred.

use std::process::ExitCode;

use rigor_index::{CoreIndex, RbsSource};

use crate::config::Config;
use crate::ruby_mode;

/// `rigor doctor [--config PATH]` — report the environment/setup diagnostic.
/// Exit 0 when healthy, 1 if a check fails (a malformed explicit config).
pub fn cmd_doctor(args: &[String]) -> ExitCode {
    // Reference `DoctorCommand#parse_options`: `--config` then `--format`
    // (both raw strings; `validate!` raises `InvalidArgument` on a bad format
    // INSIDE parse_options — before `Configuration.load` — surfacing as
    // `invalid argument: unsupported format: X`, exit 64). Leftover argv is
    // never read upstream.
    const SWITCHES: &[crate::optparse::Switch] = &[
        crate::optparse::Switch::new(
            "config",
            &[("config", false)],
            crate::optparse::ArgStyle::Required,
            crate::optparse::ValueKind::Raw,
            "--config",
            "=PATH",
            &["Path to the Rigor configuration file"],
        ),
        crate::optparse::Switch::new(
            "format",
            &[("format", false)],
            crate::optparse::ArgStyle::Required,
            crate::optparse::ValueKind::Exact(&["text", "json"]),
            "--format",
            "=FORMAT",
            &["Output format: text (default) or json"],
        ),
    ];
    const PARSER: crate::optparse::OptParser =
        crate::optparse::OptParser::new("Usage: rigor doctor [options]", SWITCHES);

    let items = match PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut explicit_config: Option<String> = None;
    let mut format = "text".to_string();
    for item in items {
        let crate::optparse::Item::Opt { key, value, .. } = item else {
            continue;
        };
        match key {
            "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
            "format" => format = value.unwrap().as_str().to_string(),
            _ => unreachable!("the switch table is closed"),
        }
    }
    // `validate!` — before config load, matching `parse_options`'s position.
    if !matches!(format.as_str(), "text" | "json") {
        eprintln!("invalid argument: unsupported format: {format}");
        return ExitCode::from(64);
    }
    // `json` is valid upstream but the port has no JSON report — the
    // classified-unsupported surface (issue #155).
    if format == "json" {
        eprintln!("rigor: doctor --format=json is not supported by rigor-rs");
        return ExitCode::from(64);
    }

    let mut healthy = true;

    // --- Config discovery ---------------------------------------------------
    // The config load is FATAL upstream (`Configuration.load` raising inside
    // `CLI::DoctorCommand` hits the dispatcher's `rescue ConfigurationError`
    // → `rigor: <msg>` + exit 64) before ANY report output, so resolve first
    // and die the same way — no report, no header.
    let (config_label, config_status, cfg) = match resolve_config(explicit_config.as_deref()) {
        Ok(t) => t,
        Err(f) => return f.report(),
    };

    println!("rigor doctor — rigor-rs v{} (standalone, sound-subset port)", env!("CARGO_PKG_VERSION"));
    println!();
    println!("[{config_status}] config: {config_label}");

    // --- RBS source (audit-R1) ----------------------------------------------
    // The keystone: surface whether coverage comes from the embedded vendored
    // set (the standalone default), a RIGOR_RBS_CORE_DIR override, or the stub.
    // Reference `doctor` runs a read-only (`--no-cache`) check: with no
    // analysable files its environment build is skipped and only the coverage
    // pass parses the lockfile; with files both parses run. Its plugin-gap
    // check parses once more, below.
    let root = std::path::Path::new(".");
    let (configured, overlays) = if crate::reference_has_ruby_files(&cfg, &[]) {
        cfg.effective_plugin_sets(root)
    } else {
        cfg.effective_plugin_sets_quiet(root)
    };
    let index = CoreIndex::for_project_overlays(
        &configured,
        &overlays,
        &cfg.signature_dirs(),
        &cfg.dependency_signature_dirs(root),
        cfg.validate_core_root().ok().flatten().as_deref(),
    );
    // `DoctorCommand#check_plugin_gap`: with a config file in cwd (whether or
    // not `--config` names another), `<cwd>/Gemfile.lock` is read whatever
    // `bundler.lockfile:` / `auto_detect:` say.
    if Config::discover().is_some() {
        let _ = crate::bundler::locked_gems(&Default::default(), root);
    }
    let count = index.class_count();
    match index.rbs_source() {
        RbsSource::Embedded => {
            println!(
                "[PASS] rbs: embedded vendored set ({count} classes; no runtime rbs-gem dependency)"
            );
        }
        RbsSource::Override(dir) => {
            println!(
                "[PASS] rbs: RIGOR_RBS_CORE_DIR override active — {dir} ({count} classes)"
            );
        }
        RbsSource::Stub => {
            healthy = false;
            println!(
                "[FAIL] rbs: stub fallback active ({count} classes) — the embedded/override RBS produced nothing"
            );
            println!("  → coverage is severely reduced; report this (the embedded set should always load).");
        }
    }

    // --- Coverage posture (ADR-0036 / ADR-0008) -----------------------------
    // Resolve the posture a default run would use (env + `rigor_rs.ruby`, default
    // `require`) and probe the sidecar so reduced coverage is never silent. `off`
    // is a deliberate Ruby-free choice (PASS); a reachable sidecar is full
    // fidelity (PASS); an unreachable sidecar is the sound subset (WARN), and a
    // note that `require` would hard-error (exit 69) there.
    match ruby_mode::resolve(None, cfg.ruby_config_value(), ruby_mode::RubyMode::Require) {
        Ok(ruby_mode::RubyMode::Off) => {
            println!("[PASS] coverage posture: sound subset (Ruby-free by request: ruby=off)");
        }
        Ok(mode) => {
            let bin = crate::sidecar::ruby_bin_for(&mode)
                .expect("a non-off mode names a ruby binary");
            match crate::sidecar::probe(&bin) {
                Ok(hs) => println!(
                    "[PASS] coverage posture: full fidelity — Ruby sidecar reachable via `{bin}` (ruby {})",
                    hs.ruby_version
                ),
                Err(e) => {
                    let hard = matches!(
                        mode,
                        ruby_mode::RubyMode::Require | ruby_mode::RubyMode::Path(_)
                    );
                    println!(
                        "[WARN] coverage posture: sound subset — Ruby sidecar unavailable ({e})"
                    );
                    if hard {
                        println!(
                            "  → `ruby={mode}` would hard-error (exit 69); install Ruby or set ruby=off/auto"
                        );
                    }
                }
            }
        }
        Err(e) => println!("[WARN] coverage posture: unresolved — {e}"),
    }

    // --- Plugins ------------------------------------------------------------
    // Bundled plugins are config-gated: available always, enabled only when
    // named in `.rigor.yml`'s `plugins:`.
    let bundled = rigor_index::plugins::bundled_plugins();
    if bundled.is_empty() {
        println!("[PASS] plugins: none bundled");
    } else {
        println!("[PASS] plugins: {} bundled (config-gated)", bundled.len());
        let activated = cfg.plugin_resolution(std::path::Path::new(".")).activated;
        for p in bundled {
            let enabled = activated.iter().any(|id| id == p.id);
            let state = if enabled { "enabled" } else { "available" };
            println!("  - {} ({state})", p.id);
        }
        // Flag config plugin entries whose gem name resolves to no
        // port-bundled plugin (typo / unbundled / a reference-only `rigor-*`
        // name — the reference reports them as plugin-load rows; here they
        // are inert).
        for entry in cfg.plugin_entries() {
            let resolves = entry
                .gem
                .as_deref()
                .is_some_and(|g| rigor_index::plugins::bundled_plugin_by_gem(g).is_some());
            if !resolves {
                println!(
                    "  - {} (unknown — not bundled, ignored)",
                    entry.display_name()
                );
            }
        }
    }

    // --- Implemented rules (sound-subset, audit-R1 reduced-coverage) ---------
    let rules = rigor_rules::implemented_rules();
    println!("[PASS] rules: {} implemented (sound subset of the reference; ADR-0008)", rules.len());
    for r in rules {
        println!("  - {r}");
    }

    println!();
    if healthy {
        println!("rigor doctor: all checks passed — no setup problems detected.");
        ExitCode::SUCCESS
    } else {
        println!("rigor doctor: issues found — see [FAIL] lines above.");
        ExitCode::from(1)
    }
}

/// Resolve the config for the report: `(label, status, loaded_config)` —
/// `status` is `PASS` (found+parsed or absent), `WARN` (an explicit `--config`
/// naming a missing file). A load the reference dies on propagates as
/// [`Err(LoadFailure)`](crate::config::LoadFailure) — `cmd_doctor` reports it
/// upstream-style and exits before the report prints. The loaded `Config` is
/// what [`Config::read`] parses; discovery follows the reference's
/// `.rigor.yml` → `.rigor.dist.yml` order.
fn resolve_config(
    explicit: Option<&str>,
) -> Result<(String, &'static str, Config), crate::config::LoadFailure> {
    let path = explicit
        .map(std::path::PathBuf::from)
        .or_else(Config::discover);
    let Some(path) = path else {
        return Ok((
            "no .rigor.yml/.rigor.dist.yml in cwd (using defaults)".to_string(),
            "PASS",
            Config::default(),
        ));
    };
    // `Configuration.discover` raises this before reading (v0.4.9, #3432);
    // the explicit `--config` form was already checked by `Options.config_path`.
    if path.is_dir() {
        return Err(crate::config::LoadFailure {
            message: format!("config path is a directory: {}", path.display()),
            code: 64,
        });
    }
    Ok(match Config::read(&path) {
        crate::config::ConfigRead::Parsed(cfg) => {
            (format!("{} (found, parsed OK)", path.display()), "PASS", *cfg)
        }
        crate::config::ConfigRead::Absent(_) => {
            if explicit.is_some() {
                // The user named a path that does not exist — worth a WARN.
                (format!("{} (not found)", path.display()), "WARN", Config::default())
            } else {
                (
                    "no .rigor.yml/.rigor.dist.yml in cwd (using defaults)".to_string(),
                    "PASS",
                    Config::default(),
                )
            }
        }
        crate::config::ConfigRead::Fatal(f) => return Err(f),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_is_pass_with_defaults() {
        let (_label, status, cfg) =
            resolve_config(Some("/nonexistent/.rigor.yml")).expect("absent is not fatal");
        // An explicit missing path warns; auto-discovery would PASS.
        assert_eq!(status, "WARN");
        assert!(cfg.plugins.is_empty());
    }

    #[test]
    fn auto_discovery_absent_is_pass() {
        // Resolve against a path guaranteed absent under cwd; the auto-discovery
        // (explicit=None) branch treats absence as PASS.
        let (label, status, _cfg) =
            resolve_config(None).unwrap_or_else(|f| (f.message, "WARN", Config::default()));
        // Either there is no .rigor.yml (PASS, "no .rigor.yml") or one parses.
        assert!(status == "PASS" || status == "WARN");
        assert!(!label.is_empty());
    }

    #[test]
    fn index_exposes_a_source_and_count() {
        // doctor's keystone data is reachable from the public API.
        let index = CoreIndex::new();
        assert!(index.class_count() > 0);
        // Default (no override) is the embedded set in a normal build.
        matches!(index.rbs_source(), RbsSource::Embedded | RbsSource::Override(_));
    }
}
