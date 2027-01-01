//! `rigor effects [--full] [--format text|json] [PATHS…]` — the effect-summary
//! REPORT (ADR-0043 slice 2).
//!
//! # Why the report ships in slice 2 and not slice 5
//!
//! ADR-0043's table gives `rigor effects` to slice 5, but slice 2's gate is "0
//! OVER on the fixture set" and the only instrument that computes it —
//! `harness/effects_diff.py` — invokes `rigor effects --full --format=json`.
//! With no such command the differential reports NOT-IMPLEMENTED, every oracle
//! method counts UNDER, and `OVER` is **0 by construction**: a slice whose gate
//! cannot fail has not been gated. So the report surface comes forward and the
//! snapshot family (`update` / `check` / `diff` / `explain`), the judgment half
//! of `--no-tolerated-effects` and the polished text renderer stay in slice 5.
//!
//! # What this reports, and how honest it is about the rest
//!
//! The JSON's `effects` key is upstream's TRANSITIVE lane; this slice computes
//! the DIRECT one and prints it there, which is a subset (transitive is direct
//! joined with every project method reached) and therefore an UNDER.
//!
//! `exhaustive` and `causes` are slice 3's ([`collect`]): the bit is the
//! TRANSITIVE reading, tainted by every producer the collector cannot rule out
//! and by every call that could carry taint in along a project edge. `causes`
//! is `[[cause, detail], …]` with `cause` drawn from upstream's closed
//! `TaintCause::ALL` enum — the out-of-enum `port-incomplete` marker slice 2
//! shipped is RETIRED, because it broke the port's own
//! `causes.empty? == exhaustive` invariant.
//!
//! Two self-defenses sit beside them, both of them under-claims by construction:
//!
//! - **`"declared": []` on every method.** The declared lane is copied from the
//!   author's annotation, and it is the one lane graded as an EXACT match — so
//!   a port that cannot compute it must not report a method that HAS one. The
//!   self-defense is total: a project that could produce a declared lane at all
//!   reports `methods: {}`, which is always an under-claim.
//!   [`carries_effect_annotations`].
//!
//!   Upstream has **four** producers of that lane, and the predicate covers all
//!   four (issue #114; the slice-6 probe § 6 measured what covering only two
//!   costs — a project with `effects.envelopes:` scored 1 DECLARED-MISMATCH and
//!   a `plugins:`-only project scored 3, both FATAL, both on correct code):
//!
//!   | producer | reference | this predicate's arm |
//!   |---|---|---|
//!   | `import_envelope` — an envelope at a call site | `unit_scan.rb:337` | the `ANNOTATION_HINT` line scan over the project's `sig/` + `.rb` (envelope strata 1–3) **and** `effects.envelopes:` (stratum 4) |
//!   | `attribute` — the project's `effects.attribution:` table | `unit_scan.rb:370` | `effects.attribution:` |
//!   | `attribute_plugin` — a loaded plugin's effect rows | `unit_scan.rb:258` | `plugins:` non-empty |
//!   | `FrameworkUnits` — plugin-synthesised units born with a lane | `framework_units.rb:155` | `plugins:` non-empty |
//!
//!   The direction this forces reads backwards at face value — parity with the
//!   reference here means MORE suppression, not less — and it is only
//!   reconciled by ADR-0043 § 2's exact-match rule: lane-absent == lane-empty,
//!   so silence is the sole sound answer for a lane the port cannot compute.
//!
//!   One RESIDUAL, stated rather than hidden: envelope stratum 5 — annotated
//!   members of the BUILT RBS environment (gem-shipped signatures, bundled
//!   overlays, core RBS) — has no arm of its own. At the pin the only `%a{…}`
//!   in installed core/stdlib RBS is one `%a{pure}` in `core/regexp.rbs`, an
//!   EMPTY bound that produces no declared label, and the non-empty ones live
//!   in plugin RBS, which the `plugins:` arm covers. What is left uncovered is a
//!   third-party gem shipping an annotated `.rbs` into a project that names no
//!   plugin. Closing it needs an RBS annotation reader the port does not have
//!   (`crates/rigor-index/src/rbs.rs` carries no `%a{…}` handling at all).
//! - **No `"exhaustive": true` from a plugin-bearing project.** A plugin's rows
//!   move the bit the UNSAFE way: a non-discharging row taints
//!   (`unit_scan.rb:262`), and plugins additionally synthesise framework units
//!   (`scanner.rb:163`) that widen the selector set the edge taint reads. The
//!   port has no plugin effect stratum at all, so a project whose `.rigor.yml`
//!   configures `plugins:` gets every bit withheld. [`configures_plugins`].
//!
//!   Since #114 this is SUBSUMED at the `cmd_effects` call site — the same
//!   `plugins:` list now suppresses the whole report, so [`report_rows`] is only
//!   ever reached with `plugins: false` from there. It is kept rather than
//!   deleted because it is the narrower and independently correct rule for the
//!   one lane a plugin moves, it is the arm that survives whenever the declared
//!   lane does land (ADR-0043 slice 6+), and deleting a working FP-safety
//!   mechanism to tidy up a subsumption is how this repo has been burned before.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod collect;
mod memo_shape;
mod narrowing;
mod ownership;

use collect::Summary;

const USAGE: &str = "Usage: rigor effects [options] [paths]";

/// Upstream's `SignatureSources::ANNOTATION_HINT`
/// (`lib/rigor/effects/signature_sources.rb:27`), spelled as a scan rather than
/// a regex: `%a{` then optional space then either `pure` + optional space + `}`
/// or `rigor:v1:effect` at a word boundary. It is a ROUTING test upstream and
/// the whole test here — slice 2 never parses an envelope, it only refuses to
/// report a project that has one.
fn annotation_hint(line: &str) -> bool {
    let mut rest = line;
    while let Some(at) = rest.find("%a{") {
        let tail = rest[at + 3..].trim_start_matches([' ', '\t']);
        if let Some(after) = tail.strip_prefix("pure") {
            if after.trim_start_matches([' ', '\t']).starts_with('}') {
                return true;
            }
        }
        if let Some(after) = tail.strip_prefix("rigor:v1:effect") {
            // `\b` — the directive must not run into a longer word.
            if !after.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                return true;
            }
        }
        rest = &rest[at + 3..];
    }
    false
}

/// `rigor effects` — the report. Exit 0 always; 64 on a usage error.
pub fn cmd_effects(args: &[String]) -> ExitCode {
    // The reference's `run` dispatches on `@argv.first` BEFORE any option
    // parsing — a verb in a later position is just a report path.
    match args.first().map(String::as_str) {
        Some("help" | "--help" | "-h") => {
            println!("{}", help());
            return ExitCode::SUCCESS;
        }
        // The snapshot family (upstream `EffectsSnapshotCommand::VERBS`).
        // Named explicitly so the message says which slice owns them — and
        // deliberately NOT phrased as an unknown command, which
        // `harness/effects_diff.py` reads as "the port has no `effects`
        // subcommand at all".
        Some(verb @ ("update" | "check" | "diff" | "explain")) => {
            eprintln!(
                "rigor-rs: `effects {verb}` (the committed effect snapshot) is not yet \
                 implemented — ADR-0043 slice 5"
            );
            return ExitCode::from(2);
        }
        _ => {}
    }

    // Reference `EffectsCommand#parse_options`, `opts.on` order. `--format` is
    // a RAW string — a non-member is the post-parse `usage_error` (`unsupported
    // format: X` + USAGE on stderr, 64); `--label` is repeatable and
    // comma-split; `--limit` is `accept Integer`.
    use crate::optparse::{ArgStyle, Item, OptParser, Switch, ValueKind};
    const SWITCHES: &[Switch] = &[
        Switch::new("config", &[("config", false)], ArgStyle::Required, ValueKind::Raw, "--config", "=PATH", &["Path to the Rigor configuration file"]),
        Switch::new("format", &[("format", false)], ArgStyle::Required, ValueKind::Exact(&["text", "json"]), "--format", "=FORMAT", &["Output format: text (default) or json"]),
        Switch::new("full", &[("full", false)], ArgStyle::Flag, ValueKind::Raw, "--full", "", &["List every method, including the ones with nothing to say"]),
        Switch::new("label", &[("label", false)], ArgStyle::Required, ValueKind::Raw, "--label", "=LABEL", &["Only methods carrying LABEL (or a label under it), in either lane"]),
        Switch::new("pure", &[("pure", false)], ArgStyle::Flag, ValueKind::Raw, "--pure", "", &["Only methods proven to do nothing — the %a{pure} set"]),
        Switch::new("limit", &[("limit", false)], ArgStyle::Required, ValueKind::Int, "--limit", "=N", &["Print at most N methods"]),
        Switch::new("why", &[("why", false)], ArgStyle::Flag, ValueKind::Raw, "--why", "", &["Expand each method's unresolved reasons and declared-lane sources"]),
        Switch::new("list-labels", &[("list-labels", false)], ArgStyle::Flag, ValueKind::Raw, "--list-labels", "", &["Print the effect vocabulary this project can name, and exit"]),
        Switch::new("no-tolerated-effects", &[("no-tolerated-effects", false)], ArgStyle::Flag, ValueKind::Raw, "--no-tolerated-effects", "", &["Judge as if effects.tolerated: were empty (inert on the report)"]),
    ];
    const PARSER: OptParser = OptParser::new(USAGE, SWITCHES);

    let items = match PARSER.parse(args).items_or_exit() {
        Ok(items) => items,
        Err(code) => return code,
    };
    let mut format = String::from("text");
    let mut full = false;
    let mut why = false;
    let mut explicit_config: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    // The first unsupported report flag, in argv order.
    let mut unsupported: Option<String> = None;
    let note = |flag: &str, unsupported: &mut Option<String>| {
        if unsupported.is_none() {
            *unsupported = Some(flag.to_string());
        }
    };
    for item in items {
        match item {
            Item::Positional(p) => positional.push(p.as_str().to_string()),
            Item::Opt { key, value, .. } => match key {
                "config" => match crate::config::checked_config_path(value.unwrap().as_str()) {
                    Ok(path) => explicit_config = Some(path),
                    Err(code) => return code,
                },
                "format" => format = value.unwrap().as_str().to_string(),
                "full" => full = true,
                "why" => why = true,
                // Accepted and deliberately inert, exactly as upstream accepts
                // it on the report: an observation is undischarged, and only a
                // JUDGMENT reads `effects.tolerated:`.
                "no-tolerated-effects" => {}
                // Report filters/expansions the slice-2 surface cannot
                // compute faithfully (lane-aware label matching, the `why`
                // expansion, the vocabulary list) — classified unsupported.
                "label" | "pure" | "limit" | "list-labels" => {
                    note(&format!("--{key}"), &mut unsupported);
                }
                _ => unreachable!("the switch table is closed"),
            },
        }
    }

    // `run`'s first check post-parse: `usage_error` prints the message AND
    // the usage line.
    if !matches!(format.as_str(), "text" | "json") {
        eprintln!("unsupported format: {format}");
        eprintln!("{USAGE}");
        return ExitCode::from(64);
    }

    // v0.4.7 `misspelled_verb?`: a first word that is no path (no `/` or
    // `.`, not an existing file) but is near a snapshot verb is a misspelled
    // subcommand, not a scope.
    if let Some(word) = positional.first() {
        if !word.contains(['/', '.']) && !Path::new(word).exists() {
            let verbs = ["update", "check", "diff", "explain"];
            if let Some(nearest) = crate::optparse::spell_checker_correct(&verbs, word).first() {
                eprintln!("rigor: unknown effects subcommand: {word}");
                eprintln!("Did you mean `rigor effects {nearest}`?");
                return ExitCode::from(64);
            }
        }
    }

    // The file `config_declares_effect_lane` probes is the one
    // `Configuration.load` would read — `--config`, else discovery's winner
    // (`.rigor.yml` before `.rigor.dist.yml`), else the bare name.
    let config_path = explicit_config.as_deref().map_or_else(
        || crate::Config::discover().unwrap_or_else(|| PathBuf::from(".rigor.yml")),
        PathBuf::from,
    );
    let cfg = match crate::Config::load(explicit_config.as_deref().map(Path::new)) {
        Ok(c) => c,
        Err(f) => return f.report(),
    };
    // Upstream reaches `list_labels` and the report filters only after the
    // config load — so a port gap surfaces here, on a well-formed invocation.
    if let Some(flag) = unsupported {
        eprintln!("rigor: effects {flag} is not supported by rigor-rs");
        return ExitCode::from(64);
    }
    // The analysed set is the configured `paths:` PLUS the positional scope —
    // upstream's `runner.run((configuration.paths + scope).uniq)` (#439: an
    // effect summary is transitive over whatever was analysed, so analysing
    // only the arguments lowers every answer). `uniq` is a first-wins string
    // dedup, and declared `paths:` arrive absolutized (`resolve_paths_in`), so
    // the `exclude:` match inside `resolve_paths` sees the same spelling
    // `check` does.
    let mut raw_strings = crate::effective_config_paths(&cfg);
    for p in &positional {
        if !raw_strings.iter().any(|e| e.as_str() == p) {
            raw_strings.push(p.to_string());
        }
    }
    let raw: Vec<&str> = raw_strings.iter().map(String::as_str).collect();
    let files = resolve_paths(&raw, &cfg);

    let project_root =
        std::env::current_dir().and_then(|dir| dir.canonicalize()).unwrap_or_else(|_| ".".into());
    // Reference `effects` runs `Analysis::Runner#run`, which parses the
    // lockfile twice (environment build + `rbs.coverage` pass), even when the
    // analysed set is empty. `carries_effect_annotations` reads the signature
    // dirs quietly so it does not add a third parse.
    let _ = crate::bundler::locked_gems(&cfg.bundler, &project_root);
    let _ = crate::bundler::locked_gems(&cfg.bundler, &project_root);
    // rigor-rs#469: the selection set — the units a POSITIONAL path names —
    // versus the units the analysis ran over (config `paths:` + positionals),
    // is what `unselected` and the `showing N of M` header count. `files`
    // resolves the union; the positional half resolves alone.
    // rigor-rs#469 review: an EMPTY positional selects EVERYTHING the
    // analysis ran over — `effects` bare prints the project, not `0 of N
    // units; N not selected` (probe-verified: config-free and
    // config-`paths:` projects alike).
    let selected_files: std::collections::BTreeSet<String> = if positional.is_empty() {
        files.iter().cloned().collect()
    } else {
        let pos_raw: Vec<&str> = positional.iter().map(String::as_str).collect();
        resolve_paths(&pos_raw, &cfg).into_iter().collect()
    };
    let rows = if carries_effect_annotations(&cfg, &config_path, &files, &project_root) {
        Vec::new()
    } else {
        // `configures_plugins` is now an arm of the predicate above, so this
        // argument is false on every path that reaches here. Spelled out rather
        // than hard-coded: the plugin self-defense is a rule about the
        // exhaustiveness bit, not about the declared lane, and it is what
        // remains once the declared lane lands.
        report_rows(&files, &selected_files, configures_plugins(&cfg))
    };

    // The header prints only when the user named a selection — a bare
    // `effects` prints the rule + counts alone (oracle: `0 of 0 units`).
    if format == "json" {
        println!(
            "{}",
            render_json(&rows, full, positional.join(", ").as_str(), !positional.is_empty())
        );
    } else {
        render_text(&rows, full, why, positional.join(", ").as_str(), !positional.is_empty());
    }
    ExitCode::SUCCESS
}

/// The reference's `help` heredoc, verbatim — what `rigor effects` / `help` /
/// `--help` / `-h` in FIRST position prints.
fn help() -> String {
    format!(
        "{USAGE}\n\n\
         With no subcommand, prints one line per method: its proven effect labels and whether that\n\
         list is exhaustive. A PATH selects which methods are printed, never which are analysed.\n\n\
         Options:\n  \
           --config=PATH        Path to the Rigor configuration file\n  \
           --format=FORMAT      Output format: text (default) or json\n  \
           --full               List every method, including the ones with nothing to say\n  \
           --label=LABEL        Only methods carrying LABEL (or a label under it), in either lane\n  \
           --pure               Only methods proven to do nothing\n  \
           --limit=N            Print at most N methods\n  \
           --why                Expand each method's unresolved reasons and declared-lane sources\n  \
           --list-labels        Print the effect vocabulary this project can name, and exit\n\n\
         Subcommands (the committed effect snapshot, ADR-103 WD7):\n  \
           update      Write the snapshot to effects.snapshot.path. Commit it; review its diff.\n  \
           check       Recompute and compare; exits 1 on drift, 0 when fresh.\n  \
           diff        The same comparison, never gating.\n  \
           explain     The shortest edge path behind a reach change (--symbol KEY for one unit).\n\n\
         Run `rigor effects <subcommand> --help` for subcommand options."
    )
}

/// Resolve path args to the `.rb` files to scan — the same expansion `check`
/// runs (upstream's `effects` is a `runner.run` → `expand_paths` too): a
/// directory expands to its `**/*.rb` in `Dir.glob` order minus the
/// `BUILTIN_EXCLUDES + exclude:` rejects, a `.rb` file root passes through
/// verbatim (never `exclude:`d), anything else is skipped. That is the file
/// set `check` analyses, which is what makes the two arms of the
/// differential describe one project.
fn resolve_paths(raw: &[&str], cfg: &crate::Config) -> Vec<String> {
    let (mut out, _path_errors) =
        crate::expand_check_paths_excluding(raw, &crate::exclude_set(cfg));
    out.dedup();
    out
}

/// Whether this project can produce a DECLARED LANE at all — in which case the
/// report is `methods: {}`.
///
/// The declared lane is graded as an exact match (ADR-0043 § 2), a missing lane
/// reads as ∅, and slice 2 does not implement the lane at all; so the only safe
/// answer for a project that HAS one is to report nothing. An empty map is
/// always an under-claim, and this makes "do not point the differential at an
/// annotated project" a property of the binary rather than of the gate command.
///
/// The union of upstream's four producers, tabulated in this module's docs. The
/// ANNOTATION arm is LEXICAL — upstream's own routing regex over the project's
/// `.rbs` and `.rb` surfaces — and never parses an envelope; the other three
/// arms are config keys, which is all their producers need.
///
/// Widened by issue #114 after the slice-6 probe measured the two-arm version
/// emitting a FATAL DECLARED-MISMATCH on correct code; the reproducers are
/// `harness/effects-corpus/09_declared_envelopes` and `10_declared_plugins`.
/// A later slice may REPLACE the lexical arm with a parsed envelope index
/// (probe § 4c step 1) — which is a widening in precision, not a narrowing of
/// the producer set.
fn carries_effect_annotations(
    cfg: &crate::Config,
    config_path: &Path,
    files: &[String],
    project_root: &Path,
) -> bool {
    if config_declares_effect_lane(config_path) {
        return true;
    }
    // Producers 3 and 4 — a plugin's effect rows and the framework units a
    // plugin synthesises. Both are keyed on the `plugins:` list alone, for the
    // reasons [`configures_plugins`] states.
    if configures_plugins(cfg) {
        return true;
    }
    let mut sources: Vec<PathBuf> = Vec::new();
    for dir in cfg.all_signature_dirs_quiet(project_root) {
        let mut found = Vec::new();
        collect_rbs_files(&dir, &mut found);
        sources.extend(found);
    }
    // rbs-inline writes its envelopes as `# @rbs %a{…}` comments in the Ruby
    // file, so the source surface counts too.
    sources.extend(files.iter().map(PathBuf::from));
    sources.iter().any(|path| {
        std::fs::read_to_string(path)
            .is_ok_and(|source| source.lines().any(annotation_hint))
    })
}

/// Whether the config carries an `effects:` block that PRODUCES a declared
/// lane. Two keys do, and no other key under `effects:` does:
///
/// - **`attribution:`** — the project's own attribution table, producer 2
///   (`unit_scan.rb:370`);
/// - **`envelopes:`** — envelopes by convention, which is producer 1's CONFIG
///   stratum. `EnvelopeIndex.build` reads it as the third of the five strata an
///   envelope can be written in (`envelope_index.rb:68`), so a project with no
///   annotation anywhere still gets a lane. A `namespace:` entry distributes
///   exactly as a class-level annotation does, i.e. over every method of every
///   class it selects.
///
/// An absent config declares nothing; a config that does not PARSE refuses to
/// report at all, because "I could not read it" is not "it has no table".
///
/// PRESENT-AND-NOT-NULL is the test, so `envelopes: []` suppresses although it
/// produces nothing — the same reading the `attribution:` arm has always had,
/// kept uniform deliberately. It is the safe direction (an under-claim), and
/// making it exact would mean parsing entries the port does not otherwise read.
fn config_declares_effect_lane(config_path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(config_path) else { return false };
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&text) else { return true };
    let Some(effects) = value.get("effects") else { return false };
    ["attribution", "envelopes"]
        .iter()
        .any(|key| effects.get(key).is_some_and(|table| !table.is_null()))
}

fn collect_rbs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            collect_rbs_files(&entry.path(), out);
        } else if name.ends_with(".rbs") {
            out.push(entry.path());
        }
    }
}

/// Whether the project's config activates any plugin — the trigger for the
/// exhaustiveness self-defense above, and (since #114) for the declared-lane
/// one as well: a plugin's rows go to the DECLARED lane always
/// (`unit_scan.rb:255-258`, `add_declared` runs whether or not the row
/// discharges), and `FrameworkUnits` synthesises whole units born with a lane
/// (`framework_units.rb:155`).
///
/// Keyed on the `plugins:` list ALONE, and deliberately not on
/// [`crate::Config::effective_plugins`]: the reference discovers effect-bearing
/// plugins only from that list. Its one auto-wire (ADR-93,
/// `configuration.rb:308`) is `rigor-rbs-inline`, which ships no
/// `effect_attributions:` and so contributes neither a row nor a framework unit
/// — verified against the pinned checkout. A bundler-detected RBS overlay is the
/// same shape. Were either to grow an effects stratum this predicate would have
/// to widen with it.
fn configures_plugins(cfg: &crate::Config) -> bool {
    !cfg.plugins.is_empty()
}

/// One method's row of the report.
struct Row {
    /// Whether any file contributing this unit sat inside the positional
    /// selection (rigor-rs#469 — `unselected` totals count the rest).
    selected: bool,
    key: String,
    effects: Vec<String>,
    exhaustive: bool,
    causes: Vec<collect::Cause>,
    direct: std::collections::BTreeMap<String, BTreeSet<String>>,
}

impl Row {
    /// Upstream's `trivial?` — exhaustive, proving nothing beyond frame-local
    /// mutation, and claiming nothing the proven lane does not already admit
    /// (`effect_table.rb:50`). The declared half is vacuous while the port's
    /// declared lane is always ∅. Reachable from slice 3 on, so the DEFAULT
    /// report now omits rows; the differential always passes `--full`.
    #[cfg(test)]
    fn trivial(&self) -> bool {
        self.exhaustive && self.effects.is_empty()
    }
}

fn report_rows(
    files: &[String],
    selected_files: &std::collections::BTreeSet<String>,
    plugins: bool,
) -> Vec<Row> {
    let mut merged: std::collections::BTreeMap<String, Summary> = std::collections::BTreeMap::new();
    let mut selected_keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for path in files {
        for (key, summary) in scan_file(path) {
            if selected_files.contains(path) {
                selected_keys.insert(key.clone());
            }
            merged.entry(key).or_default().join(summary);
        }
    }
    // The run's own selector set, which the collector's edge taints resolve
    // against — the port's stand-in for the propagator's edge resolution. It is
    // knowable only once every file has been scanned, which is why the collector
    // records candidate selectors rather than deciding.
    let selectors: BTreeSet<String> =
        merged.keys().map(|key| collect::selector_of(key).to_string()).collect();
    merged
        .into_iter()
        .map(|(key, summary)| {
            let exhaustive = !plugins && summary.exhaustive(&selectors);
            let mut causes = summary.causes(&selectors);
            // The plugin self-defense keeps `causes.empty? == exhaustive` true
            // by naming its own reason, rather than emitting a bare `false` with
            // nothing behind it. `plugin-attribution` is upstream's spelling for
            // "a stratum claimed this and the analyzer did not read the body"
            // (`unit_scan.rb:262`), which is exactly what is being withheld; the
            // detail is the plugin row key upstream and unknown here.
            if plugins && causes.is_empty() {
                causes.push(("plugin-attribution".to_string(), None));
            }
            // Propagator `seed` (#409): a method whose own summary carries
            // `unknown-ownership` may mutate the object its memo write filled,
            // so its proven `writes-this.memo` reads `writes-this`. The direct
            // summary (the snapshot's `methods:`) keeps the memo label.
            let mut effects = summary.proven();
            if effects.iter().any(|label| label == "writes-this.memo") {
                let unknown_ownership =
                    causes.iter().any(|(cause, _)| cause == collect::UNKNOWN_OWNERSHIP);
                if unknown_ownership || summary.untyped_mutating_call() {
                    let mut rewritten = std::collections::BTreeSet::new();
                    for label in effects {
                        if label == "writes-this.memo" {
                            // An exact `unknown-ownership` cause proves the
                            // propagator's `unmemo` rewrite; an uncertain one
                            // drops the label (UNDER, never an OVER).
                            if unknown_ownership {
                                rewritten.insert("writes-this".to_string());
                            }
                        } else {
                            rewritten.insert(label);
                        }
                    }
                    effects = rewritten.into_iter().collect();
                }
            }
            Row {
                selected: selected_keys.contains(&key),
                key,
                effects,
                exhaustive,
                causes,
                direct: summary.bundles().clone(),
            }
        })
        .collect()
}

/// The print filter — the reference shows only units whose proven label set
/// is non-empty (an `[] …?` row is printed only under `--full`; an exhaustive
/// `[]` row too — `effect_table.rb` selection), on SELECTED units only.
fn printed(row: &Row, full: bool) -> bool {
    row.selected && (full || !row.effects.is_empty())
}

/// One file's units, or nothing at all. Fail-soft per file, matching upstream's
/// fail-soft per unit: a file that does not read, does not parse, nests past
/// the depth bound (rigor-rs#412), or is an ERB template contributes no units
/// — which can only cost UNDER.
fn scan_file(path: &str) -> std::collections::BTreeMap<String, Summary> {
    let empty = std::collections::BTreeMap::new();
    let Ok(source) = std::fs::read(path) else { return empty };
    if rigor_parse::looks_like_erb_template(&source) {
        return empty;
    }
    let Ok(result) = rigor_parse::parse_bounded(&source) else { return empty };
    if result.errors().next().is_some() {
        return empty;
    }
    collect::scan(&result.node())
}

/// The stderr preamble — the `showing N of M units` notice, or the
/// `no effect unit is defined` form when the positional selection names no
/// unit at all (rigor-rs#469, `effect_table.rb`'s report).
fn header_line(rows: &[Row], full: bool, selection: &str) -> String {
    if !rows.iter().any(|r| printed(r, full)) {
        return format!(
            "rigor: no effect unit is defined in {selection} (a path selects what is printed, not what is analysed)"
        );
    }
    format!(
        "rigor: showing {} of {} units, selected by {}; a path narrows the printing and not the analysis, so every label is the one the whole-project run reports",
        rows.iter().filter(|r| printed(r, full)).count(),
        rows.len(),
        selection
    )
}

fn render_json(rows: &[Row], full: bool, selection: &str, header: bool) -> String {
    if header {
        // The same `rigor: showing …` preamble the text format prints —
        // a STDERR notice, not part of the document (rigor-rs#469).
        eprintln!("{}", header_line(rows, full, selection));
    }
    crate::json_document::stamp_pretty(&render_doc(rows, full), None)
}

/// The document body in the reference's KEY ORDER (Ruby preserves insertion
/// order; serde_json sorts, so this renders by hand): `methods` rows carry
/// `effects`, `declared`, `exhaustive`, `causes`, `direct`, `attribution`;
/// `totals` carries `units`, `printed`, `omitted`, `unselected`, `proven`,
/// `declared`, `exhaustive`, `truncated` (rigor-rs#469).
fn render_doc(rows: &[Row], full: bool) -> String {
    let esc = |v: &str| serde_json::to_string(v).unwrap_or_else(|_| "\"\"".to_string());
    let array = |vals: &[String], indent: &str| {
        if vals.is_empty() {
            return "[]".to_string();
        }
        let inner = vals
            .iter()
            .map(|v| format!("{indent}  {}", esc(v)))
            .collect::<Vec<_>>()
            .join(",\n");
        format!("[\n{inner}\n{indent}]")
    };
    let mut body = String::from("{\n  \"methods\": {");
    let mut first_method = true;
    for row in rows.iter().filter(|r| printed(r, full)) {
        if first_method {
            first_method = false;
        } else {
            body.push(',');
        }
        body.push_str(&format!("\n    {}: {{", esc(&row.key)));
        body.push_str(&format!(
            "\n      \"effects\": {},\n      \"declared\": [],\n      \"exhaustive\": {},",
            array(&row.effects, "      "),
            row.exhaustive
        ));
        if row.causes.is_empty() {
            body.push_str("\n      \"causes\": [],");
        } else {
            body.push_str("\n      \"causes\": [");
            let pairs = row
                .causes
                .iter()
                .map(|(cause, detail)| {
                    format!(
                        "[\n          {},\n          {}\n        ]",
                        esc(cause),
                        detail.as_ref().map_or("null".to_string(), |d| esc(d))
                    )
                })
                .collect::<Vec<_>>()
                .join(",\n        ");
            body.push_str(&format!("\n        {pairs}\n      ],"));
        }
        if row.direct.is_empty() {
            body.push_str("\n      \"direct\": {},");
        } else {
            body.push_str("\n      \"direct\": {");
            let entries = row
                .direct
                .iter()
                .map(|(origin, labels)| {
                    format!(
                        "\n        {}: {}",
                        esc(origin),
                        array(&labels.iter().cloned().collect::<Vec<_>>(), "        ")
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            body.push_str(&format!("{entries}\n      }},"));
        }
        body.push_str("\n      \"attribution\": {}\n    }");
    }
    if first_method {
        body.push_str("},\n  \"totals\": {");
    } else {
        body.push_str("\n  },\n  \"totals\": {");
    }
    let units = rows.len();
    let printed_n = rows.iter().filter(|r| printed(r, full)).count();
    body.push_str(&format!(
        "\n    \"units\": {},\n    \"printed\": {},\n    \"omitted\": {},\n    \"unselected\": {},\n    \"proven\": {},\n    \"declared\": 0,\n    \"exhaustive\": {},\n    \"truncated\": 0\n  }}\n}}",
        units,
        printed_n,
        rows.iter().filter(|r| r.selected && !printed(r, full)).count(),
        rows.iter().filter(|r| !r.selected).count(),
        rows.iter().filter(|r| printed(r, full) && !r.effects.is_empty()).count(),
        rows.iter().filter(|r| printed(r, full) && r.exhaustive).count(),
    ));
    body
}

fn render_text(rows: &[Row], full: bool, why: bool, selection: &str, header: bool) {
    let printed_rows: Vec<&Row> = rows.iter().filter(|r| printed(r, full)).collect();
    if header {
        eprintln!("{}", header_line(rows, full, selection));
    }
    for row in &printed_rows {
        let suffix = if row.exhaustive { "" } else { " …?" };
        // `(N reason, --why)` — the unresolved-cause count, pointing at the
        // expansion flag; under `--why` the causes print on following lines
        // instead (`effect_table.rb`'s report).
        let hint = if !why && !row.causes.is_empty() {
            format!(
                " ({} reason{}, --why)",
                row.causes.len(),
                if row.causes.len() == 1 { "" } else { "s" }
            )
        } else {
            String::new()
        };
        println!("{}: [{}]{suffix}{hint}", row.key, row.effects.join(", "));
        if why {
            for (cause, detail) in &row.causes {
                match detail {
                    Some(detail) => println!("    {cause} ({detail})"),
                    None => println!("    {cause}"),
                }
            }
        }
    }
    println!("──");
    let units = rows.len();
    let omitted = rows.iter().filter(|r| r.selected && !printed(r, full)).count();
    let unselected = rows.iter().filter(|r| !r.selected).count();
    let mut counts = format!("{} of {} units printed", printed_rows.len(), units);
    if omitted > 0 {
        counts.push_str(&format!("; {omitted} omitted (--full)"));
    }
    if unselected > 0 {
        counts.push_str(&format!("{SEP} {unselected} not selected", SEP = if omitted > 0 { "," } else { ";" }));
    }
    println!("{counts}");
    println!(
        "{} carry a proven label · {} carry a declared (≤) one · {} are exhaustive",
        printed_rows.iter().filter(|r| !r.effects.is_empty()).count(),
        0,
        printed_rows.iter().filter(|r| r.exhaustive).count(),
    );
}

#[cfg(test)]
pub(crate) mod tests_support {
    use rigor_parse::ruby_prism::{CallNode, Node, Visit};

    /// The OUTERMOST call in a parsed fixture — pre-order, so `open("|#{cmd}")`
    /// answers the `open` and not the interpolated `cmd` vcall.
    pub(crate) fn first_call<'pr>(node: &Node<'pr>) -> Option<CallNode<'pr>> {
        struct FirstCall<'pr>(Option<CallNode<'pr>>);
        impl<'pr> Visit<'pr> for FirstCall<'pr> {
            fn visit_call_node(&mut self, node: &CallNode<'pr>) {
                if self.0.is_none() {
                    self.0 = node.as_node().as_call_node();
                }
            }
        }
        let mut found = FirstCall(None);
        found.visit(node);
        found.0
    }
}

#[cfg(test)]
mod tests {
    fn all_files(files: &[String]) -> std::collections::BTreeSet<String> {
        files.iter().cloned().collect()
    }

    use super::*;

    #[test]
    fn the_annotation_hint_matches_the_two_spellings_upstream_honours() {
        assert!(annotation_hint("  %a{pure}"));
        assert!(annotation_hint("%a{ pure }"));
        assert!(annotation_hint("  %a{rigor:v1:effect io.db}"));
        assert!(annotation_hint("%a{rigor:v1:effect}"));
        assert!(annotation_hint("  # @rbs %a{rigor:v1:effect io.db, nondeterministic.time}"));
        // …and nothing else. A near-miss must NOT suppress the whole report.
        assert!(!annotation_hint("%a{purely}"));
        assert!(!annotation_hint("%a{rigor:v1:effects io.db}"));
        assert!(!annotation_hint("%a{assert Foo}"));
        assert!(!annotation_hint("def pure"));
        assert!(!annotation_hint("# talks about %a{ and effects"));
    }

    fn row(key: &str, effects: &[&str], exhaustive: bool, causes: &[(&str, Option<&str>)]) -> Row {
        Row {
            selected: true,
            key: key.to_string(),
            effects: effects.iter().map(|l| (*l).to_string()).collect(),
            exhaustive,
            causes: causes
                .iter()
                .map(|(cause, detail)| ((*cause).to_string(), detail.map(str::to_string)))
                .collect(),
            direct: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn trivial_reads_the_taint_bit_and_is_reachable_from_slice_3() {
        assert!(!row("C#m", &[], false, &[("dynamic-receiver", None)]).trivial());
        assert!(row("C#m", &[], true, &[]).trivial());
        assert!(!row("C#m", &["io.files.read"], true, &[]).trivial(), "a real label is never trivial");
    }

    #[test]
    fn the_json_is_the_shape_the_grader_consumes() {
        let rows = vec![Row {
            selected: true,
            key: "C#m".to_string(),
            effects: vec!["io.files.read".to_string()],
            exhaustive: false,
            causes: vec![("unresolved-self-call".to_string(), Some("helper".to_string()))],
            direct: [("catalogue:File.read".to_string(), ["io.files.read".to_string()].into())]
                .into_iter()
                .collect(),
        }];
        let payload: serde_json::Value =
            serde_json::from_str(&render_json(&rows, true, "", false)).expect("valid JSON");
        let entry = &payload["methods"]["C#m"];
        assert_eq!(entry["effects"], serde_json::json!(["io.files.read"]));
        assert_eq!(entry["declared"], serde_json::json!([]));
        assert_eq!(entry["exhaustive"], serde_json::json!(false));
        // Upstream's `causes` spelling exactly, `port-incomplete` retired.
        assert_eq!(entry["causes"], serde_json::json!([["unresolved-self-call", "helper"]]));
        assert_eq!(entry["direct"]["catalogue:File.read"], serde_json::json!(["io.files.read"]));

        // A cause with no detail renders `null`, not the string "null".
        let bare = vec![row("C#n", &[], false, &[("dynamic-send", None)])];
        let payload: serde_json::Value =
            serde_json::from_str(&render_json(&bare, true, "", false)).expect("valid JSON");
        assert_eq!(payload["methods"]["C#n"]["causes"], serde_json::json!([["dynamic-send", null]]));

        // An exhaustive row carries NO causes — the port's own
        // `causes.empty? == exhaustive` invariant, which slice 2's out-of-enum
        // marker broke.
        let clean = vec![row("C#o", &[], true, &[])];
        let payload: serde_json::Value =
            serde_json::from_str(&render_json(&clean, true, "", false)).expect("valid JSON");
        assert_eq!(payload["methods"]["C#o"]["exhaustive"], serde_json::json!(true));
        assert_eq!(payload["methods"]["C#o"]["causes"], serde_json::json!([]));

        // An empty report is still a parseable object — the grader reads
        // `None` as INVALID, not as "0 methods".
        let empty: serde_json::Value =
            serde_json::from_str(&render_json(&[], true, "", false)).expect("valid JSON");
        assert_eq!(empty["methods"], serde_json::json!({}));
    }

    // -----------------------------------------------------------------------
    // The declared-lane self-defense, BOTH directions.
    //
    // A suppression without a must-still-fire control is how this repo got
    // burned three times (`docs/notes/…subset-arguments…`): a predicate that
    // silently answered "annotated" for every project would make the effects
    // gate green by construction and look exactly like a passing slice. So the
    // control is not "the negative case returns false" — it is "the negative
    // case returns false AND that project still produces real methods".
    // -----------------------------------------------------------------------

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir()
            .join(format!("rigor_effects_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sig")).expect("mkdir sig");
        std::fs::create_dir_all(root.join("lib")).expect("mkdir lib");
        std::fs::write(root.join("lib/x.rb"), b"class X\n  def m\n    puts 1\n  end\nend\n")
            .expect("write rb");
        root
    }

    /// A `Config` whose signature dir is this scratch project's, so the scan
    /// does not depend on the test process's cwd.
    fn scratch_config(root: &Path) -> crate::Config {
        let mut cfg = crate::Config::default();
        cfg.signature_paths = vec![root.join("sig").to_string_lossy().into_owned()];
        cfg
    }

    #[test]
    fn an_annotation_free_project_reports_real_methods() {
        let root = scratch("plain");
        std::fs::write(root.join("sig/x.rbs"), b"class X\n  def m: () -> void\nend\n").unwrap();
        let cfg = scratch_config(&root);
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];

        assert!(
            !carries_effect_annotations(&cfg, &root.join(".rigor.yml"), &files, &root),
            "an unannotated project must NOT be suppressed"
        );
        // THE CONTROL: the same file set, through the same report path, must
        // produce a method. Without this the negative case above proves nothing.
        let rows = report_rows(&files, &all_files(&files), false);
        assert_eq!(rows.len(), 1, "the control project must report its method");
        assert_eq!(rows[0].key, "X#m");
        assert_eq!(rows[0].effects, ["io.output.stdout"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------------
    // The PLUGIN self-defense, both directions.
    //
    // Same shape as the annotation one and for the same reason: a predicate
    // that answered "plugins" for every project would make the exhaustiveness
    // lane green by construction — 0 OVER with the bit never claimed is exactly
    // what slice 2 shipped — and would look like a passing slice. So the
    // negative case is not "the predicate returns false", it is "the predicate
    // returns false AND that project still REACHES exhaustiveness".
    // -----------------------------------------------------------------------

    #[test]
    fn a_plugin_free_project_still_reaches_exhaustiveness() {
        let root = scratch("plainplugins");
        let cfg = scratch_config(&root);
        assert!(!configures_plugins(&cfg), "a config with no `plugins:` must not suppress");

        // THE MUST-STILL-FIRE CONTROL. `puts` is a `Kernel` row and no project
        // unit is called `puts`, so nothing taints and nothing keeps an edge:
        // this method MUST come out exhaustive. If it does not, the taint bit is
        // unreachable and every 0-OVER verdict below is vacuous.
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];
        let rows = report_rows(&files, &all_files(&files), false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].exhaustive, "a plugin-free project must still reach exhaustiveness");
        assert!(rows[0].causes.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_bearing_project_never_claims_exhaustiveness() {
        let root = scratch("plugins");
        let mut cfg = scratch_config(&root);
        cfg.plugins = vec![serde_yaml::Value::String("rigor-actionpack".to_string())];
        assert!(configures_plugins(&cfg));

        // The SAME file that is exhaustive above must now be withheld — and the
        // rows are still reported, which is what makes this narrower than the
        // annotation self-defense's `methods: {}`.
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];
        let rows = report_rows(&files, &all_files(&files), true);
        assert_eq!(rows.len(), 1, "the rows themselves are NOT withheld");
        assert_eq!(rows[0].effects, ["io.output.stdout"]);
        assert!(!rows[0].exhaustive);
        // …and the bit is not bare: the invariant `causes.empty? == exhaustive`
        // holds on the port side.
        assert_eq!(rows[0].causes, [("plugin-attribution".to_string(), None)]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_annotated_signature_suppresses_the_whole_report() {
        let root = scratch("annotated");
        std::fs::write(
            root.join("sig/x.rbs"),
            b"class X\n  %a{rigor:v1:effect io.db}\n  def m: () -> void\nend\n",
        )
        .unwrap();
        let cfg = scratch_config(&root);
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];

        assert!(
            carries_effect_annotations(&cfg, &root.join(".rigor.yml"), &files, &root),
            "an envelope in the project's own sig/ must suppress the report"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_rbs_inline_annotation_in_the_ruby_source_suppresses_too() {
        // rbs-inline writes envelopes as `# @rbs %a{…}` comments in the .rb
        // file, so the SOURCE surface counts and not only `sig/`.
        let root = scratch("inline");
        std::fs::write(
            root.join("lib/x.rb"),
            b"class X\n  # @rbs %a{pure}\n  def m\n    1\n  end\nend\n",
        )
        .unwrap();
        let cfg = scratch_config(&root);
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];

        assert!(carries_effect_annotations(&cfg, &root.join(".rigor.yml"), &files, &root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_attribution_table_in_the_config_suppresses_and_a_plain_config_does_not() {
        let root = scratch("config");
        let cfg = scratch_config(&root);
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];
        let config_path = root.join(".rigor.yml");

        std::fs::write(&config_path, b"paths:\n  - lib\n").unwrap();
        assert!(!carries_effect_annotations(&cfg, &config_path, &files, &root));

        std::fs::write(
            &config_path,
            b"paths:\n  - lib\neffects:\n  attribution:\n    \"Gem::Client#call\": [io.network]\n",
        )
        .unwrap();
        assert!(carries_effect_annotations(&cfg, &config_path, &files, &root));

        // An `effects:` block with no `attribution:` is not a declared-lane
        // producer and must not suppress.
        std::fs::write(&config_path, b"paths:\n  - lib\neffects:\n  tolerated: [io.files]\n").unwrap();
        assert!(!carries_effect_annotations(&cfg, &config_path, &files, &root));

        // …and a config neither loader can read refuses to report at all:
        // "I could not read it" is not "it has no table".
        std::fs::write(&config_path, b"paths:\n  - lib\n  bad indent: [\n").unwrap();
        assert!(carries_effect_annotations(&cfg, &config_path, &files, &root));

        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------------
    // The two arms issue #114 added, each with its own must-still-fire control.
    //
    // Widening a suppression is the one change that cannot fail its own gate:
    // every fixture gets quieter, and quieter is the direction the differential
    // grades as safe. So each arm owes a project that trips NEITHER trigger and
    // still emits a real method — otherwise "suppress everything" would pass
    // both of these tests and the whole corpus.
    // -----------------------------------------------------------------------

    #[test]
    fn an_envelopes_block_in_the_config_suppresses_and_a_config_without_one_still_reports() {
        let root = scratch("envelopes");
        let cfg = scratch_config(&root);
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];
        let config_path = root.join(".rigor.yml");

        // Producer 1's CONFIG stratum, the shape
        // `harness/effects-corpus/09_declared_envelopes` reproduces: no
        // annotation anywhere, and a declared lane regardless.
        std::fs::write(
            &config_path,
            b"paths:\n  - lib\neffects:\n  envelopes:\n    - namespace: \"Svc::*\"\n      effect: [io.db]\n",
        )
        .unwrap();
        assert!(
            carries_effect_annotations(&cfg, &config_path, &files, &root),
            "an `effects.envelopes:` block is a declared-lane producer"
        );

        // THE MUST-STILL-FIRE CONTROL: an `effects:` block carrying neither
        // producer key, no `plugins:`, no annotation — this project must still
        // be reported, and must still produce its method with its real label.
        std::fs::write(&config_path, b"paths:\n  - lib\neffects:\n  tolerated: [io.files]\n").unwrap();
        assert!(!carries_effect_annotations(&cfg, &config_path, &files, &root));
        let rows = report_rows(&files, &all_files(&files), false);
        assert_eq!(rows.len(), 1, "the control project must report its method");
        assert_eq!(rows[0].key, "X#m");
        assert_eq!(rows[0].effects, ["io.output.stdout"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugins_list_suppresses_the_whole_report_and_a_plugin_free_project_still_reports() {
        let root = scratch("declaredplugins");
        let files = vec![root.join("lib/x.rb").to_string_lossy().into_owned()];
        let config_path = root.join(".rigor.yml");
        std::fs::write(&config_path, b"paths:\n  - lib\n").unwrap();

        // Producers 3 and 4, the shape `harness/effects-corpus/10_declared_plugins`
        // reproduces: a `plugins:` entry and NOTHING else — no `effects:` block,
        // no `sig/`, no annotation.
        let mut with_plugins = scratch_config(&root);
        with_plugins.plugins =
            vec![serde_yaml::Value::String("rigor-activesupport-core-ext".to_string())];
        assert!(
            carries_effect_annotations(&with_plugins, &config_path, &files, &root),
            "a configured plugin's effect rows go to the declared lane, always"
        );

        // THE MUST-STILL-FIRE CONTROL: the SAME project with the `plugins:`
        // entry removed is reported, and reports its method with its real
        // label. This is the assertion that fails if the widening ever
        // degenerates into "suppress every project".
        let plugin_free = scratch_config(&root);
        assert!(!carries_effect_annotations(&plugin_free, &config_path, &files, &root));
        let rows = report_rows(&files, &all_files(&files), configures_plugins(&plugin_free));
        assert_eq!(rows.len(), 1, "the control project must report its method");
        assert_eq!(rows[0].key, "X#m");
        assert_eq!(rows[0].effects, ["io.output.stdout"]);
        assert!(rows[0].exhaustive, "…and must still reach exhaustiveness");

        let _ = std::fs::remove_dir_all(&root);
    }
}
