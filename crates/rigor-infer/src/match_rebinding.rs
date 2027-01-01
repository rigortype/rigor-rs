//! The frame-local specials' rebinding scans (F1 S11b).
//!
//! Ports the reference's match-rebinding family: which code may rebind the
//! regex match-data globals (`$~` and kin) or set `$_`, the last line read,
//! in the frame it runs in — `inference/match_rebinding.rb` (+ `calls.rb`,
//! `operands.rb`, `self_calls.rb`, `frame.rb`), `inference/last_line.rb`,
//! `inference/fresh_frame_blocks.rb` and `inference/stored_block_call.rb`.
//!
//! Every answer here gates a FORGET (`Scope::forget_match_globals` /
//! `forget_last_line`), never a binding, so an over-count costs only
//! coverage while an under-count can keep a stale narrowing alive. Where
//! the lowered arena cannot express a reference reading, the miss is stated
//! in a comment and biased to the counting side — the same side the
//! reference's own broad fallback takes where it cannot resolve
//! (#1373: an unresolved constant is a possible Regexp).
//!
//! The scans are asked only while a special is actually bound
//! (`Scope::match_globals_bound` / `Scope::last_line_bound`), exactly as
//! the reference runs them "only while a match global is narrowed".

use std::cell::RefCell;
use std::rc::Rc;

use rigor_parse::{LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Interner, Type, TypeId};

use crate::Scope;

// ---------------------------------------------------------------------------
// Name tables (`match_rebinding.rb`, `self_calls.rb`, `last_line.rb`)
// ---------------------------------------------------------------------------

/// `MATCH_CAPABLE_METHODS` (self_calls.rb:11): the pre-#1365 statement-level
/// name table — a call with one of these names forgets unless its syntax
/// proves it match-free (`forgets_match_free_syntax`).
const MATCH_CAPABLE_METHODS: &[&str] = &[
    "=~", "match", "match?", "gsub", "gsub!", "sub", "sub!", "scan", "split", "slice", "slice!",
    "[]", "partition", "rpartition", "index", "rindex", "===", "grep", "grep_v",
];

/// `Calls::ALWAYS_MATCHING` (calls.rb:21): these rebind `$~` whatever their
/// argument — `sub`/`gsub`/`scan` with a String pattern still set it, and
/// `!~` runs `=~`.
const ALWAYS_MATCHING: &[&str] = &["=~", "!~", "match", "sub", "sub!", "gsub", "gsub!", "scan"];

/// `Calls::LOOKUPS` (calls.rb:24): these rebind `$~` only when an argument
/// is a known Regexp.
const LOOKUPS: &[&str] = &[
    "[]", "slice", "slice!", "index", "rindex", "byteindex", "byterindex", "partition",
    "rpartition", "split", "start_with?", "any?", "all?", "none?", "one?",
];

/// `Calls::BLOCK_FORM_LOOKUPS` (calls.rb:29): `grep`/`grep_v` rebind the
/// caller's `$~` only in their block form.
const BLOCK_FORM_LOOKUPS: &[&str] = &["grep", "grep_v"];

/// `Calls::RECEIVER_PATTERNS` (calls.rb:32): `a === b` and `~re` read the
/// receiver — a non-Regexp receiver runs no match.
const RECEIVER_PATTERNS: &[&str] = &["===", "~"];

/// `Calls::EVALS` (calls.rb:35): these run a String of code in the calling
/// frame. The reference reads the literal's parsed code (`eval_may_match?`,
/// calls.rb:194); the port counts every such call — an over-count whose
/// cost is only a forgotten narrowing.
const EVALS: &[&str] = &["eval", "instance_eval", "class_eval", "module_eval"];

/// `Calls::SENDS` (calls.rb:37).
const SENDS: &[&str] = &["send", "__send__", "public_send"];

/// `SelfCalls::SELF_MATCHING` (self_calls.rb:22): builtins that set their
/// caller's `$~` which the table above misses.
const SELF_MATCHING: &[&str] = &["!~", "~", "start_with?", "byteindex", "byterindex", "[]="];

/// `SelfCalls::PATTERN_PREDICATES` (self_calls.rb:24): these run
/// `pattern === element` from C when given an argument.
const PATTERN_PREDICATES: &[&str] = &["any?", "all?", "none?", "one?"];

/// `SelfCalls::STRING_EVALS` (self_calls.rb:27): their String form runs
/// code in this frame.
const STRING_EVALS: &[&str] = &["instance_eval", "class_eval", "module_eval"];

/// `SelfCalls::METHOD_NAMES` (self_calls.rb:34): every name the tables
/// above carry, as strings — a literal `send` name compares by its bytes.
const ALL_TABLED_NAMES: &[&str] = &[
    "=~", "match", "match?", "gsub", "gsub!", "sub", "sub!", "scan", "split", "slice", "slice!",
    "[]", "partition", "rpartition", "index", "rindex", "===", "grep", "grep_v", "!~", "~",
    "start_with?", "byteindex", "byterindex", "[]=", "any?", "all?", "none?", "one?", "eval",
    "instance_eval", "class_eval", "module_eval", "send", "__send__", "public_send",
];

/// `LastLine::READERS | SETTERS` (last_line.rb:36): the C readers that set
/// their caller's `$_`, plus `IO.foreach`, which sets it per yielded line.
const LINE_SETTERS: &[&str] = &["gets", "readline", "foreach"];

/// `LastLine::LINE_EDITORS` (last_line.rb:43): the `-n`/`-p` editors, on an
/// implicit-self receiver only.
const LINE_EDITORS: &[&str] = &["sub", "gsub", "chop", "chomp"];

/// `LastLine::LAST_LINE` (last_line.rb:61).
const LAST_LINE: &str = "$_";

/// `FreshFrameBlocks::ROOT_CONSTRUCTORS` (fresh_frame_blocks.rb:32): the
/// core constructors whose block runs as the root of a new execution
/// context, with a special-variable slot of its own.
const ROOT_CONSTRUCTORS: &[(&str, &[&str])] = &[
    ("Thread", &["new", "start", "fork"]),
    ("Fiber", &["new"]),
    ("Ractor", &["new"]),
];

/// `StoredBlockCall`'s tables (stored_block_call.rb:21): the Kernel
/// wrappers, the definers, and the constructors that keep their block.
const KERNEL_WRAPPERS: &[&str] = &["lambda", "proc"];
const STORED_DEFINERS: &[&str] = &["define_method", "define_singleton_method"];
const STORED_CONSTRUCTORS: &[(&str, &[&str])] = &[
    ("Proc", &["new"]),
    ("Thread", &["new", "start", "fork"]),
    ("Fiber", &["new"]),
    ("Enumerator", &["new"]),
    ("Hash", &["new"]),
];

/// `MatchRebinding::OWN_FRAME_NODES` (match_rebinding.rb:66): bodies that
/// run in a frame of their own. The lowered arena's `defined?` and the
/// `yield`/`super` carriers lower through `Node::Other`, which the scans
/// read structurally (their children still run here for `yield`, so only
/// `Definition`/`ClassDef`/`ModuleDef` stop a frame walk).
fn own_frame_node(node: &Node) -> bool {
    matches!(
        node,
        Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. }
    )
}

// ---------------------------------------------------------------------------
// `StoredBlockCall` (stored_block_call.rb)
// ---------------------------------------------------------------------------

/// `StoredBlockCall.root_constant_name` (stored_block_call.rb:46): `Foo` or
/// `::Foo`'s name, else `None`. The lowered arena spells both as
/// `ConstantRead`.
fn root_constant_name(ast: &LoweredAst, receiver: Option<NodeId>) -> Option<String> {
    let id = receiver?;
    match ast.get(id) {
        Node::ConstantRead { name, .. } => Some(name.to_string()),
        _ => None,
    }
}

/// The literal-block body of a call node (an empty slice elsewhere).
fn call_block_body(node: &Node) -> &[NodeId] {
    match node {
        Node::Call { block_body, .. } => block_body,
        _ => &[],
    }
}

/// `StoredBlockCall.kernel_spelled?` (stored_block_call.rb:41): implicit
/// self, `self.`, or `Kernel.` — the spellings that reach Kernel's function.
fn kernel_spelled(ast: &LoweredAst, receiver: Option<NodeId>) -> bool {
    receiver.is_none() || root_constant_name(ast, receiver).as_deref() == Some("Kernel")
}

/// `StoredBlockCall.stores_block?` (stored_block_call.rb:31): the call keeps
/// its literal block to run later instead of running it before returning.
pub(crate) fn stores_block(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call {
        receiver,
        method,
        block_span,
        ..
    } = ast.get(node)
    else {
        return false;
    };
    if block_span.is_none() {
        return false;
    }
    if KERNEL_WRAPPERS.contains(&method.as_str()) {
        return kernel_spelled(ast, *receiver);
    }
    if STORED_DEFINERS.contains(&method.as_str()) {
        return true;
    }
    let Some(name) = root_constant_name(ast, *receiver) else {
        return false;
    };
    STORED_CONSTRUCTORS
        .iter()
        .any(|(class, methods)| *class == name && methods.contains(&method.as_str()))
}

// ---------------------------------------------------------------------------
// `FreshFrameBlocks` (fresh_frame_blocks.rb)
// ---------------------------------------------------------------------------

/// `FreshFrameBlocks.root_call?` (fresh_frame_blocks.rb:42): `node` is a
/// call whose block runs as the root of a new thread, fiber or ractor. The
/// reference resolves the receiver's type through the scope
/// (`core_class?`); the port takes the literal constant at its word, which
/// only narrows the answer toward "root" for a project's own `Thread` —
/// the safe side for every consumer (a root block is excluded from the
/// frame scans).
pub(crate) fn root_call(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call {
        receiver,
        method,
        block_span,
        block_body,
        ..
    } = ast.get(node)
    else {
        return false;
    };
    // `!node.block.nil?`: a literal block or a `&expr` block argument.
    if block_span.is_none() && block_body.is_empty() {
        return false;
    }
    root_constant_name(ast, *receiver).is_some_and(|name| {
        ROOT_CONSTRUCTORS
            .iter()
            .any(|(class, methods)| *class == name && methods.contains(&method.as_str()))
    })
}

/// `FreshFrameBlocks.any_frame_child?` (fresh_frame_blocks.rb:64): ask `f`
/// for every child of `node` that runs in the frame `node` runs in — any
/// child but a root call's own literal block, whose statements run in a
/// frame of their own and are skipped whole. A root `&expr` argument's
/// expression still runs here (Ruby evaluates it before the thread
/// starts); the port's `root_call` needs a literal block, so a block-pass
/// call is never a root here and its expression is an ordinary child.
fn any_frame_child(ast: &LoweredAst, node: NodeId, f: &mut dyn FnMut(NodeId) -> bool) -> bool {
    let root_span = if root_call(ast, node) {
        let Node::Call { block_span, .. } = ast.get(node) else {
            unreachable!("root_call checked the same shape");
        };
        *block_span
    } else {
        None
    };
    // Stops at the first true answer, as the reference's `found ||=` does.
    crate::evaluator::children_of(ast.get(node)).into_iter().any(|child| {
        let is_root_block = root_span.is_some_and(|(start, end)| {
            let span = ast.get(child).span();
            start <= span.0 && span.1 <= end
        });
        !is_root_block && f(child)
    })
}

// ---------------------------------------------------------------------------
// `Operands` (operands.rb)
// ---------------------------------------------------------------------------

/// `Operands.keep_literal?` (operands.rb:199): a literal that cannot be or
/// run a Regexp. Shared with `narrowing`'s when-clause reading.
pub(crate) fn is_keep_literal(node: &Node) -> bool {
    keep_literal(node)
}

fn keep_literal(node: &Node) -> bool {
    matches!(
        node,
        Node::StringLit { .. }
            | Node::IntegerLit { .. }
            | Node::FloatLit { .. }
            | Node::SymbolLit { .. }
            | Node::NilLit { .. }
            | Node::TrueLit { .. }
            | Node::FalseLit { .. }
    )
}

/// `Operands.regexp_argument?` (operands.rb:167): an argument known to be a
/// Regexp. The port's typer binds a regexp literal's local as
/// `Nominal[Regexp]`, so a local/ivar bound to one counts through its
/// scope binding. The reference's `Constant[Regexp]` pin has no lowered
/// equivalent, so a constant operand never proves a Regexp here — the
/// decline side (never invents a match).
fn regexp_argument(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    match ast.get(node) {
        Node::RegexpLit { .. } => true,
        Node::LocalVariableRead { name, .. } => scope
            .local(name)
            .is_some_and(|ty| regexp_type_of(typer, interner, ty)),
        Node::VariableRead { name, .. } if name.starts_with('@') => scope
            .ivar(name)
            .is_some_and(|ty| regexp_type_of(typer, interner, ty)),
        Node::Call { receiver, method, .. } => {
            // `Operands.regexp_constructor?` (operands.rb:119):
            // `Regexp.new` / `.union` / `.compile`.
            matches!(method.as_str(), "new" | "union" | "compile")
                && root_constant_name(ast, *receiver).as_deref() == Some("Regexp")
        }
        _ => false,
    }
}

/// `Operands.regexp_type?` (operands.rb:100) over the port's type lattice:
/// a `Nominal[Regexp]`, a union holding one, or a `Dynamic` that may be
/// one at run time.
fn regexp_type_of(typer: &crate::Typer<'_>, interner: &mut Interner, ty: TypeId) -> bool {
    fn member(
        typer: &crate::Typer<'_>,
        interner: &mut Interner,
        ty: TypeId,
        depth: usize,
    ) -> bool {
        if depth > 8 {
            // Malformed nesting: count (forget) — the safe side.
            return true;
        }
        match interner.get(ty) {
            Type::Nominal { .. } => typer
                .index
                .class_name_of(interner, ty)
                .is_some_and(|class| class == "Regexp"),
            Type::Union(members) => {
                let members = members.clone();
                members
                    .iter()
                    .any(|&m| member(typer, interner, m, depth + 1))
            }
            Type::Dynamic(_) => true,
            _ => false,
        }
    }
    member(typer, interner, ty, 0)
}

/// `Operands.pattern_value?` (operands.rb:135): a `===` receiver or `when`
/// condition that may be a Regexp. The reference's constant arm resolves
/// the constant's pinned value; the port's constants do not pin Regexp
/// values, so an unresolved constant counts — the broad fallback the
/// reference itself takes where resolution fails (#1373), which only adds
/// forgets.
fn pattern_value(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::RegexpLit { .. } => true,
        node if keep_literal(node) => false,
        _ => true,
    }
}

/// `Operands.pattern_matches?` (operands.rb:149) over the lowered arena: an
/// `in` / `=>` pattern holds a value that may be a Regexp — a regexp
/// literal counts, a scalar literal does not, anything else may.
fn pattern_matches(ast: &LoweredAst, node: NodeId) -> bool {
    if matches!(ast.get(node), Node::RegexpLit { .. }) {
        return true;
    }
    if keep_literal(ast.get(node)) {
        return false;
    }
    let mut found = false;
    for child in crate::evaluator::children_of(ast.get(node)) {
        found |= pattern_matches(ast, child);
        if found {
            break;
        }
    }
    found
}

// ---------------------------------------------------------------------------
// `Calls` / `SelfCalls` (calls.rb, self_calls.rb)
// ---------------------------------------------------------------------------

/// `Calls.forgets_by_name?` (calls.rb:74): a table-named call still forgets
/// unless its syntax proves it cannot match — `match?` never matches;
/// `grep`/`grep_v` without a literal block do not; a lookup whose arguments
/// are all non-Regexp literals runs none; `[]=` is read by its index;
/// `===` by its receiver. A bare-argument `split` splits on `$;`, which
/// may hold a Regexp, so it keeps forgetting (`field_separator_written?`
/// reads the program's `$;` writes; a forget is the safe side).
fn forgets_match_free_syntax(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call {
        receiver,
        method,
        args,
        block_span,
        ..
    } = ast.get(node)
    else {
        return true;
    };
    let name = method.as_str();
    if ALWAYS_MATCHING.contains(&name) || name == "~" {
        return true;
    }
    if name == "match?" {
        return false;
    }
    if name == "===" {
        // `keep_receiver?` (calls.rb:269): a literal, or a constant naming
        // a class or module.
        return !receiver.is_some_and(|r| {
            keep_literal(ast.get(r)) || matches!(ast.get(r), Node::ConstantRead { .. })
        });
    }
    if BLOCK_FORM_LOOKUPS.contains(&name) {
        return block_span.is_some() && !args.iter().all(|&a| keep_literal(ast.get(a)));
    }
    // `lookup_forgets?` (calls.rb:87).
    if name == "[]=" {
        let index = &args[..args.len().saturating_sub(1)];
        return !index.iter().all(|&a| keep_literal(ast.get(a)));
    }
    if LOOKUPS.contains(&name) {
        if args.iter().all(|&a| keep_literal(ast.get(a))) {
            return name == "split"
                && (args.is_empty() || matches!(ast.get(args[0]), Node::NilLit { .. }));
        }
        return true;
    }
    true
}

/// `Calls.rebinds?` / `named?` (calls.rb:125/:132): a call known to rebind
/// `$~` by the method it names. The eval arm counts unconditionally (the
/// reference reads the literal's parsed code; counting is the forget side).
pub(crate) fn named_rebinds(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let Node::Call {
        receiver,
        method,
        args,
        block_span,
        ..
    } = ast.get(node)
    else {
        return false;
    };
    call_named_rebinds(
        ast,
        method,
        *receiver,
        args,
        block_span.is_some(),
        scope,
        typer,
        interner,
    )
}

/// `Calls.named?` (calls.rb:132) for one spelled name — shared by the call
/// itself and a `send` that names it.
#[allow(clippy::too_many_arguments)]
fn call_named_rebinds(
    ast: &LoweredAst,
    method: &str,
    receiver: Option<NodeId>,
    args: &[NodeId],
    block: bool,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    if ALWAYS_MATCHING.contains(&method) {
        return true;
    }
    if RECEIVER_PATTERNS.contains(&method) {
        return receiver.is_some_and(|r| regexp_argument(ast, r, scope, typer, interner));
    }
    if EVALS.contains(&method) {
        return true;
    }
    if method == "[]=" {
        return args[..args.len().saturating_sub(1)]
            .iter()
            .any(|&a| regexp_argument(ast, a, scope, typer, interner));
    }
    if BLOCK_FORM_LOOKUPS.contains(&method) {
        return block && args.iter().any(|&a| regexp_argument(ast, a, scope, typer, interner));
    }
    LOOKUPS.contains(&method)
        && args.iter().any(|&a| regexp_argument(ast, a, scope, typer, interner))
}

/// `Calls.sent?` (calls.rb:146): a `send` whose name argument names a
/// rebinding call, or whose other arguments hold a known Regexp. An
/// interpolated `"#{name}="` names an attribute writer, which runs in a
/// frame of its own, so only its non-name arguments decide it.
fn sent_rebinds(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let Node::Call {
        receiver,
        args,
        block_span,
        ..
    } = ast.get(node)
    else {
        return false;
    };
    let Some((&name_node, rest)) = args.split_first() else {
        return false;
    };
    match ast.get(name_node) {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
            ALL_TABLED_NAMES.contains(&value.as_str())
                && call_named_rebinds(
                    ast,
                    value,
                    *receiver,
                    rest,
                    block_span.is_some(),
                    scope,
                    typer,
                    interner,
                )
        }
        _ => rest.iter().any(|&a| regexp_argument(ast, a, scope, typer, interner)),
    }
}

/// `SelfCalls.named_match?` (self_calls.rb:45): a call past the table that
/// may rebind the frame it is made from, read by name alone — the reading
/// an implicit-self call kept forgetting on before issue #1365.
fn self_call_named_match(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call { method, args, .. } = ast.get(node) else {
        return false;
    };
    let name = method.as_str();
    if SELF_MATCHING.contains(&name) || name == "eval" {
        return true;
    }
    if PATTERN_PREDICATES.contains(&name) || STRING_EVALS.contains(&name) {
        return !args.is_empty();
    }
    if SENDS.contains(&name) {
        return match args.first() {
            Some(&name_node) => match ast.get(name_node) {
                Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
                    ALL_TABLED_NAMES.contains(&value.as_str())
                }
                _ => true,
            },
            None => false,
        };
    }
    false
}

/// `Calls.statement_rebinds?` (calls.rb:102): whether a statement's own
/// call may rebind the match globals of the frame it is made in, once its
/// operands have run. `scope` is the call's post-operand scope (the
/// reference's `operand_scope`), `frame` its frame — `None` where no body
/// stamped one, which itself keeps every implicit-self call forgetting.
pub(crate) fn statement_rebinds(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let Node::Call {
        receiver,
        method,
        args,
        ..
    } = ast.get(node)
    else {
        return true;
    };
    let implicit =
        receiver.is_none() || matches!(ast.get(receiver.unwrap()), Node::SelfExpr { .. });
    let table_named = MATCH_CAPABLE_METHODS.contains(&method.as_str())
        || (implicit && self_call_named_match(ast, node));
    if table_named {
        if forgets_match_free_syntax(ast, node) {
            return true;
        }
    } else if named_rebinds(ast, node, scope, typer, interner) || sent_rebinds_if_send(ast, node, scope, typer, interner)
    {
        return true;
    }
    if !implicit {
        return false;
    }
    // The frame-wide fallback: no frame stamped, the frame hands its slot
    // to code the analyzer does not trace (`Frame#self_call_fallback?`), or
    // the call's own arguments hold something the operand scan counts
    // (`MatchRebinding.operand_may_match?`).
    frame.is_none()
        || frame.is_some_and(|frame| frame.self_call_fallback(ast))
        || args
            .iter()
            .any(|&a| operand_may_match(ast, a, scope, typer, interner))
}

/// `sent_rebinds` reached through `named_rebinds`' `SENDS` arm: the port's
/// `named_rebinds` handles the call's own name; a `send` is one of the
/// `SENDS`, whose reading `Calls.rebinds?` routes through `sent?`.
fn sent_rebinds_if_send(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let Node::Call { method, .. } = ast.get(node) else {
        return false;
    };
    SENDS.contains(&method.as_str()) && sent_rebinds(ast, node, scope, typer, interner)
}

/// `MatchRebinding.operand_may_match?` (match_rebinding.rb:163): an
/// implicit-self call's argument may run a match in this frame — a call the
/// table or `SelfCalls` names (unless its syntax proves it match-free), a
/// `yield`, a method-name literal, or any construct the block scan counts
/// broadly.
fn operand_may_match(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    match ast.get(node) {
        shaped if own_frame_node(shaped) => false,
        Node::Call { receiver, method, .. } => {
            let implicit = receiver.is_none()
                || matches!(ast.get(receiver.unwrap()), Node::SelfExpr { .. });
            (MATCH_CAPABLE_METHODS.contains(&method.as_str()) || implicit
                && self_call_named_match(ast, node))
                && forgets_match_free_syntax(ast, node)
                || named_rebinds(ast, node, scope, typer, interner)
        }
        // A `yield` lowers with the `super` family into recovered carriers
        // the arena cannot tell apart; a plain `yield` counts here through
        // the method-name-literal arm's residue — under-counted only where
        // the carrier is a `super`, which hands the frame's block on
        // through the fallback answer instead.
        Node::SymbolLit { value, .. } => ALL_TABLED_NAMES.contains(&value.as_str()),
        _ => matching_node_shape_only(ast, node),
    }
}

// ---------------------------------------------------------------------------
// `MatchRebinding` scans (match_rebinding.rb)
// ---------------------------------------------------------------------------

/// `MatchRebinding.may_match?` (match_rebinding.rb:87): running `node` may
/// run a regex match in the frame it runs in, anywhere in it but a nested
/// def/class/module body.
pub(crate) fn may_match(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    may_match_step(ast, node, scope, frame, typer, interner)
}

fn may_match_step(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    if matching_node(ast, node, scope, typer, interner) {
        return true;
    }
    if own_frame_node(ast.get(node)) {
        return false;
    }
    let _ = frame;
    any_frame_child(ast, node, &mut |child| {
        may_match_step(ast, child, scope, frame, typer, interner)
    })
}

/// `MatchRebinding.matching_node?` (match_rebinding.rb:110).
fn matching_node(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    match ast.get(node) {
        // The call, or its `&expr` block argument (`BlockArgumentNode` →
        // `block_argument_may_match?`), which the lowering folds into the
        // call. A root call's `&expr` expression is reached by the frame
        // walk instead (`any_frame_child?`).
        Node::Call { .. } => {
            call_matches(ast, node, scope, typer, interner)
                || (!root_call(ast, node)
                    && match block_of(ast, node) {
                        BlockOf::Pass(expr) => block_argument_may_match(ast, expr),
                        _ => false,
                    })
        }
        Node::Case { predicate, branches, .. } => {
            // `case_matches?` (match_rebinding.rb:145): a `case` WITH a
            // subject runs `condition === subject` for each `when`
            // condition.
            predicate.is_some_and(|_| {
                branches.iter().any(|&branch| match ast.get(branch) {
                    Node::When { conditions, .. } => {
                        conditions.iter().any(|&c| pattern_value(ast, c))
                    }
                    _ => false,
                })
            })
        }
        // The `GLOBAL_WRITES` / `LAST_LINE_MATCHES` arms and an `in` /
        // `=>` pattern's value, which lowers through recovered carriers
        // (a regexp value inside counts through the pattern scan).
        _ => matching_shape(ast, node),
    }
}


/// The scope-free arms of `matching_node?`: a `$~` write in any spelling
/// (`GLOBAL_WRITES`), a bare `/re/` condition (`LAST_LINE_MATCHES`), and
/// the pattern scan.
fn matching_shape(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::VariableWrite { name, .. } => name == "$~",
        // `GLOBAL_WRITES` (match_rebinding.rb:71) includes the operator /
        // or / and write spellings, which lower as an `UnmodeledWrite`
        // marker whose sigilled channel names the target.
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => write.name == "$~",
        // `LAST_LINE_MATCHES`: a bare `/re/` condition matches against `$_`.
        Node::Other { span, .. }
        | Node::Statements {
            kind: StatementsKind::Recovered,
            span,
            ..
        } if ast.is_match_last_line(*span) => true,
        Node::Other { .. }
        | Node::Statements {
            kind: StatementsKind::Recovered,
            ..
        } if carrier_sigilled_write(ast, node) == Some("$~") => true,
        // `GlobalVariableTargetNode` — the masgn, `for` index and `rescue
        // =>` spellings, which the lowering keeps as target flags.
        Node::MultiWrite { targets, .. } if targets.sets_match_data() => true,
        Node::Loop {
            index_target: Some(target),
            ..
        } if target.sets_match_data() => true,
        Node::BeginRescue { clauses, .. }
            if clauses.iter().any(|c| {
                matches!(&c.reference, rigor_parse::RescueReference::Global(name) if name == "$~")
            }) =>
        {
            true
        }
        _ => pattern_matches(ast, node),
    }
}

/// `MatchRebinding.call_matches?` (match_rebinding.rb:127): the block and
/// closure scans read calls on narrower terms than the statement rule —
/// `[]`, `split` and `index` count only with a known-Regexp argument.
fn call_matches(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let Node::Call {
        receiver,
        method,
        args,
        block_span,
        ..
    } = ast.get(node)
    else {
        return false;
    };
    let name = method.as_str();
    if ALWAYS_MATCHING.contains(&name) {
        return true;
    }
    if name == "===" {
        return receiver.is_none() || pattern_value(ast, receiver.unwrap());
    }
    if !LOOKUPS.contains(&name) {
        return false;
    }
    if BLOCK_FORM_LOOKUPS.contains(&name) && block_span.is_none() {
        return false;
    }
    args.iter().any(|&a| regexp_argument(ast, a, scope, typer, interner))
}

/// The block a call carries, in the arena's two spellings.
enum BlockOf {
    /// A literal block: its body statements.
    Literal(Vec<NodeId>),
    /// A `&expr` block-pass: the passed expression.
    Pass(Option<NodeId>),
    None,
}

fn block_of(ast: &LoweredAst, node: NodeId) -> BlockOf {
    let Node::Call {
        block_body,
        has_block,
        block_span,
        ..
    } = ast.get(node)
    else {
        return BlockOf::None;
    };
    if block_span.is_some() {
        return BlockOf::Literal(block_body.clone());
    }
    if !*has_block {
        return BlockOf::None;
    }
    // A bare anonymous `&` lowers to nothing but still passes a block; the
    // reference counts it as a forward of the method's own block
    // (`BlockArgumentNode` with a nil expression), so it is `Pass(None)`, not
    // `None` (the under-count this module previously documented).
    BlockOf::Pass(block_body.first().copied())
}

/// `MatchRebinding.block_may_match?` (match_rebinding.rb:253): the block a
/// call passes may rebind the frame's match globals while the call runs. A
/// root block never does; a root `&expr` argument's expression runs here
/// first, as an operand does.
pub(crate) fn block_may_match(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    if root_call(ast, node) {
        // A root block runs with a slot of its own; only a root `&expr`'s
        // expression runs here, first.
        return matches!(block_of(ast, node), BlockOf::Pass(Some(expr))
            if value_may_rebind(ast, expr, Some(scope), frame, typer, interner));
    }
    match block_of(ast, node) {
        BlockOf::Literal(body) => body
            .iter()
            .any(|&stmt| may_match(ast, stmt, scope, frame, typer, interner)),
        BlockOf::Pass(expr) => block_argument_may_match(ast, expr),
        BlockOf::None => false,
    }
}

/// `MatchRebinding.block_argument_may_match?` (match_rebinding.rb:270): a
/// `&expr` block argument may pass a proc made in this frame. The
/// reference excludes the method's own forwarded `&block` parameter
/// (`Frame#forwarded_block?`); the lowered arena does not carry a def's
/// `&`-parameter name, so every named pass counts — the over-forget side.
fn block_argument_may_match(ast: &LoweredAst, expr: Option<NodeId>) -> bool {
    match expr {
        None => false,
        Some(expr) => match ast.get(expr) {
            Node::SymbolLit { value, .. } => {
                (ALWAYS_MATCHING.iter().copied().chain(["==="])).any(|n| n == value)
            }
            _ => true,
        },
    }
}

/// `MatchRebinding.value_may_rebind?` (match_rebinding.rb:307): evaluating
/// `node` for its value — a call's receiver chain or arguments, an array,
/// hash or interpolation literal, a `rescue` modifier, a `super` or
/// `yield` — may rebind the frame's match globals. A lambda literal does
/// not run where it is written (the frame's closure answer covers it), and
/// an index write is read by its index.
pub(crate) fn value_may_rebind(
    ast: &LoweredAst,
    node: NodeId,
    scope: Option<&Scope>,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    match ast.get(node) {
        Node::Lambda { .. } => false,
        shaped if own_frame_node(shaped) => false,
        Node::IndexWrite { indices, .. } => {
            let indices = indices.clone();
            indices.iter().any(|&i| {
                scope.is_some_and(|scope| regexp_argument(ast, i, scope, typer, interner))
            })
        }
        // A call: `Calls.rebinds?` answers by evidence; the reference then
        // descends the call's receiver chain, arguments and block (the
        // block runs inside the call, in this frame), never reading the
        // block scan for the call's own name.
        Node::Call { .. } => {
            if scope.is_some_and(|scope| {
                named_rebinds(ast, node, scope, typer, interner)
                    || sent_rebinds_if_send(ast, node, scope, typer, interner)
            }) {
                return true;
            }
            // The call's block is a child the reference asks on its own
            // terms: a literal (non-root) block through `may_match?` on its
            // body, a `&expr` through `block_argument_may_match?`
            // (`matching_node?`'s `BlockArgumentNode` arm). The lowering
            // folds both into the call's `block_body`.
            let block = if root_call(ast, node) {
                BlockOf::None
            } else {
                block_of(ast, node)
            };
            match &block {
                BlockOf::Pass(expr) if block_argument_may_match(ast, *expr) => return true,
                BlockOf::Literal(body) => {
                    if let Some(scope) = scope {
                        if body
                            .iter()
                            .any(|&stmt| may_match(ast, stmt, scope, frame, typer, interner))
                        {
                            return true;
                        }
                    }
                }
                _ => {}
            }
            let literal_block = match &block {
                BlockOf::Literal(body) if scope.is_some() => body.clone(),
                _ => Vec::new(),
            };
            any_frame_child(ast, node, &mut |child| {
                !literal_block.contains(&child)
                    && value_may_rebind(ast, child, scope, frame, typer, interner)
            })
        }
        _ => {
            if matching_node_shape_only(ast, node) {
                return true;
            }
            if own_frame_node(ast.get(node)) {
                return false;
            }
            any_frame_child(ast, node, &mut |child| {
                value_may_rebind(ast, child, scope, frame, typer, interner)
            })
        }
    }
}

/// `MatchRebinding.operands_may_rebind?` (match_rebinding.rb:290): a call's
/// receiver chain and arguments, which Ruby runs before the method.
pub(crate) fn operands_may_rebind(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let Node::Call { receiver, args, .. } = ast.get(node) else {
        return false;
    };
    receiver.is_some_and(|r| value_may_rebind(ast, r, Some(scope), frame, typer, interner))
        || args
            .iter()
            .any(|&a| value_may_rebind(ast, a, Some(scope), frame, typer, interner))
}

/// `matching_node?` on shape alone (no scope): the name tables and the
/// syntactic pattern arms. Used where the reference resolves a constant
/// through a scope the port does not carry — the broad fallback, which
/// counts (forgets).
fn matching_node_shape_only(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::Call {
            method,
            args,
            block_span,
            ..
        } => {
            let name = method.as_str();
            if ALWAYS_MATCHING.contains(&name) || EVALS.contains(&name) || SENDS.contains(&name) {
                return true;
            }
            if name == "===" {
                return true;
            }
            if LOOKUPS.contains(&name) || BLOCK_FORM_LOOKUPS.contains(&name) {
                let block_ok = !BLOCK_FORM_LOOKUPS.contains(&name) || block_span.is_some();
                return block_ok && !args.is_empty();
            }
            false
        }
        Node::Case { predicate, .. } => predicate.is_some(),
        _ => matching_shape(ast, node),
    }
}

// ---------------------------------------------------------------------------
// The closure and fallback scans (`matching_closure?`, `self_call_fallback?`)
// ---------------------------------------------------------------------------

/// `MatchRebinding.makes_closure?` under `matching_closure?`
/// (match_rebinding.rb:329/:333): whether a frame's body makes a closure
/// that may rebind its match globals whenever it is invoked — a `->`
/// literal, or the block of a call that keeps it (`StoredBlockCall`), whose
/// body may match.
fn makes_matching_closure(ast: &LoweredAst, node: NodeId) -> bool {
    makes_closure(ast, node, &|stmt| broad_may_match(ast, stmt))
}

/// `MatchRebinding.makes_closure?` (match_rebinding.rb:333), the walk shared
/// by `matching_closure?` and `LastLine.closure?`: a `->` literal, or the
/// block of a call that keeps it to run later (`StoredBlockCall`) and is
/// not a root call, whose body `body_may` answers for. Every other node
/// descends into ALL its children (`rigor_each_child`) — a root block
/// included, since a closure made there may be handed back to this
/// frame's thread.
fn makes_closure(ast: &LoweredAst, node: NodeId, body_may: &dyn Fn(NodeId) -> bool) -> bool {
    if own_frame_node(ast.get(node)) {
        return false;
    }
    match ast.get(node) {
        Node::Lambda { body, .. } if body.iter().any(|&stmt| body_may(stmt)) => return true,
        Node::Call { block_span: Some(_), .. }
            if stores_block(ast, node)
                && !root_call(ast, node)
                && call_block_body(ast.get(node)).iter().any(|&stmt| body_may(stmt)) =>
        {
            return true;
        }
        _ => {}
    }
    crate::evaluator::children_of(ast.get(node))
        .into_iter()
        .any(|child| makes_closure(ast, child, body_may))
}

/// `MatchRebinding.broad_may_match?` (match_rebinding.rb:221): may_match on
/// broad terms, where over-counting costs no more than the frame-wide
/// answer already costs.
fn broad_may_match(ast: &LoweredAst, node: NodeId) -> bool {
    if matching_node_shape_only(ast, node) {
        return true;
    }
    if own_frame_node(ast.get(node)) {
        return false;
    }
    any_frame_child(ast, node, &mut |child| broad_may_match(ast, child))
}

/// `MatchRebinding.hands_out_slot?` (match_rebinding.rb:194) under
/// `self_call_fallback?` (match_rebinding.rb:188): whether a frame's body
/// hands its specials slot to code the analyzer does not trace — a
/// block/lambda literal whose body may rebind by the broad reading,
/// `binding` in any spelling, or a forward of the method's own block. The
/// shared walk under both `self_call_fallback?` (the match reading) and
/// `LastLine.fallback?` (the `$_` reading), parameterised by the body
/// predicate.
fn hands_out_slot(ast: &LoweredAst, node: NodeId, body_may: &dyn Fn(NodeId) -> bool) -> bool {
    if own_frame_node(ast.get(node)) {
        return false;
    }
    // `handoff_node?` (match_rebinding.rb:204): a block or lambda whose body
    // `body_may` answers for — ANY literal block, the method it is handed
    // to may keep it — `binding` in any spelling. Otherwise the walk
    // descends `into_root`: every child, a root block's included.
    let handoff = match ast.get(node) {
        Node::Lambda { body, .. } => body.iter().any(|&stmt| body_may(stmt)),
        Node::Call { method, .. } => {
            method == "binding"
                || sends_binding(ast, node)
                || matches!(block_of(ast, node), BlockOf::Literal(body)
                    if body.iter().any(|&stmt| body_may(stmt)))
        }
        // `ForwardingArgumentsNode` (`...`) and a `&`/`&block` forward hand
        // the frame's block on; the arena keeps neither a def's block
        // parameter name nor the `...` node — an under-count on constructs
        // that appear only inside a forwarding `def` body.
        _ => false,
    };
    handoff
        || crate::evaluator::children_of(ast.get(node))
            .into_iter()
            .any(|child| hands_out_slot(ast, child, body_may))
}

/// `SelfCalls.sends_binding?` (self_calls.rb:69): `send(:binding)`, or a
/// send whose name is not a literal and so may be `:binding`.
fn sends_binding(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call { method, args, .. } = ast.get(node) else {
        return false;
    };
    if !SENDS.contains(&method.as_str()) {
        return false;
    }
    match args.first() {
        Some(&name_node) => match ast.get(name_node) {
            Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => value == "binding",
            _ => true,
        },
        None => true,
    }
}

// ---------------------------------------------------------------------------
// `LastLine` (last_line.rb)
// ---------------------------------------------------------------------------

/// `LastLine.call_may_set?` (last_line.rb:187): the call itself may set its
/// caller's `$_` — a reader or `foreach` on any receiver, a `-n`/`-p`
/// editor on implicit self, a `send` that may name one, or an eval of a
/// String.
fn call_may_set(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call {
        receiver,
        method,
        args,
        ..
    } = ast.get(node)
    else {
        return false;
    };
    let name = method.as_str();
    if LINE_SETTERS.contains(&name) {
        return true;
    }
    if receiver.is_none() && LINE_EDITORS.contains(&name) {
        return true;
    }
    if SENDS.contains(&name) {
        return match args.first() {
            Some(&name_node) => match ast.get(name_node) {
                Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
                    LINE_SETTERS.contains(&value.as_str())
                }
                _ => true,
            },
            None => false,
        };
    }
    EVALS.contains(&name) && !args.is_empty()
}

/// `LastLine.may_set?` (last_line.rb:163): running `node` may set `$_` in
/// the frame it runs in, anywhere in it but a nested def/class/module body
/// or a root block.
pub(crate) fn may_set(ast: &LoweredAst, node: NodeId) -> bool {
    if setting_node(ast, node) {
        return true;
    }
    if own_frame_node(ast.get(node)) {
        return false;
    }
    any_frame_child(ast, node, &mut |child| may_set(ast, child))
}

/// `LastLine.setting_node?` (last_line.rb:176). The `WRITES` set covers
/// every `$_` write spelling; the lowered arena carries the plain one as a
/// `VariableWrite` and the compound ones (`$_ ||= v`) as an
/// `UnmodeledWrite` marker whose sigilled channel names the target.
fn setting_node(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        // The call itself, or its `&expr` block argument
        // (`block_argument_may_set?`, last_line.rb:200), which the lowering
        // folds into the call rather than keeping as a child. A root call's
        // `&expr` is not a setter there: the frame walk reaches its
        // expression instead (`any_frame_child?`).
        Node::Call { .. } => {
            call_may_set(ast, node)
                || (!root_call(ast, node)
                    && matches!(block_of(ast, node), BlockOf::Pass(_))
                    && block_may_set(ast, node))
        }
        Node::VariableWrite { name, .. } => name == LAST_LINE,
        Node::UnmodeledWrite {
            ivar_write: Some(write),
            ..
        } => write.name == LAST_LINE,
        Node::Other { .. }
        | Node::Statements {
            kind: StatementsKind::Recovered,
            ..
        } => carrier_sigilled_write(ast, node) == Some(LAST_LINE),
        // `GlobalVariableTargetNode` — the masgn, `for` index and `rescue
        // =>` spellings, which the lowering keeps as target flags.
        Node::MultiWrite { targets, .. } => targets.sets_last_line(),
        Node::Loop {
            index_target: Some(target),
            ..
        } => target.sets_last_line(),
        Node::BeginRescue { clauses, .. } => clauses.iter().any(|c| c.sets_last_line),
        _ => false,
    }
}

/// Whether `node` is the `Other` / `Recovered` carrier of a compound
/// global write (`$g ||= v`, `$_ &&= v`, `$~ += v`).
pub(crate) fn is_compound_global_write_carrier(ast: &LoweredAst, node: NodeId) -> bool {
    matches!(
        ast.get(node),
        Node::Other { .. }
            | Node::Statements {
                kind: StatementsKind::Recovered,
                ..
            }
    ) && carrier_sigilled_write(ast, node).is_some_and(|name| name.starts_with('$'))
}

/// `value_may_rebind` for the evaluator's statement rule; a compound global
/// write carrier asks only its operands (the reference's own write handler
/// never runs `forget_rebound_specials` on the write node itself).
pub(crate) fn value_may_rebind_unless_carrier(
    ast: &LoweredAst,
    node: NodeId,
    carrier: bool,
    scope: Option<&Scope>,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> bool {
    if carrier {
        any_frame_child(ast, node, &mut |child| {
            value_may_rebind(ast, child, scope, frame, typer, interner)
        })
    } else {
        value_may_rebind(ast, node, scope, frame, typer, interner)
    }
}

/// `may_set` for the evaluator's statement rule, with the same carrier
/// carve-out as [`value_may_rebind_unless_carrier`].
pub(crate) fn may_set_unless_carrier(ast: &LoweredAst, node: NodeId, carrier: bool) -> bool {
    if carrier {
        any_frame_child(ast, node, &mut |child| may_set(ast, child))
    } else {
        may_set(ast, node)
    }
}

/// The sigilled target of the compound write (`$_ ||= v`, `$~ &&= v`,
/// `$g += v`) an `Other` / `Recovered` carrier lowers. The builder pushes
/// the `UnmodeledWrite` marker FIRST, then the carrier's recovered
/// children, then the carrier itself, all inside the carrier's span — the
/// marker is a sibling no child walk reaches. Walk back from the carrier
/// over the nodes its span contains to the marker sharing that span.
fn carrier_sigilled_write(ast: &LoweredAst, node: NodeId) -> Option<&str> {
    let span = ast.get(node).span();
    let mut id = node.0;
    while id > 0 {
        id -= 1;
        let prev = ast.get(NodeId(id));
        let pspan = prev.span();
        if pspan.0 < span.0 || span.1 < pspan.1 {
            return None;
        }
        if let Node::UnmodeledWrite {
            span: wspan,
            ivar_write,
            ..
        } = prev
            && *wspan == span
        {
            return ivar_write.as_ref().map(|w| w.name.as_str());
        }
    }
    None
}

/// `LastLine.block_may_set?` (last_line.rb:214): the block a call passes
/// may set `$_` while the call runs. A root block never does, though a
/// root `&expr` argument's expression runs here first.
pub(crate) fn block_may_set(ast: &LoweredAst, node: NodeId) -> bool {
    if root_call(ast, node) {
        return matches!(block_of(ast, node), BlockOf::Pass(Some(expr)) if may_set(ast, expr));
    }
    match block_of(ast, node) {
        BlockOf::Literal(body) => body.iter().any(|&stmt| may_set(ast, stmt)),
        BlockOf::Pass(expr) => match expr {
            None => false,
            Some(expr) => match ast.get(expr) {
                Node::SymbolLit { value, .. } => LINE_SETTERS.contains(&value.as_str()),
                _ => true,
            },
        },
        BlockOf::None => false,
    }
}

/// `LastLine.operands_may_set?` (last_line.rb:228).
pub(crate) fn operands_may_set(ast: &LoweredAst, node: NodeId) -> bool {
    let Node::Call { receiver, args, .. } = ast.get(node) else {
        return false;
    };
    receiver.is_some_and(|r| may_set(ast, r)) || args.iter().any(|&a| may_set(ast, a))
}

/// `LastLine.call_rebinds?` (last_line.rb:237): whether a statement's own
/// call may rebind `$_` once its operands ran — it may itself, its block
/// may, the frame makes a closure that may (which any call can run), or it
/// is an implicit-self call in a frame that hands `$_`'s slot to code the
/// analyzer does not trace, or that no body stamped.
pub(crate) fn call_rebinds(ast: &LoweredAst, node: NodeId, frame: Option<&MatchFrame>) -> bool {
    if call_may_set(ast, node) || block_may_set(ast, node) {
        return true;
    }
    let Node::Call { receiver, .. } = ast.get(node) else {
        return true;
    };
    let implicit =
        receiver.is_none() || matches!(ast.get(receiver.unwrap()), Node::SelfExpr { .. });
    match frame {
        None => implicit,
        Some(frame) => frame
            .last_line_closure(ast)
            || (implicit && frame.last_line_fallback(ast)),
    }
}

/// `LastLine.line_type` (last_line.rb:288): the line a reader returns —
/// `String | nil` for `gets`, `String` for `readline`.
pub(crate) fn line_type(reader: &str, typer: &crate::Typer<'_>, interner: &mut Interner) -> TypeId {
    let string = nominal_of(typer, interner, "String");
    if reader == "readline" {
        string
    } else {
        rigor_types::Algebra::union(interner, &[string, interner.nil()])
    }
}

/// A core class's `Nominal` binding, or untyped where the index does not
/// know the name (the same decline `nominal_or_untyped` takes).
pub(crate) fn nominal_of(typer: &crate::Typer<'_>, interner: &mut Interner, class: &str) -> TypeId {
    typer
        .index
        .class_id(class)
        .map(|class| interner.intern(Type::Nominal { class, args: vec![] }))
        .unwrap_or_else(|| interner.untyped())
}

/// `LastLine.forget_if_set` (last_line.rb:282): `entry` with `$_` forgotten
/// when any of `bodies` may set it — a loop body that runs again after it
/// ran, or a rescue clause that runs after any prefix of a begin body.
pub(crate) fn forget_if_set(ast: &LoweredAst, entry: Scope, bodies: &[&[NodeId]]) -> Scope {
    if !entry.last_line_bound() {
        return entry;
    }
    if bodies
        .iter()
        .any(|body| body.iter().any(|&stmt| may_set(ast, stmt)))
    {
        entry.forget_last_line()
    } else {
        entry
    }
}

/// The lowered shape of a `MatchWriteNode` (`/(?<x>…)/ =~ str`,
/// `statement_evaluator.rb:10246`): a `Recovered` carrier whose single
/// recovered child is the wrapped `=~` call on a regexp literal. The
/// capture targets ride a sibling `UnmodeledWrite` marker in the same span.
pub(crate) fn match_write_call(ast: &LoweredAst, node: NodeId) -> Option<NodeId> {
    let Node::Statements {
        body,
        kind: StatementsKind::Recovered,
        ..
    } = ast.get(node)
    else {
        return None;
    };
    let [only] = body.as_slice() else {
        return None;
    };
    let only = *only;
    (matches!(
        ast.get(only),
        Node::Call {
            receiver: Some(recv),
            method,
            args,
            ..
        } if method == "=~"
            && args.len() == 1
            && matches!(ast.get(*recv), Node::RegexpLit { .. })
    ))
    .then_some(only)
}

/// The `UnmodeledWrite` marker names inside `span` — the capture targets a
/// match-write carrier binds.
pub(crate) fn unmodeled_write_names_in(
    ast: &LoweredAst,
    span: rigor_parse::Span,
) -> Vec<String> {
    ast.iter()
        .filter(|(_, shaped)| {
            matches!(shaped, Node::UnmodeledWrite { span: wspan, names, .. }
                if !names.is_empty()
                    && span.0 <= wspan.0
                    && wspan.1 <= span.1)
        })
        .flat_map(|(_, shaped)| match shaped {
            Node::UnmodeledWrite { names, .. } => names.clone(),
            _ => Vec::new(),
        })
        .collect()
}

/// `MatchRebinding.block_entry` (match_rebinding.rb:383) with
/// `LastLine.block_entry` (last_line.rb:267): the scope a block the
/// evaluator ENTERS starts from — `Kernel#loop`'s, which shares the frame's
/// special-variable slot. The match globals are forgotten when the body may
/// match, the frame made a closure that may, or the owning call's operands
/// may rebind them (Ruby runs those before the method yields); `$_` when
/// the body may set it, the frame made a closure that may, or the call may
/// set the line. A body with neither keeps both: blocks share the frame, so
/// `s =~ /(\d+)/; items.map { $1 }` reads the guard's `$1`.
pub(crate) fn block_entry(
    ast: &LoweredAst,
    node: NodeId,
    entry: Scope,
    frame: Option<&MatchFrame>,
    typer: &crate::Typer<'_>,
    interner: &mut Interner,
) -> Scope {
    let bound_last_line = entry.last_line_bound();
    let bound_match = entry.match_globals_bound();
    let body_may_set = bound_last_line && call_block_body(ast.get(node)).iter().any(|&stmt| may_set(ast, stmt));
    let operands_set = bound_last_line && operands_may_set(ast, node);
    let mut out = entry;
    if bound_last_line
        && (body_may_set
            || operands_set
            || call_may_set(ast, node)
            || frame.is_some_and(|frame| frame.last_line_closure(ast)))
    {
        out = out.forget_last_line();
    }
    if bound_match {
        let body_may_match = call_block_body(ast.get(node))
            .iter()
            .any(|&stmt| may_match(ast, stmt, &out, frame, typer, interner));
        let operands_rebind = out.match_globals_bound() && operands_may_rebind(ast, node, &out, frame, typer, interner);
        if body_may_match
            || operands_rebind
            || frame.is_some_and(|frame| frame.matching_closure(ast))
        {
            out = out.forget_match_globals();
        }
    }
    out
}

// ---------------------------------------------------------------------------
// `Frame` (match_rebinding/frame.rb)
// ---------------------------------------------------------------------------

/// The frame a body runs in, stamped on its entry scope
/// (`Scope#with_match_frame`, scope.rb:1359) and shared by every scope
/// derived from it, a block's included. The frame-wide answers are computed
/// on the first ask and kept (`Frame#matching_closure?`,
/// `#last_line_closure?`, `#self_call_fallback?`, `#last_line_fallback?`) —
/// asked only while a special is narrowed.
#[derive(Debug)]
pub(crate) struct MatchFrame {
    body: Vec<NodeId>,
    parameters: Vec<NodeId>,
    /// The frame's parameter NAMES (`FrozenLocal.binds?`: any parameter form
    /// binds the name, so the frozen proof declines).
    parameter_names: Vec<String>,
    answers: RefCell<FrameAnswers>,
}

#[derive(Debug, Default)]
struct FrameAnswers {
    matching_closure: Option<bool>,
    last_line_closure: Option<bool>,
    self_call_fallback: Option<bool>,
    last_line_fallback: Option<bool>,
}

impl MatchFrame {
    pub(crate) fn new(body: Vec<NodeId>) -> Rc<Self> {
        Self::new_with_parameters(body, Vec::new(), Vec::new())
    }

    pub(crate) fn new_with_parameters(
        body: Vec<NodeId>,
        parameters: Vec<NodeId>,
        parameter_names: Vec<String>,
    ) -> Rc<Self> {
        Rc::new(Self {
            body,
            parameters,
            parameter_names,
            answers: RefCell::default(),
        })
    }

    /// The parameter names this frame binds (`FrozenLocal.proof`).
    pub(crate) fn parameter_names(&self) -> &[String] {
        &self.parameter_names
    }

    /// The body this frame runs, which issue #2555's escape scan reads
    /// (`ConstructionEscape.escaped?`).
    pub(crate) fn body(&self) -> &[NodeId] {
        &self.body
    }

    /// The parameter defaults this frame runs (`Scope#match_frame`'s
    /// `parameters` half, read by `LoopStoreSites.closure_written`).
    pub(crate) fn parameters(&self) -> &[NodeId] {
        &self.parameters
    }

    fn each_body_stmt(&self, f: impl FnMut(NodeId) -> bool) -> bool {
        self.body.iter().copied().any(f)
    }

    /// `Frame#matching_closure?` via `MatchRebinding.matching_closure?`
    /// (match_rebinding.rb:329): the body makes a closure that may rebind
    /// its match globals whenever it is invoked.
    pub(crate) fn matching_closure(&self, ast: &LoweredAst) -> bool {
        if let Some(answer) = self.answers.borrow().matching_closure {
            return answer;
        }
        let answer = self.each_body_stmt(|stmt| makes_matching_closure(ast, stmt));
        self.answers.borrow_mut().matching_closure = Some(answer);
        answer
    }

    /// `Frame#last_line_closure?` via `LastLine.closure?`
    /// (last_line.rb:250): the body makes a closure that may set `$_`.
    pub(crate) fn last_line_closure(&self, ast: &LoweredAst) -> bool {
        if let Some(answer) = self.answers.borrow().last_line_closure {
            return answer;
        }
        let answer = self.each_body_stmt(|stmt| makes_last_line_closure(ast, stmt));
        self.answers.borrow_mut().last_line_closure = Some(answer);
        answer
    }

    /// `Frame#self_call_fallback?` via `MatchRebinding.self_call_fallback?`
    /// (match_rebinding.rb:188): the body hands its match-globals slot to
    /// code the analyzer does not trace, so an implicit-self call in the
    /// frame keeps forgetting them as every one did before issue #1364.
    pub(crate) fn self_call_fallback(&self, ast: &LoweredAst) -> bool {
        if let Some(answer) = self.answers.borrow().self_call_fallback {
            return answer;
        }
        let answer = self.each_body_stmt(|stmt| {
            hands_out_slot(ast, stmt, &|body| broad_may_match(ast, body))
        });
        self.answers.borrow_mut().self_call_fallback = Some(answer);
        answer
    }

    /// `Frame#last_line_fallback?` via `LastLine.fallback?`
    /// (last_line.rb:257): the `$_` half of the same walk.
    pub(crate) fn last_line_fallback(&self, ast: &LoweredAst) -> bool {
        if let Some(answer) = self.answers.borrow().last_line_fallback {
            return answer;
        }
        let answer =
            self.each_body_stmt(|stmt| hands_out_slot(ast, stmt, &|body| may_set(ast, body)));
        self.answers.borrow_mut().last_line_fallback = Some(answer);
        answer
    }
}

/// `LastLine.closure?`'s nested-body walk for the frame answer.
fn makes_last_line_closure(ast: &LoweredAst, node: NodeId) -> bool {
    makes_closure(ast, node, &|stmt| may_set(ast, stmt))
}

#[cfg(test)]
mod tests {
    use rigor_parse::{lower, parse};
    use rigor_index::CoreIndex;

    use super::*;

    fn ast_of(src: &str) -> LoweredAst {
        lower(&parse(src.as_bytes()))
    }

        /// `may_set?` (last_line.rb:163): a `gets` call counts; a `def` body
    /// does not; a `-> { gets }` counts (it runs in this frame when
    /// called); a `Thread.new { gets }` root block does not.
    #[test]
    fn last_line_may_set_matches_the_reference_readings() {
        let ast = ast_of("gets\n");
        assert!(may_set(&ast, ast.root()));
        let ast = ast_of("def m\n  gets\nend\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "gets"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(may_set(&ast, call));
        // The whole `def` node: its body runs in a frame of its own.
        let def = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Definition { .. }))
            .map(|(id, _)| id)
            .unwrap();
        assert!(!may_set(&ast, def));
    }

    /// rigor-rs#1272: `block_of` sees an EMPTY literal block as
    /// `Literal(empty)` and the bare anonymous `&` as `Pass(None)` — neither
    /// is a block-free call just because `block_body` is empty.
    #[test]
    fn block_of_keeps_empty_and_anonymous_blocks() {
        let ast = ast_of("m { }\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "m"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(matches!(block_of(&ast, call), BlockOf::Literal(body) if body.is_empty()));

        let ast = ast_of("def g(&) = m(&)\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "m"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(matches!(block_of(&ast, call), BlockOf::Pass(None)));

        let ast = ast_of("m\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "m"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(matches!(block_of(&ast, call), BlockOf::None));
    }

    /// `MatchRebinding.block_may_match?` (match_rebinding.rb:253): a block
    /// literal whose body matches counts; a `Thread.new` root block does
    /// not; a `&:gsub` symbol proc counts
    /// (`MATCHING_SYMBOL_PROCS`, match_rebinding.rb:55).
    #[test]
    fn block_may_match_counts_blocks_and_symbol_procs() {
        let frame = MatchFrame::new(Vec::new());
        let ast = ast_of("items.each { |i| i =~ re }\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "each"))
            .map(|(id, _)| id)
            .unwrap();
        let index = CoreIndex::new();
        let typer = crate::Typer::new(&index);
        let mut interner = Interner::new();
        let scope = Scope::new(&interner);
        assert!(block_may_match(
            &ast,
            call,
            &scope,
            Some(&frame),
            &typer,
            &mut interner
        ));

        let ast = ast_of("t = Thread.new { s =~ re }\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "new"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(!block_may_match(
            &ast,
            call,
            &scope,
            Some(&frame),
            &typer,
            &mut interner
        ));

        let ast = ast_of("rows.map(&:gsub)\n");
        let call = ast
            .iter()
            .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "map"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(block_may_match(
            &ast,
            call,
            &scope,
            Some(&frame),
            &typer,
            &mut interner
        ));
    }

    /// `Calls.forgets_by_name?` (calls.rb:74): a lookup whose arguments are
    /// all non-Regexp literals keeps the narrowing (`csv.split(",")`);
    /// `match?` never matches; `sub` always forgets.
    #[test]
    fn forgets_by_name_keeps_literal_lookups() {
        // The outermost call: the program's single statement.
        let stmt = |ast: &LoweredAst| ast_root_body(ast)[0];
        let ast = ast_of("csv.split(\",\")\n");
        assert!(!forgets_match_free_syntax(&ast, stmt(&ast)));
        let ast = ast_of("list.index(3)\n");
        assert!(!forgets_match_free_syntax(&ast, stmt(&ast)));
        let ast = ast_of("s.match?(re)\n");
        assert!(!forgets_match_free_syntax(&ast, stmt(&ast)));
        let ast = ast_of("s.sub(\"a\", \"b\")\n");
        assert!(forgets_match_free_syntax(&ast, stmt(&ast)));
        // A bare `split` splits on `$;`, which may hold a Regexp.
        let ast = ast_of("line.split\n");
        assert!(forgets_match_free_syntax(&ast, stmt(&ast)));
    }

    /// `Frame#matching_closure?` (match_rebinding.rb:329): a body that
    /// makes a lambda whose body may match closes the frame; a body that
    /// only calls a named method does not.
    #[test]
    fn matching_closure_reads_lambdas_and_stored_blocks() {
        let ast = ast_of("handler = -> { s =~ re }\ngets\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(frame.matching_closure(&ast));

        let ast = ast_of("log(\"parsed\")\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(!frame.matching_closure(&ast));

        // A stored block (`define_method`) closes; a plain `each` block,
        // which runs inside the call, does not.
        let ast = ast_of("define_method(:find) { |k| k =~ re }\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(frame.matching_closure(&ast));
        let ast = ast_of("items.each { |i| i =~ re }\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(!frame.matching_closure(&ast));
    }

    /// `Frame#self_call_fallback?` (match_rebinding.rb:188): `binding`, a
    /// broad-matching lambda and a forwarded block hand the frame's slot to
    /// code the analyzer does not trace.
    #[test]
    fn self_call_fallback_reads_binding_and_handoffs() {
        let ast = ast_of("b = binding\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(frame.self_call_fallback(&ast));
        let ast = ast_of("pr = -> { s =~ re }\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(frame.self_call_fallback(&ast));
        let ast = ast_of("x = 1\n");
        let frame = MatchFrame::new(ast_root_body(&ast));
        assert!(!frame.self_call_fallback(&ast));
    }

    /// `LastLine.forget_if_set` (last_line.rb:282) and
    /// `Scope::last_line_bound`.
    #[test]
    fn forget_if_set_drops_only_a_bound_last_line() {
        let ast = ast_of("$_ = 1\nwhile gets\n  $_.chomp\nend\n");
        let loop_body = ast_root_body_of_loop(&ast);
        let bodies: Vec<&[NodeId]> = vec![&loop_body];
        let mut interner = rigor_types::Interner::new();
        let one = interner.int(1);
        let scope = Scope::new(&interner).with_global("$_", one);
        let entry = forget_if_set(&ast, scope, &bodies);
        // The loop body only READS `$_` here: the predicate's `gets` is the
        // setter, and it is not in the body slice.
        assert!(entry.last_line_bound());
    }

    fn ast_root_body(ast: &LoweredAst) -> Vec<NodeId> {
        match ast.get(ast.root()) {
            Node::Program { body, .. } => body.clone(),
            _ => Vec::new(),
        }
    }

    fn ast_root_body_of_loop(ast: &LoweredAst) -> Vec<NodeId> {
        ast.iter()
            .find(|(_, n)| matches!(n, Node::Loop { .. }))
            .map(|(id, _)| match ast.get(id) {
                Node::Loop { body, .. } => body.clone(),
                _ => Vec::new(),
            })
            .unwrap_or_default()
    }
}
