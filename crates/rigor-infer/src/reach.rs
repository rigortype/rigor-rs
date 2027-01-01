//! Argument reach: what the REFERENCE's type for an argument expression can
//! hold ([`Reach`], computed by [`Typer::arg_reach`] and its local / ivar /
//! cvar / gvar / chain arms) — the gate of the #521 / #1021 untyped-argument
//! declines — with the definite-assignment and untyped-root helpers behind it.

use std::rc::Rc;

use rigor_parse::{LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::Scalar;

use crate::dead::DeadPositions;
use crate::folding;
use crate::reach_index::{LocalEvent, LocalWrite, ReachIndex, ScopeNode};
use crate::reach_memo::{
    ast_identity, audit_mode, deps_match, id_bit, same_dead, stack_id, KillKey, KillRec,
    KillScan, KillSeg, TruthyKey, MAX_KILL_CELLS,
};
use crate::Typer;

/// `local_reach` deliberately has no reaching-write fan-out cap. The #436
/// cap (256 writes) was a pre-#441 safeguard for this backward walk's W^4
/// band; it was never output-neutral, since the reference still answers the
/// join where the cap declined (rigor-rs#442 and the x6 family). #700
/// re-measured it after write-loop absorption: the generated lexer outliers
/// and the standing sweep keep the same diagnostics without it, and their
/// wall time stays in the same band, while synthetic precise-only bands cost
/// the same with or without the cap. The absorption guard below is the
/// remaining exact cut: once the join is saturated, later writes cannot
/// change the answer.
impl<'i> Typer<'i> {
    /// What can the REFERENCE's type for this argument expression hold? — the
    /// gate of the #521 / #1021 declines (see [`Typer::type_implicit_self_call`]
    /// and [`Typer::rbs_dispatch_declines_on_untyped_arg`]).
    ///
    /// Upstream asks `imprecise_arg?(t)` (#1021, `5496acd6`): is the argument the
    /// bare untyped carrier `Dynamic[Top]`, OR a UNION with such a member
    /// (`Dynamic[top] | "x"`)? Either one skips the strict and alias overload
    /// passes, so the gradual pass answers every overload that accepts ALL of
    /// the union's members and the dispatch joins their returns.
    /// [`Reach::untyped`] is that question; the other two flags describe the
    /// union's precise members, which only `rand` needs (see [`Reach`]).
    ///
    /// rigor-rs cannot answer this from the argument's TYPE. A use site inside a
    /// method body reads an EMPTY `TypeEnv` (the rules layer's `ScopedEnv::at`:
    /// a Ruby method body is an independent local scope, and reading the flat
    /// top-level env there typed the wrong value — two `wrong-arity` and two
    /// `undefined-method` false positives on rigor-survey), so EVERY def-body
    /// local read answers `Dynamic[top]` here. `def f(u) = Float(u)`
    /// (reference-SILENT) and `s = "x"; Float(s)` (reference-FIRING) are
    /// literally the same `TypeId` at this call site.
    ///
    /// So the answer is a SYNTACTIC reach analysis over the argument's ROOT (a
    /// local, ivar, cvar, gvar or constant — [`untyped_expr_root`]): which
    /// VALUES can reach this read, and is any of them untyped on the reference?
    /// Each root kind has its own arm, a port of how the reference seeds that
    /// kind of variable; the value side is [`Typer::expr_reach`]. A class-GUARD
    /// on a local (`is_a?` & co., `case`) still refuses outright — the
    /// reference narrows the parameter to a Nominal and fires (rows
    /// q6/q8/q9/q10/a25/a31, and l29 where the guard follows a `Dynamic | "x"`
    /// rebind).
    ///
    /// Every error in this analysis must fall on the DECLINE side: a value the
    /// port cannot place is untyped ([`Reach::UNKNOWN`]), because a decline
    /// withholds a diagnostic (a coverage loss) while a wrong precise answer
    /// mints one the reference does not emit.
    ///
    /// COST: two arena scans per root visited, so quadratic in the number of
    /// such folds per file. Measured on a synthetic worst case (9000 lines, 4500
    /// `Float`/`Integer`/`Array` calls on bare parameters): 1.48s vs 0.89s user
    /// for the same file with literal arguments, where the `type_of` gate keeps
    /// the helper from running at all. Real files carry a handful of these.
    /// #332 widened the trigger a little — `arg_reach` also runs on
    /// nominal-typed arguments of `Constant`-receiver calls and non-bare joins,
    /// though literal arguments still short-circuit in [`Typer::expr_reach`]
    /// before any scan. Revisit if a sweep file regresses.
    pub(crate) fn arg_reach(&self, ast: &LoweredAst, arg: NodeId) -> Reach {
        self.expr_reach(ast, arg, &mut Vec::new())
    }

    /// The reach of a `case` subject: the ordinary reach analysis, except a
    /// bare local skips every guard event (the `case` guard narrows the
    /// value but does not change what can reach it) and a subject write
    /// reads the reach of its stored value.
    pub(crate) fn case_subject_reach(&self, ast: &LoweredAst, subject: NodeId) -> Reach {
        match ast.get(subject) {
            Node::LocalVariableRead { name, span, .. } => self
                .local_reach_uncached(
                    ast,
                    name,
                    *span,
                    &mut vec![format!("{name}@{}", span.0)],
                    false,
                    true,
                )
                .0,
            Node::LocalVariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. } => self.arg_reach(ast, *value),
            _ => self.arg_reach(ast, subject),
        }
    }

    /// The VALUE side of [`Typer::arg_reach`]: what the reference's type for
    /// the value of expression `id` can hold. A branching value (`c ? "x" : s`,
    /// `s || "x"`, an `if`/`case` used as a value) is the join of its arms — the
    /// reference unions them, so one untyped arm makes the whole value
    /// imprecise (row l31). A literal is precise; anything else goes through its
    /// root ([`Typer::chain_reach`]).
    ///
    /// Memoized per node through [`Typer::expr_reach_memo`]: `arg_reach` asks this
    /// once per call-site argument, and each level of a deep chain recurses
    /// into the next — without the memo a right-nested chain re-walks its
    /// suffix per level and per call site (rigor-rs#424's cubic blow-up).
    fn expr_reach(&self, ast: &LoweredAst, id: NodeId, seen: &mut Vec<String>) -> Reach {
        self.expr_reach_memo(ast, id, seen, |s, a, i, seen| {
            s.expr_reach_uncached(a, i, seen)
        })
    }

    fn expr_reach_uncached(&self, ast: &LoweredAst, id: NodeId, seen: &mut Vec<String>) -> Reach {
        match ast.get(id) {
            Node::If {
                predicate,
                then_body,
                else_body,
                is_unless,
                ..
            } => match self.expr_truthiness(ast, *predicate, seen) {
                // rigor-rs#368 — `live_branch_for_if`: a folded predicate
                // contributes only the live arm's value; the dead arm's
                // writes and expressions are never evaluated.
                Some(truthy) => self.body_value_reach(
                    ast,
                    if truthy != *is_unless {
                        then_body
                    } else {
                        else_body
                    },
                    seen,
                ),
                None => self
                    .body_value_reach(ast, then_body, seen)
                    .join(self.body_value_reach(ast, else_body, seen)),
            },
            Node::Logical { left, right, .. } => {
                self.expr_reach(ast, *left, seen).join(self.expr_reach(ast, *right, seen))
            }
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                self.body_value_reach(ast, body, seen)
            }
            // A recovery / inert carrier's value is not its last recovered child
            // (`s rescue nil` may be `nil`; `defined?(s)` is a String or `nil`).
            Node::Statements { .. } => Reach::UNKNOWN,
            // Also the carrier an `if`'s `else` clause lowers to (no clauses).
            Node::BeginRescue { body, clauses, .. } => {
                let mut reach = self.body_value_reach(ast, body, seen);
                for c in clauses {
                    // rigor-rs#368 — `live_rescues`: a terminating arm's value
                    // does not join the `begin`'s type.
                    if self.rescue_clause_exits(ast, &c.body, seen) {
                        continue;
                    }
                    reach = reach.join(self.body_value_reach(ast, &c.body, seen));
                }
                reach
            }
            Node::Case { branches, else_body, .. } => {
                let mut reach = self.body_value_reach(ast, else_body, seen);
                for &b in branches {
                    reach = reach.join(match ast.get(b) {
                        Node::When { body, .. } => self.body_value_reach(ast, body, seen),
                        _ => Reach::UNKNOWN,
                    });
                }
                reach
            }
            Node::StringLit { .. }
            | Node::FloatLit { .. }
            | Node::SymbolLit { .. }
            | Node::NilLit { .. }
            | Node::TrueLit { .. }
            | Node::FalseLit { .. } => Reach::LITERAL,
            // Precise literals the reference does NOT carry as `Type::Constant`
            // — an interpolated string / symbol is its literal-string carrier,
            // an Array / Hash literal a `Tuple` / `HashShape` — so a
            // `Constant`-receiver call with one cannot value-fold either
            // (`"abc"[[1]]` keeps the `String | nil` join, rigor-rs#332).
            Node::InterpolatedString { .. }
            | Node::InterpolatedSymbol { .. }
            | Node::ArrayLit { .. }
            | Node::HashLit { .. } => Reach::PINLESS,
            // `0` is a `Type::Constant` on the reference like any other
            // integer literal — `"abc"[0]` folds to `"a"`.
            Node::IntegerLit { .. } => Reach::LITERAL,
            // A range literal pins to `Constant[Range]` on the reference only
            // when every endpoint is static — a literal or an expression it
            // types `Type::Constant` (`static_range_endpoint`). A non-static
            // endpoint leaves `Nominal[Range]` — still precise, but no `Constant`-receiver call folds through it:
            // `"abc"[v..]` keeps `String | nil` (#332).
            Node::Range { left, right, .. } => Reach {
                untyped: false,
                precise: true,
                multi: false,
                pinned: [left, right].iter().all(|e| match e {
                    Some(e) => self.expr_reach(ast, *e, seen).pins_one_constant(),
                    None => true,
                }),
            },
            _ => {
                // The reference pins `Type::Constant` whenever every reaching
                // value folds to ONE scalar — a literal, a call whose operands
                // pin (`"x".to_i` -> `Constant[0]`, `1 + 1` -> `Constant[2]`
                // — the `ConstantFolding` whitelist `folding::fold`
                // implements), or a chain through a pinned local (`w = v + 1`
                // with `v = 1`, and `v = 1; v = 1 if c`, whose `1 | 1` the
                // member fold still collapses to `Constant[1]`). That is
                // [`Typer::expr_scalar`]; a hit here is exactly `pinned`
                // (rigor-rs#332).
                if self.expr_scalar(ast, id, seen).is_some() {
                    return Reach::LITERAL;
                }
                let mut reach = self.chain_reach(ast, id, seen);
                // The operands of a call COMPOSE into its result rather than
                // alternate like branch arms: an untyped or multi-valued
                // argument makes the reference's type for the call carry that
                // carrier (`1 + v` is `2 | 3` when `v` is `1 | 2`, #332), while
                // a precise receiver plus a precise argument still make ONE
                // value — so the arg folds in by `compose`, not `join`.
                let mut cur = id;
                while let Node::Call { receiver, args, .. } = ast.get(cur) {
                    for &a in args {
                        reach = reach.compose(self.expr_reach(ast, a, seen));
                    }
                    match receiver {
                        Some(r) => cur = *r,
                        None => break,
                    }
                }
                reach
            }
        }
    }

    /// The single `Scalar` every value reaching `id` folds to — the foldable
    /// view of [`Reach::pinned`] (rigor-rs#332). `Some` only when the
    /// expression is a literal scalar, a call whose operand pins let
    /// [`folding::fold`] answer a scalar (`"x".upcase`, `1 + v` with `v = 1`),
    /// or a local whose reaching values all pin to the SAME scalar —
    /// `v = 1; v = 1 if c` still collapses to `Constant[1]` on the reference,
    /// which is why the gate is `pin.is_some()`, not `!multi`. `None` is the
    /// decline side: an unpinned operand, a `fold` miss (`to_i` is not in the
    /// whitelist), an untyped or imprecise reach.
    ///
    /// Shares `seen` with the reach walk — a local's read is keyed exactly as
    /// [`Typer::root_reach`] keys a `Local` root, so a self-referential write
    /// (`while c; v = "abc"[v]; end`) terminates on the decline side.
    ///
    /// Memoized per node through [`Typer::expr_scalar_memo`] (rigor-rs#424); a
    /// literal leaf answers without touching the memo.
    pub(crate) fn expr_scalar(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        seen: &mut Vec<String>,
    ) -> Option<Scalar> {
        if let Some(scalar) = literal_scalar(ast, id) {
            return Some(scalar);
        }
        self.expr_scalar_memo(ast, id, seen, |s, a, i, seen| {
            s.expr_scalar_uncached(a, i, seen)
        })
    }

    fn expr_scalar_uncached(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        seen: &mut Vec<String>,
    ) -> Option<Scalar> {
        if let Some(scalar) = literal_scalar(ast, id) {
            return Some(scalar);
        }
        match ast.get(id) {
            Node::LocalVariableRead { name, span } => {
                let key = format!("{name}@{}", span.0);
                if self.seen_contains(seen, &key) || seen.len() >= 4 {
                    return None;
                }
                seen.push(key);
                let (reach, pin) = self.local_reach(ast, name, *span, seen, false);
                seen.pop();
                // `pin` is only worth anything beside a precise reach — every
                // contributor having folded to the same scalar is meaningless
                // when `Dynamic[top]` can also reach.
                if reach.precise && !reach.untyped {
                    pin
                } else {
                    None
                }
            }
            // `!q` folds ONLY through the oracle's BOOL_UNARY / NIL_UNARY
            // boundary (`constant_folding.rb:174-175`): a Bool/Nil pin
            // negates to the opposite `Constant` (`!true`, `!nil`), while
            // every other scalar receiver falls to the universal dispatch's
            // `:! => BOOL` NOMINAL (`universal_object_dispatch.rb:63`) — so
            // `predicate_certainty` declines and BOTH arms stay live:
            // `q = "x"; if !q` dead-folds nothing on the oracle (probed:
            // the arm is live AND the predicate silent). `folding::fold`
            // already holds exactly that boundary, so this path delegates
            // rather than negating raw truthiness — the round-2 #368 review
            // caught the previous `matches!(s, Nil | Bool(false))` version
            // minting `Constant[false]` for `!"x"` (arm wrongly dead, plus
            // the `def neg; !"x"; end` strict-subset FP).
            Node::Call { receiver: Some(recv), method, args, .. }
                if method == "!" && args.is_empty() =>
            {
                self.expr_scalar(ast, *recv, seen)
                    .and_then(|s| folding::fold(&s, "!", &[]))
            }
            // `q.is_a?(C)` / `kind_of?` / `instance_of?` on a pinned scalar
            // against a `ConstantRead` class. The generic `fold` path cannot
            // reach it (the class operand is a constant, not a scalar), but
            // the predicate fold needs it — `q = "x"; if q.is_a?(Integer)`
            // is certainty-dead on the oracle.
            Node::Call { receiver: Some(recv), method, args, .. }
                if matches!(method.as_str(), "is_a?" | "kind_of?" | "instance_of?") =>
            {
                let recv_scalar = self.expr_scalar(ast, *recv, seen)?;
                let [arg] = args.as_slice() else {
                    return None;
                };
                let Node::ConstantRead {
                    name: class,
                    dynamic_base: false,
                    ..
                } = ast.get(*arg)
                else {
                    return None;
                };
                // `q.is_a?((C))` does not fold — the reference's class
                // operand test (`static_class_name`) answers nil for the
                // `ParenthesesNode` itself, so the guard is unread and the
                // predicate stays undecided (rigor-rs#820).
                if ast.paren_unwrapped(*arg) {
                    return None;
                }
                let own = folding::scalar_class(&recv_scalar);
                if own == class.as_str() {
                    Some(Scalar::Bool(true))
                } else if method == "instance_of?" {
                    // `instance_of?` is exact-class only.
                    Some(Scalar::Bool(false))
                } else {
                    // `is_a?`/`kind_of?` answer through ancestors
                    // (`1.is_a?(Numeric)` is true); an unmodelled hierarchy
                    // declines rather than fold false.
                    self.index
                        .ancestor_names(own)
                        .map(|anc| Scalar::Bool(anc.contains(&class.as_str())))
                }
            }
            Node::Call { receiver: Some(recv), method, args, .. } => {
                let recv_scalar = self.expr_scalar(ast, *recv, seen)?;
                let arg_scalars = args
                    .iter()
                    .map(|&a| self.expr_scalar(ast, a, seen))
                    .collect::<Option<Vec<_>>>()?;
                if folding::sidecar_blows_up(method, &arg_scalars) {
                    return None;
                }
                // rigor-rs#1347: `nil?` on a non-nil scalar whose class failed
                // to build reads `Dynamic[top]` on the reference; only the
                // `NIL_UNARY` constant fold on a nil literal survives.
                if method == "nil?"
                    && arg_scalars.is_empty()
                    && !matches!(recv_scalar, Scalar::Nil)
                    && self.index.instance_receiver_failed(folding::scalar_class(&recv_scalar))
                {
                    return None;
                }
                folding::fold(&recv_scalar, method, &arg_scalars)
            }
            _ => None,
        }
    }

    /// The value of a statement list — its last statement, or `nil` when empty
    /// (an `if` with no `else`).
    fn body_value_reach(&self, ast: &LoweredAst, body: &[NodeId], seen: &mut Vec<String>) -> Reach {
        match body.last() {
            Some(&last) => self.expr_reach(ast, last, seen),
            None => Reach::LITERAL,
        }
    }

    /// A root read, or a call CHAIN over one. An arbitrary chain over an untyped
    /// root is untyped on the reference as well (a method on `Dynamic[Top]`
    /// answers `Dynamic[Top]`) — which is what reaches fixture 60's
    /// `Float(kwargs[:upload_duration])` — and a chain over a union keeps that
    /// untyped member beside whatever the precise members answer. A chain over
    /// a precise root is precise, but never a `rand`-safe literal. An
    /// expression with no root (an implicit-self call, `self`) is precise —
    /// UNLESS the link itself is `dynamic_top` on the reference
    /// (rigor-rs#368): an unresolved implicit-self call (`Float(q)` with `q`
    /// never bound — `call.unresolved-toplevel` already names it at file
    /// scope), a bare `self` outside any class/module, or a call whose
    /// pinned receiver's class lacks the method (`Float(x.no_such)` — the
    /// inner `call.undefined-method` fires, but the value it feeds is
    /// `dynamic_top`, so the `Float` declines).
    fn chain_reach(&self, ast: &LoweredAst, id: NodeId, seen: &mut Vec<String>) -> Reach {
        let mut cur = id;
        for _ in 0..8 {
            let Node::Call {
                receiver, method, ..
            } = ast.get(cur)
            else {
                break;
            };
            match receiver {
                Some(r) => {
                    if let Some(cls) = self.expr_receiver_class(ast, *r, seen) {
                        // `cls`'s whole chain is loaded and lacks `method` ⇒
                        // witnessed-absent ⇒ the link types `dynamic_top`.
                        if !self.index.class_has_method(cls, method) {
                            return Reach::UNTYPED;
                        }
                    }
                    cur = *r;
                }
                None => {
                    if !self.implicit_self_resolves(ast, cur, method) {
                        return Reach::UNTYPED;
                    }
                    break;
                }
            }
        }
        if let Node::SelfExpr { span } = ast.get(cur) {
            if self.enclosing_prefix(*span).is_empty() {
                return Reach::UNTYPED;
            }
            return Reach::OPAQUE;
        }
        let Some(root) = untyped_expr_root(ast, id, 8) else { return Reach::OPAQUE };
        let reach = self.root_reach(ast, &root, ast.get(id).span(), seen);
        if matches!(ast.get(id), Node::Call { .. }) {
            Reach {
                untyped: reach.untyped,
                precise: reach.precise,
                multi: reach.multi,
                // A call over even a pinned literal is only `pinned` on the
                // reference when the call itself folds to a `Constant`
                // (`"x".to_i` -> `Constant[0]`), which this analysis cannot
                // see — the conservative `false` (rigor-rs#332).
                pinned: false,
            }
        } else {
            reach
        }
    }

    /// The class a pinned receiver dispatches on for the missing-method link
    /// check — `expr_scalar` carries the value, [`folding::scalar_class`] the
    /// class that value's calls dispatch against.
    fn expr_receiver_class(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        seen: &mut Vec<String>,
    ) -> Option<&'static str> {
        self.expr_scalar(ast, id, seen)
            .map(|s| folding::scalar_class(&s))
    }

    /// Whether the receiverless (`implicit-self`) call `call_id` resolves to
    /// anything the reference could type. The gates mirror
    /// `call.unresolved-toplevel`'s silence envelope: at file scope a
    /// toplevel `def`, an `Object`/`Kernel` surface name, or `gem`; inside a
    /// class/module body additionally the enclosing class's own project
    /// methods (and any core class surface the qualified name loads). An
    /// unresolved call types `dynamic_top` on the reference — never a
    /// dispatchable value — so `chain_reach` answers untyped.
    fn implicit_self_resolves(&self, ast: &LoweredAst, call_id: NodeId, method: &str) -> bool {
        if method == "gem" {
            return true;
        }
        // `puts`/`raise`/`p` and friends live on Object's (Kernel-included)
        // instance surface at every scope.
        if self.index.class_has_method("Object", method) {
            return true;
        }
        if self.source.is_toplevel_def(Some(ast.file_key()), method)
            || self.toplevel_def_in_file(ast, method)
        {
            return true;
        }
        let prefix = self.enclosing_prefix(ast.get(call_id).span());
        if prefix.is_empty() {
            return false;
        }
        let qual = prefix.join("::");
        self.source
            .project_declares_method(self.file_key(), &qual, method)
            || self.index.class_has_method(&qual, method)
    }

    /// A `def <name>` at FILE scope in this AST — the same-file fallback for
    /// `is_toplevel_def` when the `Typer` was built on an empty
    /// [`crate::SourceIndex`] (unit tests). Definitions nested inside a
    /// class/module/def are not file-scope. The set is the index's
    /// ([`ReachIndex::toplevel_def`](crate::reach_index::ReachIndex::toplevel_def)).
    fn toplevel_def_in_file(&self, ast: &LoweredAst, name: &str) -> bool {
        self.reach_index(ast).toplevel_def(name)
    }

    /// Dispatch a root to its arm. `seen` carries the `(root, position)` pairs
    /// already on the recursion, so a self-referential value (`s = s.to_s`,
    /// `@x = @x.foo`) terminates. A revisited pair contributes NOTHING — the
    /// least fixpoint, which is exact here: an untyped value can only originate
    /// from a non-cyclic source (a parameter, an unwritten variable, an
    /// untyped write), and every such source is joined in by the outer visit.
    /// Running out of depth instead answers [`Reach::UNKNOWN`] — the decline
    /// side.
    fn root_reach(
        &self,
        ast: &LoweredAst,
        root: &UntypedRoot,
        use_span: rigor_parse::Span,
        seen: &mut Vec<String>,
    ) -> Reach {
        let key = format!("{}@{}", root.spelling(), use_span.0);
        if self.seen_contains(seen, &key) {
            return Reach::NONE;
        }
        if seen.len() >= 4 {
            return Reach::UNKNOWN;
        }
        seen.push(key);
        let reach = match root {
            UntypedRoot::Local(name) => self.local_reach(ast, name, use_span, seen, false).0,
            UntypedRoot::Ivar(name) => self.ivar_reach(ast, name, use_span, seen),
            UntypedRoot::Cvar(name) => self.cvar_reach(ast, name, use_span, seen),
            UntypedRoot::Gvar(name) => self.gvar_reach(ast, name, seen),
            UntypedRoot::Const(name, rooted) => {
                if self.const_is_reference_untyped(name, *rooted, use_span) {
                    Reach::UNTYPED
                } else {
                    Reach::OPAQUE
                }
            }
        };
        seen.pop();
        reach
    }

    /// The LOCAL arm of [`Typer::root_reach`].
    ///
    /// The REGION whose writes and guards decide the answer is the innermost
    /// enclosing `def`. With NO enclosing `def` the use site must sit directly
    /// in a PROC-LIKE binder body (`->`, `lambda {}`, `proc {}`, `Proc.new {}`),
    /// whose parameters the reference carries as `Dynamic[Top]` exactly like a
    /// method's (rows r6/r7/r8, and the gitlab-foss `filter_evaluator.rb:15`
    /// site); the region is then the whole file, and writes inside an unrelated
    /// `def` are excluded as a different scope. An ORDINARY block's parameter
    /// is deliberately NOT admitted there — the reference types it from the RBS
    /// yield (`[1, 2].each { |x| Float(x) }` fires `for 1.0`, row m11) — so the
    /// innermost binder must be proc-like. A write INSIDE a `->` body never
    /// binds on the reference (rows r11/p13), while the `lambda {}` / `proc {}`
    /// / ordinary-block spellings DO (rows m1/m2/m6/m13), so a
    /// `Node::Lambda`-interior write is skipped and every other write counts.
    ///
    /// Inside the region the reaching values are, flow-approximately:
    ///
    /// * the local's INITIAL value — untyped for a parameter (the reference
    ///   carries every parameter kind, defaults and keywords included, as
    ///   `Dynamic[Top]`: rows l14-l17), and `nil` for a plain local. A name the
    ///   `def` does not list as a parameter can still be a BLOCK parameter
    ///   (which the arena does not record) when the read sits inside a block;
    ///   it is then taken as untyped unless the region writes it OUTSIDE every
    ///   block around the read (a captured outer local, row l5). A local with
    ///   no write at all is untyped for the same reason (a pattern or `for`
    ///   binding is not an arena write either).
    /// * every write of the name — EXCEPT that a DEFINITE assignment on the
    ///   read's statement path ([`latest_definite_assignment`]) cuts off the
    ///   initial value and every earlier write: `s = "x"; Float(s)` fires (rows
    ///   q4/l04), and so does an `if`/`else` that rebinds on BOTH arms (row l05),
    ///   while a conditional rebind leaves the parameter reachable — the
    ///   reference's `Dynamic[top] | "x"`, which #1021 declines on (rows a7/a20,
    ///   l01/l09/l11/l19/l23/l24). A write lexically AFTER the read only counts
    ///   when a loop or block can carry it back round (row l27 — the
    ///   parameter itself reaches the read there).
    /// * `x ||= v` / `x += v` / `x &&= v` never cut anything off (each may keep
    ///   the old value) and add `v`'s reach — so `s ||= "x"` over a parameter
    ///   declines (row q3, retracted upstream by #1021) while `t = nil; t ||=
    ///   "x"` still fires (row l06).
    ///
    /// A `rescue => name` binding and a class guard refuse the whole test (the
    /// reference types both precisely). With `skip_class_guards` a guard of the
    /// exact shape `root.is_a?(C)` / `kind_of?` / `instance_of?` is instead
    /// stepped over, so the caller can ask what reaches the root BEFORE the
    /// guard narrows it ([`Typer::arg_is_guarded_parameter`]); every other guard
    /// shape (`C === root`, a `case`) still refuses.
    ///
    /// The pair's second half is the PIN: `Some(s)` when every value that can
    /// reach the read folds to the same scalar `s` — a single write's literal
    /// or foldable chain, or several writes whose scalars agree (`v = 1; v =
    /// 1 if c` — the reference's member fold still collapses `1 | 1` to
    /// `Constant[1]`, rigor-rs#332). It stays `None` on an untyped, opaque,
    /// disagreeing or unscalarable (`op=`, multi-write) contributor — every
    /// early return carries `None` — and is only meaningful to callers beside
    /// the returned [`Reach`] (see [`Typer::expr_scalar`]).
    ///
    /// Callers go through the memoizing [`Typer::local_reach`]
    /// (rigor-rs#422, `reach_memo.rs`).
    pub(crate) fn local_reach_uncached(
        &self,
        ast: &LoweredAst,
        root: &str,
        use_span: rigor_parse::Span,
        seen: &mut Vec<String>,
        skip_class_guards: bool,
        skip_all_guards: bool,
    ) -> (Reach, Option<Scalar>) {
        let contains = |s: rigor_parse::Span, i: rigor_parse::Span| s.0 <= i.0 && i.1 <= s.1;
        // Every scan below that reads only the syntax tree comes from the
        // per-AST tables (rigor-rs#422); the per-read filters still run here.
        let idx = self.reach_index(ast);
        // One pass over the index's scope shapes: the innermost `def` around
        // the use site, the narrowest binder (a `def`, a `->`, or any
        // block-bearing call) around it, and every block extent around it.
        let mut def: Option<(rigor_parse::Span, NodeId)> = None;
        let mut binder: Option<(rigor_parse::Span, bool)> = None;
        let mut blocks_around: Vec<rigor_parse::Span> = Vec::new();
        let mut loop_spans: Vec<rigor_parse::Span> = Vec::new();
        // `true` once an enclosing literal block binds `root` as a parameter
        // (`|n|`, `|;l|`, `it`, `_1.._9` — `block_params` covers every form):
        // the read resolves the yielded value, never an outer write.
        let mut block_param_bound = false;
        let mut note_binder = |span: rigor_parse::Span, proc_like: bool| {
            if contains(span, use_span) {
                let narrower = binder.is_none_or(|(b, _)| span.1 - span.0 < b.1 - b.0);
                if narrower {
                    binder = Some((span, proc_like));
                }
            }
        };
        for i in idx.scopes_around(use_span) {
            match &idx.scopes[i] {
                ScopeNode::Def { span, id, .. } => {
                    if contains(*span, use_span) {
                        let narrower = def.is_none_or(|(d, _)| span.1 - span.0 < d.1 - d.0);
                        if narrower {
                            def = Some((*span, *id));
                        }
                    }
                    note_binder(*span, false);
                }
                ScopeNode::Lambda { span } => {
                    if contains(*span, use_span) {
                        blocks_around.push(*span);
                    }
                    note_binder(*span, true);
                }
                ScopeNode::Loop { span } => {
                    if contains(*span, use_span) {
                        loop_spans.push(*span);
                    }
                }
                // `retry` re-enters the `begin`: a rescue arm's own writes can
                // reach reads earlier in the arm on the next pass — the same
                // carrier a loop is (rigor-rs#368; `retried = false; begin;
                // rescue; return if retried; retried = true; retry` does not
                // pin `retried` on the oracle). The carrier is the WHOLE
                // `begin` span, not just the arm: the try body re-runs first,
                // so its writes reach the arm's reads on the retried pass
                // (`attempts += 1` above `rescue; if attempts < MAX; retry` —
                // gitlab-foss `migrator.rb`).
                ScopeNode::Rescue { span, clauses } => {
                    for &c in clauses {
                        if contains(c, use_span) && idx.clause_retries(self, ast, c) {
                            loop_spans.push(*span);
                        }
                    }
                }
                // A call's own span covers its receiver and arguments too, so
                // the binder region is the BLOCK BODY's extent.
                ScopeNode::Block { extent, proc_like, params } => {
                    if contains(*extent, use_span) {
                        blocks_around.push(*extent);
                        // Only a NON-proc-like block's param floors the
                        // name: `each`/`loop` yield whatever their receiver
                        // carries (untyped for `h.each`), which the UNTYPED
                        // seed below stands in for. A proc-like block's
                        // param is typed by its yield contract (`1.tap {
                        // |v| }` binds `v` to `1`) and keeps the ordinary
                        // write join.
                        if !*proc_like && params.iter().any(|p| p == root) {
                            block_param_bound = true;
                        }
                    }
                    note_binder(*extent, *proc_like);
                }
            }
        }
        // Issue #146: a read inside a literal block / `->` no scope-recording
        // evaluation enters (`unrecorded_closure` — the reference's
        // `propagate` / `closure_scope` fill) resolves its locals against the
        // ENCLOSING scope as of the closure's position: the closure's own
        // writes never reach it, its bound names read `Dynamic[top]`, and a
        // captured local sees only what the enclosing scope binds there.
        let operand = idx.unrecorded_closure(ast, use_span);
        if let Some((_, boundary)) = operand {
            // A name bound by ANY closure inside the typed-only boundary — a
            // parameter, `;`-local or body-introduced local — is floored to
            // `Dynamic[top]` by `closure_scope`, whatever its outer writes
            // say: `{ a: [1].each { |n| Float(n) } }` stays silent even when
            // an unrelated block elsewhere wrote the same name (cross-block
            // bleed is how this was reached).
            let floored = idx
                .closures_binding(root)
                .iter()
                .any(|&extent| contains(boundary, extent) && contains(extent, use_span));
            if floored {
                return (Reach::UNTYPED, None);
            }
        }
        let (region, skip_defs, flow_body, params): (_, _, &[NodeId], &[String]) = match def {
            Some((d, id)) => match ast.get(id) {
                Node::Definition { body, param_names, .. } => (d, false, body, param_names),
                _ => return (Reach::UNKNOWN, None),
            },
            None => {
                // The whole file is the region when the read's innermost
                // binder is proc-like — or when the read sits inside a
                // closure the recorder never enters: `propagate` /
                // `closure_scope` resolves every block-local name against the
                // ENCLOSING scope there, whatever the block's yield contract
                // is (`{ a: xs.each { |n| Float(n) } }` is reference-silent
                // where the same `each` at statement level fires `for 1.0`).
                // A bare top-level read has no binder at all and resolves the
                // same way — the propagate'd scope binds every top-level
                // write the flow-approximate way a `def` region binds its
                // own, with the same `Dynamic[top]` for an unwritten local.
                let program_region = match binder {
                    Some((_, true)) | None => true,
                    // A statement-level `each`/`loop` block does not split the
                    // scope on the reference — `propagate` descends and the
                    // body's reads resolve against the enclosing scope the
                    // same flow-approximate way — so the file is still the
                    // region. The exception is a name the block BINDS itself
                    // (`|n|`, `|;l|`, `it`, `_1.._9`): it reads the yielded
                    // value, not an outer write, and keeps the OPAQUE answer
                    // (rigor-rs#386 — the blanket OPAQUE bypassed
                    // `dead.write_reaches`, leaking dead rescue/`if` writes
                    // into `Float(q)`-style reads inside `each`/`loop do`).
                    Some((_, false)) => operand.is_some() || !block_param_bound,
                };
                if !program_region {
                    return (Reach::OPAQUE, None);
                }
                match ast.get(ast.root()) {
                    Node::Program { body, span } => (*span, true, body, &[]),
                    _ => return (Reach::UNKNOWN, None),
                }
            }
        };
        // A `when` clause's conditions and an `in` clause's pattern are
        // never scope-evaluated: `eval_when_or_in` sub-evals
        // `node.statements` alone while `Narrowing.case_when_scopes` /
        // `apply_in_pattern_bindings` shape-read the rest, so a write
        // there binds nothing on the reference — `case v when (q = 1;
        // Integer) then Float(q).w` is silent (rigor-rs#341). A wrapper
        // that FLATTENS the `case` into a `Statements{Recovered}` carrier
        // (a rescue modifier — `x = (case v when (q = 1; Integer) then 1
        // end) rescue nil`) leaves no `Node::When` to span, but the same
        // positions are marked `Recovered::blocked`, so those extents are
        // excluded identically (rigor-rs#357). The index's `case_clauses` are
        // those extents; the write collector's region test excludes them.
        //
        // rigor-rs#368 — provably-dead positions: a folded `if`/`unless` arm's
        // writes reach nothing at all, and a `rescue` arm's write reaches a
        // read inside its own arm or `ensure`, plus the post-`begin` scope —
        // only when the arm falls through (`live_rescues`,
        // `branch_terminates?`). The position rule is `dead.write_reaches`.
        let dead = self.dead_positions(ast, seen);
        // Only the blocks INSIDE the region can hold a block parameter, and only
        // they (or a loop) can carry a later write back round to the read.
        blocks_around.retain(|&b| contains(region, b));
        loop_spans.retain(|&l| contains(region, l));
        // A never-entered closure's body inherits a STATIC snapshot of the
        // enclosing scope — the deferred-run model does not apply to it, so
        // only a real loop can carry a write positioned after the closure
        // back round to the read.
        let loopy = if operand.is_some() {
            !loop_spans.is_empty()
        } else {
            !blocks_around.is_empty() || !loop_spans.is_empty()
        };
        // The write collector: the region's writes of `root` and the nodes
        // that refuse the whole test, in arena order, with every
        // read-independent filter already applied by the index
        // ([`ReachIndex::events`] — the region, the `->` skip, the inert and
        // blocked carriers, the `when`/`in` extents, the guard shapes). A
        // guard is a narrowing, not a binding, so the `->` skip does not
        // apply to it — only the region does. A guard inside a `when`
        // condition or an `in` pattern/guard is excluded for the same reason
        // a write is: `case_when_scopes` narrows the SUBJECT local only, so
        // `q.is_a?(C)` there types no `q` (rigor-rs#341) — and so is a guard
        // recovered under a blocked wrapper position (rigor-rs#357).
        let mut writes: Vec<(rigor_parse::Span, LocalWrite)> = Vec::new();
        for event in idx.events(ast, region, skip_defs, root).iter() {
            match event {
                // A read inside the write's own RHS runs before the binding
                // lands — `begin q = 1 rescue Float(q).w end` lowers `q = (1
                // rescue Float(q).w)`, whose `q` reads the PREVIOUS binding,
                // not this write (rigor-rs#386).
                LocalEvent::Write { span, value_span, write } => {
                    if dead.write_reaches(ast, *span, use_span)
                        && !idx.closure_bound_elsewhere(*span, root, use_span)
                        && !contains(*value_span, use_span)
                    {
                        writes.push((*span, *write));
                    }
                }
                // A `for` index binds the element type, which this analysis
                // cannot see into: decline (rigor-rs#151).
                LocalEvent::ForIndex(spans) => {
                    if spans.iter().any(|&s| dead.write_reaches(ast, s, use_span)) {
                        return (Reach::UNKNOWN, None);
                    }
                }
                LocalEvent::RescueBinding(spans) => {
                    if spans.iter().any(|&s| dead.write_reaches(ast, s, use_span)) {
                        return (Reach::OPAQUE, None);
                    }
                }
                LocalEvent::ExactGuard if skip_class_guards || skip_all_guards => {}
                LocalEvent::Guard if skip_all_guards => {}
                LocalEvent::ExactGuard | LocalEvent::Guard => return (Reach::OPAQUE, None),
            }
        }
        let is_target = |n: &Node| match n {
            Node::LocalVariableWrite { name, .. } => name == root,
            Node::MultiWrite { targets, .. } => {
                targets.bound_names().iter().any(|(n, _)| n == root)
            }
            _ => false,
        };
        // At an unrecorded-closure read the scope index's fill sees the
        // closure's own POSITION, not the read's: the definite-assignment cut
        // runs to the closure-bearing statement and no further into its body.
        let kill_span = operand.map(|(b, _)| ast.get(b).span()).unwrap_or(use_span);
        let kill = self.latest_definite_assignment(
            ast, flow_body, kill_span, root, &is_target, &dead, seen,
        );
        // The pin runs beside the reach join: `None` until a value
        // contributes, `Some(Some(s))` while every contributor folds to the
        // same scalar, `Some(None)` once one does not (`pin_join`).
        let mut pin: Option<Option<Scalar>> = None;
        let mut reach = match kill {
            Some(_) => Reach::NONE,
            None => {
                // Inside a never-entered closure a write has to sit BEFORE
                // the closure (or loop back round it) to reach the read — a
                // write outside the block but positioned after it cannot.
                let outer_write = writes.iter().any(|(w, _)| {
                    !blocks_around.iter().any(|&b| contains(b, *w))
                        && (operand.is_none() || loopy || w.1 <= kill_span.0)
                });
                // A read inside a statement-level block sees the scope
                // `propagate` descends through: a write inside an enclosing
                // block binds the name there exactly as one outside does —
                // `each { if c; q = 1; end; Float(q) }` reads `q` as `1|nil`,
                // not unbound — so the nil-injection seed applies to it too
                // (rigor-rs#386). A never-entered closure's static snapshot
                // still counts only writes before its boundary.
                let inner_write = operand.is_none()
                    && writes
                        .iter()
                        .any(|(w, _)| blocks_around.iter().any(|&b| contains(b, *w)));
                // A name a statement-level block binds as a parameter reads
                // the YIELDED value — the untyped carrier for an `h.each` —
                // never an outer write, exactly like a `def` parameter
                // (`h.each { |v| v = "x" if v.nil?; Float(v) }` is silent on
                // the oracle: `v` is `"x" | untyped`, which declines).
                if params.iter().any(|p| p == root)
                    || block_param_bound
                    || !(outer_write || inner_write)
                {
                    pin = pin_join(pin, None);
                    Reach::UNTYPED
                } else {
                    pin = pin_join(pin, Some(Scalar::Nil));
                    Reach::LITERAL // an unassigned local reads `nil`
                }
            }
        };
        for (span, write) in &writes {
            if kill.is_some_and(|k| span.0 < k.0) {
                continue;
            }
            // A write positioned AFTER the read only reaches it through a
            // carrier that holds BOTH — a loop body (or a retrying `begin`)
            // containing them re-runs through the write before the next
            // pass's read, and a never-entered closure is no carrier for
            // itself (a real enclosing loop still is). A write after the
            // carrier's own end never loops back: `q = nil; while c; if q …
            // end; break; end; q = 1` must not let the post-loop `q = 1`
            // reach the in-loop `if q` (rigor-rs#386).
            if span.1 > use_span.0
                && !loop_spans.iter().any(|&l| contains(l, *span))
                && !(operand.is_none() && blocks_around.iter().any(|&b| contains(b, *span)))
            {
                continue;
            }
            // Absorption (rigor-rs#441): [`Reach::UNKNOWN`] is `join`'s top
            // element and `Some(None)` is `pin_join`'s, so once BOTH hold
            // every remaining write joins into the same `(reach, pin)` —
            // the loop is then pure cost, about W^4 for W conditional
            // self-rewrites of one local inside a loop (regexp_parser's
            // `scanner.rb` sat in that band). The pin conjunct is implied
            // today — every untyped contributor meets `None` into the pin,
            // and the pin is unobservable beside an untyped reach
            // (`expr_scalar` gates it on `reach.precise && !reach.untyped`),
            // so `(UNKNOWN, Some(Some(_)))` is unreachable — but it keeps
            // the guard exact by the lattice alone if a later arm starts
            // pinning an untyped write.
            if reach == Reach::UNKNOWN && pin == Some(None) {
                break;
            }
            reach = reach.join(match *write {
                LocalWrite::Plain(v) => {
                    pin = pin_join(pin, self.expr_scalar(ast, v, seen));
                    self.expr_reach(ast, v, seen)
                }
                LocalWrite::Op(v) => {
                    pin = pin_join(pin, None);
                    let r = self.expr_reach(ast, v, seen);
                    Reach {
                        untyped: r.untyped,
                        precise: true,
                        multi: r.multi,
                        pinned: false,
                    }
                }
                LocalWrite::Multi(v) => {
                    pin = pin_join(pin, None);
                    match ast.get(v) {
                        Node::ArrayLit { elements, .. } => {
                            let mut r = Reach::LITERAL;
                            for &e in elements {
                                r = r.join(self.expr_reach(ast, e, seen));
                            }
                            r
                        }
                        _ => Reach::UNKNOWN,
                    }
                }
            });
            // The absorption guard's implied half: every untyped
            // contributor met `None` into the pin (the untyped seed, the
            // `Op`/`Multi` arms, and a `Plain` write whose `expr_reach` is
            // untyped always has `expr_scalar == None` — `expr_reach`
            // short-circuits a `Some` scalar to `LITERAL` before it can
            // reach untyped). If a new arm breaks that, the pin conjunct
            // is what keeps the guard's tuple exact.
            debug_assert!(!reach.untyped || pin == Some(None));
        }
        (reach, pin.flatten())
    }

    /// The INSTANCE-VARIABLE arm — the port of the reference's class-ivar
    /// pre-pass (`scope_indexer.rb`'s `build_class_ivar_index`).
    ///
    /// The reference seeds a method body's ivars from a per-CLASS table built
    /// from `@x = …` writes inside the class's `def` bodies, unioned
    /// flow-insensitively. Measured at the pins:
    ///
    /// * a class with NO write for the name has no entry at all, so the read is
    ///   `Dynamic[Top]` — rows r2/r4/i7, and the gitlab-foss
    ///   `pull_policy.rb:28` (`Array(@config).presence`) site. A CLASS-BODY
    ///   `@x = "s"` is not an instance-ivar write and contributes nothing (row
    ///   i1); neither does a write in a NESTED class (row i9), an `@x ||= …`
    ///   (row i2 — the collector only recognises a plain
    ///   `InstanceVariableWriteNode`, exactly as this arena does), nor a write
    ///   in a `def` when the read is in another class entirely.
    /// * otherwise the entry is the UNION of the writes, and since #1021 one
    ///   untyped write is enough to make it imprecise: an untyped ctor write
    ///   beside a typed one (rows r5/z6/z10), and an untyped write in a non-ctor
    ///   method — whose `contribute_read_before_write_nil!` nil only adds a
    ///   precise member (rows z7/i12) — all decline now. Only an entry whose
    ///   every write is precise keeps firing (rows r3/n2).
    /// * inside the reading `def` itself the reference is flow-sensitive: a
    ///   DEFINITE `@x = …` on the read's statement path replaces the seeded
    ///   entry (`@x = "s"; Float(@x)` fires however the class writes it
    ///   elsewhere, rows i6/v08).
    ///
    /// The read-before-write nil is deliberately NOT added as a precise member:
    /// it only matters to `rand`'s join, where a member the reference does not
    /// actually contribute would turn a decline into a false positive.
    ///
    /// No guard scan: the reference does not class-narrow an ivar at all here —
    /// `return unless @x.is_a?(String)` then `@x.typo` is silent on BOTH the
    /// bare read and every fold (rows q1/q2/q4/q5, i13, z9, n5), where the same
    /// guard on a def LOCAL fires `for String` (row q3).
    ///
    /// A `MultiWrite` anywhere in the region with a non-local target refuses the
    /// whole test: `@a, @b = "s", 1` IS collected by the reference
    /// (`record_multi_write_ivars`, row i5 fires) and the arena's
    /// `MultiTarget::Ignored` carries no name to match.
    /// Whether the class-level ivar writes for `name` at `use_span` are all
    /// precise (no `Dynamic` contributor) — the `.class` receiver proof
    /// (rigor-rs#1311): `@x = "s"` in `initialize` is typed on the reference,
    /// so `@x.class` is a truthy Class object, while an unknown/untyped write
    /// stays `Dynamic`.
    pub(crate) fn ivar_reach_is_typed(
        &self,
        ast: &LoweredAst,
        name: &str,
        use_span: rigor_parse::Span,
    ) -> bool {
        let reach = self.ivar_reach(ast, name, use_span, &mut Vec::new());
        reach.precise && !reach.untyped
    }

    fn ivar_reach(
        &self,
        ast: &LoweredAst,
        root: &str,
        use_span: rigor_parse::Span,
        seen: &mut Vec<String>,
    ) -> Reach {
        let contains = |s: rigor_parse::Span, i: rigor_parse::Span| s.0 <= i.0 && i.1 <= s.1;
        let idx = self.reach_index(ast);
        let scope = idx.class_ivar_scope(ast, use_span);
        let use_in_def = scope.def_of(use_span).is_some();
        // rigor-rs#368 — same dead-position rule as `local_reach`, applied to
        // the class-body / top-level writes (a `def`-interior write is the
        // text-scanned census entry the reference's class-ivar index keeps).
        let dead = self.dead_positions(ast, seen);
        let in_case_clause = |s: rigor_parse::Span| idx.in_case_clause(s);
        // The scan's node kinds come from the index (rigor-rs#422): a
        // multi-assignment with an unnameable target refuses the whole test
        // wherever it sits in the class body, so it is tested first.
        if idx.multi_nonlocal.iter().any(|&s| scope.contains(s)) {
            return Reach::OPAQUE;
        }
        // A `def`-body write is what the class-ivar table collects — a TEXT
        // scan, so it sees a write inside a `when` condition too (`case v
        // when (@x = 1; Integer) then …` inside a `def` fires on the
        // reference) — while a class-body/top-level write binds only inside
        // that same body, which a never-evaluated condition extent does not
        // reach (rigor-rs#341), and neither does an extent recovered under a
        // blocked wrapper position (rigor-rs#357).
        let writes: Vec<(rigor_parse::Span, NodeId)> = idx
            .ivar_writes(root)
            .iter()
            .copied()
            .filter(|&(span, _)| {
                scope.contains(span)
                    && (scope.def_of(span).is_some()
                        || (!use_in_def
                            && !in_case_clause(span)
                            && !ast.in_blocked_carrier(span)
                            && dead.write_reaches(ast, span, use_span)))
            })
            .collect();
        let mut def: Option<(rigor_parse::Span, NodeId)> = None;
        let mut loopy = false;
        for s in &idx.scopes {
            match s {
                ScopeNode::Def { span, id, singleton_class: false }
                    if contains(*span, use_span)
                        && scope.contains(*span)
                        && def.is_none_or(|(d, _)| span.1 - span.0 < d.1 - d.0) =>
                {
                    def = Some((*span, *id));
                }
                ScopeNode::Loop { span } | ScopeNode::Lambda { span } => {
                    loopy |= contains(*span, use_span);
                }
                ScopeNode::Block { extent, .. } => loopy |= contains(*extent, use_span),
                _ => {}
            }
        }
        // The reading def's own flow: a definite write on the read's path
        // replaces the seeded entry.
        if let Some((d, id)) = def {
            if let Node::Definition { body, .. } = ast.get(id) {
                let is_target =
                    |n: &Node| matches!(n, Node::InstanceVariableWrite { name, .. } if name == root);
                if let Some(kill) = self.latest_definite_assignment(
                    ast, body, use_span, root, &is_target, &dead, seen,
                ) {
                    let mut reach = Reach::NONE;
                    for &(span, value) in &writes {
                        if contains(d, span)
                            && span.0 >= kill.0
                            && (loopy || span.1 <= use_span.0)
                            && dead.write_reaches(ast, span, use_span)
                        {
                            reach = reach.join(self.expr_reach(ast, value, seen));
                        }
                    }
                    return reach;
                }
            }
        }
        if writes.is_empty() {
            return Reach::UNTYPED;
        }
        let mut reach = Reach::NONE;
        for &(_, value) in &writes {
            reach = reach.join(self.expr_reach(ast, value, seen));
        }
        reach
    }

    /// The CLASS-VARIABLE arm. `build_class_cvar_index` collects
    /// `@@x = …` writes from the enclosing class's `def` bodies ONLY — a
    /// class-body `@@n = nil` is walked past and never recorded, so it leaves
    /// the read `Dynamic[Top]` (row r14, and row n7 where a class-body write
    /// sits beside an untyped `def` one). There is no read-before-write nil
    /// contribution for cvars; an entry is the union of its writes, so one
    /// untyped write makes it imprecise (rows n3, c01) and only all-precise
    /// writes keep firing (rows c1, c02).
    fn cvar_reach(
        &self,
        ast: &LoweredAst,
        root: &str,
        use_span: rigor_parse::Span,
        seen: &mut Vec<String>,
    ) -> Reach {
        let scope = self.reach_index(ast).class_ivar_scope(ast, use_span);
        let use_in_def = scope.def_of(use_span).is_some();
        // rigor-rs#368 — same dead-position rule as `ivar_reach`.
        let dead = self.dead_positions(ast, seen);
        let mut writes: Vec<NodeId> = Vec::new();
        for (_, n) in ast.iter() {
            if let Node::VariableWrite { name, value, span } = n {
                // Same split as `ivar_reach`: a `def`-body `@@x = …` is a
                // text-scanned census entry, while a class-body write under a
                // blocked wrapper position binds nothing (rigor-rs#357).
                if name == root
                    && scope.contains(*span)
                    && (scope.def_of(*span).is_some()
                        || (!use_in_def
                            && !ast.in_blocked_carrier(*span)
                            && dead.write_reaches(ast, *span, use_span)))
                {
                    writes.push(*value);
                }
            }
        }
        self.writes_reach(ast, &writes, seen)
    }

    /// The GLOBAL-VARIABLE arm. `build_program_global_index` is program-wide —
    /// every `$x = …` in the file counts, at top level and inside any `def`
    /// alike — so the region is the whole file and there is no scope gate. A
    /// gvar nothing writes is `Dynamic[Top]` (row g2); `$g = nil` at top level
    /// or `$g = "s"` in a def keeps firing (rows r15/g3), and a gvar with any
    /// untyped write is imprecise (rows n4, g01/g02).
    fn gvar_reach(&self, ast: &LoweredAst, root: &str, seen: &mut Vec<String>) -> Reach {
        // rigor-rs#368 — NOT dead-position filtered: `build_program_global_index`
        // is a program-wide TEXT census, so `$g = 1` inside a folded-dead arm or
        // a terminating rescue arm still reaches the read (probed: `if false;
        // $g = 1; end; Float($g).w` fires `for 1.0` on the oracle).
        let writes: Vec<NodeId> = ast
            .iter()
            .filter_map(|(_, n)| match n {
                Node::VariableWrite { name, value, .. } if name == root => Some(*value),
                _ => None,
            })
            .collect();
        self.writes_reach(ast, &writes, seen)
    }

    /// A flow-insensitive table entry: untyped when nothing writes it, else
    /// the join of its writes.
    fn writes_reach(&self, ast: &LoweredAst, writes: &[NodeId], seen: &mut Vec<String>) -> Reach {
        if writes.is_empty() {
            return Reach::UNTYPED;
        }
        let mut reach = Reach::NONE;
        for &v in writes {
            reach = reach.join(self.expr_reach(ast, v, seen));
        }
        reach
    }

    /// The CONSTANT arm: a name NOTHING can resolve reads `Dynamic[Top]` on the
    /// reference too (row r17/k2). The gate is deliberately narrow, because
    /// every resolvable spelling must keep firing:
    ///
    /// * a QUALIFIED path (`Float::INFINITY`, `Errno::ENOENT`) is refused
    ///   outright — the reference resolves class-scoped RBS constants that this
    ///   port has no table for, and both rows fire on both engines (k4/k6);
    /// * a name the bundled RBS or project `sig/` knows as a class or module is
    ///   refused (`Array(String)`, row k3);
    /// * so is a top-level RBS object constant (`ENV`, `ARGV`, `STDOUT` —
    ///   [`CoreIndex::object_constant_class`]) and anything the project writes
    ///   anywhere (rows k1/k5/k8, whose value the port folds precisely and which
    ///   therefore never even reach this predicate).
    ///
    /// [`CoreIndex::object_constant_class`]: rigor_index::CoreIndex::object_constant_class
    fn const_is_reference_untyped(
        &self,
        root: &str,
        rooted: bool,
        use_span: rigor_parse::Span,
    ) -> bool {
        if root.is_empty() || root.contains("::") {
            return false;
        }
        if self.source.constant_defined_anywhere(root) || self.source.project_writes_constant(root)
        {
            return false;
        }
        if self.index.object_constant_class(root).is_some() {
            return false;
        }
        let prefix = self.enclosing_prefix(use_span);
        !self.constant_names_a_known_class(&self.resolve_constant_as_written(root, prefix, rooted))
    }
}

/// What the REFERENCE's type for a value can hold, as far as the overload
/// selector's `imprecise_arg?` (#1021, `5496acd6`) and the joins behind it
/// care. Computed by [`Typer::arg_reach`]; the flags join by OR.
///
/// `untyped` is the question every #521/#1021 gate asks: is the bare
/// `Dynamic[Top]` carrier the whole type or a member of its union. For
/// `Float`, `Integer` (both arities) and `Array` that alone decides — each has
/// an overload that takes anything (`(untyped, ?exception: bool) -> Float?`,
/// `(untyped, ?untyped, ?exception: bool) -> Integer?`, `[T] (T) -> [T]`) plus
/// an interface overload whose gradual acceptance is lenient, so whatever the
/// union's precise members are, two overloads with different returns survive
/// and the join is `Dynamic[union]` (grid G1, eleven member kinds, all silent).
///
/// `rand` used to be the exception: before upstream v0.4.2 a union
/// argument's precise members could pin its `(int) -> Integer` overload, so
/// it declined only on a BARE untyped carrier or a Range / `0` member. #1798
/// (with #1677 / #1781 / #1782) joins EVERY overload an imprecise argument's
/// untyped part may reach, so `rand(Dynamic | "x")` is `Dynamic[Float |
/// Integer]` and silent; `rand` now declines exactly where the other three do.
///
/// `multi` answers a different question — whether TWO OR MORE distinct precise
/// values may reach, the shape an unconditional-then-conditional rebind leaves
/// (`v = 1; v = 2 if c` — issue #146). It is not one of `imprecise_arg?`'s
/// flags: a `1 | 2` argument is PRECISE, so the strict overload passes run,
/// but the reference's per-member fold over a `Constant` receiver answers the
/// UNION of the folds (`"abc"[v]` -> `"b" | "c"`, `1.fdiv(v)` -> `1.0 | 0.5`)
/// — a carrier no negative rule fires on — never the flat `method_return`
/// class tier 3 would mint. [`Typer::type_call`] reads `multi` to withhold
/// that nominal; the Kernel folds do not consult it (the reference joins
/// THEIR overloads to the conversion class regardless — `Float(v)` fires
/// `for Float`, `rand(v)` `for Integer`, `String(v)` `for String`, all
/// oracle-measured).
///
/// `pinned` is the #332 half of that story: whether every precise value that
/// may reach is one the reference holds as `Type::Constant` — a scalar
/// literal, or a range literal whose endpoints are all static — so a
/// `Constant`-receiver call over it folds to ONE value. Without it the call
/// cannot fold and the overload join stands (`"abc"[i]` with `i = rand.to_i`
/// is `String | nil`, silent; the port's bare `String` was the FP). A single
/// non-literal write — `i = rand.to_i`, `i = x.to_i` on a nominal `x` — is
/// precise-but-unpinned; a `Union[Constant…]` is `pinned` but `multi`, and
/// member-folds to a union either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reach {
    /// A `Dynamic[Top]` value may reach.
    pub(crate) untyped: bool,
    /// A precisely-typed value may reach.
    pub(crate) precise: bool,
    /// More than one distinct precise value may reach — a member-wise folded
    /// receiver call answers a union, not one value (issue #146).
    pub(crate) multi: bool,
    /// Every precise value that may reach is one the reference would hold as
    /// `Type::Constant` (issue #332).
    pinned: bool,
}

impl Reach {
    /// Nothing reaches (a join's identity, and a revisited recursion node).
    /// `pinned` is `true` as the `&&` identity — a join still reports the
    /// other side's pinning.
    const NONE: Reach =
        Reach { untyped: false, precise: false, multi: false, pinned: true };
    /// Only the untyped carrier reaches.
    const UNTYPED: Reach =
        Reach { untyped: true, precise: false, multi: false, pinned: false };
    /// A precise literal `rand` would pin on.
    const LITERAL: Reach =
        Reach { untyped: false, precise: true, multi: false, pinned: true };
    /// A precise literal the reference does NOT carry as `Type::Constant` —
    /// an interpolated string/symbol, a Tuple literal, a HashShape.
    const PINLESS: Reach =
        Reach { untyped: false, precise: true, multi: false, pinned: false };
    /// A precise value of unknown shape.
    const OPAQUE: Reach =
        Reach { untyped: false, precise: true, multi: false, pinned: false };
    /// Anything at all — the decline side of every gate.
    const UNKNOWN: Reach =
        Reach { untyped: true, precise: true, multi: true, pinned: false };

    fn join(self, other: Reach) -> Reach {
        Reach {
            untyped: self.untyped || other.untyped,
            precise: self.precise || other.precise,
            // Two precise sources meeting is exactly what makes the carrier a
            // union of distinct values rather than one pinned value.
            multi: self.multi || other.multi || (self.precise && other.precise),
            // ALTERNATIVES pin together only if every alternative pins; the
            // union a multi one produces still declines via `multi`.
            pinned: self.pinned && other.pinned,
        }
    }

    /// Two operands COMPOSED into one result — a call and its argument, a
    /// range and its endpoint. Unlike [`Reach::join`], a precise value on
    /// each side does NOT create a `multi`: the operands make ONE value, not
    /// two alternatives. The untyped and multi carriers still propagate —
    /// `1 + v` is `2 | 3` when `v` is `1 | 2` — and the composite is pinned
    /// only if both sides are (a call result itself never is; the flag is
    /// for the endpoint-composition case [`Typer::expr_reach`]'s Range arm
    /// checks member-wise).
    fn compose(self, other: Reach) -> Reach {
        Reach {
            untyped: self.untyped || other.untyped,
            precise: self.precise || other.precise,
            multi: self.multi || other.multi,
            pinned: self.pinned && other.pinned,
        }
    }

    /// Whether the reference would hold exactly ONE `Type::Constant` here —
    /// every precise value is a foldable literal and there is only one of
    /// them — the only argument shape whose `Constant`-receiver call folds to
    /// a single reportable value (rigor-rs#332).
    pub(crate) fn pins_one_constant(self) -> bool {
        self.precise && self.pinned && !self.untyped && !self.multi
    }

}

/// The span of the LAST statement on `use_span`'s statement path that
/// DEFINITELY assigns the variable `is_target` recognises — the flow cut of
/// [`Typer::local_reach`] and [`Typer::ivar_reach`].
///
/// Starting from `body` (a `def` body, or the file), the walk takes the
/// statement containing the read, checks every statement BEFORE it, and
/// descends into the branch, loop body, `begin`/`rescue`/`ensure` section or
/// block body that holds the read, repeating there. A `->` body is not
/// entered (its writes never bind on the reference, rows r11/p13), nor is any
/// other expression shape. A statement definitely assigns when it is the
/// write, or an `if`/`else` or an `else`-bearing `case` every arm of which
/// definitely assigns or ends in `return` (row l05), or a sequence containing
/// such a statement. A `begin` body with a `rescue` does not count — the
/// `rescue` path may skip the write (row l24, reference-silent).
impl<'i> Typer<'i> {
    #[allow(clippy::too_many_arguments)]
    fn latest_definite_assignment(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        use_span: rigor_parse::Span,
        name: &str,
        is_target: &dyn Fn(&Node) -> bool,
        dead: &Rc<DeadPositions>,
        seen: &mut Vec<String>,
    ) -> Option<rigor_parse::Span> {
    let contains = |s: rigor_parse::Span, i: rigor_parse::Span| s.0 <= i.0 && i.1 <= s.1;
    let holds = |b: &[NodeId]| b.iter().any(|&s| contains(ast.get(s).span(), use_span));
    // A `when` clause's conditions / an `in` clause's pattern are never
    // scope-evaluated ([`unevaluated_case_clause_spans`]), so for a read
    // inside one the statement path ends at the `case` — descending into
    // the clause's own `Statements` would mint a definite assignment out
    // of a write that never binds (rigor-rs#341). The index holds those
    // extents; the nested-section scan below excludes them.
    let idx = self.reach_index(ast);
    let mut kill = None;
    let mut body: &[NodeId] = body;
    for _ in 0..64 {
        let Some(pos) = body.iter().position(|&s| contains(ast.get(s).span(), use_span)) else {
            break;
        };
        kill = self.kill_prefix(ast, body, pos, name, is_target, &idx, dead, seen);
        // The statement's own sections first; failing that (the read sits in
        // an expression — `x = items.map { |v| t = 1; Float(t) }`, a hash of
        // `lambda {}`s, an `if` predicate's block), the OUTERMOST section of a
        // node nested in it. Skipping the expression layers in between is
        // sound: an expression orders no statements, so only a section can
        // hold a cut. A `->` between the statement and the read stops the
        // walk — its writes never bind (rows r11/p13).
        let stmt = body[pos];
        // The nested node is a syntax-only answer per (statement, read), so
        // the index memoizes it ([`ReachIndex::nested_section_owner`]).
        let next: Option<&[NodeId]> =
            statement_sections(ast, stmt).into_iter().find(|b| holds(b)).or_else(|| {
                let owner = idx.nested_section_owner(ast, stmt, use_span)?;
                statement_sections(ast, owner).into_iter().find(|b| holds(b))
            });
        match next {
            Some(b) => body = b,
            None => break,
        }
    }
    kill
    }

    /// [`Typer::latest_definite_assignment`]'s prefix half: the span of the
    /// last statement in `body[..pos]` that [`Typer::definitely_assigns`].
    /// The naive scan is O(pos) per read, so N reads in one flat statement
    /// list cost O(N²) — a generated `x_i = 1 if y` × N file ran ~4× slower
    /// per doubling past 2k (rigor-rs#424). The [`ReachMemo::kill_scans`]
    /// row folds each statement's answer once per `(ast, dead)` window
    /// instead, leaving O(1) per read.
    ///
    /// A row is reused only under what the answers cannot differ under —
    /// the [`MemoEntry`] rules: the same `dead` OBJECT (a `dead_partial`
    /// publish or the scan's end clears the whole map), the same
    /// `seen.len()` (the key carries the fold fuel), a stack answering each
    /// segment's recorded `seen` tests the way the building stack did
    /// ([`deps_match`]), and every fold the evaluations saw re-entered
    /// still answering `None`. Anything else falls back to the scan, which
    /// is also what an overflowed or reset row costs.
    #[allow(clippy::too_many_arguments)]
    fn kill_prefix(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        pos: usize,
        name: &str,
        is_target: &dyn Fn(&Node) -> bool,
        idx: &ReachIndex,
        dead: &Rc<DeadPositions>,
        seen: &mut Vec<String>,
    ) -> Option<rigor_parse::Span> {
        if pos == 0 {
            return None;
        }
        let dead_opt = Some(dead.clone());
        // The row lives in the reach memo's `(ast, dead)` window; reuse is
        // possible only while `dead` IS the window's set — an answer folded
        // against a superseded partial or the settled set while a
        // re-entrant caller still sees the partial would be stale.
        if !same_dead(&self.current_dead(ast), &dead_opt) {
            return self.kill_prefix_uncached(ast, body, pos, is_target, idx, dead, seen);
        }
        let ast_id = ast_identity(ast);
        let key: KillKey = (body.as_ptr() as usize, body.len(), name.into(), seen.len());
        // Phase 1: the longest still-valid prefix the row covers. A segment
        // whose recorded tests the current stack answers differently, or
        // whose in-flight folds have since landed on a value, truncates the
        // row — statements in it (and everything after) were folded against
        // a context that no longer holds.
        let (start, mut kill, hit) = {
            let mut memo = self.reach_memo.borrow_mut();
            memo.reset_unless_valid(ast_id, &dead_opt);
            let stack = memo.stack_ids(seen);
            let mut dropped_cells = 0usize;
            let out = match memo.kill_scans.get_mut(&key) {
                None => (0usize, None, None),
                Some(row) => {
                    let running = self.truthy_in_flight.borrow();
                    let landed = self.truthy_landed.borrow();
                    let mut prev_end = 0usize;
                    let mut cut = row.kills.len();
                    for seg in &row.segs {
                        if !deps_match(seg.tested_bits, &seg.tested, &seg.present, &stack)
                            || !seg
                                .folding
                                .iter()
                                .all(|p| running.contains(p) || landed.get(p) == Some(&None))
                        {
                            cut = prev_end;
                            break;
                        }
                        prev_end = seg.end;
                    }
                    if cut < row.kills.len() {
                        dropped_cells = row.kills.len() - cut;
                        row.kills.truncate(cut);
                        row.segs.retain(|s| s.end <= cut);
                    }
                    if pos <= row.kills.len() {
                        // The hit's dependencies, to hand the enclosing
                        // computation's record: every test and re-entered
                        // fold the covered segments were folded under.
                        let mut tested: Vec<u32> = Vec::new();
                        let mut folding: Vec<TruthyKey> = Vec::new();
                        let mut prev = 0usize;
                        for seg in &row.segs {
                            if prev >= pos {
                                break;
                            }
                            for &t in seg.tested.iter() {
                                if !tested.contains(&t) {
                                    tested.push(t);
                                }
                            }
                            for p in seg.folding.iter() {
                                if !folding.contains(p) {
                                    folding.push(*p);
                                }
                            }
                            prev = seg.end;
                        }
                        (0, None, Some((row.kills[pos - 1], tested, folding)))
                    } else {
                        (row.kills.len(), row.kills.last().copied().flatten(), None)
                    }
                }
            };
            memo.kill_cells -= dropped_cells;
            out
        };
        if let Some((out, tested, folding)) = hit {
            self.reach_frames
                .borrow_mut()
                .record(stack_id(seen), &tested, &folding);
            if audit_mode() {
                let again = self.kill_prefix_uncached(ast, body, pos, is_target, idx, dead, seen);
                assert_eq!(
                    again, out,
                    "rigor-rs#424 kill-prefix audit: prefix of {pos} statements for {name} \
                     memo {out:?} != recomputed {again:?} in {:?}",
                    ast.file_key(),
                );
            }
            return out;
        }
        // Phase 2: evaluate `body[start..pos]` once, recording every `seen`
        // test and re-entered fold the evaluations make on the `kill_rec`
        // stack's top (a nested extension pushes its own and merges it into
        // this one on pop).
        {
            let memo = self.reach_memo.borrow();
            memo.kill_rec.borrow_mut().push(KillRec::default());
        }
        let mut new_kills = Vec::with_capacity(pos - start);
        for &s in &body[start..pos] {
            if self.definitely_assigns(ast, s, is_target, idx, dead, seen) {
                kill = Some(ast.get(s).span());
            }
            new_kills.push(kill);
        }
        let rec = {
            let memo = self.reach_memo.borrow();
            let mut recs = memo.kill_rec.borrow_mut();
            let rec = recs.pop().unwrap_or_default();
            if let Some(outer) = recs.last_mut() {
                for &t in &rec.tested {
                    if !outer.tested.contains(&t) {
                        outer.tested.push(t);
                    }
                }
                for &f in &rec.folding {
                    if !outer.folding.contains(&f) {
                        outer.folding.push(f);
                    }
                }
            }
            rec
        };
        // Phase 3: store if the window still holds — and only where the
        // row's cells still line up with what was just evaluated (a nested
        // query may have extended the row further under the same context or
        // cut it back on a landed fold).
        {
            let mut memo = self.reach_memo.borrow_mut();
            if memo.valid_for(ast_id, &dead_opt) && !memo.kill_overflowed {
                let mut tested = rec.tested;
                tested.sort_unstable();
                tested.dedup();
                let tested_bits = tested.iter().fold(0, |bits, &id| bits | id_bit(id));
                let stack = memo.stack_ids(seen);
                let mut present: Vec<u32> = stack
                    .iter()
                    .filter(|id| tested.binary_search(id).is_ok())
                    .copied()
                    .collect();
                present.sort_unstable();
                let seg = KillSeg {
                    end: pos,
                    folding: rec.folding.into(),
                    tested: tested.into(),
                    tested_bits,
                    present: present.into(),
                };
                match memo.kill_scans.get_mut(&key) {
                    Some(row) if row.kills.len() >= pos => {}
                    Some(row) if row.kills.len() >= start => {
                        let have = row.kills.len();
                        row.kills.extend_from_slice(&new_kills[have - start..]);
                        row.segs.push(seg);
                        memo.kill_cells += pos - have;
                    }
                    // A nested query cut the row back under us: our cells
                    // no longer line up with its prefix — leave it alone.
                    Some(_) => {}
                    None => {
                        memo.kill_cells += new_kills.len();
                        memo.kill_scans.insert(
                            key,
                            KillScan { kills: new_kills, segs: vec![seg] },
                        );
                    }
                }
                if memo.kill_cells > MAX_KILL_CELLS {
                    memo.kill_scans.clear();
                    memo.kill_cells = 0;
                    memo.kill_overflowed = true;
                }
            }
        }
        kill
    }

    /// [`Typer::kill_prefix`]'s uncached half — the `body[..pos]` scan
    /// `latest_definite_assignment` ran before the rows existed.
    #[allow(clippy::too_many_arguments)]
    fn kill_prefix_uncached(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        pos: usize,
        is_target: &dyn Fn(&Node) -> bool,
        idx: &ReachIndex,
        dead: &Rc<DeadPositions>,
        seen: &mut Vec<String>,
    ) -> Option<rigor_parse::Span> {
        let mut kill = None;
        for &s in &body[..pos] {
            if self.definitely_assigns(ast, s, is_target, idx, dead, seen) {
                kill = Some(ast.get(s).span());
            }
        }
        kill
    }
}

/// The statement lists a node sequences — an `if`'s arms, a `case`'s `when`
/// bodies and `else`, a loop body, a `begin`'s body / `ensure` / `rescue`
/// clauses, a block body, a parenthesised sequence. A `->` body is not one
/// (see [`latest_definite_assignment`]), nor is a nested `def`'s.
pub(crate) fn statement_sections(ast: &LoweredAst, id: NodeId) -> Vec<&[NodeId]> {
    match ast.get(id) {
        Node::If { then_body, else_body, .. } => vec![then_body, else_body],
        Node::Case { branches, else_body, .. } => branches
            .iter()
            .filter_map(|&w| match ast.get(w) {
                Node::When { body, .. } => Some(body.as_slice()),
                _ => None,
            })
            .chain(std::iter::once(else_body.as_slice()))
            .collect(),
        Node::Loop { body, .. }
        | Node::Statements { body, kind: StatementsKind::Sequence, .. } => vec![body],
        // NOT the flat `body`: it merges main + per-clause + else + ensure
        // ids into one source-ordered list, so `latest_definite_assignment`'s
        // prefix scan would let a `rescue` clause's write pose as a definite
        // assignment "before" an `ensure` or sibling-clause read — the oracle
        // evaluates each section from the `begin`'s ENTRY scope
        // (`collect_rescue_chain_results`, `statement_evaluator.rb:1673`),
        // and only the section's own prefix orders against the read. For the
        // reused carriers (empty `clauses`/`ensure_body`) `main_body` IS
        // `body`, so nothing changes there.
        Node::BeginRescue {
            main_body,
            ensure_body,
            clauses,
            ..
        } => std::iter::once(main_body.as_slice())
            .chain(clauses.iter().map(|c| c.body.as_slice()))
            .chain(std::iter::once(ensure_body.as_slice()))
            .collect(),
        Node::Call { block_body, .. } => vec![block_body],
        _ => Vec::new(),
    }
}

impl<'i> Typer<'i> {
    /// Whether statement `id` assigns on every path that falls through it —
    /// see [`Typer::latest_definite_assignment`]. A folded-dead position
    /// assigns nothing (rigor-rs#368), and a folded `if`/`unless` asks only
    /// its live arm; the terminating-arm test is the reference's
    /// `branch_unconditionally_exits?` port ([`Typer::stmt_exits`]).
    pub(crate) fn definitely_assigns(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        is_target: &dyn Fn(&Node) -> bool,
        idx: &ReachIndex,
        dead: &DeadPositions,
        seen: &mut Vec<String>,
    ) -> bool {
    let node = ast.get(id);
    let span = node.span();
    // A statement inside a `when` condition / `in` pattern is never
    // scope-evaluated — it assigns nothing on the reference
    // ([`unevaluated_case_clause_spans`], rigor-rs#341), and neither does
    // one recovered under a blocked wrapper position (a modifier rescue's
    // flattened `case` — rigor-rs#357) or one inside a folded-dead arm
    // (rigor-rs#368).
    if idx.in_case_clause(span) || idx.in_blocked_carrier(ast, span) || dead.covers(span) {
        return false;
    }
    if is_target(node) {
        return true;
    }
    match node {
        Node::If { predicate, then_body, else_body, is_unless, .. } => {
            self.definitely_assigns(ast, *predicate, is_target, idx, dead, seen)
                || match self.expr_truthiness(ast, *predicate, seen) {
                    // The fold keeps one arm (`live_branch_for_if`) — only it
                    // can definitely assign.
                    Some(truthy) => self.arm_assigns(
                        ast,
                        if truthy != *is_unless {
                            then_body
                        } else {
                            else_body
                        },
                        is_target,
                        idx,
                        dead,
                        seen,
                    ),
                    None => {
                        self.arm_assigns(ast, then_body, is_target, idx, dead, seen)
                            && self
                                .arm_assigns(ast, else_body, is_target, idx, dead, seen)
                    }
                }
        }
        Node::Case { predicate, branches, else_body, .. } => {
            predicate.is_some_and(|p| {
                self.definitely_assigns(ast, p, is_target, idx, dead, seen)
            }) || (!else_body.is_empty()
                && self.arm_assigns(ast, else_body, is_target, idx, dead, seen)
                && branches.iter().all(|&w| match ast.get(w) {
                    Node::When { body, .. } => {
                        self.arm_assigns(ast, body, is_target, idx, dead, seen)
                    }
                    _ => false,
                }))
        }
        // Only a real sequence: a write in a `rescue` modifier or another
        // recovery carrier may be skipped, and one under `defined?` / `END`
        // never runs in sequence (rigor-rs#153).
        Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
            body.iter()
                .any(|&s| self.definitely_assigns(ast, s, is_target, idx, dead, seen))
        }
        // A clause-less `begin` — which is also the carrier an `if`'s `else`
        // clause lowers to — runs its body to the end.
        Node::BeginRescue { body, clauses, .. } if clauses.is_empty() => {
            body.iter()
                .any(|&s| self.definitely_assigns(ast, s, is_target, idx, dead, seen))
        }
        _ => false,
    }
    }

    /// An arm "holds" a definite assignment when some statement in it assigns
    /// or its tail exits — `latest_definite_assignment`'s `arm` half.
    fn arm_assigns(
        &self,
        ast: &LoweredAst,
        b: &[NodeId],
        is_target: &dyn Fn(&Node) -> bool,
        idx: &ReachIndex,
        dead: &DeadPositions,
        seen: &mut Vec<String>,
    ) -> bool {
        b.iter()
            .any(|&s| self.definitely_assigns(ast, s, is_target, idx, dead, seen))
            || self.arm_exits(ast, b, seen)
    }
}

/// The BINDING a value expression is rooted at, for
/// [`Typer::arg_reach`]. The five kinds each have their own
/// "would the reference type this `Dynamic[Top]`" rule; nothing else can be
/// answered (a literal, an implicit-self call, `self`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum UntypedRoot {
    /// A bare local read (`u`), including a lambda/proc parameter.
    Local(String),
    /// An instance variable, name WITH the `@` (`"@config"`).
    Ivar(String),
    /// A class variable, name with both `@`s (`"@@count"`).
    Cvar(String),
    /// A global variable, name with the `$` (`"$config"`).
    Gvar(String),
    /// A constant read, as written (`"CONFIG"`, `"Foo::BAR"`); the flag is
    /// `Node::ConstantRead::rooted` — a `::C` spelling anchors at the top
    /// level and never resolves through the enclosing lexical prefix
    /// (rigor-rs#672).
    Const(String, bool),
}

impl UntypedRoot {
    /// The root's source spelling — the recursion's `seen` key. The five kinds
    /// cannot collide: only an ivar/cvar/gvar carries a sigil, and a constant is
    /// the only capitalised one.
    fn spelling(&self) -> &str {
        match self {
            UntypedRoot::Local(n)
            | UntypedRoot::Ivar(n)
            | UntypedRoot::Cvar(n)
            | UntypedRoot::Gvar(n)
            | UntypedRoot::Const(n, _) => n,
        }
    }
}

/// The binding a value expression is rooted at, walking down call receivers:
/// `u` for `u`, for `kwargs[:k]` and for `u.foo.bar`; `@config` for
/// `@config.presence`. `None` for any other root (a literal, an implicit-self
/// call, `self`).
///
/// Used by [`Typer::arg_reach`]. Walking receivers is sound for
/// that purpose because a call on an untyped receiver is itself untyped on the
/// reference — which is exactly fixture 60's `Float(kwargs[:upload_duration])`
/// and row z8's `Array(@s8.to_s)`. `depth` bounds the walk so a pathological
/// chain cannot recurse away.
fn untyped_expr_root(ast: &LoweredAst, id: NodeId, depth: u32) -> Option<UntypedRoot> {
    if depth == 0 {
        return None;
    }
    match ast.get(id) {
        Node::LocalVariableRead { name, .. } => Some(UntypedRoot::Local(name.clone())),
        Node::ConstantRead { name, rooted, .. } => {
            Some(UntypedRoot::Const(name.to_string(), *rooted))
        }
        Node::VariableRead { name, .. } => {
            if let Some(rest) = name.strip_prefix("@@") {
                (!rest.is_empty()).then(|| UntypedRoot::Cvar(name.clone()))
            } else if let Some(rest) = name.strip_prefix('@') {
                (!rest.is_empty()).then(|| UntypedRoot::Ivar(name.clone()))
            } else if let Some(rest) = name.strip_prefix('$') {
                (!rest.is_empty()).then(|| UntypedRoot::Gvar(name.clone()))
            } else {
                None
            }
        }
        Node::Call { receiver: Some(r), .. } => untyped_expr_root(ast, *r, depth - 1),
        _ => None,
    }
}

/// Meet one more contributor into a running pin ([`Typer::local_reach`] /
/// [`Typer::expr_scalar`]): `Some(Some(s))` while every contributor folds to
/// the same scalar `s`, `Some(None)` once one fails to or two disagree,
/// `None` before the first contributor.
fn pin_join(acc: Option<Option<Scalar>>, value: Option<Scalar>) -> Option<Option<Scalar>> {
    match (acc, value) {
        (None, value) => Some(value),
        (Some(Some(a)), Some(b)) if a == b => Some(Some(a)),
        (Some(_), _) => Some(None),
    }
}

/// The `Scalar` a literal node carries — the input `folding::fold` wants —
/// or `None` for a non-literal. Used by [`Typer::expr_scalar`] to pin an
/// all-literal chain (`"x".to_i`) to the `Constant` the reference's own fold
/// would give it (rigor-rs#332).
pub(crate) fn literal_scalar(ast: &LoweredAst, id: NodeId) -> Option<Scalar> {
    match ast.get(id) {
        Node::IntegerLit { value: Some(v), .. } => Some(Scalar::Int(*v)),
        Node::IntegerLit { digits: Some(d), .. } => Some(Scalar::BigInt(d.clone())),
        Node::FloatLit { value, .. } => Some(Scalar::Float(*value)),
        Node::StringLit { value, broken, .. } => {
            Some(Scalar::string_lit(value, broken.as_deref()))
        }
        Node::SymbolLit { raw, .. } => Some(Scalar::Sym(raw.clone())),
        Node::TrueLit { .. } => Some(Scalar::Bool(true)),
        Node::FalseLit { .. } => Some(Scalar::Bool(false)),
        Node::NilLit { .. } => Some(Scalar::Nil),
        _ => None,
    }
}

/// The spans a scope-recording evaluation never enters inside a `case`:
/// every `when` clause's CONDITIONS, and every `in` clause's PATTERN —
/// the first body entry of the `BeginRescue` carrier an `in` lowers to,
/// which a sibling [`Node::UnmodeledWrite`] at the clause's own span
/// marks (Prism folds `in P if G`/`unless G` into the pattern as an
/// `IfNode`, so a guard rides the same extent).
///
/// `StatementEvaluator::eval_case_when_branches` sub-evals only a
/// clause's `node.statements`; the conditions/pattern are shape-read by
/// `Narrowing.case_when_scopes` / `apply_in_pattern_bindings` and
/// back-filled by `propagate` — never entered. A write inside one binds
/// nothing on the reference, so `case v when (q = 1; Integer) then
/// Float(q).w` is silent while the span scan that collected the write
/// minted `Float` (rigor-rs#341 — the [`edge_evaluates`] `when`-pattern
/// exclusion's sibling hole). A `case` SUBJECT's own span is not one:
/// the predicate IS sub-evaled.
pub(crate) fn unevaluated_case_clause_spans(ast: &LoweredAst) -> Vec<rigor_parse::Span> {
    let mut unmodeled: Vec<rigor_parse::Span> = Vec::new();
    let mut branches: Vec<NodeId> = Vec::new();
    for (_, n) in ast.iter() {
        match n {
            Node::Case { branches: bs, .. } => branches.extend(bs.iter().copied()),
            Node::UnmodeledWrite { span, .. } => unmodeled.push(*span),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for &b in &branches {
        match ast.get(b) {
            Node::When { conditions, .. } => {
                out.extend(conditions.iter().map(|&c| ast.get(c).span()));
            }
            Node::BeginRescue { body, span, .. } if unmodeled.contains(span) => {
                if let Some(&p) = body.first() {
                    out.push(ast.get(p).span());
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether `child_span`'s subtree is reached by a scope-recording evaluation
/// when `parent` itself is ([`unrecorded_closure`]): the edge classes the
/// reference's statement evaluator threads scopes through — anything else
/// types, defers or discards its operand.
pub(crate) fn edge_evaluates(ast: &LoweredAst, parent: NodeId, child_span: rigor_parse::Span) -> bool {
    let contains = |s: rigor_parse::Span, i: rigor_parse::Span| s.0 <= i.0 && i.1 <= s.1;
    match ast.get(parent) {
        // An evaluated call enters its LITERAL block
        // (`evaluate_block_if_present`); its receiver, arguments and `&expr`
        // block-pass are operands (`thread_operand`).
        Node::Call { block_span, .. } => block_span.is_some_and(|b| contains(b, child_span)),
        // `eval_lambda` sub-evals the `->` body — but not its parameter
        // defaults, which ride the same span boundary; a `def`/class/module
        // evaluates its body (and only its body — never a parameter default).
        // A `when` clause is the same split: `eval_when_or_in` sub-evals only
        // `node.statements` — the CONDITIONS are never entered (the first gets
        // an `on_enter` entry-scope record for `flow.unreachable-clause`, and
        // `Narrowing.case_when_scopes` reads their shape; `propagate` fills
        // the rest). A lambda/proc in condition position is therefore an
        // unentered closure whose own locals floor to `Dynamic[top]` — `case v
        // when lambda { |q| q = 1; Float(q).w }` is reference-silent
        // (rigor-rs#332).
        Node::Lambda { body, .. }
        | Node::Definition { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. }
        | Node::When { body, .. } => {
            body.iter().any(|&b| contains(ast.get(b).span(), child_span))
        }
        // Only a real statement sequence evaluates its children: the
        // `Recovered` carrier (`rescue` modifier, splat, `super`/`yield`),
        // the `Inert` one (`defined?`, `BEGIN`/`END`, `super`/`yield`
        // arguments) and the `Jump` one (`next e` / `break e` values —
        // `jump_scope` evaluates them but deliberately records no per-node
        // scope) do not.
        Node::Statements { kind, .. } => matches!(kind, StatementsKind::Sequence),
        // Every child edge of these preserves evaluation: a statement's own
        // sections, a predicate, and the value side of the writes that
        // sub-eval their RHS (`x =`, `x op=`, `@x =`, `$x =` — all measured
        // firing `for 1.0` where the ConstantRHS / multi-write / index-write
        // spellings are silent).
        Node::Program { .. }
        | Node::If { .. }
        | Node::Case { .. }
        | Node::Loop { .. }
        | Node::BeginRescue { .. }
        | Node::Logical { .. }
        | Node::LocalVariableWrite { .. }
        | Node::LocalVariableOpWrite { .. }
        | Node::VariableWrite { .. }
        | Node::InstanceVariableWrite { .. } => true,
        // Everything else types, defers or discards the operand instead of
        // recording a scope: `ConstantWrite` (`X = lambda { … }` is silent —
        // `eval_constant_write` uses `type_of`), `MultiWrite` and `IndexWrite`
        // (measured silent), `ArrayLit`/`HashLit`/`Range`/`Interpolated*`
        // (value containers — `eval_value_container` types them), `Return`,
        // `Other`, `Alias`, `UnmodeledWrite` and the read/literal leaves.
        _ => false,
    }
}

/// Whether a block-bearing call is one of the PROC-LIKE spellings whose
/// parameters the reference carries as `Dynamic[Top]` — `lambda { }`,
/// `proc { }` and `Proc.new { }`. Every other block (`each`, `map`, a project
/// method's) has its parameters typed from the RBS yield instead, so its
/// parameter is NOT reference-untyped (rows r9/r10/m11, which fire).
pub(crate) fn proc_like_block(ast: &LoweredAst, receiver: Option<NodeId>, method: &str) -> bool {
    match receiver {
        None => matches!(method, "lambda" | "proc"),
        Some(r) => {
            method == "new"
                && matches!(
                    ast.get(r),
                    Node::ConstantRead { name, .. } if name == "Proc" || name == "::Proc"
                )
        }
    }
}

/// Whether a multi-assignment binds anything the arena cannot name — an ivar,
/// constant, index or attribute target ([`rigor_parse::MultiTarget::Ignored`]).
/// The reference's `record_multi_write_ivars` DOES collect an ivar target
/// (row i5 fires), so an unnameable slot refuses the ivar test outright.
pub(crate) fn has_non_local_target(targets: &rigor_parse::MultiTargets) -> bool {
    fn any_ignored(t: &rigor_parse::MultiTarget) -> bool {
        match t {
            rigor_parse::MultiTarget::Ignored { .. }
            | rigor_parse::MultiTarget::CallTarget { .. }
            | rigor_parse::MultiTarget::Index { .. }
            | rigor_parse::MultiTarget::Ivar { .. }
            | rigor_parse::MultiTarget::ClassVariable { .. }
            | rigor_parse::MultiTarget::GlobalVariable { .. } => true,
            rigor_parse::MultiTarget::Local { .. } => false,
            rigor_parse::MultiTarget::Nested(inner) => has_non_local_target(inner),
        }
    }
    targets.lefts.iter().any(any_ignored)
        || targets.rest.as_deref().is_some_and(any_ignored)
        || targets.rights.iter().any(any_ignored)
}

/// The class/module body an ivar or cvar read belongs to, resolved once per
/// class region by [`ReachIndex::class_ivar_scope`](crate::reach_index::ReachIndex::class_ivar_scope).
pub(crate) struct IvarScope {
    /// The innermost enclosing `ClassDef`/`ModuleDef` span, or the whole file.
    pub(crate) region: rigor_parse::Span,
    /// Class/module bodies NESTED inside `region` — barriers, because their
    /// ivars belong to their own class (row i9).
    pub(crate) barriers: Vec<rigor_parse::Span>,
    /// Every `def` inside `region`, with its name (`initialize` is the
    /// read-before-write nil exemption).
    pub(crate) defs: Vec<(rigor_parse::Span, Option<String>)>,
}

impl IvarScope {
    /// Whether `span` belongs to this class body rather than a nested one.
    fn contains(&self, span: rigor_parse::Span) -> bool {
        self.region.0 <= span.0
            && span.1 <= self.region.1
            && !self.barriers.iter().any(|b| b.0 <= span.0 && span.1 <= b.1)
    }

    /// The innermost `def` of this class body containing `span`, as
    /// `Some(method name)` — `None` when `span` sits directly in the class body
    /// (or at the top level).
    fn def_of(&self, span: rigor_parse::Span) -> Option<&Option<String>> {
        self.defs
            .iter()
            .filter(|(d, _)| d.0 <= span.0 && span.1 <= d.1)
            .min_by_key(|(d, _)| d.1 - d.0)
            .map(|(_, name)| name)
    }
}
