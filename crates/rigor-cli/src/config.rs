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

use rigor_rules::SuppressSet;
use serde::Deserialize;

mod psych_booleans;
pub(crate) mod psych_error;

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
    /// Issue #476: the raw text of every `severity_overrides:` key written in
    /// the loaded file and its `includes:` (each file's first document, in
    /// read order), with the `!!` tag each carried when it had one. A
    /// non-String key's `to_s` depends on how Psych resolved the scalar —
    /// plain or tagged — which the typed value no longer shows (`0o17` and
    /// `15` both load here as 15; Psych keeps the first a String, and
    /// `!!float 1e3` loads as `1000.0` where its plain text stays a String).
    /// Read only by [`Config::severity_override_key_names`]. Never
    /// (de)serialized.
    #[serde(skip)]
    severity_override_key_texts: Vec<KeyText>,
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

/// ADR-72: the `bundler:` config block. `auto_detect` (default `true`, matching
/// the reference) enables `Gemfile.lock`-gated auto-application of bundled RBS
/// overlays.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct BundlerConfig {
    pub auto_detect: bool,
    /// Whether `bundler.lockfile:` names an explicit `Gemfile.lock` (which
    /// then replaces the auto-detected one upstream). Only gates the #2441
    /// path-gem skip, which reads the auto-detected file alone.
    pub lockfile_set: bool,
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
        BundlerConfig { auto_detect: true, lockfile_set: false }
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
            signature_paths: default_signature_paths(),
            libraries: Vec::new(),
            rbs_collection: RbsCollectionConfig::default(),
            bundler: BundlerConfig::default(),
            rigor_rs: RigorRsConfig::default(),
            present_keys: std::collections::BTreeSet::new(),
            signature_paths_null: false,
            target_ruby: serde_yaml::Value::Null,
            core_root: serde_yaml::Value::Null,
            base_dir: None,
            source_path: None,
            parity_text_ok: false,
            severity_override_key_texts: Vec::new(),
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
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Sequence(_) | Value::Mapping(_) => ruby_inspect(v),
        Value::Tagged(t) => ruby_to_s(&t.value),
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
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("{s:?}"),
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
        Value::Tagged(t) => ruby_inspect(&t.value),
    }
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
        serde_yaml::Value::Mapping(map) => Ok(BundlerConfig {
            auto_detect: map.get("auto_detect") == Some(&serde_yaml::Value::Bool(true)),
            lockfile_set: map.get("lockfile").is_some_and(|v| !v.is_null()),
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
/// non-mapping document, an `includes:` miss or a cycle) or `1` (an
/// uncaught `Errno`/`ArgumentError` upstream — a file that exists but
/// cannot be read, an unknown `~user`). `message` is the `rigor:` line body.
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
        let mut includes_seen = false;
        let mut key_texts: Vec<KeyText> = Vec::new();
        let merged = match load_with_includes(
            &absolute,
            &std::collections::BTreeSet::new(),
            &mut includes_seen,
            &mut key_texts,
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
        // they take the same unknown-key path.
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
        cfg.severity_override_key_texts = key_texts;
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
    pub const KNOWN_KEYS: [&'static str; 25] = [
        "target_ruby",
        "core_root",
        "paths",
        "exclude",
        "plugins",
        "disable",
        "libraries",
        "signature_paths",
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
        self.present_keys
            .iter()
            .filter(|k| !Self::KNOWN_KEYS.contains(&k.as_str()))
            .map(String::as_str)
            .collect()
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
    /// `to_s` collapse at the FIRST one's position. A non-String key's `to_s`
    /// is Psych's resolution of its plain text ([`psych_plain_to_s`]), found
    /// through [`Self::severity_override_key_texts`]; a key the texts cannot
    /// settle (a `<<`-merged key has no spelling of its own, spellings that
    /// disagree) names the LOADED scalar's own `to_s`
    /// ([`loaded_scalar_to_s`]) — the reference's audit iterates the loaded
    /// hash, so the name survives even without a written text (#490). A
    /// String key prints as loaded when its plain
    /// spelling would load as the same String; one Psych would read as
    /// another type when plain (`on`, `1_000`, `017`, `1:30` — serde_yaml's
    /// YAML 1.2 keeps them Strings) is left out too, because the loaded value
    /// no longer says whether it was quoted.
    #[must_use]
    pub fn severity_override_key_names(&self) -> Vec<String> {
        use serde_yaml::Value;
        let Value::Mapping(map) = &self.severity_overrides else {
            return Vec::new();
        };
        let mut out: Vec<String> = Vec::new();
        for k in map.keys() {
            let name: Vec<String> = match k {
                Value::String(s) => (psych_plain_to_s(s).as_deref() == Some(s.as_str()))
                    .then(|| s.clone())
                    .into_iter()
                    .collect(),
                // A non-String key takes every name its spellings settle
                // (`0o17` + `15` load as ONE Integer 15 but Psych reads
                // them as distinct keys `String("0o17")`/`Integer(15)`,
                // so the reference warns both); a key NO spelling settles
                // — a `<<`-merged entry — names the loaded scalar's own
                // `to_s` ([`loaded_scalar_to_s`], issue #490).
                Value::Null | Value::Bool(_) | Value::Number(_) => {
                    let names = plain_key_to_s(k, &self.severity_override_key_texts);
                    if names.is_empty() {
                        loaded_scalar_to_s(k).into_iter().collect()
                    } else {
                        names
                    }
                }
                _ => Vec::new(),
            };
            for name in name {
                if !out.contains(&name) {
                    out.push(name);
                }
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
        // Upstream v0.4.7 (#2441): the project's own `path:` gems skip their
        // collection copy.
        let skip = if self.bundler.auto_detect && !self.bundler.lockfile_set {
            crate::rbs_collection::project_path_gems(
                project_root,
                &self.paths,
                &crate::exclude_set_at(self, project_root),
            )
        } else {
            std::collections::BTreeSet::new()
        };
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
        dirs.extend(self.collection_signature_dirs(project_root));
        dirs
    }

    /// The effective plugin id set for a project rooted at `project_root`: the
    /// `plugins:` entries that activate a port-bundled plugin
    /// ([`Self::plugin_resolution`]'s `activated`), plus (when
    /// `bundler.auto_detect`, ADR-72) a bundled overlay for each
    /// `Gemfile.lock`-locked gem that ships no RBS, de-duplicated (an explicit
    /// entry is never double-added). With no `Gemfile.lock` this equals the
    /// activating `plugins:` entries.
    #[must_use]
    pub fn effective_plugins(&self, project_root: &Path) -> Vec<String> {
        let mut plugins = self.plugin_resolution(project_root).activated;
        if self.bundler.auto_detect {
            for overlay in crate::bundler::auto_detected_overlays(project_root) {
                if !plugins.iter().any(|p| p == &overlay) {
                    plugins.push(overlay);
                }
            }
        }
        plugins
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
        "integer" => matches!(
            untag(v),
            serde_yaml::Value::Number(n) if n.is_i64() || n.is_u64()
        ),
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
/// or the [`LoadFailure`] the reference dies with: a read error is an uncaught
/// `Errno` upstream (exit 1); a `Psych::SyntaxError` is re-rendered upstream
/// as `<abs>:<line>:<col>: not valid YAML: <detail>` (exit 64); a document
/// that is not a mapping — an empty file parses as `nil` which IS a mapping
/// (`|| {}`) — is `config file must be a YAML mapping: <abs>` (exit 64).
fn read_yaml(absolute: &Path) -> Result<serde_yaml::Value, LoadFailure> {
    let bytes = std::fs::read(absolute).map_err(|e| LoadFailure {
        message: format!("cannot read config {}: {e}", absolute.display()),
        code: 1,
    })?;
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            let bytes = e.as_bytes();
            // A UTF-16 BOM makes the reference's `File.open(path, 'r:bom|utf-8')`
            // raise `ASCII incompatible encoding needs binmode` — an uncaught
            // ArgumentError (exit 1 + backtrace), not the SyntaxError surface.
            if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
                return Err(LoadFailure {
                    message: "ASCII incompatible encoding needs binmode".to_string(),
                    code: 1,
                });
            }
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
    };
    // `File.open(path, 'r:bom|utf-8')` drops a leading UTF-8 BOM before
    // libyaml sees the text; serde_yaml forces UTF-8 on libyaml, which then
    // reads U+FEFF as content (a column, and `\u{feff}...` a scalar).
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // `YAML.safe_load_file(absolute, aliases: false)`'s VISITOR deaths (issue
    // #347): `Psych.parse` completes the first document before `NoAliasRuby`
    // and the restricted `ScalarScanner` walk it, so a syntax error still
    // takes the `Psych::SyntaxError` surface below while an alias (`*a`) or a
    // plain scalar Psych types as a non-permitted class (a `Date`/`Time`
    // timestamp or a `:symbol`) is an UNCAUGHT `Psych::AliasesNotEnabled` /
    // `Psych::DisallowedClass` — exit 1, named class and its message, the
    // backtrace un-mirrored as with every other exit-1 crash here.
    if let Some(death) = psych_error::safe_load_rejection(text) {
        return Err(match death {
            psych_error::SafeLoadRejection::Alias => crash_failure(
                "Psych::AliasesNotEnabled: Alias parsing was not enabled. To enable it, \
                 pass `aliases: true` to `Psych::load` or `Psych::safe_load`.".to_string(),
            ),
            psych_error::SafeLoadRejection::DisallowedClass(name) => crash_failure(format!(
                "Psych::DisallowedClass: Tried to load unspecified class: {name}"
            )),
        });
    }
    let value = parse_yaml(text).map_err(|e| {
        // Re-render as upstream's `#{absolute}:#{e.line}:#{e.column}: not
        // valid YAML: #{[e.problem, e.context].compact.join(" ")}` (exit 64).
        let (line, column, detail) = psych_render(text, &e.to_string());
        LoadFailure {
            message: format!("{}:{line}:{column}: not valid YAML: {detail}", absolute.display()),
            code: 64,
        }
    })?;
    match value {
        // `YAML.safe_load_file(...) || {}` — nil (empty document) reads as {}.
        serde_yaml::Value::Null => Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new())),
        serde_yaml::Value::Mapping(_) => Ok(value),
        _ => Err(LoadFailure {
            message: format!("config file must be a YAML mapping: {}", absolute.display()),
            code: 64,
        }),
    }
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

/// Parse `text` as ONE YAML document the way Psych's `YAML.safe_load_file`
/// does: the FIRST document only (a `---` follower is never even scanned —
/// oracle: `paths: [src]\n---\nother: 1` loads doc 1 and runs), and a
/// repeated mapping key folds last-wins at EVERY level (oracle:
/// `disable: [call]` then `disable: []` parses to `[]`). serde_yaml's
/// `from_str` refuses both shapes ("more than one document",
/// "duplicate entry with key"), so the first `Deserializer` document goes
/// through [`DupOk`]'s pairwise collector instead; `<<` merge keys are
/// applied Psych-style inside [`DupOkVisitor::visit_map`] — NEVER through
/// `Value::apply_merge`, which errors on non-mapping merge values where
/// Psych keeps `<<` as a literal key.
/// One `severity_overrides:` key's written spelling, with the `!!` tag it
/// carried — serde_yaml resolves a standard tag before a visitor can see it,
/// so [`severity_override_tagged_spellings`] re-reads it from the source
/// text (issue #490).
#[derive(Debug)]
struct KeyText {
    /// The key's scalar text as `deserialize_string` yields it.
    spelling: String,
    /// The resolved `!!` tag name (`"float"`), or `None` for a plain scalar.
    tag: Option<String>,
}

/// Issue #476 — the raw text of each key of the LAST top-level
/// `severity_overrides:` mapping in `text`'s first document, in order
/// (Psych's duplicate-key rule keeps only the last occurrence's value —
/// earlier mappings' spellings must not name the keys that survived, #490).
/// `String`'s deserialize asks serde_yaml for `deserialize_string`, which
/// hands over a scalar's text unresolved (`1`, `~`, `0o17`). A `<<` merge
/// key's inline sources are walked for their keys too: Psych files the
/// merged entries' keys in the loaded hash, so their spellings name them.
/// Anything this cannot read (a complex key, a non-mapping value) yields
/// what was read so far; [`plain_key_to_s`] declines a key it finds no text
/// for.
fn severity_override_key_texts(text: &str) -> Vec<KeyText> {
    use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct Top<'a>(&'a mut Vec<String>);
    struct Keys<'a>(&'a mut Vec<String>);
    impl<'de> Visitor<'de> for Top<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a mapping")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "severity_overrides" {
                    self.0.clear();
                    map.next_value_seed(Keys(&mut *self.0))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }
    impl<'de> DeserializeSeed<'de> for Keys<'_> {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_any(self)
        }
    }
    // The overrides VALUE's spellings: a mapping's keys (each `next_key`'s
    // raw scalar text), where a `<<` merge recurses so a sequence-of-maps
    // merge (`<<: [{a: warning}]`) contributes its keys too rather than
    // erroring out of the whole scan (#490 review). A scalar or any other
    // value — a non-mapping `severity_overrides:`, a `<<:` that isn't
    // mappings — yields what was collected so far.
    impl<'de> Visitor<'de> for Keys<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a mapping or merge source")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "<<" {
                    map.next_value_seed(Keys(&mut *self.0))?;
                } else {
                    self.0.push(key);
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while seq.next_element_seed(Keys(&mut *self.0))?.is_some() {}
            Ok(())
        }
        fn visit_bool<E>(self, _v: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _v: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _v: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _v: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _v: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_none<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
    }
    let mut spellings = Vec::new();
    if let Some(doc) = serde_yaml::Deserializer::from_str(text).next() {
        let _ = doc.deserialize_map(Top(&mut spellings));
    }
    let tags = severity_override_tagged_spellings(text);
    spellings
        .into_iter()
        .map(|spelling| KeyText {
            tag: tags.get(&spelling).cloned(),
            spelling,
        })
        .collect()
}

/// `spelling → tag` for every `!!`-tagged scalar key in the LAST top-level
/// `severity_overrides:` block of `text`'s first document. The block is
/// found line-wise — the `severity_overrides:` line with the SMALLEST indent
/// (a `severity_overrides:` nested under another key indents deeper and is a
/// value's key, never this mapping — #490 review) and, among those, the last
/// (Psych's duplicate-key rule) — and only its direct key lines are read: a
/// deeper line is value contents, and on a direct line an `!!` counts only
/// in KEY position (before the first unquoted top-level `:`; `{!!float k: v}`
/// on the `severity_overrides:` line itself is the flow mapping it opens).
/// A scalar the scan cannot shape (a `!!`-spelling it can't match to a
/// collected text, a `!foo` local tag) simply contributes nothing tagged;
/// [`plain_key_to_s`] then reads the key as plain, its usual best-effort
/// stance.
fn severity_override_tagged_spellings(text: &str) -> HashMap<String, String> {
    // `severity_overrides:` written plainly, quoted (`"severity_overrides":`)
    // or as a flow document's first key (`{severity_overrides: {…}}`).
    let is_key_line = |trimmed: &str| {
        let t = trimmed
            .strip_prefix('{')
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let name = t
            .strip_prefix("severity_overrides")
            .or_else(|| {
                t.strip_prefix('"')
                    .and_then(|r| r.strip_prefix("severity_overrides"))
                    .and_then(|r| r.strip_prefix('"'))
            })
            .or_else(|| {
                t.strip_prefix('\'')
                    .and_then(|r| r.strip_prefix("severity_overrides"))
                    .and_then(|r| r.strip_prefix('\''))
            });
        name.is_some_and(|rest| rest.trim_start().starts_with(':'))
    };
    // The smallest indent any `severity_overrides:` candidate carries — a
    // nested use can only sit deeper, so it is never a candidate.
    let min_indent = text
        .lines()
        .filter(|l| is_key_line(l.trim_start()))
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(usize::MAX);
    let mut block: Option<(usize, Vec<String>)> = None;
    let mut current: Option<(usize, Vec<String>)> = None;
    let mut seen_content = false;
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim_start();
        // The first document is the one `Config` loads; a `---`/`...` after
        // content began opens another document and ends this scan.
        if matches!(trimmed, "---" | "...") {
            if seen_content {
                break;
            }
            continue;
        }
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            seen_content = true;
        }
        if is_key_line(trimmed) && indent == min_indent {
            if let Some(c) = current.take() {
                block = Some(c);
            }
            current = Some((indent, vec![line.to_string()]));
            continue;
        }
        if let Some((i, lines)) = &mut current {
            if trimmed.is_empty() || trimmed.starts_with('#') || indent > *i {
                lines.push(line.to_string());
                continue;
            }
            block = current.take();
        }
    }
    if let Some(c) = current {
        block = Some(c);
    }
    let Some((block_indent, lines)) = block else {
        return HashMap::new();
    };
    // The body's direct-key indent: the smallest indent deeper than the
    // key line's. Deeper lines are nested value contents and never keys.
    let key_indent = lines[1..]
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with('#')
        })
        .map(|l| l.len() - l.trim_start().len())
        .filter(|&i| i > block_indent)
        .min()
        .unwrap_or(usize::MAX);
    let mut out = HashMap::new();
    for (li, line) in lines.iter().enumerate() {
        let indent = line.len() - line.trim_start().len();
        let is_direct = li == 0 || indent == key_indent;
        if !is_direct {
            continue;
        }
        // On a body line only `!!` in key position counts — a tag in a
        // value (`x: {!!float k: w}`, `severity_overrides:` nested here)
        // names a nested mapping's key, never an override key. The
        // `severity_overrides:` key line itself is scanned whole: what
        // follows its colon is the flow mapping it opens.
        let scan_end = if li == 0 {
            line.len()
        } else {
            key_position_end(line)
        };
        let line = &line[..scan_end];
        let bytes = line.as_bytes();
        let mut i = 0;
        while let Some(off) = line[i..].find('!') {
            let at = i + off;
            i = at + 1;
            // A tag starts a token — `it!s` or `a!=b` inside a key is not
            // one.
            if at > 0 && !matches!(bytes[at - 1], b' ' | b'\t' | b'{' | b'[' | b',' | b':') {
                continue;
            }
            // `!!name`, `!name` and `!<tag:…>` all reach Psych's `deserialize`
            // tag arms the same way — a `!float` local tag resolves like
            // `!!float`, and a verbatim tag resolves on its last segment.
            let tag = if bytes.get(i) == Some(&b'!') {
                i += 1;
                let end = bytes[i..]
                    .iter()
                    .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                    .map(|p| i + p)
                    .unwrap_or(line.len());
                let t = line[i..end].to_string();
                i = end;
                t
            } else if bytes.get(i) == Some(&b'<') {
                let Some(gt) = line[i..].find('>').map(|p| i + p) else {
                    break;
                };
                let inner = &line[i + 1..gt];
                i = gt + 1;
                inner.rsplit(':').next().unwrap_or(inner).to_string()
            } else if bytes.get(i).is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_') {
                let end = bytes[i..]
                    .iter()
                    .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                    .map(|p| i + p)
                    .unwrap_or(line.len());
                let t = line[i..end].to_string();
                i = end;
                t
            } else {
                continue;
            };
            if tag.is_empty() {
                continue;
            }
            while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            let spelling = match bytes.get(i) {
                Some(b'\'') => {
                    let mut s = String::new();
                    let mut j = i + 1;
                    while j < line.len() {
                        if bytes[j] == b'\'' {
                            if bytes.get(j + 1) == Some(&b'\'') {
                                s.push('\'');
                                j += 2;
                            } else {
                                break;
                            }
                        } else {
                            s.push(bytes[j] as char);
                            j += 1;
                        }
                    }
                    i = j + 1;
                    s
                }
                Some(b'"') => {
                    let mut s = String::new();
                    let mut j = i + 1;
                    while j < line.len() && bytes[j] != b'"' {
                        s.push(bytes[j] as char);
                        j += usize::from(bytes[j] == b'\\') + 1;
                    }
                    i = j + 1;
                    s
                }
                _ => {
                    let end = bytes[i..]
                        .iter()
                        .position(|b| matches!(b, b' ' | b'\t' | b':' | b',' | b'}' | b']' | b'#'))
                        .map(|p| i + p)
                        .unwrap_or(line.len());
                    let s = line[i..end].to_string();
                    i = end;
                    s
                }
            };
            if !spelling.is_empty() {
                out.insert(spelling, tag);
            }
        }
    }
    out
}

/// The offset where a YAML mapping line's KEY position ends — the first
/// unquoted `:` outside `{}`/`[]` that a space or the line's end follows.
/// `!!` tags before it are the key's; tags after it sit inside a value.
fn key_position_end(line: &str) -> usize {
    let bytes = line.as_bytes();
    let (mut i, mut depth, mut quote) = (0usize, 0usize, b'\0');
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if quote == 0 => quote = b'\'',
            b'\'' if quote == b'\'' => {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 1;
                } else {
                    quote = 0;
                }
            }
            b'"' if quote == 0 => quote = b'"',
            b'"' if quote == b'"' => quote = 0,
            b'\\' if quote == b'"' => i += 1,
            b'{' | b'[' if quote == 0 => depth += 1,
            b'}' | b']' if quote == 0 => depth = depth.saturating_sub(1),
            b':' if quote == 0 && depth == 0 => {
                if matches!(bytes.get(i + 1), None | Some(b' ' | b'\t')) {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    line.len()
}


/// The `to_s` names of a non-String `severity_overrides:` key — every
/// written key text serde_yaml resolves to `key`, in file order, deduped.
/// Spellings that resolve to the same loaded key can carry DIFFERENT names
/// (`0o17` + `15`: Psych keeps `String("0o17")` and `Integer(15)` as
/// separate keys, so the reference warns both — #490 review); a key no
/// spelling settles yields an empty vec and the caller names the loaded
/// scalar. Only texts made of the characters a YAML null, bool, int or
/// float can be spelled with are resolved, so a quoted key's text is never
/// re-read as YAML syntax.
fn plain_key_to_s(key: &serde_yaml::Value, texts: &[KeyText]) -> Vec<String> {
    use serde_yaml::Value;
    let same = |a: &Value, b: &Value| match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_f64() && y.is_f64() => {
            let (x, y) = (x.as_f64()?, y.as_f64()?);
            Some(x == y && x.is_sign_negative() == y.is_sign_negative() || x.is_nan() && y.is_nan())
        }
        _ => Some(a == b),
    };
    let mut found: Vec<String> = Vec::new();
    for kt in texts {
        let t = &kt.spelling;
        if !t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-' | b'_' | b'~')) {
            continue;
        }
        let resolved = if t.is_empty() {
            Value::Null
        } else {
            match serde_yaml::from_str::<Value>(t) {
                Ok(v) => v,
                Err(_) => continue,
            }
        };
        let Some(true) = same(&resolved, key) else {
            continue;
        };
        let Some(s) = psych_key_to_s(t, kt.tag.as_deref()) else {
            continue;
        };
        if !found.contains(&s) {
            found.push(s);
        }
    }
    found
}

/// `key.to_s` for a `severity_overrides:` key that no written spelling
/// settles — a `<<`-merged entry's key has no spelling of its own, but the
/// reference's audit still iterates the LOADED hash and names it (issue
/// #490): `15` -> `"15"`, `1000.0` -> `"1000.0"`, `true` -> `"true"`,
/// `nil` -> `""`.
fn loaded_scalar_to_s(key: &serde_yaml::Value) -> Option<String> {
    use serde_yaml::Value;
    Some(match key {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        // `as_f64` accepts an integer (`15` -> "15.0", a name the reference
        // never prints) — integral keys name themselves first (#490 review).
        Value::Number(n) => n
            .as_i64()
            .map(|i| i.to_string())
            .or_else(|| n.as_u64().map(|u| u.to_string()))
            .or_else(|| n.as_f64().map(rigor_types::ruby_float_to_s))
            .unwrap_or_else(|| n.to_string()),
        _ => return None,
    })
}

/// `k.to_s` for a `severity_overrides:` key that WAS tagged (`!!float 1e3`):
/// Psych's `ToRuby#deserialize` is narrow — `str` reads the value, `float`
/// does `Float(tokenize(v))` — and EVERY OTHER tag (`int`, `bool`, `null`,
/// unknown, verbatim) falls through to `tokenize`: the scalar resolves as
/// its PLAIN text (`!!int 0o17` → `"0o17"`, `!!bool 0x10` → `"16"`,
/// `!!null x` → `"x"`, `!!float 0x10` → `"16.0"`). Issue #490.
fn psych_key_to_s(t: &str, tag: Option<&str>) -> Option<String> {
    match tag {
        Some("str") => Some(t.to_string()),
        Some("float") => Some(psych_float_to_s(t)),
        Some(_) | None => psych_plain_to_s(t),
    }
}

/// `Float(tokenize(v))` — the reference's `deserialize` `float` arm:
/// `tokenize` resolves `0x10`/`017`/`.inf` first, then the result goes
/// through `Float(...)`, whose `to_s` spells `16.0`, `15.0`, `Infinity`.
fn psych_float_to_s(t: &str) -> String {
    let cleaned: String = t.chars().filter(|&c| c != ',' && c != '_').collect();
    if cleaned.eq_ignore_ascii_case(".inf") {
        return "Infinity".to_string();
    }
    if cleaned.eq_ignore_ascii_case("-.inf") {
        return "-Infinity".to_string();
    }
    if cleaned.eq_ignore_ascii_case(".nan") {
        return "NaN".to_string();
    }
    if let Some(i) = psych_int(&cleaned) {
        return rigor_types::ruby_float_to_s(i as f64);
    }
    match cleaned.parse::<f64>() {
        Ok(f) => rigor_types::ruby_float_to_s(f),
        // `Float("garbage")` raises on the reference — the load fails before
        // any audit; name by text.
        Err(_) => t.to_string(),
    }
}

/// `Psych::ScalarScanner#tokenize(text).to_s` for a PLAIN scalar (Ruby
/// 4.0's Psych, legacy integers; `nil.to_s` is `""`), or `None` past
/// `i128`. A time, a date or a symbol reads as its own text: plain, it
/// makes the reference's `safe_load` raise `Psych::DisallowedClass` before
/// any audit, so only the quoted String reaches one.
fn psych_plain_to_s(t: &str) -> Option<String> {
    use regex::Regex;
    use std::sync::OnceLock;
    static RES: OnceLock<[Regex; 8]> = OnceLock::new();
    let [stringish, time, date, sexagesimal, sexagesimal_float, float, int, lone_dot] = RES.get_or_init(|| {
        [
            Regex::new(r"^[^\d.:-]?[\p{Alphabetic}_\s!@#$%^&*(){}<>|/\\~;=]+").unwrap(),
            Regex::new(r"^-?\d{4}-\d{1,2}-\d{1,2}(?:[Tt]|\s+)\d{1,2}:\d\d:\d\d").unwrap(),
            Regex::new(r"^\d{4}-(?:1[012]|0\d|\d)-(?:[12]\d|3[01]|0\d|\d)$").unwrap(),
            Regex::new(r"^[-+]?[0-9][0-9_]*(:[0-5]?[0-9]){1,2}$").unwrap(),
            Regex::new(r"^[-+]?[0-9][0-9_]*(:[0-5]?[0-9]){1,2}\.[0-9_]*$").unwrap(),
            Regex::new(r"^[-+]?([0-9][0-9_,]*)?\.[0-9]*([eE][-+][0-9]+)?$").unwrap(),
            Regex::new(
                r"^(?:[-+]?0b[_,]*[0-1][0-1_,]*|[-+]?0[_,]*[0-7][0-7_,]*|[-+]?(?:0|[1-9](?:[0-9]|,[0-9]|_[0-9])*)|[-+]?0x[_,]*[0-9a-fA-F][0-9a-fA-F_,]*)$",
            )
            .unwrap(),
            Regex::new(r"^[-+]?\.$").unwrap(),
        ]
    });
    if t.is_empty() {
        return Some(String::new());
    }
    if stringish.is_match(t) || t.contains('\n') {
        let lower = t.to_ascii_lowercase();
        return Some(if t.chars().count() > 5
            || !matches!(lower.chars().next(), Some('y' | 't' | 'o' | 'n' | 'f' | '~'))
        {
            t.to_string()
        } else if t == "~" || lower == "null" {
            String::new()
        } else if matches!(lower.as_str(), "yes" | "true" | "on") {
            "true".to_string()
        } else if matches!(lower.as_str(), "no" | "false" | "off") {
            "false".to_string()
        } else {
            t.to_string()
        });
    }
    // Ruby's `^` matches after any newline; only the first line can match
    // these once the String branch took every text holding one.
    if time.is_match(t) || date.is_match(t) {
        return Some(t.to_string());
    }
    let lower = t.to_ascii_lowercase();
    if lower == ".inf" || lower == "+.inf" {
        return Some("Infinity".to_string());
    }
    if lower == "-.inf" {
        return Some("-Infinity".to_string());
    }
    if lower == ".nan" {
        return Some("NaN".to_string());
    }
    if t.starts_with(':') && t.chars().count() > 1 {
        return Some(t.to_string());
    }
    if sexagesimal.is_match(t) {
        // `n.to_i * 60 ** (e - 2).abs` summed: `1:30` is 5400, Psych's own
        // reading (a two-part value counts hours and minutes).
        let mut total: i128 = 0;
        for (e, n) in t.split(':').enumerate() {
            let digits: String = n.chars().filter(|&c| c != '_').collect();
            let v: i128 = digits.parse().ok()?;
            total += v * 60i128.pow((e as i32 - 2).unsigned_abs());
        }
        return Some(total.to_string());
    }
    if sexagesimal_float.is_match(t) {
        let mut total = 0.0f64;
        for (e, n) in t.split(':').enumerate() {
            let digits: String = n.chars().filter(|&c| c != '_').collect();
            let v: f64 = digits.parse().ok()?;
            total += v * 60f64.powi((e as i32 - 2).abs());
        }
        return Some(rigor_types::ruby_float_to_s(total));
    }
    if float.is_match(t) {
        if lone_dot.is_match(t) {
            return Some(t.to_string());
        }
        // `Float(string.delete(',_').gsub(/\.([Ee]|$)/, '\1'))`
        let cleaned: String = t.chars().filter(|&c| c != ',' && c != '_').collect();
        let cleaned = match cleaned.find('.') {
            Some(i) if matches!(cleaned[i + 1..].chars().next(), None | Some('e' | 'E')) => {
                format!("{}{}", &cleaned[..i], &cleaned[i + 1..])
            }
            _ => cleaned,
        };
        return cleaned.parse::<f64>().ok().map(rigor_types::ruby_float_to_s);
    }
    if int.is_match(t) {
        return psych_int(t).map(|v| v.to_string());
    }
    Some(t.to_string())
}

/// `Psych`'s `!!int` resolution of `t` — `Integer(string.delete(',_'))` with
/// `0b` / `0x` / a leading-`0` octal — or `None` when the text is not an
/// integer spelling Psych's scalar scanner accepts (it then stays a String:
/// `!!int 0o17` loads as `"0o17"`, issue #490).
fn psych_int(t: &str) -> Option<i128> {
    use regex::Regex;
    use std::sync::OnceLock;
    static INT: OnceLock<Regex> = OnceLock::new();
    let int = INT.get_or_init(|| {
        Regex::new(
            r"^(?:[-+]?0b[_,]*[0-1][0-1_,]*|[-+]?0[_,]*[0-7][0-7_,]*|[-+]?(?:0|[1-9](?:[0-9]|,[0-9]|_[0-9])*)|[-+]?0x[_,]*[0-9a-fA-F][0-9a-fA-F_,]*)$",
        )
        .unwrap()
    });
    if !int.is_match(t) {
        return None;
    }
    let cleaned: String = t.chars().filter(|&c| c != ',' && c != '_').collect();
    let (neg, mag) = match cleaned.strip_prefix('-') {
        Some(m) => (true, m),
        None => (false, cleaned.strip_prefix('+').unwrap_or(&cleaned)),
    };
    let value = if let Some(h) = mag.strip_prefix("0x") {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(b) = mag.strip_prefix("0b") {
        i128::from_str_radix(b, 2).ok()?
    } else if mag.len() > 1 && mag.starts_with('0') {
        i128::from_str_radix(&mag[1..], 8).ok()?
    } else {
        mag.parse::<i128>().ok()?
    };
    Some(if neg { -value } else { value })
}

fn parse_yaml(text: &str) -> Result<serde_yaml::Value, serde_yaml::Error> {
    let Some(doc) = serde_yaml::Deserializer::from_str(text).next() else {
        return Ok(serde_yaml::Value::Null);
    };
    Ok(DupOk::deserialize(doc)?.0)
}

/// A `serde_yaml::Value` deserialized with Psych's duplicate-key semantics —
/// last-wins at every level, instead of serde_yaml `Value`'s
/// `duplicate entry with key` rejection. The visitor collects each mapping's
/// `(key, value)` pairs itself, so nothing between the parser and the map can
/// reject a repeat.
struct DupOk(serde_yaml::Value);

impl<'de> Deserialize<'de> for DupOk {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        d.deserialize_any(DupOkVisitor)
    }
}

struct DupOkVisitor;

impl<'de> serde::de::Visitor<'de> for DupOkVisitor {
    type Value = DupOk;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any YAML value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Bool(v)))
    }
    fn visit_i64<E>(self, v: i64) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Number(serde_yaml::Number::from(v))))
    }
    fn visit_i128<E>(self, v: i128) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Number(serde_yaml::Number::from(
            i64::try_from(v).unwrap_or(i64::MAX),
        ))))
    }
    fn visit_u64<E>(self, v: u64) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Number(serde_yaml::Number::from(v))))
    }
    fn visit_u128<E>(self, v: u128) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Number(serde_yaml::Number::from(
            u64::try_from(v).unwrap_or(u64::MAX),
        ))))
    }
    fn visit_f64<E>(self, v: f64) -> Result<DupOk, E> {
        let n = serde_yaml::Number::from(v);
        Ok(DupOk(serde_yaml::Value::Number(n)))
    }
    fn visit_str<E>(self, v: &str) -> Result<DupOk, E>
    where
        E: serde::de::Error,
    {
        Ok(DupOk(serde_yaml::Value::String(v.to_string())))
    }
    fn visit_char<E>(self, v: char) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::String(v.to_string())))
    }
    fn visit_none<E>(self) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Null))
    }
    fn visit_unit<E>(self) -> Result<DupOk, E> {
        Ok(DupOk(serde_yaml::Value::Null))
    }
    fn visit_some<D>(self, d: D) -> Result<DupOk, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        DupOk::deserialize(d)
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<DupOk, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(DupOk(v)) = seq.next_element::<DupOk>()? {
            items.push(v);
        }
        Ok(DupOk(serde_yaml::Value::Sequence(items)))
    }
    fn visit_map<A>(self, mut map: A) -> Result<DupOk, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut m = serde_yaml::Mapping::new();
        while let Some((DupOk(k), DupOk(v))) = map.next_entry::<DupOk, DupOk>()? {
            if k.as_str() == Some("<<") {
                // YAML merge key, Psych's `merge_key` semantics — each `<<`
                // pair is handled in document order and every `<<` is
                // honoured (a repeated `<<` is NOT last-wins like other dup
                // keys; oracle: two `<<:` entries both merge). A mapping
                // value merges its entries; a sequence merges each element
                // only when EVERY element is a mapping. Anything else keeps
                // `<<` as a literal key (oracle: `{<<: 5}` loads
                // `{"<<" => 5}` verbatim — no error path). Merged entries
                // only fill slots not already taken: an explicit key always
                // wins, and the earlier of two merges wins.
                match v {
                    serde_yaml::Value::Mapping(mm) => {
                        for (mk, mv) in mm {
                            if m.get(&mk).is_none() {
                                m.insert(mk, mv);
                            }
                        }
                    }
                    serde_yaml::Value::Sequence(seq)
                        if seq
                            .iter()
                            .all(|e| matches!(e, serde_yaml::Value::Mapping(_))) =>
                    {
                        for e in seq {
                            if let serde_yaml::Value::Mapping(mm) = e {
                                for (mk, mv) in mm {
                                    if m.get(&mk).is_none() {
                                        m.insert(mk, mv);
                                    }
                                }
                            }
                        }
                    }
                    other => {
                        m.insert(serde_yaml::Value::String("<<".to_string()), other);
                    }
                }
                continue;
            }
            // Psych last-wins: `Hash#[]=` overwrites, and serde_yaml's
            // `Mapping::insert` replaces the existing entry the same way.
            m.insert(k, v);
        }
        Ok(DupOk(serde_yaml::Value::Mapping(m)))
    }

    /// serde_yaml surfaces a non-standard tag (`!foo`, `!ruby/object:Foo`)
    /// through `visit_enum` — the "variant" is the tag text minus the `!`.
    /// Psych drops an unrecognized tag and loads the bare value; `!ruby/*`
    /// is `Psych::DisallowedClass` upstream (uncaught — fatal on both sides,
    /// so here it just keeps dying).
    fn visit_enum<A>(self, data: A) -> Result<DupOk, A::Error>
    where
        A: serde::de::EnumAccess<'de>,
    {
        use serde::de::VariantAccess;
        let (tag, variant) = data.variant::<String>()?;
        if tag.starts_with("ruby/") {
            return Err(<A::Error as serde::de::Error>::custom(format!(
                "Tried to load unspecified class: {tag}"
            )));
        }
        variant.newtype_variant::<DupOk>()
    }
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

/// Issue #253 — Psych 1.1 vs serde_yaml 1.2 scalar resolution for the
/// `severity:` keys, applied per file before the include merge. A PLAIN,
/// untagged `off`/`on`/`no`/`yes` (case-insensitively) is `false`/`true` to
/// the reference — [`psych_booleans`] reads the written spellings off the
/// libyaml event stream, and this flips the matching serde Strings in `raw`:
/// the value then hits `validate_severity_overrides`'s `a YAML boolean`
/// error, and `severity_profile` takes the uncaught `to_sym` crash path.
/// Every other shape keeps serde's read: quoted and `!!`-tagged spellings are
/// Strings on both parsers, and a decline (a config the reference rejects that
/// the port accepts) is the safe side for a load gate.
fn flip_psych_boolean_severities(raw: &mut serde_yaml::Mapping, text: &str) {
    let psych = psych_booleans::scan(text);
    if let Some(v) = raw.get_mut("severity_profile") {
        if let serde_yaml::Value::String(s) = v {
            if let Some(b) = psych
                .severity_profile
                .filter(|&b| psych_booleans::bare_boolean_word(s) == Some(b))
            {
                *v = serde_yaml::Value::Bool(b);
            }
        }
    }
    let Some(serde_yaml::Value::Mapping(map)) = raw.get_mut("severity_overrides") else {
        return;
    };
    for (k, v) in map.iter_mut() {
        // The scan names slots by their written key text, so a non-String key
        // matches through its `to_s` (`5: off` is `severity_overrides[5]`).
        let serde_yaml::Value::String(s) = v else { continue };
        let Some(b) = psych_booleans::bare_boolean_word(s) else { continue };
        if psych.severity_overrides.get(&ruby_to_s(k)) == Some(&Some(b)) {
            *v = serde_yaml::Value::Bool(b);
        }
    }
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
// `plugins_io.network`/`severity_profile`/`budget_overrun_strategy`, and all
// of `Dependencies.from_h`), which upstream dies on with a backtrace and
// exit 1. The port prints the same `rigor: <message>` line and takes the same
// exit code; the backtrace itself is not reproduced.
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

/// Peel `Tagged` wrappers so every validator sees the payload's real shape —
/// `YAML.safe_load_file(aliases: false)` upstream tags carry no payload
/// semantics a config reader consults either.
fn untag(v: &serde_yaml::Value) -> &serde_yaml::Value {
    match v {
        serde_yaml::Value::Tagged(t) => untag(&t.value),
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
    match untag(v) {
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
/// `/\A[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)*\z/` grammar.
fn check_effect_labels_where(value: &serde_yaml::Value, where_: &str) -> Result<(), LoadFailure> {
    for label in ruby_array_raw(value) {
        let l = ruby_to_s(&label);
        // `/\A[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)*\z/` — a leading letter, then
        // lowercase/digit segments, `.`-separated (a bare `""` fails).
        let seg_ok = |s: &str| {
            s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
                && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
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
/// empty default; any other non-Hash is the `ArgumentError`
/// `dependencies: must be a Hash` (exit 1, uncaught upstream). Nested
/// `source_inference` entries, `budget_per_gem` and `budget_overrun_strategy`
/// are the same uncaught `ArgumentError` surface.
fn coerce_dependencies(merged: &serde_yaml::Mapping) -> Result<(), LoadFailure> {
    let Some(v) = merged.get("dependencies") else {
        return Ok(());
    };
    let v = untag(v);
    if matches!(v, serde_yaml::Value::Null) {
        return Ok(());
    }
    let serde_yaml::Value::Mapping(dep) = v else {
        return Err(crash_failure(format!(
            "dependencies: must be a Hash, got {}",
            ruby_inspect(v)
        )));
    };
    if let Some(si) = dep.get("source_inference") {
        let si = untag(si);
        if !(matches!(si, serde_yaml::Value::Null | serde_yaml::Value::Bool(false))) {
            let serde_yaml::Value::Sequence(entries) = si else {
                return Err(crash_failure(format!(
                    "dependencies.source_inference: must be a list of entries \
                     (or false / omitted to disable), got {}",
                    ruby_inspect(si)
                )));
            };
            for raw in entries {
                let serde_yaml::Value::Mapping(entry) = untag(raw) else {
                    return Err(crash_failure(format!(
                        "dependencies.source_inference[] entry must be a Hash, got {}",
                        ruby_inspect(raw)
                    )));
                };
                // `gem:` — non-empty String only.
                match entry.get("gem").map(untag) {
                    Some(serde_yaml::Value::String(g)) if !g.is_empty() => {}
                    other => {
                        return Err(crash_failure(format!(
                            "dependencies.source_inference[].gem must be a non-empty String, got {}",
                            other.map_or_else(|| "nil".to_string(), ruby_inspect)
                        )));
                    }
                }
                // `mode:` — `(value || "when_missing").to_sym`: nil defaults,
                // a String checks membership, anything else NoMethodErrors.
                match entry.get("mode").map(untag) {
                    None | Some(serde_yaml::Value::Null) => {}
                    Some(serde_yaml::Value::String(m))
                        if matches!(m.as_str(), "disabled" | "when_missing" | "full") => {}
                    Some(v @ serde_yaml::Value::String(_)) => {
                        return Err(crash_failure(format!(
                            "dependencies.source_inference[].mode must be one of \
                             [:disabled, :when_missing, :full], got {}",
                            ruby_inspect(v)
                        )));
                    }
                    Some(other) => {
                        return Err(crash_failure(format!(
                            "undefined method 'to_sym' for {}",
                            ruby_receiver_name(other)
                        )));
                    }
                }
                // `roots:` — `Array(fetch("roots", ["lib"])).map(&:to_s)`; an
                // explicitly empty result (including `roots: nil`) raises.
                if let Some(roots) = entry.get("roots") {
                    if ruby_array_raw(roots).is_empty() {
                        return Err(crash_failure(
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
                    return Err(crash_failure(format!(
                        "dependencies.budget_per_gem must be in the range 1250..20000, got {}",
                        ruby_inspect(b)
                    )));
                }
            }
            _ => {
                return Err(crash_failure(format!(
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
            serde_yaml::Value::String(_) => {
                return Err(crash_failure(format!(
                    "dependencies.budget_overrun_strategy must be one of \
                     [:walker_cap, :dependency_silence], got {}",
                    ruby_inspect(s)
                )));
            }
            other => {
                return Err(crash_failure(format!(
                    "undefined method 'to_sym' for {}",
                    ruby_receiver_name(other)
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

/// The `(line, column, detail)` of the `Psych::SyntaxError` the reference
/// raises for `text`, which serde_yaml rejected with `serde_display`.
///
/// The libyaml error itself ([`psych_error::first_document_error`]) is the
/// source: Psych's position is libyaml's `context_mark + 1` and its detail
/// `[problem, context].compact.join(" ")` ([`psych_detail`]). Only when
/// libyaml parses the first document cleanly (serde_yaml's own errors, e.g.
/// its recursion limit) does this fall back to [`psych_render_display`].
fn psych_render(text: &str, serde_display: &str) -> (usize, usize, String) {
    match psych_error::first_document_error(text) {
        Some(e) => (e.line, e.column, psych_detail(&e.problem, e.context.as_deref())),
        None => psych_render_display(serde_display),
    }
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

/// Split a serde_yaml error Display into Psych's `(line, column,
/// "problem context")` pieces: the header position is the LAST embedded
/// ` at line L column C` (the context anchor — where the construct started,
/// e.g. the `[` of an unterminated flow sequence), and the detail is
/// `problem` + ` ` + `context` — the position fragments removed and serde's
/// `", "` separator between them replaced by a space. A message with no
/// position text keeps `(0, 0)` and itself as the detail.
///
/// Only reached for an error serde_yaml raises above libyaml (no libyaml
/// error, so no Psych counterpart): the Display hides zero marks and a
/// context mark equal to the problem mark, so for libyaml's own errors the
/// position this recovers can be wrong (#349).
fn psych_render_display(detail: &str) -> (usize, usize, String) {
    // Each ` at line <n> column <m>` marker as (start, end, line, column).
    let mut marks: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut search = 0usize;
    while let Some(off) = detail[search..].find(" at line ") {
        let start = search + off;
        let tail = &detail[start + " at line ".len()..];
        let Some((n, r)) = tail.split_once(" column ") else {
            search = start + " at line ".len();
            continue;
        };
        let Ok(line) = n.trim().parse::<usize>() else {
            search = start + " at line ".len();
            continue;
        };
        let digits = r.bytes().take_while(|b| b.is_ascii_digit()).count();
        let Ok(column) = r[..digits].parse::<usize>() else {
            search = start + " at line ".len();
            continue;
        };
        let end = start + " at line ".len() + n.len() + " column ".len() + digits;
        marks.push((start, end, line, column));
        search = end;
    }
    let Some(&(_, _, line, column)) = marks.last() else {
        return (0, 0, detail.to_string());
    };
    // The header position is the LAST marker's (the context anchor when one
    // carries a position — Psych's `e.line`/`e.column` — else the problem's).
    // The detail is `problem` + ` ` + `context`: every marker dropped and each
    // text piece between them stripped of serde's `, ` separator. Covers all
    // three emitted shapes: `{p} at line L C` (no context), `{p} at line L C,
    // {ctx}` (context without a position), and `{p} at line L C, {ctx} at
    // line L2 C2` (positioned context); N>2 markers degrade the same way.
    let mut pieces: Vec<&str> = Vec::new();
    let mut cursor = 0usize;
    for &(start, end, _, _) in &marks {
        pieces.push(&detail[cursor..start]);
        cursor = end;
    }
    pieces.push(&detail[cursor..]);
    let problem = pieces[0];
    let mut rendered = problem.to_string();
    for piece in &pieces[1..] {
        let piece = piece.strip_prefix(", ").unwrap_or(piece);
        if piece.is_empty() {
            continue;
        }
        if !rendered.is_empty() {
            rendered.push(' ');
        }
        rendered.push_str(piece);
    }
    (line, column, rendered)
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
    key_texts: &mut Vec<KeyText>,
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
    // `read_yaml` read it as UTF-8 already.
    if let Ok(text) = std::fs::read_to_string(absolute) {
        key_texts.extend(severity_override_key_texts(&text));
        // Issue #253 — Psych 1.1 resolves bare `off`/`on`/`no`/`yes` to
        // `false`/`true` where serde_yaml's 1.2 parse keeps the String, so a
        // `severity_overrides:` value or a `severity_profile:` scalar the
        // reference dies on loads fine here. Flip this file's severity values
        // to the Psych resolution BEFORE the include merge — exactly where
        // the reference's parser resolves them — so the merged values reach
        // the coercions' existing boolean error paths.
        flip_psych_boolean_severities(&mut raw, &text);
    }
    let base_dir = absolute.parent().unwrap_or_else(|| Path::new("/"));
    let includes = match raw.remove("includes") {
        Some(v) => {
            *includes_seen = true;
            ruby_array_raw(&v)
        }
        None => Vec::new(),
    };
    resolve_paths_in(&mut raw, base_dir)?;
    let mut next_visited = visited.clone();
    next_visited.insert(absolute.to_path_buf());
    merge_includes(raw, &includes, base_dir, &next_visited, includes_seen, key_texts)
}

/// `Configuration::merge_includes`: each `includes:` entry is
/// `ConfigPath.absolute(inc.to_s, base_dir)` — `base_dir` is the INCLUDING file's
/// directory — then loaded recursively; a missing one is the load-time
/// `include not found: <inc> (referenced from <base_dir>)` error (exit 64).
/// Included files merge left-to-right (a later include wins over an earlier),
/// then the current file's own keys merge over the lot.
fn merge_includes(
    data: serde_yaml::Mapping,
    includes: &[serde_yaml::Value],
    base_dir: &Path,
    visited: &std::collections::BTreeSet<std::path::PathBuf>,
    includes_seen: &mut bool,
    key_texts: &mut Vec<KeyText>,
) -> Result<serde_yaml::Mapping, LoadFailure> {
    let mut accumulated = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    for inc in includes {
        let inc_path = expand_config_entry(&ruby_to_s(inc), base_dir);
        if !inc_path.exists() {
            return Err(LoadFailure {
                message: format!(
                    "include not found: {} (referenced from {})",
                    ruby_inspect(inc),
                    base_dir.display()
                ),
                code: 64,
            });
        }
        let sub = load_with_includes(&inc_path, visited, includes_seen, key_texts)?;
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
fn expand_config_entry(entry: &str, base: &Path) -> std::path::PathBuf {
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
fn dir_home() -> Option<String> {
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
    pub fn retain_unexcluded(&self, files: &mut Vec<String>) {
        if self.absolute.is_empty() && self.relative.is_empty() {
            return;
        }
        let mut real_dirs = HashMap::new();
        files.retain(|f| !self.excludes_cached(f, &mut real_dirs));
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
fn lexical_absolute(path: &Path, dir: &Path) -> std::path::PathBuf {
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
        // there but cannot be read — upstream the `Errno::EISDIR` escapes
        // `rescue ConfigurationError` and dies (exit 1) — and the LSP treats it
        // like broken (keep the last good config) rather than like a delete.
        let as_dir = dir.join("dir.yml");
        std::fs::create_dir_all(&as_dir).unwrap();
        assert!(matches!(
            Config::read(&as_dir),
            ConfigRead::Fatal(ref f) if f.code == 1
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
        let off = Config { bundler: BundlerConfig { auto_detect: false, lockfile_set: false }, ..Default::default() };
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

    /// Issue #349 — `psych_render` reads libyaml's own error, as Psych's
    /// `make_exception` does: the position is `context_mark + 1` even where
    /// serde_yaml's Display hides that mark (zero, or equal to the problem
    /// mark, or no context at all), the detail is `problem context` joined by
    /// a space, and libyaml 0.2.5's `hexdecimal` spelling is kept. Every row
    /// is the oracle's output (pin f7595e289, Psych 5.3.1 / libyaml 0.2.5).
    #[test]
    fn psych_render_reads_libyaml_marks() {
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
            let e = parse_yaml(yaml).expect_err(yaml);
            assert_eq!(
                psych_render(yaml, &e.to_string()),
                (line, column, detail.to_string()),
                "{yaml:?}"
            );
        }
        // A document libyaml parses: the first document only, as Psych.
        assert_eq!(psych_error::first_document_error("a: 1\n"), None);
        assert_eq!(psych_error::first_document_error("a: 1\n--- [\n"), None);
    }

    /// The serde-Display fallback still joins problem and context with a
    /// space, for each of serde_yaml's position shapes.
    #[test]
    fn psych_render_display_joins_with_a_space() {
        assert_eq!(
            psych_render_display("p at line 2 column 3, ctx at line 1 column 4"),
            (1, 4, "p ctx".to_string())
        );
        assert_eq!(psych_render_display("p at line 2 column 3, ctx"), (2, 3, "p ctx".to_string()));
        assert_eq!(psych_render_display("p at line 2 column 3"), (2, 3, "p".to_string()));
        assert_eq!(
            psych_render_display("recursion limit exceeded"),
            (0, 0, "recursion limit exceeded".to_string())
        );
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

    /// An unrecognized tag (`!foo`) is DROPPED upstream — the bare value
    /// loads, the key warns unknown. `!ruby/*` is `Psych::DisallowedClass`
    /// (uncaught) upstream — still fatal here. `!!str` resolves natively.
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
            ConfigRead::Fatal(f) => assert_eq!(f.code, 64),
            _ => panic!("!ruby/object must stay fatal"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Issue #347 — `YAML.safe_load_file(absolute, aliases: false)`'s
    /// VISITOR deaths: an alias USE (`*a`, resolved or not) is
    /// `Psych::AliasesNotEnabled`, and a scalar `ScalarScanner#tokenize` /
    /// `ToRuby#deserialize` resolves through the restricted `ClassLoader`
    /// (empty `permitted_classes`) is `Psych::DisallowedClass` — both
    /// UNCAUGHT upstream (exit 1), so they are `Fatal(code 1)` here, not
    /// serde_yaml's own resolutions. A bare `&a` anchor is legal YAML, a
    /// QUOTED scalar never tokenizes, and a `Psych::SyntaxError` anywhere in
    /// the first document still outranks every visitor death (upstream
    /// parses, then walks).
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
                    assert_eq!(f.code, 1, "{yaml:?}");
                    assert!(f.message.contains(want), "{yaml:?} → {:?}", f.message);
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
        // Upstream shapes the scan DECLINES rather than guesses at: a
        // `!omap` SEQUENCE's partial member walk (`a.children.first`/`last`
        // only — `NoMethodError` on a scalar/alias element, middle members
        // unvisited, and a typed child the walk does reach dies a death the
        // bail loses), the matching-kind empty name `!map:`/`!seq:`
        // (`nil.allocate` `NoMethodError` before children), and — round 3's
        // review — three more arm shapes that raise outside the model:
        // `Float()`'s `ArgumentError` (`!float` on a non-numeric value,
        // and the untagged FLOAT arm's no-digit rewrite `.e+1`), and a
        // `!str`-family MAPPING with any NON-`str` member (round 4's
        // coarse rule: `init_with` then runs `instance_variable_set` —
        // `FrozenError` on a missing/frozen/tagged `str` value, `NameError`
        // on invalid member names — so the scan declines the superset; its
        // children still record first, and the member-less shapes still
        // complete). NOT an empty `!str:` — that arm keeps visiting (probe:
        // `x: !str: {a: 2024-01-01}` dies `Date` on both engines), and a
        // `[a, 1]` pair element loads on both. These load here; upstream's
        // own fate varies (`NoMethodError`, `FrozenError`, `ArgumentError`,
        // a reached child's class, or a clean run) — issue #347's
        // crash-shape scope.
        for yaml in [
            "x: !omap [a]\n",
            "x: !omap [2024-01-01]\n",
            "x: &a 5\ny: !omap [*a]\n",
            "x: !omap\n  - a: 2024-01-01\n",
            "x: !omap\n  - [a, 1]\n",
            "x: !map: {a: 2024-01-01}\n",
            "x: !seq: [2024-01-01]\n",
            "x: !str: {a: 1}\ny: 2024-01-01\n",
            "x: !str {a: 1}\ny: 2024-01-01\n",
            "x: !!str {a: 1}\ny: 2024-01-01\n",
            "x: !str {str: 1, a: 2}\ny: 2024-01-01\n",
            // … and any NON-`str` member at all (round 4's coarse rule):
            // `init_with`'s `instance_variable_set` also raises `NameError`
            // on invalid names and `FrozenError` on tagged/nil `str`
            // values, so the benign members-exist shapes decline too.
            "x: !str {str: foo, a: 2}\ny: 2024-01-01\n",
            "x: !str {str: 1, str: foo}\ny: 2024-01-01\n",
            "x: !str {str: {a: 1}, b: 2}\ny: 2024-01-01\n",
            "x: !str {str: foo, 1: 2}\ny: 2024-01-01\n",
            "x: !str {str: foo, \"a b\": 2}\ny: 2024-01-01\n",
            "x: !str {str: !str {}, a: 1}\ny: 2024-01-01\n",
            "x: !str {str: !float 1e5, a: 1}\ny: 2024-01-01\n",
            "x: !float abc\ny: 2024-01-01\n",
            "x: !float abc\n",
            "x: .e+1\ny: 2024-01-01\n",
            "x: .e+1\n",
        ] {
            std::fs::write(dir.join("d.yml"), yaml).unwrap();
            assert!(
                matches!(Config::read(&dir.join("d.yml")), ConfigRead::Parsed(_)),
                "{yaml:?} must decline, not die",
            );
        }
        // A `Psych::SyntaxError` outranks every visitor death upstream (the
        // document parses whole, then the visitor walks it) — these stay
        // the `not valid YAML` exit-64 surface; `!ruby/object:<other>` is a
        // `tokenize` `else` upstream but serde_yaml rejects the tag itself,
        // a `!ruby/*` divergence left as-is (issue #347 scope). A `!ruby/*`
        // tag on a COLLECTION stops the scan too — serde_yaml rejects it on
        // its own pass, and the visitor's per-tag `resolve_class` plus
        // `hash-with-ivars`'s partial member walk are out of scope — so
        // these keep exit-64 rather than naming a child scalar's class.
        // The round-3 unmodelled stops land here the same way when the
        // document's own pass decides it: a DANGLING alias after a stopped
        // scan is serde's unknown anchor, `!!float <non-numeric>` is
        // serde's own float rejection, and `!ruby/encoding` is serde's
        // `!ruby/*` rejection.
        for yaml in [
            "x: *a\ny: [unclosed\n",
            "x: 2024-01-01\nz: [unclosed\n",
            // … and a LATER syntax error still outranks a death recorded
            // before a declined `!ruby/*` collection tag — the scan stops
            // recording at the tag but keeps draining events (issue #347
            // review).
            "x: *a\ny: !ruby/object:Foo {}\nz: [unclosed\n",
            "x: 2024-01-01\ny: !ruby/object:Foo {}\nz: [unclosed\n",
            // … and the round-3 unmodelled stops with a later dangling
            // alias or a serde-rejected tag.
            "x: !str: {a: 1}\ny: *a\n",
            "x: !!float abc\ny: *a\n",
            "x: !ruby/encoding nope\ny: 2024-01-01\n",
            "x: !ruby/encoding nope\n",
            "x: -.E-5\ny: *a\n",
            "x: !ruby/object:Foo bar\n",
            "x: !ruby/object:Foo\n  a: 2024-01-01\n",
            "x: !ruby/hash-with-ivars\n  other: 2024-01-01\n",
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
    /// advances so position is always 1:1. A UTF-16 BOM is a different
    /// upstream surface (uncaught ArgumentError → exit 1).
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
        // UTF-16 BOM → the `r:bom|utf-8` ArgumentError surface, exit 1.
        std::fs::write(dir.join("u16.yml"), b"\xff\xfe a\x00:\x00 \x001\x00\n\x00").unwrap();
        match Config::read(&dir.join("u16.yml")) {
            ConfigRead::Fatal(f) => assert_eq!(f.code, 1, "{:?}", f.message),
            _ => panic!("UTF-16 BOM must be fatal"),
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
