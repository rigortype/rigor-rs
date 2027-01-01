//! The memoizing writes in one instance-method body — a port of upstream's
//! `lib/rigor/effects/memo_shape.rb` (ADR-103 WD20).
//!
//! A write to the receiver's own instance variable that only ever fills it
//! once is labelled `writes-this.memo` instead of `writes-this`, and every
//! envelope tolerates that label. Three spellings count:
//!
//! - `@x ||= expr`;
//! - `@x = expr unless @x` and `@x = expr unless defined?(@x)`, modifier or
//!   block form, where the `unless` body is that one write;
//! - `return @x if @x` (or `if defined?(@x)`) as a statement, and a later
//!   `@x = expr` in the same statement list.
//!
//! Narrow on purpose: an ivar counts only when **every** write to it in the
//! body is one of these. A second, unguarded write (`@x = nil` in a reset
//! path, `@x += 1`, a multiple assignment) means the method does change the
//! object's state, and all its writes to that ivar stay `writes-this`. Writes
//! inside a nested `def` belong to that method and are not looked at.

use std::collections::{HashMap, HashSet};

use rigor_parse::ruby_prism::{
    CallNode, DefinedNode, IfNode, Node, ReturnNode, StatementsNode, UnlessNode, Visit,
};

/// The memoizing write nodes of one body, identified by source span.
#[derive(Debug, Default)]
pub(super) struct MemoShape {
    writes: HashSet<(usize, usize)>,
}

impl MemoShape {
    /// Walk `body` and record the memoizing write nodes.
    pub(super) fn writes(body: Option<&Node<'_>>) -> Self {
        let mut shape = Self::default();
        let Some(body) = body else { return shape };
        let mut by_name: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut guarded: HashSet<(usize, usize)> = HashSet::new();
        let mut ancestors: Vec<Ancestor> = Vec::new();
        collect(body, &mut ancestors, &mut by_name, &mut guarded);
        walk_statements(body, false, &mut guarded);
        for nodes in by_name.values() {
            if nodes.iter().all(|span| guarded.contains(span)) {
                shape.writes.extend(nodes.iter().copied());
            }
        }
        shape
    }

    /// Whether `node` is a memoizing write.
    pub(super) fn is_memo(&self, node: &Node<'_>) -> bool {
        self.writes.contains(&span(node))
    }
}

fn span(node: &Node<'_>) -> (usize, usize) {
    let location = node.location();
    (location.start_offset(), location.end_offset())
}

fn children<'pr>(node: &Node<'pr>) -> Vec<Node<'pr>> {
    struct Children<'pr> {
        depth: usize,
        out: Vec<Node<'pr>>,
        entered_statements: bool,
    }
    impl<'pr> Visit<'pr> for Children<'pr> {
        fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
            self.entered_statements = node.as_statements_node().is_some();
            if self.depth == 1 {
                self.out.push(node);
            }
            self.depth += 1;
        }

        fn visit_branch_node_leave(&mut self) {
            self.depth -= 1;
        }

        fn visit_leaf_node_enter(&mut self, node: Node<'pr>) {
            if self.depth == 1 {
                self.out.push(node);
            }
            self.entered_statements = false;
            self.depth += 1;
        }

        fn visit_leaf_node_leave(&mut self) {
            self.depth -= 1;
        }

        // `visit_if_node` and the other control nodes call this directly
        // instead of `visit(&statements_node)`, so no enter/leave pair would
        // reach us; wrap it so the StatementsNode appears as a child like the
        // reference's `compact_child_nodes`.
        fn visit_statements_node(&mut self, node: &StatementsNode<'pr>) {
            if self.entered_statements {
                self.entered_statements = false;
                for child in &node.body() {
                    self.visit(&child);
                }
                return;
            }
            self.visit_branch_node_enter(node.as_node());
            for child in &node.body() {
                self.visit(&child);
            }
            self.visit_branch_node_leave();
        }
    }
    let mut children = Children { depth: 0, out: Vec::new(), entered_statements: false };
    children.visit(node);
    children.out
}

fn ivar_name(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

enum AncestorKind {
    Parentheses,
    Statements,
    Arguments,
    Return,
    Call { receiver_span: Option<(usize, usize)>, name: String },
    Other,
}

struct Ancestor {
    kind: AncestorKind,
    span: (usize, usize),
}

fn ancestor_of(node: &Node<'_>) -> Ancestor {
    let kind = if node.as_parentheses_node().is_some() {
        AncestorKind::Parentheses
    } else if node.as_statements_node().is_some() {
        AncestorKind::Statements
    } else if node.as_arguments_node().is_some() {
        AncestorKind::Arguments
    } else if node.as_return_node().is_some() {
        AncestorKind::Return
    } else if let Some(call) = node.as_call_node() {
        AncestorKind::Call {
            receiver_span: call.receiver().map(|receiver| span(&receiver)),
            name: String::from_utf8_lossy(call.name().as_slice()).into_owned(),
        }
    } else {
        AncestorKind::Other
    };
    Ancestor { kind, span: span(node) }
}

/// `ancestors` is the path from the body down to `node`'s parent, innermost
/// last.
fn collect<'pr>(
    node: &Node<'pr>,
    ancestors: &mut Vec<Ancestor>,
    by_name: &mut HashMap<String, Vec<(usize, usize)>>,
    guarded: &mut HashSet<(usize, usize)>,
) {
    if node.as_def_node().is_some() && !ancestors.is_empty() {
        return;
    }
    if let Some(write) = node.as_instance_variable_write_node() {
        by_name
            .entry(ivar_name(write.name().as_slice()))
            .or_default()
            .push(span(node));
    } else if let Some(write) = node.as_instance_variable_operator_write_node() {
        by_name
            .entry(ivar_name(write.name().as_slice()))
            .or_default()
            .push(span(node));
    } else if let Some(write) = node.as_instance_variable_or_write_node() {
        let name = ivar_name(write.name().as_slice());
        by_name.entry(name).or_default().push(span(node));
        let memo = memo_use(span(node), ancestors) && !flag_value(&write.value());
        if memo {
            guarded.insert(span(node));
        }
    } else if let Some(write) = node.as_instance_variable_and_write_node() {
        by_name
            .entry(ivar_name(write.name().as_slice()))
            .or_default()
            .push(span(node));
    } else if let Some(target) = node.as_instance_variable_target_node() {
        by_name
            .entry(ivar_name(target.name().as_slice()))
            .or_default()
            .push(span(node));
    } else if let Some(name) = reflective_write_name(node) {
        by_name.entry(name).or_default().push(span(node));
    }
    ancestors.push(ancestor_of(node));
    for child in children(node) {
        collect(&child, ancestors, by_name, guarded);
    }
    ancestors.pop();
}

/// Whether the value of a memo write is only read: a statement, the method's
/// return value, or the receiver of a call in `MEMO_READS`.
fn memo_use(node_span: (usize, usize), ancestors: &[Ancestor]) -> bool {
    let mut child_span = node_span;
    let mut index = ancestors.len();
    while index > 0 {
        index -= 1;
        let parent = &ancestors[index];
        match &parent.kind {
            AncestorKind::Parentheses => {}
            AncestorKind::Statements => {
                let previous_is_parens =
                    index > 0 && matches!(ancestors[index - 1].kind, AncestorKind::Parentheses);
                if !previous_is_parens {
                    return true;
                }
            }
            AncestorKind::Arguments => {
                return index > 0 && matches!(ancestors[index - 1].kind, AncestorKind::Return);
            }
            AncestorKind::Call { receiver_span, name } => {
                return *receiver_span == Some(child_span)
                    && rigor_parse::object_effects_tables::MEMO_READS.contains(&name.as_str());
            }
            AncestorKind::Return | AncestorKind::Other => return false,
        }
        child_span = parent.span;
    }
    true
}

fn flag_value(node: &Node<'_>) -> bool {
    node.as_true_node().is_some() || node.as_false_node().is_some() || node.as_nil_node().is_some()
}

/// `instance_variable_set(:@x, …)` on self, with a literal name, is a write to
/// `@x` like any other.
fn reflective_write_name(node: &Node<'_>) -> Option<String> {
    let call: CallNode<'_> = node.as_call_node()?;
    if call.name().as_slice() != b"instance_variable_set" {
        return None;
    }
    if call.receiver().is_some_and(|receiver| receiver.as_self_node().is_none()) {
        return None;
    }
    let first = call.arguments()?.arguments().iter().next()?;
    let raw: Vec<u8> = if let Some(symbol) = first.as_symbol_node() {
        symbol.unescaped().to_vec()
    } else if let Some(string) = first.as_string_node() {
        string.unescaped().to_vec()
    } else {
        return None;
    };
    let name = String::from_utf8_lossy(&raw).into_owned();
    let bytes = name.as_bytes();
    (bytes.len() >= 2 && bytes[0] == b'@' && bytes[1] != b'@').then_some(name)
}

/// The `return @x if @x` form and the `unless` form, read off each statement
/// list directly, since a Prism node does not know its parent.
fn walk_statements(node: &Node<'_>, parent_is_parens: bool, guarded: &mut HashSet<(usize, usize)>) {
    if let Some(statements) = node.as_statements_node() {
        if !parent_is_parens {
            process_statements(&statements, guarded);
        }
    }
    let this_is_parens = node.as_parentheses_node().is_some();
    for child in children(node) {
        if child.as_def_node().is_some() {
            continue;
        }
        walk_statements(&child, this_is_parens, guarded);
    }
}

fn process_statements(
    statements: &StatementsNode<'_>,
    guarded: &mut HashSet<(usize, usize)>,
) {
    let mut guard_seen: HashSet<String> = HashSet::new();
    for statement in statements.body().iter() {
        if let Some(name) = return_guard_name(&statement) {
            guard_seen.insert(name);
        } else if let Some(write) = statement.as_instance_variable_write_node() {
            let name = ivar_name(write.name().as_slice());
            if guard_seen.contains(&name) && !flag_value(&write.value()) {
                guarded.insert(span(&statement));
            }
        }
        if let Some(span) = unless_memo_write(&statement) {
            guarded.insert(span);
        }
    }
}

/// `unless <guard on @x>; @x = expr; end`, with no `else`: the write's span,
/// or None.
fn unless_memo_write(statement: &Node<'_>) -> Option<(usize, usize)> {
    let unless_node: UnlessNode<'_> = statement.as_unless_node()?;
    if unless_node.else_clause().is_some() {
        return None;
    }
    let statements: StatementsNode<'_> = unless_node.statements()?;
    let body: Vec<Node<'_>> = statements.body().iter().collect();
    if body.len() != 1 {
        return None;
    }
    let write = body.first()?.as_instance_variable_write_node()?;
    let guard = guard_name(&unless_node.predicate())?;
    if guard == ivar_name(write.name().as_slice()) && !flag_value(&write.value()) {
        Some(span(body.first()?))
    } else {
        None
    }
}

/// `return @x if <guard on @x>`: the ivar's name, or None.
fn return_guard_name(statement: &Node<'_>) -> Option<String> {
    let if_node: IfNode<'_> = statement.as_if_node()?;
    if if_node.subsequent().is_some() {
        return None;
    }
    let statements: StatementsNode<'_> = if_node.statements()?;
    let body: Vec<Node<'_>> = statements.body().iter().collect();
    if body.len() != 1 {
        return None;
    }
    let returned: ReturnNode<'_> = body.first()?.as_return_node()?;
    let args = returned.arguments()?;
    let args: Vec<Node<'_>> = args.arguments().iter().collect();
    if args.len() != 1 {
        return None;
    }
    let read = args.first()?.as_instance_variable_read_node()?;
    let name = ivar_name(read.name().as_slice());
    (guard_name(&if_node.predicate())? == name).then_some(name)
}

/// The ivar a guard tests: `@x` or `defined?(@x)`.
fn guard_name(predicate: &Node<'_>) -> Option<String> {
    if let Some(read) = predicate.as_instance_variable_read_node() {
        return Some(ivar_name(read.name().as_slice()));
    }
    if let Some(defined) = predicate.as_defined_node() {
        let defined: DefinedNode<'_> = defined;
        let value = defined.value();
        if let Some(read) = value.as_instance_variable_read_node() {
            return Some(ivar_name(read.name().as_slice()));
        }
    }
    None
}

#[cfg(test)]
mod memo_shape_tests {
    use super::*;
    use rigor_parse::ruby_prism::DefNode;

    fn shape_of(src: &str) -> (MemoShape, Vec<(usize, usize)>) {
        let parsed = rigor_parse::parse(src.as_bytes());
        let root = parsed.node();
        fn find_def<'a>(node: &Node<'a>) -> Option<DefNode<'a>> {
            if let Some(d) = node.as_def_node() {
                return Some(d);
            }
            for ch in children(node) {
                if let Some(d) = find_def(&ch) {
                    return Some(d);
                }
            }
            None
        }
        fn collect_or(node: &Node<'_>, out: &mut Vec<(usize, usize)>) {
            if node.as_instance_variable_or_write_node().is_some() {
                out.push(span(node));
            }
            for ch in children(node) {
                collect_or(&ch, out);
            }
        }
        let def = find_def(&root).unwrap();
        let body = def.body().unwrap();
        let shape = MemoShape::writes(Some(&body));
        let mut spans = Vec::new();
        collect_or(&body, &mut spans);
        (shape, spans)
    }

    #[test]
    fn modifier_if_and_unless_memo_writes_match_the_reference() {
        for src in [
            "class A\n  def x\n    @x ||= 1 if c\n  end\nend\n",
            "class A\n  def x\n    @x ||= 1 unless c\n  end\nend\n",
        ] {
            let (shape, spans) = shape_of(src);
            assert!(spans.iter().all(|sp| shape.writes.contains(sp)), "{src}");
        }
        // The reference's ancestor walk looks through a parenthesised write
        // under a modifier (`(@x ||= 1) if c` is still memoizing), but a local
        // assignment around the parentheses is not a statement use.
        let (shape, spans) = shape_of("class A\n  def x\n    (@x ||= 1) if c\n  end\nend\n");
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|sp| shape.writes.contains(sp)));
        let (shape, spans) = shape_of("class A\n  def x\n    y = (@x ||= 1)\n  end\nend\n");
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|sp| !shape.writes.contains(sp)));
    }
}
