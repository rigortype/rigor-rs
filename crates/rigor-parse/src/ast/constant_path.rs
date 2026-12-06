//! The one port of `Rigor::Source::ConstantPath`
//! (`reference/rigor/lib/rigor/source/constant_path.rb`).
//!
//! The reference flattens a Prism constant-reference node to its
//! source-qualified `"A::B::C"` string and answers the two declaration-site
//! questions over the SAME walk: the prefix a `class` / `module` header
//! contributes to the body it opens (`declaration_prefix`) and Ruby's
//! `Module.nesting` inside that body (`pushed_nesting`). The port grew five
//! hand-rolled copies of pieces of this (rigor-rs#622); K3 migrates them
//! here, and K1 installs the module with no callers so the move is provably
//! behaviour-neutral.
//!
//! Two nil policies for the one edge case that distinguishes the callers — a
//! constant path rooted in a *dynamic* base (`expr::Bar`, where the left side
//! is a runtime expression rather than a constant):
//!
//! * [`qualified_name`] / [`render`] are LENIENT. They drop the dynamic
//!   segment and render the trailing constant names (`expr::Bar` => `"Bar"`).
//!   The scope indexer and statement evaluator feed only genuine class/module
//!   path nodes and want a best-effort name.
//! * [`qualified_name_or_nil`] is STRICT. A dynamic base anywhere in the
//!   chain yields `None`, so a caller that statically names constants can
//!   treat the path as opaque rather than guessing.
//!
//! A leading `::` (`::Foo`) renders as `"Foo"` under both policies: the
//! discovered-constant tables are keyed by un-rooted names, so a rendered
//! `"::Foo"` would miss every one of them. The root marker is carried OUT OF
//! BAND by [`rooted`], which a caller performing Ruby's lexical constant
//! lookup MUST consult — `::Foo` names the top-level `Foo` and never a
//! lexically nearer shadow (#614).
//!
//! A `class` / `module` HEADER is a constant path too. [`declaration_prefix`]
//! RESETS the enclosing prefix for a rooted header; [`pushed_nesting`] pushes
//! the header's name UNQUALIFIED over the enclosing entries for a rooted
//! header but keeps them beneath it, because Ruby's `Module.nesting` inside
//! `class ::Rooted::Bar` written in `module Outer` is `[Rooted::Bar, Outer]`.
//! ONE entry is pushed per declaration keyword, so a compact `class A::B`
//! contributes the single `"A::B"` where `module A; class B` contributes two
//! (`["A::B", "A"]`).

use crate::ruby_prism::Node as PrismNode;

use super::{ConstPathChain, constant_string};

/// The lenient dispatch over a constant-reference node: a bare
/// `ConstantReadNode` is its own name, a `ConstantPathNode` is
/// [`render`]'s dotted name, and any other node (a dynamic base, `self`,
/// a non-constant header on a parse error) yields `None`.
///
/// The reference's `qualified_name` is total over Prism's constant nodes and
/// answers `nil` only for a non-constant node; this is the same contract.
pub fn qualified_name(node: &PrismNode<'_>) -> Option<String> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(constant_string(read.name().as_slice()));
    }
    render(node)
}

/// The lenient render of a `ConstantPathNode`: a dynamic base contributes
/// nothing and the trailing constant names are joined left to right
/// (`expr::Bar` => `"Bar"`, `A::B` => `"A::B"`, `::Foo` => `"Foo"`).
///
/// `None` for a node that is not a constant path. The reference's `render`
/// is only ever called on a path node and never answers nil there; the Rust
/// signature keeps the non-path case explicit.
pub fn render(node: &PrismNode<'_>) -> Option<String> {
    ConstPathChain::collect(node).map(|chain| chain.lenient())
}

/// The strict dispatch: a dynamic base anywhere in the path yields `None`
/// rather than a best-effort trailing name. A rooted chain renders its
/// un-rooted join (`::Foo::Bar` => `"Foo::Bar"`); rootedness travels beside
/// the name through [`rooted`].
pub fn qualified_name_or_nil(node: &PrismNode<'_>) -> Option<String> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(constant_string(read.name().as_slice()));
    }
    ConstPathChain::collect(node)?.strict()
}

/// `true` when the path is written with a leading `::` (`::Foo`,
/// `::Foo::Bar`). A bare `ConstantReadNode` is never rooted; a dynamic base
/// (`expr::Bar`) is not a root either.
pub fn rooted(node: &PrismNode<'_>) -> bool {
    ConstPathChain::collect(node).is_some_and(|chain| chain.rooted())
}

/// `true` when the path's leftmost base is `self` (`self::X`, `self::X::Y`).
///
/// Not one of the five functions the slice's mapping table names, but the
/// `self::` header arm of [`pushed_nesting`] needs it and K3's copies already
/// hand-roll it, so the one owner exposes it rather than leaving the next
/// copy to grow.
pub fn self_anchored(node: &PrismNode<'_>) -> bool {
    ConstPathChain::collect(node).is_some_and(|chain| chain.self_anchored())
}

/// A lowered-AST constant path, for callers that no longer hold the Prism
/// node ([`crate::LoweredAst`](crate::ast::LoweredAst)'s `Node::ConstantRead`,
/// `ClassDef` and `ModuleDef` carry exactly these four facts).
///
/// The name is the LENIENT render, so `self::X` and `expr::X` hold `"X"`;
/// `rooted`, `self_anchored` and `dynamic_base` carry the information the
/// rendered string cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoweredConstantPath<'a> {
    /// The lenient dotted name (`"Foo"`, `"Foo::Bar"`, `"Bar"`).
    pub name: &'a str,
    /// Written with a leading `::`.
    pub rooted: bool,
    /// The leftmost base is `self`.
    pub self_anchored: bool,
    /// No constant base: a dynamic receiver (`expr::Bar`) or `self::Bar`.
    pub dynamic_base: bool,
}

impl<'a> LoweredConstantPath<'a> {
    /// The lenient name, or `None` when the lowered path is unnameable
    /// (a parse-error header or an empty render).
    pub fn qualified_name(self) -> Option<&'a str> {
        (!self.name.is_empty()).then_some(self.name)
    }

    /// The strict twin: `None` on a dynamic base or an empty render.
    pub fn qualified_name_or_nil(self) -> Option<&'a str> {
        (!self.name.is_empty() && !self.dynamic_base).then_some(self.name)
    }
}

/// [`declaration_prefix`] over a [`LoweredConstantPath`].
pub fn declaration_prefix_of(
    outer: &[String],
    path: LoweredConstantPath<'_>,
) -> Option<Vec<String>> {
    let name = path.qualified_name()?;
    Some(if path.rooted {
        vec![name.to_string()]
    } else {
        let mut out = outer.to_vec();
        out.push(name.to_string());
        out
    })
}

/// [`pushed_nesting`] over a [`LoweredConstantPath`].
pub fn pushed_nesting_of(
    nesting: Option<&[String]>,
    path: LoweredConstantPath<'_>,
) -> Option<Vec<String>> {
    let nesting = nesting?;
    let name = path.qualified_name()?;
    let mut out = Vec::with_capacity(nesting.len() + 1);
    let outer = if path.rooted { None } else { nesting.first() };
    match outer {
        Some(outer) => out.push(format!("{outer}::{name}")),
        None => out.push(name.to_string()),
    }
    out.extend_from_slice(nesting);
    Some(out)
}

/// The qualified prefix a `class` / `module` header contributes to the body
/// it opens, given the prefix of the body the header is WRITTEN in.
///
/// `class Bar` inside `module Outer` is `Outer::Bar`; the compact
/// `class Outer::Bar` written at the top level is the same name through one
/// keyword. A ROOTED header RESETS the prefix: `class ::Rooted::Bar` names
/// `Rooted::Bar` wherever it is written, so the enclosing prefix is DROPPED
/// rather than kept (upstream #708, #638).
///
/// `None` when the header names no constant — the same refusal
/// [`qualified_name`] makes, propagated so a caller keeps its own prefix
/// rather than qualifying under a name it could not render.
pub fn declaration_prefix(outer: &[String], constant_path: &PrismNode<'_>) -> Option<Vec<String>> {
    declaration_prefix_of(
        outer,
        LoweredConstantPath {
            name: qualified_name(constant_path)?.as_str(),
            rooted: rooted(constant_path),
            self_anchored: self_anchored(constant_path),
            dynamic_base: qualified_name_or_nil(constant_path).is_none(),
        },
    )
}

/// Ruby's `Module.nesting` inside the body a `class` / `module` header opens,
/// given the nesting of the body the header is written in. ONE entry per
/// declaration keyword, qualified against the entry already on top.
///
/// A ROOTED header pushes its name UNQUALIFIED and leaves the enclosing
/// entries beneath it — the one place this differs from
/// [`declaration_prefix`]: Ruby's nesting inside `class ::Rooted::Bar`
/// written in `module Outer` is `[Rooted::Bar, Outer]`, so the class's own
/// name resets while `Outer` stays on the ladder as a live rung (#708).
///
/// The header is rendered by the LENIENT [`qualified_name`]: `class self::X`
/// inside `module Outer` renders `"X"` and records `["Outer::X", "Outer"]`,
/// which is Ruby's nesting there. `None` when the caller threads a nil chain
/// (its own "not recorded" state) or the header is unnameable.
pub fn pushed_nesting(
    nesting: Option<&[String]>,
    constant_path: &PrismNode<'_>,
) -> Option<Vec<String>> {
    let name = qualified_name(constant_path)?;
    pushed_nesting_of(
        nesting,
        LoweredConstantPath {
            name: name.as_str(),
            rooted: rooted(constant_path),
            self_anchored: self_anchored(constant_path),
            dynamic_base: qualified_name_or_nil(constant_path).is_none(),
        },
    )
}

#[cfg(test)]
mod tests {
    use crate::ruby_prism;

    use super::*;

    fn find_path<'src>(
        result: &'src ruby_prism::ParseResult<'src>,
        kind: &'src str,
    ) -> Vec<ruby_prism::Node<'src>> {
        use ruby_prism::Visit;
        struct Find<'a> {
            kind: &'a str,
            found: Vec<ruby_prism::Node<'a>>,
        }
        impl<'a> Visit<'a> for Find<'a> {
            fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'a>) {
                if self.kind == "read" {
                    self.found.push(node.as_node());
                }
            }
            fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'a>) {
                if self.kind == "path" {
                    self.found.push(node.as_node());
                }
            }
        }
        let mut find = Find {
            kind,
            found: Vec::new(),
        };
        find.visit(&result.node());
        find.found
    }

    fn parse(src: &str) -> ruby_prism::ParseResult<'_> {
        ruby_prism::parse(src.as_bytes())
    }

    #[test]
    fn lenient_strict_and_rooted_render_dynamic_and_self_bases() {
        let result = parse("A; A::B; ::C::D; expr::E; self::F\n");
        let reads = find_path(&result, "read");
        let paths = find_path(&result, "path");

        // `A` is the only ConstantReadNode; every later segment is a path.
        assert_eq!(qualified_name(&reads[0]).as_deref(), Some("A"));
        assert_eq!(qualified_name_or_nil(&reads[0]).as_deref(), Some("A"));
        assert!(!rooted(&reads[0]));
        assert!(!self_anchored(&reads[0]));

        // Prism nests constant paths; the Visit order is outermost first, so
        // the root `::C` node appears before `::C::D`.
        let names: Vec<Option<String>> = paths.iter().map(qualified_name).collect();
        assert!(names.iter().any(|n| n.as_deref() == Some("A::B")));
        assert!(names.iter().any(|n| n.as_deref() == Some("C::D")));
        assert!(names.iter().any(|n| n.as_deref() == Some("E")));
        assert!(names.iter().any(|n| n.as_deref() == Some("F")));

        let rooted_path = paths
            .iter()
            .find(|p| qualified_name(p).as_deref() == Some("C::D"))
            .unwrap();
        assert!(rooted(rooted_path));
        assert_eq!(qualified_name_or_nil(rooted_path).as_deref(), Some("C::D"));

        let dynamic_path = paths
            .iter()
            .find(|p| qualified_name(p).as_deref() == Some("E"))
            .unwrap();
        assert_eq!(qualified_name_or_nil(dynamic_path), None);
        assert!(!rooted(dynamic_path));

        let self_path = paths
            .iter()
            .find(|p| qualified_name(p).as_deref() == Some("F"))
            .unwrap();
        assert!(self_anchored(self_path));
        assert_eq!(qualified_name_or_nil(self_path), None);
        assert!(!rooted(self_path));
    }

    #[test]
    fn declaration_prefix_resets_on_rooted_header() {
        let outer = vec!["Outer".to_string()];
        let result = parse(
            "module Outer\n  class Bar; end\n  class Compact::Inner; end\n  class ::Rooted::Leaf; end\nend\n",
        );
        use ruby_prism::Visit;
        struct Headers<'a>(Vec<(String, ruby_prism::Node<'a>)>);
        impl<'a> Visit<'a> for Headers<'a> {
            fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'a>) {
                self.0.push((
                    qualified_name(&node.constant_path()).unwrap(),
                    node.constant_path(),
                ));
                ruby_prism::visit_class_node(self, node);
            }
            fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'a>) {
                self.0.push((
                    qualified_name(&node.constant_path()).unwrap(),
                    node.constant_path(),
                ));
                ruby_prism::visit_module_node(self, node);
            }
        }
        let mut headers = Headers(Vec::new());
        headers.visit(&result.node());

        let prefix = |name: &str| {
            let path = &headers.0.iter().find(|(n, _)| n == name).expect("header").1;
            declaration_prefix(&outer, path).unwrap()
        };
        assert_eq!(prefix("Bar"), vec!["Outer", "Bar"]);
        // ONE element per keyword: the compact spelling is not split.
        assert_eq!(prefix("Compact::Inner"), vec!["Outer", "Compact::Inner"]);
        assert_eq!(prefix("Rooted::Leaf"), vec!["Rooted::Leaf"]);
    }

    #[test]
    fn pushed_nesting_pushes_one_entry_per_header_keyword() {
        // Every row's expected value is Ruby 4.0's `Module.nesting` for that
        // body, printed by the reference's own runtime:
        //
        //   module Outer
        //     class Compact::Inner; p Module.nesting; end       # [Outer::Compact::Inner, Outer]
        //     module Nested; class Leaf; p Module.nesting; end  # [Outer::Nested::Leaf, Outer::Nested, Outer]
        //     class ::Rooted::Leaf; p Module.nesting; end       # [Rooted::Leaf, Outer]
        //     class self::SelfThing; p Module.nesting; end      # [Outer::SelfThing, Outer]
        //   end
        //
        // `pushed_nesting` answers the nameable rows only. A `class << self`
        // body pushes no cref, and a header inside it opens an unnameable
        // `#<Class:...>::Name` rung, so that arm belongs to the declaration
        // walk (`HeaderNestings`), not this function.
        let result = parse(
            "module Outer\n  class Compact::Inner; end\n  module Nested; class Leaf; end; end\n  class ::Rooted::Leaf; end\n  class self::SelfThing; end\nend\n",
        );
        use ruby_prism::Visit;
        // The expected chain is threaded by hand from the source shape so the
        // test does not reimplement `pushed_nesting` in its extractor.
        let expected: Vec<(&str, Vec<&str>)> = vec![
            ("Compact::Inner", vec!["Outer::Compact::Inner", "Outer"]),
            ("Nested", vec!["Outer::Nested", "Outer"]),
            (
                "Leaf",
                vec!["Outer::Nested::Leaf", "Outer::Nested", "Outer"],
            ),
            ("Rooted::Leaf", vec!["Rooted::Leaf", "Outer"]),
            ("SelfThing", vec!["Outer::SelfThing", "Outer"]),
        ];

        let mut seen: Vec<String> = Vec::new();
        struct Collect<'a> {
            names: &'a [&'a str],
            seen: &'a mut Vec<String>,
        }
        impl<'a> Visit<'a> for Collect<'a> {
            fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'a>) {
                let name = qualified_name(&node.constant_path()).unwrap();
                if self.names.contains(&name.as_str()) {
                    self.seen.push(name);
                }
                ruby_prism::visit_class_node(self, node);
            }
            fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'a>) {
                let name = qualified_name(&node.constant_path()).unwrap();
                if self.names.contains(&name.as_str()) {
                    self.seen.push(name);
                }
                ruby_prism::visit_module_node(self, node);
            }
        }
        let names: Vec<&str> = expected.iter().map(|(n, _)| *n).collect();
        let mut collect = Collect {
            names: &names,
            seen: &mut seen,
        };
        collect.visit(&result.node());
        assert_eq!(seen.len(), expected.len());

        // Walk the expected chain by hand; this is the table the reference
        // records, one pushed entry per header keyword.
        let outer = vec!["Outer".to_string()];
        let nested = vec!["Outer::Nested".to_string(), "Outer".to_string()];
        assert_eq!(
            pushed_nesting(Some(&outer), &find_header(&result, "Compact::Inner")).unwrap(),
            vec!["Outer::Compact::Inner", "Outer"]
        );
        assert_eq!(
            pushed_nesting(Some(&outer), &find_header(&result, "Nested")).unwrap(),
            nested
        );
        assert_eq!(
            pushed_nesting(Some(&nested), &find_header(&result, "Leaf")).unwrap(),
            vec!["Outer::Nested::Leaf", "Outer::Nested", "Outer"]
        );
        assert_eq!(
            pushed_nesting(Some(&outer), &find_header(&result, "Rooted::Leaf")).unwrap(),
            vec!["Rooted::Leaf", "Outer"]
        );
        assert_eq!(
            pushed_nesting(Some(&outer), &find_header(&result, "SelfThing")).unwrap(),
            vec!["Outer::SelfThing", "Outer"]
        );
        assert_eq!(
            pushed_nesting(None, &find_header(&result, "SelfThing")),
            None
        );
    }

    fn find_header<'src>(
        result: &'src ruby_prism::ParseResult<'src>,
        wanted: &'src str,
    ) -> ruby_prism::Node<'src> {
        use ruby_prism::Visit;
        struct Find<'a> {
            wanted: &'a str,
            found: Option<ruby_prism::Node<'a>>,
        }
        impl<'a> Visit<'a> for Find<'a> {
            fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'a>) {
                if qualified_name(&node.constant_path()).as_deref() == Some(self.wanted) {
                    self.found = Some(node.constant_path());
                }
                ruby_prism::visit_class_node(self, node);
            }
            fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'a>) {
                if qualified_name(&node.constant_path()).as_deref() == Some(self.wanted) {
                    self.found = Some(node.constant_path());
                }
                ruby_prism::visit_module_node(self, node);
            }
        }
        let mut find = Find {
            wanted,
            found: None,
        };
        find.visit(&result.node());
        find.found.expect("header")
    }
}
