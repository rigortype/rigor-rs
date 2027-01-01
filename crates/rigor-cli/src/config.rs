//! `.rigor.yml` configuration loader (a safe, bounded subset of the reference's
//! schema). Config ONLY suppresses or scopes diagnostics — it never changes
//! analysis correctness. We implement two keys:
//!
//! - `disable:` — a list of rule tokens. Diagnostics whose `rule_id` matches
//!   (after the same token expansion as inline `# rigor:disable`) are dropped
//!   globally. The `internal-error` sentinel can never be disabled.
//! - `exclude:` — a list of path glob patterns. An analyzed file whose path
//!   matches any pattern is skipped entirely (no diagnostics for it).
//!
//! Any other key is ignored gracefully (the reference's full schema is large; an
//! unknown key must never error). An absent `.rigor.yml` yields
//! [`Config::default`] — analyze normally, never crash.
//!
//! Discovery (HARNESS SAFETY) follows the reference's
//! `Configuration::DISCOVERY_ORDER`: an explicit `--config <path>` wins;
//! otherwise `.rigor.yml` then `.rigor.dist.yml` in the CURRENT WORKING
//! DIRECTORY only (not walking up, not relative to each analyzed file); the
//! first present wins outright — the two are never implicitly merged (a
//! committed default is composed only via an explicit `includes:` list).
//! The differential harness runs from a directory with neither, so config is
//! inert there and parity is preserved.
//!
//! Path values (issue #158): the reference's `load_with_includes` resolves
//! every entry of `paths:`, `signature_paths:`, `pre_eval:`,
//! `plugins_io.allowed_paths:` and `includes:` with `File.expand_path`
//! against the directory of the FILE THAT DECLARES THEM — `~`/`~user`
//! expanded, `.`/`..` folded lexically (no symlink resolution), one resolver
//! per file, included files first and the including file's keys merged over
//! them. `Config::read` ports that whole pipeline: the `paths:` /
//! `signature_paths:` / `pre_eval:` fields carry the RESOLVED (absolute)
//! strings the reference's `Configuration` stores, while keys the file never
//! wrote keep their cwd-relative defaults (`["lib"]`, `["sig"]`).

use std::collections::HashMap;
use std::path::Path;

use crate::cli_text::{CliText, RawText};
use rigor_rules::SuppressSet;
use serde::Deserialize;

pub(crate) mod psych_scanner;

/// The parsed `.rigor.yml`. Unknown keys are ignored (no `deny_unknown_fields`),
/// and every field defaults so a partial or empty file is valid.
///
/// [`Default`] is hand-written (not derived) so `signature_paths` defaults to
/// `["sig"]` — the reference's default — for both an absent key (container
/// `#[serde(default)]` fills it from here) and a missing/malformed config file
/// (`Config::load` returns `Config::default()`).
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Rule tokens to disable globally (e.g. `undefined-method`, `call`, `all`).
    #[serde(deserialize_with = "de_ruby_array")]
    pub disable: Vec<String>,
    /// Path glob patterns whose matching files are skipped entirely.
    #[serde(deserialize_with = "de_ruby_array")]
    pub exclude: Vec<String>,
    /// ADR-0040 — the default scan roots for a bare `rigor check` (no path
    /// args): `paths:` in `.rigor.yml`, defaulting to `["lib"]` (the reference's
    /// `Configuration` default). Each is expanded to its `**/*.rb` like an
    /// explicit directory arg. Ignored when the CLI is given explicit path args.
    #[serde(deserialize_with = "de_ruby_array")]
    pub paths: Vec<String>,
    /// Config-gated plugins to activate (ADR-25), as listed under `.rigor.yml`'s
    /// `plugins:`. Each entry is kept in its raw `Array()`-normalised shape
    /// ([`ruby_array_raw`] — a scalar is one entry, a mapping's pairs are its
    /// entries) because the reference walks the list with
    /// `Plugin::Loader#normalise_entry`, where a bare string is a GEM name
    /// (`require`d, never a bundled-plugin alias — issue #157) and a
    /// `{gem:, id:, enabled:, config:}` mapping carries structured options.
    /// [`Config::plugin_resolution`] performs that walk: a port-bundled gem
    /// name activates, anything else becomes a `plugin_loader.load-error` row.
    /// The reference discovers plugins ONLY from this list (no Gemfile
    /// auto-detect), so the default (no-config) corpus run is unaffected.
    #[serde(deserialize_with = "de_plugin_entries")]
    pub plugins: Vec<serde_yaml::Value>,
    /// ADR-17 — the `pre_eval:` monkey-patch files. Resolved at load like
    /// `paths:` (issue #158): each entry is `File.expand_path(entry,
    /// config_dir)` upstream, so a file-loaded config carries the ABSOLUTE
    /// spellings here. The port models only the slice-1 surface —
    /// `pre-eval.file-not-found` on an entry that is not a file on disk
    /// ([`crate::main`]'s run-level rows); the pre-pass scanner's suppression
    /// effect is not modelled.
    #[serde(deserialize_with = "de_ruby_array")]
    pub pre_eval: Vec<String>,
    /// ADR-22 baseline path. `baseline: <path>` activates a baseline for
    /// `check`; `baseline: false` is the explicit-disable form. Absent / `null`
    /// means no baseline. Deserialized as an untyped value so both the string
    /// and `false` spellings are accepted, then coerced by [`Config::baseline_path`].
    #[serde(default)]
    pub baseline: serde_yaml::Value,
    /// ADR-0033: the project's own RBS signature directories, resolved relative
    /// to the process cwd (the project-root convention config discovery uses).
    /// Defaults to `["sig"]`, matching the reference. Each existing directory's
    /// `*.rbs` are ingested into the type environment on top of core + plugin
    /// RBS, so a project's hand-written types join the known-class surface the
    /// dispatch rules witness against. A named dir that doesn't exist is inert.
    #[serde(deserialize_with = "de_signature_paths")]
    pub signature_paths: Vec<String>,
    /// `libraries:` — opt-in stdlib libraries (the reference's
    /// `Configuration#libraries`). Coerced like `Array()` (a scalar becomes a
    /// one-element list). The port does not load arbitrary library RBS, but a
    /// gated VENDORED feature named here (`prime`) activates exactly like a
    /// source `require` — `RequiredFeatures.tokens(features, libraries)`
    /// (rigor-rs#463).
    #[serde(deserialize_with = "de_libraries")]
    pub libraries: Vec<String>,
    /// ADR-0034: `rbs collection` awareness. Mirrors the reference's
    /// `rbs_collection:` config block (`auto_detect` default `true`, optional
    /// `lockfile` override). Sub-values coerce like the reference's
    /// `hash.fetch(key)` reads (`auto_detect` is `== true`, `lockfile` is
    /// `to_s`-or-nil); a non-mapping block is a load error, like the
    /// reference's `Hash#merge` on it.
    #[serde(deserialize_with = "de_rbs_collection")]
    pub rbs_collection: RbsCollectionConfig,
    /// ADR-72: `Gemfile.lock`-gated bundled RBS overlays. `bundler.auto_detect`
    /// (default `true`) auto-applies a bundled overlay plugin for each locked gem
    /// that ships no RBS (currently `activesupport` → `activesupport-core-ext`),
    /// so a Rails project "just works" without naming the plugin in `plugins:`.
    #[serde(deserialize_with = "de_bundler")]
    pub bundler: BundlerConfig,
    /// ADR-50 WD2 — the `bleeding_edge:` selector: `false` (default) adopts
    /// nothing, `true` the whole overlay, a list of feature ids only those, and
    /// `{ all: true, except: [ids] }` everything but. Deserialized untyped (all
    /// four spellings) and coerced by [`Config::bleeding_edge_selector`].
    #[serde(default)]
    pub bleeding_edge: serde_yaml::Value,
    /// ADR-8 § "Severity profile" — `severity_profile:`, one of `lenient` |
    /// `balanced` | `strict`. Deserialized untyped so an absent key, a
    /// non-string, or an unrecognized name are all accepted at the parse
    /// layer and coerced by [`Config::severity_profile`].
    ///
    /// `#[allow(dead_code)]`: this is severity-resolution MACHINERY
    /// ([`crate::severity`]) landed ahead of the runner wiring that will
    /// read the accessor; not read directly (`Debug`'s derive doesn't count
    /// for dead-code analysis), only through [`Config::severity_profile`].
    #[serde(default)]
    #[allow(dead_code)]
    pub severity_profile: serde_yaml::Value,
    /// ADR-8 — `severity_overrides:`, a mapping of rule id or rule FAMILY (the
    /// first `.`-segment, e.g. `call`) to a severity string. Deserialized
    /// untyped (rather than `HashMap<String, String>`) so an invalid entry —
    /// wrong value type, unknown severity name, or YAML 1.1's bare `off`
    /// misparsing as `false` — degrades per-entry instead of failing the
    /// whole map; see [`Config::severity_overrides`]'s doc comment.
    ///
    /// `#[allow(dead_code)]`: see [`Self::severity_profile`]'s note — the
    /// runner wiring that consumes [`Config::severity_overrides`] lands later.
    #[serde(default)]
    #[allow(dead_code)]
    pub severity_overrides: serde_yaml::Value,
    /// Issue #2727 — `lsp:` presentation switches: `inlay_hints:` maps each
    /// kind to a Boolean. Validated at load ([`coerce_lsp_value`]); only the
    /// language server reads it.
    #[serde(default)]
    pub lsp: serde_yaml::Value,
    /// ADR-103 WD13 / WD15 — the `effects:` block. Since v0.5.0 collection is
    /// on by default (an absent key reads as `effects: {}`); `effects: false`
    /// opts out. [`Self::effects_written`] distinguishes a written block from
    /// the default.
    #[serde(default)]
    pub effects: serde_yaml::Value,
    /// ADR-0036: rigor-rs-SPECIFIC config, namespaced so it stays transparent to
    /// the pure-Ruby reference (which ignores unknown keys) — the same `.rigor.yml`
    /// feeds both. Reference-schema keys stay top-level; rigor-rs-only knobs live
    /// here. The reference NEVER reads this namespace (`RESERVED_NAMESPACES`),
    /// so the deserializer tolerates every shape — anything it cannot use is
    /// simply absent, never a load error.
    #[serde(deserialize_with = "de_rigor_rs")]
    pub rigor_rs: RigorRsConfig,
    /// The set of top-level keys that were EXPLICITLY present in the parsed file
    /// (empty for `Config::default` and for direct `serde_yaml::from_str`). The
    /// config audit ([`crate::config_audit`]) uses it to distinguish an
    /// explicitly-configured `signature_paths:` (audited) from the implicit
    /// `["sig"]` default (not audited) — mirroring the reference, whose
    /// `Configuration#signature_paths` is `nil` when unset. Populated only by
    /// [`Config::load`]; never (de)serialized.
    #[serde(skip)]
    present_keys: std::collections::BTreeSet<String>,
    /// Top-level keys the loader does not own, in the reference's
    /// `unknown_keys` order (`(data.keys.map(&:to_s) - KNOWN_KEYS).sort`).
    /// Kept as a Vec so two keys with the same `to_s` (`1:` + `'1':`,
    /// `on:` + `'true':`) both warn, as the reference does.
    #[serde(skip)]
    unknown_keys: Vec<String>,
    /// `signature_paths:` merged to an explicit null — the reference's `nil`
    /// ("not configured"), so it is NOT an explicit declaration even though
    /// the key is in [`Self::present_keys`]. Set by [`Config::read`] from the
    /// MERGED document (an `includes:` chain may write it).
    #[serde(skip)]
    signature_paths_null: bool,
    /// `target_ruby:` as written (untyped: YAML reads `3.4` as a float). Read
    /// only by [`Config::target_ruby_supported`].
    #[serde(default)]
    target_ruby: serde_yaml::Value,
    /// Upstream v0.4.7 (#2517) `core_root:` — a core signature directory
    /// loaded IN PLACE OF the embedded core. A String resolved against its
    /// config file's directory at load (`SCALAR_PATH_KEYS`); a non-String is
    /// a load error ([`coerce_core_root`]). Read through [`Config::core_root`].
    #[serde(default)]
    core_root: serde_yaml::Value,
    /// The ABSOLUTE directory of the top-level config file actually read
    /// (`File.dirname(File.expand_path(path))` — the reference's `base_dir`).
    /// Path-bearing keys are resolved at LOAD time, so this is kept only for
    /// the conformance gates that still take a base ([`Self::config_base_dir`]);
    /// `None` for a `Config` that did not come from a file.
    #[serde(skip)]
    base_dir: Option<std::path::PathBuf>,
    /// The config path as given (`--config` argument or the discovered
    /// candidate), for [`Self::config_display_path`]. `None` for defaults.
    #[serde(skip)]
    source_path: Option<std::path::PathBuf>,
    /// Issue #129: the file's text is a config the reference provably loads
    /// and reads as the port does ([`crate::conformance_gate::config_text_ok`]).
    /// `false` for the default (no file). Never (de)serialized.
    #[serde(skip)]
    parity_text_ok: bool,
}

/// ADR-0036: the `rigor_rs:` namespace for rigor-rs-specific config keys — those
/// with no equivalent in the pure-Ruby reference's schema (the Ruby-sidecar
/// coverage-posture mode is the first).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RigorRsConfig {
    /// The coverage-posture mode: `require` | `auto` | `off` | a ruby binary path
    /// (ADR-0036, same grammar as `--ruby`). `None` ⇒ the context default.
    pub ruby: Option<String>,
}

/// ADR-0034: the `rbs_collection:` config block. `auto_detect` (default `true`,
/// matching the reference) enables auto-discovery of `rbs_collection.lock.yaml`
/// at the project root; `lockfile` names an explicit lockfile path instead.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct RbsCollectionConfig {
    pub auto_detect: bool,
    pub lockfile: Option<String>,
}

impl Default for RbsCollectionConfig {
    fn default() -> Self {
        RbsCollectionConfig { auto_detect: true, lockfile: None }
    }
}

/// The `bundler:` config block (reference `Configuration`'s
/// `bundler_bundle_path` / `bundler_auto_detect` / `bundler_lockfile`).
/// `auto_detect` (default `true`) enables the `Gemfile.lock` / bundle
/// auto-detection: ADR-72 overlays and the bundle `sig/` walk (issue #171).
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct BundlerConfig {
    pub auto_detect: bool,
    /// `bundler.bundle_path:` — the bundle root, replacing auto-detection.
    #[serde(skip)]
    pub bundle_path: BundlerValue,
    /// `bundler.lockfile:` — the `Gemfile.lock`, replacing auto-detection.
    #[serde(skip)]
    pub lockfile: BundlerValue,
}

/// A `bundler:` path value: unset (`nil`), its `to_s` (a String, number or
/// boolean), or a collection or tagged value whose `to_s` the port does not
/// model (the callers then keep the pre-#171 behaviour).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BundlerValue {
    #[default]
    Unset,
    Set(String),
    Unmodelled,
}

impl BundlerValue {
    fn from_yaml(value: Option<&serde_yaml::Value>) -> Self {
        match value {
            None | Some(serde_yaml::Value::Null) => BundlerValue::Unset,
            Some(v @ (serde_yaml::Value::String(_) | serde_yaml::Value::Number(_) | serde_yaml::Value::Bool(_))) => {
                BundlerValue::Set(ruby_to_s(v))
            }
            // The carrier values are Ruby scalars too (`to_s` is their text).
            Some(v) if is_carrier(v) => BundlerValue::Set(ruby_to_s(v)),
            Some(_) => BundlerValue::Unmodelled,
        }
    }
}

/// ADR-50 WD2 — the resolved bleeding-edge adoption (config `bleeding_edge:`,
/// overridable by `--bleeding-edge[=LIST]` / `--no-bleeding-edge`). Feature ids
/// are contract vocabulary (kebab-case discipline names); an unknown id in a
/// `List` / `except` is simply absent from the overlay and contributes nothing
/// — symmetric with the reference (robust across versions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BleedingEdgeSelector {
    None,
    All { except: Vec<String> },
    List(Vec<String>),
}

impl BleedingEdgeSelector {
    /// Whether the selector adopts feature `id`.
    #[must_use]
    pub fn activates(&self, id: &str) -> bool {
        match self {
            BleedingEdgeSelector::None => false,
            BleedingEdgeSelector::All { except } => !except.iter().any(|e| e == id),
            BleedingEdgeSelector::List(ids) => ids.iter().any(|e| e == id),
        }
    }
}

impl Default for BundlerConfig {
    fn default() -> Self {
        BundlerConfig { auto_detect: true, bundle_path: BundlerValue::Unset, lockfile: BundlerValue::Unset }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            disable: Vec::new(),
            exclude: Vec::new(),
            paths: default_paths(),
            plugins: Vec::new(),
            pre_eval: Vec::new(),
            baseline: serde_yaml::Value::Null,
            bleeding_edge: serde_yaml::Value::Null,
            severity_profile: serde_yaml::Value::Null,
            severity_overrides: serde_yaml::Value::Null,
            lsp: serde_yaml::Value::Null,
            effects: serde_yaml::Value::Null,
            signature_paths: default_signature_paths(),
            libraries: Vec::new(),
            rbs_collection: RbsCollectionConfig::default(),
            bundler: BundlerConfig::default(),
            rigor_rs: RigorRsConfig::default(),
            present_keys: std::collections::BTreeSet::new(),
            unknown_keys: Vec::new(),
            signature_paths_null: false,
            target_ruby: serde_yaml::Value::Null,
            core_root: serde_yaml::Value::Null,
            base_dir: None,
            source_path: None,
            parity_text_ok: false,
        }
    }
}

/// The reference's default `signature_paths`. A standalone fn so it seeds both
/// the [`Default`] impl and serde's per-field container default.
fn default_signature_paths() -> Vec<String> {
    vec!["sig".to_string()]
}

/// The reference's default `paths` (`Configuration`'s `"paths" => ["lib"]`) — the
/// scan roots for a bare `rigor check` with no path args.
fn default_paths() -> Vec<String> {
    vec!["lib".to_string()]
}

/// Ruby's `Array(value).map(&:to_s)` over a YAML value — how the reference's
/// `Configuration#initialize` reads EVERY list-valued key (`paths`, `exclude`,
/// `plugins`, `disable`, `signature_paths`, `pre_eval`, …): `nil` is `[]`,
/// a scalar is a one-element list, a sequence is itself, a mapping's pairs are
/// its `to_a` elements, and each element goes through `to_s` (`1` → `"1"`,
/// `true` → `"true"`, `nil` → `""`, `[1, 2]` → `"[1, 2]"`,
/// `{"a" => 1}` → `'{"a" => 1}'`). Never fails — the reference's `Array()`
/// accepts every YAML shape, so a key whose value is "wrongly" shaped loads
/// as the same inert tokens the reference stores.
fn ruby_array(value: &serde_yaml::Value) -> Result<Vec<String>, String> {
    Ok(ruby_array_raw(value)
        .iter()
        .map(ruby_to_s)
        .collect::<Vec<String>>())
}

/// `Array(value)` alone — the VALUE-level list coercion the loader's
/// `resolve_path_key!` / `includes:` handling uses before stringifying each
/// element. `nil` → `[]`, a sequence → its items, a mapping → its `to_a`
/// pair-arrays, any other scalar → a one-element list.
fn ruby_array_raw(value: &serde_yaml::Value) -> Vec<serde_yaml::Value> {
    use serde_yaml::Value;
    match value {
        Value::Null => Vec::new(),
        Value::Sequence(items) => items.clone(),
        Value::Mapping(map) => map
            .iter()
            .map(|(k, v)| Value::Sequence(vec![k.clone(), v.clone()]))
            .collect(),
        scalar => vec![scalar.clone()],
    }
}

/// Ruby `to_s` for a YAML value: scalars render plainly (`nil` → `""`), and a
/// collection renders in `inspect` form — `Array#to_s` / `Hash#to_s` inspect
/// their elements.
fn ruby_to_s(v: &serde_yaml::Value) -> String {
    use serde_yaml::Value;
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => ruby_number_to_s(n),
        Value::String(s) => s.clone(),
        Value::Sequence(_) | Value::Mapping(_) => ruby_inspect(v),
        Value::Tagged(t) => {
            if let Some(digits) = tag_text(&t.tag, BIGNUM_TAG_PREFIX) {
                digits
            } else if let Some(name) = tag_text(&t.tag, ENCODING_TAG_PREFIX) {
                name
            } else {
                ruby_to_s(&t.value)
            }
        }
    }
}

/// Ruby `Integer#to_s` / `Float#to_s` (= `inspect`) for a loaded number:
/// `16`, `3.3`, `1.0e+20`, `Infinity`, `NaN` — not serde's `.inf`/`1e20`.
fn ruby_number_to_s(n: &serde_yaml::Number) -> String {
    match n.as_f64() {
        Some(f) if n.is_f64() => rigor_types::ruby_float_to_s(f),
        _ => n.to_string(),
    }
}

/// Ruby `inspect` for a YAML value — how a collection element renders under
/// `to_s` (`["a", 1].to_s` ⇒ `'["a", 1]'`, `{"a" => 1}.to_s` ⇒
/// `'{"a" => 1}'`) and how the `include not found` error quotes its entry.
/// String quoting is Rust's `{:?}` — for the printable-ASCII config values
/// this surfaces it renders identically to `String#inspect`.
fn ruby_inspect(v: &serde_yaml::Value) -> String {
    use serde_yaml::Value;
    match v {
        Value::Null => "nil".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => ruby_number_to_s(n),
        Value::String(s) => ruby_string_inspect(s),
        Value::Sequence(items) => {
            let inner: Vec<String> = items.iter().map(ruby_inspect).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Mapping(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{} => {}", ruby_inspect(k), ruby_inspect(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Tagged(t) => {
            if let Some(digits) = tag_text(&t.tag, BIGNUM_TAG_PREFIX) {
                digits
            } else if let Some(name) = tag_text(&t.tag, ENCODING_TAG_PREFIX) {
                format!("#<Encoding:{name}>")
            } else {
                ruby_inspect(&t.value)
            }
        }
    }
}

/// Ruby `String#inspect` for the printable-ASCII config values this surfaces:
/// Rust's `{:?}` is identical except that Ruby spells a NUL byte `\u0000`
/// while Rust spells it `\0` (and a literal backslash-zero is `\\0` in both).
fn ruby_string_inspect(s: &str) -> String {
    let debug = format!("{s:?}");
    let mut out = String::with_capacity(debug.len());
    let mut chars = debug.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('\\') => {
                out.push('\\');
                out.push(chars.next().unwrap());
            }
            Some('0') => {
                chars.next();
                out.push_str("\\u0000");
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
                chars.next();
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The shared serde adapter for every list-valued key: [`ruby_array`].
fn de_ruby_array<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    ruby_array(&value).map_err(serde::de::Error::custom)
}

/// `plugins:` — `Array(value)` WITHOUT the `.map(&:to_s)` the string-list keys
/// get: `Plugin::Loader#normalise_entry` reads each entry's real shape (a
/// String is a gem name; a Hash carries `gem`/`id`/`enabled`/`config`; any
/// other element type is a `ConfigurationError` at load — issue #157), so the
/// raw `Value`s must survive deserialization.
fn de_plugin_entries<'de, D>(d: D) -> Result<Vec<serde_yaml::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    Ok(ruby_array_raw(&value))
}

/// `signature_paths:` is the one list key whose explicit `null` is NOT
/// `Array(nil)`: the reference keeps it `nil` (`sig_paths.nil? ? nil : …`),
/// i.e. "not configured, use the default discovery" — the same as an absent
/// key. So null yields the default here, and [`Config::explicit_signature_paths`]
/// treats it as undeclared.
fn de_signature_paths<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    if value.is_null() {
        return Ok(default_signature_paths());
    }
    ruby_array(&value).map_err(serde::de::Error::custom)
}

/// `bundler:` — the reference reads it as a Hash (`DEFAULTS.fetch.merge`) and
/// takes `auto_detect` strictly as `== true`; a non-mapping block crashes
/// upstream (`Hash#merge`), so it is a load error here.
/// `libraries:` — `Array()` coercion, like `signature_paths` but with the
/// empty list as the no-key default (libraries have no default).
fn de_libraries<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    if value.is_null() {
        return Ok(Vec::new());
    }
    ruby_array(&value).map_err(serde::de::Error::custom)
}

fn de_bundler<'de, D>(d: D) -> Result<BundlerConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    match value {
        // `DEFAULTS.fetch("bundler").merge(data["bundler"])`: an absent key
        // keeps its default (`auto_detect: true`).
        serde_yaml::Value::Mapping(map) => Ok(BundlerConfig {
            auto_detect: map
                .get("auto_detect")
                .is_none_or(|v| *v == serde_yaml::Value::Bool(true)),
            bundle_path: BundlerValue::from_yaml(map.get("bundle_path")),
            lockfile: BundlerValue::from_yaml(map.get("lockfile")),
        }),
        serde_yaml::Value::Null => Ok(BundlerConfig::default()),
        other => Err(serde::de::Error::custom(format!(
            "`bundler:` must be a mapping, got {}",
            describe_value(&other)
        ))),
    }
}

/// `rbs_collection:` — same `fetch`-then-coerce contract as `bundler:`:
/// `auto_detect` is `== true`, `lockfile` is `nil`-or-`to_s`.
fn de_rbs_collection<'de, D>(d: D) -> Result<RbsCollectionConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    match value {
        serde_yaml::Value::Mapping(map) => Ok(RbsCollectionConfig {
            auto_detect: map.get("auto_detect") == Some(&serde_yaml::Value::Bool(true)),
            lockfile: map
                .get("lockfile")
                .filter(|v| !v.is_null())
                .map(ruby_to_s),
        }),
        serde_yaml::Value::Null => Ok(RbsCollectionConfig::default()),
        other => Err(serde::de::Error::custom(format!(
            "`rbs_collection:` must be a mapping, got {}",
            describe_value(&other)
        ))),
    }
}

/// `rigor_rs:` — rigor-rs's reserved namespace. The reference NEVER reads it,
/// so any shape it cannot use is simply absent rather than a load error.
fn de_rigor_rs<'de, D>(d: D) -> Result<RigorRsConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(d)?;
    let serde_yaml::Value::Mapping(map) = value else {
        return Ok(RigorRsConfig::default());
    };
    Ok(RigorRsConfig {
        ruby: map
            .get("ruby")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

/// A short name for a YAML value's shape, for load-error text.
fn describe_value(v: &serde_yaml::Value) -> &'static str {
    match v {
        serde_yaml::Value::Null => "null",
        serde_yaml::Value::Bool(_) => "a boolean",
        serde_yaml::Value::Number(_) => "a number",
        serde_yaml::Value::String(_) => "a string",
        serde_yaml::Value::Sequence(_) => "a sequence",
        serde_yaml::Value::Mapping(_) => "a mapping",
        serde_yaml::Value::Tagged(t)
            if tag_text(&t.tag, BIGNUM_TAG_PREFIX).is_some() =>
        {
            "a number"
        }
        serde_yaml::Value::Tagged(_) => "a tagged value",
    }
}

/// The top-level mapping keys present in a `.rigor.yml` document. Used to record
/// which keys were explicitly configured (vs defaulted) — whatever the value's
/// shape: a scalar (`paths: other`) or null is as declared as a list. A
/// non-mapping / broken document yields an empty set — treated as "nothing
/// explicit", which is the FP-safe direction for the audit.
#[cfg(test)]
fn top_level_keys(text: &str) -> std::collections::BTreeSet<String> {
    match serde_yaml::from_str::<serde_yaml::Value>(text) {
        Ok(serde_yaml::Value::Mapping(map)) => map
            .keys()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect(),
        _ => std::collections::BTreeSet::new(),
    }
}

/// Whether the document writes `signature_paths:` with an explicit null value
/// (`signature_paths:` / `signature_paths: ~`) — the reference's `nil`, which
/// is "not configured" rather than an empty list.
#[cfg(test)]
fn signature_paths_is_null(text: &str) -> bool {
    match serde_yaml::from_str::<serde_yaml::Value>(text) {
        Ok(serde_yaml::Value::Mapping(map)) => {
            map.get("signature_paths").is_some_and(serde_yaml::Value::is_null)
        }
        _ => false,
    }
}

/// `Configuration::DISCOVERY_ORDER` — the cwd candidates `Config::load(None)`
/// probes in order; the first present wins outright (there is NO implicit
/// merge: a committed `.rigor.dist.yml` is composed only through an explicit
/// `includes:` list).
const DISCOVERY_ORDER: [&str; 2] = [".rigor.yml", ".rigor.dist.yml"];

/// A `.rigor.yml` load failure the reference dies on (`Configuration.load`
/// raising inside a CLI command): `code` is the exit status — `64`
/// (`EXIT_USAGE`, the `rescue ConfigurationError` surface — bad YAML, a
/// non-mapping document, an `includes:` miss/directory/unreadable, a YAML
/// alias or disallowed class, a NUL key, a config path that is a directory or
/// unreadable, a cycle) or `1` (an uncaught `ArgumentError`/`NoMethodError`/
/// `TypeError` upstream, e.g. an unknown `~user` or a non-mapping coercion
/// crash). `message` is the `rigor:` line body.
#[derive(Debug)]
pub struct LoadFailure {
    pub message: String,
    pub code: u8,
}

impl LoadFailure {
    /// `rigor: <message>` on stderr — the reference dispatcher's
    /// `rescue ConfigurationError` line — and the exit status to propagate.
    pub fn report(&self) -> std::process::ExitCode {
        eprintln!("rigor: {}", self.message);
        std::process::ExitCode::from(self.code)
    }
}

/// What reading a `.rigor.yml` actually found — the three outcomes a caller
/// must distinguish.
///
/// The distinction matters for a LONG-LIVED reader (the LSP): **absent** is
/// the normal case — the defaults genuinely ARE the configuration — while
/// **fatal** is a config the user wrote but the reference would die on,
/// where adopting the defaults would silently drop their `disable:` list
/// mid-edit; the last good config keeps serving.
pub enum ConfigRead {
    /// Read, includes-resolved, and parsed.
    Parsed(Box<Config>),
    /// Nothing at that path (the reference's `File.exist?` gate). `.rigor.yml`
    /// is optional, so this is the normal case; the payload names the path
    /// for a caller that wants to report it.
    Absent(#[allow(dead_code)] String),
    /// The reference dies loading this config — see [`LoadFailure`].
    Fatal(LoadFailure),
}

impl Config {
    /// The path `Configuration.load(nil)` would read — the first
    /// `DISCOVERY_ORDER` candidate that exists — or `None` (defaults). A
    /// public mirror of `Configuration.discover` for labels and the LSP.
    #[must_use]
    pub fn discover() -> Option<std::path::PathBuf> {
        DISCOVERY_ORDER
            .iter()
            .map(Path::new)
            .find(|p| p.exists())
            .map(Path::to_path_buf)
    }

    /// Read the config at `path` WITHOUT deciding what to do about a failure —
    /// the shared loader behind [`Config::load`] (which reports fatal loads
    /// like the reference's dispatcher) and the LSP's reload (which keeps the
    /// last good config). Prints nothing itself, so the caller owns the
    /// channel and the wording.
    ///
    /// Two gates, in the reference's order: `File.exist?(path)` on the RAW
    /// spelling (a leading `~` is never expanded, `..` resolves through the
    /// OS — symlinks honoured), then `File.absolute_path(path)` for the file
    /// actually read (a leading `~`/`~user` stays LITERAL since
    /// `91c86cac8` — `..` folded LEXICALLY, so `lnk/../x.yml` reads the
    /// lexical parent even when `lnk` points elsewhere).
    #[must_use]
    pub fn read(path: &Path) -> ConfigRead {
        if !path.exists() {
            return ConfigRead::Absent(format!("no such file or directory — {}", path.display()));
        }
        let absolute = crate::conformance_gate::expand_path(path);
        if path.is_dir() {
            return ConfigRead::Fatal(usage_failure(format!(
                "config path is a directory: {}",
                absolute.display()
            )));
        }
        let mut includes_seen = false;
        let merged = match load_with_includes(
            &absolute,
            &std::collections::BTreeSet::new(),
            &mut includes_seen,
        ) {
            Ok(m) => m,
            Err(f) => return ConfigRead::Fatal(f),
        };
        // `Configuration#initialize`'s value coercions, in the reference's own
        // raise order (configuration.rb:498-561) — a rejected `cache:`/`plugins_io:`
        // `Hash#merge` or `Integer()`/`to_sym`/`Dependencies.from_h` failure is
        // an uncaught exception upstream (exit 1), while the `ConfigurationError`
        // family is the `rigor: <msg>` + exit 64 surface. All fire before the
        // unknown-key pass, before plugins load, and before any analysis —
        // the run emits NO diagnostic rows for any of them (issue #157).
        if let Err(f) = validate_config_values(&merged) {
            return ConfigRead::Fatal(f);
        }
        // Upstream keeps EVERY parsed key in `data` (objects, not just
        // strings) and renders `data.keys.map(&:to_s)` for unknown_keys —
        // `1: one` warns `` `1` `` and loads. serde_yaml would instead die
        // `invalid type: integer `1`, expected field identifier` inside
        // `from_value`. Coerce non-String keys to their `to_s` up front so
        // they take the same unknown-key path. Compute unknown_keys BEFORE
        // stringifying so distinct keys with one `to_s` stay distinct, and
        // keep duplicates in the reference's sorted order.
        let unknown_keys = {
            let mut keys: Vec<String> = merged
                .keys()
                .map(ruby_to_s)
                .filter(|k| !Config::KNOWN_KEYS.contains(&k.as_str()))
                .collect();
            keys.sort();
            keys
        };
        let merged = stringify_top_level_keys(merged);
        let mut cfg: Config = match serde_yaml::from_value(serde_yaml::Value::Mapping(merged.clone()))
        {
            Ok(c) => c,
            // The per-key coercions accept every shape (Ruby's `Array()` /
            // `fetch`/`==` semantics), so a document that survived YAML
            // parsing reaches here only through a loader bug.
            Err(e) => {
                return ConfigRead::Fatal(LoadFailure {
                    message: format!("{}: invalid config: {e}", absolute.display()),
                    code: 64,
                })
            }
        };
        cfg.present_keys = merged
            .keys()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect();
        cfg.unknown_keys = unknown_keys;
        if includes_seen {
            // `includes:` is a load-time directive upstream — `delete`d before
            // merge so it never reaches `unknown_keys` (it IS a known key, so
            // recording it only feeds `declares_key`).
            cfg.present_keys.insert("includes".to_string());
        }
        cfg.signature_paths_null = merged
            .get("signature_paths")
            .is_some_and(serde_yaml::Value::is_null);
        cfg.base_dir = absolute.parent().map(Path::to_path_buf);
        cfg.source_path = Some(path.to_path_buf());
        cfg.parity_text_ok = crate::conformance_gate::config_text_ok(
            &std::fs::read_to_string(&absolute).unwrap_or_default(),
        );
        ConfigRead::Parsed(Box::new(cfg))
    }

    /// Load the config, exactly as `Configuration.load` does: `explicit`
    /// names the file (`File.exist?` first — a missing or `~`-led path uses
    /// the DEFAULTS, silently); `None` follows [`Self::discover`]'s
    /// `.rigor.yml` → `.rigor.dist.yml` order, defaults when neither exists.
    /// A file the reference dies on surfaces as [`LoadFailure`] instead of
    /// the defaults — the port's `rigor: <message>` + exit status mirror the
    /// dispatcher's `rescue ConfigurationError`.
    pub fn load(explicit: Option<&Path>) -> Result<Config, LoadFailure> {
        let path = match explicit {
            Some(p) => p.to_path_buf(),
            None => match Config::discover() {
                Some(p) if p.is_dir() => {
                    return Err(usage_failure(format!(
                        "config path is a directory: {}",
                        p.display()
                    )))
                }
                Some(p) => p,
                None => return Ok(Config::default()),
            },
        };
        match Config::read(&path) {
            ConfigRead::Parsed(cfg) => Ok(*cfg),
            // A race — the file vanished between `exist?` and the read — lands
            // here; upstream's `File.exist?` gate already answered with the
            // defaults either way.
            ConfigRead::Absent(_) => Ok(Config::default()),
            ConfigRead::Fatal(f) => Err(f),
        }
    }

    /// Parse YAML text, warning and falling back to default on a parse error.
    /// Records the file's top-level keys ([`Config::present_keys`]) so the config
    /// audit can tell an explicitly-configured key from a defaulted one.
    ///
    /// **Test-only** since [`Config::read`] took the load path over: production
    /// reads a PATH (only there can absent be told from malformed) and owns its
    /// own warning channel — the LSP's is `window/showMessage`, not stderr.
    /// Inlined `includes:` are a load-pipeline concern [`Config::read`] owns;
    /// this helper parses a single document exactly as written.
    #[cfg(test)]
    pub(crate) fn parse_or_warn(text: &str, label: &str) -> Config {
        match serde_yaml::from_str::<Config>(text) {
            Ok(mut cfg) => {
                cfg.present_keys = top_level_keys(text);
                cfg.unknown_keys = cfg
                    .present_keys
                    .iter()
                    .filter(|k| !Config::KNOWN_KEYS.contains(&k.as_str()))
                    .cloned()
                    .collect();
                cfg.signature_paths_null = signature_paths_is_null(text);
                cfg
            }
            Err(e) => {
                eprintln!("rigor: ignoring malformed config {label}: {e}");
                Config::default()
            }
        }
    }

    /// The reference's full `Configuration::KNOWN_KEYS` — every top-level key a
    /// conforming `.rigor.yml` may carry (its `DEFAULTS` keys + `includes` + the
    /// reserved namespaces), dumped verbatim from the pinned reference. This is
    /// deliberately the REFERENCE's superset, not rigor-rs's parsed subset: a
    /// key the reference owns but rigor-rs does not parse (`severity_overrides`,
    /// `libraries`, …) is a REAL key that must never be warned about. Doubles as
    /// the did-you-mean dictionary. `rigor_rs` is the reserved namespace (ADR-99
    /// / ADR-0036) — known by construction, so the reserved-namespace exemption
    /// is inherent.
    pub const KNOWN_KEYS: [&'static str; 26] = [
        "target_ruby",
        "core_root",
        "paths",
        "exclude",
        "plugins",
        "disable",
        "libraries",
        "signature_paths",
        "lsp",
        "pre_eval",
        "baseline",
        "fold_platform_specific_paths",
        "parameter_inference",
        "effects",
        "cache",
        "plugins_isolation",
        "plugins_io",
        "severity_profile",
        "severity_overrides",
        "bleeding_edge",
        "dependencies",
        "parallel",
        "bundler",
        "rbs_collection",
        "includes",
        "rigor_rs",
    ];

    /// Top-level keys the loaded file carried that no implementation owns —
    /// not a [`Self::KNOWN_KEYS`] entry (which includes the reserved
    /// namespaces). The reference records these on `Configuration#unknown_keys`
    /// at load time and `ConfigAudit` turns each into a warning; the archetypal
    /// case is a typo (`excludee:` for `exclude:`) that the loader drops in
    /// silence. Top level only, deliberately (nested unknowns are the schema
    /// tier's job — ADR-99). Empty for every conforming config.
    #[must_use]
    pub fn unknown_keys(&self) -> Vec<&str> {
        self.unknown_keys.iter().map(String::as_str).collect()
    }

    /// The coerced `bleeding_edge:` selector (reference
    /// `Configuration#coerce_bleeding_edge`): an unrecognized shape degrades to
    /// `None` rather than erroring (the reference raises; config here never
    /// aborts a run — the audit surface owns misconfiguration complaints).
    #[must_use]
    pub fn bleeding_edge_selector(&self) -> BleedingEdgeSelector {
        match &self.bleeding_edge {
            serde_yaml::Value::Bool(true) => BleedingEdgeSelector::All { except: Vec::new() },
            serde_yaml::Value::Sequence(ids) => BleedingEdgeSelector::List(
                ids.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            ),
            serde_yaml::Value::Mapping(m) => {
                let all = m
                    .get(serde_yaml::Value::String("all".into()))
                    .and_then(serde_yaml::Value::as_bool)
                    .unwrap_or(false);
                if all {
                    let except = m
                        .get(serde_yaml::Value::String("except".into()))
                        .and_then(|v| v.as_sequence())
                        .map(|seq| {
                            seq.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
                        })
                        .unwrap_or_default();
                    BleedingEdgeSelector::All { except }
                } else {
                    BleedingEdgeSelector::None
                }
            }
            _ => BleedingEdgeSelector::None,
        }
    }

    /// ADR-47 WD5 amendment (#1692) — `target_ruby:` read as a user statement
    /// about the runtime: the configured version when the user set it
    /// explicitly, `None` when it is the default or `"latest"`.
    #[must_use]
    pub fn stated_runtime_ruby(&self) -> Option<String> {
        if !self.present_keys.contains("target_ruby") || self.target_ruby.is_null() {
            return None;
        }
        let value = self.coerced_target_ruby()?;
        (value != "latest").then_some(value)
    }

    /// Issue #2727 — the `lsp.inlay_hints:` switches, keyed by the wire kind
    /// name (`variable_types` -> `variableTypes`), only the kinds the file set.
    #[allow(dead_code)]
    #[must_use]
    pub fn lsp_inlay_hints(&self) -> std::collections::BTreeMap<String, bool> {
        let mut out = std::collections::BTreeMap::new();
        let serde_yaml::Value::Mapping(section) = &self.lsp else { return out };
        let Some(serde_yaml::Value::Mapping(hints)) =
            section.get(serde_yaml::Value::String("inlay_hints".into()))
        else {
            return out;
        };
        for (kind, enabled) in hints {
            let Some(kind) = kind.as_str() else { continue };
            let Some(enabled) = enabled.as_bool() else { continue };
            let mut parts = kind.split('_');
            let head = parts.next().unwrap_or_default();
            let mut wire = head.to_string();
            for part in parts {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    wire.extend(first.to_uppercase());
                    wire.extend(chars);
                }
            }
            out.insert(wire, enabled);
        }
        out
    }

    /// ADR-103 WD13 / WD15 — whether effect collection runs. Since v0.5.0 an
    /// absent `effects:` key reads as `effects: {}` (on); only a written
    /// `effects: false` turns it off.
    #[allow(dead_code)]
    #[must_use]
    pub fn effects_enabled(&self) -> bool {
        !matches!(self.effects, serde_yaml::Value::Bool(false))
    }

    /// Whether the configuration writes an `effects:` block itself (any body
    /// but `false`), as opposed to collecting only because the key is absent
    /// and the default filled it (#3676).
    #[allow(dead_code)]
    #[must_use]
    pub fn effects_written(&self) -> bool {
        self.present_keys.contains("effects")
            && !matches!(self.effects, serde_yaml::Value::Bool(false))
    }

    /// ADR-103 WD16 item 4 — whether the editor (`rigor lsp`) collects
    /// effects; false unless the `effects:` block writes `lsp: true`.
    #[allow(dead_code)]
    #[must_use]
    pub fn effects_lsp(&self) -> bool {
        let serde_yaml::Value::Mapping(effects) = &self.effects else { return false };
        matches!(
            effects.get(serde_yaml::Value::String("lsp".into())),
            Some(serde_yaml::Value::Bool(true))
        )
    }

    /// ADR-103 WD14 / #383 — whether author-declared effect envelopes are
    /// checked. Defaults to true whenever collection is on; `check: false`
    /// disables it.
    #[allow(dead_code)]
    #[must_use]
    pub fn effects_check(&self) -> bool {
        if !self.effects_enabled() {
            return false;
        }
        let serde_yaml::Value::Mapping(effects) = &self.effects else { return true };
        !matches!(
            effects.get(serde_yaml::Value::String("check".into())),
            Some(serde_yaml::Value::Bool(false))
        )
    }

    /// The coerced `severity_profile:` value (ADR-8, reference
    /// `Configuration#severity_profile` / `SeverityProfile::VALID_PROFILES`).
    /// A string naming one of the three profiles maps to it; anything else —
    /// absent/`null`, a non-string value, or an unrecognized name — degrades
    /// to [`crate::severity::Profile::default`] (`balanced`). The reference
    /// RAISES on an invalid value; rigor-rs's config layer never aborts a run
    /// on a bad `.rigor.yml` value (the same convention
    /// [`Self::bleeding_edge_selector`] documents) — a typo'd profile name
    /// silently runs `balanced` rather than crashing the CLI.
    ///
    /// `#[allow(dead_code)]`: not yet called from the diagnostic pipeline —
    /// wiring severity resolution into the runner is a later step (see the
    /// [`crate::severity`] module doc comment); exercised by this module's
    /// own unit tests today.
    #[must_use]
    #[allow(dead_code)]
    pub fn severity_profile(&self) -> crate::severity::Profile {
        self.severity_profile
            .as_str()
            .and_then(crate::severity::Profile::from_str)
            .unwrap_or_default()
    }

    /// The coerced `severity_overrides:` map (ADR-8, reference
    /// `Configuration#severity_overrides`), as an ordered list of (rule-or-family,
    /// severity) pairs ready for [`crate::severity::resolve`]'s `overrides`
    /// parameter.
    ///
    /// Each mapping entry's key is stringified (accepting the family
    /// shorthand, e.g. `call:`, as well as a full rule id) and its value must
    /// parse as one of `error` | `warning` | `info` | `off`
    /// ([`crate::severity::ResolvedSeverity::from_str`]). An entry that fails
    /// either check is DROPPED rather than failing the whole map or the run —
    /// same degrade-don't-abort convention as [`Self::severity_profile`].
    ///
    /// YAML TRAP (reference divergence, verified empirically against this
    /// crate's actual parser): the reference's Ruby YAML loader (Psych,
    /// YAML 1.1 core schema) folds a BARE `off` scalar to the boolean
    /// `false` (also `on`/`no`/`yes`, case-insensitively), so the reference
    /// raises with a "quote it" hint unless the author writes `call: "off"`.
    /// `serde_yaml` 0.9 (the crate this loader actually uses, backed by
    /// `unsafe-libyaml`) implements YAML 1.2's Core Schema instead: ONLY
    /// `true`/`false` (case-insensitive) fold to booleans — `off`/`on`/
    /// `yes`/`no` parse as plain strings. The LOAD path closes that gap
    /// (issue #253): [`Self::read`]'s per-file pass flips a bare boolean
    /// severity to `Value::Bool`, so `Config::read`/`Config::load` die with
    /// the reference's `a YAML boolean` error exactly. This direct-parse
    /// getter still sees the un-flipped serde read, so for a
    /// `serde_yaml::from_str`/`parse_or_warn` construction (the tests) a bare
    /// `off` resolves correctly WITHOUT quoting; quoting it also still works
    /// (a string either way). What DOES fold to
    /// [`serde_yaml::Value::Bool`] on either path — and is dropped like any
    /// other invalid entry, since `"true"`/`"false"` are not
    /// [`crate::severity::ResolvedSeverity`] spellings — is the literal word
    /// `true` or `false` as a value (e.g. a stray `call: false`).
    ///
    /// Order: this preserves the source `.rigor.yml` mapping's iteration
    /// order (`serde_yaml::Mapping` is insertion-ordered), so an exact-id
    /// entry that happens to sort after its family entry still resolves
    /// correctly — [`crate::severity::resolve`]'s precedence is by exact-vs-family
    /// match, not by list position, so the order here is for determinism /
    /// display only, not correctness.
    ///
    /// `#[allow(dead_code)]`: see [`Self::severity_profile`]'s note.
    #[must_use]
    #[allow(dead_code)]
    pub fn severity_overrides(&self) -> Vec<(String, crate::severity::ResolvedSeverity)> {
        let serde_yaml::Value::Mapping(map) = &self.severity_overrides else {
            return Vec::new();
        };
        map.iter()
            .filter_map(|(k, v)| {
                let key = k.as_str()?.to_string();
                let sev = v.as_str().and_then(crate::severity::ResolvedSeverity::from_str)?;
                Some((key, sev))
            })
            .collect()
    }

    /// Issue #476 — the `severity_overrides:` keys as the reference's config
    /// audit reads them (`configuration.severity_overrides.keys`):
    /// `coerce_severity_overrides` builds a Hash of `k.to_s`, so `1:` names
    /// `"1"`, `~:` names `""`, `true:` names `"true"`, and two keys with one
    /// `to_s` collapse at the FIRST one's position. The keys are Psych-typed
    /// since issue #156 (`0o17` a String, `15` an Integer, `!!float 1e3` the
    /// Float `1000.0`, a `<<`-merged key its loaded scalar), so each scalar
    /// key names its own Ruby `to_s`. A collection key (`[a, b]:`) is left
    /// out: its `to_s` is an `inspect` the port renders only approximately.
    #[must_use]
    pub fn severity_override_key_names(&self) -> Vec<String> {
        use serde_yaml::Value;
        let Value::Mapping(map) = &self.severity_overrides else {
            return Vec::new();
        };
        let mut out: Vec<String> = Vec::new();
        for k in map.keys() {
            if matches!(untag(k), Value::Sequence(_) | Value::Mapping(_)) {
                continue;
            }
            let name = ruby_to_s(k);
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    /// Whether `paths:` was EXPLICITLY declared in the loaded `.rigor.yml` (vs.
    /// left to the `["lib"]` default). `baseline drift`/`prune` use this to tell
    /// a real, user-declared analysis scope from the implicit default: with no
    /// positional roots AND no declared `paths:`, an audit against a non-empty
    /// baseline has no meaningful scope and would mislead (every out-of-default
    /// bucket falsely reads as cleared), so those commands refuse instead. Always
    /// `false` for `Config::default` / a direct `serde_yaml::from_str` (only
    /// [`Config::load`] populates `present_keys`).
    #[must_use]
    pub fn paths_explicitly_declared(&self) -> bool {
        self.present_keys.contains("paths")
    }

    /// Whether `key` was written at the top level of the loaded config file
    /// (issue #129: the `conforms-to` scan stands down when the file names a
    /// load-set input rigor-rs does not mirror, e.g. `libraries:`).
    #[must_use]
    pub fn declares_key(&self, key: &str) -> bool {
        self.present_keys.contains(key)
    }

    /// The `signature_paths:` entries when the key was EXPLICITLY configured, or
    /// `None` when it was left to the `["sig"]` default. The config audit only
    /// warns on explicit paths — an absent (auto-detected) `sig/` is a normal
    /// setup, not a misconfiguration — mirroring the reference, whose
    /// `Configuration#signature_paths` is `nil` when unset.
    #[must_use]
    pub fn explicit_signature_paths(&self) -> Option<&[String]> {
        (self.present_keys.contains("signature_paths") && !self.signature_paths_null)
            .then_some(self.signature_paths.as_slice())
    }

    /// Whether the project has at least one project signature root
    /// (`Environment.project_signature_roots`): the explicit `signature_paths:`
    /// when given and non-nil, else the auto-detected `<root>/sig` when that
    /// directory exists.
    #[must_use]
    pub fn has_project_signature_roots(&self, root: &Path) -> bool {
        if let Some(entries) = self.explicit_signature_paths() {
            return !entries.is_empty();
        }
        root.join("sig").is_dir()
    }

    /// The explicitly-configured `rbs_collection.lockfile` path, if any. `None`
    /// means auto-detection (finding nothing is normal, so it is not audited).
    #[must_use]
    pub fn rbs_collection_lockfile(&self) -> Option<&str> {
        self.rbs_collection.lockfile.as_deref()
    }

    /// The `libraries:` entries as configured (`Array()`-coerced at load).
    #[must_use]
    pub fn libraries(&self) -> &[String] {
        &self.libraries
    }

    /// The `disable:` tokens, for the config audit's inert-rule-token check.
    #[must_use]
    pub fn disable_tokens(&self) -> &[String] {
        &self.disable
    }

    /// The expanded `disable:` matcher, reusing the SAME rule-token expansion as
    /// inline `# rigor:disable` (single source of truth in `rigor-rules`). The
    /// `internal-error` sentinel is never matched by it.
    #[must_use]
    pub fn disable_matcher(&self) -> SuppressSet {
        SuppressSet::from_tokens(&self.disable)
    }

    /// The effective baseline path from `.rigor.yml`'s `baseline:` key, or
    /// `None` when absent / `null` / `false` (ADR-22 WD2: presence of the file
    /// on disk alone never activates it — config or `--baseline` must name it).
    #[must_use]
    pub fn baseline_path(&self) -> Option<String> {
        match &self.baseline {
            serde_yaml::Value::String(s) => Some(s.clone()),
            _ => None, // null / false / absent / non-string → no baseline
        }
    }

    /// The project's own RBS signature directories from `signature_paths:`
    /// (ADR-0033), in the spelling the reference stores: a DECLARED entry was
    /// `File.expand_path`'d against its file's directory at load time (issue
    /// #158 — `--config conf/custom.yml`'s `sig` is `<cwd>/conf/sig`), while
    /// the `["sig"]` default was never in a file and stays cwd-relative. An
    /// entry naming a non-existent directory is inert — ingestion skips
    /// it — so the default costs nothing when a project ships no signatures.
    #[must_use]
    pub fn signature_dirs(&self) -> Vec<std::path::PathBuf> {
        self.signature_paths
            .iter()
            .map(std::path::PathBuf::from)
            .collect()
    }

    /// The configured `core_root:` directory (already absolute), or `None`.
    #[must_use]
    pub fn core_root(&self) -> Option<&str> {
        self.core_root.as_str()
    }

    /// `Environment::CoreRoot.validate!` (upstream v0.4.7, #2517): the
    /// configured core must exist, be a readable directory and hold at least
    /// one `**/*.rbs`; otherwise the run stops with `rigor: <message>` and
    /// exit 64 rather than analysing against a different core.
    pub fn validate_core_root(&self) -> Result<Option<std::path::PathBuf>, String> {
        let Some(raw) = self.core_root() else {
            return Ok(None);
        };
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
        let abs = lexical_absolute(Path::new(raw), &cwd);
        let reason = if !abs.exists() {
            Some("does not exist")
        } else if !abs.is_dir() {
            Some("is not a directory")
        } else if std::fs::read_dir(&abs).is_err() {
            Some("is not readable")
        } else if !has_rbs(&abs) {
            Some("contains no .rbs signature file")
        } else {
            None
        };
        let shown = ruby_inspect(&serde_yaml::Value::String(abs.to_string_lossy().into_owned()));
        if let Some(r) = reason {
            return Err(format!("core_root: {shown} {r}"));
        }
        // `CoreRoot.reject_overlap!`: a core inside a signature root (or one
        // containing it) would load twice. The roots are the configured
        // `signature_paths:`, else `<cwd>/sig` when it is a directory.
        let roots: Vec<String> = if self.present_keys.contains("signature_paths")
            && !self.signature_paths_null
        {
            self.signature_paths.clone()
        } else {
            let sig = cwd.join("sig");
            if sig.is_dir() {
                vec![sig.to_string_lossy().into_owned()]
            } else {
                Vec::new()
            }
        };
        let with_slash = |p: &Path| format!("{}/", core_root_real_path(p).to_string_lossy());
        let core = with_slash(&abs);
        for path in roots {
            let root = with_slash(&lexical_absolute(Path::new(&path), &cwd));
            if core.starts_with(&root) || root.starts_with(&core) {
                return Err(format!(
                    "core_root: {shown} overlaps the signature path {}, so its signatures would \
                     load twice; move the core outside the project's signature paths",
                    ruby_inspect(&serde_yaml::Value::String(path))
                ));
            }
        }
        Ok(Some(abs))
    }

    /// The `rbs collection` gem dirs discovered under `rbs_collection.lock.yaml`
    /// (ADR-0034) for a project rooted at `project_root`.
    #[must_use]
    pub fn collection_signature_dirs(&self, project_root: &Path) -> Vec<std::path::PathBuf> {
        let lock = crate::bundler::locked_gems_quiet(&self.bundler, project_root);
        self.collection_signature_dirs_for(project_root, &lock)
    }

    /// Upstream v0.4.7 (#2441, `ProjectPathGems.names`): the locked gems a
    /// `PATH` stanza locks from a directory the run analyses.
    fn project_path_gems(&self, project_root: &Path, lock: &crate::bundler::Lock) -> std::collections::BTreeSet<String> {
        let excludes = crate::exclude_set_at(self, project_root);
        match lock {
            crate::bundler::Lock::Parsed(locked) => {
                crate::rbs_collection::project_path_gems(project_root, locked, &self.paths, &excludes)
            }
            // The pre-#171 reader: the auto-detected file only.
            crate::bundler::Lock::Unmodelled
                if self.bundler.auto_detect && self.bundler.lockfile == BundlerValue::Unset =>
            {
                crate::rbs_collection::legacy_project_path_gems(project_root, &self.paths, &excludes)
            }
            crate::bundler::Lock::Unmodelled => std::collections::BTreeSet::new(),
        }
    }

    fn collection_signature_dirs_for(
        &self,
        project_root: &Path,
        lock: &crate::bundler::Lock,
    ) -> Vec<std::path::PathBuf> {
        // Upstream v0.4.7 (#2441): the project's own `path:` gems skip their
        // collection copy; issue #170: so do the libraries and vendored gems
        // the run already loads (`collection_skip_gem_names`).
        let mut skip = self.project_path_gems(project_root, lock);
        skip.extend(crate::rbs_collection::skipped_gem_names(
            &self.libraries,
            self.rbs_collection.lockfile.as_deref().map(Path::new),
            project_root,
            self.rbs_collection.auto_detect,
        ));
        crate::rbs_collection::discover_skipping(
            self.rbs_collection.lockfile.as_deref().map(Path::new),
            project_root,
            self.rbs_collection.auto_detect,
            &skip,
        )
    }

    /// Issue #129 / #157: whether the reference's Prism accepts this
    /// `target_ruby:`. Reachable only for a load-validated config (the format
    /// check is [`coerce_target_ruby`], at load), so `false` means exactly
    /// "Prism rejects this version" — the lone `configuration-error` row
    /// [`Self::target_ruby_failure`] carries.
    #[must_use]
    pub fn target_ruby_supported(&self) -> bool {
        self.coerced_target_ruby()
            .is_none_or(|s| prism_accepts_target(&s))
    }

    /// `Runner#validate_target_ruby`'s failure message — `Some` iff
    /// `target_ruby:` is present, format-valid, and outside this Prism build's
    /// supported set (`3.3`/`3.4`/`3.5`/`4.0`/`4.1`/`latest` at the pin). The
    /// run then emits this single `configuration-error` row and NOTHING else
    /// (no expansion errors, no plugin rows, no analysis — issue #157).
    #[must_use]
    pub fn target_ruby_failure(&self) -> Option<String> {
        let s = self.coerced_target_ruby()?;
        if prism_accepts_target(&s) {
            return None;
        }
        Some(format!(
            "target_ruby {s:?} is not supported by this Rigor build \
             (Prism accepts 3.3.0 and newer). Set target_ruby to your project's \
             Ruby version (>= 3.3.0) — read it from Gemfile.lock's `RUBY \
             VERSION` or .ruby-version. (Prism: invalid version: {s})"
        ))
    }

    /// The `target_ruby:` value coerced the reference's way (`to_s` — YAML's
    /// `3.4` float reads `"3.4"`), or `None` when the key is absent (upstream
    /// defaults to `"4.0"`).
    fn coerced_target_ruby(&self) -> Option<String> {
        if self.target_ruby.is_null() && !self.present_keys.contains("target_ruby") {
            return None;
        }
        Some(ruby_to_s(&self.target_ruby))
    }

    /// Issue #129: whether the config text passed the environment-parity
    /// subset (see [`crate::conformance_gate::config_text_ok`]).
    #[must_use]
    pub fn parity_text_ok(&self) -> bool {
        self.parity_text_ok
    }

    /// `Configuration#config_display_path`: `.rigor.yml` (`DEFAULT_PATH`)
    /// when no file was read, else the file's absolute path relative to the
    /// cwd. Only a relative path without `..` is reconstructed exactly (the
    /// reference relativizes `File.absolute_path` against `Dir.pwd`, which
    /// may differ by symlinks); `None` means "not provably the same".
    #[must_use]
    pub fn config_display_path(&self) -> Option<String> {
        let Some(path) = &self.source_path else {
            return Some(".rigor.yml".to_string());
        };
        if path.is_absolute() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for c in path.components() {
            match c {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(n) => parts.push(n.to_str()?.to_string()),
                _ => return None,
            }
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join("/"))
    }

    /// The directory relative `signature_paths:` / `paths:` resolve against
    /// in the reference, when it is not the cwd.
    #[must_use]
    pub fn config_base_dir(&self) -> Option<&Path> {
        self.base_dir.as_deref()
    }

    /// The `plugins:` list normalized to `Plugin::Loader#normalise_entry`
    /// entries — a bare String is a gem name; a Hash stringifies its keys
    /// (`k.to_s`) and reads `gem` (or `id` when `gem` is nil-or-false —
    /// Ruby's `||`), `config` (nil-or-false folds to `{}`), and `enabled`
    /// (only the literal `false` disables). Non-String/Hash entries were
    /// rejected at load by `coerce_plugin_entry`; they normalize to `gem:
    /// None` here so a `Config` built outside [`Self::read`] still walks the
    /// same ladder.
    #[must_use]
    pub fn plugin_entries(&self) -> Vec<PluginEntry> {
        self.plugins
            .iter()
            .enumerate()
            .map(|(index, raw)| match untag(raw) {
                serde_yaml::Value::String(g) => PluginEntry {
                    gem: Some(g.clone()),
                    id: serde_yaml::Value::Null,
                    config: serde_yaml::Value::Null,
                    enabled: true,
                    index,
                    raw: raw.clone(),
                },
                serde_yaml::Value::Mapping(m) => {
                    // `raw.to_h { |k, v| [k.to_s, v] }` upstream.
                    let get = |key: &str| {
                        m.iter()
                            .find(|(k, _)| ruby_to_s(k) == key)
                            .map(|(_, v)| v.clone())
                    };
                    let falsy = |v: &serde_yaml::Value| {
                        matches!(untag(v), serde_yaml::Value::Null | serde_yaml::Value::Bool(false))
                    };
                    let gem_v = get("gem").filter(|v| !falsy(v)).or_else(|| get("id"));
                    let gem = match gem_v.as_ref().map(untag) {
                        Some(serde_yaml::Value::String(s)) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    };
                    PluginEntry {
                        gem,
                        id: get("id").unwrap_or(serde_yaml::Value::Null),
                        config: get("config").unwrap_or(serde_yaml::Value::Null),
                        // `enabled: string_keyed["enabled"] != false` —
                        // ONLY the literal `false` disables; `nil`/`~` (or
                        // any truthy value) leaves the entry enabled.
                        enabled: !matches!(
                            get("enabled").as_ref().map(untag),
                            Some(serde_yaml::Value::Bool(false))
                        ),
                        index,
                        raw: raw.clone(),
                    }
                }
                other => PluginEntry {
                    gem: None,
                    id: serde_yaml::Value::Null,
                    config: serde_yaml::Value::Null,
                    enabled: true,
                    index,
                    raw: other.clone(),
                },
            })
            .collect()
    }

    /// Reference v0.4.4 `ConfigAudit.configured_plugin_ids` (#1953): the
    /// manifest id of every `plugins:` entry, or `None` when one cannot be
    /// known without loading it. An explicit truthy `id:` is the id; a
    /// bundled gem's id is its name minus `rigor-`; any other entry (a
    /// third-party gem without `id:`) turns the check off. An
    /// `enabled: false` entry still counts.
    #[must_use]
    pub fn configured_plugin_ids(&self) -> Option<Vec<String>> {
        let mut ids: Vec<String> = Vec::new();
        for raw in &self.plugins {
            let (id, gem) = match untag(raw) {
                serde_yaml::Value::Mapping(m) => {
                    let get = |key: &str| {
                        m.iter()
                            .find(|(k, _)| ruby_to_s(k) == key)
                            .map(|(_, v)| untag(v).clone())
                    };
                    let id = get("id").filter(|v| {
                        !matches!(v, serde_yaml::Value::Null | serde_yaml::Value::Bool(false))
                    });
                    (id, get("gem").map(|v| ruby_to_s(&v)).unwrap_or_default())
                }
                other => (None, ruby_to_s(other)),
            };
            let resolved = if let Some(id) = id {
                ruby_to_s(&id)
            } else if BUNDLED_PLUGIN_GEMS.contains(&gem.as_str()) {
                gem.strip_prefix("rigor-").unwrap_or(&gem).to_string()
            } else {
                return None;
            };
            if !ids.contains(&resolved) {
                ids.push(resolved);
            }
        }
        Some(ids)
    }

    /// `Plugin::Loader.load` for the port's plugin universe
    /// (issue #157, `loader.rb`): every `plugins:` entry names a GEM —
    /// `require_gem!` resolves `bundled_plugin_path(gem) || require(gem)`, so
    /// the engine's own `rigor-*` plugins take their packaged copy and any
    /// other name is a plain `require` that dies `cannot load such file --
    /// <gem>` unless the project's bundle provides it. rigor-rs ships ONE
    /// port-bundled plugin (`rigor-activesupport-core-ext`) and no Ruby load
    /// path, so for it the require "succeeds" (it activates), the other
    /// bundled `rigor-*` names follow their probe-verified load outcome
    /// (nested-`require` failures, the activerecord/rails-routes file-missing
    /// rows, the rbs-inline stderr warning), and every remaining name is the
    /// `could not load plugin gem` row.
    ///
    /// Post-require checks are mirrored for the plugins the port models:
    /// `lookup_plugin_class!` (an `id:` that names no registered id), the
    /// `appeared twice` duplicate-id row, and `manifest.validate_config` (the
    /// bundled manifests the port knows have closed schemas — `[]` for
    /// `activesupport-core-ext`, `[require_magic_comment]` for `rbs-inline`).
    /// The upstream `(loaded from <abs path>)` suffix is not reproduced: it
    /// embeds the reference checkout's plugin file path, which has no port
    /// equivalent.
    #[must_use]
    pub fn plugin_resolution(&self, project_root: &Path) -> PluginResolution {
        let mut res = PluginResolution::default();
        // manifest id → the gem name that first activated it — the
        // `appeared twice … (first via …, again via …)` payload.
        let mut seen_ids: std::collections::HashMap<&'static str, String> =
            std::collections::HashMap::new();
        for entry in self.plugin_entries() {
            // `normalise_entry`'s shape guard — unreachable for a `Config`
            // built by `read` (`coerce_plugin_entries` already exited 64),
            // kept so a test-built `Config` still walks the loader's ladder.
            if !matches!(
                untag(&entry.raw),
                serde_yaml::Value::String(_) | serde_yaml::Value::Mapping(_)
            ) {
                res.load_errors.push(PluginLoadRow::loader(format!(
                    "plugin entry #{} must be a String or Hash, got {}",
                    entry.index,
                    ruby_type_name(untag(&entry.raw))
                )));
                continue;
            }
            let Some(gem) = entry.gem else {
                res.load_errors.push(PluginLoadRow::loader(format!(
                    "plugin entry #{} must declare a non-empty `gem:` (or `id:`), got {}",
                    entry.index,
                    ruby_inspect(&entry.raw)
                )));
                continue;
            };
            // `next unless entry[:enabled]` — before the require, so a
            // disabled entry neither loads nor errors.
            if !entry.enabled {
                continue;
            }
            let gem_label = format!("{gem:?}");
            match resolve_plugin_gem(&gem) {
                ResolvedGem::Bundled(b) => {
                    let id = b.id;
                    // `lookup_plugin_class!` — `if entry[:id]`: a nil OR false
                    // id skips the check entirely and the entry resolves by
                    // the gem's single registration; any other non-String is
                    // `registered_for(<non-string>)` → nil → the row.
                    let id_ok = match untag(&entry.id) {
                        serde_yaml::Value::Null | serde_yaml::Value::Bool(false) => true,
                        serde_yaml::Value::String(s) => s == id,
                        _ => false,
                    };
                    if !id_ok {
                        res.load_errors.push(PluginLoadRow::loader(format!(
                            "plugin id {} (gem {gem_label}) did not register itself with Rigor::Plugin.register",
                            ruby_inspect(&entry.id)
                        )));
                        continue;
                    }
                    if let Some(first) = seen_ids.get(id) {
                        res.load_errors.push(PluginLoadRow::loader(format!(
                            "plugin id {id:?} appeared twice in configuration \
                             (first via {first:?}, again via {gem_label})"
                        )));
                        continue;
                    }
                    seen_ids.insert(id, gem.clone());
                    if let Some(message) =
                        plugin_config_error(id, &entry.config, b.config_schema)
                    {
                        res.load_errors.push(PluginLoadRow::loader(message));
                        continue;
                    }
                    (b.runtime)(&mut res, project_root, &entry.config);
                    // Only rigor-rs's OWN bundled plugin feeds the type
                    // environment; a reference-bundled one still "resolved"
                    // here (id/dup/config checks are uniform) but contributes
                    // nothing the port carries.
                    if b.port_bundled {
                        res.activated.push(id.to_string());
                    }
                }
                ResolvedGem::LoadFailure => {
                    res.load_errors.push(PluginLoadRow::loader(format!(
                        "could not load plugin gem {gem_label}: cannot load such file -- {}",
                        plugin_failed_feature(&gem)
                    )));
                }
            }
        }
        res
    }

    /// Every RBS signature directory to ingest for a project rooted at
    /// `project_root`: the `signature_paths:` dirs (ADR-0033) followed by the
    /// `rbs collection` gem dirs discovered under `rbs_collection.lock.yaml`
    /// (ADR-0034). Both tiers flow through the same authoritative ingestion path,
    /// so their classes are witnessed alike. Pass the process cwd (`"."`) as
    /// `project_root` — the same base config discovery uses.
    #[must_use]
    pub fn all_signature_dirs(&self, project_root: &Path) -> Vec<std::path::PathBuf> {
        let mut dirs = self.signature_dirs();
        dirs.extend(self.dependency_signature_dirs(project_root));
        dirs
    }

    /// [`Self::all_signature_dirs`] with no malformed-lockfile warning, for a
    /// caller that already emits the reference's lockfile parse count itself.
    #[must_use]
    pub fn all_signature_dirs_quiet(&self, project_root: &Path) -> Vec<std::path::PathBuf> {
        let mut dirs = self.signature_dirs();
        dirs.extend(self.dependency_signature_dirs_quiet(project_root));
        dirs
    }

    /// The signature directories the project's dependencies contribute
    /// beside `signature_paths:`: each bundle gem's own `sig/` (issue #171,
    /// `BundleSigDiscovery`) and the `rbs collection` gem dirs (ADR-0034).
    /// Both load eagerly upstream, in one sorted set with the project's own
    /// files, and neither is the project's `sig/` (issue #129).
    #[must_use]
    pub fn dependency_signature_dirs(&self, project_root: &Path) -> Vec<std::path::PathBuf> {
        self.dependency_signature_dirs_inner(project_root, true)
    }

    /// [`Self::dependency_signature_dirs`] without the lockfile warning.
    #[must_use]
    pub fn dependency_signature_dirs_quiet(&self, project_root: &Path) -> Vec<std::path::PathBuf> {
        self.dependency_signature_dirs_inner(project_root, false)
    }

    fn dependency_signature_dirs_inner(
        &self,
        project_root: &Path,
        warn: bool,
    ) -> Vec<std::path::PathBuf> {
        let lock = if warn {
            crate::bundler::locked_gems(&self.bundler, project_root)
        } else {
            crate::bundler::locked_gems_quiet(&self.bundler, project_root)
        };
        let mut dirs = crate::bundler::discover(&self.bundler, project_root, &lock)
            .map(|b| b.dirs)
            .unwrap_or_default();
        dirs.extend(self.collection_signature_dirs_for(project_root, &lock));
        dirs
    }

    /// The effective plugin id set for a project rooted at `project_root`: the
    /// `plugins:` entries that activate a port-bundled plugin
    /// ([`Self::plugin_resolution`]'s `activated`), plus (ADR-72) a bundled
    /// overlay for each locked gem whose RBS coverage is missing — no own
    /// bundle `sig/`, no `rbs collection` copy, not a project path gem —
    /// de-duplicated (an explicit entry is never double-added). With no
    /// lockfile this equals the activating `plugins:` entries.
    #[cfg(test)]
    #[must_use]
    pub fn effective_plugins(&self, project_root: &Path) -> Vec<String> {
        let (mut plugins, overlays) = self.effective_plugin_sets(project_root);
        plugins.extend(overlays);
        plugins
    }

    /// The effective plugin id set, split into the activating `plugins:`
    /// entries and the auto-detected ADR-72 overlays not already among them
    /// — the two load differently once a file stands down (issue #170).
    #[must_use]
    pub fn effective_plugin_sets(&self, project_root: &Path) -> (Vec<String>, Vec<String>) {
        self.effective_plugin_sets_inner(project_root, true)
    }

    /// [`Self::effective_plugin_sets`] without the lockfile warning.
    #[must_use]
    pub fn effective_plugin_sets_quiet(&self, project_root: &Path) -> (Vec<String>, Vec<String>) {
        self.effective_plugin_sets_inner(project_root, false)
    }

    fn effective_plugin_sets_inner(
        &self,
        project_root: &Path,
        warn: bool,
    ) -> (Vec<String>, Vec<String>) {
        let plugins = self.plugin_resolution(project_root).activated;
        let mut overlays: Vec<String> = Vec::new();
        let lock = if warn {
            crate::bundler::locked_gems(&self.bundler, project_root)
        } else {
            crate::bundler::locked_gems_quiet(&self.bundler, project_root)
        };
        let bundle = crate::bundler::discover(&self.bundler, project_root, &lock);
        let collection = self.collection_signature_dirs_for(project_root, &lock);
        let project_gems = self.project_path_gems(project_root, &lock);
        for overlay in crate::bundler::auto_detected_overlays(
            &self.bundler,
            project_root,
            &lock,
            bundle.as_ref(),
            &collection,
            &project_gems,
        ) {
            if !plugins.iter().any(|p| p == &overlay) && !overlays.contains(&overlay) {
                overlays.push(overlay);
            }
        }
        (plugins, overlays)
    }

    /// The `.rigor.yml` `rigor_rs.ruby` value (ADR-0036), if set — the config
    /// layer of the coverage-posture axis. `None` falls through to the context
    /// default during [`crate::ruby_mode::resolve`].
    #[must_use]
    pub fn ruby_config_value(&self) -> Option<&str> {
        self.rigor_rs.ruby.as_deref()
    }

}

/// Every gem `bundled_plugin_gem?` (reference `ConfigAudit`) accepts: the pin's
/// `plugins/<gem>/lib/<gem>.rb` files. A pin surface — the
/// `bundled_plugin_gems_match_the_pin` test diffs it against the submodule.
pub const BUNDLED_PLUGIN_GEMS: &[&str] = &[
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
];

/// One normalized `plugins:` entry — [`Config::plugin_entries`]' output, the
/// loader's `{gem:, id:, config:, enabled:}` shape.
#[derive(Debug)]
pub struct PluginEntry {
    /// `gem:` else `id:` when it is a non-empty String; `None` earns the
    /// `plugin entry #N must declare a non-empty 'gem:' (or 'id:')` row.
    pub gem: Option<String>,
    /// The `id:` value as written — `Null` when absent.
    pub id: serde_yaml::Value,
    /// The `config:` value as written — `Null` when absent; `nil`/`false`
    /// fold to `{}` upstream.
    pub config: serde_yaml::Value,
    /// `enabled:` — only the literal `false` disables.
    pub enabled: bool,
    /// Position within `plugins:` — the `#N` in `plugin entry #N …` rows.
    pub index: usize,
    /// The entry as written — `got {entry.inspect}` payload.
    pub raw: serde_yaml::Value,
}

impl PluginEntry {
    /// How a listing (`rigor plugins`, `rigor doctor`) names the entry: the
    /// gem name, or the raw entry's `inspect` when it declares none.
    pub fn display_name(&self) -> String {
        self.gem.clone().unwrap_or_else(|| ruby_inspect(&self.raw))
    }
}

/// A run-level row the reference's plugin machinery emits —
/// `plugin_loader.load-error` (entries that fail to resolve) or a plugin's
/// own `plugin.<id>.load-error` file-missing row. `severity_overrides:` DOES
/// reach them upstream (`SeverityStamp` covers the whole stream, #1985): a
/// `plugin_loader` row answers to its qualified id (`plugin_loader.load-error`),
/// its bare rule (`load-error`), or a family wildcard; a plugin's own row
/// only to its qualified id (`plugin.<id>.load-error`) or its `plugin.<id>`
/// family — so `plugin_loader: "off"` leaves the row at error while
/// `plugin_loader.load-error: "off"` drops it. `disable:` reaches only a
/// plugin's own row, by its qualified id or `plugin.<id>` (v0.4.4, #1953).
#[derive(Debug)]
pub struct PluginLoadRow {
    /// The qualified rule id text output prints (`[plugin_loader.load-error]`).
    pub rule_id: &'static str,
    /// The JSON emit strips this `family.` prefix back off `rule_id`, since
    /// the reference's `Diagnostic#rule` is the short id.
    pub source_family: &'static str,
    pub severity: rigor_rules::Severity,
    pub message: String,
}

impl PluginLoadRow {
    fn loader(message: String) -> Self {
        Self {
            rule_id: "plugin_loader.load-error",
            source_family: "plugin_loader",
            severity: rigor_rules::Severity::Error,
            message,
        }
    }
}

/// [`Config::plugin_resolution`]'s result: which port-bundled plugin ids
/// activated (the index's `plugin_bundle` input), the loader's `load_errors`
/// as ready-made rows (they lead the run-level rows upstream — ahead of
/// `pre-eval.*`), the plugin-emitted rows (which follow the whole per-file
/// stream), and any stderr lines the plugins print while loading
/// (`rigor-rbs-inline`'s missing-library warning).
#[derive(Debug, Default)]
pub struct PluginResolution {
    /// Manifest ids of the port-bundled plugins that activated, in entry
    /// order.
    pub activated: Vec<String>,
    /// `plugin_loader.load-error` rows in `plugins:` entry order.
    pub load_errors: Vec<PluginLoadRow>,
    /// Plugin-emitted rows — appended after the per-file stream upstream.
    pub emitted: Vec<PluginLoadRow>,
    /// Verbatim stderr lines (the `rigor-rbs-inline` warning).
    pub stderr: Vec<String>,
}

/// `require_gem!`'s outcome for one gem name — either it resolves to one of
/// the engine's bundled `rigor-*` plugins (`bundled_plugin_path` hit), or the
/// bare `require` fails with `cannot load such file`.
enum ResolvedGem {
    Bundled(BundledOutcome),
    LoadFailure,
}

/// A `bundled_plugin_path`-resolved plugin: its manifest `id`, the config
/// schema the port mirrors (`None` — schema not carried — skips
/// `validate_config` rather than guessing), the load-time side effects
/// reproduced (`runtime`, fed the raw `config:` value), and whether it feeds
/// the port's own index (only `rigor-activesupport-core-ext`).
struct BundledOutcome {
    id: &'static str,
    /// `(key, kind)` pairs of `manifest.config_schema` — kind is the
    /// manifest's `:string` / `:boolean` / `:integer` / `:array` / `:hash` /
    /// `:any` kind word.
    config_schema: Option<&'static [(&'static str, &'static str)]>,
    runtime: fn(&mut PluginResolution, &Path, &serde_yaml::Value),
    port_bundled: bool,
}

/// `bundled_plugin_path(gem)` for the pin's `plugins/` tree, then the require
/// outcome the reference observed for each name (probe-verified over all 39
/// bundled dirs).
///
/// The port-bundled plugin resolves by EXACT gem name
/// (`rigor-activesupport-core-ext`) — a bare `activesupport-core-ext` is just
/// another `require` miss, matching `Loader`, which never tries a manifest-id
/// alias (issue #157).
///
/// - `rigor-ethon`/`rigor-ffi-rzmq`/`rigor-rbnacl`/`rigor-sassc`/`rigor-rails`/
///   `rigor-activestorage` load their packaged main file but die on a
///   plugin-internal `require` (those features ship under `plugins/…/lib`,
///   unreachable on the bare load path — a stable failure);
/// - `rigor-activerecord`/`rigor-rails-routes`/`rigor-rbs-inline` load and
///   register; the port mirrors their file-probe rows / stderr warning;
/// - the remaining `rigor-*` names load and register cleanly upstream; rigor-rs
///   carries none of their runtime, so they go through the uniform id/dup
///   checks and then resolve to "no activation" — declining coverage rather
///   than emitting a spurious row.
fn resolve_plugin_gem(gem: &str) -> ResolvedGem {
    const NOOP: fn(&mut PluginResolution, &Path, &serde_yaml::Value) = |_, _, _| {};
    let outcome = match gem {
        "rigor-activesupport-core-ext" => BundledOutcome {
            id: "activesupport-core-ext",
            config_schema: Some(&[]),
            runtime: NOOP,
            port_bundled: true,
        },
        "rigor-activerecord" => BundledOutcome {
            id: "activerecord",
            config_schema: Some(&[
                ("schema_file", "string"),
                ("structure_sql_file", "string"),
                ("model_search_paths", "array"),
                ("model_base_classes", "array"),
            ]),
            runtime: activerecord_runtime,
            port_bundled: false,
        },
        "rigor-rails-routes" => BundledOutcome {
            id: "rails-routes",
            config_schema: Some(&[
                ("routes_file", "string"),
                ("helper_paths", "array"),
                ("grape_api_paths", "array"),
            ]),
            runtime: rails_routes_runtime,
            port_bundled: false,
        },
        "rigor-rbs-inline" => BundledOutcome {
            id: "rbs-inline",
            config_schema: Some(&[("require_magic_comment", "boolean")]),
            runtime: rbs_inline_runtime,
            port_bundled: false,
        },
        _ => {
            let Some(id) = gem
                .strip_prefix("rigor-")
                .and_then(|id| SILENT_BUNDLED_IDS.iter().find(|i| **i == id))
            else {
                return ResolvedGem::LoadFailure;
            };
            BundledOutcome {
                id,
                config_schema: None,
                runtime: NOOP,
                port_bundled: false,
            }
        }
    };
    ResolvedGem::Bundled(outcome)
}

/// `bundled_plugin_path`-visible reference plugins that load cleanly upstream
/// (`require` + register + instantiate) but carry no port runtime —
/// probe-verified `No diagnostics` each, so the mirrored surface is the
/// uniform id/dup checks alone.
const SILENT_BUNDLED_IDS: &[&str] = &[
    "actioncable",
    "actionmailer",
    "actionpack",
    "active-model-serializers",
    "activejob",
    "devise",
    "dry-monads",
    "dry-schema",
    "dry-struct",
    "dry-types",
    "dry-validation",
    "factorybot",
    "ffi",
    "grape",
    "graphql",
    "hanami",
    "mangrove",
    "minitest",
    "pundit",
    "rails-i18n",
    "railties",
    "rspec",
    "rspec-rails",
    "shoulda-matchers",
    "sidekiq",
    "sinatra",
    "sorbet",
    "statesman",
    "typescript-utility-types",
];

/// The feature `require` reports for a bare-load failure — the gem name
/// itself, or the plugin-internal require the packaged main file dies on.
fn plugin_failed_feature(gem: &str) -> &str {
    match gem {
        "rigor-ethon" | "rigor-ffi-rzmq" | "rigor-rbnacl" | "rigor-sassc" => "rigor-ffi",
        "rigor-rails" => "rigor-railties",
        "rigor-activestorage" => "rigor/plugin/activestorage",
        _ => gem,
    }
}

/// `rigor-activerecord`'s init-time schema probe: reads the configured
/// `schema_file`/`structure_sql_file` (manifest defaults otherwise) and emits
/// the reduced-mode info row when neither file exists.
fn activerecord_runtime(
    res: &mut PluginResolution,
    root: &Path,
    config: &serde_yaml::Value,
) {
    let cfg_str = |key: &str, default: &str| match config.get(key).map(untag) {
        Some(serde_yaml::Value::String(s)) => s.clone(),
        _ => default.to_string(),
    };
    let schema = cfg_str("schema_file", "db/schema.rb");
    let structure = cfg_str("structure_sql_file", "db/structure.sql");
    if !(root.join(&schema).is_file() || root.join(&structure).is_file()) {
        res.emitted.push(PluginLoadRow {
            rule_id: "plugin.activerecord.load-error",
            source_family: "plugin.activerecord",
            severity: rigor_rules::Severity::Info,
            message: format!(
                "rigor-activerecord: schema file `{schema}` (or `{structure}`) not found; \
                 typing models from source only — column checks (`where(col:)`, \
                 column readers) are skipped"
            ),
        });
    }
}

/// `rigor-rails-routes`'s load probe: the configured `routes_file`
/// (`config/routes.rb` default) missing on disk is the plugin's own warning
/// row.
fn rails_routes_runtime(
    res: &mut PluginResolution,
    root: &Path,
    config: &serde_yaml::Value,
) {
    let routes = match config.get("routes_file").map(untag) {
        Some(serde_yaml::Value::String(s)) => s.clone(),
        _ => "config/routes.rb".to_string(),
    };
    if !root.join(&routes).is_file() {
        res.emitted.push(PluginLoadRow {
            rule_id: "plugin.rails-routes.load-error",
            source_family: "plugin.rails-routes",
            severity: rigor_rules::Severity::Warning,
            message: format!(
                "rigor-rails-routes: routes file `{routes}` not found; route checks skipped"
            ),
        });
    }
}

/// `rigor-rbs-inline`'s rescued `require "rbs/inline"` warning — the gem is
/// absent in every environment the port runs in, so the line is
/// unconditional once the plugin loads. Upstream's `required from <path>`
/// lines (which embed the install's own paths) are not reproduced.
fn rbs_inline_runtime(res: &mut PluginResolution, _root: &Path, _config: &serde_yaml::Value) {
    res.stderr.push(
        "rigor-rbs-inline: failed to load `rbs/inline` (cannot load such file -- \
         rbs/inline). The plugin will load but contribute no synthesised RBS. \
         Install the `rbs-inline` gem to enable inline-RBS comment ingestion."
            .to_string(),
    );
}

/// `manifest.validate_config(config)` — `nil`/`false` fold to `{}` and pass
/// (the loader's `|| {}`), a non-Hash is `plugin config must be a Hash, got
/// <Class>`, and per key the schema lookup then the kind check produce
/// `unknown config key "k" for plugin "id"` / `config key "k" expected
/// <kind>, got <Class>` errors joined with `; `.
fn plugin_config_error(
    id: &'static str,
    config: &serde_yaml::Value,
    schema: Option<&'static [(&'static str, &'static str)]>,
) -> Option<String> {
    let c = untag(config);
    if matches!(c, serde_yaml::Value::Null | serde_yaml::Value::Bool(false)) {
        return None;
    }
    let serde_yaml::Value::Mapping(m) = c else {
        return Some(format!(
            "plugin {id:?} config invalid: plugin config must be a Hash, got {}",
            ruby_class_name(c)
        ));
    };
    let schema = schema?;
    let errors: Vec<String> = m
        .iter()
        .map(|(k, v)| {
            let key_s = ruby_to_s(k);
            match schema.iter().find(|(name, _)| *name == key_s) {
                None => format!("unknown config key {key_s:?} for plugin {id:?}"),
                Some((_, kind)) if !config_value_matches(v, kind) => format!(
                    "config key {key_s:?} expected {kind}, got {}",
                    ruby_class_name(untag(v))
                ),
                Some(_) => String::new(),
            }
        })
        .filter(|e| !e.is_empty())
        .collect();
    if errors.is_empty() {
        None
    } else {
        Some(format!(
            "plugin {id:?} config invalid: {}",
            errors.join("; ")
        ))
    }
}

/// `Manifest#value_matches?` — the shallow config-value kind check.
fn config_value_matches(v: &serde_yaml::Value, kind: &str) -> bool {
    match kind {
        "string" => matches!(untag(v), serde_yaml::Value::String(_)),
        "boolean" => matches!(untag(v), serde_yaml::Value::Bool(_)),
        "integer" => {
            matches!(
                untag(v),
                serde_yaml::Value::Number(n) if n.is_i64() || n.is_u64()
            ) || bignum_digits(untag(v)).is_some()
        }
        "array" => matches!(untag(v), serde_yaml::Value::Sequence(_)),
        "hash" => matches!(untag(v), serde_yaml::Value::Mapping(_)),
        "any" => true,
        _ => false,
    }
}

/// `#{value.class}` — the manifest's `got <Class>` wording (distinct from
/// [`ruby_type_name`], whose `nil`/`true`/`false` name the VALUE for
/// TypeError messages: `config.class` is always a class name).
fn ruby_class_name(v: &serde_yaml::Value) -> &'static str {
    match ruby_type_name(v) {
        "nil" => "NilClass",
        "true" => "TrueClass",
        "false" => "FalseClass",
        t => t,
    }
}

/// Whether this Prism accepts the (load-validated) `target_ruby` string —
/// the port's mirror of `Prism::VERSIONS` at the pin: `latest`, plus
/// major.minor[.patch] for 3.3, 3.4, 3.5, 4.0 and 4.1. Any other
/// format-valid version (`"3.2"`, `"4.2"`, `"03.4"`, `"33.4"`) is upstream's
/// lone `configuration-error` row.
fn prism_accepts_target(version: &str) -> bool {
    if version == "latest" {
        return true;
    }
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let mut it = version.split('.');
    let (Some(major), Some(minor)) = (it.next(), it.next()) else {
        return false;
    };
    if !digits(major) || !digits(minor) {
        return false;
    }
    match it.collect::<Vec<_>>().as_slice() {
        [] => {}
        [patch] if digits(patch) => {}
        _ => return false,
    }
    matches!(
        (major, minor),
        ("3", "3") | ("3", "4") | ("3", "5") | ("4", "0") | ("4", "1")
    )
}

// ---------------------------------------------------------------------------
// `load_with_includes` — the reference's per-file path resolution + merge
// (issue #158, `Configuration::load_with_includes` / `resolve_paths_in` /
// `merge_includes` / `deep_merge`, configuration.rb pin e59b7b89).
// ---------------------------------------------------------------------------

/// `Configuration::PATH_KEYS` — the top-level keys whose values are
/// file/directory paths resolved against the declaring file's directory.
/// `exclude:` is deliberately NOT one (its entries are glob patterns, not
/// paths); `baseline:` is not either — the reference never resolves it, so
/// `baseline: rel.yml` keeps its cwd-relative spelling.
const PATH_KEYS: [&str; 3] = ["paths", "signature_paths", "pre_eval"];

/// Read + parse `absolute` (already `File.absolute_path`'d) as a YAML document,
/// or the [`LoadFailure`] the reference dies with: `File.open`'s `EISDIR` /
/// `EACCES` are the loader's `config path is a directory:` / `config file not
/// readable:` usage errors (exit 64); a `Psych::SyntaxError` is re-rendered
/// upstream as `<abs>:<line>:<col>: not valid YAML: <detail>` (exit 64); a
/// document that is not a mapping — an empty file parses as `nil` which IS a
/// mapping (`|| {}`) — is `config file must be a YAML mapping: <abs>` (exit 64).
fn read_yaml(absolute: &Path) -> Result<serde_yaml::Value, LoadFailure> {
    let bytes = std::fs::read(absolute).map_err(|e| match e.kind() {
        std::io::ErrorKind::IsADirectory => usage_failure(format!(
            "config path is a directory: {}",
            absolute.display()
        )),
        std::io::ErrorKind::PermissionDenied => usage_failure(format!(
            "config file not readable: {}",
            absolute.display()
        )),
        _ => LoadFailure {
            message: format!("cannot read config {}: {e}", absolute.display()),
            code: 1,
        },
    })?;
    // libyaml detects a UTF-16 BOM itself (`read_config_yaml` opens binmode
    // and hands the raw IO to `YAML.safe_load`, #3473); the port decodes it
    // to UTF-8 before its libyaml event pass. A BOM-less UTF-16 file stays
    // on the UTF-8 path (its NUL bytes are a control-character YAML error).
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        match decode_utf16_bom(&bytes[2..], false) {
            Ok(t) => t,
            Err(detail) => {
                return Err(LoadFailure {
                    message: format!("{}:1:1: not valid YAML: {detail}", absolute.display()),
                    code: 64,
                })
            }
        }
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        match decode_utf16_bom(&bytes[2..], true) {
            Ok(t) => t,
            Err(detail) => {
                return Err(LoadFailure {
                    message: format!("{}:1:1: not valid YAML: {detail}", absolute.display()),
                    code: 64,
                })
            }
        }
    } else {
        match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => {
                let bytes = e.as_bytes();
                // libyaml fails the whole read before the parser runs, so the mark
                // never advances: Psych reports these at 1:1 regardless of where
                // the bad byte sits (oracle: a `\xff` on line 3 prints `1:1`).
                return Err(LoadFailure {
                    message: format!(
                        "{}:1:1: not valid YAML: {}",
                        absolute.display(),
                        utf8_error_detail(bytes, e.utf8_error().valid_up_to())
                    ),
                    code: 64,
                });
            }
        }
    };
    // `File.open(path, 'r:bom|utf-8')` drops a leading UTF-8 BOM before
    // libyaml sees the text; serde_yaml forces UTF-8 on libyaml, which then
    // reads U+FEFF as content (a column, and `\u{feff}...` a scalar).
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // `YAML.safe_load_file(absolute, aliases: false)` (issue #156): libyaml
    // parses the FIRST document whole (`Psych.parse` stops there — a later
    // `---` is never scanned) and a syntax error anywhere in it is the
    // `Psych::SyntaxError` the reference rescues — `#{absolute}:#{line}:
    // #{column}: not valid YAML: #{[problem, context].compact.join(" ")}`,
    // exit 64. Only then does `NoAliasRuby`/`ToRuby` walk it, typing every
    // scalar through Psych's YAML 1.1 `ScalarScanner` (`off` is `false`,
    // `1_0` is 10, `3.3e0` a String) with no `permitted_classes`: an alias,
    // a `Date`/`Time`, a `:symbol` or a `!ruby/*` class tag dies there,
    // UNCAUGHT upstream — exit 1, `<Class>: <message>`, the backtrace
    // un-mirrored as with every other exit-1 crash here.
    let raw = crate::psych_doc::parse_first_document(text).map_err(|e| LoadFailure {
        message: format!(
            "{}:{}:{}: not valid YAML: {}",
            absolute.display(),
            e.line,
            e.column,
            psych_detail(&e.problem, e.context.as_deref())
        ),
        code: 64,
    })?;
    let loaded = crate::psych_doc::visit_config(&raw).map_err(|e| {
        if let Some(detail) = e.strip_prefix("Psych::DisallowedClass: ") {
            usage_failure(format!(
                "{}: YAML value not allowed in a Rigor configuration: {detail}",
                absolute.display()
            ))
        } else if e.starts_with("Psych::AliasesNotEnabled:") {
            usage_failure(format!(
                "{}: YAML aliases are not allowed in a Rigor configuration",
                absolute.display()
            ))
        } else if e.starts_with("SystemStackError:") {
            LoadFailure {
                message: format!("analysis aborted: {e}"),
                code: 70,
            }
        } else {
            crash_failure(e)
        }
    })?;
    let value = loaded_to_value(loaded).map_err(|what| LoadFailure {
        message: format!("{}: unsupported config value: {what}", absolute.display()),
        code: 64,
    })?;
    match value {
        // `YAML.safe_load_file(...) || {}` — nil (empty document) and `false`
        // both read as {}.
        serde_yaml::Value::Null | serde_yaml::Value::Bool(false) => {
            Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
        }
        value @ serde_yaml::Value::Mapping(_) => Ok(value),
        _ => Err(LoadFailure {
            message: format!("config file must be a YAML mapping: {}", absolute.display()),
            code: 64,
        }),
    }
}

/// A Psych-loaded value as the `serde_yaml::Value` the config deserialiser
/// and coercions read — a plain data mapping, never a re-parse: the types
/// are already Psych's. `Hash` keys keep their loaded type and order (Psych's
/// last-wins duplicates and `<<` merges are already applied).
///
/// Two Ruby values have no `Value` of their own and ride a tagged carrier
/// ([`carrier`]): an Integer outside `i64`/`u64` (exact digits) and an
/// `Encoding` object (`!ruby/encoding`). The payload is never a String — a
/// `Tagged` String would read through `as_str`/`get` — and [`untag`] stops at
/// the carrier so the coercions see the Ruby class it stands for.
fn loaded_to_value(loaded: crate::psych_doc::Loaded) -> Result<serde_yaml::Value, String> {
    use crate::baseline::PsychScalar;
    use crate::psych_doc::Loaded;
    use serde_yaml::Value;
    Ok(match loaded {
        Loaded::Scalar(s) => match s {
            PsychScalar::Nil => Value::Null,
            PsychScalar::Bool(b) => Value::Bool(b),
            PsychScalar::Int(i) => {
                if let Ok(v) = i64::try_from(i.value) {
                    Value::Number(v.into())
                } else if let Ok(v) = u64::try_from(i.value) {
                    Value::Number(v.into())
                } else {
                    carrier(BIGNUM_TAG_PREFIX, &i.digits)
                }
            }
            PsychScalar::Float(f) => Value::Number(f.into()),
            PsychScalar::Str(s) => Value::String(s),
            // Unreachable under the config's empty `permitted_classes` —
            // `visit_config` dies `DisallowedClass: Symbol` first.
            PsychScalar::Symbol(name) => return Err(format!(":{name}")),
            PsychScalar::Opaque { to_s, class: "Encoding" } => {
                carrier(ENCODING_TAG_PREFIX, &to_s)
            }
            PsychScalar::Opaque { to_s, class } => return Err(format!("{class} {to_s}")),
        },
        Loaded::Seq(items) => Value::Sequence(
            items.into_iter().map(loaded_to_value).collect::<Result<_, _>>()?,
        ),
        Loaded::Map(pairs) => {
            let mut map = serde_yaml::Mapping::new();
            for (k, v) in pairs {
                map.insert(loaded_to_value(k)?, loaded_to_value(v)?);
            }
            Value::Mapping(map)
        }
    })
}

/// libyaml's UTF-16 reader (reader.c `utf16`): a BOM-selected UTF-16 byte
/// stream decoded to the UTF-8 text the event pass parses. The error
/// wordings are libyaml's own (`incomplete UTF-16 character`, `expected low
/// surrogate area`, `unexpected low surrogate area`).
fn decode_utf16_bom(bytes: &[u8], big_endian: bool) -> Result<String, &'static str> {
    if bytes.len() % 2 != 0 {
        return Err("incomplete UTF-16 character");
    }
    let unit = |i: usize| -> u16 {
        if big_endian {
            u16::from_be_bytes([bytes[i], bytes[i + 1]])
        } else {
            u16::from_le_bytes([bytes[i], bytes[i + 1]])
        }
    };
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let u = unit(i);
        i += 2;
        match u {
            0xD800..=0xDBFF => {
                if i >= bytes.len() {
                    return Err("incomplete UTF-16 character");
                }
                let low = unit(i);
                i += 2;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err("expected low surrogate area");
                }
                let cp = 0x10000
                    + (((u32::from(u) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                out.push(char::from_u32(cp).expect("valid surrogate pair"));
            }
            0xDC00..=0xDFFF => return Err("unexpected low surrogate area"),
            _ => out.push(char::from_u32(u32::from(u)).expect("valid BMP scalar")),
        }
    }
    Ok(out)
}

/// libyaml's UTF-8 reader wording (reader.c `utf8` check): the byte at
/// `start` either cannot begin a sequence, has a bad continuation byte, or
/// the file ends mid-sequence.
fn utf8_error_detail(bytes: &[u8], start: usize) -> &'static str {
    let need = match bytes[start] {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return "invalid leading UTF-8 octet",
    };
    for j in 1..need {
        match bytes.get(start + j) {
            None => return "incomplete UTF-8 octet sequence",
            Some(&c) if !(0x80..=0xBF).contains(&c) => return "invalid trailing UTF-8 octet",
            _ => {}
        }
    }
    // Lead + continuations all present but still not valid UTF-8 (overlong,
    // surrogate, or > U+10FFFF) — libyaml blames the lead.
    "invalid leading UTF-8 octet"
}

/// `data.keys.map(&:to_s)` — coerce every non-String TOP-LEVEL key to its
/// Ruby `to_s` (`` `1` `` → `1`, `["a","b"]` → `["a", "b"]`, `nil` → `""`,
/// `{"x"=>1}` → `{"x" => 1}`) so it flows into the unknown-key warning like
/// the reference. A coerced key never shadows a literal String key —
/// upstream's `data["paths"]`-style fetches only see the String one.
fn stringify_top_level_keys(map: serde_yaml::Mapping) -> serde_yaml::Mapping {
    let mut out = serde_yaml::Mapping::new();
    for (k, v) in map {
        if matches!(k, serde_yaml::Value::String(_)) {
            out.insert(k, v);
        } else {
            let sk = serde_yaml::Value::String(ruby_to_s(&k));
            if !out.contains_key(&sk) {
                out.insert(sk, v);
            }
        }
    }
    out
}

/// `Configuration#coerce_severity_overrides` (configuration.rb:1037): the
/// merged `severity_overrides:` value must be a Hash, every VALUE must be a
/// String/Symbol (`a YAML boolean` message — bare `off` is already `false`
/// upstream, though serde_yaml's 1.2 parse keeps it a string), and the
/// severity must be in `VALID_SEVERITIES`. Errors are ConfigurationError —
/// `rigor: <msg>` + exit 64 — raised against the FIRST bad entry in document
/// order. Keys keep their parsed type for `k.inspect` (`severity_overrides[5]`,
/// `severity_overrides["<<"]`).
fn validate_severity_overrides(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("severity_overrides") else {
        return Ok(());
    };
    let serde_yaml::Value::Mapping(map) = v else {
        return Err(LoadFailure {
            message: format!(
                "severity_overrides must be a Hash, got {}",
                ruby_inspect(v)
            ),
            code: 64,
        });
    };
    for (k, val) in map {
        let kins = ruby_inspect(k);
        if let serde_yaml::Value::String(s) = val {
            if crate::severity::ResolvedSeverity::from_str(s).is_none() {
                return Err(LoadFailure {
                    message: format!(
                        "severity_overrides[{kins}] must be one of [:error, :warning, :info, :off], got {}",
                        ruby_inspect(val)
                    ),
                    code: 64,
                });
            }
            continue;
        }
        let hint = if *val == serde_yaml::Value::Bool(false) {
            " — did you mean the string \"off\"?"
        } else {
            ""
        };
        return Err(LoadFailure {
            message: format!(
                "severity_overrides[{kins}] is {}, a YAML boolean{hint} \
                 Bare off/on/no/yes/true/false are parsed as booleans; quote the severity \
                 (e.g. \"off\").",
                ruby_inspect(val)
            ),
            code: 64,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `Configuration#initialize` value validation (issue #157). Upstream the
// constructor coerces every defaulted key in a fixed order; the FIRST bad
// value wins and the run never reaches analysis. Two failure tiers exist and
// BOTH are faithfully mirrored here: `ConfigurationError` — the
// `rescue ConfigurationError` surface, `rigor: <msg>` on stderr and exit 64 —
// and the UNCAUGHT `TypeError`/`ArgumentError`/`NoMethodError` family (the
// `Hash#merge` calls on `cache`/`plugins_io`/`parallel`/`bundler`/
// `rbs_collection`, `Integer()` on `cache.max_bytes`, the `to_sym` calls on
// `plugins_io.network`/`severity_profile`), which upstream dies on with a
// backtrace and exit 1. `Dependencies.from_h`'s ConfigurationError family is
// the exit-64 tier. The port prints the same `rigor: <message>` line and
// takes the same exit code; the backtrace itself is not reproduced.
// ---------------------------------------------------------------------------

/// Exit-64 (`rescue ConfigurationError`) load failure.
fn usage_failure(message: String) -> LoadFailure {
    LoadFailure { message, code: 64 }
}

/// Exit-1 load failure — an exception the reference never rescues
/// (`TypeError`/`ArgumentError`/`NoMethodError`/`FloatDomainError`). The port
/// reports the exception's message with the same `rigor:` prefix every other
/// uncaught-shape failure already uses.
fn crash_failure(message: String) -> LoadFailure {
    LoadFailure { message, code: 1 }
}

/// Carrier tag prefixes for Ruby values `serde_yaml::Value` has no variant
/// for. The tag string carries the value's text and the payload is
/// `Bool(false)` so serde_yaml's transparent `untag_ref`-backed accessors
/// (`as_str`, `get`, `is_null`, …) never read the text through as a
/// String/Mapping/Null; [`untag`] stops at these tags and the coercions below
/// recognise them as the Ruby Integer / Encoding they stand for.
const BIGNUM_TAG_PREFIX: &str = "rigor-rs/bignum:";
const ENCODING_TAG_PREFIX: &str = "rigor-rs/encoding:";

fn carrier(prefix: &str, text: &str) -> serde_yaml::Value {
    serde_yaml::Value::Tagged(Box::new(serde_yaml::value::TaggedValue {
        tag: serde_yaml::value::Tag::new(format!("{prefix}{text}")),
        value: serde_yaml::Value::Bool(false),
    }))
}

fn tag_text(tag: &serde_yaml::value::Tag, prefix: &str) -> Option<String> {
    let rendered = tag.to_string();
    rendered
        .strip_prefix('!')
        .and_then(|s| s.strip_prefix(prefix))
        .map(str::to_string)
}

fn is_carrier_tag(tag: &serde_yaml::value::Tag) -> bool {
    tag_text(tag, BIGNUM_TAG_PREFIX).is_some()
        || tag_text(tag, ENCODING_TAG_PREFIX).is_some()
}

fn is_carrier(v: &serde_yaml::Value) -> bool {
    matches!(v, serde_yaml::Value::Tagged(t) if is_carrier_tag(&t.tag))
}

fn bignum_digits(v: &serde_yaml::Value) -> Option<String> {
    match v {
        serde_yaml::Value::Tagged(t) => tag_text(&t.tag, BIGNUM_TAG_PREFIX),
        _ => None,
    }
}

/// A canonical decimal bignum's sign/magnitude saturated to `i128` — enough
/// for the range/sign checks `Kernel#Integer` feeds.
fn saturating_int_from_digits(digits: &str) -> i128 {
    let (neg, body) = match digits.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, digits.strip_prefix('+').unwrap_or(digits)),
    };
    let mut value: i128 = 0;
    for b in body.bytes() {
        let d = u32::from(b.saturating_sub(b'0'));
        if d <= 9 {
            value = value.saturating_mul(10).saturating_add(i128::from(d));
        }
    }
    if neg {
        value.saturating_neg()
    } else {
        value
    }
}

/// Peel `Tagged` wrappers so every validator sees the payload's real shape —
/// `YAML.safe_load_file(aliases: false)` upstream tags carry no payload
/// semantics a config reader consults either. Our own carrier tags are the
/// exception: they stand for non-String Ruby scalars and stop here.
fn untag(v: &serde_yaml::Value) -> &serde_yaml::Value {
    match v {
        serde_yaml::Value::Tagged(t) if !is_carrier_tag(&t.tag) => untag(&t.value),
        other => other,
    }
}

/// The name Ruby's `TypeError`/`NoMethodError` messages give a value: `nil`,
/// `true` and `false` name the VALUE; everything else names its class
/// (`can't convert nil into Integer`, `no implicit conversion of Array into
/// Hash`).
fn ruby_type_name(v: &serde_yaml::Value) -> &'static str {
    use serde_yaml::Value;
    match untag(v) {
        Value::Null => "nil",
        Value::Bool(true) => "true",
        Value::Bool(false) => "false",
        Value::Number(n) if n.is_i64() || n.is_u64() => "Integer",
        Value::Number(_) => "Float",
        Value::String(_) => "String",
        Value::Sequence(_) => "Array",
        Value::Mapping(_) => "Hash",
        Value::Tagged(t) if tag_text(&t.tag, BIGNUM_TAG_PREFIX).is_some() => "Integer",
        Value::Tagged(t) if tag_text(&t.tag, ENCODING_TAG_PREFIX).is_some() => "Encoding",
        Value::Tagged(_) => unreachable!("untagged"),
    }
}

/// The `NoMethodError` receiver text — `undefined method 'to_sym' for nil` /
/// `for true` / `for an instance of Integer` (oracle-verified wording).
fn ruby_receiver_name(v: &serde_yaml::Value) -> String {
    match untag(v) {
        serde_yaml::Value::Null
        | serde_yaml::Value::Bool(_) => ruby_type_name(v).to_string(),
        other => format!("an instance of {}", ruby_type_name(other)),
    }
}

/// Ruby `Kernel#Integer(str)` — the strict literal grammar `resolve_workers`
/// (`CheckRunnerFactory`) and `Integer(value)` apply to String input: ASCII
/// whitespace padding, an optional sign, `0x`/`0b`/`0o`/`0d` radix prefixes, a
/// bare leading `0` for octal, and `_` only BETWEEN digits. `None` mirrors the
/// `ArgumentError` (`invalid value for Integer(): "…"`). `Some` reproduces the
/// result (saturating — only the sign is ever consulted).
pub(crate) fn ruby_integer(s: &str) -> Option<i128> {
    let t = s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'));
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if body.is_empty() {
        return None;
    }
    let (radix, digits): (u32, &str) = match body.strip_prefix('0') {
        Some("") => return Some(0),
        Some(rest) => match rest.as_bytes()[0] {
            b'x' | b'X' => (16, &rest[1..]),
            b'b' | b'B' => (2, &rest[1..]),
            b'o' | b'O' => (8, &rest[1..]),
            b'd' | b'D' => (10, &rest[1..]),
            // `0` leads an octal literal — the 0 itself is a digit
            // (`Integer("010")` → 8; `Integer("08")` raises).
            _ => (8, body),
        },
        None => (10, body),
    };
    // A bare radix prefix is an `Integer()` raise, not 0: `Integer("0x")`,
    // `Integer("-0d")` → ArgumentError (the lone `"0"` early-returned above).
    if digits.is_empty() {
        return None;
    }
    let chars: Vec<char> = digits.chars().collect();
    if chars.first() == Some(&'_') || chars.last() == Some(&'_') {
        return None;
    }
    let mut value: i128 = 0;
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            // `_` is a digit separator only — neighbours must be digits.
            chars.get(i + 1).and_then(|n| n.to_digit(radix))?;
            continue;
        }
        let d = c.to_digit(radix)?;
        value = value.saturating_mul(radix as i128).saturating_add(i128::from(d));
    }
    Some(if neg { -value } else { value })
}

/// The `Integer(value)` result, or WHICH exception Ruby raises —
/// `coerce_parallel_workers` rescues `TypeError`/`ArgumentError` and re-raises
/// `ConfigurationError`, but `FloatDomainError` escapes that rescue.
enum IntegerRejection {
    /// `TypeError: can't convert <name> into Integer`.
    NotConvertible(&'static str),
    /// `ArgumentError: invalid value for Integer(): "<s>"`.
    BadLiteral,
    /// `FloatDomainError: NaN` / `Infinity` / `-Infinity` — uncaught upstream.
    Domain(&'static str),
}

/// `Kernel#Integer` on a YAML value: Integers pass through, Floats truncate
/// (and `NaN`/`±Infinity` raise `FloatDomainError`), Strings take the strict
/// [`ruby_integer`] grammar, everything else is a `TypeError`.
fn coerce_integer(v: &serde_yaml::Value) -> Result<i128, IntegerRejection> {
    let untagged = untag(v);
    if let Some(digits) = bignum_digits(untagged) {
        return Ok(saturating_int_from_digits(&digits));
    }
    match untagged {
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Ok(i128::from(i));
            }
            if let Some(u) = n.as_u64() {
                return Ok(i128::from(u));
            }
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_nan() {
                return Err(IntegerRejection::Domain("NaN"));
            }
            if f == f64::INFINITY {
                return Err(IntegerRejection::Domain("Infinity"));
            }
            if f == f64::NEG_INFINITY {
                return Err(IntegerRejection::Domain("-Infinity"));
            }
            Ok(f.trunc() as i128)
        }
        serde_yaml::Value::String(s) => ruby_integer(s).ok_or(IntegerRejection::BadLiteral),
        other => Err(IntegerRejection::NotConvertible(ruby_type_name(other))),
    }
}

/// Every `data.fetch(key, {})` value that reaches `DEFAULTS.fetch(key).merge`
/// must be a Hash — an absent key merges the `{}` default, but a present nil
/// (or any non-mapping) dies on `Hash#merge`'s uncaught `TypeError` upstream.
/// `check`/`baseline`/`doctor`/`plugins` all load through `Configuration.load`,
/// so the crash mirrors to `rigor: <msg>` + exit 1.
fn check_hash_merge(merged: &serde_yaml::Mapping, key: &str) -> Result<(), LoadFailure> {
    match merged.get(key) {
        None => Ok(()),
        Some(v) if matches!(untag(v), serde_yaml::Value::Mapping(_)) => Ok(()),
        Some(v) => Err(crash_failure(format!(
            "no implicit conversion of {} into Hash",
            ruby_type_name(v)
        ))),
    }
}

/// `coerce_target_ruby` (configuration.rb:501): `value.to_s` must match
/// `/\A(?:\d+\.\d+(?:\.\d+)?|latest)\z/` — ANY digits pass here (Prism's own
/// supported-set check runs later, at analysis time — [`Config::target_ruby_failure`]).
fn coerce_target_ruby(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("target_ruby") else {
        return Ok(());
    };
    let s = ruby_to_s(v);
    if s == "latest" || target_ruby_format_ok(&s) {
        return Ok(());
    }
    Err(usage_failure(format!(
        "target_ruby must be a version (e.g. \"3.4\", \"4.0\", \"3.4.0\") or \"latest\", got {}",
        ruby_inspect(v)
    )))
}

/// `/\A\d+\.\d+(\.\d+)?\z/` — the shape gate only; "3.03" or "9.9.9.9"'s extra
/// segment still fails here while "3.03" itself is a format-VALID (then
/// Prism-rejected) value.
fn target_ruby_format_ok(s: &str) -> bool {
    let mut parts = s.split('.');
    let (Some(major), Some(minor)) = (parts.next(), parts.next()) else {
        return false;
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if !digits(major) || !digits(minor) {
        return false;
    }
    match parts.collect::<Vec<_>>().as_slice() {
        [] => true,
        [patch] => digits(patch),
        _ => false,
    }
}

/// `coerce_plugin_entry` — each `plugins:` entry must be a String or Hash at
/// LOAD time (exit 64); the Hash's structured validation is the loader's job
/// at run time ([`Config::plugin_resolution`]).
fn coerce_plugin_entries(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("plugins") else {
        return Ok(());
    };
    for entry in ruby_array_raw(v) {
        if !matches!(untag(&entry), serde_yaml::Value::String(_) | serde_yaml::Value::Mapping(_)) {
            return Err(usage_failure(format!(
                "plugin configuration entry must be a String or Hash, got {}",
                ruby_inspect(&entry)
            )));
        }
    }
    Ok(())
}

/// `coerce_bleeding_edge`: `nil`|`false`|`true`|Array|Hash normalize; anything
/// else is a `ConfigurationError`.
fn coerce_bleeding_edge_value(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("bleeding_edge") else {
        return Ok(());
    };
    match untag(v) {
        serde_yaml::Value::Null
        | serde_yaml::Value::Bool(_)
        | serde_yaml::Value::Sequence(_)
        | serde_yaml::Value::Mapping(_) => Ok(()),
        other => Err(usage_failure(format!(
            "bleeding_edge must be true, false, a list of feature ids, or {{ all: true, except: [...] }}, got {}",
            ruby_inspect(other)
        ))),
    }
}

/// Issue #2727 — `Configuration#coerce_lsp_inlay_hints`: the `lsp:` block
/// must be a mapping, `inlay_hints:` a mapping, its keys the four known
/// kinds, and each value strictly `true` or `false`. A misspelled kind loaded
/// as its default would leave on the hints the project meant to switch off, so
/// this rejects rather than fails soft (tier 2, exit 64).
fn coerce_lsp_value(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(raw) = merged.get("lsp") else { return Ok(()) };
    let section = match untag(raw) {
        serde_yaml::Value::Null => return Ok(()),
        serde_yaml::Value::Mapping(section) => section,
        other => {
            return Err(usage_failure(format!(
                "lsp must be a mapping, got {}",
                ruby_inspect(other)
            )))
        }
    };
    reject_unknown_keys("lsp", section, &["inlay_hints"])?;
    let hints = match section.get("inlay_hints") {
        None | Some(serde_yaml::Value::Null) => return Ok(()),
        Some(raw) => match untag(raw) {
            serde_yaml::Value::Mapping(hints) => hints,
            other => {
                return Err(usage_failure(format!(
                    "lsp.inlay_hints must be a mapping, got {}",
                    ruby_inspect(other)
                )))
            }
        },
    };
    const KINDS: &[&str] =
        &["variable_types", "block_parameter_types", "return_types", "parameter_names"];
    reject_unknown_keys("lsp.inlay_hints", hints, KINDS)?;
    for (kind, enabled) in hints {
        let kind = ruby_to_s(kind);
        if !matches!(untag(enabled), serde_yaml::Value::Bool(_)) {
            return Err(usage_failure(format!(
                "lsp.inlay_hints.{kind} must be true or false, got {}",
                ruby_inspect(enabled)
            )));
        }
    }
    Ok(())
}

/// `reject_unknown_keys` — `"<section> has unknown key(s) [...]; known keys: [...]"`.
fn reject_unknown_keys(
    section_name: &str,
    section: &serde_yaml::Mapping,
    known: &[&str],
) -> Result<(), LoadFailure> {
    let unknown: Vec<String> = section
        .keys()
        .map(ruby_to_s)
        .filter(|key| !known.contains(&key.as_str()))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let render = |items: &[String]| {
        format!(
            "[{}]",
            items.iter().map(|s| format!("{s:?}")).collect::<Vec<_>>().join(", ")
        )
    };
    let known: Vec<String> = known.iter().map(|s| (*s).to_string()).collect();
    Err(usage_failure(format!(
        "{section_name} has unknown key(s) {}; known keys: {}",
        render(&unknown),
        render(&known)
    )))
}

/// `coerce_effects` + `coerce_effects_snapshot` + `coerce_effects_policy`:
/// only a Hash `effects:` value validates (any other shape folds to `{}` — a
/// present `effects: 5` is silently the empty block upstream). The sub-key
/// coercions are tier-2 `ConfigurationError`s — `snapshot.gate`, the `reach`
/// entry grammar, the `tolerated`/`labels`/`attribution`/`envelopes` label and
/// key shapes.
fn coerce_effects_value(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(serde_yaml::Value::Mapping(effects)) = merged.get("effects").map(untag) else {
        return Ok(());
    };
    // coerce_effects_snapshot — `snapshot = {} unless snapshot.is_a?(Hash)`.
    let empty = serde_yaml::Mapping::new();
    let snapshot = match effects.get("snapshot").map(untag) {
        Some(serde_yaml::Value::Mapping(s)) => s,
        _ => &empty,
    };
    if let Some(reach) = snapshot.get("reach") {
        for entry in ruby_array_raw(reach) {
            let e = ruby_to_s(&entry);
            // `EntryPoints.glob?` is the GLOB_CHARACTERS match — `* ? [ ] / .`;
            // `name?` is `/\A[a-z0-9][a-z0-9_-]*\z/`.
            let glob = e.bytes().any(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'/' | b'.'));
            let name = !e.is_empty()
                && e.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                && e.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
            if !glob && !name {
                return Err(usage_failure(format!(
                    "effects.snapshot.reach entry is neither a file glob nor a well-formed \
                     entry-point preset name: {} (a preset name is /\\A[a-z0-9][a-z0-9_-]*\\z/; \
                     anything carrying a path or glob character is treated as a file glob instead)",
                    ruby_inspect(&entry)
                )));
            }
        }
    }
    if let Some(gate) = snapshot.get("gate") {
        // `value.to_s.to_sym` — every shape converts; membership is the check.
        let g = ruby_to_s(gate);
        if g != "symmetric" && g != "additions" {
            return Err(usage_failure(format!(
                "effects.snapshot.gate must be one of [:symmetric, :additions], got {}",
                ruby_inspect(gate)
            )));
        }
    }
    // `effects.tolerated` then the policy trio (labels → attribution → envelopes).
    if let Some(t) = effects.get("tolerated") {
        check_effect_labels_where(t, "effects.tolerated")?;
    }
    if let Some(l) = effects.get("labels") {
        check_effect_labels_where(l, "effects.labels")?;
    }
    if let Some(serde_yaml::Value::Mapping(attr)) = effects.get("attribution").map(untag) {
        for (k, labels) in attr {
            let name = ruby_to_s(k);
            // `MethodKey.valid?` — `Owner#method`/`Owner.method`: a `#`/`.`
            // split with non-empty, whitespace-free parts.
            let idx = name.find(['#', '.']);
            let valid = idx.is_some_and(|i| {
                i > 0 && i < name.len() - 1 && [&name[..i], &name[i + 1..]]
                    .iter()
                    .all(|p| !p.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)))
            });
            if !valid {
                return Err(usage_failure(format!(
                    "effects.attribution key is not a method key (`Owner#method` / `Owner.method`): {}",
                    ruby_inspect(&serde_yaml::Value::String(name))
                )));
            }
            check_effect_labels_where(labels, &format!("effects.attribution[{}]", ruby_inspect(&serde_yaml::Value::String(name))))?;
        }
    }
    if let Some(envelopes) = effects.get("envelopes") {
        for (index, entry) in ruby_array_raw(envelopes).iter().enumerate() {
            let where_ = format!("effects.envelopes[{index}]");
            let serde_yaml::Value::Mapping(e) = untag(entry) else {
                return Err(usage_failure(format!(
                    "{where_} is not a mapping: {}",
                    ruby_inspect(entry)
                )));
            };
            let selector = |key: &str| -> Result<Option<String>, LoadFailure> {
                let Some(v) = e.get(key) else { return Ok(None) };
                if matches!(untag(v), serde_yaml::Value::Null) {
                    return Ok(None);
                }
                let s = ruby_to_s(v);
                if s.trim().is_empty() {
                    return Err(usage_failure(format!("{where_}.{key} is empty")));
                }
                Ok(Some(s))
            };
            let m = selector("match")?;
            let n = selector("namespace")?;
            if m.is_none() == n.is_none() {
                return Err(usage_failure(format!(
                    "{where_} must name exactly one of `match:` (a path glob) or `namespace:` \
                     (a constant glob), got {}",
                    if m.is_none() { "neither" } else { "both" }
                )));
            }
            if !e.contains_key("effect") {
                return Err(usage_failure(format!(
                    "{where_} has no `effect:` bound (write `effect: []` for the empty envelope)"
                )));
            }
            if let Some(fx) = e.get("effect") {
                check_effect_labels_where(fx, &format!("{where_}.effect"))?;
            }
        }
    }
    Ok(())
}

/// `Effects::Label.valid?` over an `Array(value).map(&:to_s)` list — the
/// `/\A[a-z][a-z0-9]*(?:-[a-z0-9]+)*(?:\.[a-z][a-z0-9]*(?:-[a-z0-9]+)*)*\z/`
/// grammar (vocabulary 2 allows a hyphen inside a segment).
fn check_effect_labels_where(value: &serde_yaml::Value, where_: &str) -> Result<(), LoadFailure> {
    for label in ruby_array_raw(value) {
        let l = ruby_to_s(&label);
        // A leading letter, then lowercase/digit/hyphen runs where a hyphen
        // sits inside a segment (no leading, trailing or doubled hyphen), and
        // `.`-separated segments (a bare `""` fails).
        let seg_ok = |s: &str| {
            let bytes = s.as_bytes();
            match bytes.first() {
                Some(b) if b.is_ascii_lowercase() => {}
                _ => return false,
            }
            let mut previous_hyphen = false;
            for &b in &bytes[1..] {
                if b == b'-' {
                    if previous_hyphen {
                        return false;
                    }
                    previous_hyphen = true;
                } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
                    previous_hyphen = false;
                } else {
                    return false;
                }
            }
            !previous_hyphen
        };
        if !l.split('.').all(seg_ok) {
            return Err(usage_failure(format!(
                "{where_} is not a well-formed effect label: {}",
                ruby_inspect(&label)
            )));
        }
    }
    Ok(())
}

/// `cache.fetch("max_bytes")` → `Integer(raw)` when non-nil — the only
/// nested-cache coercion that can raise (`path`/`validation` are `to_s` /
/// fail-soft). Uncaught `TypeError`/`ArgumentError`/`FloatDomainError` →
/// `rigor: <msg>` + exit 1.
fn coerce_cache_max_bytes(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    // `plugins_io`/`cache` non-Hash shapes already failed in the merge pass.
    let Some(serde_yaml::Value::Mapping(cache)) = merged.get("cache").map(untag) else {
        return Ok(());
    };
    let Some(v) = cache.get("max_bytes") else {
        return Ok(());
    };
    if matches!(untag(v), serde_yaml::Value::Null) {
        return Ok(());
    }
    match coerce_integer(v) {
        Ok(_) => Ok(()),
        Err(IntegerRejection::Domain(d)) => Err(crash_failure(d.to_string())),
        Err(IntegerRejection::NotConvertible(t)) => {
            Err(crash_failure(format!("can't convert {t} into Integer")))
        }
        Err(IntegerRejection::BadLiteral) => Err(crash_failure(format!(
            "invalid value for Integer(): {}",
            ruby_inspect(v)
        ))),
    }
}

/// `coerce_plugins_isolation` — `nil` means unset; `"none"`/`"process"` are
/// the configurable set; `"ruby_box"` raises its own message (it can only be
/// selected via `RIGOR_PLUGIN_ISOLATION` before boot); anything else gets the
/// membership error.
fn coerce_plugins_isolation(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("plugins_isolation") else {
        return Ok(());
    };
    if matches!(untag(v), serde_yaml::Value::Null) {
        return Ok(());
    }
    let s = ruby_to_s(v);
    if s == "none" || s == "process" {
        return Ok(());
    }
    if s == "ruby_box" {
        return Err(usage_failure(
            "plugins_isolation: ruby_box cannot be selected from the configuration file — \
             `Ruby::Box` must be active before Ruby boots. Run rigor with \
             RIGOR_PLUGIN_ISOLATION=ruby_box instead (the launcher re-execs itself \
             with RUBY_BOX=1 set)."
                .to_string(),
        ));
    }
    Err(usage_failure(format!(
        "plugins_isolation must be one of [\"none\", \"process\"] (`ruby_box` is environment-only), got {}",
        ruby_inspect(v)
    )))
}

/// `coerce_network_policy` on the merged `plugins_io.network` — `to_sym`
/// mirrors: a String must be `disabled`/`allowlist`; a non-String dies on
/// `NoMethodError` upstream (exit 1).
fn coerce_plugins_io_network(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(serde_yaml::Value::Mapping(pio)) = merged.get("plugins_io").map(untag) else {
        return Ok(());
    };
    let Some(v) = pio.get("network") else {
        return Ok(());
    };
    match untag(v) {
        serde_yaml::Value::String(s) if s == "disabled" || s == "allowlist" => Ok(()),
        serde_yaml::Value::String(_) => Err(usage_failure(format!(
            "plugins_io.network must be one of [:disabled, :allowlist], got {}",
            ruby_inspect(v)
        ))),
        other => Err(crash_failure(format!(
            "undefined method 'to_sym' for {}",
            ruby_receiver_name(other)
        ))),
    }
}

/// `coerce_severity_profile` — `to_sym` mirror: a String must be one of
/// `SeverityProfile::VALID_PROFILES`; a non-String dies on `NoMethodError`
/// upstream (exit 1).
fn coerce_severity_profile(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("severity_profile") else {
        return Ok(());
    };
    match untag(v) {
        serde_yaml::Value::String(s) if matches!(s.as_str(), "lenient" | "balanced" | "strict") => {
            Ok(())
        }
        serde_yaml::Value::String(_) => Err(usage_failure(format!(
            "severity_profile must be one of [:lenient, :balanced, :strict], got {}",
            ruby_inspect(v)
        ))),
        other => Err(crash_failure(format!(
            "undefined method 'to_sym' for {}",
            ruby_receiver_name(other)
        ))),
    }
}

/// `Dependencies.from_h` (`configuration/dependencies.rb`) — `nil` is the
/// empty default; any other non-Hash is the `ConfigurationError`
/// `dependencies: must be a Hash` (exit 64 upstream). Nested
/// `source_inference` entries, `budget_per_gem` and `budget_overrun_strategy`
/// are the same `ConfigurationError` surface.
fn coerce_dependencies(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("dependencies") else {
        return Ok(());
    };
    let v = untag(v);
    if matches!(v, serde_yaml::Value::Null) {
        return Ok(());
    }
    let serde_yaml::Value::Mapping(dep) = v else {
        return Err(usage_failure(format!(
            "dependencies: must be a Hash, got {}",
            ruby_inspect(v)
        )));
    };
    if let Some(si) = dep.get("source_inference") {
        let si = untag(si);
        if !(matches!(si, serde_yaml::Value::Null | serde_yaml::Value::Bool(false))) {
            let serde_yaml::Value::Sequence(entries) = si else {
                return Err(usage_failure(format!(
                    "dependencies.source_inference: must be a list of entries \
                     (or false / omitted to disable), got {}",
                    ruby_inspect(si)
                )));
            };
            for raw in entries {
                let serde_yaml::Value::Mapping(entry) = untag(raw) else {
                    return Err(usage_failure(format!(
                        "dependencies.source_inference[] entry must be a Hash, got {}",
                        ruby_inspect(raw)
                    )));
                };
                // `gem:` — non-empty String only.
                match entry.get("gem").map(untag) {
                    Some(serde_yaml::Value::String(g)) if !g.is_empty() => {}
                    other => {
                        return Err(usage_failure(format!(
                            "dependencies.source_inference[].gem must be a non-empty String, got {}",
                            other.map_or_else(|| "nil".to_string(), ruby_inspect)
                        )));
                    }
                }
                // `mode:` — `config_symbol(value || "when_missing")`: nil and
                // false default, a String checks membership, and any other
                // shape (including an invalid String) is the ConfigurationError
                // naming its inspect text.
                match entry.get("mode").map(untag) {
                    None
                    | Some(serde_yaml::Value::Null)
                    | Some(serde_yaml::Value::Bool(false)) => {}
                    Some(serde_yaml::Value::String(m))
                        if matches!(m.as_str(), "disabled" | "when_missing" | "full") => {}
                    Some(v) => {
                        return Err(usage_failure(format!(
                            "dependencies.source_inference[].mode must be one of \
                             [:disabled, :when_missing, :full], got {}",
                            ruby_inspect(v)
                        )));
                    }
                }
                // `roots:` — `Array(fetch("roots", ["lib"])).map(&:to_s)`; an
                // explicitly empty result (including `roots: nil`) raises.
                if let Some(roots) = entry.get("roots") {
                    if ruby_array_raw(roots).is_empty() {
                        return Err(usage_failure(
                            "dependencies.source_inference[].roots must not be empty when supplied \
                             (omit the key to fall back to the default [\"lib\"])"
                                .to_string(),
                        ));
                    }
                }
            }
        }
    }
    if let Some(b) = dep.get("budget_per_gem") {
        let b = untag(b);
        match b {
            serde_yaml::Value::Number(n) if n.is_i64() || n.is_u64() => {
                let i = n.as_i64().unwrap_or_else(|| n.as_u64().map_or(i64::MAX, |u| u.min(i64::MAX as u64) as i64));
                if !(1250..=20000).contains(&i) {
                    return Err(usage_failure(format!(
                        "dependencies.budget_per_gem must be in the range 1250..20000, got {}",
                        ruby_inspect(b)
                    )));
                }
            }
            _ if bignum_digits(b).is_some() => {
                // Outside i64/u64, hence outside 1250..20000.
                return Err(usage_failure(format!(
                    "dependencies.budget_per_gem must be in the range 1250..20000, got {}",
                    ruby_inspect(b)
                )));
            }
            _ => {
                return Err(usage_failure(format!(
                    "dependencies.budget_per_gem must be an Integer, got {}",
                    ruby_inspect(b)
                )));
            }
        }
    }
    if let Some(s) = dep.get("budget_overrun_strategy") {
        match untag(s) {
            serde_yaml::Value::String(t)
                if matches!(t.as_str(), "walker_cap" | "dependency_silence") => {}
            _ => {
                return Err(usage_failure(format!(
                    "dependencies.budget_overrun_strategy must be one of \
                     [:walker_cap, :dependency_silence], got {}",
                    ruby_inspect(s)
                )));
            }
        }
    }
    Ok(())
}

/// `DEFAULTS.fetch("parallel").merge(data.fetch("parallel", {}))` then
/// `coerce_parallel_workers(parallel.fetch("workers"))` — the merge dies on a
/// non-Hash `parallel:` (uncaught `TypeError`), and the worker coercion wraps
/// its `TypeError`/`ArgumentError` in `ConfigurationError` (exit 64) while a
/// `FloatDomainError` (`NaN`/`Infinity`) escapes upstream entirely (exit 1).
fn coerce_parallel(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    check_hash_merge(merged, "parallel")?;
    let Some(serde_yaml::Value::Mapping(p)) = merged.get("parallel").map(untag) else {
        return Ok(());
    };
    let Some(v) = p.get("workers") else {
        return Ok(());
    };
    match coerce_integer(v) {
        Ok(n) if n >= 0 => Ok(()),
        Ok(_) => Err(usage_failure(format!(
            "parallel.workers must be a non-negative Integer, got {} \
             (parallel.workers must be >= 0, got {})",
            ruby_inspect(v),
            ruby_inspect(v)
        ))),
        Err(IntegerRejection::Domain(d)) => Err(crash_failure(d.to_string())),
        Err(IntegerRejection::NotConvertible(t)) => Err(usage_failure(format!(
            "parallel.workers must be a non-negative Integer, got {} \
             (can't convert {t} into Integer)",
            ruby_inspect(v)
        ))),
        Err(IntegerRejection::BadLiteral) => Err(usage_failure(format!(
            "parallel.workers must be a non-negative Integer, got {} \
             (invalid value for Integer(): {})",
            ruby_inspect(v),
            ruby_inspect(v)
        ))),
    }
}

/// `Configuration#coerce_core_root` (upstream v0.4.7, #2517): nil is "the
/// default core"; anything but a non-blank String is a `ConfigurationError`.
/// The directory itself is checked where the index is built
/// ([`Config::validate_core_root`]), not here.
fn coerce_core_root(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    match merged.get("core_root") {
        None | Some(serde_yaml::Value::Null) => Ok(()),
        Some(serde_yaml::Value::String(s)) if s.trim().is_empty() => {
            Err(usage_failure("core_root must not be empty".to_string()))
        }
        Some(serde_yaml::Value::String(_)) => Ok(()),
        Some(v) => Err(usage_failure(format!(
            "core_root must be a directory path, got {}",
            ruby_inspect(v)
        ))),
    }
}

/// The ordered `initialize` pass — the first bad value wins upstream, so the
/// checks run in `Configuration#initialize`'s own order
/// (configuration.rb:498-561).
fn validate_config_values(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    check_hash_merge(merged, "cache")?;
    check_hash_merge(merged, "plugins_io")?;
    coerce_target_ruby(merged)?;
    coerce_plugin_entries(merged)?;
    coerce_core_root(merged)?;
    coerce_bleeding_edge_value(merged)?;
    coerce_lsp_value(merged)?;
    coerce_effects_value(merged)?;
    coerce_cache_max_bytes(merged)?;
    coerce_plugins_isolation(merged)?;
    coerce_plugins_io_network(merged)?;
    coerce_severity_profile(merged)?;
    validate_severity_overrides(merged)?;
    coerce_dependencies(merged)?;
    coerce_parallel(merged)?;
    check_hash_merge(merged, "bundler")?;
    check_hash_merge(merged, "rbs_collection")?;
    Ok(())
}

/// `[e.problem, e.context].compact.join(" ")`, with libyaml 0.2.5's own
/// spelling: its scanner says `hexdecimal` (sic) for a bad `\x`/`\u`/`\U`
/// escape, which unsafe-libyaml corrects to `hexadecimal`. That is the only
/// message the two libyamls word differently.
fn psych_detail(problem: &str, context: Option<&str>) -> String {
    let problem = match problem {
        "did not find expected hexadecimal number" => "did not find expected hexdecimal number",
        p => p,
    };
    match context {
        Some(context) => format!("{problem} {context}"),
        None => problem.to_string(),
    }
}

/// `Configuration::load_with_includes` — reads `absolute` plus every file its
/// `includes:` names (recursively, per-file path resolution), and returns the
/// merged mapping: included files first (in declaration order), the current
/// file's keys overriding. `visited` is the include CHAIN's absolute paths —
/// upstream's `visited + [absolute]` makes a FRESH set per level, so a diamond
/// (two siblings both including the same file) loads that file twice and is
/// NOT circular; only an ancestor re-entry is.
/// `includes_seen` records whether ANY file in the chain declared `includes:`
/// (the merged map has it deleted, so `Config::declares_key("includes")`
/// needs the record).
fn load_with_includes(
    absolute: &Path,
    visited: &std::collections::BTreeSet<std::path::PathBuf>,
    includes_seen: &mut bool,
) -> Result<serde_yaml::Mapping, LoadFailure> {
    if visited.contains(absolute) {
        return Err(LoadFailure {
            message: format!("circular include: {}", absolute.display()),
            code: 64,
        });
    }
    let serde_yaml::Value::Mapping(mut raw) = read_yaml(absolute)? else {
        unreachable!("read_yaml yields a mapping");
    };
    let base_dir = absolute.parent().unwrap_or_else(|| Path::new("/"));
    let includes = match raw.remove("includes") {
        Some(v) => {
            *includes_seen = true;
            // `Array(raw.delete("includes") || [])` — false/nil disables.
            if matches!(untag(&v), serde_yaml::Value::Null | serde_yaml::Value::Bool(false)) {
                Vec::new()
            } else {
                ruby_array_raw(&v)
            }
        }
        None => Vec::new(),
    };
    reject_nul_mapping(&raw, absolute)?;
    resolve_paths_in(&mut raw, base_dir)?;
    let mut next_visited = visited.clone();
    next_visited.insert(absolute.to_path_buf());
    merge_includes(raw, &includes, base_dir, &next_visited, includes_seen)
}

/// `Configuration::reject_nul!` (#3471): a NUL byte is never legitimate in a
/// Rigor configuration; every string in the file's mapping, key or value at
/// any depth, is rejected here, once per file read, before path resolution.
/// `includes:` was removed before this walk and is checked by
/// [`merge_includes`], which names the referencing file's directory.
fn reject_nul_mapping(
    raw: &serde_yaml::Mapping,
    absolute: &Path,
) -> Result<(), LoadFailure> {
    for (key, value) in raw {
        let key_text = ruby_to_s(key);
        reject_nul_string(&key_text, &key_text, absolute)?;
        reject_nul_value(value, absolute, Some(&key_text))?;
    }
    Ok(())
}

fn reject_nul_value(
    node: &serde_yaml::Value,
    absolute: &Path,
    path: Option<&str>,
) -> Result<(), LoadFailure> {
    use serde_yaml::Value;
    match node {
        Value::Mapping(map) => {
            for (key, value) in map {
                let key_text = ruby_to_s(key);
                let key_path = match path {
                    Some(parent) => format!("{parent}.{key_text}"),
                    None => key_text.clone(),
                };
                reject_nul_string(&key_text, &key_path, absolute)?;
                reject_nul_value(value, absolute, Some(&key_path))?;
            }
            Ok(())
        }
        Value::Sequence(items) => {
            let parent = path.unwrap_or("");
            for (index, item) in items.iter().enumerate() {
                let key_path = format!("{parent}[{index}]");
                reject_nul_value(item, absolute, Some(&key_path))?;
            }
            Ok(())
        }
        Value::String(text) => reject_nul_string(text, path.unwrap_or(""), absolute),
        _ => Ok(()),
    }
}

fn reject_nul_string(
    text: &str,
    key_path: &str,
    absolute: &Path,
) -> Result<(), LoadFailure> {
    if !text.contains('\0') {
        return Ok(());
    }
    let rendered = key_path.replace('\0', "\\0");
    Err(usage_failure(format!(
        "config key `{rendered}` contains a NUL byte: {}",
        absolute.display()
    )))
}

/// `Configuration::check_include` (#3432): the `--config` checks made for an
/// include, naming the referencing directory. A NUL is rejected before the
/// path is made absolute; then existence, directory and readability in that
/// order. Answers the include's absolute path.
fn check_include(
    inc: &serde_yaml::Value,
    base_dir: &Path,
) -> Result<std::path::PathBuf, LoadFailure> {
    let inc_text = ruby_to_s(inc);
    let where_ = format!("{} (referenced from {})", ruby_inspect(inc), base_dir.display());
    if inc_text.contains('\0') {
        return Err(usage_failure(format!("include not found: {where_}")));
    }
    let inc_path = expand_config_entry(&inc_text, base_dir);
    if !inc_path.exists() {
        return Err(usage_failure(format!("include not found: {where_}")));
    }
    if inc_path.is_dir() {
        return Err(usage_failure(format!("include is a directory: {where_}")));
    }
    if std::fs::File::open(&inc_path).is_err() {
        return Err(usage_failure(format!("include not readable: {where_}")));
    }
    Ok(inc_path)
}

/// `Configuration::merge_includes`: each `includes:` entry is checked by
/// [`check_include`], then loaded recursively; a missing one is the load-time
/// `include not found: <inc> (referenced from <base_dir>)` error (exit 64).
/// Included files merge left-to-right (a later include wins over an earlier),
/// then the current file's own keys merge over the lot.
fn merge_includes(
    data: serde_yaml::Mapping,
    includes: &[serde_yaml::Value],
    base_dir: &Path,
    visited: &std::collections::BTreeSet<std::path::PathBuf>,
    includes_seen: &mut bool,
) -> Result<serde_yaml::Mapping, LoadFailure> {
    let mut accumulated = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    for inc in includes {
        let inc_path = check_include(inc, base_dir)?;
        let sub = load_with_includes(&inc_path, visited, includes_seen)?;
        accumulated = deep_merge(
            &accumulated,
            &serde_yaml::Value::Mapping(sub),
        );
    }
    let serde_yaml::Value::Mapping(merged) = deep_merge(
        &accumulated,
        &serde_yaml::Value::Mapping(data),
    ) else {
        unreachable!("deep_merge of two mappings yields a mapping")
    };
    Ok(merged)
}

/// `Configuration::deep_merge` over YAML mappings: a key present in both as a
/// mapping merges recursively; anything else is right-wins. `dependencies`
/// merges deeply too but concatenates `source_inference` (`merge_value`'s
/// carve-out, ADR-10 § "config-conflict diagnostic").
fn deep_merge(left: &serde_yaml::Value, right: &serde_yaml::Value) -> serde_yaml::Value {
    use serde_yaml::Value;
    let (Value::Mapping(l), Value::Mapping(r)) = (left, right) else {
        return right.clone();
    };
    let mut merged = l.clone();
    for (k, v) in r {
        let entry = match (merged.get(k), v) {
            (Some(lv @ Value::Mapping(_)), Value::Mapping(_)) => {
                if k.as_str() == Some("dependencies") {
                    merge_dependencies_hash(lv, v)
                } else {
                    deep_merge(lv, v)
                }
            }
            _ => v.clone(),
        };
        merged.insert(k.clone(), entry);
    }
    Value::Mapping(merged)
}

/// `Configuration::merge_dependencies_hash` — deep-merge, then
/// `source_inference` is the CONCATENATION `left + right` (kept unless both
/// sides are empty, so an `includes:` chain sees every contributor's entries).
fn merge_dependencies_hash(
    left: &serde_yaml::Value,
    right: &serde_yaml::Value,
) -> serde_yaml::Value {
    let mut out = deep_merge(left, right);
    let lsi = left.get("source_inference").map(ruby_array_raw);
    let rsi = right.get("source_inference").map(ruby_array_raw);
    let mut both_empty = true;
    let mut joined = Vec::new();
    for v in [lsi, rsi].into_iter().flatten() {
        if !v.is_empty() {
            both_empty = false;
        }
        joined.extend(v);
    }
    if !both_empty {
        if let serde_yaml::Value::Mapping(m) = &mut out {
            m.insert(
                serde_yaml::Value::String("source_inference".to_string()),
                serde_yaml::Value::Sequence(joined),
            );
        }
    }
    out
}

/// `Configuration::resolve_paths_in`: each PATH_KEYS entry plus the nested
/// `plugins_io.allowed_paths:` is `Array(v).map { ConfigPath.absolute(p.to_s,
/// base_dir) }` — a present-but-null key stays null (the reference's "not
/// configured"). `cache.path:` is intentionally left as-is upstream.
fn resolve_paths_in(
    out: &mut serde_yaml::Mapping,
    base_dir: &Path,
) -> Result<(), LoadFailure> {
    for key in PATH_KEYS {
        let Some(v) = out.get(key) else { continue };
        if v.is_null() {
            continue;
        }
        let mut resolved = Vec::new();
        for entry in ruby_array_raw(v) {
            resolved.push(serde_yaml::Value::String(
                expand_config_entry(&ruby_to_s(&entry), base_dir)
                    .to_string_lossy()
                    .into_owned(),
            ));
        }
        out.insert(
            serde_yaml::Value::String(key.to_string()),
            serde_yaml::Value::Sequence(resolved),
        );
    }
    // `SCALAR_PATH_KEYS` (v0.4.7): `core_root:` when it is a String.
    if let Some(serde_yaml::Value::String(cr)) = out.get("core_root") {
        let abs = expand_config_entry(cr, base_dir).to_string_lossy().into_owned();
        out.insert(
            serde_yaml::Value::String("core_root".to_string()),
            serde_yaml::Value::String(abs),
        );
    }
    // `resolve_plugins_io_paths!` — `plugins_io:` is a Hash upstream; a
    // non-mapping value is left untouched (the reference's `is_a?(Hash)`
    // gate), and so is an absent / null `allowed_paths`.
    if let Some(serde_yaml::Value::Mapping(plugins_io)) = out.get_mut("plugins_io") {
        if let Some(ap) = plugins_io.get("allowed_paths") {
            if !ap.is_null() {
                let mut resolved = Vec::new();
                for entry in ruby_array_raw(ap) {
                    resolved.push(serde_yaml::Value::String(
                        expand_config_entry(&ruby_to_s(&entry), base_dir)
                            .to_string_lossy()
                            .into_owned(),
                    ));
                }
                plugins_io.insert(
                    serde_yaml::Value::String("allowed_paths".to_string()),
                    serde_yaml::Value::Sequence(resolved),
                );
            }
        }
    }
    Ok(())
}

/// `Rigor::ConfigPath.absolute(entry, base_dir)` (reference v0.4.8
/// `config_path.rb`): a `~`/`~/` head substitutes `Dir.home`, every other
/// spelling — a `~name` head INCLUDED — is `File.absolute_path`'s literal
/// read (`~drafts/x` names a directory `~drafts`; it is NOT user `drafts`'
/// home, upstream #1510 / `d1779f95f` — `File.expand_path`'s
/// `user name doesn't exist` `ArgumentError` is unreachable here).
/// `Dir.home`'s own `ArgumentError` (no HOME and no passwd answer) rescues
/// to the literal spelling, so this never fails. `.`/`..` then fold
/// LEXICALLY against `base` (no symlink resolution — the `lnk/../sig` case
/// lands on the lexical parent, upstream-verified). `base` is already
/// absolute (the expanded config's directory).
pub(crate) fn expand_config_entry(entry: &str, base: &Path) -> std::path::PathBuf {
    let text = substitute_home(entry);
    let path = Path::new(&text);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    crate::conformance_gate::expand_path(&joined)
}

/// `ConfigPath.absolute`'s `text.sub(HOME_PREFIX, Dir.home)`: only the two
/// spellings the `\A~(?=/|\z)` anchor admits — a bare `~` and `~/…` —
/// substitute; the `~` is replaced and the `/` (or end) that anchored the
/// match stays, exactly `sub`'s regex semantics. `~name` and `~`-free
/// spellings return verbatim. A `Dir.home` `None` is the rescued
/// `ArgumentError`: the spelling comes back literal.
fn substitute_home(text: &str) -> String {
    if text != "~" && !text.starts_with("~/") {
        return text.to_string();
    }
    match dir_home() {
        Some(home) => format!("{home}{}", &text[1..]),
        None => text.to_string(),
    }
}

/// `Dir.home` — MRI's `rb_default_home_dir`: `ENV["HOME"]` verbatim, empty
/// and relative values INCLUDED (a `File.expand_path`-style
/// "non-absolute home" check is not `Dir.home`'s — `ConfigPath`
/// substitutes whatever it returns). HOME-less it asks
/// `getpwnam(getlogin())` FIRST — POSIX allows several login names, each
/// with its own passwd home, on one uid — then `getpwuid(getuid())` for a
/// process with no login(1) ancestor. `None` where MRI raises
/// `ArgumentError` ("couldn't find home for uid"); the `ConfigPath` caller
/// rescues it into the literal spelling. The NSS chain — not an
/// `/etc/passwd` scan — is what makes a macOS OpenDirectory-only account
/// resolve here exactly as the reference's does (#346).
pub(crate) fn dir_home() -> Option<String> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(home.to_string_lossy().into_owned());
    }
    login_home().or_else(current_uid_home)
}

/// `rb_getpwdirnam_for_login(rb_getlogin())`: the login(1)-recorded name's
/// passwd home — `getlogin()` NULL (no login ancestor) or a `getpwnam` miss
/// both decline to the `getpwuid` fallback, as MRI's chain does.
#[cfg(unix)]
fn login_home() -> Option<String> {
    let login = unsafe { libc::getlogin() };
    if login.is_null() {
        return None;
    }
    passwd_home_of(unsafe { std::ffi::CStr::from_ptr(login) })
}

/// `rb_getpwdiruid()`: `getpwuid(getuid())`'s home — MRI's fallback for a
/// process the login database does not name.
#[cfg(unix)]
fn current_uid_home() -> Option<String> {
    passwd_entry_with(|pwd, buf, cap, out| unsafe {
        libc::getpwuid_r(libc::getuid(), pwd, buf, cap, out)
    })
}

/// `getpwnam(name)`'s home — `Pathname#expand_path`'s `~user` lookup
/// (`File.expand_path` on `BUNDLE_GEMFILE`). `None` where that raises
/// `ArgumentError` (`user … doesn't exist`), including a name `CString`
/// cannot hold. Not used by `ConfigPath`: the reference leaves `~name`
/// literal on config paths (#631).
#[cfg(unix)]
pub(crate) fn passwd_home_named(name: &str) -> Option<String> {
    let Ok(name) = std::ffi::CString::new(name) else {
        return None;
    };
    passwd_home_of(&name)
}

/// See [`passwd_home_named`]. No passwd database: the caller treats `~user`
/// as the reference's raising expansion.
#[cfg(not(unix))]
pub(crate) fn passwd_home_named(_name: &str) -> Option<String> {
    None
}

/// `getpwnam_r(name)`: `name`'s passwd home — the reentrant form, so a
/// config load racing another thread's NSS use cannot tear a `getpwnam`
/// static buffer.
#[cfg(unix)]
fn passwd_home_of(name: &std::ffi::CStr) -> Option<String> {
    passwd_entry_with(|pwd, buf, cap, out| unsafe {
        libc::getpwnam_r(name.as_ptr(), pwd, buf, cap, out)
    })
}

/// One `getpw*_r` lookup: a `sysconf(_SC_GETPW_R_SIZE_MAX)`-sized buffer
/// (1 KiB where sysconf cannot say), grown on `ERANGE`; the `pw_dir` of the
/// first entry `f` fills, `None` on a miss or a lookup error.
#[cfg(unix)]
fn passwd_entry_with(
    f: impl Fn(*mut libc::passwd, *mut libc::c_char, usize, *mut *mut libc::passwd) -> libc::c_int,
) -> Option<String> {
    let mut cap = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    if cap <= 0 {
        cap = 1024;
    }
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    for _ in 0..4 {
        let mut buf = vec![0u8; cap as usize];
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let rc = f(
            &mut pwd,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
            &mut out,
        );
        if !out.is_null() {
            let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) };
            return Some(dir.to_string_lossy().into_owned());
        }
        if rc != libc::ERANGE {
            return None;
        }
        cap = cap.saturating_mul(4);
    }
    None
}

/// Non-unix `Dir.home` has no passwd chain; the env-only answer above plus
/// `None` here keeps `~` literal, the pre-change fallback on those targets.
#[cfg(not(unix))]
fn login_home() -> Option<String> {
    None
}

/// See [`login_home`].
#[cfg(not(unix))]
fn current_uid_home() -> Option<String> {
    None
}

/// Whether `path` matches any of the `exclude:` `patterns`, matched with the
/// reference's `File.fnmatch?` and NO flags (`reject_excluded`) — every `*`
/// spans `/`, consecutive `*`s collapse (so `a/**/b` never matches `a/b`),
/// `[…]` is a character class, `\` escapes, and the leading-period rule
/// applies at path position 0.
///
/// The raw pattern-vs-string match [`ExcludeSet`] applies to each spelling
/// it derives; kept for the matcher-level tests. `check`'s expansion filter
/// and the LSP's per-buffer gate both go through [`ExcludeSet`], which
/// reaches the same `dir.c` port — a second implementation of the glob rule
/// is exactly the drift the retired `glob::Pattern` stage-1 gate was.
#[cfg(test)]
#[must_use]
pub fn matches_exclude(patterns: &[String], path: &str) -> bool {
    let path: Vec<char> = path.chars().collect();
    patterns.iter().any(|pat| {
        let pat: Vec<char> = pat.chars().collect();
        crate::conformance_gate::fnmatch_chars(&pat, &path)
    })
}

/// `Configuration#exclude_patterns` bound to the directory relative patterns
/// are matched against — a port of the reference's v0.4.3
/// `PathExpansion.reject_excluded` / `excluded?` (#1576, upstream #1858).
///
/// - An ABSOLUTE pattern (leading `/`) is matched against the file's logical
///   absolute path (`File.absolute_path(path, Dir.pwd)`), then its real path.
/// - A RELATIVE pattern (a leading run of `./` dropped) is matched against the
///   path relative to `base`, the config file's directory (the working
///   directory with no config), and against `/` + that relative path (so the
///   unanchored `**/tmp/**` reaches a top-level `tmp/x.rb`). The LOGICAL
///   relative path counts only for a file inside `base`; otherwise the REAL
///   path relative to the real base (a `../…` spelling) is used. No directory
///   name above `base` is ever shown to a pattern, so `**/tmp/**` cannot
///   exclude a project that merely lives under a `tmp/`.
///
/// Every match is `File.fnmatch?` with no flags
/// ([`crate::conformance_gate::fnmatch_chars`]).
pub struct ExcludeSet {
    absolute: Vec<Vec<char>>,
    relative: Vec<Vec<char>>,
    cwd: std::path::PathBuf,
    /// `File.absolute_path(base)`.
    base: String,
    /// `File.realpath(base)`, or `base` when it cannot be resolved.
    real_base: String,
}

impl ExcludeSet {
    /// `base` is the config file's directory (or the working directory) and
    /// `cwd` the directory relative path arguments are spelled from.
    #[must_use]
    pub fn new(patterns: &[String], base: &Path, cwd: &Path) -> Self {
        let mut absolute = Vec::new();
        let mut relative = Vec::new();
        for pattern in patterns {
            if pattern.starts_with('/') {
                absolute.push(pattern.chars().collect());
            } else {
                relative.push(strip_dot_slashes(pattern).chars().collect());
            }
        }
        let cwd = lexical_absolute(cwd, Path::new("/"));
        let base_path = lexical_absolute(base, &cwd);
        let real_base = real_directory(&base_path);
        Self {
            absolute,
            relative,
            cwd,
            base: base_path.to_string_lossy().into_owned(),
            real_base: real_base.to_string_lossy().into_owned(),
        }
    }

    /// Whether `path` (spelled from `cwd`) is excluded.
    #[must_use]
    pub fn excludes(&self, path: &str) -> bool {
        self.excludes_cached(path, &mut HashMap::new())
    }

    /// Drop the excluded paths, keeping order (`reject_excluded`).
    pub fn retain_unexcluded<Q: AsRef<str>>(&self, files: &mut Vec<Q>) {
        if self.absolute.is_empty() && self.relative.is_empty() {
            return;
        }
        let mut real_dirs = HashMap::new();
        files.retain(|f| !self.excludes_cached(f.as_ref(), &mut real_dirs));
    }

    fn excludes_cached(
        &self,
        path: &str,
        real_dirs: &mut HashMap<std::path::PathBuf, std::path::PathBuf>,
    ) -> bool {
        let logical_path = lexical_absolute(Path::new(path), &self.cwd);
        let logical = logical_path.to_string_lossy().into_owned();
        let prefix = format!("{}/", self.base);
        let inside = logical.starts_with(&prefix);
        if inside && self.matches_relative(&logical[prefix.len()..]) {
            return true;
        }
        if self.matches_absolute(&logical) {
            return true;
        }
        let real = match (logical_path.parent(), logical_path.file_name()) {
            (Some(dir), Some(name)) => real_dirs
                .entry(dir.to_path_buf())
                .or_insert_with(|| real_directory(dir))
                .join(name)
                .to_string_lossy()
                .into_owned(),
            _ => logical.clone(),
        };
        if real == logical && inside && self.real_base == self.base {
            return false;
        }
        self.matches_relative(&relative_path(&real, &self.real_base))
            || (real != logical && self.matches_absolute(&real))
    }

    fn matches_absolute(&self, path: &str) -> bool {
        if self.absolute.is_empty() {
            return false;
        }
        let path: Vec<char> = path.chars().collect();
        self.absolute.iter().any(|p| crate::conformance_gate::fnmatch_chars(p, &path))
    }

    fn matches_relative(&self, relative: &str) -> bool {
        if self.relative.is_empty() {
            return false;
        }
        let plain: Vec<char> = relative.chars().collect();
        let rooted: Vec<char> = std::iter::once('/').chain(relative.chars()).collect();
        self.relative.iter().any(|p| {
            crate::conformance_gate::fnmatch_chars(p, &plain)
                || crate::conformance_gate::fnmatch_chars(p, &rooted)
        })
    }
}

/// `pattern.sub(%r{\A(?:\./+)+}, "")`.
fn strip_dot_slashes(pattern: &str) -> &str {
    let mut rest = pattern;
    while let Some(tail) = rest.strip_prefix("./") {
        rest = tail.trim_start_matches('/');
    }
    rest
}

/// `CoreRoot.real_path`: the realpath of the nearest existing ancestor, with
/// the missing tail re-appended.
fn core_root_real_path(path: &Path) -> std::path::PathBuf {
    let mut existing = path.to_path_buf();
    let mut missing = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(std::ffi::OsStr::to_os_string) else {
            break;
        };
        missing.push(name);
        if !existing.pop() {
            break;
        }
    }
    let mut out = std::fs::canonicalize(&existing).unwrap_or(existing);
    for m in missing.into_iter().rev() {
        out.push(m);
    }
    out
}

/// Whether `dir` holds a `**/*.rbs` (`RootedGlob`: hidden entries skipped,
/// symlinked directories not followed).
fn has_rbs(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            return false;
        }
        let Ok(ft) = e.file_type() else {
            return false;
        };
        if ft.is_dir() {
            has_rbs(&e.path())
        } else {
            name.ends_with(".rbs") && e.path().is_file()
        }
    })
}

/// `File.absolute_path(path, dir)`: joined onto `dir` when relative, then
/// `.`/`..` folded lexically (no filesystem access).
pub(crate) fn lexical_absolute(path: &Path, dir: &Path) -> std::path::PathBuf {
    use std::path::Component;
    let joined = if path.is_absolute() { path.to_path_buf() } else { dir.join(path) };
    let mut out = std::path::PathBuf::from("/");
    for c in joined.components() {
        match c {
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// `File.realpath(dir) rescue File.absolute_path(dir)`.
fn real_directory(dir: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// The reference's `relative_path`: a byte strip inside `base`, else
/// `Pathname#relative_path_from` (both sides absolute and folded).
fn relative_path(absolute: &str, base: &str) -> String {
    if let Some(rest) = absolute.strip_prefix(&format!("{base}/")) {
        return rest.to_string();
    }
    let a: Vec<&str> = absolute.split('/').filter(|s| !s.is_empty()).collect();
    let b: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut parts: Vec<&str> = std::iter::repeat_n("..", b.len() - common).collect();
    parts.extend(&a[common..]);
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_disable_and_exclude() {
        let yaml = "disable:\n  - undefined-method\n  - call.wrong-arity\nexclude:\n  - \"vendor/**\"\n  - \"db/schema.rb\"\n";
        let cfg: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(cfg.disable, vec!["undefined-method", "call.wrong-arity"]);
        assert_eq!(cfg.exclude, vec!["vendor/**", "db/schema.rb"]);
        // The expanded matcher drops the aliased + canonical rules.
        let m = cfg.disable_matcher();
        assert!(m.suppresses("call.undefined-method"));
        assert!(m.suppresses("call.wrong-arity"));
    }

    #[test]
    fn paths_defaults_to_lib_and_parses() {
        // ADR-0040: `paths:` is the bare-`check` scan roots; default `["lib"]`.
        let empty: Config = serde_yaml::from_str("disable: []\n").unwrap();
        assert_eq!(empty.paths, vec!["lib"], "absent paths: ⇒ [\"lib\"]");
        assert_eq!(Config::default().paths, vec!["lib"]);
        let cfg: Config = serde_yaml::from_str("paths:\n  - app\n  - lib\n").unwrap();
        assert_eq!(cfg.paths, vec!["app", "lib"]);
    }

    /// Issue #199 — `ruby_array` is Ruby's `Array(x).map(&:to_s)`.
    #[test]
    fn ruby_array_semantics() {
        let v = |s: &str| serde_yaml::from_str::<serde_yaml::Value>(s).unwrap();
        assert_eq!(ruby_array(&v("other")).unwrap(), vec!["other"], "scalar wraps");
        assert_eq!(ruby_array(&v("[a, b]")).unwrap(), vec!["a", "b"], "list is itself");
        assert_eq!(ruby_array(&v("~")).unwrap(), Vec::<String>::new(), "Array(nil) == []");
        assert_eq!(ruby_array(&v("1")).unwrap(), vec!["1"], "Integer#to_s");
        assert_eq!(ruby_array(&v("true")).unwrap(), vec!["true"], "true.to_s");
        assert_eq!(ruby_array(&v("1.5")).unwrap(), vec!["1.5"], "Float#to_s");
        assert_eq!(ruby_array(&v("[1, false, ~, x]")).unwrap(), vec!["1", "false", "", "x"]);
        // `Array()` accepts even collections: a mapping becomes its `to_a`
        // pairs and each element renders through `to_s` — `{"a" => 1}` →
        // `[["a", 1]]` → `'["a", 1]'` (Hash#to_a → Array#to_s). Never an
        // error: a wrongly-shaped key loads as the same inert tokens the
        // reference stores.
        assert_eq!(ruby_array(&v("{a: 1}")).unwrap(), vec![r#"["a", 1]"#]);
        assert_eq!(ruby_array(&v("[[a]]")).unwrap(), vec![r#"["a"]"#]);
        assert_eq!(ruby_array(&v("[{a: 1}]")).unwrap(), vec![r#"{"a" => 1}"#]);
    }

    /// Issue #199 — every list key accepts a scalar through the ONE shared
    /// adapter, and a scalar key never discards the rest of the document.
    #[test]
    fn scalar_list_keys_parse_and_keep_other_keys() {
        let yaml = "paths: other\nexclude: vendor/x.rb\ndisable: call.undefined-method\n\
                    plugins: rigor-activesupport-core-ext\nsignature_paths: types\nbaseline: b.yml\n";
        let cfg = Config::parse_or_warn(yaml, "test");
        assert_eq!(cfg.paths, vec!["other"]);
        assert_eq!(cfg.exclude, vec!["vendor/x.rb"]);
        assert_eq!(cfg.disable, vec!["call.undefined-method"]);
        assert_eq!(cfg.plugins, vec!["rigor-activesupport-core-ext"]);
        assert_eq!(cfg.signature_paths, vec!["types"]);
        assert_eq!(cfg.baseline_path().as_deref(), Some("b.yml"));
        // Mixed: one scalar key alongside a list key.
        let cfg = Config::parse_or_warn("paths: other\ndisable: [call.undefined-method]\n", "t");
        assert_eq!(cfg.paths, vec!["other"]);
        assert_eq!(cfg.disable, vec!["call.undefined-method"]);
        // Non-string scalars go through `to_s`.
        let cfg = Config::parse_or_warn("paths: 1\ndisable: true\n", "t");
        assert_eq!(cfg.paths, vec!["1"]);
        assert_eq!(cfg.disable, vec!["true"]);
    }

    /// Issue #199 — explicit null: `Array(nil) == []` for every list key
    /// except `signature_paths`, which the reference keeps `nil` (default
    /// discovery, not an explicit declaration).
    #[test]
    fn null_list_keys_follow_the_reference() {
        let yaml = "paths: ~\nexclude:\ndisable: ~\nplugins: ~\nsignature_paths: ~\n";
        let cfg = Config::parse_or_warn(yaml, "test");
        assert!(cfg.paths.is_empty());
        assert!(cfg.exclude.is_empty());
        assert!(cfg.disable.is_empty());
        assert!(cfg.plugins.is_empty());
        assert_eq!(cfg.signature_paths, vec!["sig"], "null => default discovery");
        assert!(cfg.explicit_signature_paths().is_none(), "null is not a declaration");
        // `paths: ~` is still DECLARED (the key is in the file).
        assert!(cfg.paths_explicitly_declared());
    }

    /// Issue #199 — a scalar-valued key is recorded as declared exactly as a
    /// list would be (drives the upstream #684 discovery widening and the
    /// config audit's explicit-`signature_paths` check).
    #[test]
    fn scalar_keys_are_declared() {
        let cfg = Config::parse_or_warn("paths: other\nsignature_paths: sig\n", "test");
        assert!(cfg.paths_explicitly_declared());
        assert!(cfg.declares_key("paths"));
        assert_eq!(cfg.explicit_signature_paths(), Some(&["sig".to_string()][..]));
        // The loader path records the same.
        let dir = std::env::temp_dir()
            .join(format!("rigor_cfg_scalar_{}_{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");
        std::fs::write(&path, "paths: other\n").unwrap();
        match Config::read(&path) {
            ConfigRead::Parsed(cfg) => {
                // Resolved at load against the file's directory (#158).
                assert_eq!(cfg.paths, vec![dir.join("other").display().to_string()]);
                assert!(cfg.paths_explicitly_declared());
            }
            _ => panic!("a scalar `paths:` must parse, not fall back as malformed"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_keys_are_ignored() {
        // A key outside our subset must not error (reference schema is large).
        let yaml = "disable:\n  - undefined-method\nseverity_overrides:\n  foo: bar\nplugins:\n  - whatever\n";
        let cfg: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(cfg.disable, vec!["undefined-method"]);
        assert!(cfg.exclude.is_empty());
    }

    #[test]
    fn parses_plugins_list() {
        // ADR-25: `plugins:` is a typed list of plugin ids. Both the gem-name
        // and manifest-id spellings are accepted at the config layer (the
        // index's `with_plugins` normalises gem-name ↔ manifest-id).
        let yaml = "plugins:\n  - rigor-activesupport-core-ext\n  - activesupport-core-ext\n";
        let cfg: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            cfg.plugins,
            vec!["rigor-activesupport-core-ext", "activesupport-core-ext"]
        );
    }

    #[test]
    fn absent_plugins_is_empty() {
        // No `plugins:` key ⇒ empty list ⇒ the default no-config path (gating).
        let cfg: Config = serde_yaml::from_str("disable: []\n").unwrap();
        assert!(cfg.plugins.is_empty());
    }

    #[test]
    fn empty_document_is_default() {
        // An empty / whitespace-only file deserializes to all-defaults.
        let cfg: Config = serde_yaml::from_str("").unwrap_or_default();
        assert!(cfg.disable.is_empty());
        assert!(cfg.exclude.is_empty());
    }

    #[test]
    fn malformed_yaml_yields_default_without_panic() {
        // `Config::load` is file-based; exercise the parse path directly: a
        // non-mapping / broken document must degrade to default, not panic.
        let cfg = Config::parse_or_warn("disable: [unterminated\n", "test");
        assert!(cfg.disable.is_empty());
        assert!(cfg.exclude.is_empty());
    }

    #[test]
    fn read_separates_absent_from_malformed() {
        // The distinction `load` collapses and the LSP reload depends on: a MISSING
        // config means "the defaults are the configuration" (adopt them), a BROKEN
        // one means "I don't know what the configuration is" (keep the last good).
        // Collapsing them is what would drop a user's `disable:` list on the save
        // of a half-written file.
        let dir = std::env::temp_dir()
            .join(format!("rigor_cfg_read_{}_{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".rigor.yml");

        assert!(matches!(Config::read(&path), ConfigRead::Absent(_)), "no file");

        std::fs::write(&path, "disable: [unterminated\n").unwrap();
        // Broken YAML is what the reference DIES on (`rescue
        // ConfigurationError` → `rigor: <file>:<line>:<col>: not valid YAML:
        // <detail>` + exit 64) — `Fatal`, not the degraded default.
        assert!(
            matches!(
                Config::read(&path),
                ConfigRead::Fatal(ref f) if f.code == 64 && f.message.contains("not valid YAML")
            ),
            "broken YAML is a fatal load upstream"
        );

        std::fs::write(&path, "disable:\n  - call.undefined-method\n").unwrap();
        match Config::read(&path) {
            ConfigRead::Parsed(cfg) => {
                assert_eq!(cfg.disable, vec!["call.undefined-method".to_string()]);
                // `present_keys` must survive the new loader — the config audit
                // tells an explicitly-set key from a defaulted one through it.
                assert_eq!(cfg.unknown_keys(), Vec::<&str>::new());
                assert!(cfg.present_keys.contains("disable"));
            }
            _ => panic!("valid YAML must parse"),
        }

        // A DIRECTORY at the config path is neither absent nor malformed: it is
        // a `config path is a directory:` usage error (exit 64) upstream
        // (`read_yaml` rescues `Errno::EISDIR` into a ConfigurationError) — and
        // the LSP treats it like broken (keep the last good config) rather than
        // like a delete.
        let as_dir = dir.join("dir.yml");
        std::fs::create_dir_all(&as_dir).unwrap();
        assert!(matches!(
            Config::read(&as_dir),
            ConfigRead::Fatal(ref f)
                if f.code == 64
                    && f.message
                        == format!("config path is a directory: {}", as_dir.display())
        ));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exclude_glob_matching() {
        let cfg = Config {
            disable: vec![],
            exclude: vec!["vendor/**".into(), "*.rb".into()],
            ..Default::default()
        };
        let m = |path: &str| matches_exclude(&cfg.exclude, path);
        assert!(m("vendor/x/y.rb"));
        assert!(m("a.rb"));
        // `*.rb` matches a bare filename; non-matches stay false.
        assert!(!m("vendor")); // no trailing segment
        assert!(!m("src/lib.txt"));
        // `File.fnmatch?` (no flags), not `glob::Pattern`: consecutive `*`s
        // collapse, so `a/**/b` never matches `a/b` (issue #201).
        let cfg = Config {
            exclude: vec!["a/**/b".into()],
            ..Default::default()
        };
        let m = |path: &str| matches_exclude(&cfg.exclude, path);
        assert!(!m("a/b"));
        assert!(m("a/x/b"));
    }

    #[test]
    fn unterminated_class_is_inert() {
        // An unterminated `[` must never panic; it simply matches nothing.
        let cfg = Config { disable: vec![], exclude: vec!["[".into()], ..Default::default() };
        assert!(!matches_exclude(&cfg.exclude, "anything.rb"));
        assert!(!matches_exclude(&cfg.exclude, "["));
    }

    #[test]
    fn disable_never_suppresses_internal_error() {
        let cfg = Config { disable: vec!["all".into()], exclude: vec![], ..Default::default() };
        assert!(!cfg.disable_matcher().suppresses("internal-error"));
    }

    #[test]
    fn signature_paths_defaults_to_sig() {
        // ADR-0033: an absent key defaults to ["sig"] (reference default), via
        // both the container `#[serde(default)]` and `Config::default()`.
        let present: Config = serde_yaml::from_str("disable: []\n").unwrap();
        assert_eq!(present.signature_paths, vec!["sig".to_string()]);
        assert_eq!(Config::default().signature_paths, vec!["sig".to_string()]);
        assert_eq!(
            Config::default().signature_dirs(),
            vec![std::path::PathBuf::from("sig")]
        );
    }

    #[test]
    fn signature_paths_explicit_list() {
        let cfg: Config =
            serde_yaml::from_str("signature_paths:\n  - sig\n  - vendor/rbs\n").unwrap();
        assert_eq!(cfg.signature_paths, vec!["sig", "vendor/rbs"]);
        assert_eq!(
            cfg.signature_dirs(),
            vec![
                std::path::PathBuf::from("sig"),
                std::path::PathBuf::from("vendor/rbs")
            ]
        );
        // An explicit empty list disables project-sig ingestion entirely.
        let none: Config = serde_yaml::from_str("signature_paths: []\n").unwrap();
        assert!(none.signature_paths.is_empty());
        assert!(none.signature_dirs().is_empty());
    }

    /// Issue #129 (PR #150 review, family 6) + #158: the reference resolves a
    /// relative `signature_paths:` entry at LOAD time against the directory of
    /// the config file that named it (`Configuration.resolve_paths_in` —
    /// `File.expand_path`, so `..` folds lexically and the result is
    /// absolute); oracle-measured with `--config conf/custom.yml` →
    /// `conf/sig` — i.e. the absolute `<dir>/conf/sig`.
    #[test]
    fn signature_paths_resolve_against_the_config_dir() {
        let dir = std::env::temp_dir().join(format!("rigor_cfg_base_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("conf")).unwrap();
        let yml = "signature_paths:\n  - sig\n  - ../shared\n  - /abs/sig\n";
        std::fs::write(dir.join("conf/custom.yml"), yml).unwrap();
        std::fs::write(dir.join(".rigor.yml"), yml).unwrap();
        let ConfigRead::Parsed(cfg) = Config::read(&dir.join("conf/custom.yml")) else {
            panic!("config did not parse");
        };
        assert_eq!(
            cfg.signature_dirs(),
            vec![
                dir.join("conf/sig"),
                dir.join("shared"), // `..` folded lexically at load
                std::path::PathBuf::from("/abs/sig"),
            ]
        );
        // `config_base_dir` is the EXPANDED file's directory (absolute) —
        // `File.dirname(File.expand_path(path))` upstream.
        assert_eq!(
            cfg.config_base_dir(),
            Some(dir.join("conf").as_path())
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Issue #129 (family 7): the `conforms-to` scan runs only on a
    /// `target_ruby:` the reference accepts (oracle: `"3.2"` is a lone
    /// `configuration-error`, exit 1; `"x"` exits 64 before the run).
    #[test]
    fn target_ruby_supported_matches_the_reference_floor() {
        let ok = |yml: &str| serde_yaml::from_str::<Config>(yml).unwrap().target_ruby_supported();
        assert!(Config::default().target_ruby_supported());
        for accepted in [
            "target_ruby: \"3.3\"\n",
            "target_ruby: \"3.4.1\"\n",
            "target_ruby: 3.4\n",
            "target_ruby: 4.0\n",
            "target_ruby: \"4.0.2\"\n",
            "target_ruby: latest\n",
        ] {
            assert!(ok(accepted), "{accepted}");
        }
        for rejected in [
            "target_ruby: \"3.2\"\n",
            "target_ruby: \"x\"\n",
            "target_ruby: 3\n",
            "target_ruby: 3.10\n",
            "target_ruby: \"4.2\"\n",
            "target_ruby: \"3.4.\"\n",
            "target_ruby: [3.4]\n",
        ] {
            assert!(!ok(rejected), "{rejected}");
        }
        // Present but null: the reference formats `nil` as "" and rejects it.
        let mut null: Config = serde_yaml::from_str("target_ruby:\n").unwrap();
        null.present_keys = top_level_keys("target_ruby:\n");
        assert!(!null.target_ruby_supported());
    }

    #[test]
    fn rigor_rs_ruby_namespaced_config() {
        // ADR-0036: the coverage-posture mode lives under the `rigor_rs:` group.
        let cfg: Config = serde_yaml::from_str("rigor_rs:\n  ruby: auto\n").unwrap();
        assert_eq!(cfg.ruby_config_value(), Some("auto"));
        // A path value round-trips verbatim.
        let p: Config = serde_yaml::from_str("rigor_rs:\n  ruby: /opt/ruby/bin/ruby\n").unwrap();
        assert_eq!(p.ruby_config_value(), Some("/opt/ruby/bin/ruby"));
        // Absent group ⇒ None (context default applies).
        assert_eq!(Config::default().ruby_config_value(), None);
        // A stray top-level `ruby:` is NOT the rigor_rs one (must be namespaced).
        let top: Config = serde_yaml::from_str("ruby: auto\n").unwrap();
        assert_eq!(top.ruby_config_value(), None);
    }

    /// `bp.nil? ? nil : bp.to_s` (issue #1117): scalars read as their
    /// Ruby `to_s`; a collection stays unmodelled.
    #[test]
    fn bundler_values_read_through_to_s() {
        use serde_yaml::Value;
        let set = |v: Value| BundlerValue::from_yaml(Some(&v));
        assert_eq!(BundlerValue::from_yaml(None), BundlerValue::Unset);
        assert_eq!(set(Value::Null), BundlerValue::Unset);
        assert_eq!(set(Value::String("deps".into())), BundlerValue::Set("deps".into()));
        assert_eq!(set(Value::Number(1.into())), BundlerValue::Set("1".into()));
        assert_eq!(set(Value::Number(1.5.into())), BundlerValue::Set("1.5".into()));
        assert_eq!(set(Value::Bool(true)), BundlerValue::Set("true".into()));
        assert_eq!(set(Value::Bool(false)), BundlerValue::Set("false".into()));
        assert_eq!(set(Value::Sequence(vec![])), BundlerValue::Unmodelled);
    }

    #[test]
    fn effective_plugins_auto_detects_and_dedups() {
        let dir = std::env::temp_dir().join(format!("rigor_eff_plugins_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Gemfile.lock"),
            "GEM\n  specs:\n    activesupport (7.1.3)\n\nDEPENDENCIES\n  activesupport\n",
        )
        .unwrap();
        // Default (auto_detect on): the overlay is auto-added.
        let cfg = Config::default();
        assert_eq!(cfg.effective_plugins(&dir), vec!["activesupport-core-ext".to_string()]);
        // An explicit entry is not double-added. The entry spells the GEM
        // name (issue #157 — a bare manifest id is a `require` miss, not an
        // activation).
        let explicit = Config {
            plugins: vec!["rigor-activesupport-core-ext".into()],
            ..Default::default()
        };
        assert_eq!(explicit.effective_plugins(&dir), vec!["activesupport-core-ext".to_string()]);
        // auto_detect off → only the explicit list.
        let off = Config { bundler: BundlerConfig { auto_detect: false, ..Default::default() }, ..Default::default() };
        assert!(off.effective_plugins(&dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn baseline_path_coercion() {
        // String → Some(path); false / null / absent → None (ADR-22 WD2).
        let s: Config = serde_yaml::from_str("baseline: .rigor-baseline.yml\n").unwrap();
        assert_eq!(s.baseline_path().as_deref(), Some(".rigor-baseline.yml"));
        let f: Config = serde_yaml::from_str("baseline: false\n").unwrap();
        assert_eq!(f.baseline_path(), None);
        let n: Config = serde_yaml::from_str("disable: []\n").unwrap();
        assert_eq!(n.baseline_path(), None);
    }
}

#[cfg(test)]
mod bleeding_edge_selector_tests {
    use super::*;

    fn sel(yaml: &str) -> BleedingEdgeSelector {
        Config::parse_or_warn(yaml, "test").bleeding_edge_selector()
    }

    /// The reference's `coerce_bleeding_edge` shapes: false/absent → None,
    /// true → All, list → List, `{all: true, except: [...]}` → All-with-except,
    /// `{all: false}` / garbage → None (degrade, never abort).
    #[test]
    fn selector_coercion_matches_reference_shapes() {
        assert_eq!(sel(""), BleedingEdgeSelector::None);
        assert_eq!(sel("bleeding_edge: false\n"), BleedingEdgeSelector::None);
        assert_eq!(
            sel("bleeding_edge: true\n"),
            BleedingEdgeSelector::All { except: Vec::new() }
        );
        assert_eq!(
            sel("bleeding_edge:\n  - use-of-void-value\n"),
            BleedingEdgeSelector::List(vec!["use-of-void-value".into()])
        );
        assert_eq!(
            sel("bleeding_edge:\n  all: true\n  except:\n    - use-of-void-value\n"),
            BleedingEdgeSelector::All { except: vec!["use-of-void-value".into()] }
        );
        assert_eq!(sel("bleeding_edge:\n  all: false\n"), BleedingEdgeSelector::None);
        assert_eq!(sel("bleeding_edge: 42\n"), BleedingEdgeSelector::None);
    }

    /// `activates`: None never; All unless excepted; List by membership —
    /// unknown ids inert in both list positions.
    #[test]
    fn selector_activation() {
        let id = "use-of-void-value";
        assert!(!BleedingEdgeSelector::None.activates(id));
        assert!(BleedingEdgeSelector::All { except: vec![] }.activates(id));
        assert!(!BleedingEdgeSelector::All { except: vec![id.into()] }.activates(id));
        assert!(BleedingEdgeSelector::List(vec![id.into()]).activates(id));
        assert!(!BleedingEdgeSelector::List(vec!["nope".into()]).activates(id));
    }
}

#[cfg(test)]
mod severity_config_tests {
    use super::*;
    use crate::severity::{Profile, ResolvedSeverity};

    fn cfg(yaml: &str) -> Config {
        Config::parse_or_warn(yaml, "test")
    }

    /// `severity_profile:` parses all three names; anything else (absent, a
    /// non-string, an unknown name) degrades to `balanced` — never aborts.
    #[test]
    fn severity_profile_parses_known_names() {
        assert_eq!(cfg("severity_profile: lenient\n").severity_profile(), Profile::Lenient);
        assert_eq!(cfg("severity_profile: balanced\n").severity_profile(), Profile::Balanced);
        assert_eq!(cfg("severity_profile: strict\n").severity_profile(), Profile::Strict);
    }

    #[test]
    fn severity_profile_degrades_to_balanced() {
        // Absent key.
        assert_eq!(Config::default().severity_profile(), Profile::Balanced);
        assert_eq!(cfg("disable: []\n").severity_profile(), Profile::Balanced);
        // Wrong type (an integer, not a string).
        assert_eq!(cfg("severity_profile: 42\n").severity_profile(), Profile::Balanced);
        // Unknown name.
        assert_eq!(cfg("severity_profile: unknown\n").severity_profile(), Profile::Balanced);
    }

    /// `severity_overrides:` accepts a rule id, a family key, and both a
    /// QUOTED and a bare `off` (see the YAML-trap divergence note on
    /// [`Config::severity_overrides`] — this crate's YAML parser does not
    /// fold `off` to a boolean the way the reference's Psych does); drops a
    /// literal `false`/`true` value, an integer value, and an unknown
    /// severity name.
    #[test]
    fn severity_overrides_parses_valid_entries_and_drops_invalid_ones() {
        let yaml = "severity_overrides:\n  \
                    call.undefined-method: warning\n  \
                    call: \"off\"\n  \
                    dump.type: off\n  \
                    def.method-visibility-mismatch: false\n  \
                    def.ivar-write-mismatch: 42\n  \
                    flow.dead-assignment: not-a-severity\n";
        let overrides = cfg(yaml).severity_overrides();
        assert!(overrides.contains(&("call.undefined-method".to_string(), ResolvedSeverity::Warning)));
        assert!(overrides.contains(&("call".to_string(), ResolvedSeverity::Off)));
        // A BARE (unquoted) `off` is not a YAML 1.2 boolean literal in this
        // crate — it parses as the plain string "off", so it resolves to the
        // Off severity same as the quoted spelling above.
        assert!(overrides.contains(&("dump.type".to_string(), ResolvedSeverity::Off)));
        // A literal `false` DOES fold to a real YAML boolean here (unlike
        // `off`) — not a string, so it is dropped like any other non-string
        // value; same for an integer and an unrecognized severity name.
        assert!(!overrides.iter().any(|(k, _)| k == "def.method-visibility-mismatch"));
        assert!(!overrides.iter().any(|(k, _)| k == "def.ivar-write-mismatch"));
        assert!(!overrides.iter().any(|(k, _)| k == "flow.dead-assignment"));
        assert_eq!(overrides.len(), 3);
    }

    #[test]
    fn severity_overrides_absent_is_empty() {
        assert!(Config::default().severity_overrides().is_empty());
        assert!(cfg("disable: []\n").severity_overrides().is_empty());
    }

    #[test]
    fn severity_overrides_literal_boolean_value_is_dropped() {
        // Isolated repro of the actual (not the assumed) YAML edge case: a
        // literal `false`/`true` value folds to a real boolean in this
        // crate's parser and must not be mistaken for a severity string.
        let overrides = cfg("severity_overrides:\n  call: false\n").severity_overrides();
        assert!(overrides.is_empty());
        let overrides = cfg("severity_overrides:\n  call: true\n").severity_overrides();
        assert!(overrides.is_empty());
    }

    #[test]
    fn severity_overrides_bare_off_is_not_a_yaml_boolean_here() {
        // Contrast case for the divergence note: the reference's Ruby Psych
        // loader (YAML 1.1) folds bare `off` to boolean `false`; this crate's
        // parser (YAML 1.2 Core Schema) does not, so it resolves normally.
        // The LOAD path closes the divergence (issue #253) — see the
        // `bare_psych_severity_booleans_die_like_the_reference` tests below —
        // but this direct `parse_or_warn` construction bypasses it.
        let overrides = cfg("severity_overrides:\n  call: off\n").severity_overrides();
        assert_eq!(overrides, vec![("call".to_string(), ResolvedSeverity::Off)]);
    }

    // ------------------------------------------------------------------
    // Issue #253 — the LOAD path (`Config::read`, which runs
    // `flip_psych_boolean_severities` per file before the include merge):
    // a bare `off`/`on`/`no`/`yes` severity is a Psych 1.1 boolean, so the
    // load must die with the reference's exact `a YAML boolean` error —
    // quoted, tagged and plain non-boolean spellings stay accepted.
    // ------------------------------------------------------------------

    fn read_config(dir: &Path, yaml: &str) -> ConfigRead {
        let path = dir.join("issue253.yml");
        std::fs::write(&path, yaml).unwrap();
        Config::read(&path)
    }

    fn fatal(dir: &Path, yaml: &str) -> LoadFailure {
        match read_config(dir, yaml) {
            ConfigRead::Fatal(f) => f,
            ConfigRead::Parsed(_) => panic!("this config must die like the reference: {yaml}"),
            ConfigRead::Absent(m) => panic!("config absent: {m}"),
        }
    }

    const BOOLEAN_OFF: &str = "severity_overrides[\"call\"] is false, a YAML boolean \
                              — did you mean the string \"off\"? Bare off/on/no/yes/true/false \
                              are parsed as booleans; quote the severity (e.g. \"off\").";

    /// The brief's rows: family, rule id and plugin-id key forms all reach the
    /// same value check, with the reference's exact message and exit 64.
    #[test]
    fn bare_psych_severity_booleans_die_like_the_reference() {
        let dir = cfg_dir("sevbool");
        let off = fatal(&dir, "severity_overrides:\n  call: off\n");
        assert_eq!(off.message, BOOLEAN_OFF, "family key form");
        assert_eq!(off.code, 64);

        let rule = fatal(&dir, "severity_overrides:\n  call.undefined-method: no\n");
        assert_eq!(
            rule.message,
            BOOLEAN_OFF.replace("\"call\"", "\"call.undefined-method\""),
            "rule-id key form (a bare `no` is false, hint included)"
        );

        let plugin = fatal(&dir, "severity_overrides:\n  plugin.rails-routes: off\n");
        assert_eq!(
            plugin.message,
            BOOLEAN_OFF.replace("\"call\"", "\"plugin.rails-routes\""),
            "plugin-id key form"
        );

        // Case-insensitive, like Psych's ScalarScanner.
        let caseful = fatal(&dir, "severity_overrides:\n  call: OFF\n");
        assert_eq!(caseful.message, BOOLEAN_OFF, "case-insensitive `OFF`");

        // Flow style, and a bare `on`/`yes` — `true`, so no hint.
        let flow = fatal(&dir, "severity_overrides: {call: on}\n");
        assert_eq!(
            flow.message,
            "severity_overrides[\"call\"] is true, a YAML boolean Bare off/on/no/yes/true/false \
             are parsed as booleans; quote the severity (e.g. \"off\")."
        );
        let yes = fatal(&dir, "severity_overrides:\n  call: YES\n");
        assert_eq!(yes.message, flow.message, "case-insensitive `YES`");

        // A merge-key source resolves its scalars too.
        let merged = fatal(&dir, "severity_overrides:\n  <<: {call: off}\n");
        assert_eq!(merged.message, BOOLEAN_OFF, "`<<` merge source");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Duplicate keys: the LAST occurrence decides, on both parsers.
    #[test]
    fn duplicate_severity_spellings_last_wins() {
        let dir = cfg_dir("sevdup");
        // A quoted spelling AFTER a bare one wins and the config loads —
        // Psych keeps the last duplicate's String.
        match read_config(&dir, "severity_overrides:\n  call: off\n  call: \"off\"\n") {
            ConfigRead::Parsed(cfg) => {
                assert_eq!(
                    cfg.severity_overrides(),
                    vec![("call".to_string(), ResolvedSeverity::Off)]
                );
            }
            _ => panic!("the later QUOTED occurrence wins on both engines — this must load"),
        }
        // A bare boolean AFTER a quoted spelling wins and dies.
        let bare_last = read_config(&dir, "severity_overrides:\n  call: \"off\"\n  call: off\n");
        assert!(
            matches!(bare_last, ConfigRead::Fatal(f) if f.message == BOOLEAN_OFF),
            "the later bare occurrence wins"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `severity_profile: off` is a Psych boolean and dies UNCAUGHT upstream
    /// (`false.to_sym` NoMethodError, exit 1) — it does not share the
    /// overrides' exit-64 boolean check. The backtrace is un-mirrored, as for
    /// every uncaught shape.
    #[test]
    fn bare_profile_boolean_takes_the_uncaught_path() {
        let dir = cfg_dir("sevprof");
        let f = fatal(&dir, "severity_profile: off\n");
        assert_eq!(f.message, "undefined method 'to_sym' for false");
        assert_eq!(f.code, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Must-still-load controls: quoting, an explicit tag, and a plain
    /// non-boolean severity name all stay Strings on both parsers.
    #[test]
    fn quoted_tagged_and_plain_severities_still_load() {
        let dir = cfg_dir("sevok");
        for (tag, yaml, expect) in [
            ("quoted", "severity_overrides:\n  call: \"off\"\n", vec![("call", ResolvedSeverity::Off)]),
            ("tagged", "severity_overrides:\n  call: !!str off\n", vec![("call", ResolvedSeverity::Off)]),
            ("plain word", "severity_overrides:\n  call: warning\n", vec![("call", ResolvedSeverity::Warning)]),
        ] {
            match read_config(&dir, yaml) {
                ConfigRead::Parsed(cfg) => {
                    let want: Vec<(String, ResolvedSeverity)> = expect
                        .into_iter()
                        .map(|(k, s)| (k.to_string(), s))
                        .collect();
                    assert_eq!(cfg.severity_overrides(), want, "control `{tag}` must still load");
                }
                _ => panic!("control `{tag}` must load: {yaml}"),
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The flip runs per FILE, before the include merge — an included file's
    /// bare boolean dies exactly like the main file's own.
    #[test]
    fn an_included_files_bare_boolean_also_dies() {
        let dir = cfg_dir("sevinc");
        std::fs::write(dir.join("inc.yml"), "severity_overrides:\n  call: off\n").unwrap();
        let f = fatal(&dir, "includes: [inc.yml]\n");
        assert_eq!(f.message, BOOLEAN_OFF);
        assert_eq!(f.code, 64);
        std::fs::remove_dir_all(&dir).ok();
    }

    // ------------------------------------------------------------------
    // Issue #158 — `Configuration::load_with_includes` parity: per-file
    // path resolution, include merge order, cycles, `~`, `..` folding.
    // ------------------------------------------------------------------

    /// A fresh temp dir per test (parallel cargo tests share no cwd here —
    /// every path is absolute).
    fn cfg_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rigor_cfg158_{}_{}_{}",
            std::process::id(),
            tag,
            line!()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn parsed(path: &Path) -> Config {
        match Config::read(path) {
            ConfigRead::Parsed(cfg) => *cfg,
            ConfigRead::Fatal(f) => panic!("fatal load: {} (exit {})", f.message, f.code),
            ConfigRead::Absent(m) => panic!("config absent: {m}"),
        }
    }

    /// `paths:` / `signature_paths:` / `pre_eval:` resolve against the FILE's
    /// directory at load; `..` folds lexically; `exclude:` and `baseline:`
    /// are NOT path keys upstream and keep their spelling.
    #[test]
    fn path_keys_resolve_against_the_file_dir() {
        let dir = cfg_dir("keys");
        std::fs::create_dir_all(dir.join("conf")).unwrap();
        std::fs::write(
            dir.join("conf/x.yml"),
            "paths: [src, ../shared]\n\
             signature_paths: [sig]\n\
             pre_eval: [boot/patch.rb]\n\
             exclude: [vendor/**]\n\
             baseline: base.yml\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join("conf/x.yml"));
        assert_eq!(
            cfg.paths,
            vec![
                dir.join("conf/src").display().to_string(),
                dir.join("shared").display().to_string(), // `..` folded
            ]
        );
        assert_eq!(cfg.signature_paths, vec![dir.join("conf/sig").display().to_string()]);
        assert_eq!(
            cfg.pre_eval,
            vec![dir.join("conf/boot/patch.rb").display().to_string()]
        );
        // Not path keys — verbatim.
        assert_eq!(cfg.exclude, vec!["vendor/**"]);
        assert_eq!(cfg.baseline_path().as_deref(), Some("base.yml"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `~`/`~/` expand at the head of a path entry (`ConfigPath.absolute`'s
    /// `Dir.home` substitution); every `~name` — even a user that EXISTS —
    /// stays a literal directory name (`File.absolute_path`, upstream
    /// `d1779f95f`), never an error, so the `user name doesn't exist`
    /// `ArgumentError` is unreachable through config paths.
    #[test]
    fn tilde_expands_at_the_head() {
        let dir = cfg_dir("tilde");
        let home = dir_home().expect("HOME must resolve for this test");
        std::fs::write(
            dir.join(".rigor.yml"),
            "paths: [~/proj, ~/../proj2, literal/~x, ~nonexistent_user_158/x]\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join(".rigor.yml"));
        assert_eq!(cfg.paths[0], format!("{home}/proj"));
        // `~` expands THEN `..` folds lexically — `~/..` is the home's parent.
        let home_parent = Path::new(&home)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/".to_string());
        assert_eq!(cfg.paths[1], format!("{home_parent}/proj2"));
        // `~` NOT at the head stays literal and resolves like any relative path.
        assert_eq!(cfg.paths[2], dir.join("literal/~x").display().to_string());
        // A `~name` head is literal too — joined under the config's directory,
        // never probed in the passwd database, never an error.
        assert_eq!(
            cfg.paths[3],
            dir.join("~nonexistent_user_158/x").display().to_string()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `getpwuid(getuid())` — the `Dir.home` fallback MRI reaches past
    /// `getlogin()` — resolves the current uid to a non-empty home path.
    /// This is the lookup the `/etc/passwd` scan missed for
    /// OpenDirectory-only accounts (#346).
    #[cfg(unix)]
    #[test]
    fn current_uid_home_resolves() {
        let home = current_uid_home().expect("getpwuid_r must answer for the current uid");
        assert!(!home.is_empty());
    }

    /// `includes:` merge order (included first, current overrides), each file
    /// resolving its own relative paths against ITS directory, a missing
    /// include as the exit-64 error, and the `visited + [absolute]` chain
    /// semantics: a diamond is NOT circular, a self-inclusion is.
    #[test]
    fn includes_merge_and_resolve_per_file() {
        let dir = cfg_dir("inc");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(
            dir.join("sub/base.yml"),
            "paths: [bsrc]\ndisable: [call.undefined-method]\nsignature_paths: [bsig]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".rigor.yml"),
            "includes: [sub/base.yml]\npaths: [main]\ndisable: [flow.dead-assignment]\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join(".rigor.yml"));
        // `paths:` from the current file WINS outright (deep_merge is
        // right-wins on sequences); `signature_paths:` survives from the
        // include — resolved against SUB's directory.
        assert_eq!(cfg.paths, vec![dir.join("main").display().to_string()]);
        assert_eq!(
            cfg.signature_paths,
            vec![dir.join("sub/bsig").display().to_string()]
        );
        assert_eq!(cfg.disable, vec!["flow.dead-assignment"]);
        assert!(cfg.declares_key("includes"));

        // Diamond: a and b both include shared — loaded twice, not circular.
        std::fs::write(dir.join("shared.yml"), "disable: [call]\n").unwrap();
        std::fs::write(dir.join("a.yml"), "includes: [shared.yml]\n").unwrap();
        std::fs::write(dir.join("b.yml"), "includes: [shared.yml]\n").unwrap();
        std::fs::write(
            dir.join("diamond.yml"),
            "includes: [a.yml, b.yml]\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join("diamond.yml"));
        assert_eq!(cfg.disable, vec!["call"]);

        // Self-inclusion IS circular.
        std::fs::write(dir.join("cycle.yml"), "includes: [cycle.yml]\n").unwrap();
        match Config::read(&dir.join("cycle.yml")) {
            ConfigRead::Fatal(f) => {
                assert_eq!(f.code, 64);
                assert!(f.message.contains("circular include"), "{}", f.message);
            }
            _ => panic!("a self-include must die upstream"),
        }

        // Missing include — `include not found: "miss.yml" (referenced from …)`.
        std::fs::write(dir.join("miss.yml"), "includes: [nope.yml]\n").unwrap();
        match Config::read(&dir.join("miss.yml")) {
            ConfigRead::Fatal(f) => {
                assert_eq!(f.code, 64);
                assert!(
                    f.message.contains("include not found")
                        && f.message.contains("referenced from"),
                    "{}",
                    f.message
                );
            }
            _ => panic!("a missing include must die upstream"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `DISCOVERY_ORDER` is `.rigor.yml` before `.rigor.dist.yml` — the first
    /// existing wins outright (no implicit merge).
    #[test]
    fn discovery_order_is_local_then_dist() {
        assert_eq!(DISCOVERY_ORDER, [".rigor.yml", ".rigor.dist.yml"]);
    }

    /// Issue #158 review fix — the `not valid YAML` renderer must handle
    /// serde_yaml's THREE position shapes, not only the two-marker one:
    /// `{p} at line L C` (`a: b: c` → `1:5`), `{p} at line L C, {ctx}`
    /// (`paths: [src,` → `2:1`), and `{p} at line L C, {ctx} at line L2 C2`
    /// (`paths: [src` → context's `1:8`). Single-marker strings used to
    /// slice-invert and panic (begin > end). Positions/wording are
    /// oracle-verified.
    #[test]
    fn yaml_error_renders_like_psych() {
        let dir = cfg_dir("psych");
        for (yaml, want) in [
            (
                "a: b: c\n",
                "1:5: not valid YAML: mapping values are not allowed in this context",
            ),
            (
                "paths:\n\t- src\n",
                "2:1: not valid YAML: found character that cannot start any token \
                 while scanning for the next token",
            ),
            (
                "paths: [src,\n",
                "2:1: not valid YAML: did not find expected node content \
                 while parsing a flow node",
            ),
            (
                "paths: [:foo]\n",
                "1:9: not valid YAML: did not find expected node content \
                 while parsing a flow node",
            ),
            (
                "paths: [src\n",
                "1:8: not valid YAML: did not find expected ',' or ']' \
                 while parsing a flow sequence",
            ),
        ] {
            std::fs::write(dir.join("b.yml"), yaml).unwrap();
            match Config::read(&dir.join("b.yml")) {
                ConfigRead::Fatal(f) => {
                    assert_eq!(f.code, 64, "{yaml:?}");
                    assert!(
                        f.message.ends_with(want),
                        "{yaml:?} → {:?} (want …{want:?})",
                        f.message
                    );
                }
                _ => panic!("{yaml:?} must be a fatal parse error"),
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Issue #349 — the `not valid YAML` render reads libyaml's own error, as
    /// Psych's `make_exception` does: the position is `context_mark + 1`
    /// (zero, equal to the problem mark, or no context at all), the detail is
    /// `problem context` joined by a space, and libyaml 0.2.5's `hexdecimal`
    /// spelling is kept. Every row
    /// is the oracle's output (pin f7595e289, Psych 5.3.1 / libyaml 0.2.5).
    #[test]
    fn syntax_error_reads_libyaml_marks() {
        let render = |yaml: &str| {
            crate::psych_doc::parse_first_document(yaml)
                .err()
                .map(|e| (e.line, e.column, psych_detail(&e.problem, e.context.as_deref())))
        };
        for (yaml, line, column, detail) in [
            // Both marks zero: serde shows no position and a `, ` join.
            ("...\n", 1, 1, "did not find expected node content while parsing a block node"),
            ("!x!y a\n", 1, 1, "found undefined tag handle while parsing a node"),
            // Context mark zero, problem mark not: serde shows only `2:1`.
            ("[a\n", 1, 1, "did not find expected ',' or ']' while parsing a flow sequence"),
            // Positioned context on a later line.
            (
                "x: 1\ny: 2\nz: [a, b\n",
                3,
                4,
                "did not find expected ',' or ']' while parsing a flow sequence",
            ),
            // Parser error without a context: Psych's zeroed context mark.
            ("%YAML 1.1\n%YAML 1.1\n--- a\n", 1, 1, "found duplicate %YAML directive"),
            // Reader error: no marks, serde appends `at position N`.
            ("a: \"\u{1}\"\n", 1, 1, "control characters are not allowed"),
            // libyaml 0.2.5's misspelling, for `\x` and `\u` alike.
            (
                "a: \"\\xZZ\"\n",
                1,
                4,
                "did not find expected hexdecimal number while parsing a quoted scalar",
            ),
            (
                "a: \"\\uZZZZ\"\n",
                1,
                4,
                "did not find expected hexdecimal number while parsing a quoted scalar",
            ),
            // Tab-indented mapping entries.
            (
                "a:\n\tb: 1\n",
                2,
                1,
                "found character that cannot start any token while scanning for the next token",
            ),
            (
                "a:\n  b: 1\n\tc: 2\n",
                2,
                6,
                "found a tab character that violates indentation while scanning a plain scalar",
            ),
            // Scanner error whose context mark equals the problem mark.
            ("a: b: c\n", 1, 5, "mapping values are not allowed in this context"),
        ] {
            assert_eq!(render(yaml), Some((line, column, detail.to_string())), "{yaml:?}");
        }
        // A document libyaml parses: the first document only, as Psych.
        assert_eq!(render("a: 1\n"), None);
        assert_eq!(render("a: 1\n--- [\n"), None);
    }

    /// Psych's `safe_load_file` folds a repeated mapping key LAST-WINS at
    /// every level — serde_yaml's `Value` rejects it (`duplicate entry with
    /// key`), so the load goes through the pairwise [`DupOk`] collector.
    #[test]
    fn duplicate_keys_last_wins_like_psych() {
        let dir = cfg_dir("dup");
        std::fs::write(
            dir.join("d.yml"),
            "disable: [call.undefined-method]\ndisable: []\nplugins_io:\n  allowed_paths: [a]\n  allowed_paths: [b]\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join("d.yml"));
        assert!(cfg.disable.is_empty(), "last `disable:` wins");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `safe_load_file` reads the FIRST document only — a `---` follower is
    /// never scanned (serde_yaml's `from_str` errors "more than one
    /// document").
    #[test]
    fn multi_document_reads_doc_one_like_psych() {
        let dir = cfg_dir("multidoc");
        std::fs::write(
            dir.join("m.yml"),
            "paths: [src]\n---\ndisable: [call.undefined-method]\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join("m.yml"));
        // Doc 1's `paths:` is in force (resolved); doc 2's `disable:` never
        // read.
        assert_eq!(cfg.paths, vec![dir.join("src").display().to_string()]);
        assert!(cfg.disable.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// EVERY `<<` merge key applies — a repeated `<<` is not last-wins like
    /// other duplicate keys (oracle: both `<<:` entries merge; both
    /// suppressions land). serde_yaml's `Value::apply_merge` would keep only
    /// the last `<<` — and silently drop the suppression.
    #[test]
    fn duplicate_merge_keys_all_apply_like_psych() {
        let dir = cfg_dir("dupmerge");
        std::fs::write(
            dir.join("m.yml"),
            "severity_overrides:\n  <<: {call.unresolved-toplevel: \"off\"}\n  <<: {call.undefined-method: \"off\"}\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join("m.yml"));
        let overrides = cfg.severity_overrides();
        assert_eq!(
            overrides,
            vec![
                (
                    "call.unresolved-toplevel".to_string(),
                    crate::severity::ResolvedSeverity::Off
                ),
                (
                    "call.undefined-method".to_string(),
                    crate::severity::ResolvedSeverity::Off
                ),
            ]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A `<<` whose value can't merge — a scalar, or a sequence containing a
    /// non-mapping — stays a LITERAL `<<` key (oracle: `mystery: {<<: [a,b]}`
    /// loads `{"<<" => ["a","b"]}` and warns about `mystery`, not a YAML
    /// error; `severity_overrides: {<<: 5}` reaches the coercion as
    /// `severity_overrides["<<"] is 5, a YAML boolean …`).
    #[test]
    fn non_mergeable_merge_key_stays_literal() {
        let dir = cfg_dir("litmerge");
        std::fs::write(dir.join("a.yml"), "mystery: {<<: [a, b]}\npaths: [src]\n").unwrap();
        let cfg = parsed(&dir.join("a.yml"));
        assert!(cfg.present_keys.contains("mystery"));
        assert_eq!(cfg.paths, vec![dir.join("src").display().to_string()]);

        // `<<` inside severity_overrides stays literal → hits the coercion's
        // non-String-value branch, oracle wording.
        std::fs::write(dir.join("b.yml"), "severity_overrides: {<<: 5}\n").unwrap();
        match Config::read(&dir.join("b.yml")) {
            ConfigRead::Fatal(f) => {
                assert_eq!(f.code, 64);
                assert_eq!(
                    f.message,
                    "severity_overrides[\"<<\"] is 5, a YAML boolean \
                     Bare off/on/no/yes/true/false are parsed as booleans; \
                     quote the severity (e.g. \"off\")."
                );
            }
            _ => panic!("literal `<<` must reach coerce_severity_overrides"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A sequence-of-mappings `<<` merges EACH element (earlier wins on
    /// overlap — `or_insert` order), interleaved literal keys stay put.
    #[test]
    fn merge_sequence_and_interleave_like_psych() {
        let dir = cfg_dir("seqmerge");
        std::fs::write(
            dir.join("s.yml"),
            "severity_overrides:\n  <<: [{call.unresolved-toplevel: \"off\"}, {call.unresolved-toplevel: \"info\"}]\n",
        )
        .unwrap();
        let cfg = parsed(&dir.join("s.yml"));
        // Earlier element wins — "off", not the second element's "info".
        assert_eq!(
            cfg.severity_overrides(),
            vec![(
                "call.unresolved-toplevel".to_string(),
                crate::severity::ResolvedSeverity::Off
            )]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Non-String TOP-LEVEL keys ride `data.keys.map(&:to_s)` upstream: `1`
    /// warns `` `1` ``, `[a,b]` warns `` `["a", "b"]` ``, `~` warns `` `` ``,
    /// `{x: 1}` warns `` `{"x" => 1}` `` — never `invalid type: … field
    /// identifier`.
    #[test]
    fn non_string_top_level_keys_warn_not_die() {
        let dir = cfg_dir("nonstrkey");
        for (yaml, want_key) in [
            ("1: one\n", "1"),
            ("? [a, b]\n: v\n", "[\"a\", \"b\"]"),
            ("~: v\n", ""),
            ("? {x: 1}\n: v\n", "{\"x\" => 1}"),
        ] {
            std::fs::write(dir.join("k.yml"), yaml).unwrap();
            let cfg = parsed(&dir.join("k.yml"));
            assert!(
                cfg.unknown_keys().contains(&want_key),
                "{yaml:?} → unknown keys {:?} missing {want_key:?}",
                cfg.unknown_keys()
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Issue #156 — `.rigor.yml` scalars type through Psych's YAML 1.1
    /// `ScalarScanner`, not serde_yaml's 1.2 core schema. Every row is the
    /// oracle's outcome (fresh-dir probes, Ruby 4.0.5 / Psych 5.3.1).
    #[test]
    fn config_scalars_type_like_psych_1_1() {
        let dir = cfg_dir("psych11");
        let read = |yaml: &str| {
            std::fs::write(dir.join("p.yml"), yaml).unwrap();
            Config::read(&dir.join("p.yml"))
        };
        let fatal = |yaml: &str| match read(yaml) {
            ConfigRead::Fatal(f) => (f.code, f.message),
            _ => panic!("{yaml:?} must be fatal"),
        };
        let loads = |yaml: &str| match read(yaml) {
            ConfigRead::Parsed(cfg) => *cfg,
            ConfigRead::Fatal(f) => panic!("{yaml:?} must load: {}", f.message),
            ConfigRead::Absent(_) => unreachable!(),
        };
        // `1_0`, `1,000`, `12:34` (sexagesimal 754) are Integers to Psych.
        for yaml in ["parallel:\n  workers: 1_0\n", "parallel:\n  workers: 1,000\n", "parallel:\n  workers: 12:34\n"] {
            loads(yaml);
        }
        // A bare `no`/`off` is `false`: the coercions name the boolean.
        let (code, msg) = fatal("parallel:\n  workers: no\n");
        assert_eq!(code, 64);
        assert!(msg.ends_with("got false (can't convert false into Integer)"), "{msg}");
        let (code, msg) = fatal("plugins_isolation: off\n");
        assert_eq!(code, 64);
        assert!(msg.ends_with("got false"), "{msg}");
        // `3.3e0` has no exponent sign, so Psych keeps it a String — an
        // invalid version, where serde_yaml read the Float 3.3.
        let (code, msg) = fatal("target_ruby: 3.3e0\n");
        assert_eq!(code, 64);
        assert!(msg.ends_with("got \"3.3e0\""), "{msg}");
        // `yes`/`off` are booleans `bleeding_edge:` accepts.
        loads("bleeding_edge: yes\n");
        loads("bleeding_edge: off\n");
        // `enabled: no` disables the plugin entry.
        let cfg = loads("plugins:\n  - {gem: rigor-nonexistent, enabled: no}\n");
        assert_eq!(
            untag(&cfg.plugins[0]).get("enabled"),
            Some(&serde_yaml::Value::Bool(false))
        );
        // A list entry `on` is `true`, whose `to_s` is the rule id read.
        assert_eq!(loads("disable: [on, call]\n").disable, vec!["true", "call"]);
        // Past serde_yaml's 128-level limit (#580).
        loads(&format!("a: {}{}\n", "[".repeat(200), "]".repeat(200)));
        let (code, msg) = fatal(&format!("{}{}\n", "[".repeat(200), "]".repeat(200)));
        assert_eq!(code, 64);
        assert!(msg.starts_with("config file must be a YAML mapping"), "{msg}");
        // Deep enough to overflow Psych's ToRuby visitor aborts with the
        // reference's SystemStackError (exit 70, no rows) — #1110.
        let (code, msg) = fatal(&format!("x: {}{}\n", "[".repeat(1500), "]".repeat(1500)));
        assert_eq!(code, 70);
        assert_eq!(msg, "analysis aborted: SystemStackError: stack level too deep");
        // A whole-document `false`/`no` is `|| {}` upstream — the defaults.
        loads("no\n");
        // An Integer past `u64` keeps its exact digits through the carrier.
        let (code, msg) = fatal("plugins: [99999999999999999999999]\n");
        assert_eq!(code, 64);
        assert_eq!(
            msg,
            "plugin configuration entry must be a String or Hash, got 99999999999999999999999"
        );
        // `!ruby/encoding` loads an Encoding carrier instead of declining.
        let (code, msg) = fatal("plugins: [!ruby/encoding utf-8]\n");
        assert_eq!(code, 64);
        assert_eq!(
            msg,
            "plugin configuration entry must be a String or Hash, got #<Encoding:UTF-8>"
        );
        let cfg = loads("x: !ruby/encoding utf-8\n");
        assert_eq!(cfg.unknown_keys(), vec!["x"]);
        let (code, msg) = fatal("target_ruby: !ruby/encoding utf-8\n");
        assert_eq!(code, 64);
        assert!(msg.ends_with("got #<Encoding:UTF-8>"), "{msg}");
        let (code, msg) = fatal("severity_profile: !ruby/encoding utf-8\n");
        assert_eq!(code, 1);
        assert_eq!(msg, "undefined method 'to_sym' for an instance of Encoding");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #1110 — bignum carrier, `!ruby/encoding`, mode: off, includes: false
    /// and duplicate unknown keys, each probed against the oracle.
    #[test]
    fn config_psych_loader_residuals() {
        let dir = cfg_dir("residuals");
        let read = |yaml: &str| {
            std::fs::write(dir.join("p.yml"), yaml).unwrap();
            Config::read(&dir.join("p.yml"))
        };
        let fatal = |yaml: &str| match read(yaml) {
            ConfigRead::Fatal(f) => (f.code, f.message),
            _ => panic!("{yaml:?} must be fatal"),
        };
        let loads = |yaml: &str| match read(yaml) {
            ConfigRead::Parsed(cfg) => *cfg,
            ConfigRead::Fatal(f) => panic!("{yaml:?} must load: {}", f.message),
            ConfigRead::Absent(_) => unreachable!(),
        };
        let big = "99999999999999999999999";

        // Bignum digits survive paths/exclude/pre_eval/signature_paths.
        let cfg = loads(&format!(
            "paths: [{big}]\nexclude: [{big}]\npre_eval: [{big}]\nsignature_paths: [{big}]\n"
        ));
        assert_eq!(cfg.paths, vec![dir.join(big).display().to_string()]);
        assert_eq!(cfg.exclude, vec![big]);
        assert_eq!(cfg.pre_eval, vec![dir.join(big).display().to_string()]);
        assert_eq!(cfg.signature_paths, vec![dir.join(big).display().to_string()]);
        let (code, msg) = fatal(&format!("includes: [{big}]\n"));
        assert_eq!(code, 64);
        assert!(
            msg.starts_with(&format!("include not found: {big} (referenced from")),
            "{msg}"
        );
        let (code, msg) = fatal(&format!("target_ruby: {big}\n"));
        assert_eq!(code, 64);
        assert!(msg.ends_with(&format!("got {big}")), "{msg}");
        let (code, msg) = fatal(&format!("severity_profile: {big}\n"));
        assert_eq!(code, 1);
        assert_eq!(msg, "undefined method 'to_sym' for an instance of Integer");
        let (code, msg) = fatal(&format!("dependencies: {{budget_per_gem: {big}}}\n"));
        assert_eq!(code, 64);
        assert!(
            msg.ends_with(&format!(
                "dependencies.budget_per_gem must be in the range 1250..20000, got {big}"
            )),
            "{msg}"
        );

        // `!ruby/encoding` known-key messages use Encoding#inspect.
        let (code, msg) = fatal("severity_overrides: {x: !ruby/encoding utf-8}\n");
        assert_eq!(code, 64);
        assert!(
            msg.starts_with(
                "severity_overrides[\"x\"] is #<Encoding:UTF-8>, a YAML boolean"
            ),
            "{msg}"
        );

        // 1.1 typing: `mode: off` is `false || "when_missing"` and runs;
        // invalid mode shapes are ConfigurationError (exit 64), not a crash.
        loads("dependencies: {source_inference: [{gem: foo, mode: off}]}\n");
        let (code, msg) = fatal("dependencies: {source_inference: [{gem: foo, mode: 5}]}\n");
        assert_eq!(code, 64);
        assert!(
            msg.ends_with("mode must be one of [:disabled, :when_missing, :full], got 5"),
            "{msg}"
        );

        // `includes: false` / `off` is `Array(false || [])` — no includes.
        loads("includes: false\n");
        loads("includes: off\n");

        // Duplicate unknown keys warn twice, sorted like the reference.
        let cfg = loads("1: one\n'1': two\n");
        assert_eq!(cfg.unknown_keys(), vec!["1", "1"]);
        let cfg = loads("on: one\n'true': two\n");
        assert_eq!(cfg.unknown_keys(), vec!["true", "true"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An unrecognized tag (`!foo`) is DROPPED upstream — the bare value
    /// loads, the key warns unknown. `!ruby/object:Foo` is
    /// `Psych::DisallowedClass`, which v0.4.9's loader rescues as a usage
    /// error (exit 64). `!!str` resolves natively.
    #[test]
    fn unknown_tags_drop_like_psych() {
        let dir = cfg_dir("tags");
        for yaml in ["x: !foo 1\n", "x: !foo [a, b]\n", "x: !foo {k: 1}\n", "x: !!str 5\n"] {
            std::fs::write(dir.join("t.yml"), yaml).unwrap();
            let cfg = parsed(&dir.join("t.yml"));
            assert!(cfg.unknown_keys().contains(&"x"), "{yaml:?} must load");
        }
        std::fs::write(dir.join("r.yml"), "x: !ruby/object:Foo {}\n").unwrap();
        match Config::read(&dir.join("r.yml")) {
            ConfigRead::Fatal(f) => {
                assert_eq!(f.code, 64);
                assert_eq!(
                    f.message,
                    format!(
                        "{}: YAML value not allowed in a Rigor configuration: \
                         Tried to load unspecified class: Foo",
                        dir.join("r.yml").display()
                    )
                );
            }
            _ => panic!("!ruby/object must stay fatal"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Issue #347 — `YAML.safe_load_file(absolute, aliases: false)`'s
    /// VISITOR deaths: an alias USE (`*a`, resolved or not) is
    /// `Psych::AliasesNotEnabled` (a `Psych::BadAlias`), and a scalar
    /// `ScalarScanner#tokenize` / `ToRuby#deserialize` resolving through the
    /// restricted `ClassLoader` (empty `permitted_classes`) is
    /// `Psych::DisallowedClass` — v0.4.9's loader rescues both as `rigor:`
    /// usage errors (exit 64), not serde_yaml's own resolutions. A bare `&a`
    /// anchor is legal YAML, a QUOTED scalar never tokenizes, and a
    /// `Psych::SyntaxError` anywhere in the first document still outranks
    /// every visitor death (upstream parses, then walks).
    #[test]
    fn safe_load_visitor_deaths_match_the_reference() {
        let dir = cfg_dir("safe");
        for (yaml, want) in [
            // Alias use — anchored, dangling, in a `<<` merge, or inside a
            // collection — is `Psych::AliasesNotEnabled`.
            ("x: &a 5\ny: *a\n", "Psych::AliasesNotEnabled"),
            ("x: *nope\n", "Psych::AliasesNotEnabled"),
            ("x: &a {k: 1}\ny:\n  <<: *a\n", "Psych::AliasesNotEnabled"),
            ("x: &a 1\ny: [*a]\n", "Psych::AliasesNotEnabled"),
            // Plain scalars `tokenize` types as a non-permitted class: the
            // date regex (`\d{4}-\d{1,2}-\d{1,2}` — validity unchecked, so
            // 2024-02-31 dies), the TIME regex, and `:symbol`s — in value,
            // key, sequence and anchored positions alike.
            ("baseline: 2024-01-01\n", "unspecified class: Date"),
            ("x: 2024-02-31\n", "unspecified class: Date"),
            ("x: 2024-1-5\n", "unspecified class: Date"),
            ("x: 2024-01-01 10:00:00\n", "unspecified class: Time"),
            ("x: 2024-01-01T10:00:00+09:00\n", "unspecified class: Time"),
            ("x: :foo\n", "unspecified class: Symbol"),
            ("x: :5\n", "unspecified class: Symbol"),
            ("x: ::foo\n", "unspecified class: Symbol"),
            ("2024-01-01: v\n", "unspecified class: Date"),
            ("paths:\n  - :b\n", "unspecified class: Symbol"),
            ("x: &a 2024-01-01\n", "unspecified class: Date"),
            // Non-`!ruby` tags still reach `tokenize` through
            // `deserialize`'s `else` arm (so does `!float`, inside
            // `Float(tokenize)`) — and `quoted` is libyaml's
            // `quoted_implicit`, FALSE whenever a tag is written, so a
            // TAGGED quoted scalar still tokenizes (issue #347 review).
            ("x: !foo 2024-01-01\n", "unspecified class: Date"),
            (
                "x: !!timestamp 2024-01-01T00:00:00Z\n",
                "unspecified class: Time",
            ),
            ("x: !float 2024-01-01\n", "unspecified class: Date"),
            ("x: !foo \"2024-01-01\"\n", "unspecified class: Date"),
            ("x: ! \"2024-01-01\"\n", "unspecified class: Date"),
            ("x: !foo |-\n  2024-01-01\n", "unspecified class: Date"),
            ("x: !!timestamp '2024-01-01'\n", "unspecified class: Date"),
            ("x: !ruby/sym \"foo\"\n", "unspecified class: Symbol"),
            // Collection tags `visit_Psych_Nodes_{Mapping,Sequence}`
            // resolves BEFORE the children — the non-`!ruby` slice of its
            // `case o.tag` (probe-verified: `!omap`/`!set` on a SEQUENCE
            // are plain-collection arms and live).
            ("x: !set\n  a: 1\n", "unspecified class: Psych::Set"),
            ("x: !!set {a: 1}\n", "unspecified class: Psych::Set"),
            ("x: !set\n  2024-01-01:\n", "unspecified class: Psych::Set"),
            ("x: !omap\n  a: 1\n", "unspecified class: Psych::Omap"),
            ("x: !!omap {a: 1}\n", "unspecified class: Psych::Omap"),
            ("x: !map:Foo {a: 1}\n", "unspecified class: Foo"),
            ("x: !seq:Foo [1]\n", "unspecified class: Foo"),
            ("x: !str:Foo {a: 1}\n", "unspecified class: Foo"),
            // Document order picks the FIRST death …
            ("x: 2024-01-01\ny: *a\n", "unspecified class: Date"),
            ("y: *a\nx: 2024-01-01\n", "Psych::AliasesNotEnabled"),
            // … and `!ruby/*` tag arms land on the same restricted loader.
            ("x: !ruby/sym foo\n", "unspecified class: Symbol"),
            ("x: !ruby/class Foo\n", "unspecified class: Foo"),
            (
                "x: !ruby/object:BigDecimal 5\n",
                "unspecified class: BigDecimal",
            ),
            // A `!str`-family mapping's children record BEFORE `init_with`
            // runs, and a mapping with NO non-`str` member never calls
            // `instance_variable_set` — these complete on both engines, so
            // the child/sibling death still fires (round 4's coarse rule
            // declines every members-exist shape instead).
            ("x: !str {str: 1}\ny: 2024-01-01\n", "unspecified class: Date"),
            ("x: !str: {}\ny: *a\n", "Psych::AliasesNotEnabled"),
            ("x: !str: {a: 2024-01-01}\n", "unspecified class: Date"),
            ("x: !float 1.5\ny: 2024-01-01\n", "unspecified class: Date"),
            ("x: !float 5\ny: *a\n", "Psych::AliasesNotEnabled"),
        ] {
            std::fs::write(dir.join("s.yml"), yaml).unwrap();
            match Config::read(&dir.join("s.yml")) {
                ConfigRead::Fatal(f) => {
                    assert_eq!(f.code, 64, "{yaml:?}");
                    if want == "Psych::AliasesNotEnabled" {
                        assert_eq!(
                            f.message,
                            format!(
                                "{}: YAML aliases are not allowed in a Rigor configuration",
                                dir.join("s.yml").display()
                            ),
                            "{yaml:?}"
                        );
                    } else {
                        assert!(
                            f.message.starts_with(&format!(
                                "{}: YAML value not allowed in a Rigor configuration: ",
                                dir.join("s.yml").display()
                            )),
                            "{yaml:?} → {:?}",
                            f.message
                        );
                        assert!(f.message.contains(want), "{yaml:?} → {:?}", f.message);
                    }
                }
                _ => panic!("{yaml:?} must be fatal"),
            }
        }
        // Everything that stays legal: a bare anchor, any quoted or
        // block-styled scalar (Psych's `quoted` is `quoted_implicit`),
        // `!!str`/`!binary` tags, a date-shaped non-match, a `-`-led
        // string, a Float/Integer tokenize result, a `!set` SEQUENCE (the
        // seq `else` arm — children visit), a timestamp-shaped scalar
        // split by a non-ASCII space (Ruby's `\s` is ASCII; U+3000 is not
        // whitespace upstream), and anything in a SECOND document
        // `Psych.parse` never visits.
        for yaml in [
            "x: &a 5\n",
            "x: \"2024-01-01\"\n",
            "x: '2024-01-01'\n",
            "x: |\n  2024-01-01\n",
            "x: >\n  2024-01-01\n",
            "x: !!str 2024-01-01\n",
            "x: !binary abc\n",
            "x: 2024-13-45\n",
            "x: -2024-01-01\n",
            "x: 1:20\n",
            "x: .inf\n",
            "x: ~\n",
            "x: !set [a]\n",
            "x: 2024-01-01\u{3000}10:00:00\n",
            "x: 5\n---\ny: *a\n",
        ] {
            std::fs::write(dir.join("ok.yml"), yaml).unwrap();
            assert!(
                matches!(Config::read(&dir.join("ok.yml")), ConfigRead::Parsed(_)),
                "{yaml:?} must load",
            );
        }
        // Shapes the pre-#156 scan declined or left to serde_yaml's own
        // rejection: the full visitor (`crate::psych_doc`) now dies exactly
        // where upstream's does — `!omap` element walks, `nil.allocate` for
        // an empty `!map:`/`!seq:` name, `init_with`'s `FrozenError` /
        // `NameError`, `Float()`'s `ArgumentError`, `Encoding.find`, and the
        // `!ruby/*` collection arms — or loads where upstream loads (a
        // non-`str` `!ruby/hash-with-ivars` member, a `!ruby/object:K`
        // scalar's tokenized text). Every row is the oracle's (Ruby 4.0.5 /
        // Psych 5.3.1), exit code and `<Class>: <message>` alike.
        for (yaml, want) in [
            ("x: !omap [a]\n", "NoMethodError: undefined method 'first' for nil"),
            ("x: &a 5\ny: !omap [*a]\n", "NoMethodError: undefined method 'first' for nil"),
            ("x: !omap\n  - a: 2024-01-01\n", "unspecified class: Date"),
            ("x: !omap\n  - []\n", "'visit_NilClass' for an instance of Psych::Visitors::NoAliasRuby"),
            ("x: !map: {a: 2024-01-01}\n", "NoMethodError: undefined method 'allocate' for nil"),
            ("x: !seq: [2024-01-01]\n", "NoMethodError: undefined method 'allocate' for nil"),
            ("x: !str: {a: 1}\ny: 2024-01-01\n", "FrozenError: can't modify frozen NilClass: nil"),
            ("x: !!str {a: 1}\ny: 2024-01-01\n", "FrozenError: can't modify frozen NilClass: nil"),
            ("x: !str {str: 1, a: 2}\ny: 2024-01-01\n", "FrozenError: can't modify frozen Integer: 1"),
            ("x: !str {str: 1, 1: 2}\n", "NameError: '@1' is not allowed"),
            ("x: !str {str: !ruby/encoding utf-8, a: 1}\ny: 2024-01-01\n", "FrozenError: can't modify frozen Encoding: #<Encoding:UTF-8>"),
            ("x: !str {str: !ruby/encoding utf-8, 1: 2}\ny: 2024-01-01\n", "NameError: '@1' is not allowed"),
            ("x: !str {str: foo, a: 2}\ny: 2024-01-01\n", "unspecified class: Date"),
            ("x: !str {str: foo, 1: 2}\ny: 2024-01-01\n", "NameError: '@1' is not allowed"),
            (
                "x: !str {str: !float 1e5, a: 1}\ny: 2024-01-01\n",
                "FrozenError: can't modify frozen Float: 100000.0",
            ),
            ("x: !float abc\ny: 2024-01-01\n", "ArgumentError: invalid value for Float(): \"abc\""),
            ("x: .e+1\n", "ArgumentError: invalid value for Float(): \"e+1\""),
            ("x: -.E-5\ny: *a\n", "ArgumentError: invalid value for Float(): \"-E-5\""),
            ("x: !ruby/encoding nope\n", "ArgumentError: unknown encoding name - nope"),
            ("x: !ruby/object:Foo {}\n", "unspecified class: Foo"),
            ("x: !ruby/object:Foo\n  a: 2024-01-01\n", "unspecified class: Foo"),
            ("x: !ruby/data {a: 1}\n", "unspecified class: Symbol"),
            ("x: !ruby/data-with-ivars\n  ivars: {a: 1}\n", "NameError: 'a' is not allowed"),
        ] {
            std::fs::write(dir.join("d.yml"), yaml).unwrap();
            match Config::read(&dir.join("d.yml")) {
                ConfigRead::Fatal(f) => {
                    let expected_code = if want.starts_with("unspecified class: ") {
                        64
                    } else {
                        1
                    };
                    assert_eq!(f.code, expected_code, "{yaml:?}");
                    assert!(f.message.contains(want), "{yaml:?} → {:?}", f.message);
                }
                _ => panic!("{yaml:?} must be fatal"),
            }
        }
        for yaml in [
            "x: !omap\n  - [a, 1]\n",
            "x: !ruby/object:Foo bar\n",
            "x: !ruby/hash-with-ivars\n  other: 2024-01-01\n",
        ] {
            std::fs::write(dir.join("l.yml"), yaml).unwrap();
            assert!(
                matches!(Config::read(&dir.join("l.yml")), ConfigRead::Parsed(_)),
                "{yaml:?} must load",
            );
        }
        // A `Psych::SyntaxError` outranks every visitor death upstream (the
        // document parses whole, then the visitor walks it) — these stay
        // the `not valid YAML` exit-64 surface.
        for yaml in [
            "x: *a\ny: [unclosed\n",
            "x: 2024-01-01\nz: [unclosed\n",
            "x: *a\ny: !ruby/object:Foo {}\nz: [unclosed\n",
            "x: 2024-01-01\ny: !ruby/object:Foo {}\nz: [unclosed\n",
        ] {
            std::fs::write(dir.join("bad.yml"), yaml).unwrap();
            match Config::read(&dir.join("bad.yml")) {
                ConfigRead::Fatal(f) => {
                    assert_eq!(f.code, 64, "{yaml:?}");
                    assert!(f.message.contains("not valid YAML"), "{yaml:?} → {:?}", f.message);
                }
                _ => panic!("{yaml:?} must be fatal"),
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Invalid UTF-8 is libyaml's reader error, re-rendered upstream as
    /// `<abs>:1:1: not valid YAML: <detail>` (exit 64) — the mark never
    /// advances so position is always 1:1. A UTF-16 BOM is decoded by
    /// libyaml (`read_config_yaml` opens binmode, #3473) and loads.
    #[test]
    fn invalid_utf8_renders_like_psych() {
        let dir = cfg_dir("utf8");
        for (bytes, want) in [
            (&b"a: ok\nb: ok2\nc: \xff bad\n"[..], "invalid leading UTF-8 octet"),
            (&b"paths: [src]\n\xe2\x82"[..], "incomplete UTF-8 octet sequence"),
            (&b"x: \xe2\x28y\n"[..], "invalid trailing UTF-8 octet"),
        ] {
            std::fs::write(dir.join("u.yml"), bytes).unwrap();
            match Config::read(&dir.join("u.yml")) {
                ConfigRead::Fatal(f) => {
                    assert_eq!(f.code, 64);
                    assert!(
                        f.message.ends_with(&format!(":1:1: not valid YAML: {want}")),
                        "{bytes:?} → {:?}",
                        f.message
                    );
                }
                _ => panic!("{bytes:?} must be a fatal parse error"),
            }
        }
        // UTF-16 BOM loads: libyaml detects the encoding and decodes it.
        std::fs::write(
            dir.join("u16.yml"),
            b"\xff\xfe\x20\x00\x61\x00\x3a\x00\x20\x00\x31\x00\x0a\x00",
        )
        .unwrap();
        let cfg = parsed(&dir.join("u16.yml"));
        assert!(cfg.unknown_keys().contains(&"a"));
        // An odd trailing UTF-16 byte is libyaml's reader error at 1:1.
        std::fs::write(dir.join("u16odd.yml"), b"\xff\xfe\x61\x00\x62").unwrap();
        match Config::read(&dir.join("u16odd.yml")) {
            ConfigRead::Fatal(f) => {
                assert_eq!(f.code, 64);
                assert!(
                    f.message.ends_with(":1:1: not valid YAML: incomplete UTF-16 character"),
                    "{:?}",
                    f.message
                );
            }
            _ => panic!("odd UTF-16 must be a fatal parse error"),
        }
        // A valid UTF-8 BOM still loads.
        std::fs::write(dir.join("bom.yml"), b"\xef\xbb\xbfpaths: [src]\n").unwrap();
        let cfg = parsed(&dir.join("bom.yml"));
        assert_eq!(cfg.paths, vec![dir.join("src").display().to_string()]);
        // ... and is not a column: `r:bom|utf-8` strips it before libyaml
        // (oracle: `<BOM>[a` → `1:1`, `<BOM>...` → the `...` parse error).
        for (bytes, want) in [
            (
                &b"\xef\xbb\xbf[a\n"[..],
                ":1:1: not valid YAML: did not find expected ',' or ']' \
                 while parsing a flow sequence",
            ),
            (
                &b"\xef\xbb\xbf...\n"[..],
                ":1:1: not valid YAML: did not find expected node content \
                 while parsing a block node",
            ),
        ] {
            std::fs::write(dir.join("bom.yml"), bytes).unwrap();
            match Config::read(&dir.join("bom.yml")) {
                ConfigRead::Fatal(f) => {
                    assert_eq!(f.code, 64);
                    assert!(f.message.ends_with(want), "{bytes:?} → {:?}", f.message);
                }
                _ => panic!("{bytes:?} must be a fatal parse error"),
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `ruby_integer` is `Kernel#Integer`'s literal grammar — sign,
    /// whitespace padding, `0x`/`0o`/`0b`/`0d` prefixes, `_` separators. A
    /// bare radix prefix is a raise, NOT 0 (issue #157 review).
    #[test]
    fn ruby_integer_grammar_matches_kernel_integer() {
        for (s, want) in [
            ("0", Some(0)),
            ("-0", Some(0)),
            ("4", Some(4)),
            (" 2", Some(2)),
            ("\t3\n", Some(3)),
            ("+2", Some(2)),
            ("-1", Some(-1)),
            ("0x2", Some(2)),
            ("0XFF", Some(255)),
            ("010", Some(8)),
            ("0d5", Some(5)),
            ("0o7", Some(7)),
            ("0b10", Some(2)),
            ("1_0", Some(10)),
        ] {
            assert_eq!(ruby_integer(s), want, "{s:?}");
        }
        for bad in [
            "", "-", "+", "abc", "2x", "1.5", "1__0", "_1", "1_", "0x", "0b", "0o", "0d",
            "-0x", "+0d", "0x_", "08", "0b2",
        ] {
            assert_eq!(ruby_integer(bad), None, "{bad:?}");
        }
    }

    /// `normalise_entry` upstream: `enabled: string_keyed["enabled"] != false`
    /// — ONLY the literal `false` disables; `nil`/`~`, `0`, `""` and `"off"`
    /// are all truthy (issue #157 review).
    #[test]
    fn plugin_enabled_only_false_disables() {
        let dir = cfg_dir("enabled");
        for (yaml, want) in [
            ("plugins:\n  - gem: g\n    enabled: false\n", false),
            ("plugins:\n  - gem: g\n    enabled: ~\n", true),
            ("plugins:\n  - gem: g\n    enabled:\n", true),
            ("plugins:\n  - gem: g\n    enabled: 0\n", true),
            ("plugins:\n  - gem: g\n    enabled: \"off\"\n", true),
            ("plugins:\n  - g\n", true),
        ] {
            std::fs::write(dir.join("e.yml"), yaml).unwrap();
            let cfg = parsed(&dir.join("e.yml"));
            let entries = cfg.plugin_entries();
            assert_eq!(entries.len(), 1, "{yaml:?}");
            assert_eq!(entries[0].enabled, want, "{yaml:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `coerce_severity_overrides` upstream: non-Hash → `must be a Hash`;
    /// non-String value → `a YAML boolean` (hint only for `false`); bad
    /// severity name → `must be one of`.
    #[test]
    fn severity_overrides_validation_matches_reference() {
        let dir = cfg_dir("sevval");
        for (yaml, want) in [
            ("severity_overrides:\n", "severity_overrides must be a Hash, got nil"),
            ("severity_overrides: [a, b]\n", "severity_overrides must be a Hash, got [\"a\", \"b\"]"),
            (
                "severity_overrides:\n  k: v\n",
                "severity_overrides[\"k\"] must be one of [:error, :warning, :info, :off], got \"v\"",
            ),
            (
                "severity_overrides:\n  call: false\n",
                "severity_overrides[\"call\"] is false, a YAML boolean — did you mean the string \"off\"? \
                 Bare off/on/no/yes/true/false are parsed as booleans; quote the severity (e.g. \"off\").",
            ),
        ] {
            std::fs::write(dir.join("v.yml"), yaml).unwrap();
            match Config::read(&dir.join("v.yml")) {
                ConfigRead::Fatal(f) => {
                    assert_eq!(f.code, 64, "{yaml:?}");
                    assert_eq!(f.message, want, "{yaml:?}");
                }
                _ => panic!("{yaml:?} must be fatal"),
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A non-mapping document and a broken YAML file are the reference's
    /// `rescue ConfigurationError` surface — fatal (exit 64), not defaults.
    #[test]
    fn fatal_loads_match_the_reference_exit() {
        let dir = cfg_dir("fatal");
        std::fs::write(dir.join("seq.yml"), "- just\n- a\n- list\n").unwrap();
        match Config::read(&dir.join("seq.yml")) {
            ConfigRead::Fatal(f) => {
                assert_eq!(f.code, 64);
                assert!(f.message.contains("must be a YAML mapping"), "{}", f.message);
            }
            _ => panic!("a non-mapping document is a ConfigurationError upstream"),
        }
        // An empty file is `nil || {}` upstream — parses to defaults.
        std::fs::write(dir.join("empty.yml"), "").unwrap();
        let cfg = parsed(&dir.join("empty.yml"));
        assert_eq!(cfg.paths, vec!["lib"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// v0.5.1 (#2727 / ADR-103 WD16): the `lsp:` block validates with the
    /// reference's exact tier-2 messages, and `effects.lsp` / `effects_written`
    /// distinguish a written block from the default-on state.
    #[test]
    fn lsp_block_and_effects_written_match_v051() {
        let dir = cfg_dir("lspv051");
        std::fs::write(dir.join("ok.yml"), "lsp:\n  inlay_hints:\n    variable_types: false\n").unwrap();
        let cfg = parsed(&dir.join("ok.yml"));
        assert!(cfg.unknown_keys().is_empty(), "lsp is a known key");
        assert_eq!(cfg.lsp_inlay_hints().get("variableTypes"), Some(&false));

        for (yaml, want) in [
            ("lsp:\n  bogus: true\n", "lsp has unknown key(s) [\"bogus\"]; known keys: [\"inlay_hints\"]"),
            ("lsp:\n  inlay_hints:\n    variable_types: \"no\"\n", "lsp.inlay_hints.variable_types must be true or false, got \"no\""),
            ("lsp: 5\n", "lsp must be a mapping, got 5"),
            ("lsp:\n  inlay_hints: 5\n", "lsp.inlay_hints must be a mapping, got 5"),
        ] {
            let f = fatal(&dir, yaml);
            assert_eq!(f.code, 64, "{yaml}");
            assert_eq!(f.message, want, "{yaml}");
        }

        std::fs::write(dir.join("effects.yml"), "effects:\n  lsp: true\n").unwrap();
        let effects = parsed(&dir.join("effects.yml"));
        assert!(effects.effects_written());
        assert!(effects.effects_lsp());

        std::fs::write(dir.join("false.yml"), "effects: false\n").unwrap();
        let off = parsed(&dir.join("false.yml"));
        assert!(!off.effects_written());
        assert!(!off.effects_lsp());

        let absent = parsed(&dir.join("ok.yml"));
        assert!(!absent.effects_written());
        assert!(!absent.effects_lsp());
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// Upstream v0.4.6 (#1992 / #2204, `CLI::Options.config_path`): the
/// `--config` value, checked where the flag is read. A named file that is not
/// there is a usage error (`rigor: …`, exit 64), never a request for the
/// defaults. Auto-discovery, with no `--config` given, is not affected.
pub(crate) fn checked_config_path(value: &str) -> Result<String, std::process::ExitCode> {
    let fail = |msg: String| {
        eprintln!("rigor: {msg}");
        Err(std::process::ExitCode::from(64))
    };
    let path = Path::new(value);
    if value.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0').is_empty() {
        return fail("empty config path".to_string());
    }
    if path.is_dir() {
        return fail(format!("config path is a directory: {value}"));
    }
    if !path.exists() {
        return fail(format!("config file not found: {value}"));
    }
    if std::fs::File::open(path).is_err() {
        return fail(format!("config file not readable: {value}"));
    }
    Ok(value.to_string())
}

/// [`checked_config_path`] for a byte-preserving argv value (upstream #3483):
/// the path bytes reach `File.directory?`/`File.exist?`, and the error line
/// echoes the raw bytes (`config file not found: \xffx`), never U+FFFD. The
/// validated value is returned with its raw bytes intact, so an existing
/// non-UTF-8 config file is actually read by [`Config::load`].
pub(crate) fn checked_config_path_cli(
    value: &CliText,
) -> Result<CliText, std::process::ExitCode> {
    let fail = |prefix: &str| {
        let mut msg = RawText::from_str("rigor: ");
        msg.push_str(prefix);
        msg.push_cli(value);
        msg.push_str("\n");
        msg.write_stderr();
        Err(std::process::ExitCode::from(64))
    };
    let path = value.as_path();
    if value
        .as_str()
        .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0')
        .is_empty()
    {
        RawText::from_str("rigor: empty config path\n").write_stderr();
        return Err(std::process::ExitCode::from(64));
    }
    if path.is_dir() {
        return fail("config path is a directory: ");
    }
    if !path.exists() {
        return fail("config file not found: ");
    }
    if std::fs::File::open(path).is_err() {
        return fail("config file not readable: ");
    }
    Ok(value.clone())
}
