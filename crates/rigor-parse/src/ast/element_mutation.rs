//! Upstream v0.4.6 (#2285 / issue #2262, `Inference::DeepErasure`) — the
//! block calls and `for` loops whose body mutates an element of the
//! collection in place, and the locals that collection is read from.
//!
//! A loop hands its collection's own elements to its body, so `a.each { |x|
//! x << 2 }` (or `for x in a; x << 2; end`) changes a shape `a`'s binding
//! still carries one level down. The reference drops every shape of the
//! receiver's variables at every depth (`DeepErasure.widen`); the port
//! records a content-mutation flow write for each such variable instead,
//! which widens the binding further — strictly fewer diagnostics.
//!
//! `element_mutation?(body, names)` (`deep_erasure.rb:57`): `names` is what
//! the block's parameters (or the `for` index) bind, plus every name a block
//! or `for` nested in the body binds. A site is a `SHAPE_MUTATORS` call, or
//! an index / attribute operator-write or target, whose receiver is rooted
//! (`element_rooted?`) at a read of one of `names`, of a numbered parameter
//! `_1`..`_9`, or of `it`. A block argument naming a mutator (`&:strip!`)
//! mutates every element too (`symbol_proc_mutation?`). The receiver's
//! variables are `ReceiverAlias.candidates` (locals only here: the port's
//! flow writes carry locals).

use crate::ruby_prism::{Node as PrismNode, Visit};

use super::constant_string;
use crate::mutators::is_shape_mutator;
use crate::object_effects_tables::ELEMENT_EXPOSING_CALLS;

type Span = (usize, usize);

/// `(span of the block call or the `for` node, locals its receiver or
/// collection may evaluate to)`, one entry per mutating construct.
pub(crate) fn collect(root: &PrismNode<'_>) -> (Vec<(Span, Vec<String>)>, Vec<ElementReadPath>) {
    let mut w = Walk { out: Vec::new(), paths: Vec::new(), closures: 0, params: Vec::new() };
    w.visit(root);
    w.paths.sort_by_key(|(span, ..)| *span);
    (w.out, w.paths)
}

struct Walk {
    out: Vec<(Span, Vec<String>)>,
    /// The element-read subset of `out`'s mutator entries, with the
    /// chain's steps (`ElementReadWidening.element_read_path`).
    paths: Vec<ElementReadPath>,
    /// How many blocks / lambdas of the current local scope enclose the
    /// visit: a depth-0 local read inside one is block-local.
    closures: u32,
    /// The innermost `def`'s parameters its body never writes: a
    /// `Dynamic[top]` root an element widening leaves as it is (the
    /// reference widens nothing there, so a chain narrowing on `h.last`
    /// survives `h.last << g`).
    params: Vec<String>,
}

// Upstream v0.4.7 (#2395, `ReceiverAlias::ELEMENT_EXPOSING_CALLS`): calls
// whose result hands its caller the receiver's own element objects.
// Generated from `object_effects.yml`'s `element_exposing_calls`.

/// `ReceiverAlias.element_sources`: peel every blockless
/// [`ELEMENT_EXPOSING_CALLS`] call off `receiver` (`h.values.each`,
/// `a.dup.each`, `a.each_with_index.map`), depth-capped like `candidates`.
fn element_sources<'pr>(receiver: Option<PrismNode<'pr>>) -> Option<PrismNode<'pr>> {
    const WALK_DEPTH_CAP: u32 = 6;
    let mut node = receiver?;
    let mut depth = 0;
    while let Some(c) = node.as_call_node() {
        let name = constant_string(c.name().as_slice());
        if c.block().is_some() || !ELEMENT_EXPOSING_CALLS.contains(&name.as_str()) {
            break;
        }
        depth += 1;
        if depth > WALK_DEPTH_CAP {
            return None;
        }
        node = c.receiver()?;
    }
    Some(node)
}

/// One step of an element-read chain — upstream v0.4.7 (#2395,
/// `ElementReadWidening.index_step` / `positional_steps`): the position an
/// `[]` / `first` / `last` / `dig` read selects inside its receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElementReadStep {
    /// An Integer literal position (`a[0]`, `first` → `0`, `last` → `-1`;
    /// negative counts from the end). `None` is a Bignum literal: a
    /// position no Tuple has, so it selects nothing.
    Index(Option<i64>),
    /// A literal Symbol key (`h[:a]`) — `KeyStep`.
    Sym(String),
    /// A literal String key (`h["a"]`) — `KeyStep`.
    Str(String),
    /// A literal String key whose bytes are not valid UTF-8 (`h["\xFF"]`),
    /// kept exact so it selects only its own key (rigor-rs#280).
    BrokenStr(Vec<u8>),
    /// Any other index expression — `:all`, a position not statically
    /// known (a local, a `true`, a splat, an interpolated string).
    All,
}

/// `(mutator call span, root local, steps)` — a mutator whose receiver is
/// an element-read chain rooted at a local that is not block-local. See
/// [`super::LoweredAst::element_read_path`].
pub(crate) type ElementReadPath = (Span, String, Vec<ElementReadStep>);

/// One step of upstream #3264's `MutatedElementCensus.path` read chain —
/// `S[0] << "b"` reaches `0`, `H.fetch(:a).upcase!` reaches `:a`, `H.dig(:a,
/// 0)` reaches both. Unlike [`ElementReadStep`] (the local element-read
/// widening, which folds `first` / `last` to `0` / `-1`), `first` and `last`
/// stay distinct because a `HashShape` answers them differently; a Bignum
/// index keeps its exact decimal spelling so it can still name a
/// `ShapeKey::BigInt` hash key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstElementStep {
    /// An Integer literal position (negative counts from the end).
    Index(i64),
    /// An Integer literal outside `i64` (a Ruby Bignum), carried as its
    /// signed decimal spelling (mirroring `ShapeKey::BigInt`).
    BigInt(String),
    /// `first` with no argument.
    First,
    /// `last` with no argument.
    Last,
    /// A literal Symbol key (`h[:a]`).
    Sym(String),
    /// A literal String key (`h["a"]`).
    Str(String),
    /// A literal String key whose bytes are not valid UTF-8 (`h["\xFF"]`).
    BrokenStr(Vec<u8>),
    /// Any other index expression — `:all` in the reference, which widens
    /// every position/key of the carrier.
    All,
}

/// The literal-index atom both element-read parsers share. `first` / `last`
/// and arity are the call parser's business.
enum LiteralStep {
    Int(i64),
    BigInt(String),
    Sym(String),
    Str(String),
    BrokenStr(Vec<u8>),
    All,
}

/// `MutatedElementCensus.step_of` / `ElementReadWidening.index_step`: an
/// `IntegerNode` is its value (Bignum keeps its decimal spelling), a
/// `SymbolNode` / `StringNode` a key, anything else `:all`.
fn literal_step(node: &PrismNode<'_>) -> LiteralStep {
    if let Some(int) = node.as_integer_node() {
        let value = int.value();
        return match super::builder::integer_value(&value) {
            Some(v) => LiteralStep::Int(v),
            None => LiteralStep::BigInt(super::builder::integer_decimal(&value)),
        };
    }
    if let Some(sym) = node.as_symbol_node() {
        // Match the lowering's `SymbolLit.raw` so the step names the same
        // `ShapeKey::Sym` the hash literal built.
        let raw = match sym.value_loc() {
            Some(loc) => String::from_utf8_lossy(loc.as_slice()).into_owned(),
            None => String::from_utf8_lossy(sym.unescaped()).into_owned(),
        };
        return LiteralStep::Sym(raw);
    }
    if let Some(s) = node.as_string_node() {
        // Invalid UTF-8 keeps its exact bytes: a lossy decode would merge
        // distinct keys (rigor-rs#280).
        return match std::str::from_utf8(s.unescaped()) {
            Ok(key) => LiteralStep::Str(key.to_owned()),
            Err(_) => LiteralStep::BrokenStr(s.unescaped().to_vec()),
        };
    }
    LiteralStep::All
}

/// `ElementReadWidening.index_step`: the local element-read widening's step
/// for one argument (a Bignum selects no Tuple position).
fn index_step(node: &PrismNode<'_>) -> ElementReadStep {
    match literal_step(node) {
        LiteralStep::Int(v) => ElementReadStep::Index(Some(v)),
        LiteralStep::BigInt(_) => ElementReadStep::Index(None),
        LiteralStep::Sym(s) => ElementReadStep::Sym(s),
        LiteralStep::Str(s) => ElementReadStep::Str(s),
        LiteralStep::BrokenStr(b) => ElementReadStep::BrokenStr(b),
        LiteralStep::All => ElementReadStep::All,
    }
}

/// `MutatedElementCensus.step_of`: one `ConstElementStep` for an argument.
fn const_step_of(node: &PrismNode<'_>) -> ConstElementStep {
    match literal_step(node) {
        LiteralStep::Int(v) => ConstElementStep::Index(v),
        LiteralStep::BigInt(d) => ConstElementStep::BigInt(d),
        LiteralStep::Sym(s) => ConstElementStep::Sym(s),
        LiteralStep::Str(s) => ConstElementStep::Str(s),
        LiteralStep::BrokenStr(b) => ConstElementStep::BrokenStr(b),
        LiteralStep::All => ConstElementStep::All,
    }
}

/// `MutatedElementCensus.unparenthesized`: unwrap parentheses around a
/// single-statement body; any other parentheses node is returned as-is.
fn const_unparenthesized<'pr>(mut node: PrismNode<'pr>) -> PrismNode<'pr> {
    while let Some(parens) = node.as_parentheses_node() {
        let Some(body) = parens.body() else { break };
        let Some(statements) = body.as_statements_node() else { break };
        let mut only = statements.body().iter();
        match (only.next(), only.next()) {
            (Some(inner), None) => node = inner,
            _ => break,
        }
    }
    node
}

/// `MutatedElementCensus.call_steps`: the steps one element-read call
/// selects, or `None` when the call is not a one-element reader or has the
/// wrong arity / no receiver.
fn const_call_steps(call: &crate::ruby_prism::CallNode<'_>) -> Option<Vec<ConstElementStep>> {
    call.receiver()?;
    let args: Vec<PrismNode<'_>> = call
        .arguments()
        .map_or_else(Vec::new, |a| a.arguments().iter().collect());
    match call.name().as_slice() {
        b"first" if args.is_empty() => Some(vec![ConstElementStep::First]),
        b"last" if args.is_empty() => Some(vec![ConstElementStep::Last]),
        b"dig" if !args.is_empty() => {
            Some(args.iter().map(const_step_of).collect())
        }
        b"[]" | b"at" if args.len() == 1 => Some(vec![const_step_of(&args[0])]),
        b"fetch" if (1..=2).contains(&args.len()) => {
            Some(vec![const_step_of(&args[0])])
        }
        _ => None,
    }
}

/// `MutatedElementCensus.path`: `[root, steps]` for a chain of single-element
/// reads down to its root, or `None` when `node` is not such a chain. The
/// steps are outermost-first; `[]` / `at` take one argument, `first` / `last`
/// none, `fetch` one or two, `dig` at least one.
pub(crate) fn const_element_path<'pr>(
    node: PrismNode<'pr>,
) -> Option<(PrismNode<'pr>, Vec<ConstElementStep>)> {
    let mut cursor = const_unparenthesized(node);
    let mut chunks: Vec<Vec<ConstElementStep>> = Vec::new();
    while let Some(call) = cursor.as_call_node() {
        let steps = const_call_steps(&call)?;
        chunks.push(steps);
        cursor = const_unparenthesized(call.receiver()?);
    }
    if chunks.is_empty() {
        return None;
    }
    let steps = chunks.into_iter().rev().flatten().collect();
    Some((cursor, steps))
}

/// Upstream v0.4.7 (#2395, `ElementReadWidening.element_read_path`): the
/// local read an element-read chain (`a[i]`, `a.first`, `a.last`,
/// `a.dig(…)`, blockless, `[]` with one argument) is rooted at, with the
/// chain's steps outermost-first, or `None` when `node` is no such chain.
fn element_read_root<'pr>(
    node: Option<PrismNode<'pr>>,
) -> Option<(crate::ruby_prism::LocalVariableReadNode<'pr>, Vec<ElementReadStep>)> {
    let mut cursor = node?;
    // Collected innermost-last, one Vec per call, reversed at the end
    // (`steps.unshift(*step)`).
    let mut calls: Vec<Vec<ElementReadStep>> = Vec::new();
    while let Some(c) = cursor.as_call_node() {
        if c.block().is_some() {
            return None;
        }
        let args: Vec<PrismNode<'pr>> = c.arguments().map_or_else(Vec::new, |a| a.arguments().iter().collect());
        let step = match constant_string(c.name().as_slice()).as_str() {
            "[]" if args.len() == 1 => vec![index_step(&args[0])],
            "first" if args.is_empty() => vec![ElementReadStep::Index(Some(0))],
            "last" if args.is_empty() => vec![ElementReadStep::Index(Some(-1))],
            "dig" if !args.is_empty() => args.iter().map(index_step).collect(),
            _ => return None,
        };
        calls.push(step);
        cursor = c.receiver()?;
    }
    if calls.is_empty() {
        return None;
    }
    let read = cursor.as_local_variable_read_node()?;
    Some((read, calls.into_iter().rev().flatten().collect()))
}

/// Upstream `AliasMutationFloor.literal_send_target` (#2335):
/// `send` / `public_send` / `__send__` with no block whose first argument
/// is a Symbol or String literal naming a shape mutator IS that mutator
/// (`a[0].send(:<<, 2)` is `a[0] << 2` to `widen_mutated_receivers`).
fn literal_send_mutator(node: &crate::ruby_prism::CallNode<'_>) -> bool {
    if !matches!(node.name().as_slice(), b"send" | b"public_send" | b"__send__") || node.block().is_some() {
        return false;
    }
    let Some(first) = node.arguments().and_then(|a| a.arguments().iter().next()) else {
        return false;
    };
    let target = if let Some(sym) = first.as_symbol_node() {
        sym.unescaped().to_vec()
    } else if let Some(s) = first.as_string_node() {
        s.unescaped().to_vec()
    } else {
        return false;
    };
    std::str::from_utf8(&target).is_ok_and(is_shape_mutator)
}

fn span_of(n: &PrismNode<'_>) -> Span {
    let l = n.location();
    (l.start_offset(), l.end_offset())
}

/// Every node under `n`, `n` included.
fn descendants<'pr>(n: &PrismNode<'pr>) -> Vec<PrismNode<'pr>> {
    struct All<'pr>(Vec<PrismNode<'pr>>);
    impl<'pr> Visit<'pr> for All<'pr> {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            self.0.push(node);
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            self.0.push(node);
        }
    }
    let mut all = All(Vec::new());
    all.visit(n);
    all.0
}

/// `parameter_names`: the names `ELEMENT_PARAMETER_NODES` under `params` bind.
fn parameter_names(params: Option<PrismNode<'_>>, out: &mut Vec<String>) {
    let Some(p) = params else { return };
    for n in descendants(&p) {
        let name = if let Some(r) = n.as_required_parameter_node() {
            Some(r.name())
        } else if let Some(o) = n.as_optional_parameter_node() {
            Some(o.name())
        } else if let Some(r) = n.as_rest_parameter_node() {
            r.name()
        } else if let Some(k) = n.as_keyword_rest_parameter_node() {
            k.name()
        } else {
            n.as_local_variable_target_node().map(|t| t.name())
        };
        if let Some(name) = name {
            let s = constant_string(name.as_slice());
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
}

/// `element_mutation?(body, names)`.
fn element_mutation(body: Option<PrismNode<'_>>, mut names: Vec<String>) -> bool {
    let Some(body) = body else { return false };
    let all = descendants(&body);
    // `nested_parameter_names`.
    for n in &all {
        if let Some(b) = n.as_block_node() {
            parameter_names(b.parameters(), &mut names);
        } else if let Some(f) = n.as_for_node() {
            parameter_names(Some(f.index()), &mut names);
        }
    }
    all.iter().any(|n| element_mutation_site(n, &names))
}

/// `element_mutation_site?`.
fn element_mutation_site(n: &PrismNode<'_>, names: &[String]) -> bool {
    if let Some(c) = n.as_call_node() {
        return is_shape_mutator(&constant_string(c.name().as_slice()))
            && element_rooted(c.receiver(), names);
    }
    let receiver = if let Some(x) = n.as_index_operator_write_node() {
        x.receiver()
    } else if let Some(x) = n.as_index_or_write_node() {
        x.receiver()
    } else if let Some(x) = n.as_index_and_write_node() {
        x.receiver()
    } else if let Some(x) = n.as_call_operator_write_node() {
        x.receiver()
    } else if let Some(x) = n.as_call_or_write_node() {
        x.receiver()
    } else if let Some(x) = n.as_call_and_write_node() {
        x.receiver()
    } else if let Some(x) = n.as_index_target_node() {
        Some(x.receiver())
    } else if let Some(x) = n.as_call_target_node() {
        Some(x.receiver())
    } else {
        return false;
    };
    element_rooted(receiver, names)
}

/// `element_rooted?`: down the receiver chain, then through parentheses to
/// their last statement, to a read of an element name, `_1`..`_9`, or `it`.
fn element_rooted(node: Option<PrismNode<'_>>, names: &[String]) -> bool {
    let Some(mut node) = node else { return false };
    loop {
        let next = node.as_call_node().and_then(|c| c.receiver());
        match next {
            Some(r) => node = r,
            None => break,
        }
    }
    loop {
        let next = node.as_parentheses_node().and_then(|p| {
            p.body()
                .and_then(|b| b.as_statements_node())
                .and_then(|s| s.body().iter().last())
        });
        match next {
            Some(last) => node = last,
            None => break,
        }
    }
    if let Some(lv) = node.as_local_variable_read_node() {
        let name = constant_string(lv.name().as_slice());
        let numbered = name.len() == 2
            && name.starts_with('_')
            && matches!(name.as_bytes()[1], b'1'..=b'9');
        return numbered || names.contains(&name);
    }
    node.as_it_local_variable_read_node().is_some()
}

/// `ReceiverAlias.candidates`, local names only.
fn candidates(node: Option<PrismNode<'_>>, depth: u32, out: &mut Vec<String>) {
    const WALK_DEPTH_CAP: u32 = 6;
    let Some(node) = node else { return };
    if depth > WALK_DEPTH_CAP {
        return;
    }
    let mut push = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    if let Some(w) = node.as_local_variable_write_node() {
        return push(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_local_variable_or_write_node() {
        return push(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_local_variable_and_write_node() {
        return push(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_local_variable_operator_write_node() {
        return push(constant_string(w.name().as_slice()));
    }
    if let Some(r) = node.as_local_variable_read_node() {
        return push(constant_string(r.name().as_slice()));
    }
    if let Some(p) = node.as_parentheses_node() {
        return candidates(p.body(), depth + 1, out);
    }
    if let Some(s) = node.as_statements_node() {
        return candidates(s.body().iter().last(), depth + 1, out);
    }
    if let Some(e) = node.as_else_node() {
        return candidates(e.statements().map(|s| s.as_node()), depth + 1, out);
    }
    if let Some(i) = node.as_if_node() {
        candidates(i.statements().map(|s| s.as_node()), depth + 1, out);
        return candidates(i.subsequent(), depth + 1, out);
    }
    if let Some(u) = node.as_unless_node() {
        candidates(u.statements().map(|s| s.as_node()), depth + 1, out);
        return candidates(u.else_clause().map(|e| e.as_node()), depth + 1, out);
    }
    if let Some(o) = node.as_or_node() {
        candidates(Some(o.left()), depth + 1, out);
        return candidates(Some(o.right()), depth + 1, out);
    }
    if let Some(a) = node.as_and_node() {
        candidates(Some(a.left()), depth + 1, out);
        candidates(Some(a.right()), depth + 1, out);
    }
}

impl Walk {
    fn record(&mut self, span: Span, receiver: Option<PrismNode<'_>>) {
        let mut names = Vec::new();
        candidates(element_sources(receiver), 0, &mut names);
        if !names.is_empty() {
            self.out.push((span, names));
        }
    }
}

impl<'pr> Visit<'pr> for Walk {
    fn visit_call_node(&mut self, node: &crate::ruby_prism::CallNode<'pr>) {
        if let Some(block) = node.block() {
            let mutates = if let Some(b) = block.as_block_node() {
                // `widen_after_block`: a literal block with a body.
                let mut names = Vec::new();
                parameter_names(b.parameters(), &mut names);
                element_mutation(b.body(), names)
            } else if let Some(arg) = block.as_block_argument_node() {
                // `symbol_proc_mutation?`.
                arg.expression()
                    .and_then(|e| e.as_symbol_node().map(|s| s.unescaped().to_vec()))
                    .is_some_and(|name| is_shape_mutator(&String::from_utf8_lossy(&name)))
            } else {
                false
            };
            if mutates {
                self.record(span_of(&node.as_node()), node.receiver());
            }
        }
        // Upstream v0.4.7 (#2395, `widen_outer_element_read`, and the
        // straight-line `ElementReadWidening.widen_element_read`): a mutator
        // whose receiver is an element read rooted at a local that is not
        // block-local (`[0].each { |i| a[i] << 2 }`, `loop { b[0] << 2 }`,
        // `c[0] << 2`) changes an element that local's binding carries.
        // Keyed by the mutator call's own span, so the enclosing block call
        // or loop widens the local, as a straight-line statement does.
        if is_shape_mutator(&constant_string(node.name().as_slice())) || literal_send_mutator(node) {
            if let Some((read, steps)) = element_read_root(node.receiver()) {
                let name = constant_string(read.name().as_slice());
                let local = read.depth() > 0 || self.closures == 0;
                let untyped_param = read.depth() == self.closures && self.params.contains(&name);
                if local && !untyped_param {
                    let span = span_of(&node.as_node());
                    self.out.push((span, vec![name.clone()]));
                    self.paths.push((span, name, steps));
                }
            }
        }
        crate::ruby_prism::visit_call_node(self, node);
    }

    fn visit_block_node(&mut self, node: &crate::ruby_prism::BlockNode<'pr>) {
        self.closures += 1;
        crate::ruby_prism::visit_block_node(self, node);
        self.closures -= 1;
    }

    fn visit_lambda_node(&mut self, node: &crate::ruby_prism::LambdaNode<'pr>) {
        self.closures += 1;
        crate::ruby_prism::visit_lambda_node(self, node);
        self.closures -= 1;
    }

    fn visit_def_node(&mut self, node: &crate::ruby_prism::DefNode<'pr>) {
        let saved = std::mem::replace(&mut self.closures, 0);
        let mut params = Vec::new();
        parameter_names(node.parameters().map(|p| p.as_node()), &mut params);
        if let Some(body) = node.body() {
            let written: Vec<String> = descendants(&body)
                .iter()
                .filter_map(|n| {
                    if let Some(w) = n.as_local_variable_write_node() {
                        Some(w.name())
                    } else if let Some(w) = n.as_local_variable_or_write_node() {
                        Some(w.name())
                    } else if let Some(w) = n.as_local_variable_and_write_node() {
                        Some(w.name())
                    } else if let Some(w) = n.as_local_variable_operator_write_node() {
                        Some(w.name())
                    } else {
                        n.as_local_variable_target_node().map(|t| t.name())
                    }
                })
                .map(|id| constant_string(id.as_slice()))
                .collect();
            params.retain(|p| !written.contains(p));
        }
        let saved_params = std::mem::replace(&mut self.params, params);
        crate::ruby_prism::visit_def_node(self, node);
        self.closures = saved;
        self.params = saved_params;
    }

    fn visit_for_node(&mut self, node: &crate::ruby_prism::ForNode<'pr>) {
        // `widen_for_elements` / `for_collection_after`'s `deep`.
        let mut names = Vec::new();
        parameter_names(Some(node.index()), &mut names);
        if element_mutation(node.statements().map(|s| s.as_node()), names) {
            self.record(span_of(&node.as_node()), Some(node.collection()));
        }
        crate::ruby_prism::visit_for_node(self, node);
    }
}
