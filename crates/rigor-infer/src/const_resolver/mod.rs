//! The constant-path resolver and declaration-nesting table — slice K1 of
//! epic #1180 (cluster `const`).
//!
//! * [`nesting`] ports the reference's declaration-time nesting tables:
//!   `discovered_header_nestings` (class → ancestor spelling → cref, plus the
//!   unkeyed union) and the body `Module.nesting` three-valued chain.
//! * [`resolver`] ports `Reflection.resolve_constant_type` and the
//!   segment-wise path walk at the NAME level — which qualified constant Ruby
//!   reads — behind a namespace-oracle trait.
//!
//! The source index reads the header-nesting buckets for override ancestor
//! resolution. K3 migrated the five hand-rolled constant-path copies onto
//! `rigor_parse`'s `constant_path` module. K4 switched the method/ancestry
//! census writers. K5 (#1185) is the first production consumer of the
//! resolver: ConstantRead (C1 / C5 / qualified literal / typed-write consult)
//! behind `LEXICAL_CONST_READ_SWITCH`. K7 switches the ancestor rung; K9
//! adds the `WRITTEN_CANDIDATE` stop's replacement.

pub mod nesting;
pub mod resolver;

pub use nesting::{DeclarationSite, HeaderBucket, HeaderNestings, Nesting, NestingEntries};
pub use resolver::{
    ConstantOracle, ConstantResolver, OracleAnswer, Query, Resolution, peeled_nesting,
};

#[cfg(test)]
mod disagreement_tests {
    use std::collections::BTreeSet;

    use rigor_parse::{Node, lower, parse};

    use super::nesting::{HeaderNestings, Nesting};
    use super::resolver::{
        ConstantOracle, ConstantResolver, OracleAnswer, Query, Resolution, peeled_nesting,
    };

    /// The legacy `use_prefix` peel (`source_index/resolution_chain.rs`
    /// `resolve_constant_scope`): the flattened enclosing name split into the
    /// chain the NESTED spelling would have produced, then the first known
    /// `<entry>::<name>`, then the bare name.
    fn legacy_answer(
        oracle: &TestOracle,
        enclosing: Option<&str>,
        spelling: &str,
    ) -> Option<String> {
        let chain = enclosing
            .filter(|prefix| !prefix.is_empty())
            .map(peeled_nesting)
            .unwrap_or_default();
        chain
            .iter()
            .find(|entry| oracle.constant(&format!("{entry}::{spelling}")).is_some())
            .map(|entry| format!("{entry}::{spelling}"))
            .or_else(|| oracle.constant(spelling).map(|_| spelling.to_string()))
    }

    struct TestOracle {
        classes: BTreeSet<&'static str>,
        constants: BTreeSet<&'static str>,
    }

    impl TestOracle {
        fn new(classes: &[&'static str], constants: &[&'static str]) -> Self {
            TestOracle {
                classes: classes.iter().copied().collect(),
                constants: constants.iter().copied().collect(),
            }
        }
    }

    impl ConstantOracle for TestOracle {
        fn constant(&self, candidate: &str) -> Option<OracleAnswer> {
            (self.classes.contains(candidate) || self.constants.contains(candidate))
                .then_some(OracleAnswer::Known)
        }

        fn namespace_known(&self, name: &str) -> bool {
            self.classes.contains(name)
        }
    }

    fn resolved_name(resolution: Option<Resolution>) -> Option<String> {
        match resolution {
            Some(Resolution::Known(name) | Resolution::Written(name)) => Some(name),
            Some(Resolution::Stopped) | None => None,
        }
    }

    type Row = (String, Option<String>, Option<String>, Option<String>);

    /// Collect one row per constant read in `src`: `(spelling, enclosing,
    /// resolver answer, legacy peel answer)`.
    fn rows(src: &'static str, oracle: &TestOracle) -> Vec<Row> {
        let result = parse(src.as_bytes());
        let ast = lower(&result);
        let table = HeaderNestings::build(&ast);
        let resolver = ConstantResolver::new(oracle);
        let mut out = Vec::new();
        collect(&ast, ast.root(), &table, &resolver, oracle, &mut out);
        out
    }

    fn collect(
        ast: &rigor_parse::LoweredAst,
        id: rigor_parse::NodeId,
        table: &HeaderNestings,
        resolver: &ConstantResolver<'_, TestOracle>,
        oracle: &TestOracle,
        out: &mut Vec<Row>,
    ) {
        if let Node::ConstantRead {
            name, rooted, span, ..
        } = ast.get(id)
        {
            let site = table.innermost_site(ast.file_key(), *span);
            let nesting = site
                .map(|site| site.body.clone())
                .unwrap_or(Nesting::Absent);
            let enclosing = site.map(|site| site.name.as_str());
            let query = Query::new(name, *rooted, &nesting, enclosing);
            let resolver_answer = resolved_name(resolver.resolve(&query));
            let legacy = legacy_answer(oracle, enclosing, name);
            out.push((
                name.to_string(),
                enclosing.map(str::to_string),
                resolver_answer,
                legacy,
            ));
        }
        let mut children = Vec::new();
        crate::flow_writes::node_child_ids(ast.get(id), &mut children);
        for child in children {
            collect(ast, child, table, resolver, oracle, out);
        }
    }

    #[test]
    fn compact_header_disagrees_with_the_legacy_peel() {
        // `class Compact::Inner` inside `module Outer` records the ONE-entry
        // push `[Outer::Compact::Inner, Outer]`. The legacy peel of the
        // flattened name instead walks `Outer::Compact`, so it reads
        // `Outer::Compact::M` where Ruby (and the resolver) reads `Outer::M`.
        let src = r#"
module Outer
  module Compact
    M = 1
  end
  M = 2
  class Compact::Inner
    def read = M
  end
end
"#;
        let oracle = TestOracle::new(
            &["Outer", "Outer::Compact", "Outer::Compact::Inner"],
            &["Outer::Compact::M", "Outer::M"],
        );
        let rows = rows(src, &oracle);
        let read = rows
            .iter()
            .find(|(spelling, ..)| spelling == "M")
            .expect("the read `M`");
        assert_eq!(read.2.as_deref(), Some("Outer::M"));
        assert_eq!(read.3.as_deref(), Some("Outer::Compact::M"));
        assert_ne!(read.2, read.3);
    }

    #[test]
    fn nested_headers_agree_with_the_legacy_peel() {
        // The nested spelling records `[Outer2::Compact2::Inner2,
        // Outer2::Compact2, Outer2]`, which the peel reproduces exactly.
        let src = r#"
module Outer2
  module Compact2
    M = 1
    class Inner2
      def read = M
    end
  end
  M = 2
end
"#;
        let oracle = TestOracle::new(
            &["Outer2", "Outer2::Compact2", "Outer2::Compact2::Inner2"],
            &["Outer2::Compact2::M", "Outer2::M"],
        );
        let rows = rows(src, &oracle);
        let read = rows
            .iter()
            .find(|(spelling, ..)| spelling == "M")
            .expect("the read `M`");
        assert_eq!(read.2.as_deref(), Some("Outer2::Compact2::M"));
        assert_eq!(read.2, read.3);
    }

    #[test]
    fn rooted_header_disagrees_where_the_peel_loses_the_enclosing_rung() {
        // `class ::Rooted::Leaf` inside `module Scope` records
        // `[Rooted::Leaf, Scope]`: the class's own name resets but `Scope`
        // stays a rung. The peel of the flattened declaration name is just
        // `["Rooted::Leaf"]`, so it cannot see `Scope` at all.
        let src = r#"
module Rooted
  M = 1
end
module Scope
  M = 2
  class ::Rooted::Leaf
    def read = M
  end
end
"#;
        let oracle = TestOracle::new(
            &["Rooted", "Rooted::Leaf", "Scope"],
            &["Rooted::M", "Scope::M"],
        );
        let rows = rows(src, &oracle);
        let read = rows
            .iter()
            .find(|(spelling, ..)| spelling == "M")
            .expect("the read `M`");
        // The true chain is [Rooted::Leaf, Scope], so `Scope::M` answers.
        assert_eq!(read.2.as_deref(), Some("Scope::M"));
        // The peel invents the `Rooted` rung and loses `Scope` entirely.
        assert_eq!(read.3.as_deref(), Some("Rooted::M"));
        assert_ne!(read.2, read.3);
    }
}

#[cfg(test)]
mod corpus_disagreement {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use rigor_parse::{LoweredAst, Node, NodeId, lower, parse};

    use super::nesting::{HeaderNestings, Nesting};
    use super::resolver::{
        ConstantOracle, ConstantResolver, OracleAnswer, Query, Resolution, peeled_nesting,
    };

    struct CorpusOracle {
        named: BTreeSet<String>,
        namespaces: BTreeSet<String>,
    }

    impl ConstantOracle for CorpusOracle {
        fn constant(&self, candidate: &str) -> Option<OracleAnswer> {
            self.named
                .contains(candidate)
                .then_some(OracleAnswer::Known)
        }

        fn namespace_known(&self, name: &str) -> bool {
            self.namespaces.contains(name)
        }
    }

    fn corpus_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("harness")
            .join("corpus")
    }

    fn walk_children(ast: &LoweredAst, id: NodeId, f: &mut impl FnMut(&Node)) {
        f(ast.get(id));
        let mut children = Vec::new();
        crate::flow_writes::node_child_ids(ast.get(id), &mut children);
        for child in children {
            walk_children(ast, child, f);
        }
    }

    /// The names a corpus file declares: its table's full class names, and
    /// every bare constant write qualified by the innermost declaration.
    fn facts(
        ast: &LoweredAst,
        table: &HeaderNestings,
        named: &mut BTreeSet<String>,
        namespaces: &mut BTreeSet<String>,
    ) {
        for site in table.sites() {
            named.insert(site.name.clone());
            namespaces.insert(site.name.clone());
        }
        walk_children(ast, ast.root(), &mut |node| {
            if let Node::ConstantWrite { name, span, .. } = node {
                named.insert(name.clone());
                if let Some(site) = table.innermost_site(ast.file_key(), *span) {
                    named.insert(format!("{}::{name}", site.name));
                }
            }
        });
    }

    fn compare(
        ast: &LoweredAst,
        table: &HeaderNestings,
        oracle: &CorpusOracle,
        rows: &mut Vec<(String, Option<String>, Option<String>)>,
    ) {
        let resolver = ConstantResolver::new(oracle);
        walk_children(ast, ast.root(), &mut |node| {
            let Node::ConstantRead {
                name, rooted, span, ..
            } = node
            else {
                return;
            };
            let site = table.innermost_site(ast.file_key(), *span);
            let nesting = site
                .map(|site| site.body.clone())
                .unwrap_or(Nesting::Absent);
            let enclosing = site.map(|site| site.name.as_str());
            let resolved = match resolver.resolve(&Query::new(name, *rooted, &nesting, enclosing)) {
                Some(Resolution::Known(name) | Resolution::Written(name)) => Some(name),
                Some(Resolution::Stopped) | None => None,
            };
            let chain = enclosing
                .filter(|prefix| !prefix.is_empty())
                .map(peeled_nesting)
                .unwrap_or_default();
            let legacy = chain
                .iter()
                .find(|entry| oracle.constant(&format!("{entry}::{name}")).is_some())
                .map(|entry| format!("{entry}::{name}"))
                .or_else(|| oracle.constant(name).map(|_| name.to_string()));
            if resolved != legacy {
                rows.push((name.to_string(), resolved, legacy));
            }
        });
    }

    /// The real-corpus disagreement table, run by hand (`cargo test -p
    /// rigor-infer corpus_disagreement -- --ignored --nocapture`). It is the
    /// evidence K4/K5 start from; the curated inline rows above pin the shape.
    #[test]
    #[ignore = "evidence run over harness/corpus; not a gate"]
    fn corpus_disagreement_table() {
        let dir = corpus_dir();
        let mut files: Vec<(LoweredAst, HeaderNestings)> = Vec::new();
        let mut named = BTreeSet::new();
        let mut namespaces = BTreeSet::new();
        for entry in std::fs::read_dir(&dir).expect("harness/corpus") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rb") {
                continue;
            }
            let src = std::fs::read(&path).expect("read");
            let result = parse(&src);
            let ast = lower(&result);
            let table = HeaderNestings::build(&ast);
            facts(&ast, &table, &mut named, &mut namespaces);
            files.push((ast, table));
        }
        let oracle = CorpusOracle { named, namespaces };
        let mut rows = Vec::new();
        for (ast, table) in &files {
            compare(ast, table, &oracle, &mut rows);
        }
        eprintln!(
            "corpus files: {}; disagreement rows: {}",
            files.len(),
            rows.len()
        );
        for (spelling, resolved, legacy) in rows.iter().take(40) {
            eprintln!("  {spelling}: resolver={resolved:?} legacy={legacy:?}");
        }
        assert!(files.len() > 100, "corpus should be present");
    }
}
