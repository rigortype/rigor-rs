//! `while`/`until` loop-entry and loop-exit edges (upstream `900bc64c`,
//! rigor#1359; `eval_loop` in `statement_evaluator.rb`).
//!
//! The reference evaluates a `while`/`until` body once, ENTERING it on the
//! predicate's loop-entry edge (`loop_pass_entry`: truthy for `while`, falsey
//! for `until`; a `begin … end while` body runs once unnarrowed), joins the
//! body's end scope into the post-predicate scope, and narrows the result on
//! the EXIT edge (`narrow_loop_exit_edge`: falsey for `while`, truthy for
//! `until`). The port's flow engines model neither edge — every engine keeps
//! a predicate local's pre-loop binding inside the body and after the loop —
//! so a guard whose edge collapses or widens the local (`until
//! h.is_a?(Unknown)`, `while h.is_a?(Unknown)` joined back in, `while q` on a
//! non-nil `q`) left the port firing where the reference is silent.
//!
//! This module is the shared decision, not a flow engine: for one loop and
//! one predicate local with the carrier an engine holds, does the reference's
//! edge leave that carrier UNCHANGED? Each engine keeps its binding where the
//! answer is yes and widens the local (the decline side) everywhere else. Only
//! a small allow-list of predicate shapes is decided at all; every other
//! predicate that reads the local declines.

use rigor_index::ClassOrdering;
use rigor_parse::{ConstName, LoopKind, LoweredAst, Node, NodeId, Span, StatementsKind};
use rigor_types::{Interner, Scalar, Type, TypeId};

use std::rc::Rc;

use crate::class_operand::{OperandKind, OperandResolution};
use crate::Typer;

/// One edge's effect on a local's carrier `T`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Edge {
    /// The edge keeps `T` exactly.
    Keep,
    /// The edge is unreachable for `T` (the reference narrows to `Bot`).
    Empty,
    /// Anything else — a narrower, wider or unmodelled answer.
    Other,
}

/// `a` then `b` on the same edge (`&&`'s truthy edge): an unreachable or
/// unmodelled first step decides alone.
pub(crate) fn seq(a: Edge, b: Edge) -> Edge {
    // Conjunction of two sequential guards: `Empty` absorbs — the second
    // guard's path cannot hold the carrier (`h.frozen? || h.is_a?(Hash)`
    // enters its arm only through `frozen?`, which keeps `Array`,
    // rigor-rs#451) — `Keep` is the identity, `Other` is anything undecided.
    match (a, b) {
        (Edge::Empty, _) | (_, Edge::Empty) => Edge::Empty,
        (Edge::Keep, x) | (x, Edge::Keep) => x,
        _ => Edge::Other,
    }
}

/// Extract a [`Scalar`] from a literal node (`nil`, ints, floats, strings,
/// symbols, booleans) — `None` for anything else.
fn scalar_literal(ast: &LoweredAst, id: NodeId) -> Option<rigor_types::Scalar> {
    use rigor_types::Scalar;
    match ast.get(id) {
        Node::NilLit { .. } => Some(Scalar::Nil),
        Node::IntegerLit { value, digits, .. } => value
            .map(Scalar::Int)
            .or_else(|| digits.clone().map(Scalar::BigInt)),
        Node::FloatLit { value, .. } => Some(Scalar::Float(*value)),
        Node::StringLit { value, broken, .. } => {
            Some(Scalar::string_lit(value, broken.as_deref()))
        }
        Node::SymbolLit { raw, .. } => Some(Scalar::Sym(raw.clone())),
        Node::TrueLit { .. } => Some(Scalar::Bool(true)),
        Node::FalseLit { .. } => Some(Scalar::Bool(false)),
        _ => None,
    }
}

/// The join of two edges' scopes. `T ∪ Bot` is `T`, and `Bot ∪ T` is
/// `T` — the undecidable disjunct carries the subject through unchanged
/// (`if h.is_a?(Hash) || h.frozen?; h.or1` fires `for Array` inside,
/// rigor-rs#451), so `Empty ∪ Other` keeps rather than widening.
pub(crate) fn join(a: Edge, b: Edge) -> Edge {
    // `T ∪ Bot` is `T`: `Empty` is the identity — an undecidable disjunct
    // (`unknown`, `Keep`) carries the subject through unchanged (`if
    // h.is_a?(Hash) || h.frozen?` fires `for Array` inside) while a
    // disjunct that NARROWS elsewhere (`h.is_a?(UnknownZzz) ||
    // h.is_a?(Hash)` on `Array`) widens the whole arm — rigor-rs#451.
    match (a, b) {
        (Edge::Other, _) | (_, Edge::Other) => Edge::Other,
        (Edge::Keep, _) | (_, Edge::Keep) => Edge::Keep,
        (Edge::Empty, Edge::Empty) => Edge::Empty,
    }
}

/// What a guard narrows: a local, or a constant read keyed by its spelling
/// (upstream `1be2fd0b` keeps a constant's narrowing in a scope table keyed
/// by spelling — `::File` and `File` are different keys there, probes
/// g3 e/f) and whether it is rooted.
///
/// The constant key is the read's own [`ConstName`] (rigor-rs#662): the
/// lenient render never carries a leading `::` (`::Foo` reads as `Foo`, so
/// rootedness lives entirely in the bool), and cloning the prefix-shared
/// `Arc` is O(1) where the `String` key paid a per-level copy — a depth-d
/// constant path in a predicate made each chain level its own subject and
/// `is_read` re-built that key per node per subject, O(d³) byte copies in
/// one pass (27–29 s at 10k).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Subject {
    Local(String),
    Const(ConstName, bool),
}

impl Subject {
    /// The subject `id` reads, if it is a bare local or static constant.
    pub(crate) fn of(ast: &LoweredAst, id: NodeId) -> Option<Subject> {
        match ast.get(id) {
            Node::LocalVariableRead { name, .. } => Some(Subject::Local(name.clone())),
            Node::ConstantRead { name, dynamic_base: false, rooted, .. } if !name.is_empty() => {
                Some(Subject::Const(name.clone(), *rooted))
            }
            _ => None,
        }
    }

    /// Whether `id` is a read of this subject. Compares the node's own
    /// fields directly — building a `Subject` here re-paid the key's clone
    /// per comparison (rigor-rs#662).
    pub(crate) fn is_read(&self, ast: &LoweredAst, id: NodeId) -> bool {
        match (self, ast.get(id)) {
            (Subject::Local(n), Node::LocalVariableRead { name, .. }) => n == name,
            (
                Subject::Const(key, key_rooted),
                Node::ConstantRead { name, dynamic_base: false, rooted, .. },
            ) if !name.is_empty() => key.as_str() == name.as_str() && key_rooted == rooted,
            _ => false,
        }
    }
}

/// Which side of a loop a use site reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoopSide {
    /// Inside the body: the loop-entry edge.
    Body,
    /// After the loop: the exit edge over the joined scope.
    Exit,
}

impl<'i> Typer<'i> {
    /// The predicate-local names of a `while`/`until` loop `id` — every
    /// `LocalVariableRead` inside its predicate. Empty for a `for` loop
    /// (its collection narrows nothing) and for any other node.
    pub(crate) fn loop_predicate_locals(&self, ast: &LoweredAst, id: NodeId) -> Vec<String> {
        let Node::Loop { predicate: Some(p), kind, .. } = ast.get(id) else {
            return Vec::new();
        };
        if matches!(kind, LoopKind::For) {
            return Vec::new();
        }
        let mut out: Vec<String> = self
            .subjects_within(ast, *p)
            .into_iter()
            .filter_map(|(s, _)| match s {
                Subject::Local(n) => Some(n),
                Subject::Const(..) => None,
            })
            .collect();
        out.sort();
        out
    }

    /// [`Typer::widen_loop_exit`] for every `while`/`until` loop inside
    /// `span` (the statement an engine just stepped over without descending,
    /// which may hold a nested loop — `while c; until h.is_a?(X); end; end`).
    pub(crate) fn widen_loop_exits_within(
        &self,
        ast: &LoweredAst,
        span: Span,
        env: &mut crate::TypeEnv,
        interner: &mut Interner,
    ) {
        let idx = self.reach_index(ast);
        // A loop inside a block or `->` body nested in `span` narrows that
        // closure's scope only: its exit edge never reaches past the closure.
        let closures: Vec<Span> = idx
            .nodes_within(ast, span)
            .filter_map(|id| closure_extent(ast.get(id)))
            .collect();
        let loops: Vec<NodeId> = idx
            .nodes_within(ast, span)
            .filter(|&id| {
                let s = ast.get(id).span();
                matches!(ast.get(id), Node::Loop { .. })
                    && !closures.iter().any(|c| c.0 <= s.0 && s.1 <= c.1)
            })
            .collect();
        for id in loops {
            self.widen_loop_exit(ast, id, env, interner);
        }
    }

    /// Widen in `env` every predicate local of loop `id` whose binding the
    /// reference's exit edge does not leave unchanged — the post-loop half
    /// of [`Typer::loop_edge_keeps`] for an engine that threads one env
    /// through the statements and does not descend the loop body.
    pub(crate) fn widen_loop_exit(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &mut crate::TypeEnv,
        interner: &mut Interner,
    ) {
        for name in self.loop_predicate_locals(ast, id) {
            let Some(&ty) = env.get(name.as_str()) else { continue };
            if matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                continue;
            }
            if !self.loop_edge_keeps(ast, id, &name, ty, LoopSide::Exit, interner) {
                let u = interner.untyped();
                crate::flow_writes::drop_indexed_narrowings(env, &name);
                env.insert(Rc::from(name.as_str()), u);
            }
        }
    }

    /// The body hull of loop `id` — the span its body statements cover, or
    /// `None` for an empty body.
    pub(crate) fn loop_body_hull(ast: &LoweredAst, id: NodeId) -> Option<Span> {
        let Node::Loop { body, .. } = ast.get(id) else {
            return None;
        };
        crate::span_hull(ast, body)
    }

    /// Whether the reference keeps `local`'s carrier `ty` UNCHANGED on `side`
    /// of the `while`/`until` loop `id`. `false` is the decline answer: the
    /// caller widens the local there.
    ///
    /// * `Body`: the loop-entry edge must keep `ty` (an unreachable entry —
    ///   `while h.is_a?(String)` on an `Array` — is reference-silent in the
    ///   body, so it declines too). A `begin … end while` body runs before
    ///   the first test and always keeps.
    /// * `Exit`: the entry edge must keep `ty` or be unreachable (so the
    ///   joined body-end scope is `ty ∪ Bot = ty` — a widened entry, `while
    ///   h.is_a?(Unknown)`, poisons the join), and the exit edge must keep
    ///   it.
    ///
    /// The join argument ignores what the body does to the local: a rebind
    /// or mutation inside the loop is the callers' own (already declining)
    /// write machinery.
    pub(crate) fn loop_edge_keeps(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        local: &str,
        ty: TypeId,
        side: LoopSide,
        interner: &Interner,
    ) -> bool {
        let Node::Loop { predicate: Some(p), kind, .. } = ast.get(id) else {
            return true;
        };
        let (entry_truthy, begin_modifier) = match *kind {
            LoopKind::While { begin_modifier } => (true, begin_modifier),
            LoopKind::Until { begin_modifier } => (false, begin_modifier),
            LoopKind::For => return true,
        };
        let p = *p;
        // A post-condition body enters on the pre-loop scope joined with
        // the predicate's continue edge (`post_condition_entry`), so it keeps
        // the carrier only when that continue edge keeps it too.
        let continue_edge = self.edge_effect(ast, p, local, ty, entry_truthy, interner);
        let entry = if begin_modifier {
            match continue_edge {
                Edge::Other => Edge::Other,
                Edge::Keep | Edge::Empty => Edge::Keep,
            }
        } else {
            continue_edge
        };
        match side {
            LoopSide::Body => entry == Edge::Keep,
            LoopSide::Exit => {
                // An EMPTY body joins no narrowed body pass — a widened
                // entry edge cannot poison the join (`while h.is_a?
                // (Unknown); end` keeps `Array` at `h.frob`,
                // rigor-rs#454).
                let Node::Loop { body, .. } = ast.get(id) else { unreachable!() };
                (body.is_empty() || entry != Edge::Other)
                    && self.edge_effect(ast, p, local, ty, !entry_truthy, interner) == Edge::Keep
            }
        }
    }

    /// `pred`'s effect on `local` (carrier `ty`) on its truthy (`edge`) or
    /// falsey edge — the allow-listed slice of the reference's `Narrowing`
    /// predicate analysis.
    fn edge_effect(
        &self,
        ast: &LoweredAst,
        pred: NodeId,
        local: &str,
        ty: TypeId,
        edge: bool,
        interner: &Interner,
    ) -> Edge {
        self.subject_edge(
            ast,
            pred,
            &Subject::Local(local.to_string()),
            ty,
            edge,
            false,
            interner,
        )
    }

    /// [`Typer::edge_effect`] over any guard [`Subject`]. With
    /// `respond_only` every atom but `subject.respond_to?(:m)` counts as
    /// keeping the carrier — for a caller whose other engines already model
    /// those atoms.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn subject_edge(
        &self,
        ast: &LoweredAst,
        pred: NodeId,
        subject: &Subject,
        ty: TypeId,
        edge: bool,
        respond_only: bool,
        interner: &Interner,
    ) -> Edge {
        let (t, f) = self.subject_edges(ast, pred, subject, ty, respond_only, interner);
        if edge { t } else { f }
    }

    /// Both edges of [`Typer::subject_edge`] from one walk. A `Logical`
    /// node's non-sequential edge used to re-evaluate the left operand, so
    /// nested `&&`/`||` was exponential (rigor-rs#453). The reference's
    /// `analyse_and` / `analyse_or` already return both edges from one
    /// left-hand analysis.
    fn subject_edges(
        &self,
        ast: &LoweredAst,
        pred: NodeId,
        subject: &Subject,
        ty: TypeId,
        respond_only: bool,
        interner: &Interner,
    ) -> (Edge, Edge) {
        if !self.reads_subject(ast, pred, subject) {
            // An operand that never mentions the subject leaves it alone on
            // both edges — unless it folds, which makes one edge dead
            // (`… && false`): decline that rather than model it.
            let e = if self.expr_truthiness(ast, pred, &mut Vec::new()).is_some() {
                Edge::Other
            } else {
                Edge::Keep
            };
            return (e, e);
        }
        let both = |n: NodeId| self.subject_edges(ast, n, subject, ty, respond_only, interner);
        let atom = |e: Edge| if respond_only { Edge::Keep } else { e };
        let atom2 = |t: Edge, f: Edge| (atom(t), atom(f));
        // Any other expression that merely READS the subject: a local may be
        // narrowed by shapes this allow-list does not decide (`h.empty?`), so
        // it declines; a constant is narrowed ONLY by the guard shapes above
        // (`1be2fd0b`), so `Hash === x`, `C.critical = v` or `n < LIMIT` keep
        // it (rspec-mocks `Hash.ruby2_keywords_hash?` under `Hash === x`
        // fires on the oracle).
        // A predicate this table does not model cannot narrow its subject —
        // `if h.frozen?` keeps `Array` inside AND after on the oracle
        // (rigor-rs#451) — so a local keeps exactly as a constant does —
        // UNLESS the whole predicate folds: `if 5.negative?` deads its arm
        // on the oracle (`folding` covers `zero?`/`positive?`/`negative?`),
        // and a `Keep` there would revive a dead arm (rigor-rs#451 review).
        let unknown_at = |edge: bool| {
            let unknown = match self.expr_truthiness(ast, pred, &mut Vec::new()) {
                Some(holds) if holds == edge => Edge::Keep,
                Some(_) => Edge::Empty,
                None => Edge::Keep,
            };
            let nil_safe_nav = match ast.get(pred) {
                Node::Call { safe_nav: true, .. } => {
                    matches!(self.nilness(interner, ty), Some(true))
                }
                _ => false,
            };
            if nil_safe_nav {
                match edge {
                    true => Edge::Empty,
                    false => Edge::Keep,
                }
            } else {
                unknown
            }
        };
        // …except on a provably-nil safe-nav receiver: `nil&.m` is `nil`,
        // so an unmodeled `&.` call's truthy edge is dead (`if
        // foo&.blank?; foo.bad` — oracle-silent, rigor-rs#451 review).
        let nil_safe_nav = match ast.get(pred) {
            Node::Call { safe_nav: true, .. } => {
                matches!(self.nilness(interner, ty), Some(true))
            }
            _ => false,
        };
        let unknown = (unknown_at(true), unknown_at(false));
        match ast.get(pred) {
            Node::Statements { body, kind: StatementsKind::Sequence, .. } if body.len() == 1 => {
                both(body[0])
            }
            _ if subject.is_read(ast, pred) => atom2(
                match self.truthiness(interner, ty) {
                    Some(true) => Edge::Keep,
                    Some(false) => Edge::Empty,
                    None => Edge::Other,
                },
                match self.truthiness(interner, ty) {
                    Some(true) => Edge::Empty,
                    Some(false) => Edge::Keep,
                    None => Edge::Other,
                },
            ),
            Node::Logical { left, right, is_and, .. } => {
                let (l, r) = (*left, *right);
                // A constant's narrowing is a scope-table entry: a join with
                // a path that never narrowed it drops the entry, so `Keep`
                // absorbs (`if File.respond_to?(:x) and File.respond_to?(:y)
                // … else File.x` fires on the reference).
                let j = |a: Edge, b: Edge| match subject {
                    Subject::Const(..) if a == Edge::Keep || b == Edge::Keep => Edge::Keep,
                    _ => join(a, b),
                };
                let (lt, lf) = both(l);
                let (rt, rf) = both(r);
                if *is_and {
                    (seq(lt, rt), j(lf, seq(lt, rf)))
                } else {
                    (j(lt, seq(lf, rt)), seq(lf, rf))
                }
            }
            // `h&.m` narrows exactly like `h.m` for the ATOMS that already
            // decide by class/nilness (`nil.is_a?(S)` is false, `nil.nil?`
            // is true). Where an atom would blindly KEEP on a nil carrier
            // (`foo&.empty?`, `foo&.blank?`), `nil&.m` evaluates to `nil` —
            // the truthy edge is dead on the oracle (`foo = nil; if
            // foo&.empty?; foo.bad` is silent) — rigor-rs#451 review.
            Node::Call { receiver: Some(r), method, args, block_body, safe_nav: _, span, .. }
                if block_body.is_empty() =>
            {
                let (r, span) = (*r, *span);
                // `(x).m(…)` and `a.m((x))` — `analyse`'s operand gates
                // read `LocalVariableReadNode`/`ConstantReadNode`/…
                // classes (`receiver_slot`, `receiver.is_a?`,
                // `comparison_local_literal`'s `is_a?` checks), so a
                // `ParenthesesNode` receiver or argument narrows no
                // subject upstream (`(x).is_a?(C)`, `C === (x)`,
                // `(x) < 2`, `nil == (x)` all keep on both edges —
                // rigor-rs#820). Predicate-position parens DO read —
                // `analyse` unwraps and recurses into them — so `!`'s
                // operand is excluded. A paren'd RECEIVER declines the
                // whole call — upstream never reaches the `nil&.m` fold
                // (`(x)&.nil?` on a nil `x` keeps both edges). A paren'd
                // ARGUMENT leaves the receiver analysed, so a provably-nil
                // `&.` carrier still dies on the truthy edge
                // (`x&.foo((y))` on a nil `x` folds to `nil`).
                if method != "!" && subject.is_read(ast, r) && ast.paren_unwrapped(r) {
                    return atom2(Edge::Keep, Edge::Keep);
                }
                if method != "!"
                    && args.iter().any(|a| {
                        subject.is_read(ast, *a) && ast.paren_unwrapped(*a)
                    })
                {
                    return atom2(
                        if nil_safe_nav { Edge::Empty } else { Edge::Keep },
                        Edge::Keep,
                    );
                }
                let recv_is_subject = subject.is_read(ast, r);
                match (method.as_str(), args.as_slice()) {
                    ("!", []) => {
                        let (t, f) = both(r);
                        (f, t)
                    }
                    ("nil?", []) if recv_is_subject => atom2(
                        match self.nilness(interner, ty) {
                            Some(true) => Edge::Keep,
                            Some(false) => Edge::Empty,
                            None => Edge::Other,
                        },
                        match self.nilness(interner, ty) {
                            Some(true) => Edge::Empty,
                            Some(false) => Edge::Keep,
                            None => Edge::Other,
                        },
                    ),
                    // `h.empty?`: the truthy edge keeps the carrier (`if
                    // h.empty?; h.inside; end` fires `for Array`), the
                    // falsey edge narrows to the non-empty shape — the port
                    // declines that to a widen (`non-empty-array[top]`'s
                    // firing is a coverage loss, never an FP —
                    // rigor-rs#451). `analyse_array_emptiness_predicate`
                    // only narrows a `Nominal[Array]` member: a Tuple, a
                    // Constant or a non-Array nominal stays opaque, so the
                    // falsey edge only widens where the reference actually
                    // narrows (`x = []; if x.empty?; else x.frob` fires
                    // `for []`, rigor-rs#820). The class name resolves
                    // through the CORE index — `source.class_name_for_id`
                    // answers `None` for a core-range `ClassId`.
                    ("empty?", []) if recv_is_subject => {
                        let is_array = |ty: TypeId| {
                            matches!(interner.get(ty), Type::Nominal { class, .. }
                                if self.index.class_name_for_id(*class) == Some("Array"))
                        };
                        let falsy = match interner.get(ty) {
                            Type::Union(ms) if ms.iter().any(|m| is_array(*m)) => Edge::Other,
                            _ if is_array(ty) => Edge::Other,
                            _ => Edge::Keep,
                        };
                        atom2(
                            if nil_safe_nav { Edge::Empty } else { Edge::Keep },
                            falsy,
                        )
                    }
                    // `v == nil` / `v != nil`: only the nil comparison
                    // collapses (`narrow_nil` / `narrow_non_nil` — `v ==
                    // nil` truthy on `[1, 2]` is unreachable, `!= nil`
                    // keeps). Other scalar `==`s don't narrow — `v == 1`
                    // on `[1, 2]` still fires inside (rigor-rs#451).
                    //
                    // `x == (lit)` / `(lit) == x` are UNREAD —
                    // `equality_local_literal`'s `static_literal_type`
                    // answers nil for the `ParenthesesNode` itself, so the
                    // equality keeps the carrier on both edges whatever
                    // the literal inside (rigor-rs#820). The comparison
                    // still folds for VALUE (`always-truthy-condition`
                    // fires upstream) — it just narrows no subject.
                    ("==" | "!=", [arg])
                        if (recv_is_subject && ast.paren_unwrapped(*arg))
                            || (subject.is_read(ast, *arg)
                                && ast.paren_unwrapped(r)) =>
                    {
                        atom2(
                            if nil_safe_nav { Edge::Empty } else { Edge::Keep },
                            Edge::Keep,
                        )
                    }
                    // `x < (lit)` / `x.between?((1), 5)` —
                    // `comparison_local_literal` and
                    // `analyse_between_predicate` read
                    // `numeric_literal_node?` (IntegerNode/FloatNode
                    // only): a `ParenthesesNode` operand narrows nothing
                    // upstream, so the carrier keeps on both edges
                    // (rigor-rs#820). The comparison still folds for
                    // VALUE — `always-truthy-condition` fires — it just
                    // narrows no subject.
                    ("<" | "<=" | ">" | ">=", [arg])
                        if (recv_is_subject && ast.paren_unwrapped(*arg))
                            || (subject.is_read(ast, *arg)
                                && ast.paren_unwrapped(r)) =>
                    {
                        atom2(
                            if nil_safe_nav { Edge::Empty } else { Edge::Keep },
                            Edge::Keep,
                        )
                    }
                    ("between?", [lo, hi])
                        if recv_is_subject
                            && (ast.paren_unwrapped(*lo)
                                || ast.paren_unwrapped(*hi)) =>
                    {
                        atom2(
                            if nil_safe_nav { Edge::Empty } else { Edge::Keep },
                            Edge::Keep,
                        )
                    }
                    ("==" | "!=", [arg]) if recv_is_subject => {
                        let nil_arg = matches!(
                            scalar_literal(ast, *arg),
                            Some(Scalar::Nil)
                        );
                        if nil_arg {
                            let eq = method == "==";
                            match self.nilness(interner, ty) {
                                Some(is_nil) if is_nil == eq => atom2(Edge::Keep, Edge::Empty),
                                Some(_) => atom2(Edge::Empty, Edge::Keep),
                                None => atom2(Edge::Other, Edge::Other),
                            }
                        } else {
                            unknown
                        }
                    }
                    // `nil == v` / `nil != v` is the asymmetric twin: the
                    // oracle narrows the subject to its NON-nil shape
                    // (`non-empty-array[top]` fires inside `if nil == h`
                    // on `Array.new`), where `v == nil` deads. The port
                    // declines that mint — `Other`, silent (rigor-rs#451
                    // review).
                    ("==" | "!=", [arg])
                        if subject.is_read(ast, *arg)
                            && matches!(ast.get(r), Node::NilLit { .. }) =>
                    {
                        let eq = method == "==";
                        match self.nilness(interner, ty) {
                            Some(is_nil) if is_nil == eq => atom2(Edge::Keep, Edge::Other),
                            Some(_) => atom2(Edge::Other, Edge::Keep),
                            None => atom2(Edge::Other, Edge::Other),
                        }
                    }
                    ("is_a?" | "kind_of?" | "instance_of?", [c]) if recv_is_subject => {
                        // A guard whose class operand is not a constant
                        // (`h.is_a?(k)` with a local `k`) cannot narrow —
                        // a CONSTANT subject keeps its carrier on both
                        // edges (`if LIM.is_a?(k); LIM.inside; end` fires
                        // `for 1` inside AND after, rigor-rs#454); a local
                        // still declines (widens).
                        //
                        // A ROOTED operand `::C` nothing owns declines too
                        // (`rooted_class_predicate_name` answers nil → the
                        // reference builds NO scopes, so the local keeps its
                        // carrier on BOTH edges — rigor-rs#672).
                        let operand = self.class_operand(ast, *c, span, OperandKind::Predicate);
                        // A rooted operand nothing owns builds NO scopes on
                        // the reference, so the carrier survives on both
                        // edges. A dynamic operand cannot narrow a constant
                        // subject either; a local still declines through
                        // `class_edge` exactly as it did before.
                        if matches!(operand, OperandResolution::Declined)
                            // Pre-#1179 legacy semantics, preserved because
                            // this consolidation is diagnostic-neutral: a
                            // ROOTED but unread operand (the reachable shape
                            // is `(::C)`) took the same no-scopes keep. The
                            // oracle deads the truthy edge of
                            // `nil&.is_a?((::C))`; that pre-existing FP is a
                            // recorded follow-up, not fixed in this slice.
                            || matches!(
                                operand,
                                OperandResolution::Dynamic { rooted: true, .. }
                            )
                            || (matches!(operand, OperandResolution::Dynamic { .. })
                                && matches!(subject, Subject::Const(..)))
                        {
                            (Edge::Keep, Edge::Keep)
                        } else {
                            atom2(
                                self.class_edge(
                                    ast,
                                    *c,
                                    span,
                                    OperandKind::Predicate,
                                    method == "instance_of?",
                                    ty,
                                    true,
                                    interner,
                                    nil_safe_nav,
                                ),
                                self.class_edge(
                                    ast,
                                    *c,
                                    span,
                                    OperandKind::Predicate,
                                    method == "instance_of?",
                                    ty,
                                    false,
                                    interner,
                                    nil_safe_nav,
                                ),
                            )
                        }
                    }
                    ("===", [arg]) if subject.is_read(ast, *arg) && !self.reads_subject(ast, r, subject) => {
                        // A ROOTED `===` operand is NOT declined the way
                        // `is_a?`'s is — `lexical_class_name` keeps the
                        // de-rooted spelling unconditionally, so `::Stat`
                        // still narrows to the (unknown) `Stat` nominal:
                        // the shared resolver keeps it resolved but
                        // unmintable, so `class_edge` treats it as
                        // unorderable (rigor-rs#672).
                        let operand = self.class_operand(ast, r, span, OperandKind::CaseEq);
                        if matches!(operand, OperandResolution::Dynamic { .. })
                            && matches!(subject, Subject::Const(..))
                        {
                            (Edge::Keep, Edge::Keep)
                        } else {
                            atom2(
                                self.class_edge(
                                    ast,
                                    r,
                                    span,
                                    OperandKind::CaseEq,
                                    false,
                                    ty,
                                    true,
                                    interner,
                                    nil_safe_nav,
                                ),
                                self.class_edge(
                                    ast,
                                    r,
                                    span,
                                    OperandKind::CaseEq,
                                    false,
                                    ty,
                                    false,
                                    interner,
                                    nil_safe_nav,
                                ),
                            )
                        }
                    }
                    // `x.respond_to?((:m))` — `static_hash_key` reads the
                    // `ParenthesesNode` and answers nil for it: the
                    // predicate narrows nothing upstream (rigor-rs#820).
                    ("respond_to?", [m]) if recv_is_subject && ast.paren_unwrapped(*m) => {
                        atom2(
                            if nil_safe_nav { Edge::Empty } else { Edge::Keep },
                            Edge::Keep,
                        )
                    }
                    ("respond_to?", [m]) if recv_is_subject => {
                        let name = match ast.get(*m) {
                            Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
                                Some(value.clone())
                            }
                            _ => None,
                        };
                        match name {
                            Some(m) => (
                                self.respond_edge(ty, &m, true, interner),
                                self.respond_edge(ty, &m, false, interner),
                            ),
                            // A dynamic `respond_to?` name cannot narrow a
                            // CONSTANT or a literal-pinned local (`if
                            // File.respond_to?(m); File.frob; end` and
                            // `v = 1; if v.respond_to?(m); v.inside; end`
                            // fire inside AND after, rigor-rs#454); an
                            // unresolvable local still declines (widens).
                            None
                                if matches!(subject, Subject::Const(..))
                                    || matches!(interner.get(ty), Type::Constant(_)) =>
                            {
                                (Edge::Keep, Edge::Keep)
                            }
                            None => (Edge::Other, Edge::Other),
                        }
                    }
                    _ => unknown,
                }
            }
            _ => unknown,
        }
    }

    /// `subject.respond_to?(:m)` (upstream `1be2fd0b`, rigor#1453): the
    /// truthy edge drops every member whose class RBS knows to lack `m`, and
    /// a carrier with no member left reads `Dynamic[top]`. It keeps the
    /// carrier only when the carrier provably has `m`. The falsey edge keeps
    /// it (probe: `unless s.respond_to?(:upcase); s.frob; end` fires `for
    /// "x"`; `unless File.respond_to?(:makedirs)` fires `for
    /// singleton(File)`).
    fn respond_edge(&self, ty: TypeId, method: &str, edge: bool, interner: &Interner) -> Edge {
        if !edge {
            return Edge::Keep;
        }
        let has = match interner.get(ty) {
            Type::Singleton(class) => self
                .source
                .class_name_for_id(*class)
                .map(|n| self.index.class_has_singleton_method(n, method)),
            Type::Constant(_) | Type::Nominal { .. } | Type::Tuple(_) | Type::HashShape(_, _) => self
                .index
                .class_name_of(interner, ty)
                .map(|n| self.index.class_has_method(n, method)),
            _ => None,
        };
        match has {
            Some(true) => Edge::Keep,
            // A carrier whose class provably lacks `m` cannot reach the
            // truthy arm at all — `v.respond_to?(:upcase)` on `v = 1` deads
            // the arm, so the join restores `1` and `v.upcase` fires `for
            // 1` (rigor-rs#454). `None` still declines (widens).
            Some(false) => Edge::Empty,
            None => Edge::Other,
        }
    }

    /// `local.is_a?(C)` / `kind_of?` / `instance_of?` / `C === local` on a
    /// `Constant` or `Nominal` carrier. `Subclass`/`Equal` keeps the carrier on
    /// the truthy edge and collapses it on the falsey one (probes: `until
    /// h.is_a?(Array)` fires `for Array`, `while h.is_a?(Array)` is silent
    /// after the loop); `Disjoint` is the mirror image (`while
    /// h.is_a?(String)` fires after the loop and is silent inside), and an
    /// unorderable guard keeps the carrier on its falsey edge. Every other
    /// answer — a proper subclass guard that narrows, an unorderable guard's
    /// widening truthy edge — declines.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn class_edge(
        &self,
        ast: &LoweredAst,
        class_node: NodeId,
        use_span: Span,
        kind: OperandKind,
        exact: bool,
        ty: TypeId,
        edge: bool,
        interner: &Interner,
        nil_safe_nav: bool,
    ) -> Edge {
        // The carrier the class test sees: a `Singleton[C]` is the CLASS
        // OBJECT `C`, which answers `is_a?`/`===` as `Class` (`File.is_a?
        // (Class)` keeps `singleton(File)`, rigor-rs#454); a `Constant` or
        // `Nominal` reads its own class. Anything else declines.
        let carrier = match interner.get(ty) {
            Type::Singleton(_) => Some("Class".to_string()),
            // A shape carrier reads its own class — `h = []` answers
            // `is_a?` as `Array` (`while h.is_a?(Unknown); end` keeps `[]`
            // at `h.frob`, rigor-rs#454 review).
            Type::Tuple(_) => Some("Array".to_string()),
            Type::HashShape(_, _) => Some("Hash".to_string()),
            Type::Constant(_) | Type::Nominal { .. } => {
                self.index.class_name_of(interner, ty).map(|s| s.to_string())
            }
            _ => None,
        };
        let (class, mintable) = match self.class_operand(ast, class_node, use_span, kind) {
            OperandResolution::Resolved { class, mintable, .. } => (class, mintable),
            // A rooted predicate operand nothing owns builds no scopes on the
            // reference. Its caller normally keeps both edges before reaching
            // here; keeping here too makes this total for direct `case`
            // consumers without re-deriving the rooted sniff.
            OperandResolution::Declined => return Edge::Keep,
            // A parenthesised operand is UNREAD (`static_class_name` reads
            // the `ParenthesesNode` and answers nil, rigor-rs#820): it guards
            // nothing at all, so the carrier survives on whichever edge this
            // is — except a provably-nil `&.` carrier, whose truthy edge is
            // still dead (`nil&.is_a?` is `nil`). A non-parenthesised dynamic
            // operand is merely undecidable here.
            OperandResolution::Dynamic { parenthesized: true, .. } => {
                return if nil_safe_nav && edge { Edge::Empty } else { Edge::Keep };
            }
            OperandResolution::Dynamic { parenthesized: false, .. } => return Edge::Other,
        };
        if !mintable {
            // A guard constant the walk cannot mint a class for
            // (`File.is_a?(SubClass)` on a project-defined `SubClass`,
            // `h.is_a?(UnknownZzzClass)` on `[1, 2]` — rigor-rs#451) is
            // unorderable: the truthy edge widens, the falsey edge keeps
            // (`unless …; File.frob` fires `for singleton(File)`,
            // rigor-rs#454 review; fixture `b15b` stays silent).
            return match edge {
                true => Edge::Other,
                false => Edge::Keep,
            };
        }
        let Some(carrier) = carrier else {
            return Edge::Other;
        };
        if exact {
            // `instance_of?` collapses on any name mismatch (`exact:` path);
            // an exact match keeps on the truthy edge, while its falsey edge
            // is left undecided.
            return match (carrier == class, edge) {
                (true, true) => Edge::Keep,
                (true, false) => Edge::Other,
                (false, true) => Edge::Empty,
                (false, false) => Edge::Keep,
            };
        }
        match (self.index.class_ordering(&carrier, &class), edge) {
            (ClassOrdering::Subclass | ClassOrdering::Equal, true) => Edge::Keep,
            // A COVERING guard's falsey edge: a LITERAL carrier is decided
            // (`[1, 2].is_a?(Array)` can only be true — the else arm is
            // dead and the join keeps `[1, 2]`), while a nominal mints the
            // complement (`non-empty-array[top]` fires on the oracle —
            // `Other`, the port's decline, stays silent) — rigor-rs#451.
            (ClassOrdering::Subclass | ClassOrdering::Equal, false)
                if matches!(
                    interner.get(ty),
                    Type::Tuple(_) | Type::HashShape(_, _) | Type::Constant(_)
                ) =>
            {
                Edge::Empty
            }
            (ClassOrdering::Subclass | ClassOrdering::Equal, false) => Edge::Other,
            (ClassOrdering::Disjoint, true) => Edge::Empty,
            (ClassOrdering::Disjoint, false) => Edge::Keep,
            // The falsey edge of an unorderable guard keeps the carrier
            // (`begin … end while h.is_a?(Unknown)` fires `for Array` after
            // the loop) — only its truthy edge widens. A PROPER-SUBCLASS
            // guard's falsey edge also keeps (`unless File.is_a?
            // (SubOfClass); File.frob` fires `for singleton(File)`,
            // rigor-rs#454 review) — the truthy edge still narrows.
            (ClassOrdering::Unknown | ClassOrdering::Superclass, false) => Edge::Keep,
            _ => Edge::Other,
        }
    }
}

impl<'i> Typer<'i> {
    /// Whether `id`'s span holds a read of `subject` (span containment, so
    /// a read an unmodelled construct keeps off the child links still
    /// counts — the decline side).
    pub(crate) fn reads_subject(&self, ast: &LoweredAst, id: NodeId, subject: &Subject) -> bool {
        let span = ast.get(id).span();
        self.reach_index(ast).nodes_within(ast, span).any(|n| subject.is_read(ast, n))
    }

    /// Every subject read inside `id`'s span, deduplicated, in start order.
    pub(crate) fn subjects_within(&self, ast: &LoweredAst, id: NodeId) -> Vec<(Subject, NodeId)> {
        let idx = self.reach_index(ast);
        let span = ast.get(id).span();
        let mut out: Vec<(Subject, NodeId)> = Vec::new();
        for n in idx.nodes_within(ast, span) {
            if let Some(s) = Subject::of(ast, n) {
                if !out.iter().any(|(o, _)| *o == s) {
                    out.push((s, n));
                }
            }
        }
        out
    }

    /// `Some(true)` when every value of `ty` is truthy, `Some(false)` when
    /// every value is falsey, `None` otherwise (and for `Dynamic`/`Top`).
    fn truthiness(&self, interner: &Interner, ty: TypeId) -> Option<bool> {
        match interner.get(ty) {
            Type::Constant(s) => Some(!matches!(s, Scalar::Nil | Scalar::Bool(false))),
            Type::Tuple(_) | Type::HashShape(_, _) | Type::Singleton(_) => Some(true),
            Type::Nominal { .. } => self.nominal_excludes(interner, ty, "FalseClass")
                .then(|| self.nominal_excludes(interner, ty, "NilClass"))
                .and_then(|ok| ok.then_some(true)),
            _ => None,
        }
    }

    /// `Some(true)` when `ty` is exactly `nil`, `Some(false)` when it is
    /// never `nil`, `None` otherwise.
    fn nilness(&self, interner: &Interner, ty: TypeId) -> Option<bool> {
        match interner.get(ty) {
            Type::Constant(s) => Some(matches!(s, Scalar::Nil)),
            Type::Tuple(_) | Type::HashShape(_, _) | Type::Singleton(_) => Some(false),
            Type::Nominal { .. } => self.nominal_excludes(interner, ty, "NilClass").then_some(false),
            _ => None,
        }
    }

    /// Whether a `Nominal` carrier provably cannot hold an instance of
    /// `other` (`NilClass` / `FalseClass`): its class resolves and is
    /// neither `other` nor one of its ancestors (`Object`, `Kernel`, …).
    fn nominal_excludes(&self, interner: &Interner, ty: TypeId, other: &str) -> bool {
        let Some(name) = self.index.class_name_of(interner, ty) else {
            return false;
        };
        matches!(
            self.index.class_ordering(other, name),
            ClassOrdering::Disjoint | ClassOrdering::Superclass
        )
    }
}

/// The body extent of a literal block (`Call::block_span`) or the span of a
/// `->` — the closures whose scope a loop inside them narrows.
pub(crate) fn closure_extent(n: &Node) -> Option<Span> {
    match n {
        Node::Call { block_span: Some(b), .. } => Some(*b),
        Node::Lambda { span, .. } => Some(*span),
        _ => None,
    }
}
