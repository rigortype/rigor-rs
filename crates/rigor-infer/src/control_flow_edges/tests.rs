use std::collections::BTreeMap;

use rigor_parse::ast::RefineOnlyKind;
use rigor_parse::{lower, parse_bounded, Node};

use super::*;

fn committed_edges() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/v051/control_flow_edges.rb"
    ))
    .expect("committed v0.5.1 control_flow_edges.rb copy")
}

#[derive(Debug, PartialEq)]
struct ParsedEdges {
    kinds: Vec<String>,
    node_edges: BTreeMap<String, Vec<String>>,
    straight: Vec<String>,
    unevaluated: Vec<String>,
}

fn symbol_list_after(src: &str, marker: &str) -> Vec<String> {
    let start = src
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker:?}"))
        + marker.len();
    let rest = &src[start..];
    let end = rest.find(']').unwrap_or_else(|| panic!("missing ] after {marker:?}"));
    rest[..end].split_whitespace().map(str::to_string).collect()
}

fn parse_control_flow_edges(src: &str) -> ParsedEdges {
    let kinds = symbol_list_after(src, "KINDS = %i[");
    let straight = symbol_list_after(src, "STRAIGHT_NODES = %i[");
    let unevaluated = symbol_list_after(src, "UNEVALUATED_NODES = %i[");

    let start = src.find("NODE_EDGES = {").expect("NODE_EDGES = {") + "NODE_EDGES = {".len();
    let rest = &src[start..];
    let mut node_edges = BTreeMap::new();
    let mut pos = 0usize;
    let skip_trivia = |src: &str, mut pos: usize| -> usize {
        loop {
            let tail = &src[pos..];
            let trimmed = tail.trim_start();
            pos = src.len() - trimmed.len();
            if src[pos..].starts_with('#') {
                match src[pos..].find('\n') {
                    Some(nl) => pos += nl + 1,
                    None => pos = src.len(),
                }
            } else {
                return pos;
            }
        }
    };
    loop {
        pos = skip_trivia(rest, pos);
        if rest[pos..].starts_with('}') {
            break;
        }
        if rest[pos..].starts_with(',') {
            pos += 1;
            continue;
        }
        let tail = &rest[pos..];
        let name_end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .expect("class name");
        let name = tail[..name_end].to_string();
        pos += name_end;
        pos = skip_trivia(rest, pos);
        assert!(
            rest[pos..].starts_with(':'),
            "expected ':' after {name} at {:?}",
            &rest[pos..pos.min(rest.len() - pos).min(40)]
        );
        pos += 1;
        pos = skip_trivia(rest, pos);
        assert!(
            rest[pos..].starts_with("%i["),
            "expected %i[ after {name}: at {:?}",
            &rest[pos..(pos + 40).min(rest.len())]
        );
        pos += 3;
        let end = rest[pos..].find(']').expect("closing ]");
        let edges = rest[pos..pos + end]
            .split_whitespace()
            .map(str::to_string)
            .collect();
        pos += end + 1;
        node_edges.insert(name, edges);
    }

    ParsedEdges {
        kinds,
        node_edges,
        straight,
        unevaluated,
    }
}

fn edge_kind_from(sym: &str) -> EdgeKind {
    match sym {
        "raise" => EdgeKind::Raise,
        "back" => EdgeKind::Back,
        "exit" => EdgeKind::Exit,
        "arm" => EdgeKind::Arm,
        "join" => EdgeKind::Join,
        "jump" => EdgeKind::Jump,
        "deferred" => EdgeKind::Deferred,
        "frame" => EdgeKind::Frame,
        other => panic!("unknown edge kind {other:?}"),
    }
}

fn upstream_edges(parsed: &ParsedEdges, class: &str) -> Vec<EdgeKind> {
    parsed
        .node_edges
        .get(class)
        .map(|edges| edges.iter().map(|sym| edge_kind_from(sym)).collect())
        .unwrap_or_default()
}

fn find_node(src: &str, pred: impl Fn(&Node) -> bool) -> Node {
    let parsed = parse_bounded(src.as_bytes()).expect("test source is within the nesting bound");
    let ast = lower(&parsed);
    ast.iter()
        .find_map(|(_, node)| pred(node).then(|| node.clone()))
        .unwrap_or_else(|| panic!("no matching node in {src:?}"))
}

fn union_kinds(lists: &[Vec<EdgeKind>]) -> Vec<EdgeKind> {
    KINDS
        .iter()
        .copied()
        .filter(|kind| lists.iter().any(|list| list.contains(kind)))
        .collect()
}

#[test]
fn committed_v051_edges_copy_matches_upstream_contract() {
    let parsed = parse_control_flow_edges(&committed_edges());
    assert_eq!(
        parsed.kinds,
        ["raise", "back", "exit", "arm", "join", "jump", "deferred", "frame"]
    );
    assert_eq!(parsed.unevaluated, ["DefinedNode"]);
    assert!(parsed.straight.contains(&"YieldNode".to_string()));
    assert_eq!(parsed.node_edges.len(), 49);
    for (name, edges) in &parsed.node_edges {
        assert!(!edges.is_empty(), "{name} owns no edge");
        for edge in edges {
            assert!(
                parsed.kinds.contains(edge),
                "{name} names unknown edge {edge}"
            );
        }
    }
    // Upstream's own load-bearing pin list.
    let expected: [(&str, &[&str]); 21] = [
        ("RetryNode", &["back"]),
        ("RedoNode", &["back"]),
        ("WhileNode", &["back", "exit"]),
        ("UntilNode", &["back", "exit"]),
        ("ForNode", &["back", "exit"]),
        ("BlockNode", &["back", "exit", "deferred"]),
        ("RescueNode", &["raise"]),
        ("RescueModifierNode", &["raise", "join"]),
        ("EnsureNode", &["raise"]),
        ("BreakNode", &["jump"]),
        ("NextNode", &["jump"]),
        ("ReturnNode", &["jump"]),
        ("CallOrWriteNode", &["join"]),
        ("CallAndWriteNode", &["join"]),
        ("CallOperatorWriteNode", &["join"]),
        ("IndexOrWriteNode", &["join"]),
        ("IndexAndWriteNode", &["join"]),
        ("OptionalParameterNode", &["join"]),
        ("OptionalKeywordParameterNode", &["join"]),
        ("CaseNode", &["arm", "join"]),
        ("CaseMatchNode", &["arm", "join"]),
    ];
    for (class, edges) in expected {
        assert_eq!(
            parsed.node_edges.get(class).map(|v| v.iter().map(String::as_str).collect::<Vec<_>>()),
            Some(edges.to_vec()),
            "{class}"
        );
    }
}

#[test]
fn port_node_table_matches_the_committed_copy_rows() {
    let parsed = parse_control_flow_edges(&committed_edges());

    let exact: Vec<(&str, Node)> = vec![
        (
            "ProgramNode",
            find_node("1\n", |node| matches!(node, Node::Program { .. })),
        ),
        (
            "DefNode",
            find_node("def f\n  1\nend\n", |node| {
                matches!(node, Node::Definition { is_singleton_class: false, .. })
            }),
        ),
        (
            "SingletonClassNode",
            find_node("class << self\n  1\nend\n", |node| {
                matches!(node, Node::Definition { is_singleton_class: true, .. })
            }),
        ),
        (
            "ClassNode",
            find_node("class C\nend\n", |node| matches!(node, Node::ClassDef { .. })),
        ),
        (
            "ModuleNode",
            find_node("module M\nend\n", |node| matches!(node, Node::ModuleDef { .. })),
        ),
        (
            "LambdaNode",
            find_node("-> { 1 }\n", |node| matches!(node, Node::Lambda { .. })),
        ),
        (
            "CallNode",
            find_node("foo\n", |node| matches!(node, Node::Call { .. })),
        ),
        (
            "AndNode",
            find_node("x && y\n", |node| {
                matches!(node, Node::Logical { is_and: true, .. })
            }),
        ),
        (
            "OrNode",
            find_node("x || y\n", |node| {
                matches!(node, Node::Logical { is_and: false, .. })
            }),
        ),
        (
            "IfNode",
            find_node("if x\n  1\nend\n", |node| {
                matches!(node, Node::If { is_unless: false, .. })
            }),
        ),
        (
            "UnlessNode",
            find_node("unless x\n  1\nend\n", |node| {
                matches!(node, Node::If { is_unless: true, .. })
            }),
        ),
        (
            "CaseNode",
            find_node("case x\nwhen 1 then 2\nend\n", |node| {
                matches!(node, Node::Case { .. })
            }),
        ),
        (
            "CaseMatchNode",
            find_node("case x\nin Integer then 2\nend\n", |node| {
                matches!(node, Node::Case { .. })
            }),
        ),
        (
            "WhenNode",
            find_node("case x\nwhen 1 then 2\nend\n", |node| {
                matches!(node, Node::When { .. })
            }),
        ),
        (
            "WhileNode",
            find_node("while x\n  1\nend\n", |node| matches!(node, Node::Loop { .. })),
        ),
        (
            "UntilNode",
            find_node("until x\n  1\nend\n", |node| matches!(node, Node::Loop { .. })),
        ),
        (
            "ForNode",
            find_node("for a in xs\n  1\nend\n", |node| {
                matches!(node, Node::Loop { .. })
            }),
        ),
        (
            "BreakNode",
            find_node("[1].each { break }\n", |node| {
                matches!(node, Node::Other { jump: Some(JumpKind::Break), .. })
            }),
        ),
        (
            "NextNode",
            find_node("[1].each { next }\n", |node| {
                matches!(node, Node::Other { jump: Some(JumpKind::Next), .. })
            }),
        ),
        (
            "ReturnNode",
            find_node("def f\n  return 1\nend\n", |node| {
                matches!(node, Node::Return { .. })
            }),
        ),
        (
            "CallOrWriteNode",
            find_node("o.a ||= 1\n", |node| {
                matches!(node, Node::AttrWrite { .. })
            }),
        ),
        (
            "CallAndWriteNode",
            find_node("o.a &&= 1\n", |node| {
                matches!(node, Node::AttrWrite { .. })
            }),
        ),
        (
            "CallOperatorWriteNode",
            find_node("o.a += 1\n", |node| {
                matches!(node, Node::AttrWrite { .. })
            }),
        ),
        (
            "IndexOrWriteNode",
            find_node("h[:k] ||= 1\n", |node| {
                matches!(node, Node::IndexWrite { compound: Compound::Or, .. })
            }),
        ),
        (
            "IndexAndWriteNode",
            find_node("h[:k] &&= 1\n", |node| {
                matches!(node, Node::IndexWrite { compound: Compound::And, .. })
            }),
        ),
        (
            "LocalVariableOrWriteNode",
            find_node("x ||= 1\n", |node| {
                matches!(node, Node::LocalVariableOpWrite { op: OpWriteKind::Or, .. })
            }),
        ),
        (
            "LocalVariableAndWriteNode",
            find_node("x &&= 1\n", |node| {
                matches!(node, Node::LocalVariableOpWrite { op: OpWriteKind::And, .. })
            }),
        ),
    ];
    for (class, node) in &exact {
        let expected = upstream_edges(&parsed, class);
        assert_eq!(edges(node), expected.as_slice(), "{class}");
    }

    // Straight rows in the payload-exact split.
    for (class, node) in [
        (
            "IndexOperatorWriteNode",
            find_node("h[:k] += 1\n", |node| {
                matches!(node, Node::IndexWrite { compound: Compound::Op(_), .. })
            }),
        ),
        (
            "LocalVariableOperatorWriteNode",
            find_node("x += 1\n", |node| {
                matches!(node, Node::LocalVariableOpWrite { op: OpWriteKind::Operator(_), .. })
            }),
        ),
        (
            "MultiWriteNode",
            find_node("a, b = 1, 2\n", |node| matches!(node, Node::MultiWrite { .. })),
        ),
    ] {
        assert!(
            upstream_edges(&parsed, class).is_empty(),
            "{class} is straight upstream"
        );
        assert_eq!(edges(&node), STRAIGHT, "{class}");
    }

    // BeginRescue collapses BeginNode (join) + RescueNode (raise) + EnsureNode
    // (raise), plus the straight reused carriers; fail-closed union join ∪ raise.
    let begin = find_node("begin\n  1\nrescue\n  2\nensure\n  3\nend\n", |node| {
        matches!(node, Node::BeginRescue { .. })
    });
    let expected_begin = union_kinds(&[
        upstream_edges(&parsed, "BeginNode"),
        upstream_edges(&parsed, "RescueNode"),
        upstream_edges(&parsed, "EnsureNode"),
    ]);
    assert_eq!(edges(&begin), expected_begin.as_slice());
    assert_eq!(edges(&begin), &[EdgeKind::Raise, EdgeKind::Join]);

    // RescueModifierNode (raise join) lowers to the Recovered carrier when it
    // has recoverable children (and to a bare `Other { jump: None }` when it
    // does not); both take the documented fail-closed union.
    let rescue_modifier = find_node("x = foo rescue bar\n", |node| {
        matches!(node, Node::Statements { kind: StatementsKind::Recovered, .. })
    });
    assert_eq!(edges(&rescue_modifier), COLLAPSED_UNION);
    let literal_rescue_modifier = find_node("x = 1 rescue 2\n", |node| {
        matches!(node, Node::Other { jump: None, .. })
    });
    assert_eq!(edges(&literal_rescue_modifier), COLLAPSED_UNION);
    for kind in upstream_edges(&parsed, "RescueModifierNode") {
        assert!(edges(&rescue_modifier).contains(&kind));
        assert!(edges(&literal_rescue_modifier).contains(&kind));
    }

    // UnmodeledWrite: MatchPredicateNode is the one collapsed member that owns
    // an edge (join); the row takes the union.
    let match_predicate = find_node("x in Integer\n", |node| {
        matches!(node, Node::UnmodeledWrite { .. })
    });
    assert_eq!(upstream_edges(&parsed, "MatchPredicateNode"), vec![EdgeKind::Join]);
    assert_eq!(edges(&match_predicate), &[EdgeKind::Join]);

    // The jump carriers key on their payload.
    let valued_next = find_node("[1].each { next 1 }\n", |node| {
        matches!(node, Node::Statements { kind: StatementsKind::Jump(JumpKind::Next), .. })
    });
    assert_eq!(edges(&valued_next), &[EdgeKind::Jump]);
    let valued_break = find_node("[1].each { break 1 }\n", |node| {
        matches!(node, Node::Statements { kind: StatementsKind::Jump(JumpKind::Break), .. })
    });
    assert_eq!(edges(&valued_break), &[EdgeKind::Jump]);
    let redo = find_node("[1].each { redo }\n", |node| {
        matches!(node, Node::Statements { kind: StatementsKind::Jump(JumpKind::Redo), .. })
    });
    assert_eq!(edges(&redo), &[EdgeKind::Back]);
    let retry = find_node("begin\nrescue\n  retry\nend\n", |node| {
        matches!(node, Node::Statements { kind: StatementsKind::Jump(JumpKind::Retry), .. })
    });
    assert_eq!(edges(&retry), &[EdgeKind::Back]);

    // The inert carrier collapses DefinedNode (unevaluated), PostExecutionNode
    // (deferred) and PreExecutionNode (frame): union deferred ∪ frame.
    let inert = find_node("defined?(x)\n", |node| {
        matches!(node, Node::Statements { kind: StatementsKind::Inert, .. })
    });
    assert_eq!(edges(&inert), &[EdgeKind::Deferred, EdgeKind::Frame]);

    // RefineOnly is the DefinedNode operand carrier: unevaluated.
    let refine_only = Node::RefineOnly {
        kind: RefineOnlyKind::Other,
        span: (0, 0),
    };
    assert_eq!(edges(&refine_only), UNEVALUATED);
    assert_eq!(parsed.unevaluated, ["DefinedNode"]);

    // Other { jump: None } takes the same fail-closed union as Recovered.
    let other_none = Node::Other { span: (0, 0), jump: None };
    assert_eq!(edges(&other_none), COLLAPSED_UNION);
    for class in ["RescueModifierNode", "PostExecutionNode", "PreExecutionNode", "BreakNode"] {
        for kind in upstream_edges(&parsed, class) {
            assert!(edges(&other_none).contains(&kind), "{class} {kind:?}");
        }
    }
}

#[test]
fn load_bearing_barrier_rows_are_exact() {
    let frame_only = [
        find_node("1\n", |node| matches!(node, Node::Program { .. })),
        find_node("def f\n  1\nend\n", |node| {
            matches!(node, Node::Definition { is_singleton_class: false, .. })
        }),
        find_node("class << self\n  1\nend\n", |node| {
            matches!(node, Node::Definition { is_singleton_class: true, .. })
        }),
        find_node("class C\nend\n", |node| matches!(node, Node::ClassDef { .. })),
        find_node("module M\nend\n", |node| matches!(node, Node::ModuleDef { .. })),
    ];
    for node in &frame_only {
        assert_eq!(edges(node), &[EdgeKind::Frame]);
    }
    let lambda = find_node("-> { 1 }\n", |node| matches!(node, Node::Lambda { .. }));
    assert_eq!(edges(&lambda), &[EdgeKind::Deferred]);

    // The collapsed carriers never land in the frame-only / deferred-only
    // barrier sets.
    assert_ne!(edges(&Node::Other { span: (0, 0), jump: None }), &[EdgeKind::Frame]);
    assert_ne!(edges(&Node::Other { span: (0, 0), jump: None }), &[EdgeKind::Deferred]);
    assert_ne!(
        edges(&Node::Statements { body: Vec::new(), span: (0, 0), kind: StatementsKind::Recovered }),
        &[EdgeKind::Frame]
    );
    assert_ne!(
        edges(&Node::BeginRescue {
            body: Vec::new(),
            main_body: Vec::new(),
            ensure_body: Vec::new(),
            has_else: false,
            clauses: Vec::new(),
            span: (0, 0),
        }),
        &[EdgeKind::Frame]
    );
}

#[test]
fn control_flow_edges_committed_copy_matches_the_submodule_when_present() {
    let reference = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../reference/rigor");
    let path = reference.join("lib/rigor/inference/control_flow_edges.rb");
    if !path.is_file() {
        eprintln!(
            "skipping control-flow-edges submodule check: {} absent — the \
             v0.4.9 pin predates the file; the v0.5.1 pin bump arms it",
            path.display()
        );
        return;
    }
    let committed = committed_edges();
    let pinned = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
    assert_eq!(
        parse_control_flow_edges(&committed),
        parse_control_flow_edges(&pinned),
        "committed control_flow_edges.rb copy desynced from the pinned reference"
    );
}
