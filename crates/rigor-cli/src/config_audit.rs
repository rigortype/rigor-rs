//! `.rigor.yml` config audit — a faithful port of the reference's `ConfigAudit`
//! (`lib/rigor/config_audit.rb`) and its `warn_unresolved_config` CLI hook
//! (`cli/check_command.rb`).
//!
//! It surfaces the class of mistake where a configured value silently resolves
//! to nothing — a typo'd or moved `signature_paths:` directory, an inert
//! `disable:` rule token, a missing explicit `rbs_collection.lockfile`. The
//! shared failure mode is that the loader filters the bad entry WITHOUT a word,
//! so the only symptom is downstream and confusing: missing signatures turn every
//! call into a high-confidence `call.undefined-method`, and an unrecognized
//! suppression token leaves the rule firing as if the `disable:` line were never
//! written. Each such entry is surfaced up front so the cause is visible.
//!
//! Every check mirrors the loader's own acceptance test, so a warning means the
//! loader really did load nothing, and it NEVER fires on a working setup
//! (matching the reference's FP-safe bar). Warnings are emitted to STDERR as
//! `rigor: <message>` regardless of `--format` (like the reference's
//! `@err.puts`). The reference additionally rides them into the `--format json`
//! payload under `config_warnings`; rigor-rs's JSON output is a bare diagnostics
//! *array* (an established shape divergence), so that machine-readable half is
//! deferred rather than forced into an incompatible shape.
//!
//! rigor-rs supports a subset of the reference's config schema, so three of the
//! reference's audit checks are ported (the ones whose keys exist here) and the
//! rest are structurally absent:
//! - `signature_paths:` resolving to nothing — ported.
//! - `disable:` inert built-in tokens — ported (the `severity_overrides:` twin
//!   has no rigor-rs key).
//! - explicit `rbs_collection.lockfile` that does not exist — ported.
//! - `libraries:` / `bundler.*` — no such rigor-rs keys, so nothing to audit.

use std::path::Path;

use crate::config::Config;

/// One config-level finding. `message` is the human-facing line printed to
/// stderr (byte-compatible with the reference's `Warning#message`).
pub struct ConfigWarning {
    /// The source-key discriminator (`"signature_path"` / `"disabled_rule"` /
    /// `"rbs_collection_lockfile"`), mirroring the reference's `Warning#kind`.
    /// Carried for a future structured (`--format json`) surface; unused by the
    /// stderr path today.
    #[allow(dead_code)]
    pub kind: &'static str,
    pub message: String,
}

/// Audit a loaded config. `project_root` is the directory the run's relative
/// paths resolve against (the CLI's cwd), used by the filesystem checks.
#[must_use]
pub fn warnings(cfg: &Config, project_root: &Path) -> Vec<ConfigWarning> {
    let mut out = Vec::new();
    unknown_key_warnings(cfg, &mut out);
    signature_path_warnings(cfg, project_root, &mut out);
    rule_token_warnings(cfg, &mut out);
    explicit_path_warnings(cfg, project_root, &mut out);
    out
}

/// Top-level keys the loader does not own (reference `unknown_key_warnings`,
/// upstream 209f6fd9 / #166). The archetypal case is a typo — `excludee:` for
/// `exclude:` — which the loader drops in silence, so the exclusion never
/// applies and the run reports errors from the very files the user meant to
/// skip. The reserved `rigor_rs:` namespace is exempt by construction (it is a
/// [`Config::KNOWN_KEYS`] entry). Top level only, deliberately — nested
/// unknowns are the reference's schema tier's job (ADR-99).
fn unknown_key_warnings(cfg: &Config, out: &mut Vec<ConfigWarning>) {
    for key in cfg.unknown_keys() {
        let suggestion = spell_checker_correct(key, &Config::KNOWN_KEYS);
        let hint = suggestion
            .as_deref()
            .map(|s| format!(" Did you mean `{s}`?"))
            .unwrap_or_default();
        out.push(ConfigWarning {
            kind: "unknown_key",
            message: format!(
                "`{key}` is not a recognized configuration key; it has no effect.{hint}"
            ),
        });
    }
}

// ---------------------------------------------------------------------------
// DidYouMean::SpellChecker — a verbatim port (Ruby 4.0 stdlib `did_you_mean`:
// spell_checker.rb + jaro_winkler.rb + levenshtein.rb), so the suggestion in
// the warning text is byte-identical to the reference's. The dictionary here
// is ~21 short config keys, so the quadratic loops are irrelevant.
// ---------------------------------------------------------------------------

/// `SpellChecker#correct(input).first` — the nearest dictionary word, or None.
fn spell_checker_correct(input: &str, dictionary: &[&'static str]) -> Option<String> {
    let normalized_input = spell_normalize(input);
    let threshold = if normalized_input.chars().count() > 3 { 0.834 } else { 0.77 };

    let mut words: Vec<&&str> = dictionary
        .iter()
        .filter(|w| jaro_winkler(&spell_normalize(w), &normalized_input) >= threshold)
        .collect();
    words.retain(|w| input != **w);
    // Ruby: `sort_by! { JaroWinkler.distance(word.to_s, normalized_input) }`
    // (the UN-normalized word on purpose) then `reverse!`. A stable sort keeps
    // dictionary order on ties, matching Ruby's merge sort.
    words.sort_by(|a, b| {
        jaro_winkler(a, &normalized_input)
            .partial_cmp(&jaro_winkler(b, &normalized_input))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    words.reverse();

    // Correct mistypes: Levenshtein within ceil(len * 0.25).
    let lev_threshold = (normalized_input.chars().count() as f64 * 0.25).ceil() as usize;
    let mistypes: Vec<&&&str> = words
        .iter()
        .filter(|w| levenshtein(&spell_normalize(w), &normalized_input) <= lev_threshold)
        .collect();
    if let Some(first) = mistypes.first() {
        return Some((***first).to_string());
    }

    // Correct misspells: Levenshtein strictly below the shorter length, first 1.
    words
        .iter()
        .find(|w| {
            let word = spell_normalize(w);
            let length = normalized_input.chars().count().min(word.chars().count());
            levenshtein(&word, &normalized_input) < length
        })
        .map(|w| (**w).to_string())
}

/// `SpellChecker#normalize`: downcase + strip `@`.
fn spell_normalize(s: &str) -> String {
    s.to_lowercase().replace('@', "")
}

/// `DidYouMean::Jaro.distance` — verbatim, including the bitmask matching and
/// the transposition scan. Codepoint-based like the Ruby original.
#[allow(clippy::cast_precision_loss)]
fn jaro(str1: &str, str2: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (str1.chars().collect(), str2.chars().collect());
    let (s1, s2) = if a.len() > b.len() { (b, a) } else { (a, b) };
    let (length1, length2) = (s1.len(), s2.len());

    let mut m = 0.0_f64;
    let mut t = 0.0_f64;
    let range = if length2 > 3 { length2 / 2 - 1 } else { 0 };
    let mut flags1: u128 = 0;
    let mut flags2: u128 = 0;

    for (i, &c1) in s1.iter().enumerate() {
        let last = i + range;
        let mut j = i.saturating_sub(range);
        while j <= last && j < length2 {
            if flags2 & (1 << j) == 0 && c1 == s2[j] {
                flags2 |= 1 << j;
                flags1 |= 1 << i;
                m += 1.0;
                break;
            }
            j += 1;
        }
    }

    let mut k = 0usize;
    for (i, &c1) in s1.iter().enumerate() {
        if flags1 & (1 << i) != 0 {
            let mut j = k;
            let mut index = k;
            while j < length2 {
                index = j;
                if flags2 & (1 << j) != 0 {
                    k = j + 1;
                    break;
                }
                j += 1;
            }
            if c1 != s2[index] {
                t += 1.0;
            }
        }
    }
    t = (t / 2.0).floor();

    if m == 0.0 {
        0.0
    } else {
        (m / length1 as f64 + m / length2 as f64 + (m - t) / m) / 3.0
    }
}

/// `DidYouMean::JaroWinkler.distance` — weight 0.1, threshold 0.7, prefix ≤ 4.
fn jaro_winkler(str1: &str, str2: &str) -> f64 {
    const WEIGHT: f64 = 0.1;
    const THRESHOLD: f64 = 0.7;
    let jaro_distance = jaro(str1, str2);
    if jaro_distance > THRESHOLD {
        let codepoints2: Vec<char> = str2.chars().collect();
        let mut prefix_bonus = 0usize;
        for char1 in str1.chars() {
            if Some(&char1) == codepoints2.get(prefix_bonus) && prefix_bonus < 4 {
                prefix_bonus += 1;
            } else {
                break;
            }
        }
        jaro_distance + (prefix_bonus as f64 * WEIGHT * (1.0 - jaro_distance))
    } else {
        jaro_distance
    }
}

/// `DidYouMean::Levenshtein.distance` — the Text-gem variant, verbatim.
fn levenshtein(str1: &str, str2: &str) -> usize {
    let s1: Vec<char> = str1.chars().collect();
    let s2: Vec<char> = str2.chars().collect();
    let (n, m) = (s1.len(), s2.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut d: Vec<usize> = (0..=m).collect();
    let mut x = 0usize;
    for (i, &char1) in s1.iter().enumerate() {
        let mut i_cost = i + 1;
        for j in 0..m {
            let cost = usize::from(char1 != s2[j]);
            x = (d[j + 1] + 1).min(i_cost + 1).min(d[j] + cost);
            d[j] = i_cost;
            i_cost = x;
        }
        d[m] = x;
    }
    x
}

/// Emit the audit to stderr as `rigor: <message>`, matching the reference's
/// `warn_unresolved_config`. Returns the warnings (for a future JSON surface).
pub fn emit(cfg: &Config, project_root: &Path) -> Vec<ConfigWarning> {
    let warnings = warnings(cfg, project_root);
    for w in &warnings {
        eprintln!("rigor: {}", w.message);
    }
    warnings
}

/// `signature_paths:` entries that resolve to nothing — but ONLY when the key was
/// explicitly configured (an implicit, auto-detected `sig/` is a normal setup,
/// never a misconfiguration). Mirrors `SignaturePathAudit`: a warning means the
/// loader's `directory?` + recursive `**/*.rbs` acceptance test would load zero
/// signatures from the entry.
fn signature_path_warnings(cfg: &Config, project_root: &Path, out: &mut Vec<ConfigWarning>) {
    let Some(paths) = cfg.explicit_signature_paths() else {
        return;
    };
    for path in paths {
        if let Some(message) = classify_signature_path(path, project_root) {
            out.push(ConfigWarning { kind: "signature_path", message });
        }
    }
}

/// Classify one `signature_paths:` entry, returning a warning message when it
/// resolves to nothing (`:missing` / `:not_directory` / `:empty`), or `None`
/// when it is a directory holding at least one `.rbs` (`:ok`). The wording and
/// `path.inspect`-style quoting match the reference's `Entry#message` exactly —
/// including the ABSOLUTE path it prints, since `signature_paths:` entries are
/// `File.expand_path`'d at load time (issue #158).
fn classify_signature_path(path: &str, project_root: &Path) -> Option<String> {
    let resolved = project_root.join(path);
    if !resolved.exists() {
        return Some(format!(
            "signature_paths: {} does not exist (no signatures loaded from it)",
            ruby_string_inspect(path)
        ));
    }
    if !resolved.is_dir() {
        return Some(format!(
            "signature_paths: {} is not a directory (no signatures loaded from it)",
            ruby_string_inspect(path)
        ));
    }
    if count_rbs_files(&resolved) == 0 {
        return Some(format!(
            "signature_paths: {} matched 0 signature files",
            ruby_string_inspect(path)
        ));
    }
    None
}

/// Recursively count `.rbs` files under `dir` (the reference's
/// `Dir.glob("**/*.rbs").size`). A read error at any level contributes 0.
fn count_rbs_files(dir: &Path) -> usize {
    let mut count = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Follow the loader's own view: it globs `**/*.rbs`, which descends into
        // subdirectories and matches by extension (symlinks resolved by the OS).
        if path.is_dir() {
            count += count_rbs_files(&path);
        } else if path.extension().is_some_and(|e| e == "rbs") {
            count += 1;
        }
    }
    count
}

/// `disable:` tokens that reach no row (reference v0.4.4
/// `ConfigAudit.rule_token_warnings` / `disable_token_warning`, #1953), then
/// `severity_overrides:` keys that reach none (v0.4.5
/// `override_key_warning`, #1985/#2000).
fn rule_token_warnings(cfg: &Config, out: &mut Vec<ConfigWarning>) {
    let plugin_ids = cfg.configured_plugin_ids();
    for token in cfg.disable_tokens() {
        if let Some(reason) = disable_token_problem(token, plugin_ids.as_deref()) {
            out.push(ConfigWarning {
                kind: "disabled_rule",
                message: format!("disable: {} {reason}", ruby_string_inspect(token)),
            });
        }
    }
    // Issue #476: every key by its `to_s`, a non-String one included
    // (`1:` warns `"1"`, `~:` warns `""`).
    let overrides = cfg.severity_override_key_names();
    let present: Vec<&str> = overrides.iter().map(String::as_str).collect();
    for key in &overrides {
        // Upstream v0.4.6 (#2005 / #2223, `legacy_alias_problem`): `disable:`
        // expands a legacy alias, but the severity resolver matches canonical
        // ids only, so an alias key reaches no row.
        let reason = match rigor_rules::legacy_rule_alias(key) {
            Some(canonical) => {
                let reason = format!("is a legacy alias of `{canonical}`; the override has no effect");
                Some(if present.contains(&canonical) {
                    reason
                } else {
                    format!("{reason}, so write `{canonical}`")
                })
            }
            None => override_key_problem(key, plugin_ids.as_deref()).map(str::to_string),
        };
        if let Some(reason) = reason {
            out.push(ConfigWarning {
                kind: "severity_override",
                message: format!("severity_overrides: {} {reason}", ruby_string_inspect(key)),
            });
        }
    }
}

/// Issue #476 — Ruby `String#inspect` for a UTF-8 string, as the
/// reference's config warnings quote a key, token or path (`rb_str_inspect`).
/// `"` and `\` are escaped; `#` is escaped before `{`, `$` or `@`; `\n`
/// `\r` `\t` `\f` `\v` `\b` `\a` `\e` take their short forms; every other
/// non-printable character prints `\uXXXX` (`\u{XXXXX}` past the BMP).
/// Non-printable here is a C0/C1 control or DEL, U+2028/U+2029, a surrogate
/// or a noncharacter; Ruby also escapes an unassigned code point, which
/// needs the Unicode tables and is printed raw here.
pub(crate) fn ruby_string_inspect(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '#' => {
                if matches!(chars.peek(), Some('{' | '$' | '@')) {
                    out.push('\\');
                }
                out.push('#');
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0c' => out.push_str("\\f"),
            '\x0b' => out.push_str("\\v"),
            '\x08' => out.push_str("\\b"),
            '\x07' => out.push_str("\\a"),
            '\x1b' => out.push_str("\\e"),
            c if is_ruby_unprintable(c) => {
                let cp = c as u32;
                if cp < 0x10000 {
                    out.push_str(&format!("\\u{cp:04X}"));
                } else {
                    out.push_str(&format!("\\u{{{cp:X}}}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_ruby_unprintable(c: char) -> bool {
    let cp = c as u32;
    cp < 0x20
        || (0x7f..=0x9f).contains(&cp)
        || cp == 0x2028
        || cp == 0x2029
        || (0xfdd0..=0xfdef).contains(&cp)
        || (cp & 0xfffe) == 0xfffe
}

/// The plugin loader's own rows, which a `severity_overrides:` key names by
/// their qualified id (reference `PLUGIN_LOADER_ROWS`, #1985).
const PLUGIN_LOADER_ROWS: &[&str] = &["plugin_loader.load-error", "plugin_loader.runtime-error"];

/// Bare ids a `severity_overrides:` key re-stamps but `disable:` cannot reach:
/// the `fallback` row and the `contribution_merge` conflict reasons (reference
/// `SEVERITY_ONLY_IDS`, `FlowContribution::CONFLICT_VALID_REASONS`
/// kebab-cased).
const SEVERITY_ONLY_IDS: &[&str] =
    &["fallback", "return-type-collapse", "exceptional-disagreement", "lower-tier-contradiction"];

/// Why a `severity_overrides:` key reaches no row, or `None` (reference
/// v0.4.5 `override_key_problem`, #1985). A plugin's row answers only to its
/// qualified `plugin.<id>.<rule>` or `plugin.<id>`; `all` is no family
/// wildcard here; a reserved run-level row is this map's home, so naming one
/// is never flagged.
fn override_key_problem(key: &str, plugin_ids: Option<&[String]>) -> Option<&'static str> {
    if key == "all" {
        return Some("is not a recognized rule id; the override has no effect");
    }
    if rigor_rules::is_effective_disable_token(key) {
        return None;
    }
    if let Some(rest) = key.strip_prefix("plugin.") {
        let plausible = |ids: &[String]| {
            ids.iter().any(|id| {
                rest == id || rest.strip_prefix(id.as_str()).is_some_and(|r| r.starts_with('.'))
            })
        };
        match plugin_ids {
            Some(ids) if !plausible(ids) => {
                Some("names no plugin `plugins:` configures; the override has no effect")
            }
            _ => None,
        }
    } else if key.starts_with("plugin_loader.") {
        (!PLUGIN_LOADER_ROWS.contains(&key))
            .then_some("is not a recognized rule id; the override has no effect")
    } else if rigor_rules::is_inert_builtin_token(key) {
        Some("is not a recognized rule id; the override has no effect")
    } else if !rigor_rules::is_non_check_engine_token(key) && !SEVERITY_ONLY_IDS.contains(&key) {
        Some(
            "is not a recognized rule id; the override has no effect \
             (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)",
        )
    } else {
        None
    }
}

/// The run-level rows the reference keeps on `severity_overrides:` and the
/// baseline; `disable:` reaches none of them by any spelling (reference
/// `RESERVED_RUN_LEVEL_FAMILIES` / `RESERVED_RUN_LEVEL_IDS`).
const RESERVED_RUN_LEVEL_FAMILIES: &[&str] =
    &["plugin_loader", "plugin_trust", "rbs.coverage", "dynamic.dependency-source"];
const RESERVED_RUN_LEVEL_IDS: &[&str] = &["load-error", "runtime-error", "pool-degraded"];

/// Why a `disable:` token reaches no row, or `None` (reference
/// `disable_token_warning` + `disable_token_problem`). Under-warning is the
/// FP-safe direction: a token under a non-check engine family stays silent.
fn disable_token_problem(token: &str, plugin_ids: Option<&[String]>) -> Option<&'static str> {
    if rigor_rules::is_effective_disable_token(token) {
        return None;
    }
    let reserved = RESERVED_RUN_LEVEL_IDS.contains(&token)
        || RESERVED_RUN_LEVEL_FAMILIES
            .iter()
            .any(|f| token == *f || token.strip_prefix(f).is_some_and(|r| r.starts_with('.')));
    if reserved {
        Some(
            "names a run-level row, which `disable:` does not reach; use `severity_overrides:` or a baseline",
        )
    } else if let Some(rest) = token.strip_prefix("plugin.") {
        // `plausible_plugin_token?`: a manifest id may itself hold a dot, so
        // the token is matched against each id rather than split.
        let plausible = |ids: &[String]| {
            ids.iter().any(|id| {
                rest == id || rest.strip_prefix(id.as_str()).is_some_and(|r| r.starts_with('.'))
            })
        };
        match plugin_ids {
            Some(ids) if !plausible(ids) => {
                Some("names no plugin `plugins:` configures; the suppression has no effect")
            }
            _ => None,
        }
    } else if rigor_rules::is_inert_builtin_token(token) {
        Some("is not a recognized rule id; the suppression has no effect")
    } else if !rigor_rules::is_non_check_engine_token(token) {
        Some(
            "is not a recognized rule id; the suppression has no effect \
             (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)",
        )
    } else {
        None
    }
}

/// Explicitly-configured `rbs_collection.lockfile` that does not exist. Only the
/// explicit form is audited — a `None` value means auto-detection, which finding
/// nothing is normal (`add_missing_file` in the reference).
fn explicit_path_warnings(cfg: &Config, project_root: &Path, out: &mut Vec<ConfigWarning>) {
    if let Some(path) = cfg.rbs_collection_lockfile() {
        if !project_root.join(path).is_file() {
            out.push(ConfigWarning {
                kind: "rbs_collection_lockfile",
                message: format!("rbs_collection.lockfile: {} does not exist", ruby_string_inspect(path)),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(cfg: &Config, root: &Path) -> Vec<String> {
        warnings(cfg, root).into_iter().map(|w| w.message).collect()
    }

    #[test]
    fn default_config_is_silent() {
        // The differential-harness case: no `.rigor.yml` ⇒ zero warnings.
        let cfg = Config::default();
        assert!(warnings(&cfg, Path::new(".")).is_empty());
    }

    #[test]
    fn inert_disable_token_warns() {
        let cfg: Config =
            serde_yaml::from_str("disable:\n  - call.undefiend-method\n  - call\n  - undefined-method\n")
                .unwrap();
        let msgs = messages(&cfg, Path::new("."));
        // Only the typo under a built-in family is flagged; the bare family
        // wildcard and the legacy alias are recognized and stay silent.
        assert_eq!(
            msgs,
            vec![
                "disable: \"call.undefiend-method\" is not a recognized rule id; the suppression has no effect"
                    .to_string()
            ]
        );
    }

    // v0.4.4 (#1953), oracle-probed: a reserved run-level id, a bare unknown
    // id, and a `plugin.` token naming no configured plugin warn; a working
    // qualified token, `all`, families, aliases, `pre-eval` and non-check
    // engine families stay silent.
    #[test]
    fn unreachable_disable_tokens_warn() {
        let cfg: Config = serde_yaml::from_str(
            "plugins:\n  - rigor-rails-routes\n  - gem: x\n    id: my.plug\n\
             disable:\n  - load-error\n  - rbs.coverage.foo\n  - rbs.coveragex\n  - foo\n\
             \x20 - plugin.rails\n  - plugin.rails-routes\n  - plugin.my.plug.r\n  - all\n\
             \x20 - global\n  - pre-eval\n  - rbs_extended.x\n  - undefined-method\n",
        )
        .unwrap();
        assert_eq!(
            messages(&cfg, Path::new(".")),
            vec![
                "disable: \"load-error\" names a run-level row, which `disable:` does not reach; \
                 use `severity_overrides:` or a baseline",
                "disable: \"rbs.coverage.foo\" names a run-level row, which `disable:` does not \
                 reach; use `severity_overrides:` or a baseline",
                "disable: \"foo\" is not a recognized rule id; the suppression has no effect \
                 (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)",
                "disable: \"plugin.rails\" names no plugin `plugins:` configures; the \
                 suppression has no effect",
            ]
        );
    }

    // v0.4.5 (#1985/#2000), oracle-probed: `all`, a bare unknown or plugin
    // rule, an unknown `plugin_loader.` row, an unconfigured `plugin.` id and
    // a typo under a built-in family warn; run-level rows, families,
    // severity-only ids and a configured plugin's qualified id stay silent.
    #[test]
    fn unreachable_override_keys_warn() {
        let cfg: Config = serde_yaml::from_str(
            "plugins:\n  - rigor-rails-routes\nseverity_overrides:\n  all: warning\n\
             \x20 plugin_loader: \"off\"\n  plugin_loader.bogus: \"off\"\n\
             \x20 plugin_loader.load-error: \"off\"\n  rspec: warning\n\
             \x20 plugin.rails: \"off\"\n  plugin.rails-routes.x: \"off\"\n  call.nope: \"off\"\n\
             \x20 call: warning\n  undefined-method: warning\n  load-error: \"off\"\n\
             \x20 pool-degraded: \"off\"\n  rbs.coverage: \"off\"\n  fallback: \"off\"\n\
             \x20 return-type-collapse: \"off\"\n  pre-eval: \"off\"\n",
        )
        .unwrap();
        let hint = " (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        assert_eq!(
            messages(&cfg, Path::new(".")),
            vec![
                "severity_overrides: \"all\" is not a recognized rule id; the override has no effect"
                    .to_string(),
                format!(
                    "severity_overrides: \"plugin_loader\" is not a recognized rule id; the \
                     override has no effect{hint}"
                ),
                "severity_overrides: \"plugin_loader.bogus\" is not a recognized rule id; the \
                 override has no effect"
                    .to_string(),
                format!(
                    "severity_overrides: \"rspec\" is not a recognized rule id; the override has \
                     no effect{hint}"
                ),
                "severity_overrides: \"plugin.rails\" names no plugin `plugins:` configures; the \
                 override has no effect"
                    .to_string(),
                "severity_overrides: \"call.nope\" is not a recognized rule id; the override has \
                 no effect"
                    .to_string(),
                // v0.4.6 (#2005 / #2223): a legacy alias key warns too.
                "severity_overrides: \"undefined-method\" is a legacy alias of \
                 `call.undefined-method`; the override has no effect, so write \
                 `call.undefined-method`"
                    .to_string(),
            ]
        );
    }

    // Issue #476, oracle-probed at v0.4.7: Ruby `String#inspect` quoting.
    #[test]
    fn ruby_string_inspect_matches_ruby() {
        for (raw, want) in [
            ("a#{b}", r#""a\#{b}""#),
            ("c#$x", r#""c\#$x""#),
            ("d#@y", r#""d\#@y""#),
            ("e#z", r#""e#z""#),
            ("#", r##""#""##),
            ("esc\x1b", r#""esc\e""#),
            ("fe\x0c\x0b\x08\r\x07", r#""fe\f\v\b\r\a""#),
            ("nul\0\x01\x7f\u{85}", r#""nul\u0000\u0001\u007F\u0085""#),
            ("q\"\\", r#""q\"\\""#),
            ("\u{2028}\u{fffe}\u{10ffff}", r#""\u2028\uFFFE\u{10FFFF}""#),
            ("é\u{200b}\u{e000}😀", "\"é\u{200b}\u{e000}😀\""),
        ] {
            assert_eq!(ruby_string_inspect(raw), want, "{raw:?}");
        }
    }

    // Issue #476, oracle-probed: a non-String key warns by its Psych `to_s`;
    // a key whose `to_s` collides with an earlier one warns once (`on:` is
    // `true`). Since #156 the keys are Psych-typed, so `1_000` warns
    // `"1000"` and a quoted `"on"` warns as itself — upstream's output
    // byte for byte (oracle probe, pin of issue #156).
    #[test]
    fn non_string_override_keys_warn_by_to_s() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_keys_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(
            &path,
            "severity_overrides:\n  1: warning\n  \"1\": error\n  ~: warning\n  1.5: warning\n  \
             1.50: warning\n  1e3: warning\n  1.0e+20: warning\n  .nan: warning\n  true: warning\n  \
             on: warning\n  0x1f: warning\n  0o17: warning\n  +7: warning\n  1_000: warning\n  \
             \"on\": warning\n  \"a#{b}\": warning\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let hint = " is not a recognized rule id; the override has no effect \
                    (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        let want: Vec<String> = [
            r#""1""#, r#""""#, r#""1.5""#, r#""1e3""#, r#""1.0e+20""#, r#""NaN""#, r#""true""#,
            r#""31""#, r#""0o17""#, r#""7""#, r#""1000""#, r#""on""#, r#""a\#{b}""#,
        ]
        .iter()
        .map(|k| format!("severity_overrides: {k}{hint}"))
        .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::remove_dir_all(&dir).ok();
    }

    // Issue #490, oracle-probed: a `!!`-tagged key names the value Psych
    // resolves it to, not the plain text — `!!float 1e3` loads as 1000.0 and
    // warns `"1000.0"`, while the same spelling plain still warns `"1e3"`.
    #[test]
    fn tagged_override_keys_warn_by_tagged_to_s() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_tagged_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(
            &path,
            "severity_overrides:\n  !!float 1e3: warning\n  !!float 2e+3: warning\n  !!float 15: warning\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let hint = " is not a recognized rule id; the override has no effect \
                    (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        let want: Vec<String> = [r#""1000.0""#, r#""2000.0""#, r#""15.0""#]
            .iter()
            .map(|k| format!("severity_overrides: {k}{hint}"))
            .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::remove_dir_all(&dir).ok();
    }

    // Issue #490, oracle-probed: a second top-level `severity_overrides:`
    // replaces the first entirely — Psych's duplicate-key rule keeps only
    // the last occurrence's value — and a `<<` merge inside it loads `15`,
    // which the audit names by the loaded key's own `to_s`.
    #[test]
    fn duplicate_severity_overrides_names_only_the_last_mappings_keys() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_dupsev_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(
            &path,
            "severity_overrides:\n  0o17: warning\nseverity_overrides:\n  <<: {15: warning}\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let hint = " is not a recognized rule id; the override has no effect \
                    (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        let want: Vec<String> = [r#""15""#]
            .iter()
            .map(|k| format!("severity_overrides: {k}{hint}"))
            .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::remove_dir_all(&dir).ok();
    }

    // #490 review finding 2 — a `<<`-merged Integer key names itself by the
    // loaded scalar's `to_s` (`15`, never `15.0`), and a plain Integer
    // besides it keeps its own spelling's name. `0o17` and `15` load as ONE
    // Integer on serde_yaml but Psych keeps `String("0o17")`/`Integer(15)`
    // as separate keys, so the reference warns both.
    #[test]
    fn merged_and_plain_integer_keys_warn_by_loaded_to_s() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_ints_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(
            &path,
            "severity_overrides:\n  <<: [{a: warning}]\n  15: warning\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let hint = " is not a recognized rule id; the override has no effect \
                    (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        let want: Vec<String> = [r#""a""#, r#""15""#]
            .iter()
            .map(|k| format!("severity_overrides: {k}{hint}"))
            .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::write(&path, "severity_overrides:\n  0o17: warning\n  15: warning\n").unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let want: Vec<String> = [r#""0o17""#, r#""15""#]
            .iter()
            .map(|k| format!("severity_overrides: {k}{hint}"))
            .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::remove_dir_all(&dir).ok();
    }

    // #490 review finding 3 — a `<<` spelled as a SEQUENCE of merge sources
    // contributes its keys without aborting the spelling scan, so a later
    // plain key still names its own text.
    #[test]
    fn sequence_merge_keeps_later_key_spellings() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_seqmerge_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(
            &path,
            "severity_overrides:\n  <<: [{a: warning}]\n  1e3: warning\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let hint = " is not a recognized rule id; the override has no effect \
                    (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        let want: Vec<String> = [r#""a""#, r#""1e3""#]
            .iter()
            .map(|k| format!("severity_overrides: {k}{hint}"))
            .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::remove_dir_all(&dir).ok();
    }

    // #490 review finding 4 — a `severity_overrides:` nested under another
    // top-level key is a VALUE's key, not the override mapping: its tagged
    // keys never name the real block's spellings.
    #[test]
    fn nested_severity_overrides_does_not_tag_the_real_blocks_keys() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_nested_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(
            &path,
            "severity_overrides:\n  1e3: warning\nrigor_rs:\n  severity_overrides:\n    !!float 1e3: warning\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        let hint = " is not a recognized rule id; the override has no effect \
                    (if this is a plugin's rule, write it as `plugin.<id>.<rule>`)";
        let want: Vec<String> = [r#""1e3""#]
            .iter()
            .map(|k| format!("severity_overrides: {k}{hint}"))
            .collect();
        assert_eq!(messages(&cfg, &dir), want);
        std::fs::remove_dir_all(&dir).ok();
    }

    // A third-party gem without `id:` makes the configured ids unknowable, so
    // the plugin-token check stays off.
    #[test]
    fn unknown_plugin_id_turns_the_plugin_check_off() {
        let cfg: Config =
            serde_yaml::from_str("plugins:\n  - some-gem\ndisable:\n  - plugin.nope\n").unwrap();
        assert!(messages(&cfg, Path::new(".")).is_empty());
    }

    #[test]
    fn bundled_plugin_gems_match_the_pin() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/rigor/plugins");
        let Ok(entries) = std::fs::read_dir(&root) else {
            return; // submodule not populated
        };
        let mut gems: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|g| root.join(g).join("lib").join(format!("{g}.rb")).is_file())
            .collect();
        gems.sort();
        assert_eq!(gems, crate::config::BUNDLED_PLUGIN_GEMS);
    }

    #[test]
    fn explicit_signature_path_missing_warns() {
        // Build via load so `present_keys` records `signature_paths` as explicit.
        let dir = std::env::temp_dir().join(format!("rigor_audit_sig_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join(".rigor.yml");
        std::fs::write(&cfg_path, "signature_paths:\n  - sigs_typo\n").unwrap();
        let cfg = Config::load(Some(&cfg_path)).unwrap();
        let msgs = messages(&cfg, &dir);
        // Load-time `File.expand_path` (issue #158): the reference's
        // `Entry#message` prints the RESOLVED absolute path, so the audit
        // names `<dir>/sigs_typo`, not the written `sigs_typo`.
        let abs = dir.join("sigs_typo").display().to_string();
        assert_eq!(
            msgs,
            vec![format!(
                "signature_paths: {abs:?} does not exist (no signatures loaded from it)"
            )]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn default_signature_paths_never_warns_even_without_sig_dir() {
        // The implicit `["sig"]` default is NOT explicitly configured, so a
        // project without a `sig/` dir must stay silent (parity with the
        // reference's nil-when-unset gate).
        let cfg = Config::default();
        assert!(cfg.explicit_signature_paths().is_none());
        assert!(warnings(&cfg, Path::new("/nonexistent-xyz")).is_empty());
    }

    #[test]
    fn empty_signature_dir_warns() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_empty_{}", std::process::id()));
        let sig = dir.join("sig");
        std::fs::create_dir_all(&sig).unwrap();
        std::fs::write(dir.join(".rigor.yml"), "signature_paths:\n  - sig\n").unwrap();
        let cfg = Config::load(Some(&dir.join(".rigor.yml"))).unwrap();
        let msgs = messages(&cfg, &dir);
        let abs = sig.display().to_string();
        assert_eq!(
            msgs,
            vec![format!("signature_paths: {abs:?} matched 0 signature files")]
        );
        // With a `.rbs` present, it goes silent.
        std::fs::write(sig.join("x.rbs"), "class X\nend\n").unwrap();
        assert!(messages(&cfg, &dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_rbs_collection_lockfile_warns() {
        let dir = std::env::temp_dir().join(format!("rigor_audit_lock_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".rigor.yml"),
            "rbs_collection:\n  lockfile: rbs_collection.lock.yaml\n",
        )
        .unwrap();
        let cfg = Config::load(Some(&dir.join(".rigor.yml"))).unwrap();
        let msgs = messages(&cfg, &dir);
        assert_eq!(
            msgs,
            vec!["rbs_collection.lockfile: \"rbs_collection.lock.yaml\" does not exist".to_string()]
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod unknown_key_tests {
    use super::*;

    fn msgs(yaml: &str) -> Vec<String> {
        let cfg = Config::parse_or_warn(yaml, "test");
        warnings(&cfg, Path::new(".")).into_iter().map(|w| w.message).collect()
    }

    /// Byte-parity with the reference (probed live): the typo'd key warns with
    /// the did-you-mean hint; a no-suggestion unknown warns without one.
    #[test]
    fn unknown_key_warns_byte_exact() {
        let m = msgs("excludee:\n  - spec\n");
        assert_eq!(
            m,
            vec![
                "`excludee` is not a recognized configuration key; it has no effect. Did you mean `exclude`?"
                    .to_string()
            ]
        );
        let m = msgs("zzzz_nothing_close: 1\n");
        assert_eq!(
            m,
            vec!["`zzzz_nothing_close` is not a recognized configuration key; it has no effect."
                .to_string()]
        );
    }

    /// The reserved `rigor_rs:` namespace and reference-owned keys rigor-rs
    /// does not parse (`severity_overrides:`) are KNOWN — never warned.
    #[test]
    fn reserved_and_reference_owned_keys_stay_silent() {
        assert!(msgs("rigor_rs:\n  ruby: off\n").is_empty());
        assert!(msgs("severity_overrides:\n  call.undefined-method: warning\n").is_empty());
        assert!(msgs("libraries:\n  - csv\n").is_empty());
    }

    /// Distinct YAML keys with one `to_s` (`1:` + `'1':`, `on:` + `'true':`)
    /// are two keys in the reference's `data`, so the audit warns twice (#1110).
    #[test]
    fn duplicate_unknown_key_spellings_warn_twice() {
        let dir = std::env::temp_dir().join(format!(
            "rigor_audit_dupkeys_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for (yaml, want) in [
            ("1: one\n'1': two\n", "`1` is not a recognized configuration key; it has no effect."),
            ("on: one\n'true': two\n", "`true` is not a recognized configuration key; it has no effect."),
        ] {
            std::fs::write(dir.join(".rigor.yml"), yaml).unwrap();
            let cfg = Config::load(Some(&dir.join(".rigor.yml"))).unwrap();
            let m: Vec<String> = warnings(&cfg, &dir)
                .into_iter()
                .map(|w| w.message)
                .collect();
            assert_eq!(m, vec![want.to_string(), want.to_string()], "{yaml:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod spell_checker_parity_tests {
    use super::*;

    /// Byte-parity with Ruby's `DidYouMean::SpellChecker` over the config-key
    /// dictionary. The expected values are dumped from the REAL stdlib
    /// (`ruby -r did_you_mean -e '...'`, Ruby 4.0 / did_you_mean bundled) —
    /// regenerate with the one-liner in the batch note if the dictionary grows.
    #[test]
    fn suggestions_match_ruby_did_you_mean() {
        for (input, expected) in [
            ("excludee", Some("exclude")),
            ("exlude", Some("exclude")),
            ("pathes", Some("paths")),
            ("disabled", Some("disable")),
            ("plugin", Some("plugins")),
            ("include", Some("includes")),
            ("signature_path", Some("signature_paths")),
            ("severity_override", Some("severity_overrides")),
            ("basline", Some("baseline")),
            ("bundle", Some("bundler")),
            ("librarys", Some("libraries")),
            ("target_rubby", Some("target_ruby")),
            ("zzzz_nothing_close", None),
        ] {
            assert_eq!(
                spell_checker_correct(input, &Config::KNOWN_KEYS).as_deref(),
                expected,
                "input: {input}"
            );
        }
    }
}
