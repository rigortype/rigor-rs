//! The constant-path chain traversal behind [`super::constant_path`] (the one
//! owner of the lenient / strict / rooted / `self::`-anchored rendering,
//! `reference/rigor/lib/rigor/source/constant_path.rb`) plus upstream #540's
//! constant-mutation census. The free render helpers that used to duplicate
//! that module's dispatch here were deleted by K3 (rigor-rs#622); the chain
//! stays as the single iterative walk every render shares (rigor-rs#657).

use crate::ruby_prism::{self, Node as PrismNode};

use super::constant_path;
use super::constant_string;
use super::element_mutation::ConstElementStep;

/// One site where a CONSTANT-shaped receiver is mutated — the raw material of
/// upstream #540's `collect_literal_receiver_mutations` census
/// (`lib/rigor/inference/scope_indexer.rb`), which widens a literal-shape
/// constant the file itself mutates so reads stop folding through a shape the
/// program has already outgrown.
///
/// # Why a side table
///
/// Two of the three mutating shapes are invisible in the owned arena. A plain
/// `C[i] = v` / `C.x = v` is a Prism `CallNode` and lowers to [`Node::Call`], but
/// the `Index{Or,And,Operator}Write` family (`C[i] ||= v`, `C[i] += v`) has no
/// owned variant — it falls to the [`Node::Other`] / recovered-children path,
/// which keeps the subtree reachable but erases which node was the mutated
/// RECEIVER. Giving those an owned `Call`-shaped variant would put a synthetic
/// `[]=` dispatch in front of every call rule (a new arity/undefined-method
/// surface for zero gain), so the census is collected during the lowering walk —
/// where the Prism tree is still in hand — and consumed by the SourceIndex.
///
/// The census is deliberately RAW: it names the receiver and the mutating method
/// and leaves the `SHAPE_MUTATORS` membership test (`is_shape_mutator`) to
/// `rigor-infer`, which owns those tables.
///
/// [`Node::Call`]: crate::ast::Node::Call
/// [`Node::Other`]: crate::ast::Node::Other
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstMutation {
    /// The enclosing `class`/`module` header names, outermost first, each the
    /// RENDERED path of one header (`class A::B` contributes one `"A::B"`
    /// segment — mirroring the reference's `qualified_prefix + [name]`).
    pub prefix: Vec<String>,
    /// The receiver's dotted constant name (`"C"`, `"Outer::T"`).
    pub receiver: String,
    /// `true` when the receiver was written as a `A::B` PATH (or `::A`), which
    /// the reference records as the full name only — a BARE name instead
    /// contributes every lexical-resolution candidate.
    pub receiver_is_path: bool,
    /// The mutating call's method name, or `None` when the site is a mutation
    /// unconditionally — the `Index{Or,And,Operator}Write` family and a Prism
    /// `attribute_write?` call (`C.x = v`, `C[i] = v`).
    pub method: Option<String>,
    /// `Some(steps)` when the mutated receiver is an ELEMENT of the constant,
    /// reached through a chain of single-element reads (`S[0] << "b"`,
    /// `W[0][0] = 2`, `H.fetch(:a).upcase!`) — upstream #3264's
    /// `MutatedElementCensus.path`. `receiver` names the chain's root and
    /// `steps` are outermost-first. `None` is a whole-name mutation.
    pub element_steps: Option<Vec<ConstElementStep>>,
}

/// One walk of a `ConstantPathNode` chain — the single traversal the lenient
/// render, the strict render, the `rooted`/`self_anchored` flags and the
/// lowering all share (rigor-rs#657: the recursive helpers each re-walked the
/// chain, and the recursive `format!` render made a deep class/module header
/// write O(depth²) bytes).
pub(crate) struct ConstPathChain<'pr> {
    /// The chain's `ConstantPathNode`s OUTERMOST first (`nodes[0]` is the node
    /// `collect` was given — `A::B::C`'s node, whose `name()` is `"C"`).
    pub nodes: Vec<ruby_prism::ConstantPathNode<'pr>>,
    /// The innermost non-path parent: `None` for the rooted `::A` spelling,
    /// else the chain's leftmost segment — a `ConstantReadNode` (`A::B`), a
    /// `SelfNode` (`self::A`) or a dynamic expression (`expr::A`).
    pub base: Option<PrismNode<'pr>>,
}

impl<'pr> ConstPathChain<'pr> {
    /// Walk `node`'s parent links to the chain's base. `None` when `node` is
    /// not a `ConstantPathNode` at all (the bare `ConstantReadNode` name case
    /// has no chain — callers handle it before collecting).
    pub(crate) fn collect(node: &PrismNode<'pr>) -> Option<Self> {
        let cp = node.as_constant_path_node()?;
        let mut nodes = vec![cp];
        let base = loop {
            match nodes.last().unwrap().parent() {
                Some(parent) => match parent.as_constant_path_node() {
                    Some(next) => nodes.push(next),
                    None => break Some(parent),
                },
                None => break None,
            }
        };
        Some(Self { nodes, base })
    }

    /// `Source::ConstantPath.rooted?` — `true` when the innermost path node
    /// has no parent (the `::Foo` spelling re-anchors at the top level).
    pub(crate) fn rooted(&self) -> bool {
        self.base.is_none()
    }

    /// `self_anchored_tail` — `true` when the chain's leftmost segment is
    /// `self` (`self::X`, `self::X::Y`).
    pub(crate) fn self_anchored(&self) -> bool {
        self.base.as_ref().is_some_and(|b| b.as_self_node().is_some())
    }

    /// The chain's segment names OUTERMOST last — i.e. innermost→outermost,
    /// the order the lenient join appends them (`nodes` is outermost-first,
    /// so this is `nodes` reversed). Each entry is `(segment-name, named)`:
    /// `named` is `false` for a segment `name()` cannot answer (the strict
    /// render declines the whole path on one).
    pub(crate) fn segments(&self) -> impl Iterator<Item = (String, bool)> + '_ {
        self.nodes.iter().rev().map(|cp| {
            (
                cp.name()
                    .map(|n| constant_string(n.as_slice()))
                    .unwrap_or_default(),
                cp.name().is_some(),
            )
        })
    }

    /// The lenient render — the base's own lenient head (a
    /// `ConstantReadNode`'s name, `""` for any other base, the same case
    /// dispatch the reference's `render` makes on `node.parent`,
    /// `constant_path.rb:43-46`) joined with every segment name in
    /// innermost→outermost order, `::` inserted only before a non-empty tail.
    /// `collect` flattens path parents into `nodes`, so the base is never
    /// itself a path node.
    pub(crate) fn lenient(&self) -> String {
        let mut name = match &self.base {
            None => String::new(),
            Some(b) => b
                .as_constant_read_node()
                .map(|cr| constant_string(cr.name().as_slice()))
                .unwrap_or_default(),
        };
        for (last, _) in self.segments() {
            if !name.is_empty() {
                name.push_str("::");
            }
            name.push_str(&last);
        }
        name
    }

    /// The strict render — `qualified_name_or_nil`: `None` when the base is
    /// anything but a constant read (`self`, a dynamic expression) or any
    /// segment is un-namable. A rooted chain renders its un-rooted join.
    /// `collect` guarantees the base is not a path node here, so the read
    /// check below is the whole base policy.
    pub(crate) fn strict(&self) -> Option<String> {
        let mut name = match &self.base {
            None => String::new(),
            Some(b) => {
                let cr = b.as_constant_read_node()?;
                constant_string(cr.name().as_slice())
            }
        };
        for (last, named) in self.segments() {
            if !named {
                return None;
            }
            if !name.is_empty() {
                name.push_str("::");
            }
            name.push_str(&last);
        }
        Some(name)
    }
}

/// `record_class_new_constant_decl` (`scope_indexer.rb:13196`) for the write
/// shapes the lowered AST cannot model — `Foo ||= …`, `::Foo = …`,
/// `M::Foo = …`, `M::Foo ||= …` (a plain `Foo = …` lowers to
/// `Node::ConstantWrite` and is censused on the lowered side). Returns the
/// AS-WRITTEN constant path — a leading `::` marks a rooted target — when the
/// rvalue is one of the four factory calls behind the reference's
/// `unwrap_or_guard` / `unwrap_freeze_tail` / `meta_new_constant_rvalue?`
/// (rigor-rs#672). `var::K` and `self::K` targets decline, matching
/// `meta_new_path_target_nameable?` / `self_anchored_tail`.
pub(crate) fn meta_new_write_name(node: &PrismNode<'_>) -> Option<String> {
    let (written, value) = if let Some(w) = node.as_constant_or_write_node() {
        (constant_string(w.name().as_slice()), w.value())
    } else if let Some(w) = node.as_constant_path_write_node() {
        (meta_new_path_target_name(&w.target().as_node())?, w.value())
    } else if let Some(w) = node.as_constant_path_or_write_node() {
        (meta_new_path_target_name(&w.target().as_node())?, w.value())
    } else {
        return None;
    };
    meta_new_rvalue(&written, value).then_some(written)
}

/// The as-written name of a path-write target (`M::Foo`, `::Foo`,
/// `self::Foo`) for [`meta_new_write_name`]. A `self::`-anchored tail keeps
/// its marker — the census resolves it against the enclosing `self_prefix`
/// (`meta_new_child_prefix`'s `self_anchored_tail` arm). `var::K` — a
/// dynamic base — renders nothing (`qualified_name_or_nil` declines).
fn meta_new_path_target_name(target: &PrismNode<'_>) -> Option<String> {
    if constant_path::self_anchored(target) {
        let chain = ConstPathChain::collect(target)?;
        let mut written = String::from("self");
        for (last, named) in chain.segments() {
            if !named {
                return None;
            }
            written.push_str("::");
            written.push_str(&last);
        }
        return Some(written);
    }
    let strict = constant_path::qualified_name_or_nil(target)?;
    Some(if constant_path::rooted(target) {
        format!("::{strict}")
    } else {
        strict
    })
}


/// `meta_new_rvalue` (`scope_indexer.rb:4960`): `K = K || <factory>` /
/// `K ||= K || <factory>` unwraps when the left operand re-reads the written
/// constant, then the repeated receiverful `.freeze` tail, then
/// `meta_new_constant_rvalue?` — `Class.new` / `Module.new` / `Struct.new` /
/// `Data.define` on a bare or `::`-rooted receiver. Argument-shape rules are
/// deliberately NOT checked (same looseness as the lowered-side
/// `is_meta_new_call`): an over-broad answer only ever costs coverage.
fn meta_new_rvalue(written: &str, mut value: PrismNode<'_>) -> bool {
    // `unwrap_or_guard`: `Foo ||= Foo || Struct.new(:a)` unwraps to the
    // factory only when the left operand names the constant being written.
    if let Some(or) = value.as_or_node() {
        if constant_path::qualified_name_or_nil(&or.left()).as_deref()
            == Some(written.trim_start_matches("::"))
        {
            value = or.right();
        }
    }
    // `unwrap_freeze_tail`: `freeze` must be receiverful, argument-less,
    // block-less and not `&.`.
    while let Some(c) = value.as_call_node() {
        if !(constant_string(c.name().as_slice()) == "freeze"
            && c.receiver().is_some()
            && c.arguments().is_none()
            && c.block().is_none()
            && !c.is_safe_navigation())
        {
            break;
        }
        value = c.receiver().unwrap();
    }
    let Some(call) = value.as_call_node() else {
        return false;
    };
    let Some(recv) = call.receiver() else {
        return false;
    };
    let method = constant_string(call.name().as_slice());
    META_NEW_SELECTORS
        .iter()
        .any(|&(k, m)| m == method && meta_new_receiver(&recv, k))
}

/// The class-creating factory calls a constant write's rvalue can name —
/// `META_NEW_SELECTORS`, shared with the lowered-side recogniser.
const META_NEW_SELECTORS: &[(&str, &str)] = &[
    ("Class", "new"),
    ("Module", "new"),
    ("Struct", "new"),
    ("Data", "define"),
];

/// `meta_constant_receiver?` — a bare `Struct`/`Class`/`Module`/`Data` read,
/// or the same name `::`-rooted (`::Struct.new` is a factory too); a
/// `Foo::Struct` base is a different class entirely.
/// `DeclarationWalk::Rules.meta_new_constant_rvalue?` for a call node:
/// `Class.new` / `Module.new` / `Struct.new` (member args) /
/// `Data.define` (member args), bare or `::`-rooted.
fn meta_new_constant_call(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = constant_string(call.name().as_slice());
    let Some(recv) = call.receiver() else {
        return false;
    };
    match name.as_str() {
        "new" if meta_new_receiver(&recv, "Class") || meta_new_receiver(&recv, "Module") => true,
        "new" if meta_new_receiver(&recv, "Struct") => struct_new_call_args(call),
        "define" if meta_new_receiver(&recv, "Data") => data_define_call_args(call),
        _ => false,
    }
}

fn meta_member_argument(node: &PrismNode<'_>) -> bool {
    node.as_symbol_node().is_some() || node.as_splat_node().is_some()
}

fn struct_new_call_args(call: &ruby_prism::CallNode<'_>) -> bool {
    let mut positional: Vec<PrismNode<'_>> =
        call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    if positional
        .last()
        .is_some_and(|a| a.as_keyword_hash_node().is_some())
    {
        positional.pop();
    }
    if positional.is_empty() {
        return false;
    }
    if positional
        .first()
        .is_some_and(|a| a.as_string_node().is_some())
    {
        positional.remove(0);
    }
    positional.iter().all(meta_member_argument)
}

fn data_define_call_args(call: &ruby_prism::CallNode<'_>) -> bool {
    call.arguments()
        .map(|a| a.arguments().iter().all(|n| meta_member_argument(&n)))
        .unwrap_or(true)
}

/// `DeclarationWalk::Rules.freeze_tail?` — a receiverful, argument-less,
/// block-less, non-safe-navigation `.freeze` call.
fn freeze_tail_call(call: &ruby_prism::CallNode<'_>) -> bool {
    constant_string(call.name().as_slice()) == "freeze"
        && !call.is_safe_navigation()
        && call.receiver().is_some()
        && call.arguments().is_none()
        && call.block().is_none()
}

fn meta_new_receiver(recv: &PrismNode<'_>, expected: &str) -> bool {
    if let Some(cr) = recv.as_constant_read_node() {
        return constant_string(cr.name().as_slice()) == expected;
    }
    match ConstPathChain::collect(recv) {
        Some(chain) => {
            chain.base.is_none()
                && chain.nodes.len() == 1
                && chain.nodes[0]
                    .name()
                    .is_some_and(|n| constant_string(n.as_slice()) == expected)
        }
        None => false,
    }
}

/// Upstream #540 (`fc3b8b42`) — the whole-file mutation census behind the
/// SourceIndex's two wideners, a faithful port of `ScopeIndexer`'s
/// `collect_literal_receiver_mutations` / `walk_literal_receiver_mutations` /
/// `record_literal_receiver_mutation` / `mutating_receiver_of`.
///
/// Scope-INSENSITIVE: blocks, method bodies and the top level all count; the
/// only thing tracked is the lexical `class`/`module` prefix. A NAMED
/// class/module is entered through its BODY only (its header path and
/// superclass expression are not walked) — the reference's `return` after
/// recursing into `node.body`.
///
/// Class-variable receivers (`@@table << x`) are deliberately NOT recorded: the
/// port's lowering has no cvar index to widen (`@@x` lowers to the nameless
/// [`Node::VariableRead`], already `Dynamic[top]`), so the reference's cvar half
/// is a no-op here.
///
/// [`Node::VariableRead`]: crate::ast::Node::VariableRead
pub(crate) fn collect_const_mutations(root: &PrismNode<'_>) -> Vec<ConstMutation> {
    use ruby_prism::Visit;

    struct Census {
        out: Vec<ConstMutation>,
        prefix: Vec<String>,
    }

    impl Census {
        /// `record_literal_receiver_mutation`: keep the site iff the receiver is
        /// a constant read or a statically-nameable constant path.
        fn record<'pr>(&mut self, receiver: Option<PrismNode<'pr>>, method: Option<String>) {
            let Some(receiver) = receiver else { return };
            // Upstream #3264 (`MutatedElementCensus.path`): walk a chain of
            // single-element reads down to its root — `[]` / `at` with one
            // argument, `first` / `last` with none, `fetch` with one or two,
            // `dig` with at least one — and keep the steps for the per-element
            // widen.
            let (receiver, element_steps) = if receiver.as_call_node().is_some() || receiver.as_parentheses_node().is_some() {
                match super::element_mutation::const_element_path(receiver) {
                    Some((root, steps)) => (root, Some(steps)),
                    None => return,
                }
            } else {
                (receiver, None)
            };
            let is_path = receiver.as_constant_path_node().is_some();
            if !is_path && receiver.as_constant_read_node().is_none() {
                return;
            }
            let Some(name) = constant_path::qualified_name_or_nil(&receiver) else { return };
            self.out.push(ConstMutation {
                prefix: self.prefix.clone(),
                receiver: name,
                receiver_is_path: is_path,
                method,
                element_steps,
            });
        }
    }

    impl<'pr> Visit<'pr> for Census {
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            let name = constant_path::qualified_name(&node.constant_path()).unwrap_or_default();
            if name.is_empty() {
                ruby_prism::visit_class_node(self, node);
                return;
            }
            if crate::DECL_SITE_NESTING_CONST_SWITCH && constant_path::rooted(&node.constant_path()) {
                // K4/K5 (#1184/#1185), behind `DECL_SITE_NESTING_CONST_SWITCH`
                // (ON with the read ladder): a rooted header resets the
                // mutation census's prefix (`declaration_prefix`), so a
                // mutation inside `module Outer; class ::Rooted` widens
                // `Rooted::TABLE`, not the `Outer::Rooted::TABLE` no read
                // resolves.
                let saved = std::mem::replace(&mut self.prefix, vec![name]);
                if let Some(body) = node.body() {
                    self.visit(&body);
                }
                self.prefix = saved;
                return;
            }
            self.prefix.push(name);
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            self.prefix.pop();
        }

        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            let name = constant_path::qualified_name(&node.constant_path()).unwrap_or_default();
            if name.is_empty() {
                ruby_prism::visit_module_node(self, node);
                return;
            }
            if crate::DECL_SITE_NESTING_CONST_SWITCH && constant_path::rooted(&node.constant_path()) {
                let saved = std::mem::replace(&mut self.prefix, vec![name]);
                if let Some(body) = node.body() {
                    self.visit(&body);
                }
                self.prefix = saved;
                return;
            }
            self.prefix.push(name);
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            self.prefix.pop();
        }

        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_some() {
                // `attribute_write?` (`C.x = v`, `C[i] = v`) is a mutation
                // whatever it is called; anything else is one only when the name
                // is in `rigor-infer`'s mutator tables, which decides later.
                let method = (!node.is_attribute_write())
                    .then(|| constant_string(node.name().as_slice()));
                self.record(node.receiver(), method);
            }
            ruby_prism::visit_call_node(self, node);
        }

        fn visit_index_or_write_node(&mut self, node: &ruby_prism::IndexOrWriteNode<'pr>) {
            self.record(node.receiver(), None);
            ruby_prism::visit_index_or_write_node(self, node);
        }

        fn visit_index_and_write_node(&mut self, node: &ruby_prism::IndexAndWriteNode<'pr>) {
            self.record(node.receiver(), None);
            ruby_prism::visit_index_and_write_node(self, node);
        }

        fn visit_index_operator_write_node(
            &mut self,
            node: &ruby_prism::IndexOperatorWriteNode<'pr>,
        ) {
            self.record(node.receiver(), None);
            ruby_prism::visit_index_operator_write_node(self, node);
        }
    }

    let mut census = Census { out: Vec::new(), prefix: Vec::new() };
    census.visit(root);
    census.out
}

/// rigor-rs#656 — one plain `=` constant WRITE (`K = …` / `M::K = …`), recorded
/// for rigor-infer's `PredefinedConstantRefinements` shadow gate: a project
/// write that binds a name a folded-constant read's lexical ladder consults
/// stops the fold of the six exact-value Float constants (`Math::PI`,
/// `Float::INFINITY`, …) — the reference's in-source-constant precedence and
/// `WRITTEN_CANDIDATE` stop (`Reflection.constant_type_at`).
///
/// Only the plain `=` forms are recorded — probed on the oracle (2026-11-23):
/// `Math::PI ||= 5`, `Math::PI &&= 5`, `Math::PI += 1` and the multiwrite
/// target `X, Math::PI = 1, 5` all leave a `Math::PI` read folding to
/// `3.141592653589793`, while a bare `Math::PI =` or a `PI =` under
/// `module Math` stops it.
///
/// The census is RAW: it names each write's target as written under its
/// lexical class/module prefix (a `class <<` body keeps the enclosing prefix —
/// an over-shadow that only ever under-emits); the SourceIndex expands the
/// lexical candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstWrite {
    /// The enclosing `class`/`module` header names, outermost first — the
    /// same convention as [`ConstMutation::prefix`].
    pub prefix: Vec<String>,
    /// The constant name AS WRITTEN: the bare name (`"PI"`) of a
    /// `ConstantWriteNode`, or the strict path (`"Math::PI"`) of a
    /// `ConstantPathWriteNode` — a leading `::` is never rendered;
    /// [`Self::rooted`] carries it. A path whose base cannot be statically
    /// named (`k::X`, `self::X`) records nothing.
    pub name: String,
    /// `true` when the target was a `A::B` PATH write
    /// (`ConstantPathWriteNode`) — it contributes every lexical-resolution
    /// candidate of the path's HEAD, like a read does. A bare name binds the
    /// enclosing cref only (`prefix + name`, one candidate).
    pub is_path: bool,
    /// `true` when a path target was `::`-rooted (`::Math::PI = …`) — it
    /// binds the top-level name unconditionally, so no lexical candidate
    /// joins apply.
    pub rooted: bool,
    /// A dynamic target contributes only a last-segment publication veto.
    pub dynamic: bool,
    /// A `self::`-anchored path target (`self::X`, `self::A::B`) — the
    /// reference's `constant_path_write_name` resolves it against the
    /// enclosing `self` rather than the dynamic wildcard.
    pub self_anchored: bool,
    /// Whether the reference's `constant_path_write_name` key for this
    /// `self::`-anchored write sits below the top level (contains `::`) —
    /// `Foo.class_eval { self::X = … }` / `K = Class.new { self::X = … }` /
    /// `OPAQUE_SELF` give a nested key, while top-level `self::X = …`,
    /// `Object.class_eval` and `class << self` do not.
    pub self_anchored_nested: bool,
    /// A bare write below a header whose cref this census cannot name reliably.
    pub uncertain_bare: bool,
    /// Compound and destructuring writes can veto publication but do not
    /// participate in the existing plain-write shadow gate.
    pub plain: bool,
    /// The fully literal RHS visible to Prism. Composite literals are kept
    /// for the same-file constant harvest; only the immutable scalar subset
    /// may publish across files.
    pub literal: Option<ConstWriteLiteral>,
}

/// The syntactically recognizable fully-literal RHS of a constant write.
/// Dynamic array/hash members and ranges deliberately decline here: the
/// reference types them through the typed in-source table with precision the
/// literal harvest cannot reproduce, so silent is the parity-safe half.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstWriteLiteral {
    Integer(i64),
    /// An Integer literal outside `i64` (a Ruby Bignum), carried as its
    /// signed decimal spelling (mirroring `Scalar::BigInt`, rigor-rs#1094).
    BigInt(String),
    Float(u64),
    Symbol(String),
    Bool(bool),
    Nil,
    Str(String),
    Array(Vec<ConstWriteLiteral>),
    Hash(Vec<(ConstWriteHashKey, ConstWriteLiteral)>),
    /// A receiverful zero-arg `.freeze` tail. The wrapper matters at the
    /// top level: a frozen empty literal is not the accumulator idiom.
    Frozen(Box<ConstWriteLiteral>),
}

/// A static hash key in a fully literal constant hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstWriteHashKey {
    Integer(i64),
    /// An Integer hash key outside `i64` (a Ruby Bignum), carried as its
    /// signed decimal spelling (mirroring `Scalar::BigInt`, rigor-rs#1094).
    BigInt(String),
    Float(u64),
    Symbol(String),
    Str(String),
    Bool(bool),
    Nil,
}

impl ConstWriteLiteral {
    fn from_prism(value: &PrismNode<'_>) -> Option<Self> {
        if let Some(node) = value.as_integer_node() {
            let int = node.value();
            return Some(match super::builder::integer_value(&int) {
                Some(v) => Self::Integer(v),
                None => Self::BigInt(super::builder::integer_decimal(&int)),
            });
        }
        if let Some(node) = value.as_float_node() {
            return Some(Self::Float(node.value().to_bits()));
        }
        if let Some(node) = value.as_symbol_node() {
            let value = node.value_loc().map_or_else(
                || String::from_utf8_lossy(node.unescaped()).into_owned(),
                |loc| String::from_utf8_lossy(loc.as_slice()).into_owned(),
            );
            return Some(Self::Symbol(value));
        }
        if let Some(node) = value.as_string_node() {
            // Invalid UTF-8 declines: a lossy decode is not the value (rigor-rs#280).
            return std::str::from_utf8(node.unescaped()).ok().map(|s| Self::Str(s.to_owned()));
        }
        if value.as_true_node().is_some() {
            return Some(Self::Bool(true));
        }
        if value.as_false_node().is_some() {
            return Some(Self::Bool(false));
        }
        if value.as_nil_node().is_some() {
            return Some(Self::Nil);
        }
        if let Some(node) = value.as_array_node() {
            let mut elements = Vec::new();
            for element in node.elements().iter() {
                elements.push(Self::from_prism(&element)?);
            }
            return Some(Self::Array(elements));
        }
        if let Some(node) = value.as_hash_node() {
            let mut members = Vec::new();
            for element in node.elements().iter() {
                let assoc = element.as_assoc_node()?;
                members.push((const_write_hash_key(&assoc.key())?, Self::from_prism(&assoc.value())?));
            }
            return Some(Self::Hash(members));
        }
        // A receiverful, argumentless, blockless `.freeze` is identity on
        // the literal underneath (`CONST = %w[...].freeze`).
        if let Some(call) = value.as_call_node() {
            if constant_string(call.name().as_slice()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
                && !call.is_safe_navigation()
            {
                if let Some(receiver) = call.receiver() {
                    return Self::from_prism(&receiver).map(|lit| Self::Frozen(Box::new(lit)));
                }
            }
        }
        None
    }
}

fn const_write_hash_key(node: &PrismNode<'_>) -> Option<ConstWriteHashKey> {
    if let Some(node) = node.as_symbol_node() {
        return Some(ConstWriteHashKey::Symbol(node.value_loc().map_or_else(
            || String::from_utf8_lossy(node.unescaped()).into_owned(),
            |loc| String::from_utf8_lossy(loc.as_slice()).into_owned(),
        )));
    }
    if let Some(node) = node.as_string_node() {
        // Invalid UTF-8 declines: a lossy decode is not the key (rigor-rs#280).
        return std::str::from_utf8(node.unescaped())
            .ok()
            .map(|s| ConstWriteHashKey::Str(s.to_owned()));
    }
    if let Some(node) = node.as_integer_node() {
        let int = node.value();
        return Some(match super::builder::integer_value(&int) {
            Some(v) => ConstWriteHashKey::Integer(v),
            None => ConstWriteHashKey::BigInt(super::builder::integer_decimal(&int)),
        });
    }
    if let Some(node) = node.as_float_node() {
        return Some(ConstWriteHashKey::Float(node.value().to_bits()));
    }
    if node.as_true_node().is_some() {
        Some(ConstWriteHashKey::Bool(true))
    } else if node.as_false_node().is_some() {
        Some(ConstWriteHashKey::Bool(false))
    } else if node.as_nil_node().is_some() {
        Some(ConstWriteHashKey::Nil)
    } else {
        None
    }
}

/// `constant_write_census` (`scope_indexer.rb`): the writes and publication
/// vetoes in this file. Runs on Prism because a `M::K = …` path write lowers
/// to a nameless marker.
pub(crate) fn collect_const_writes(root: &PrismNode<'_>) -> Vec<ConstWrite> {
    use ruby_prism::Visit;

    #[derive(Clone, Debug)]
    enum WriteSelf {
        /// `self_owner` nil — the enclosing declaration.
        Lexical,
        /// `OPAQUE_SELF` — a self no name spells.
        Opaque,
        /// A rebound self named by this constant path.
        Named(String),
    }

    struct Census {
        out: Vec<ConstWrite>,
        prefix: Vec<String>,
        uncertain_cref: bool,
        self_owner: WriteSelf,
        meta_owner: Option<String>,
        singleton_cref: bool,
    }

    impl Census {
        fn bare(&mut self, name: ruby_prism::ConstantId<'_>, plain: bool, literal: Option<ConstWriteLiteral>) {
            self.out.push(ConstWrite {
                prefix: self.prefix.clone(),
                name: constant_string(name.as_slice()),
                is_path: false,
                rooted: false,
                dynamic: false,
                self_anchored: false,
                self_anchored_nested: false,
                uncertain_bare: self.uncertain_cref,
                plain,
                literal,
            });
        }

        fn declaration_body<'pr>(&mut self, header: &PrismNode<'pr>, body: Option<PrismNode<'pr>>) {
            self.visit(header);
            let name = constant_path::qualified_name(header).unwrap_or_default();
            let pushed = !name.is_empty();
            let rooted = constant_path::rooted(header);
            let child_cref = self.declaration_child_cref(header);
            let saved_self = self.self_owner.clone();
            let saved_meta = self.meta_owner.clone();
            let saved_singleton = self.singleton_cref;
            // K4/K5 (#1184/#1185), behind `DECL_SITE_NESTING_CONST_SWITCH`
            // (ON with the read ladder): a `::`-rooted header RESETS the
            // census prefix (`Source::ConstantPath.declaration_prefix` / the
            // reference's `walk_census_declaration`, `scope_indexer.rb`) —
            // its body's writes key under the header's own name, and the
            // rooted-under-nesting case stops being "uncertain": the
            // reference treats a rooted header as unconditionally nameable
            // (`declared_constant_path_prefix`), so the body's bare writes
            // are certain and the pre-switch `uncertain_bare` veto (which
            // retracted the leaf project-wide) retires for this family.
            if crate::DECL_SITE_NESTING_CONST_SWITCH && rooted && pushed {
                let saved_prefix = std::mem::replace(&mut self.prefix, vec![name]);
                let saved_uncertain = std::mem::replace(&mut self.uncertain_cref, false);
                self.enter_declaration_body(child_cref);
                if let Some(body) = body {
                    self.visit(&body);
                }
                self.leave_declaration_body(saved_self, saved_meta, saved_singleton);
                self.uncertain_cref = saved_uncertain;
                self.prefix = saved_prefix;
                return;
            }
            let old = self.uncertain_cref;
            self.uncertain_cref |= constant_path::qualified_name_or_nil(header).is_none()
                || (rooted && !self.prefix.is_empty());
            if pushed {
                self.prefix.push(name);
            }
            self.enter_declaration_body(child_cref);
            if let Some(body) = body {
                self.visit(&body);
            }
            self.leave_declaration_body(saved_self, saved_meta, saved_singleton);
            if pushed {
                self.prefix.pop();
            }
            self.uncertain_cref = old;
        }

        /// `walk_census_declaration`: a class/module body runs with `self`
        /// reset to the declaration (or `OPAQUE_SELF` under an unnameable
        /// cref), no inherited `meta_owner`, and the cref marker passed on.
        fn enter_declaration_body(&mut self, child_cref: bool) {
            self.self_owner = if child_cref {
                WriteSelf::Opaque
            } else {
                WriteSelf::Lexical
            };
            self.meta_owner = None;
            self.singleton_cref = child_cref;
        }

        fn leave_declaration_body(
            &mut self,
            saved_self: WriteSelf,
            saved_meta: Option<String>,
            saved_singleton: bool,
        ) {
            self.self_owner = saved_self;
            self.meta_owner = saved_meta;
            self.singleton_cref = saved_singleton;
        }

        /// `DeclarationWalk::Rules.unnameable_decl?` for the body the header
        /// opens.
        fn declaration_child_cref(&self, header: &PrismNode<'_>) -> bool {
            let self_base = match (&self.meta_owner, &self.self_owner) {
                (Some(meta), _) => Some(vec![meta.clone()]),
                (None, WriteSelf::Named(owner)) => Some(vec![owner.clone()]),
                (None, WriteSelf::Opaque) => Some(Vec::new()),
                (None, WriteSelf::Lexical) => None,
            };
            let self_decl = self_base.and_then(|base| {
                if !constant_path::self_anchored(header) {
                    return None;
                }
                if base.is_empty() {
                    return Some(Vec::new());
                }
                let tail = constant_path::qualified_name(header).unwrap_or_default();
                let mut v = base;
                v.extend(tail.split("::").filter(|s| !s.is_empty()).map(str::to_string));
                Some(v)
            });
            match self_decl {
                Some(v) if v.is_empty() => true,
                Some(_) => false,
                None => {
                    self.singleton_cref
                        && !(header.as_constant_read_node().is_none()
                            && constant_path::qualified_name_or_nil(header).is_some())
                }
            }
        }

        /// `rebound_block_self`: the self a call's block runs under, or
        /// `None` when the call opens no self-rebinding block.
        fn rebound_block_self(&self, node: &ruby_prism::CallNode<'_>) -> Option<WriteSelf> {
            node.block().and_then(|b| b.as_block_node())?;
            let name = constant_string(node.name().as_slice());
            if name == "define_method" {
                return Some(WriteSelf::Opaque);
            }
            if meta_new_constant_call(node) {
                return Some(match &self.meta_owner {
                    Some(owner) => WriteSelf::Named(owner.clone()),
                    None => WriteSelf::Opaque,
                });
            }
            if !matches!(
                name.as_str(),
                "class_eval"
                    | "module_eval"
                    | "class_exec"
                    | "module_exec"
                    | "instance_eval"
                    | "instance_exec"
            ) {
                return None;
            }
            self.eval_receiver_self(node.receiver().as_ref())
        }

        /// `eval_receiver_self` with the constant-write census's nil
        /// `default_scope`: a constant receiver keeps its spelling, an
        /// implicit/self receiver does not rebind, and anything else is
        /// opaque.
        fn eval_receiver_self(&self, receiver: Option<&PrismNode<'_>>) -> Option<WriteSelf> {
            let receiver = receiver?;
            if receiver.as_self_node().is_some() {
                return None;
            }
            if constant_path::self_anchored(receiver) {
                let prefix = match &self.self_owner {
                    WriteSelf::Opaque => return Some(WriteSelf::Opaque),
                    WriteSelf::Lexical => self.prefix.clone(),
                    WriteSelf::Named(owner) => {
                        owner.split("::").map(str::to_string).collect()
                    }
                };
                let tail = constant_path::qualified_name(receiver).unwrap_or_default();
                let mut segs = prefix;
                segs.extend(tail.split("::").filter(|s| !s.is_empty()).map(str::to_string));
                if segs.first().is_some_and(|s| s == "Object") {
                    segs.remove(0);
                }
                return Some(WriteSelf::Named(segs.join("::")));
            }
            match constant_path::qualified_name_or_nil(receiver) {
                Some(name) => Some(WriteSelf::Named(name)),
                None => Some(WriteSelf::Opaque),
            }
        }

        /// The reference's `self_write_name` key for a `self::`-anchored
        /// path write, reduced to whether the key is nested below the top
        /// level (`*::name` is the opaque fallback). Under `singleton_cref`
        /// only `OPAQUE_SELF` is skipped (`singleton_self_write?`); a named
        /// rebound self from an eval-family block or meta-new path still
        /// keys `owner::tail`.
        fn self_anchored_write_nested(&self, tail: &str) -> bool {
            if self.singleton_cref && matches!(self.self_owner, WriteSelf::Opaque) {
                return false;
            }
            let key = match &self.self_owner {
                WriteSelf::Lexical => {
                    if self.prefix.is_empty() {
                        tail.to_string()
                    } else {
                        format!("{}::{}", self.prefix.join("::"), tail)
                    }
                }
                WriteSelf::Opaque => return true,
                WriteSelf::Named(owner) if owner == "Object" => tail.to_string(),
                WriteSelf::Named(owner) => format!("{owner}::{tail}"),
            };
            key.contains("::")
        }

        /// `meta_new_owner_under_cref` + `meta_new_path_target_nameable?` +
        /// `meta_new_child_prefix` for a definite-path meta-new write under
        /// `class << self`: `::K = …` / `C::K = …` names the block's class
        /// (via the declaration prefix), while bare, `self::` and dynamic
        /// targets stay opaque.
        fn path_write_child_meta(
            &self,
            node: &ruby_prism::ConstantPathWriteNode<'_>,
        ) -> Option<String> {
            if !self.singleton_cref {
                return None;
            }
            let target = node.target().as_node();
            let _qualified = constant_path::qualified_name_or_nil(&target)?;
            let child = constant_path::declaration_prefix(&self.prefix, &target)?;
            Some(child.join("::"))
        }

        /// `meta_new_block_owner` for a plain `ConstantWriteNode`: the
        /// qualified name its meta-new block's `self` answers to.
        fn constant_write_child_meta(&self, node: &ruby_prism::ConstantWriteNode<'_>) -> Option<String> {
            if self.singleton_cref {
                return None;
            }
            let name = constant_string(node.name().as_slice());
            if !meta_new_rvalue(&name, node.value()) {
                return None;
            }
            Some(if self.prefix.is_empty() {
                name
            } else {
                format!("{}::{}", self.prefix.join("::"), name)
            })
        }

        fn path(&mut self, target: &PrismNode<'_>, plain: bool, literal: Option<ConstWriteLiteral>) {
            let strict = constant_path::qualified_name_or_nil(target);
            let dynamic = strict.is_none();
            let self_anchored = constant_path::self_anchored(target);
            let self_anchored_nested = if self_anchored {
                let tail = ConstPathChain::collect(target)
                    .map(|chain| {
                        chain
                            .segments()
                            .map(|(segment, _)| segment)
                            .collect::<Vec<_>>()
                            .join("::")
                    })
                    .unwrap_or_default();
                self.self_anchored_write_nested(&tail)
            } else {
                false
            };
            if let Some(name) = strict.or_else(|| constant_node_name(target)) {
                self.out.push(ConstWrite {
                    prefix: self.prefix.clone(),
                    name,
                    is_path: true,
                    rooted: constant_path::rooted(target),
                    dynamic,
                    self_anchored,
                    self_anchored_nested,
                    uncertain_bare: false,
                    plain,
                    literal,
                });
            }
        }
    }

    impl<'pr> Visit<'pr> for Census {
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(superclass) = node.superclass() {
                self.visit(&superclass);
            }
            self.declaration_body(&node.constant_path(), node.body());
        }

        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            self.declaration_body(&node.constant_path(), node.body());
        }

        fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
            self.visit(&node.expression());
            let old = std::mem::replace(&mut self.uncertain_cref, true);
            let saved_self = std::mem::replace(&mut self.self_owner, WriteSelf::Opaque);
            let saved_singleton = std::mem::replace(&mut self.singleton_cref, true);
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            self.singleton_cref = saved_singleton;
            self.self_owner = saved_self;
            self.uncertain_cref = old;
        }

        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let saved_self = self.self_owner.clone();
            let saved_meta = self.meta_owner.clone();
            let rebound = self.rebound_block_self(node);
            let next_meta = if freeze_tail_call(node) {
                self.meta_owner.clone()
            } else {
                None
            };
            self.meta_owner = next_meta;
            if let Some(receiver) = node.receiver() {
                self.visit(&receiver);
            }
            if let Some(arguments) = node.arguments() {
                self.visit(&arguments.as_node());
            }
            if let Some(block) = node.block() {
                if block.as_block_node().is_some() {
                    if let Some(owner) = rebound {
                        self.self_owner = owner;
                    }
                }
                self.visit(&block);
            }
            self.self_owner = saved_self;
            self.meta_owner = saved_meta;
        }

        fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
            self.bare(node.name(), true, ConstWriteLiteral::from_prism(&node.value()));
            let old_meta = self.meta_owner.clone();
            self.meta_owner = self.constant_write_child_meta(node);
            ruby_prism::visit_constant_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
            self.path(&node.target().as_node(), true, ConstWriteLiteral::from_prism(&node.value()));
            let old_meta = self.meta_owner.clone();
            self.meta_owner = self.path_write_child_meta(node);
            ruby_prism::visit_constant_path_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
            self.bare(node.name(), false, None);
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_or_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
            self.bare(node.name(), false, None);
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_and_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_operator_write_node(&mut self, node: &ruby_prism::ConstantOperatorWriteNode<'pr>) {
            self.bare(node.name(), false, None);
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_operator_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_path_or_write_node(&mut self, node: &ruby_prism::ConstantPathOrWriteNode<'pr>) {
            self.path(&node.target().as_node(), false, None);
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_path_or_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_path_and_write_node(&mut self, node: &ruby_prism::ConstantPathAndWriteNode<'pr>) {
            self.path(&node.target().as_node(), false, None);
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_path_and_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_path_operator_write_node(&mut self, node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>) {
            self.path(&node.target().as_node(), false, None);
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_path_operator_write_node(self, node);
            self.meta_owner = old_meta;
        }

        fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
            self.bare(node.name(), false, None);
        }

        fn visit_constant_path_target_node(&mut self, node: &ruby_prism::ConstantPathTargetNode<'pr>) {
            if let Some(name) = node.name() {
                // This is a distinct node from ConstantPathNode. Use a
                // last-segment veto rather than attributing it to a guess.
                self.out.push(ConstWrite {
                    prefix: Vec::new(), name: constant_string(name.as_slice()),
                    is_path: true, rooted: false, dynamic: true,
                    self_anchored: false, self_anchored_nested: false,
                    uncertain_bare: false, plain: false, literal: None,
                });
            }
            let old_meta = self.meta_owner.take();
            ruby_prism::visit_constant_path_target_node(self, node);
            self.meta_owner = old_meta;
        }
    }

    let mut census = Census {
        out: Vec::new(),
        prefix: Vec::new(),
        uncertain_cref: false,
        self_owner: WriteSelf::Lexical,
        meta_owner: None,
        singleton_cref: false,
    };
    census.visit(root);
    census.out
}

/// The name of a constant *reference* used as a superclass (`< Bar`,
/// `< Foo::Bar`): the **last** path component, since that is what the
/// source-superclass chain walk resolves against the SourceIndex / RBS by simple
/// name. Returns `None` for a non-constant superclass expression (e.g.
/// `< Struct.new(...)`), which leaves the chain deliberately open (unknown
/// ancestor ⇒ the conservative gate stays silent).
pub(crate) fn constant_node_name(node: &PrismNode<'_>) -> Option<String> {
    if let Some(cr) = node.as_constant_read_node() {
        return Some(constant_string(cr.name().as_slice()));
    }
    if let Some(cp) = node.as_constant_path_node() {
        return cp.name().map(|n| constant_string(n.as_slice()));
    }
    None
}
