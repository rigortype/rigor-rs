//! The constant resolver K1 stages for K4–K9 (epic #1180).
//!
//! A port of `Reflection.resolve_constant_type` (`reflection.rb:158`) and
//! `Reflection`'s segment-wise path walk (`reflection/constant_path.rb:37`),
//! reduced to the one question K1 can answer without the type system: **which
//! qualified constant name does Ruby read for this spelling?** K4/K7 map that
//! name to a type; K9 adds the `WRITTEN_CANDIDATE` stop's replacement.
//!
//! The ladder is the reference's, in order:
//!
//! 1. A rooted read (`::Foo`) asks the top level alone.
//! 2. A body with a RECORDED EMPTY nesting is definitively top level
//!    (`toplevel_first_constant_type`, `reflection.rb:284`): the top level
//!    first, then the caller-derived rungs unchanged.
//! 3. Otherwise `lexical_constant_type` (`reflection.rb:182`): the recorded
//!    `Module.nesting` innermost first, the enclosing class's ancestors, the
//!    segment-wise path walk, and the bare name.
//!
//! A `Nesting::Lost` chain declines instead of peeling: the reference records
//! nothing for a def below a header that renders no name, and the slice's
//! contract is that a lost chain stays lost rather than inventing a name Ruby
//! never had (#1521 item 3).
//!
//! Nothing production reads this type yet. The oracle trait is the seam the
//! later slices implement over `SourceIndex` and RBS; K1 ships a `MapOracle`
//! for tests only.

use crate::const_resolver::nesting::Nesting;

/// What a source knows about one candidate constant name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OracleAnswer {
    /// Some source types the constant (a class, a value, an RBS constant).
    Known,
    /// The project WRITES the name but no source types it — the reference's
    /// `WRITTEN_CANDIDATE` (`reflection.rb:174`, #1290). The candidate replaces
    /// what a lower rung answers and nothing else; mapping the stop to a type
    /// is K9.
    Written,
}

/// The seam over "does the project / RBS know this name", the reference's
/// `constant_type_at` (`reflection.rb:326`), `namespace_known?`
/// (`reflection/constant_path.rb:160`) and `ancestor_constant_scopes`
/// (`reflection/constant_ancestors.rb:58`).
pub trait ConstantOracle {
    /// `constant_type_at(candidate)`: the answer for one fully-qualified name.
    fn constant(&self, candidate: &str) -> Option<OracleAnswer>;

    /// `namespace_known?(name)`: whether `name` can own further segments — an
    /// RBS/registry class or module, or a namespace the project declares.
    fn namespace_known(&self, name: &str) -> bool;

    /// The project ancestors `class_name` inherits constants from, in Ruby's
    /// ancestor order and EXCLUDING `class_name` itself (`ancestor_constant_
    /// scopes`). `None` means the ancestry is unknown, which keeps the rung
    /// from guessing.
    fn ancestors(&self, class_name: &str) -> Option<Vec<String>> {
        let _ = class_name;
        None
    }

    /// Whether an RBS-only ancestor's own ancestry may own the name — the
    /// reference's `mixin_ancestry_stop?` (#1698). The default never stops;
    /// K7 wires this over the RBS mixin graph.
    fn external_ancestry_may_own(&self, ancestor: &str) -> bool {
        let _ = ancestor;
        false
    }
}

/// Where a read resolves, at the name level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// A source knows this qualified name.
    Known(String),
    /// The project writes it but no source types it (the reference's
    /// `WRITTEN_CANDIDATE`). K9 maps it to `Dynamic[top]` where a lower rung
    /// would otherwise answer.
    Written(String),
    /// The reference's `MIXIN_ANCESTRY_STOP` (`reflection.rb:206`): an
    /// RBS-only mixin's ancestry may own the name, so a lower rung's answer is
    /// replaced. K7/K9 resolve it; K1 only reports it.
    Stopped,
}

/// One resolver query: the spelling, its root marker, the body's recorded
/// nesting, and the enclosing class path from `self_type`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query<'a> {
    /// The LENIENT rendered name (`Source::ConstantPath.qualified_name`):
    /// `"Foo"`, `"Foo::Bar"`, and `"Bar"` for `expr::Bar` / `self::Bar`.
    pub spelling: &'a str,
    /// Written with a leading `::` (`reflection.rb:167` asks the top level
    /// alone).
    pub rooted: bool,
    /// The body's recorded `Module.nesting`, three-valued (`Nesting`).
    pub nesting: &'a Nesting,
    /// `enclosing_class_path(scope)` (`reflection.rb:363`) — the qualified
    /// class the read is written in, or `None` at the top level.
    pub enclosing: Option<&'a str>,
    /// `caller_derived`: whether the caller-derived rungs (the enclosing
    /// class's ancestors) may answer. The reference's top-level ladder passes
    /// `false` for the path head (`reflection.rb:287`).
    pub caller_derived: bool,
}

impl<'a> Query<'a> {
    /// A query for a read in a body whose nesting and enclosing class are
    /// known, with the caller-derived rungs enabled (the ordinary ladder).
    pub fn new(
        spelling: &'a str,
        rooted: bool,
        nesting: &'a Nesting,
        enclosing: Option<&'a str>,
    ) -> Self {
        Query {
            spelling,
            rooted,
            nesting,
            enclosing,
            caller_derived: true,
        }
    }
}

/// The resolver type later consumers ask. Purely a function of its oracle.
pub struct ConstantResolver<'o, O: ConstantOracle> {
    oracle: &'o O,
}

impl<'o, O: ConstantOracle> ConstantResolver<'o, O> {
    /// Build a resolver over `oracle`.
    pub fn new(oracle: &'o O) -> Self {
        ConstantResolver { oracle }
    }

    /// `Reflection.resolve_constant_type` (`reflection.rb:158`), name level.
    /// `None` where the reference answers no constant.
    pub fn resolve(&self, query: &Query<'_>) -> Option<Resolution> {
        if query.spelling.is_empty() || query.spelling.split("::").any(str::is_empty) {
            return None;
        }
        if query.rooted {
            return self.constant_type_at(query.spelling);
        }
        self.lexical(query)
    }

    /// `lexical_constant_type` (`reflection.rb:182`).
    fn lexical(&self, query: &Query<'_>) -> Option<Resolution> {
        if query.nesting.is_recorded_toplevel() {
            return self.toplevel_first(query);
        }

        let chain = self.chain_for(query)?;
        if let Some(hit) = self.first_constant_hit(&chain, query.spelling) {
            return Some(hit);
        }

        let ancestor = self.ancestor_constant_type(query.spelling, query.enclosing);
        let stopped = matches!(ancestor, Some(Resolution::Stopped));
        if let Some(hit) = ancestor {
            if !stopped {
                return Some(hit);
            }
        }

        let below = self
            .constant_path_type(query.spelling, query, query.caller_derived)
            .or_else(|| self.constant_type_at(query.spelling));
        if stopped && below.is_some() {
            return Some(Resolution::Stopped);
        }
        below
    }

    /// `toplevel_first_constant_type` (`reflection.rb:284`): the top level
    /// first, then the caller-derived rungs, then the path walk.
    fn toplevel_first(&self, query: &Query<'_>) -> Option<Resolution> {
        self.constant_type_at(query.spelling)
            .or_else(|| self.caller_derived(query))
            .or_else(|| self.constant_path_type(query.spelling, query, query.caller_derived))
    }

    /// The peel and its ancestors — the reference's `caller_derived_constant_
    /// type` (`reflection.rb:294`).
    fn caller_derived(&self, query: &Query<'_>) -> Option<Resolution> {
        let prefix = query.enclosing.filter(|prefix| !prefix.is_empty())?;
        let hit = self
            .first_constant_hit(&peeled_nesting(prefix), query.spelling)
            .or_else(|| self.ancestor_constant_type(query.spelling, Some(prefix)));
        match hit {
            Some(Resolution::Stopped) => None,
            other => other,
        }
    }

    /// `first_constant_hit` (`reflection.rb:224`): the first
    /// `<entry>::<name>` a source knows, in nesting order.
    fn first_constant_hit(&self, entries: &[String], name: &str) -> Option<Resolution> {
        entries
            .iter()
            .find_map(|entry| self.constant_type_at(&format!("{entry}::{name}")))
    }

    /// `ancestor_constant_type` (`reflection.rb:241`): the enclosing class's
    /// project ancestors, first hit wins; an external ancestor whose RBS
    /// ancestry may own the name reports the stop instead.
    fn ancestor_constant_type(&self, name: &str, prefix: Option<&str>) -> Option<Resolution> {
        let prefix = prefix.filter(|prefix| !prefix.is_empty())?;
        let ancestors = self.oracle.ancestors(prefix)?;
        for entry in ancestors {
            let external = !self.oracle.namespace_known(&entry);
            if external && self.oracle.external_ancestry_may_own(&entry) {
                return Some(Resolution::Stopped);
            }
            if let Some(hit) = self.constant_type_at(&format!("{entry}::{name}")) {
                return Some(hit);
            }
        }
        None
    }

    /// `constant_type_at` (`reflection.rb:326`), name level.
    fn constant_type_at(&self, candidate: &str) -> Option<Resolution> {
        self.oracle.constant(candidate).map(|answer| match answer {
            OracleAnswer::Known => Resolution::Known(candidate.to_string()),
            OracleAnswer::Written => Resolution::Written(candidate.to_string()),
        })
    }

    /// `constant_path_type` (`reflection/constant_path.rb:68`): walk the path
    /// segment by segment, then look the qualified name up like any other
    /// candidate.
    fn constant_path_type(
        &self,
        name: &str,
        query: &Query<'_>,
        caller_derived: bool,
    ) -> Option<Resolution> {
        let qualified = self.walk_constant_path(name, query, caller_derived)?;
        self.constant_type_at(&qualified)
    }

    /// `walk_constant_path` (`reflection/constant_path.rb:44`).
    fn walk_constant_path(
        &self,
        name: &str,
        query: &Query<'_>,
        caller_derived: bool,
    ) -> Option<String> {
        let segments: Vec<&str> = name.split("::").collect();
        if segments.len() < 2 {
            return None;
        }
        let mut owner = self.path_head_owner(segments[0], query, caller_derived);
        let last = segments.len() - 1;
        for (index, segment) in segments.iter().enumerate().skip(1) {
            let current = owner?;
            owner = self.constant_in_namespace(&current, segment, index == last);
        }
        owner
    }

    /// `path_head_owner` (`reflection/constant_path.rb:78`).
    fn path_head_owner(
        &self,
        head: &str,
        query: &Query<'_>,
        caller_derived: bool,
    ) -> Option<String> {
        let chain = self.chain_for(query)?;
        if let Some(hit) = self.first_namespace_hit(&chain, head) {
            return Some(hit);
        }
        if caller_derived {
            if let Some(prefix) = query.enclosing.filter(|prefix| !prefix.is_empty()) {
                if let Some(ancestors) = self.oracle.ancestors(prefix) {
                    if let Some(hit) = self.first_namespace_hit(&ancestors, head) {
                        return Some(hit);
                    }
                }
            }
        }
        self.oracle.namespace_known(head).then(|| head.to_string())
    }

    /// `first_namespace_hit` (`reflection/constant_path.rb:96`).
    fn first_namespace_hit(&self, entries: &[String], name: &str) -> Option<String> {
        entries.iter().find_map(|entry| {
            let candidate = format!("{entry}::{name}");
            self.oracle.namespace_known(&candidate).then_some(candidate)
        })
    }

    /// `constant_in_namespace` (`reflection/constant_path.rb:108`): the
    /// segment inside `owner`, then through `owner`'s ancestors. A last
    /// segment needs a constant a source knows; an intermediate one only a
    /// namespace.
    fn constant_in_namespace(&self, owner: &str, segment: &str, last: bool) -> Option<String> {
        let candidate = format!("{owner}::{segment}");
        let known = |candidate: &str| {
            if last {
                self.constant_type_at(candidate).is_some()
            } else {
                self.oracle.namespace_known(candidate)
            }
        };
        if known(&candidate) {
            return Some(candidate);
        }
        let ancestors = self.oracle.ancestors(owner)?;
        ancestors.iter().find_map(|ancestor| {
            let inherited = format!("{ancestor}::{segment}");
            known(&inherited).then_some(inherited)
        })
    }

    /// `lexical_nesting_chain` (`reflection.rb:395`): the recorded chain wins;
    /// an absent one peels the enclosing class; a lost one declines.
    fn chain_for(&self, query: &Query<'_>) -> Option<Vec<String>> {
        match query.nesting {
            Nesting::Recorded(chain) => Some(chain.clone()),
            Nesting::Lost => None,
            Nesting::Absent => Some(
                query
                    .enclosing
                    .filter(|prefix| !prefix.is_empty())
                    .map(peeled_nesting)
                    .unwrap_or_default(),
            ),
        }
    }
}

/// `peeled_nesting` (`reflection.rb:408`): `"Admin::Users::Show"` becomes
/// `["Admin::Users::Show", "Admin::Users", "Admin"]`.
pub fn peeled_nesting(base: &str) -> Vec<String> {
    let parts: Vec<&str> = base.split("::").filter(|part| !part.is_empty()).collect();
    (0..parts.len())
        .map(|i| parts[..=i].join("::"))
        .rev()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    #[derive(Default)]
    struct MapOracle {
        known: BTreeSet<String>,
        written: BTreeSet<String>,
        namespaces: BTreeSet<String>,
        ancestors: BTreeMap<String, Vec<String>>,
        external_may_own: BTreeSet<String>,
    }

    impl MapOracle {
        fn with(mut self, known: &[&str], namespaces: &[&str]) -> Self {
            self.known.extend(known.iter().map(|s| s.to_string()));
            self.namespaces
                .extend(namespaces.iter().map(|s| s.to_string()));
            self
        }

        fn ancestor(mut self, class: &str, entries: &[&str]) -> Self {
            self.ancestors.insert(
                class.to_string(),
                entries.iter().map(|s| s.to_string()).collect(),
            );
            self
        }
    }

    impl ConstantOracle for MapOracle {
        fn constant(&self, candidate: &str) -> Option<OracleAnswer> {
            if self.known.contains(candidate) {
                Some(OracleAnswer::Known)
            } else if self.written.contains(candidate) {
                Some(OracleAnswer::Written)
            } else {
                None
            }
        }

        fn namespace_known(&self, name: &str) -> bool {
            self.namespaces.contains(name) || self.known.contains(name)
        }

        fn ancestors(&self, class_name: &str) -> Option<Vec<String>> {
            self.ancestors.get(class_name).cloned()
        }

        fn external_ancestry_may_own(&self, ancestor: &str) -> bool {
            self.external_may_own.contains(ancestor)
        }
    }

    fn recorded(chain: &[&str]) -> Nesting {
        Nesting::Recorded(chain.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn rooted_read_asks_the_top_level_alone() {
        let oracle =
            MapOracle::default().with(&["Widget", "Inner::Widget"], &["Inner", "Inner::Widget"]);
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&["Inner"]);
        let rooted = Query::new("Widget", true, &nesting, Some("Inner"));
        assert_eq!(
            resolver.resolve(&rooted),
            Some(Resolution::Known("Widget".to_string()))
        );
    }

    #[test]
    fn lexical_rungs_are_innermost_first() {
        let oracle = MapOracle::default().with(
            &["Outer::Inner::K", "Outer::K", "K"],
            &["Outer", "Outer::Inner"],
        );
        let resolver = ConstantResolver::new(&oracle);
        // Compact `class Outer::Inner` records ["Outer::Inner", "Outer"].
        let nesting = recorded(&["Outer::Inner", "Outer"]);
        let query = Query::new("K", false, &nesting, Some("Outer::Inner"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("Outer::Inner::K".to_string()))
        );
    }

    #[test]
    fn recorded_toplevel_tries_the_top_level_first() {
        let oracle = MapOracle::default().with(&["K", "Admin::K"], &["Admin"]);
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&[]);
        // The enclosing class still offers a caller-derived answer, but the
        // recorded top-level body reads the top-level `K` first (#716).
        let query = Query::new("K", false, &nesting, Some("Admin"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("K".to_string()))
        );
    }

    #[test]
    fn recorded_toplevel_still_answers_a_caller_only_name_below() {
        let oracle = MapOracle::default().with(&["Admin::K"], &["Admin"]);
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&[]);
        let query = Query::new("K", false, &nesting, Some("Admin"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("Admin::K".to_string()))
        );
    }

    #[test]
    fn absent_nesting_peels_but_lost_nesting_declines() {
        let oracle = MapOracle::default().with(&["Outer::K"], &["Outer"]);
        let resolver = ConstantResolver::new(&oracle);
        let absent = Nesting::Absent;
        let query = Query::new("K", false, &absent, Some("Outer"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("Outer::K".to_string()))
        );

        let lost = Nesting::Lost;
        let query = Query::new("K", false, &lost, Some("Outer"));
        assert_eq!(resolver.resolve(&query), None);
    }

    #[test]
    fn ancestor_rung_answers_before_the_path_walk() {
        // `class Sub < Base; KEY` where `Base::KEY` exists: Ruby reads the
        // ancestor, and step 3's top-level `KEY` must not win (#354).
        let oracle = MapOracle::default()
            .with(&["Base::KEY", "KEY"], &["Base"])
            .ancestor("Sub", &["Base"]);
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&["Sub"]);
        let query = Query::new("KEY", false, &nesting, Some("Sub"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("Base::KEY".to_string()))
        );
    }

    #[test]
    fn path_walk_resolves_a_head_and_tail_with_different_owners() {
        // `A::B` inside `Guard` with `Guard::A < Guard::Base` is
        // `Guard::Base::B`, not the top-level `A::B` (#656).
        let oracle = MapOracle::default()
            .with(
                &["Guard::A::B", "A::B"],
                &["Guard", "Guard::A", "Guard::Base"],
            )
            .ancestor("Guard::A", &["Guard::Base"])
            .ancestor("Guard", &[]);
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&["Guard"]);
        let query = Query::new("A::B", false, &nesting, Some("Guard"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("Guard::A::B".to_string()))
        );
    }

    #[test]
    fn written_candidate_stops_a_lower_rung() {
        let mut oracle = MapOracle::default().with(&["Admin::LIMIT"], &["Admin"]);
        oracle.written.insert("LIMIT".to_string());
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&["Admin"]);
        // `Admin::LIMIT` is typed, so the written top-level `LIMIT` is never
        // reached; without the typed candidate the written one would stop.
        let query = Query::new("LIMIT", false, &nesting, Some("Admin"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Known("Admin::LIMIT".to_string()))
        );

        let oracle = MapOracle::default().with(&["Admin::OTHER"], &["Admin"]);
        let mut oracle = oracle;
        oracle.known.remove("Admin::OTHER");
        oracle.written.insert("OTHER".to_string());
        let resolver = ConstantResolver::new(&oracle);
        let query = Query::new("OTHER", false, &nesting, Some("Admin"));
        assert_eq!(
            resolver.resolve(&query),
            Some(Resolution::Written("OTHER".to_string()))
        );
    }

    #[test]
    fn external_ancestry_stop_replaces_a_lower_answer() {
        let mut oracle = MapOracle::default()
            .with(&["KEY"], &[])
            .ancestor("Sub", &["AcLib"]);
        oracle.external_may_own.insert("AcLib".to_string());
        let resolver = ConstantResolver::new(&oracle);
        let nesting = recorded(&["Sub"]);
        let query = Query::new("KEY", false, &nesting, Some("Sub"));
        assert_eq!(resolver.resolve(&query), Some(Resolution::Stopped));
    }

    #[test]
    fn peel_splits_a_qualified_name_innermost_first() {
        assert_eq!(
            peeled_nesting("Admin::Users::Show"),
            vec!["Admin::Users::Show", "Admin::Users", "Admin"]
        );
        assert_eq!(peeled_nesting("Admin"), vec!["Admin"]);
        assert!(peeled_nesting("").is_empty());
    }
}
