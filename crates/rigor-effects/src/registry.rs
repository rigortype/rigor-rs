//! The effect-label vocabulary: which spellings are recognised, which have been
//! retired, and which roots the shipped layers open.
//!
//! Ported from the reference's `lib/rigor/effects/registry.rb` (ADR-103 WD2)
//! over the vendored `vendor/effects/registry.yml`.
//!
//! **The load-bearing subtlety is [`Registry::known`]**: it answers the
//! declared rows UNION every ancestor of a declared row (`registry.rb:161`'s
//! `build_known`). Four of the ten roots — `global`, `email`, `job`, `cache` —
//! exist ONLY as implied ancestors; no row spells them. That is not academic:
//! `core.yml`'s `global` posture emits the bare `global` label, so a port that
//! validates the catalogue against the 36 declared rows alone **rejects the
//! shipped catalogue**. [`tests::known_admits_the_four_implied_roots`] pins it.
//!
//! Not ported in slice 1, deliberately: `Registry#with(labels:, owner:)` and
//! its root-ownership rule, which serve the project's `effects.labels:`
//! extension and the plugin layer — the declared lane (ADR-0043 slice 6). Slice
//! 1 needs the grammar, `known?` and `roots`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::Error;
use crate::label;

/// How far a misspelling may be from a known label before [`Registry::suggest`]
/// declines to guess (`registry.rb:36`). Two edits catches a transposition or a
/// dropped segment character without proposing an unrelated label for a
/// genuinely new spelling.
const SUGGESTION_DISTANCE_CAP: usize = 2;

/// A retired spelling maps to its replacements, which YAML may spell as a
/// scalar or as a list — the reference's `Array(replacements)`
/// (`registry.rb:168`). Vocabulary 2 carries 20 entries.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Replacements {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    #[serde(default)]
    vocabulary: u32,
    #[serde(default)]
    labels: Option<Vec<String>>,
    #[serde(default)]
    retired: Option<BTreeMap<String, Replacements>>,
    /// One line per root, new at `v0.3.5` (#429): what `rigor effects
    /// --list-labels` prints beside a root. Read, never consulted by the
    /// collector — but a reader that refuses the key rejects the shipped file.
    #[serde(default)]
    descriptions: Option<BTreeMap<String, String>>,
}

/// The shipped vocabulary, as a frozen value object.
#[derive(Debug, Clone)]
pub struct Registry {
    vocabulary_version: u32,
    labels: Vec<String>,
    known: BTreeSet<String>,
    roots: Vec<String>,
    retired: BTreeMap<String, Vec<String>>,
    descriptions: BTreeMap<String, String>,
}

impl Registry {
    /// Build a registry from registry-shaped YAML.
    ///
    /// The reference's `load_file` degrades a MISSING file to an empty
    /// vocabulary (fail-open for a bare install that opted data out) but a
    /// present-and-malformed file is a packaging bug and raises. The vendored
    /// bytes are never missing — they are `include_str!`d — so only the second
    /// half of that posture has anything to port, and it is this `Result`.
    ///
    /// # Errors
    ///
    /// [`Error::Yaml`] on unparseable YAML or an unexpected key.
    pub fn from_yaml_str(source: &str) -> Result<Self, Error> {
        let raw: RawRegistry = serde_yaml::from_str(source)?;
        let retired = raw
            .retired
            .unwrap_or_default()
            .into_iter()
            .map(|(spelling, replacements)| {
                let replacements = match replacements {
                    Replacements::One(one) => vec![one],
                    Replacements::Many(many) => many,
                };
                (spelling, replacements)
            })
            .collect();
        Ok(Self::from_parts(
            raw.vocabulary,
            raw.labels.unwrap_or_default(),
            retired,
            raw.descriptions.unwrap_or_default(),
        ))
    }

    fn from_parts(
        vocabulary_version: u32,
        labels: Vec<String>,
        retired: BTreeMap<String, Vec<String>>,
        descriptions: BTreeMap<String, String>,
    ) -> Self {
        // `labels.map(&:to_s).uniq.sort` — a BTreeSet gives both at once.
        let labels: Vec<String> = labels.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
        let known = build_known(&labels);
        let roots: Vec<String> = known
            .iter()
            .filter(|candidate| label::parent(candidate).is_none())
            .cloned()
            .collect();
        // `text.to_s.gsub(/\s+/, " ").strip` (`registry.rb:86`) — a folded YAML
        // scalar arrives with its line breaks already joined, so this only
        // collapses runs and trims the ends.
        let descriptions = descriptions
            .into_iter()
            .map(|(root, text)| (root, text.split_whitespace().collect::<Vec<_>>().join(" ")))
            .collect();
        Self { vocabulary_version, labels, known, roots, retired, descriptions }
    }

    /// The vocabulary version. Bumps only on a rename or a removal, never on a
    /// leaf addition.
    #[must_use]
    pub fn vocabulary_version(&self) -> u32 {
        self.vocabulary_version
    }

    /// Every DECLARED label, sorted. Implied ancestors (`email`, because
    /// `email.send` is declared) are recognised by [`Self::known`] but are not
    /// rows of the vocabulary and are not listed here.
    #[must_use]
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// The roots of the vocabulary — the outermost segments an extension would
    /// treat as already owned. Eleven at the `v0.3.8` pin (`failure` joined as
    /// a DECLARED root at `v0.3.5`, ADR-103 WD16), four of them implied.
    #[must_use]
    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    /// Whether the vocabulary recognises `label`: an exact row, **or an
    /// ancestor of one**. A bound may name an interior node the data file never
    /// spells out on its own line.
    #[must_use]
    pub fn known(&self, label: &str) -> bool {
        self.known.contains(label)
    }

    /// The replacement labels for a retired spelling, or `None` when the
    /// spelling was never retired. A rename or a removal bumps the vocabulary
    /// version and records the old spelling here so a snapshot written by an
    /// older Rigor still reads.
    #[must_use]
    pub fn retired(&self, label: &str) -> Option<&[String]> {
        self.retired.get(label).map(Vec::as_slice)
    }

    /// The retired spelling `label` is, or sits under, as
    /// `(spelling, replacements)`; `None` when neither it nor an ancestor was
    /// retired (`registry.rb:147`). `io.fs.s3` answers
    /// `("io.fs", ["io.files"])` (ADR-103 WD21).
    #[must_use]
    pub fn retirement_of(&self, label: &str) -> Option<(&str, &[String])> {
        if !label::valid(label) {
            return None;
        }
        let mut candidates: Vec<&str> = vec![label];
        candidates.extend(label::ancestors(label).into_iter().rev());
        for candidate in candidates {
            if let Some((spelling, replacements)) = self.retired.get_key_value(candidate) {
                return Some((spelling.as_str(), replacements.as_slice()));
            }
        }
        None
    }

    /// The vocabulary one run works in: the shipped registry plus whatever
    /// `effects.labels:` opened (`registry.rb:99`). A label at or under a
    /// retired spelling is left out here, one label at a time, so it un-names
    /// nothing else; a failure degrades to the shipped vocabulary rather than
    /// taking the run down.
    #[must_use]
    pub fn for_configuration(&self, labels: &[String]) -> Self {
        let added: Vec<String> = labels
            .iter()
            .filter(|label| self.retirement_of(label).is_none())
            .cloned()
            .collect();
        if added.is_empty() {
            return self.clone();
        }
        self.with(&added, None).unwrap_or_else(|_| self.clone())
    }

    /// A new registry carrying `labels` on top of this one (`registry.rb:156`).
    ///
    /// `owner` is the identity opening a root: a plugin id, or a framework
    /// root it owns. `None` is the project, which may open any root. Every
    /// added label must be well-formed, not retired, and either descend from a
    /// root this registry already knows or open a root equal to `owner`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidLabel`] or [`Error::Ownership`].
    pub fn with(&self, labels: &[String], owner: Option<&str>) -> Result<Self, Error> {
        for label in labels {
            if !label::valid(label) {
                return Err(Error::InvalidLabel {
                    context: "effects.labels".to_string(),
                    label: label.clone(),
                });
            }
            self.check_ownership(label, owner)?;
        }
        let mut all = self.labels.clone();
        all.extend(labels.iter().cloned());
        Ok(Self::from_parts(
            self.vocabulary_version,
            all,
            self.retired.clone(),
            self.descriptions.clone(),
        ))
    }

    fn check_ownership(&self, label: &str, owner: Option<&str>) -> Result<(), Error> {
        self.check_not_retired(label, owner)?;
        let Some(root) = label::root(label) else {
            return Err(Error::InvalidLabel {
                context: "effects.labels".to_string(),
                label: label.to_string(),
            });
        };
        if self.roots.iter().any(|existing| existing == root) {
            return Ok(());
        }
        if owner.is_none() || owner == Some(root) {
            return Ok(());
        }
        Err(Error::Ownership {
            message: format!(
                "{:?} may not open the effect-label root {:?} (from {:?}); a non-project \
                 extender opens only the root it owns",
                owner.unwrap_or(""), root, label
            ),
        })
    }

    /// ADR-103 WD21 — a retired spelling stays reserved: a label at or under
    /// one would revive a spelling the vocabulary moved.
    fn check_not_retired(&self, label: &str, owner: Option<&str>) -> Result<(), Error> {
        let Some((node, replacement)) = self.retirement_of(label) else {
            return Ok(());
        };
        let hint = if replacement.is_empty() {
            "it names nothing now".to_string()
        } else {
            format!("write under {} instead", replacement.join(" or "))
        };
        Err(Error::Ownership {
            message: format!(
                "{} may not open {:?}: {:?} is a retired effect-label spelling ({hint})",
                owner.unwrap_or("the project"),
                label,
                node
            ),
        })
    }

    /// The data file's `descriptions:` — one whitespace-normalised line per
    /// root (`registry.rb:103`, `attr_reader :descriptions`). A root nothing
    /// describes (a plugin's, a project's) has no entry; the shipped file
    /// describes all eleven roots at `v0.3.8`.
    #[must_use]
    pub fn descriptions(&self) -> &BTreeMap<String, String> {
        &self.descriptions
    }

    /// The nearest recognised label to a misspelling, within
    /// [`SUGGESTION_DISTANCE_CAP`] edits, or `None` when nothing is close
    /// enough. A recognised label suggests nothing — ask [`Self::known`] first.
    #[must_use]
    pub fn suggest(&self, label: &str) -> Option<&str> {
        if !label::valid(label) || self.known(label) {
            return None;
        }
        let mut best = None;
        let mut best_distance = SUGGESTION_DISTANCE_CAP + 1;
        // `@known.each` upstream — the implied ancestors are candidates too.
        for candidate in &self.known {
            let distance = levenshtein(label, candidate, best_distance);
            if distance < best_distance {
                best = Some(candidate.as_str());
                best_distance = distance;
            }
        }
        best
    }
}

/// Declared rows UNION every ancestor of a declared row (`registry.rb:161`).
fn build_known(labels: &[String]) -> BTreeSet<String> {
    let mut known: BTreeSet<String> = labels.iter().cloned().collect();
    for declared in labels {
        for ancestor in label::ancestors(declared) {
            known.insert(ancestor.to_string());
        }
    }
    known
}

/// Bounded Levenshtein (`registry.rb:174`). Answers `cap + 1` — "further than
/// the cap" — as soon as the length difference or a whole row of the matrix
/// rules the candidate out, so scanning the vocabulary stays cheap.
fn levenshtein(from: &str, to: &str, cap: usize) -> usize {
    let beyond = cap + 1;
    let from: Vec<char> = from.chars().collect();
    let to: Vec<char> = to.chars().collect();
    if from.len().abs_diff(to.len()) > cap {
        return beyond;
    }
    let mut previous: Vec<usize> = (0..=to.len()).collect();
    for (row, char) in from.iter().enumerate() {
        let mut current = Vec::with_capacity(to.len() + 1);
        current.push(row + 1);
        for (column, other) in to.iter().enumerate() {
            let cost = usize::from(char != other);
            let value = (current[column] + 1)
                .min(previous[column + 1] + 1)
                .min(previous[column] + cost);
            current.push(value);
        }
        if current.iter().copied().min().unwrap_or(beyond) > cap {
            return beyond;
        }
        previous = current;
    }
    let last = previous[to.len()];
    if last > cap { beyond } else { last }
}

#[cfg(test)]
mod tests {
    use crate::registry;

    #[test]
    fn known_admits_a_declared_row() {
        assert!(registry().known("reads-global"));
        assert!(registry().labels().iter().any(|l| l == "reads-global"));
        assert!(registry().known("writes-this"));
        assert!(registry().known("writes-this.memo"));
    }

    /// THE trap this slice exists to pin. `email`, `job` and `cache` are roots
    /// that no row spells; they are recognised only because `email.send` /
    /// `job.enqueue` / `cache.read` declare descendants. A port validating
    /// against the declared rows alone REJECTS a bound naming an implied root.
    #[test]
    fn known_admits_the_implied_roots() {
        for implied in ["email", "job", "cache"] {
            assert!(registry().known(implied), "{implied:?} must be a recognised bound");
            assert!(
                !registry().labels().iter().any(|l| l == implied),
                "{implied:?} must NOT be a declared row — it is implied only"
            );
        }
        assert_eq!(
            registry().roots(),
            [
                "cache", "email", "exit", "failure", "ffi", "io", "job", "nondeterministic",
                "reads-global", "sleep", "telemetry", "writes-args", "writes-global", "writes-this"
            ]
        );
    }

    #[test]
    fn known_rejects_a_plausible_label_nobody_registered() {
        assert!(!registry().known("io.smtp"));
        assert!(!registry().known("rails.activejob.enqueue"));
        // A retired vocabulary-1 spelling is no longer known.
        assert!(!registry().known("mutate.self"));
        // Not a label at all.
        assert!(!registry().known("IO"));
    }

    #[test]
    fn suggest_offers_a_registered_spelling_for_a_near_miss() {
        assert_eq!(registry().suggest("nondeterministic.tim"), Some("nondeterministic.time"));
        assert_eq!(registry().suggest("io.files.writ"), Some("io.files.write"));
    }

    #[test]
    fn suggest_declines_for_a_recognised_or_distant_spelling() {
        assert_eq!(registry().suggest("io.files.write"), None);
        assert_eq!(registry().suggest("completely.unrelated.spelling"), None);
        assert_eq!(registry().suggest("NOT A LABEL"), None);
    }

    #[test]
    fn descriptions_are_read_and_whitespace_normalised() {
        let descriptions = registry().descriptions();
        assert_eq!(descriptions.len(), 14, "one line per root at v0.5.1");
        for root in registry().roots() {
            assert!(descriptions.contains_key(root), "{root:?} has no description");
        }
        // `failure`'s text is a two-line plain scalar in the data file; the
        // reference collapses it to single spaces and so does the port.
        let failure = &descriptions["failure"];
        assert!(failure.starts_with("registered so a policy written for Steins"), "{failure:?}");
        assert!(!failure.contains("  ") && !failure.contains('\n'), "{failure:?}");
        assert_eq!(descriptions["exit"], "can end the process");
    }

    #[test]
    fn retired_at_vocabulary_two() {
        assert_eq!(registry().vocabulary_version(), 2);
        for declared in registry().labels() {
            assert_eq!(registry().retired(declared), None, "{declared:?}");
        }
        assert_eq!(registry().retired("mutate.self"), Some(["writes-this".to_string()].as_slice()));
        assert_eq!(
            registry().retired("nondet.time"),
            Some(["nondeterministic.time".to_string()].as_slice())
        );
        assert_eq!(
            registry().retired("io.signal"),
            Some(["io.process.signal".to_string()].as_slice())
        );
        assert_eq!(
            registry().retired("global"),
            Some(["reads-global".to_string(), "writes-global".to_string()].as_slice())
        );
        assert_eq!(registry().retired("mutate.local"), Some([].as_slice()));
        assert_eq!(registry().retired("io.sql"), None);
    }

    #[test]
    fn retirement_of_walks_ancestors_innermost_first() {
        assert_eq!(
            registry().retirement_of("io.fs.s3"),
            Some(("io.fs", ["io.files".to_string()].as_slice()))
        );
        assert_eq!(
            registry().retirement_of("mutate.self.memo"),
            Some(("mutate.self.memo", ["writes-this.memo".to_string()].as_slice()))
        );
        assert_eq!(
            registry().retirement_of("mutate.cache"),
            Some((
                "mutate",
                ["writes-this".to_string(), "writes-args".to_string(), "writes-global".to_string()]
                    .as_slice()
            ))
        );
        assert_eq!(registry().retirement_of("writes-this"), None);
    }

    #[test]
    fn a_retired_scalar_and_a_retired_list_both_read() {
        let source = "vocabulary: 2\nlabels: [io.network]\nretired:\n  io.sql: io.db\n  io.old: [io.db.read, io.db.write]\n";
        let parsed = super::Registry::from_yaml_str(source).expect("parses");

        assert_eq!(parsed.retired("io.sql"), Some(["io.db".to_string()].as_slice()));
        assert_eq!(
            parsed.retired("io.old"),
            Some(["io.db.read".to_string(), "io.db.write".to_string()].as_slice())
        );
        assert_eq!(parsed.retired("io.network"), None);
    }

    #[test]
    fn for_configuration_leaves_a_label_under_a_retired_spelling_out_and_keeps_the_rest() {
        let extended = registry().for_configuration(&[
            "billing.charge".to_string(),
            "mutate.cache".to_string(),
        ]);
        assert!(extended.known("billing.charge"));
        assert!(!extended.known("mutate.cache"));
        assert_eq!(
            extended.retirement_of("mutate.cache"),
            Some((
                "mutate",
                ["writes-this".to_string(), "writes-args".to_string(), "writes-global".to_string()]
                    .as_slice()
            ))
        );
        // The shipped vocabulary is untouched.
        assert!(!registry().known("billing.charge"));
    }

    #[test]
    fn a_retired_root_stays_reserved() {
        let error = registry().with(&["mutate.foo".to_string()], None).expect_err("refuses");
        assert!(matches!(error, crate::Error::Ownership { .. }), "{error}");
        assert!(error.to_string().contains("mutate"), "{error}");
        let error = registry().with(&["io.fs.s3".to_string()], None).expect_err("refuses");
        assert!(error.to_string().contains("io.files"), "{error}");
        // A non-project owner may not open a root it does not own.
        let error = registry().with(&["billing.charge".to_string()], Some("rails"))
            .expect_err("refuses");
        assert!(error.to_string().contains("billing"), "{error}");
        // …and the project (owner None) may.
        assert!(registry().with(&["billing.charge".to_string()], None).is_ok());
    }

    #[test]
    fn an_unknown_key_is_refused() {
        // Deliberately STRICTER than upstream's tolerant loader: this tree is a
        // pin surface, and a key upstream ADDS must be a loud failure here
        // rather than a silently ignored one.
        let error = super::Registry::from_yaml_str("vocabulary: 1\nlabels: []\nnovel: 3\n");

        assert!(error.is_err(), "an unknown key must not load silently");
    }
}
