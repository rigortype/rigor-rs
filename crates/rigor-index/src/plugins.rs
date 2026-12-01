//! Config-gated, bundled RBS plugins (ADR-25, first plugin slice).
//!
//! A bundled plugin is a PURE-RBS payload: it ships NO analyzer code, only a
//! vendored RBS bundle (the reference's `signature_paths:`) that **reopens core
//! classes** to add extension selectors. Activating a plugin means ingesting its
//! RBS on top of the embedded core via the SAME `ruby-rbs` parser + reopen-union
//! merge the core RBS uses (see [`crate::rbs::CoreData::load_with_plugins`]), so
//! the index is byte-identical to feeding the reference's bundled RBS through the
//! core path — the zero-false-positive keystone.
//!
//! **Gating is mandatory.** A plugin is applied ONLY when its id appears in
//! `.rigor.yml`'s `plugins:` list (resolved through [`bundled_plugin`]). The
//! default (no-config) load path never references this module, so default
//! behaviour stays byte-unchanged. Unknown / unbundled plugin ids resolve to
//! `None` and are silently ignored (never an error), matching the reference,
//! which simply can't load a gem it doesn't have.

/// A bundled, config-gated RBS plugin. `rbs` is one or more
/// `(relative-path, file-contents)` entries — the same `(name, contents)` shape
/// [`crate::rbs::ingest_rbs_source`] accepts — embedded at build time via
/// `include_str!` (no runtime filesystem dependency, mirroring the embedded core
/// RBS precedent in `build.rs`).
pub struct BundledPlugin {
    /// The plugin's manifest id (e.g. `"activesupport-core-ext"`).
    pub id: &'static str,
    /// The plugin's vendored RBS payload, `(name, contents)` per file.
    pub rbs: &'static [(&'static str, &'static str)],
    /// Issue #170 — the selectors the plugin's Ruby `dynamic_return` rules
    /// answer above RBS dispatch, each declared `(?) -> untyped` on the
    /// receiver classes those rules admit. Loaded only when a `plugins:`
    /// entry (not an RBS-only gem overlay) had a file stand down: the
    /// reference then still types these calls, so the port must not read
    /// them as undefined. Wider than the rules' gates, which is only silence.
    pub ruby_tier_rbs: Option<&'static str>,
    /// ADR-26 manifest `open_receivers:` — classes whose surface reaches past
    /// any signature. The ADR-72 overlay twin names the same classes
    /// (reference `GEM_OVERLAY_OPEN_RECEIVERS`).
    pub open_receivers: &'static [&'static str],
}

/// `rigor-activesupport-core-ext` — the highest-leverage Rails plugin. A
/// PURE-RBS bundle reopening Object / String / Integer / Float / Time / Date /
/// DateTime / Array / Hash / Enumerable / NilClass / TrueClass / FalseClass with
/// the most-frequently-flagged ActiveSupport core-extension selectors. The RBS is
/// vendored verbatim under `vendor/plugins/` (see that tree's `PROVENANCE.md`)
/// and embedded byte-for-byte here.
pub const ACTIVESUPPORT_CORE_EXT: BundledPlugin = BundledPlugin {
    id: "activesupport-core-ext",
    rbs: &[(
        "active_support/core_ext.rbs",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/vendor/plugins/activesupport-core-ext/active_support/core_ext.rbs"
        )),
    )],
    ruby_tier_rbs: Some(ACTIVESUPPORT_CORE_EXT_RUBY_TIER),
    open_receivers: &["ActiveSupport::Duration", "ActiveSupport::Concern"],
};

/// `ActivesupportCoreExt`'s `dynamic_return` rules: `DURATION_MULTIPLIERS`
/// on a numeric receiver (`Integer` / `Float` / `Numeric`), and
/// `symbolize_keys` / `to_options` on a `Hash`. The `+ - *` rule only
/// retypes core operators, which exist without the plugin.
const ACTIVESUPPORT_CORE_EXT_RUBY_TIER: &str = "\
class Numeric
  def second: (?) -> untyped
  def seconds: (?) -> untyped
  def minute: (?) -> untyped
  def minutes: (?) -> untyped
  def hour: (?) -> untyped
  def hours: (?) -> untyped
  def day: (?) -> untyped
  def days: (?) -> untyped
  def week: (?) -> untyped
  def weeks: (?) -> untyped
  def fortnight: (?) -> untyped
  def fortnights: (?) -> untyped
  def month: (?) -> untyped
  def months: (?) -> untyped
  def year: (?) -> untyped
  def years: (?) -> untyped
end

class Hash[unchecked out K, unchecked out V]
  def symbolize_keys: (?) -> untyped
  def to_options: (?) -> untyped
end
";

/// All bundled plugins, for iteration in tests / future dispatch.
const ALL: &[&BundledPlugin] = &[&ACTIVESUPPORT_CORE_EXT];

/// The bundled plugins shipped with rigor-rs, for enumeration (e.g. `rigor
/// doctor` reports their availability + config-gated enabled state).
pub fn bundled_plugins() -> &'static [&'static BundledPlugin] {
    ALL
}

/// Resolve a plugin id from `.rigor.yml` to its bundled payload, or `None` for an
/// unknown / unbundled id (NEVER an error — the reference likewise can't load a
/// gem it doesn't have, so an unknown id is simply inert).
///
/// Accepts BOTH spellings: the gem name (`"rigor-activesupport-core-ext"`) AND
/// the manifest id (`"activesupport-core-ext"`), normalising by stripping a
/// leading `rigor-`. Internal callers only — the config layer must use
/// [`bundled_plugin_by_gem`], since the reference's loader resolves entries
/// strictly as GEM names (issue #157: a bare `activesupport-core-ext` entry is
/// a `require` miss, not a bundled alias).
pub fn bundled_plugin(id: &str) -> Option<&'static BundledPlugin> {
    let normalized = normalize_id(id);
    ALL.iter()
        .copied()
        .find(|p| p.id == normalized)
}

/// The `Plugin::Loader.bundled_plugin_path` counterpart: resolve an entry's
/// `gem:` name to a bundled payload by its EXACT `rigor-<id>` spelling. No
/// manifest-id aliasing, no whitespace normalisation — the reference forms
/// `plugins/<gem>/lib/<gem>.rb` verbatim, so ` rigor-x ` or `rigor- ` (empty
/// id) never resolve.
pub fn bundled_plugin_by_gem(gem: &str) -> Option<&'static BundledPlugin> {
    let id = gem.strip_prefix("rigor-")?;
    ALL.iter().copied().find(|p| p.id == id)
}

/// Normalise a plugin id to its manifest-id form: trim surrounding whitespace and
/// strip a leading `rigor-` gem-name prefix. So both
/// `"rigor-activesupport-core-ext"` and `"activesupport-core-ext"` map to
/// `"activesupport-core-ext"`. The single normalization seam (the design's
/// gem-name ↔ manifest-id reconciliation lives HERE, not in the config layer).
fn normalize_id(id: &str) -> &str {
    let trimmed = id.trim();
    trimmed.strip_prefix("rigor-").unwrap_or(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_id_resolves() {
        let p = bundled_plugin("activesupport-core-ext").expect("bundled");
        assert_eq!(p.id, "activesupport-core-ext");
        assert_eq!(p.rbs.len(), 1);
        assert_eq!(p.rbs[0].0, "active_support/core_ext.rbs");
        assert!(!p.rbs[0].1.is_empty(), "embedded RBS payload must be present");
    }

    #[test]
    fn gem_name_alias_resolves_identically() {
        // The gem name (`rigor-` prefixed) resolves to the SAME bundled plugin.
        let by_gem = bundled_plugin("rigor-activesupport-core-ext").expect("bundled");
        let by_id = bundled_plugin("activesupport-core-ext").expect("bundled");
        assert!(std::ptr::eq(by_gem, by_id));
    }

    #[test]
    fn whitespace_tolerant() {
        assert!(bundled_plugin("  activesupport-core-ext  ").is_some());
    }

    #[test]
    fn unknown_id_is_none_never_errors() {
        assert!(bundled_plugin("not-a-real-plugin").is_none());
        assert!(bundled_plugin("").is_none());
        assert!(bundled_plugin("rigor-").is_none());
    }

    #[test]
    fn embedded_payload_carries_core_ext_selectors() {
        // Sanity: the vendored bytes are the ActiveSupport bundle (reopens String
        // with `squish`, Integer with `minutes`, Time with `self.current`).
        let p = bundled_plugin("activesupport-core-ext").unwrap();
        let rbs = p.rbs[0].1;
        assert!(rbs.contains("def squish"));
        assert!(rbs.contains("def minutes"));
        assert!(rbs.contains("def self.current"));
    }
}
