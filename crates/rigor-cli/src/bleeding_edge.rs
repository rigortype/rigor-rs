//! ADR-50 § WD2 — the bleeding-edge overlay (a faithful port of the reference's
//! `Rigor::BleedingEdge` + the `show-bleedingedge` command).
//!
//! A Rigor-maintained set of the NEXT MAJOR's queued changes — severity-map
//! promotions and new-discipline rule enablements — a user can adopt early via
//! `bleeding_edge:` in `.rigor.yml` or `--bleeding-edge[=LIST]` on `check`. It
//! is versioned with the tool, NOT a user-supplied file (the inspectable
//! counterpart to PHPStan's `bleedingEdge` include). Feature ids are
//! kebab-case DISCIPLINE names (contract vocabulary): a discipline may grow to
//! cover more rules without its id going stale, and a feature graduates to
//! default-on at a major by being removed from [`FEATURES`].
//!
//! rigor-rs consumes ONE feature in the engine today (`use-of-void-value`
//! gates the `static.value-use.void` collector); the registry carries the full
//! overlay verbatim so `show-bleedingedge` and the selector semantics match
//! the reference byte-for-byte (`reject-unparseable-signatures` promotes rules
//! rigor-rs does not emit — its adoption is inert here, exactly as an unknown
//! rule id is inert there).

use std::process::ExitCode;

use crate::config::{BleedingEdgeSelector, Config};
use crate::severity::ResolvedSeverity;

/// One queued change (reference `BleedingEdge::Feature`).
pub struct Feature {
    /// The stable feature id (contract vocabulary).
    pub id: &'static str,
    /// A one-line description of what it changes.
    pub summary: &'static str,
    /// `severity` or `behaviour` (reference `BleedingEdge::KINDS`).
    pub kind: &'static str,
    /// Canonical rule id → the severity the feature imposes (rendered by
    /// `show-bleedingedge`; the engine gate reads only [`Feature::id`]).
    pub severity_overrides: &'static [(&'static str, &'static str)],
}

/// The overlay, verbatim from the pinned reference (`bleeding_edge.rb`).
pub const FEATURES: &[Feature] = &[
    Feature {
        id: "reject-unparseable-signatures",
        kind: "severity",
        summary: "A broken `signature_paths:` RBS set fails the run instead of degrading it \
                  silently. An unparseable `.rbs` is otherwise skipped with a warning; a \
                  duplicate-declaration conflict (a file that parses fine but collides on resolve \
                  — typically against Rigor's own bundled RBS) collapses the whole env with a \
                  warning; and a duplicate METHOD definition collapses one class's method surface \
                  the same way. Each leaves the run quieter rather than cleaner. This treats all \
                  three as a build error, the way a broken source file already is.",
        severity_overrides: &[
            ("rbs.coverage.quarantined-signature", "error"),
            ("rbs.coverage.environment-build-failed", "error"),
            ("rbs.coverage.definition-build-failed", "error"),
        ],
    },
    Feature {
        id: "use-of-void-value",
        kind: "severity",
        summary: "Using a value recovered from an author-declared `-> void` return in value \
                  context (an assignment right-hand side, a call receiver, or an argument) \
                  becomes a `:warning`. An explicit `-> void` is the strongest possible \"do not \
                  rely on this return\" signal, so the direct-dispatch case is FP-narrow; a \
                  bare-statement `void` result and a legitimate `top` value both stay silent. Off \
                  by default because a new required diagnostic is an ADR-50 WD1 compatibility \
                  change (ADR-100 WD2).",
        severity_overrides: &[("static.value-use.void", "warning")],
    },
    Feature {
        id: "plugin-api-surface",
        kind: "severity",
        summary: "In plugin source (code inside a class that inherits `Rigor::Plugin::Base`), a call on a value \
                  typed by a `Rigor::Plugin` interface (`_Scope`, `_Environment`, `_Services`, ...) to a member \
                  the interface does not declare becomes a `:warning` (`plugin.api-surface`). The engine object \
                  answers such a call today, so it is not `call.undefined-method`; it is outside the plugin API \
                  Rigor promises to keep (ADR-128).",
        severity_overrides: &[("plugin.api-surface", "warning")],
    },
    Feature {
        id: "discovery-seeded-mutation-sites",
        kind: "behaviour",
        summary: "`rigor coverage --protection --mutation` (Tier 2) measures against the same cross-file \
                  project discovery Tier 1 already seeds, instead of an empty scope — both when picking the \
                  sites and when re-analysing each breakage to decide whether it was caught. A call whose \
                  receiver is a project class declared in a *sibling* file (`Post.where`, \
                  `Rigor::Protection::Mutator.new`) then resolves to the type it really has rather than \
                  `Dynamic`, so the site is measured instead of dropped — and a breakage there can actually \
                  be caught. This makes the two tiers judge a site \
                  by one standard, but it ADDS sites to the denominator, so the reported effectiveness ratio \
                  goes DOWN on the same code — and `--threshold=RATIO` exits 1 when that ratio falls below a \
                  number pinned in CI. Off by default for that reason: it is a queued change for the next \
                  major, not a fix you should be opted into mid-release.",
        severity_overrides: &[],
    },
    Feature {
        id: "dependent-closure-kill-oracle",
        kind: "behaviour",
        summary: "`rigor coverage --protection --mutation` (Tier 2) decides a breakage was caught when the \
                  diagnostic appears anywhere in the mutated file OR the files that depend on it, instead of \
                  in the mutated file alone. Changing what a method returns is caught in its *callers* — the \
                  cross-file reach the analyzer exists for — and that catch is scored as a miss today. The \
                  measurement re-analyses the dependent closure (ADR-46's dependency graph) against the \
                  mutated bytes, so those catches count. It can only ADD kills, never remove one, so the \
                  reported ratio moves up or not at all; a recorded ratio nonetheless stops being comparable \
                  with one measured without it. It costs roughly a third more wall time per mutant, and on \
                  the two corpora measured so far (Rigor's own `lib`, redmine `app/models`) it added no \
                  kills — every surviving breakage there is one the analyzer reports nowhere at all, not one \
                  it reports in a caller.",
        severity_overrides: &[],
    },
];

/// ADR-50 § WD7 — the ids that have already graduated to default-on.
pub const GRADUATED: &[&str] = &["effects-on-by-default"];

/// Feature ids named by a selector that are NOT in the overlay (typo /
/// graduated / from a newer gem). Surfaced by `rigor show-bleedingedge` as a
/// hint; never an error.
#[must_use]
pub fn unknown_selected_ids(selector: &BleedingEdgeSelector) -> Vec<&str> {
    let named: Vec<&str> = match selector {
        BleedingEdgeSelector::List(ids) => ids.iter().map(String::as_str).collect(),
        BleedingEdgeSelector::All { except } => except.iter().map(String::as_str).collect(),
        BleedingEdgeSelector::None => Vec::new(),
    };
    named
        .into_iter()
        .filter(|id| !FEATURES.iter().any(|feature| feature.id == *id))
        .collect()
}

/// The merged severity-override map the ACTIVE features impose for a selector
/// (reference `BleedingEdge.severity_overrides_for`) — composed BELOW the
/// user's own `severity_overrides:` and ABOVE the profile table in
/// [`crate::severity::resolve`]. Later features win on a (hypothetical) rule
/// collision, matching the reference's hash merge order.
#[must_use]
pub fn severity_overrides_for(
    selector: &BleedingEdgeSelector,
) -> Vec<(&'static str, ResolvedSeverity)> {
    let mut out: Vec<(&'static str, ResolvedSeverity)> = Vec::new();
    for f in FEATURES {
        if !selector.activates(f.id) {
            continue;
        }
        for (rule, sev) in f.severity_overrides {
            let Some(sev) = ResolvedSeverity::from_str(sev) else { continue };
            if let Some(slot) = out.iter_mut().find(|(r, _)| r == rule) {
                slot.1 = sev;
            } else {
                out.push((rule, sev));
            }
        }
    }
    out
}

/// `rigor show-bleedingedge` — print the overlay + what the cwd's config
/// adopts, byte-matching the reference command's text output.
pub fn cmd_show_bleedingedge(args: &[String]) -> ExitCode {
    // Reference `ShowBleedingedgeCommand#parse_options`: `--format` is a
    // `%w[text json]` list, `--config` a raw path.
    const SWITCHES: &[crate::optparse::Switch] = &[
        crate::optparse::Switch::new(
            "format",
            &[("format", false)],
            crate::optparse::ArgStyle::Required,
            crate::optparse::ValueKind::Exact(&["text", "json"]),
            "--format",
            "=FORMAT",
            &["Output format (text | json). Default: text."],
        ),
        crate::optparse::Switch::new(
            "config",
            &[("config", false)],
            crate::optparse::ArgStyle::Required,
            crate::optparse::ValueKind::Raw,
            "--config",
            "=PATH",
            &["Path to a .rigor.yml (default: auto-discovery)."],
        ),
    ];
    const PARSER: crate::optparse::OptParser =
        crate::optparse::OptParser::new("Usage: rigor show-bleedingedge [options]", SWITCHES);

    let items = match PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut format = "text".to_string();
    let mut explicit_config: Option<String> = None;
    for item in items {
        let crate::optparse::Item::Opt { key, value, .. } = item else {
            continue;
        };
        match key {
            "format" => format = value.unwrap().as_str().to_string(),
            "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
            _ => unreachable!("the switch table is closed"),
        }
    }
    let cfg = match Config::load(explicit_config.as_deref().map(std::path::Path::new)) {
        Ok(c) => c,
        // Upstream this command rescues ANY StandardError from
        // `Configuration.load` itself and reports it as
        // `show-bleedingedge: could not load configuration: <msg>` + exit 64
        // (`run` → `EXIT_USAGE`) — not the dispatcher's `rigor:` surface, and
        // always 64 even for the uncaught-`Errno` cases.
        Err(f) => {
            eprintln!("show-bleedingedge: could not load configuration: {}", f.message);
            return ExitCode::from(64);
        }
    };
    // `render_json` is upstream-only — the port has no JSON overlay report.
    // Reached only after a successful config load (upstream's `case` on format
    // sits after `load_configuration`).
    if format == "json" {
        eprintln!("rigor: show-bleedingedge --format=json is not supported by rigor-rs");
        return ExitCode::from(64);
    }
    let selector = cfg.bleeding_edge_selector();
    println!("Bleeding-edge overlay (ADR-50 § WD2)");
    println!();
    if FEATURES.is_empty() {
        println!("The overlay is empty in this release — no features are queued for");
        println!("the next major. The `bleeding_edge:` mechanism is wired and ready;");
        println!("there is simply nothing to adopt yet.");
    } else {
        println!("{} feature(s) queued for the next major:", FEATURES.len());
        println!();
        for f in FEATURES {
            println!("  {} [{}]", f.id, f.kind);
            println!("    {}", f.summary);
            for (rule, sev) in f.severity_overrides {
                println!("    severity: {rule} → :{sev}");
            }
        }
    }
    if !GRADUATED.is_empty() {
        println!();
        println!("Graduated — on by default, no longer selectable:");
        for id in GRADUATED {
            println!("  {id}");
        }
    }
    println!();
    let adopted: Vec<&str> =
        FEATURES.iter().map(|f| f.id).filter(|id| selector.activates(id)).collect();
    if adopted.is_empty() {
        println!("Your configuration adopts: (none)");
    } else {
        println!("Your configuration adopts: {}", adopted.join(", "));
    }
    let unknown = unknown_selected_ids(&selector);
    if !unknown.is_empty() {
        println!(
            "Selected but not in this overlay (ignored): {}",
            unknown.join(", ")
        );
    }
    ExitCode::SUCCESS
}
