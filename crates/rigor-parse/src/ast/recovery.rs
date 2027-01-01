//! The recovered-children walk behind the `Statements` carriers of Prism nodes
//! that have no owned variant, and its call-suppressing `defined?` variant.

use crate::ruby_prism::{self, Node as PrismNode};

/// One recovered child of an unhandled wrapper: the outermost recoverable
/// Prism node plus `bound`, the union of `locals` of every `BlockNode` /
/// `LambdaNode` the walk CROSSED to reach it (rigor-rs#137, upstream
/// rigor#1245). A block buried under a wrapper the evaluator never enters —
/// `super { |o| o + 1 }` is the upstream row — has no `Node::Call` /
/// `Node::Lambda` to carry its bound names, so they are recorded here and the
/// shadow pass applies them at the recovered child's use sites. A `super`
/// ARGUMENT recovered outside the block keeps `bound` empty and reads the
/// enclosing scope, exactly as it should.
pub(crate) struct Recovered<'pr> {
    pub(crate) node: PrismNode<'pr>,
    pub(crate) bound: Vec<String>,
    /// The ENCLOSING locals an unentered closure on the crossed chain writes
    /// (rigor-rs#493). The reference's evaluator never enters a `super` /
    /// forwarding-`super` block, nor a lambda in a never-evaluated operand;
    /// its scope walk records such a closure from `closure_scope`
    /// (`scope_indexer.rb`), which rebinds every bound local the closure
    /// writes (`OperandEffects.written_variables`, nested closures included)
    /// to `Dynamic[top]`. So `c = [1]; super { c.nope; c = [2] }` reads
    /// `Dynamic[top]` at `c.nope` and is silent. A flow pass descending the
    /// child drops these names from its env (a decline).
    pub(crate) widened: Vec<String>,
    /// Whether the walk reached this node inside a scope-JOINING
    /// construct — a `rescue` modifier's arm, an `&&`/`||` right
    /// operand, an `if`/`case`/`in` arm, a loop body, a
    /// `begin … rescue`, a crossed block/lambda body. The reference
    /// merges each such position's post-scope with a sibling scope
    /// (`eval_rescue_modifier`, `eval_and_or`, `eval_if`, `eval_loop`,
    /// `eval_begin`, `join_case_branch_scopes`), and the join intersects
    /// away per-slot facts like the `h[k] -> stored` narrowing
    /// `eval_index_or_write` records — while the write's `[]=`
    /// receiver widening still applies. Nested recovery during this
    /// node's lowering inherits the mark (rigor-rs#312).
    pub(crate) joined: bool,
    /// Whether the walk reached this node inside a position whose
    /// post-scope is DISCARDED outright — an unconditionally-exiting
    /// branch (`branch_unconditionally_exits?`), a never-evaluated
    /// operand (`super`/`yield`/`BEGIN`/`END`), or a fresh local scope
    /// (`def`/`class`/`module`/`class <<`). Scope effects there can
    /// never reach an enclosing local, joined or not; nested recovery
    /// during this node's lowering inherits the block.
    pub(crate) blocked: bool,
    /// Whether the walk reached this node inside a body the
    /// reference's content-writeback text scan covers — a
    /// `while`/`until` body or a block/lambda body
    /// (`loop_content_writeback`, `content_writeback_block_captures`).
    /// Every compound index write in that text joins its `[]=`
    /// receiver widening into the continuation, whatever position or
    /// jump wraps it; nested recovery inherits the mark.
    pub(crate) iterative: bool,
    /// Whether the walk reached this node inside a body whose `next`
    /// jumps re-merge through a sink (`loop_iteration` /
    /// `evaluate_invocation`). Distinguishes a `for` body — which has
    /// no content writeback, so a `break`/`raise` arm is dropped —
    /// whose `next` arms still land.
    pub(crate) next_sink: bool,
    /// Whether the walk reached this node inside a fresh local scope
    /// (`def`/`class`/`module`/`class <<`): a compound index write
    /// there mutates an INNER local — or none, the receiver parses as
    /// a call — and no writeback rescues it, inside an iterated body
    /// or out.
    pub(crate) suppressed: bool,
    /// Whether the walk reached this node inside a typed-operand
    /// position — a call receiver or argument, a splat's contents, a
    /// literal-container element, an interpolation part, a range bound,
    /// a `rescue`-modifier operand. The reference gates each such
    /// position on `OperandEffects.any?` (`thread_operand`,
    /// `statement_evaluator.rb:2509-2535`): an element whose subtree
    /// carries an effect that outlives the operand is still `evaluate`d,
    /// while one without is `type_of`'d whole — an `evaluate`-only scope
    /// effect like a compound ATTRIBUTE write's `widen_attribute_write`
    /// never lands there (`OperandEffects` does not list the
    /// `Call*WriteNode`s themselves, unlike the `Index*WriteNode` pair —
    /// rigor-rs#343, #361). The mark therefore re-gates the recovered
    /// node through `operand_mode` rather than forcing `evaluated:
    /// false` outright. Index writes themselves still record their
    /// `(h, k)` narrowing from `type_of`, so this mark does not feed
    /// their `operand` flag.
    pub(crate) typed: bool,
    /// Whether the walk reached this node inside a position that is
    /// typed but NEVER evaluated — the `dead` half of `thread_operand`'s
    /// gate: an operand element without an outliving effect, and the
    /// children an evaluator `type_of`s even when its own write runs
    /// (an `in` pattern's captured bindings, a `return` operand's
    /// `jump_value_type`, an index write's receiver/indices, a compound
    /// attribute write's own receiver and value — rigor-rs#361).
    /// Unlike `typed` this mark is not re-gated: `OperandEffects.any?`
    /// cannot rescue a position the evaluator never visits.
    pub(crate) dead: bool,
    /// Whether the walk reached this node inside a DEFERRED body — a
    /// crossed literal block or lambda. A compound attribute write's
    /// widening is scoped to the closure's own run:
    /// `evaluate_invocation`'s `OperandEffects.any?` writeback check
    /// excludes `Call*WriteNode`s, so `x.each { h.default ||= 0 }` keeps
    /// `h`'s indexed narrowings (rigor-rs#343).
    pub(crate) closure: bool,
    /// Whether the walk reached this node inside a `while`/`until`/`for`
    /// BODY — the unmasked enclosing loop [`Builder::unmasked_loop`]
    /// tracks through owned lowering. Recovery flattens the loop node
    /// itself into its recoverable children, so the flag must ride the
    /// child for the `block_break_locals_only` classification to see the
    /// enclosing loop (rigor-rs#407 review).
    ///
    /// [`Builder::unmasked_loop`]: crate::ast::Builder
    pub(crate) inside_loop: bool,
}

/// Collect the OUTERMOST "recoverable" descendant Prism nodes of an unhandled
/// node — a local read / write / operator-write / call — WITHOUT descending past
/// one (so [`Builder::lower_node`] recurses into it once, normally). Used by the
/// catch-all to recover reads/calls buried under a wrapper Prism node that has no
/// owned variant (`return`, `super`, `*splat`, …), keeping them visible to
/// structural walks like `flow.dead-assignment` and the call rules.
///
/// We deliberately do NOT collect a `def`/`class`/`module` here: those are not
/// found inside expression wrappers in practice, and recovering one flatly (no
/// owned `Definition`) would confuse the dead-assignment nested-unit barrier.
///
/// [`Builder::lower_node`]: crate::ast::Builder::lower_node
/// `marks` is the enclosing scope-landing state: `joined` is `true` when
/// `node` was already recovered inside a scope-joining construct, so a
/// lowered carrier's nested recovery does not resurrect a slot narrowing
/// the join had already erased; `iterative` when inside a body whose text
/// the reference's content-writeback scan covers; `next_sink` when inside
/// a body whose `next`s re-merge; `suppressed` when inside a fresh local
/// scope (rigor-rs#312 — see [`Recovered`]).
pub(crate) fn collect_recoverable_children<'pr>(
    node: &PrismNode<'pr>,
    marks: ScopeMarks,
) -> Vec<Recovered<'pr>> {
    collect_recoverable(node, false, marks)
}

/// The scope-landing marks a recovery collect carries — each is `true`
/// when the enclosing position has the property (see [`Collector`]).
#[derive(Clone, Copy, Default)]
pub(crate) struct ScopeMarks {
    /// Inside a scope-JOINING construct — [`Recovered::joined`].
    pub(crate) joined: bool,
    /// Inside a scope-DISCARDING or never-evaluated position —
    /// [`Recovered::blocked`]. Rescued by `iterative`.
    pub(crate) blocked: bool,
    /// Inside a body the content-writeback text scan covers (a
    /// `while`/`until` body, a block/lambda body) —
    /// [`Recovered::iterative`].
    pub(crate) iterative: bool,
    /// Inside a `for` body — [`Recovered::next_sink`].
    pub(crate) next_sink: bool,
    /// Inside a fresh local scope (`def`/`class`/`module`/`class <<`) —
    /// [`Recovered::suppressed`].
    pub(crate) suppressed: bool,
    /// Inside a typed-operand position — [`Recovered::typed`].
    pub(crate) typed: bool,
    /// Inside a never-evaluated operand position — [`Recovered::dead`].
    pub(crate) dead: bool,
    /// Inside a `while`/`until`/`for` body — [`Recovered::inside_loop`].
    pub(crate) inside_loop: bool,
    /// Inside a deferred block/lambda body — [`Recovered::closure`].
    pub(crate) closure: bool,
}

/// `collect_recoverable_children` with CALLS suppressed — the recovery a
/// `defined?` operand gets (upstream #318 / `9e55deae`, pin `v0.3.4`).
///
/// `defined?` inspects its argument statically and never runs it, so no call
/// under it is reachable code and none of the call rules may see one. But the
/// local READS under it are still reads: the reference's #318 change touched its
/// three engine tree-walks only, and `DeadAssignmentCollector#gather_read_names`
/// does its own `rigor_each_child` recursion, which still descends into a
/// `DefinedNode`. So `y = 1; defined?(y)` is NOT a dead assignment there —
/// measured at the `v0.3.4` pin, and the reason this is a call-suppressing
/// recovery rather than the leaf it started as. Calls are recursed THROUGH
/// rather than recorded, so a read in `defined?(foo(y))` still counts.
pub(crate) fn collect_defined_operand_children<'pr>(
    node: &PrismNode<'pr>,
    joined: bool,
) -> Vec<Recovered<'pr>> {
    // A `defined?` operand is never evaluated — the block is unconditional —
    // and `NodeWalker` prunes it too, so no writeback scan covers it even
    // inside an iterated body: `iterative`/`next_sink` stay unset.
    collect_recoverable(
        node,
        true,
        ScopeMarks {
            joined,
            blocked: true,
            ..ScopeMarks::default()
        },
    )
}

fn collect_recoverable<'pr>(
    node: &PrismNode<'pr>,
    suppress_calls: bool,
    marks: ScopeMarks,
) -> Vec<Recovered<'pr>> {
    use ruby_prism::Visit;
    struct Collector<'a, 'pr> {
        out: &'a mut Vec<Recovered<'pr>>,
        suppress_calls: bool,
        /// Whether `SymbolNode`s are skipped — the `defined?` recovery leaves
        /// them to the refine-scan-only tree (`builder/refine_only.rs`).
        suppress_symbols: bool,
        /// `locals` of the `BlockNode` / `LambdaNode` chain the walk is
        /// currently inside — a recovered child's closure-shadow set
        /// (rigor-rs#137).
        bound: Vec<String>,
        /// The enclosing locals the unentered closures on the crossed chain
        /// write — see [`Recovered::widened`].
        widened: Vec<String>,
        /// The `super` / forwarding-`super` block the walk will cross next,
        /// by span: the reference never enters it (see
        /// [`Recovered::widened`]).
        unentered_block: Option<(usize, usize)>,
        /// Depth of scope-JOINING constructs the walk is inside — see
        /// [`Recovered::joined`]. Seeded by the caller's mark so nested
        /// recovery under a joined carrier stays joined.
        joined: u32,
        /// Depth of scope-DISCARDING positions the walk is inside — see
        /// [`Recovered::blocked`]. Seeded the same way.
        blocked: u32,
        /// Depth of iterated bodies the walk is inside — see
        /// [`Recovered::iterative`].
        iterative: u32,
        /// Depth of `next`-sink bodies the walk is inside — see
        /// [`Recovered::next_sink`].
        next_sink: u32,
        /// Depth of fresh local scopes the walk is inside — see
        /// [`Recovered::suppressed`].
        suppressed: u32,
        /// Depth of typed-operand positions the walk is inside
        /// — see [`Recovered::typed`].
        typed: u32,
        /// Depth of never-evaluated operand positions the walk is
        /// inside — see [`Recovered::dead`].
        dead: u32,
        /// Depth of deferred block/lambda bodies the walk is inside —
        /// see [`Recovered::closure`].
        closure: u32,
        /// Depth of `while`/`until`/`for` bodies the walk is inside —
        /// see [`Recovered::inside_loop`].
        inside_loop: u32,
        /// Depth of `rescue` MODIFIER operands the walk is inside: their
        /// ivar writes are recovered so `eval_rescue_modifier` sees the
        /// operand write (`(@x = "s") rescue nil`).
        rescue_modifier: u32,
        /// Depth of constant-path write TARGETS the walk is inside
        /// (`(expr)::K = v`). The reference's def-attribution walk reaches
        /// a `def` in the dynamic base through the write's ordinary child
        /// list; recovering definition-bearing nodes there keeps the same
        /// reachability without making every wrapper's scopes owned.
        const_path_target: u32,
    }
    impl<'pr> Collector<'_, 'pr> {
        fn push(&mut self, node: PrismNode<'pr>) {
            self.out.push(Recovered {
                node,
                bound: self.bound.clone(),
                widened: self.widened.clone(),
                joined: self.joined > 0,
                blocked: self.blocked > 0,
                iterative: self.iterative > 0,
                next_sink: self.next_sink > 0,
                // A `suppress_calls` run (`defined?`) never evaluates —
                // a recovered write there is suppressed like a fresh
                // local scope's, so its mutations do not land.
                suppressed: self.suppressed > 0 || self.suppress_calls,
                typed: self.typed > 0,
                dead: self.dead > 0,
                closure: self.closure > 0,
                inside_loop: self.inside_loop > 0,
            });
        }

        /// Visit `f` with the walk marked inside a scope-joining
        /// construct: every recoverable node `f` reaches records
        /// [`Recovered::joined`].
        fn under_join(&mut self, f: impl FnOnce(&mut Self)) {
            self.joined += 1;
            f(self);
            self.joined -= 1;
        }

        /// [`Self::suppressed_subtree`] for a `def` / `class` / `module` /
        /// `class <<` body, with its `locals` shadowing the enclosing scope
        /// (added to [`Recovered::bound`]).
        fn fresh_scope(
            &mut self,
            locals: &ruby_prism::ConstantList<'pr>,
            f: impl FnOnce(&mut Self),
        ) {
            let mark = self.bound.len();
            self.bound.extend(
                locals
                    .iter()
                    .map(|name| String::from_utf8_lossy(name.as_slice()).into_owned()),
            );
            self.suppressed_subtree(f);
            self.bound.truncate(mark);
        }

        /// Visit `f` where the reference DISCARDS the position's post-scope
        /// or never evaluates it — see [`Recovered::blocked`]. The join
        /// mark is cleared too: an inner joiner cannot re-arm a widening
        /// that never reaches the merge.
        fn blocked_subtree(&mut self, f: impl FnOnce(&mut Self)) {
            let saved = std::mem::replace(&mut self.joined, 0);
            self.blocked += 1;
            f(self);
            self.blocked -= 1;
            self.joined = saved;
        }

        /// Visit `f` inside a body whose text the reference's
        /// content-writeback scan covers — see [`Recovered::iterative`].
        fn under_iterative(&mut self, f: impl FnOnce(&mut Self)) {
            self.iterative += 1;
            f(self);
            self.iterative -= 1;
        }

        /// Visit `f` inside a fresh local scope — see
        /// [`Recovered::suppressed`].
        fn suppressed_subtree(&mut self, f: impl FnOnce(&mut Self)) {
            self.suppressed += 1;
            f(self);
            self.suppressed -= 1;
        }

        /// Visit `f` inside a typed-operand position — see
        /// [`Recovered::typed`]. Unlike `blocked_subtree` this does NOT
        /// clear `joined`: a typed operand's own nested joins still
        /// describe it (they simply never run an `evaluate` unless
        /// `OperandEffects.any?` gates the element back in — #361).
        fn typed_subtree(&mut self, f: impl FnOnce(&mut Self)) {
            self.typed += 1;
            f(self);
            self.typed -= 1;
        }

        /// Visit `f` inside a typed-but-never-evaluated operand position
        /// — see [`Recovered::dead`].
        fn dead_subtree(&mut self, f: impl FnOnce(&mut Self)) {
            self.dead += 1;
            f(self);
            self.dead -= 1;
        }

        /// Whether a compound index write reached HERE is recovered whole
        /// (lowers to `Node::IndexWrite` and widens its receiver). Under
        /// `iterative` the writeback scan lands it regardless of the
        /// position or jump that wraps it; otherwise only when its scope
        /// reaches a join that drops the slot narrowing (`joined`)
        /// without being discarded first (`blocked`). A fresh local
        /// scope (`suppressed`) wins over both: the write mutates an
        /// inner local, never the enclosing one.
        fn index_write_joined(&self) -> bool {
            self.suppressed == 0
                && (self.iterative > 0 || (self.joined > 0 && self.blocked == 0))
        }

        /// Whether a compound index write reached HERE evaluates inline —
        /// a position carrying NO recovery mark at all: straight-line code
        /// or a scope-transparent operand (a splat argument, a `return`
        /// operand, a container element, an `ensure` body, a bare
        /// `begin`). The reference's `eval_index_or_write` /
        /// `eval_index_write` run it there and keep the effects: the
        /// `[]=` receiver widening AND — for `||=` — the `(h, k)` indexed
        /// narrowing (`eval_index_or_write` → `Scope#with_indexed_narrowing`,
        /// rigor-rs#325). The write is `push`ed whole so the flow machinery
        /// can apply both; the `operand` flag it gets marks this case off
        /// from a `index_write_joined()` push.
        fn index_write_transparent(&self) -> bool {
            self.joined == 0
                && self.blocked == 0
                && self.iterative == 0
                && self.next_sink == 0
                && self.suppressed == 0
        }

        /// Whether a syntactically-exiting arm still lands its scope
        /// downstream: an arm holding a `next` that targets the
        /// iterated/`for` body it lives in merges back through
        /// `loop_iteration`'s join — inside a `for` body's `next_sink`
        /// and inside `while`/`until`/block/lambda bodies alike
        /// (`eval_loop` merges the scope at every targeting `next`) — an
        /// arm holding a `break` targeting an iterated body lands its
        /// locals through `join_break_scopes` (a `for` body's `break`
        /// does NOT land — `eval_for` collects no break scopes) — and an
        /// arm holding a `retry` lands its scope on the retry edge
        /// (`retry_edge_for`/`widen_entry_for_retry` re-enter the
        /// `begin` carrying it).
        fn arm_lands(&self, node: &PrismNode<'_>) -> bool {
            let iterated = self.next_sink > 0 || self.iterative > 0;
            (iterated && has_targeted_next(node))
                || (self.iterative > 0 && has_targeted_break(node))
                || has_targeted_retry(node)
        }

        /// One rescue arm's non-chain children — exceptions, `rescue => x`
        /// reference, statements. The caller iterates `subsequent` itself so
        /// each arm can carry its own live/blocked mark.
        fn visit_rescue_arm_parts(&mut self, arm: &ruby_prism::RescueNode<'pr>) {
            for exception in arm.exceptions().iter() {
                self.visit(&exception);
            }
            if let Some(reference) = arm.reference() {
                self.visit(&reference);
            }
            if let Some(statements) = arm.statements() {
                self.visit(&statements.as_node());
            }
        }

        /// The `when`/`in` arm list of a `case`/`case in`, per
        /// `join_case_branch_scopes`: a terminated arm contributes no scope
        /// (blocked — unless its scope still lands downstream, `arm_lands`);
        /// a sole live arm returns unjoined (inherits the outer mark);
        /// two-or-more live arms join (statements under the mark,
        /// conditions/pattern/guard inheriting — they shape-narrow only).
        /// `no_match_path` is `true` only for `case`/`when`: an absent
        /// `else` is a real fall-through arm there, while `case`/`in`
        /// without `else` raises `NoMatchingPatternError` on no match —
        /// `pattern_case_matches_every_path?` joins only the actual arms.
        /// The all-dead fallback joins every arm either way.
        fn visit_case_arms(
            &mut self,
            arms: &[PrismNode<'pr>],
            else_node: Option<&PrismNode<'pr>>,
            no_match_path: bool,
        ) {
            let else_dead = match else_node {
                Some(e) => case_arm_exits(e) && !self.arm_lands(e),
                None => !no_match_path,
            };
            let arm_dead = |c: &Self, a: &PrismNode<'pr>| {
                case_arm_exits(a) && !c.arm_lands(a)
            };
            let live = arms.iter().filter(|a| !arm_dead(self, a)).count()
                + usize::from(!else_dead);
            for arm in arms {
                if arm_dead(self, arm) {
                    if live == 0 {
                        // Every arm's statements still join into the
                        // post-scope, but the conditions/pattern/guard stay
                        // blocked — `eval_when_or_in` never scope-evals them
                        // even when the arm's scope is joined (rigor-rs#357).
                        self.visit_case_arm_parts(arm, true);
                    } else {
                        self.blocked_subtree(|c| c.visit(arm));
                    }
                } else {
                    self.visit_case_arm_parts(arm, live >= 2);
                }
            }
            if let Some(e) = else_node {
                if else_dead {
                    if live == 0 {
                        self.under_join(|c| c.visit(e));
                    } else {
                        self.blocked_subtree(|c| c.visit(e));
                    }
                } else {
                    self.visit_case_arm_parts(e, live >= 2);
                }
            }
        }

        /// One `when`/`in`/`else` arm: the conditions, pattern and guard are
        /// shape-narrowed only (`Narrowing.case_when_scopes` pattern-matches
        /// them; `eval_when_or_in` evals `node.statements` alone), so a write
        /// inside never applies scope effects — blocked in every case.
        /// `join_body` decides whether the statements' scope is joined.
        fn visit_case_arm_parts(&mut self, arm: &PrismNode<'pr>, join_body: bool) {
            let visit_body = |c: &mut Self, s: ruby_prism::Node<'pr>| {
                if join_body {
                    c.under_join(|c2| c2.visit(&s));
                } else {
                    c.visit(&s);
                }
            };
            if let Some(when) = arm.as_when_node() {
                for condition in when.conditions().iter() {
                    self.blocked_subtree(|c| c.visit(&condition));
                }
                if let Some(statements) = when.statements() {
                    visit_body(self, statements.as_node());
                }
                return;
            }
            if let Some(in_node) = arm.as_in_node() {
                // Prism 1.9 folds `in P if G` into the pattern as an `IfNode`
                // wrapper, so the guard is visited with the pattern — both
                // blocked (shape-narrowed, never scope-evaluated) and DEAD
                // for operand purposes: `Narrowing.case_when_scopes` types
                // the pattern only, so no `OperandEffects` gate rescues a
                // write inside (`case h; in {a: x} if (h.default ||= 0)`
                // keeps the narrowing on the oracle, rigor-rs#343, #361).
                self.dead_subtree(|c| {
                    c.blocked_subtree(|c2| c2.visit(&in_node.pattern()))
                });
                if let Some(statements) = in_node.statements() {
                    visit_body(self, statements.as_node());
                }
                return;
            }
            if let Some(else_node) = arm.as_else_node() {
                if let Some(statements) = else_node.statements() {
                    visit_body(self, statements.as_node());
                }
            }
        }
    }
    // Override each recoverable node type to RECORD it and stop (do not recurse —
    // `lower_node` will recurse into it once, normally). Every OTHER node type
    // keeps the trait's default recursion, so we descend through the unhandled
    // wrapper(s) until we reach the outermost recoverable nodes. This guarantees
    // each recoverable node is collected exactly once (no double-lowering, which
    // for a call would otherwise mint a duplicate diagnostic).
    impl<'pr> Visit<'pr> for Collector<'_, 'pr> {
        // A `BlockNode` / `LambdaNode` buried under the wrapper is CROSSED, not
        // recorded: the calls inside stay reachable, but the closure's `locals`
        // shadow the enclosing scope for everything under it (rigor-rs#137 —
        // `super { |o| o + 1 }` reads `o` as the parameter, not an outer
        // local). The names accumulate on `self.bound` until the block exits.
        // The body is also an ITERATED position for an outer local's compound
        // index write: `evaluate_invocation` / `content_writeback_block_captures`
        // join the scope at every `next` and the text-scanned mutations into
        // the continuation, whatever position or jump wraps the write —
        // `b.each { x = foo rescue (h[:a] ||= 1; break) }` is silent on the
        // oracle. The exception is a body that never runs: under a blocked
        // position outside any iterated body (`super { h[:a] ||= 1 }` — the
        // oracle fires) no writeback applies (rigor-rs#312).
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            let wmark = self.widened.len();
            let loc = node.location();
            if self.unentered_block == Some((loc.start_offset(), loc.end_offset())) {
                self.unentered_block = None;
                self.widened.extend(closure_written_locals(&node.as_node()));
            }
            let mark = self.bound.len();
            self.bound.extend(
                node.locals()
                    .iter()
                    .map(|name| String::from_utf8_lossy(name.as_slice()).into_owned()),
            );
            let iterated = self.iterative > 0 || self.blocked == 0;
            if iterated {
                self.iterative += 1;
            }
            // Deferred scope: a compound attribute write's widening is
            // scoped to the closure run, never written back
            // (`OperandEffects` excludes `Call*WriteNode`s, rigor-rs#343).
            self.closure += 1;
            ruby_prism::visit_block_node(self, node);
            self.closure -= 1;
            if iterated {
                self.iterative -= 1;
            }
            self.bound.truncate(mark);
            self.widened.truncate(wmark);
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            // A lambda in a never-evaluated operand (`super(-> { … })`,
            // `yield(-> { … })`) is never entered either.
            let wmark = self.widened.len();
            if self.blocked > 0 {
                self.widened.extend(closure_written_locals(&node.as_node()));
            }
            let mark = self.bound.len();
            self.bound.extend(
                node.locals()
                    .iter()
                    .map(|name| String::from_utf8_lossy(name.as_slice()).into_owned()),
            );
            let iterated = self.iterative > 0 || self.blocked == 0;
            if iterated {
                self.iterative += 1;
            }
            self.closure += 1;
            ruby_prism::visit_lambda_node(self, node);
            self.closure -= 1;
            if iterated {
                self.iterative -= 1;
            }
            self.bound.truncate(mark);
            self.widened.truncate(wmark);
        }
        fn visit_local_variable_read_node(
            &mut self,
            node: &ruby_prism::LocalVariableReadNode<'pr>,
        ) {
            self.push(node.as_node());
        }
        fn visit_local_variable_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableWriteNode<'pr>,
        ) {
            self.push(node.as_node());
        }
        fn visit_local_variable_operator_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>,
        ) {
            self.push(node.as_node());
        }
        fn visit_local_variable_and_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableAndWriteNode<'pr>,
        ) {
            self.push(node.as_node());
        }
        fn visit_local_variable_or_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableOrWriteNode<'pr>,
        ) {
            self.push(node.as_node());
        }
        // A compound index write (`h[k] ||= v` / `h[k] &&= v` / `h[k] op= v`)
        // is recovered whole (`push` → `Node::IndexWrite`) wherever the
        // reference evaluator RUNS it — which is everywhere EXCEPT a
        // position whose scope effects are discarded outright (`blocked`: a
        // never-evaluated operand, a terminated arm, a shape-narrowed
        // `when`/`in` condition or guard, a multi-write target expression)
        // or one that binds a fresh local scope (`suppressed`). A joined
        // position (`index_write_joined`) lowers it so the `[]=` widening
        // can land through the join — which also intersects the `h[k] ->
        // stored` narrowing away. An evaluated operand-transparent
        // position (`index_write_transparent` — a splat argument, a
        // `return` operand, a container element: rigor-rs#325) lowers it
        // too, flagged `operand`, so the flow machinery can mint the
        // receiver's nominal carrier instead of `Dynamic` AND apply the
        // `h[k] -> stored` narrowing the reference records via
        // `Scope#with_indexed_narrowing`.
        fn visit_index_or_write_node(
            &mut self,
            node: &ruby_prism::IndexOrWriteNode<'pr>,
        ) {
            if self.index_write_joined() || self.index_write_transparent() {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_index_or_write_node(self, node);
            }
        }
        fn visit_index_and_write_node(
            &mut self,
            node: &ruby_prism::IndexAndWriteNode<'pr>,
        ) {
            if self.index_write_joined() || self.index_write_transparent() {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_index_and_write_node(self, node);
            }
        }
        fn visit_index_operator_write_node(
            &mut self,
            node: &ruby_prism::IndexOperatorWriteNode<'pr>,
        ) {
            if self.index_write_joined() || self.index_write_transparent() {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_index_operator_write_node(self, node);
            }
        }
        // `recv.attr ||= v` / `recv.attr &&= v` / `recv.attr op= v` — the
        // compound ATTRIBUTE writes (`eval_attribute_compound_write` —
        // `widen_attribute_write` keyed on `write_name`, rigor-rs#343).
        // Always `push`ed whole as `Node::AttrWrite`: the flow machinery
        // needs the writer, and the recovered `typed`/`closure`/`suppressed`
        // marks — not the recovery itself — decide whether its widening
        // lands. (Under `suppress_calls` the push records `suppressed`, so
        // `defined?(h.default ||= 0)` keeps its reads while skipping the
        // mutation.)
        fn visit_call_or_write_node(&mut self, node: &ruby_prism::CallOrWriteNode<'pr>) {
            self.push(node.as_node());
        }
        fn visit_call_and_write_node(&mut self, node: &ruby_prism::CallAndWriteNode<'pr>) {
            self.push(node.as_node());
        }
        fn visit_call_operator_write_node(
            &mut self,
            node: &ruby_prism::CallOperatorWriteNode<'pr>,
        ) {
            self.push(node.as_node());
        }
        // ---- typed operand positions (rigor-rs#343, #361) -----------
        // The reference TYPES these operand positions — `OperandWalk.
        // thread_operand`/`operand_scope` for call operands and splat
        // contents, `eval_value_container` for literal elements,
        // `eval_interpolation` for `#{…}` parts — but gates each ELEMENT
        // on `OperandEffects.any?`, still `evaluate`-ing an operand whose
        // subtree carries an outliving effect. The walk marks the subtree
        // `typed`; `lower_recovered` re-gates each recovered node through
        // `operand_mode` — so `puts(*(h.default ||= (y = 1)))` lands its
        // `default=` widening while `puts(*(h.default ||= 0))` keeps the
        // `(h, k)` narrowing. A position the reference types but can
        // never evaluate — `jump_value_type`'s `return` operand, an `in`
        // pattern — is `dead` instead, so the gate cannot rescue it.
        fn visit_splat_node(&mut self, node: &ruby_prism::SplatNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_splat_node(c, node));
        }
        fn visit_assoc_splat_node(&mut self, node: &ruby_prism::AssocSplatNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_assoc_splat_node(c, node));
        }
        fn visit_array_node(&mut self, node: &ruby_prism::ArrayNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_array_node(c, node));
        }
        fn visit_hash_node(&mut self, node: &ruby_prism::HashNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_hash_node(c, node));
        }
        fn visit_keyword_hash_node(&mut self, node: &ruby_prism::KeywordHashNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_keyword_hash_node(c, node));
        }
        fn visit_assoc_node(&mut self, node: &ruby_prism::AssocNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_assoc_node(c, node));
        }
        fn visit_interpolated_string_node(
            &mut self,
            node: &ruby_prism::InterpolatedStringNode<'pr>,
        ) {
            self.typed_subtree(|c| ruby_prism::visit_interpolated_string_node(c, node));
        }
        fn visit_interpolated_symbol_node(
            &mut self,
            node: &ruby_prism::InterpolatedSymbolNode<'pr>,
        ) {
            self.typed_subtree(|c| ruby_prism::visit_interpolated_symbol_node(c, node));
        }
        fn visit_interpolated_x_string_node(
            &mut self,
            node: &ruby_prism::InterpolatedXStringNode<'pr>,
        ) {
            self.typed_subtree(|c| ruby_prism::visit_interpolated_x_string_node(c, node));
        }
        fn visit_range_node(&mut self, node: &ruby_prism::RangeNode<'pr>) {
            self.typed_subtree(|c| ruby_prism::visit_range_node(c, node));
        }
        // `jump_value_type` TYPES a `return` operand for the jump's own
        // value but the evaluator discards that scope outright — no
        // `OperandEffects` gate can rescue a write inside (#361).
        fn visit_return_node(&mut self, node: &ruby_prism::ReturnNode<'pr>) {
            self.dead_subtree(|c| ruby_prism::visit_return_node(c, node));
        }
        // Scope-joining constructs crossed under a wrapper, granular to match
        // `statement_evaluator.rb`. `eval_rescue_modifier` joins the
        // expression scope with the arm's — but when the arm unconditionally
        // exits (`branch_unconditionally_exits?` → `[type, after_expression]`)
        // the arm's scope is DISCARDED and the expression's survives
        // unjoined. That test is the STRICT syntactic one (rescue_arm_exits —
        // not the Bot-inclusive `branch_terminates?` the other sites use): an
        // `if`/`unless` there never exits because the else slot arrives as an
        // `ElseNode`, which the reference's dispatch does not unwrap. A
        // discarded arm still lands when a `next` inside it targets a
        // `next`-sink body (`for`), or under `iterative` via the writeback.
        fn visit_rescue_modifier_node(
            &mut self,
            node: &ruby_prism::RescueModifierNode<'pr>,
        ) {
            // Both operands are TYPED — `eval_rescue_modifier` joins
            // `type_rescue_modifier`'s pure type-of evaluation; the join
            // marks below describe the post-scope shape, but no
            // `evaluate`-only effect (a compound attribute write's
            // widening) lands inside either side (rigor-rs#343).
            let arm = node.rescue_expression();
            self.rescue_modifier += 1;
            self.typed_subtree(|c| {
                if rescue_arm_exits(&arm) && !c.arm_lands(&arm) {
                    c.visit(&node.expression());
                    c.blocked_subtree(|c2| c2.visit(&node.rescue_expression()));
                } else {
                    c.under_join(|c2| ruby_prism::visit_rescue_modifier_node(c2, node));
                }
            });
            self.rescue_modifier -= 1;
        }
        fn visit_instance_variable_write_node(
            &mut self,
            node: &ruby_prism::InstanceVariableWriteNode<'pr>,
        ) {
            if self.rescue_modifier > 0 {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_instance_variable_write_node(self, node);
            }
        }
        fn visit_instance_variable_operator_write_node(
            &mut self,
            node: &ruby_prism::InstanceVariableOperatorWriteNode<'pr>,
        ) {
            if self.rescue_modifier > 0 {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_instance_variable_operator_write_node(self, node);
            }
        }
        fn visit_instance_variable_and_write_node(
            &mut self,
            node: &ruby_prism::InstanceVariableAndWriteNode<'pr>,
        ) {
            if self.rescue_modifier > 0 {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_instance_variable_and_write_node(self, node);
            }
        }
        fn visit_instance_variable_or_write_node(
            &mut self,
            node: &ruby_prism::InstanceVariableOrWriteNode<'pr>,
        ) {
            if self.rescue_modifier > 0 {
                self.push(node.as_node());
            } else {
                ruby_prism::visit_instance_variable_or_write_node(self, node);
            }
        }
        // `and_or_with_edges`: the LEFT operand's scope feeds the right and
        // the final join — a left-side narrowing survives, so the left
        // inherits the outer mark. The right joins — unless it terminates
        // (`branch_terminates?` → the skipped edge alone returns, the right's
        // scope discarded).
        fn visit_and_node(&mut self, node: &ruby_prism::AndNode<'pr>) {
            self.visit(&node.left());
            if unconditional_exit(&node.right()) && !self.arm_lands(&node.right()) {
                self.blocked_subtree(|c| c.visit(&node.right()));
            } else {
                self.under_join(|c| c.visit(&node.right()));
            }
        }
        fn visit_or_node(&mut self, node: &ruby_prism::OrNode<'pr>) {
            self.visit(&node.left());
            if unconditional_exit(&node.right()) && !self.arm_lands(&node.right()) {
                self.blocked_subtree(|c| c.visit(&node.right()));
            } else {
                self.under_join(|c| c.visit(&node.right()));
            }
        }
        // `eval_if`: the predicate evaluates straight-line (both edges
        // inherit its narrowing). A constant-folded predicate
        // (`branch_certainty` → `live_branch_for_if`) evaluates ONLY the
        // live arm straight-line — the dead arm's scope never exists.
        // Otherwise both branches join — except the two early returns:
        // a terminated then-arm with no `else` (`→ falsey_scope`), and a
        // terminated else with a then (`→ then_scope`). Each discards one
        // arm's scope while the other survives UNJOINED.
        fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
            self.visit(&node.predicate());
            let statements = node.statements().map(|s| s.as_node());
            let subsequent = node.subsequent();
            match literal_truthiness(&node.predicate()) {
                Some(true) => {
                    if let Some(s) = &statements {
                        self.visit(s);
                    }
                    if let Some(s) = &subsequent {
                        self.blocked_subtree(|c| c.visit(s));
                    }
                }
                Some(false) => {
                    if let Some(s) = &statements {
                        self.blocked_subtree(|c| c.visit(s));
                    }
                    if let Some(s) = &subsequent {
                        self.visit(s);
                    }
                }
                None => {
                    let then_dropped = statements
                        .as_ref()
                        .is_some_and(|s| unconditional_exit(s) && !self.arm_lands(s))
                        && subsequent.is_none();
                    let else_dropped = subsequent
                        .as_ref()
                        .is_some_and(|s| unconditional_exit(s) && !self.arm_lands(s))
                        && statements.is_some();
                    if then_dropped {
                        if let Some(s) = &statements {
                            self.blocked_subtree(|c| c.visit(s));
                        }
                    } else if else_dropped {
                        if let Some(s) = &statements {
                            self.visit(s);
                        }
                        if let Some(s) = &subsequent {
                            self.blocked_subtree(|c| c.visit(s));
                        }
                    } else {
                        self.under_join(|c| {
                            if let Some(s) = &statements {
                                c.visit(s);
                            }
                            if let Some(s) = &subsequent {
                                c.visit(s);
                            }
                        });
                    }
                }
            }
        }
        // `eval_unless` — same early returns, truthy/falsey edges swapped.
        fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
            self.visit(&node.predicate());
            let statements = node.statements().map(|s| s.as_node());
            let else_clause = node.else_clause().map(|e| e.as_node());
            match literal_truthiness(&node.predicate()) {
                // `unless` runs its body when the predicate is FALSEY.
                Some(false) => {
                    if let Some(s) = &statements {
                        self.visit(s);
                    }
                    if let Some(s) = &else_clause {
                        self.blocked_subtree(|c| c.visit(s));
                    }
                }
                Some(true) => {
                    if let Some(s) = &statements {
                        self.blocked_subtree(|c| c.visit(s));
                    }
                    if let Some(s) = &else_clause {
                        self.visit(s);
                    }
                }
                None => {
                    let body_dropped = statements
                        .as_ref()
                        .is_some_and(|s| unconditional_exit(s) && !self.arm_lands(s))
                        && else_clause.is_none();
                    let else_dropped = else_clause
                        .as_ref()
                        .is_some_and(|s| unconditional_exit(s) && !self.arm_lands(s))
                        && statements.is_some();
                    if body_dropped {
                        if let Some(s) = &statements {
                            self.blocked_subtree(|c| c.visit(s));
                        }
                    } else if else_dropped {
                        if let Some(s) = &statements {
                            self.visit(s);
                        }
                        if let Some(s) = &else_clause {
                            self.blocked_subtree(|c| c.visit(s));
                        }
                    } else {
                        self.under_join(|c| {
                            if let Some(s) = &statements {
                                c.visit(s);
                            }
                            if let Some(s) = &else_clause {
                                c.visit(s);
                            }
                        });
                    }
                }
            }
        }
        // `eval_loop`: the predicate's narrowing lands in `post_pred`, which
        // both join members derive from — it survives (predicate inherits).
        // The body is ITERATED: `loop_iteration` merges the scope at every
        // targeting `next`, `join_break_scopes` recovers `break`-path locals,
        // and `loop_content_writeback` text-scans the body so every compound
        // index write's `[]=` widening lands regardless of position or jump.
        fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
            self.visit(&node.predicate());
            self.inside_loop += 1;
            self.under_iterative(|c| {
                if let Some(statements) = node.statements() {
                    c.visit(&statements.as_node());
                }
            });
            self.inside_loop -= 1;
        }
        fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
            self.visit(&node.predicate());
            self.inside_loop += 1;
            self.under_iterative(|c| {
                if let Some(statements) = node.statements() {
                    c.visit(&statements.as_node());
                }
            });
            self.inside_loop -= 1;
        }
        // `eval_for` has NO `loop_content_writeback` — a `break`/`raise` arm
        // is dropped like any unjoined scope — but its single
        // `loop_iteration` still joins the scope at every targeting `next`
        // (`next_sink`), and the fall-through/body scope joins the
        // continuation (`joined`).
        fn visit_for_node(&mut self, node: &ruby_prism::ForNode<'pr>) {
            self.visit(&node.collection());
            self.next_sink += 1;
            self.inside_loop += 1;
            self.under_join(|c| {
                c.visit(&node.index());
                if let Some(statements) = node.statements() {
                    c.visit(&statements.as_node());
                }
            });
            self.inside_loop -= 1;
            self.next_sink -= 1;
        }
        // `eval_case`: the subject evaluates once, straight-line. Each arm's
        // statements feed `join_case_branch_scopes` — an arm that terminates
        // contributes NO scope (blocked), a sole live arm returns unjoined
        // (inherits), two-or-more live arms join. Conditions / patterns /
        // guards shape-narrow only (`Narrowing.case_when_scopes` — no scope
        // threading) so they inherit the outer mark, never the arm's.
        fn visit_case_node(&mut self, node: &ruby_prism::CaseNode<'pr>) {
            if let Some(predicate) = node.predicate() {
                self.visit(&predicate);
            }
            let arms: Vec<PrismNode<'pr>> = node.conditions().iter().collect();
            let else_node = node.else_clause().map(|e| e.as_node());
            // `case`/`when`: an absent `else` is a real no-match arm.
            self.visit_case_arms(&arms, else_node.as_ref(), true);
        }
        fn visit_case_match_node(&mut self, node: &ruby_prism::CaseMatchNode<'pr>) {
            if let Some(predicate) = node.predicate() {
                self.visit(&predicate);
            }
            let arms: Vec<PrismNode<'pr>> = node.conditions().iter().collect();
            let else_node = node.else_clause().map(|e| e.as_node());
            // `case`/`in` without `else` has no no-match arm: no match raises
            // `NoMatchingPatternError`, and `pattern_case_matches_every_path?`
            // joins only the actual `in` results.
            self.visit_case_arms(&arms, else_node.as_ref(), false);
        }
        // `eval_begin`: body + rescue arms + else are alternative exit paths
        // joined by `reduce_scopes_with_nil_injection` — but a rescue arm
        // that terminates is filtered out (`live_rescue_results` →
        // `branch_terminates?`), and when NO arm lives the primary scope
        // returns unjoined (`live_rescues.empty?` fast path). `ensure` is
        // `sub_eval`'d straight-line ONTO the joined exit scope, so its own
        // effects never pass through the join — it inherits the outer mark.
        fn visit_begin_node(&mut self, node: &ruby_prism::BeginNode<'pr>) {
            if node.rescue_clause().is_none() {
                ruby_prism::visit_begin_node(self, node);
                return;
            }
            let arm_dead = |c: &Self, r: &ruby_prism::RescueNode<'pr>| {
                r.statements()
                    .is_some_and(|s| unconditional_exit(&s.as_node()) && !c.arm_lands(&s.as_node()))
            };
            let mut live = 0usize;
            let mut cur = node.rescue_clause();
            while let Some(r) = cur {
                live += usize::from(!arm_dead(self, &r));
                cur = r.subsequent();
            }
            // `live_rescues.empty?` — the exit scope is the primary scope
            // alone, unjoined; dead arms are dropped outright. An arm
            // whose TAIL exits still counts live when it holds a `retry`:
            // `arm_lands` lets it through (`retry_edge_for` lands its
            // scope back in the primary frame).
            if let Some(statements) = node.statements() {
                if live == 0 {
                    self.visit(&statements.as_node());
                } else {
                    self.under_join(|c| c.visit(&statements.as_node()));
                }
            }
            let mut cur = node.rescue_clause();
            while let Some(r) = cur {
                if arm_dead(self, &r) {
                    self.blocked_subtree(|c| c.visit_rescue_arm_parts(&r));
                } else {
                    self.under_join(|c| c.visit_rescue_arm_parts(&r));
                }
                cur = r.subsequent();
            }
            if let Some(else_clause) = node.else_clause() {
                if live == 0 {
                    self.visit(&else_clause.as_node());
                } else {
                    self.under_join(|c| c.visit(&else_clause.as_node()));
                }
            }
            if let Some(ensure_clause) = node.ensure_clause() {
                self.visit(&ensure_clause.as_node());
            }
        }
        // `super` / `yield` / `BEGIN` / `END` have no evaluator in the
        // reference — the operand never runs, so a write inside can neither
        // widen nor narrow an enclosing local (operand reads are still
        // recovered — `flow.dead-assignment` counts them).
        fn visit_super_node(&mut self, node: &ruby_prism::SuperNode<'pr>) {
            let saved = self.unentered_block.take();
            if let Some(block) = node.block().filter(|b| b.as_block_node().is_some()) {
                let loc = block.location();
                self.unentered_block = Some((loc.start_offset(), loc.end_offset()));
            }
            self.blocked_subtree(|c| ruby_prism::visit_super_node(c, node));
            self.unentered_block = saved;
        }
        fn visit_forwarding_super_node(
            &mut self,
            node: &ruby_prism::ForwardingSuperNode<'pr>,
        ) {
            let saved = self.unentered_block.take();
            if let Some(block) = node.block() {
                let loc = block.location();
                self.unentered_block = Some((loc.start_offset(), loc.end_offset()));
            }
            self.blocked_subtree(|c| ruby_prism::visit_forwarding_super_node(c, node));
            self.unentered_block = saved;
        }
        fn visit_yield_node(&mut self, node: &ruby_prism::YieldNode<'pr>) {
            self.blocked_subtree(|c| ruby_prism::visit_yield_node(c, node));
        }
        fn visit_pre_execution_node(
            &mut self,
            node: &ruby_prism::PreExecutionNode<'pr>,
        ) {
            self.blocked_subtree(|c| ruby_prism::visit_pre_execution_node(c, node));
        }
        fn visit_post_execution_node(
            &mut self,
            node: &ruby_prism::PostExecutionNode<'pr>,
        ) {
            self.blocked_subtree(|c| ruby_prism::visit_post_execution_node(c, node));
        }
        // `def` / `class` / `module` / `class <<` open a fresh local scope:
        // a compound index write crossed inside mutates an INNER local —
        // the receiver doesn't even parse as a local read there — so the
        // writeback scan's `LocalVariableReadNode` test declines it too:
        // suppressed PERMANENTLY, inside an iterated body or out.
        // Descending keeps the write's operand reads reachable without
        // inventing a `Node::IndexWrite` that would widen a same-named
        // outer local.
        //
        // A fresh local scope's `locals` are its own, like a crossed
        // closure's: they join `bound`, so a read or write of one never
        // reaches a same-named enclosing local (rigor-rs#493 —
        // `c = [1]; super { def q; c = [1]; c.nope; end }` is silent on the
        // oracle, and the flattened `c.nope` used to read the outer `[1]`).
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            // A dynamic constant-path base evaluates before the write, and
            // the reference's `rigor_each_child` def-attribution walk reaches
            // a `def` there. Recover it whole so its owned lowering lands in
            // the arena; the def walk/orphan pass then attributes it under
            // the enclosing owner instead of losing it with the unmodeled
            // path write (rigor-rs#188).
            if self.const_path_target > 0 {
                self.push(node.as_node());
                return;
            }
            self.fresh_scope(&node.locals(), |c| ruby_prism::visit_def_node(c, node));
        }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if self.const_path_target > 0 {
                self.push(node.as_node());
                return;
            }
            self.fresh_scope(&node.locals(), |c| ruby_prism::visit_class_node(c, node));
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            if self.const_path_target > 0 {
                self.push(node.as_node());
                return;
            }
            self.fresh_scope(&node.locals(), |c| ruby_prism::visit_module_node(c, node));
        }
        fn visit_singleton_class_node(
            &mut self,
            node: &ruby_prism::SingletonClassNode<'pr>,
        ) {
            if self.const_path_target > 0 {
                self.push(node.as_node());
                return;
            }
            self.fresh_scope(&node.locals(), |c| {
                ruby_prism::visit_singleton_class_node(c, node)
            });
        }
        // Constant-path writes are unmodeled, but their target's dynamic
        // base is still evaluated. Visit the target with the marker above so
        // definition-bearing nodes in it are recovered whole; the value keeps
        // the ordinary recovery rules.
        fn visit_constant_path_write_node(
            &mut self,
            node: &ruby_prism::ConstantPathWriteNode<'pr>,
        ) {
            self.const_path_target += 1;
            self.visit(&node.target().as_node());
            self.const_path_target -= 1;
            self.visit(&node.value());
        }
        fn visit_constant_path_or_write_node(
            &mut self,
            node: &ruby_prism::ConstantPathOrWriteNode<'pr>,
        ) {
            self.const_path_target += 1;
            self.visit(&node.target().as_node());
            self.const_path_target -= 1;
            self.visit(&node.value());
        }
        fn visit_constant_path_and_write_node(
            &mut self,
            node: &ruby_prism::ConstantPathAndWriteNode<'pr>,
        ) {
            self.const_path_target += 1;
            self.visit(&node.target().as_node());
            self.const_path_target -= 1;
            self.visit(&node.value());
        }
        fn visit_constant_path_operator_write_node(
            &mut self,
            node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>,
        ) {
            self.const_path_target += 1;
            self.visit(&node.target().as_node());
            self.const_path_target -= 1;
            self.visit(&node.value());
        }
        fn visit_symbol_node(&mut self, node: &ruby_prism::SymbolNode<'pr>) {
            if !self.suppress_symbols {
                self.push(node.as_node());
            }
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if self.suppress_calls {
                // Under a `defined?` operand: not reachable code, so never
                // recorded — but keep descending, because a local READ inside the
                // call's receiver/arguments still counts as a read.
                ruby_prism::visit_call_node(self, node);
                return;
            }
            self.push(node.as_node());
        }
        // A `defined?` buried under an unhandled wrapper (`super(defined?(x))`)
        // is recovered WHOLE, so its own lowering applies the call suppression
        // instead of this walk recovering the operand's calls as live code.
        fn visit_defined_node(&mut self, node: &ruby_prism::DefinedNode<'pr>) {
            self.push(node.as_node());
        }
        // A multi-write buried under an unhandled wrapper is recovered WHOLE
        // (its own lowering re-lowers the RHS), so its target names still reach
        // `collect_flow_writes`. Without this the wrapper's default recursion
        // would recover only the RHS's reads/calls and drop the LHS names again.
        fn visit_multi_write_node(&mut self, node: &ruby_prism::MultiWriteNode<'pr>) {
            self.push(node.as_node());
        }
        // A jump buried under an unhandled wrapper (`raise "x" rescue break
        // "s"` — a RescueModifierNode has no owned variant) is recovered WHOLE
        // too: its own lowering emits the `Jump`/`Other{jump}` carrier the
        // exactly-once block-timing proof (rigor-rs#140) scans for, and the
        // reference's block-level jump scan descends the same wrappers —
        // `JUMP_BOUNDARY_NODES` prunes only nested blocks/lambdas/defs/loops.
        // Recovered here only means the node exists in the arena; the
        // `Recovered` carrier still keeps its order and reachability unknown.
        fn visit_break_node(&mut self, node: &ruby_prism::BreakNode<'pr>) {
            self.push(node.as_node());
        }
        fn visit_next_node(&mut self, node: &ruby_prism::NextNode<'pr>) {
            self.push(node.as_node());
        }
        fn visit_redo_node(&mut self, node: &ruby_prism::RedoNode<'pr>) {
            self.push(node.as_node());
        }
        fn visit_retry_node(&mut self, node: &ruby_prism::RetryNode<'pr>) {
            self.push(node.as_node());
        }
    }
    let mut out = Vec::new();
    let mut c = Collector {
        out: &mut out,
        suppress_calls,
        suppress_symbols: suppress_calls,
        bound: Vec::new(),
        widened: Vec::new(),
        unentered_block: None,
        joined: u32::from(marks.joined),
        blocked: u32::from(marks.blocked),
        iterative: u32::from(marks.iterative),
        next_sink: u32::from(marks.next_sink),
        suppressed: u32::from(marks.suppressed),
        typed: u32::from(marks.typed),
        dead: u32::from(marks.dead),
        closure: u32::from(marks.closure),
        inside_loop: u32::from(marks.inside_loop),
        rescue_modifier: 0,
        const_path_target: 0,
    };
    // Visit the wrapper's CHILDREN (not the wrapper itself), so we don't re-handle
    // the unhandled root. The default `visit` dispatches the root to its own
    // (non-overridden) per-type method, which recurses into children — exactly
    // what we want for the root wrapper.
    c.visit(node);
    out
}

/// Prism-level approximation of the reference's `branch_terminates?` for
/// the sites that apply it (`eval_if`/`eval_unless` arm drops,
/// `and_or_with_edges`'s right operand, `join_case_branch_scopes`,
/// `live_rescue_results`): the SYNTACTIC `branch_unconditionally_exits?`
/// set — a `return`/`next`/`break`, a receiverless `raise`/`throw`/`exit`/
/// `abort`/`fail` call, a statement list whose final node exits,
/// parentheses whose body exits — plus the `Type::Bot` half where it is
/// syntactically visible: an `if`/`unless`/`else` whose every arm
/// terminates types `Bot`. A `Bot`-only ending the walk cannot see (a
/// resolved always-raising call) reads as live here — the descending/gap
/// side, never an FP source.
///
/// `redo`/`retry` are NOT counted, though `branch_terminates?` types them
/// `Bot`: their scope lands anyway — `retry` re-enters through
/// `retry_edge_for`, and `redo` is only legal inside an iterated body
/// whose writeback re-merges it.
pub(crate) fn unconditional_exit(node: &PrismNode<'_>) -> bool {
    if node.as_return_node().is_some()
        || node.as_next_node().is_some()
        || node.as_break_node().is_some()
    {
        return true;
    }
    if let Some(call) = node.as_call_node() {
        return call.receiver().is_none()
            && matches!(
                call.name().as_slice(),
                b"raise" | b"throw" | b"exit" | b"abort" | b"fail"
            );
    }
    if let Some(stmts) = node.as_statements_node() {
        return stmts
            .body()
            .iter()
            .last()
            .is_some_and(|last| unconditional_exit(&last));
    }
    // An `else` clause exits exactly when its body does — the reference
    // tests the clause's eval TYPE (`Bot` iff the body exits) since
    // `branch_unconditionally_exits?` has no `ElseNode` arm.
    if let Some(else_node) = node.as_else_node() {
        return else_node
            .statements()
            .is_some_and(|s| unconditional_exit(&s.as_node()));
    }
    if let Some(paren) = node.as_parentheses_node() {
        return paren.body().is_some_and(|b| unconditional_exit(&b));
    }
    if let Some(if_node) = node.as_if_node() {
        // An `if` without `else`/`elsif` never exits: the implicit falsey
        // path lives. Checking `subsequent` first keeps a modifier-if chain
        // (`1 if a if a…`) O(links) — walking the then-arm first re-scanned
        // the remaining suffix at every level (rigor-rs#424).
        let Some(sub) = if_node.subsequent() else {
            return false;
        };
        return if_node
            .statements()
            .is_some_and(|s| unconditional_exit(&s.as_node()))
            && unconditional_exit(&sub);
    }
    if let Some(unless_node) = node.as_unless_node() {
        let Some(else_clause) = unless_node.else_clause() else {
            return false;
        };
        return unless_node
            .statements()
            .is_some_and(|s| unconditional_exit(&s.as_node()))
            && unconditional_exit(&else_clause.as_node());
    }
    false
}

/// Syntactic constant-truthiness — the literal subset of the reference's
/// `branch_certainty`/`predicate_certainty` (statement_evaluator.rb): the
/// join folds the dead arm away when the predicate type is provably
/// truthy/falsey. Anything needing an inferred type is `None` here —
/// including non-falsey nominal carriers the reference still folds (a
/// coverage-gap limitation, not an FP source).
pub(crate) fn literal_truthiness(node: &PrismNode<'_>) -> Option<bool> {
    if node.as_true_node().is_some() {
        return Some(true);
    }
    if node.as_false_node().is_some() || node.as_nil_node().is_some() {
        return Some(false);
    }
    if let Some(paren) = node.as_parentheses_node() {
        return paren.body().and_then(|b| literal_truthiness(&b));
    }
    // `!lit` flips a known literal (`!`/`not` lower to a `!` call).
    if let Some(call) = node.as_call_node() {
        if call.name().as_slice() == b"!" && call.arguments().is_none() {
            if let Some(receiver) = call.receiver() {
                return literal_truthiness(&receiver).map(|v| !v);
            }
        }
        return None;
    }
    // Every other literal is non-nil and non-false — always truthy.
    if node.as_integer_node().is_some()
        || node.as_float_node().is_some()
        || node.as_rational_node().is_some()
        || node.as_imaginary_node().is_some()
        || node.as_string_node().is_some()
        || node.as_interpolated_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_interpolated_symbol_node().is_some()
        || node.as_x_string_node().is_some()
        || node.as_interpolated_x_string_node().is_some()
        || node.as_array_node().is_some()
        || node.as_hash_node().is_some()
        || node.as_range_node().is_some()
        || node.as_regular_expression_node().is_some()
        || node.as_interpolated_regular_expression_node().is_some()
        || node.as_lambda_node().is_some()
    {
        return Some(true);
    }
    None
}

/// Whether a `case`/`case in` arm's evaluated body unconditionally exits —
/// `eval_when_or_in` returns `sub_eval(node.statements)`, whose type is
/// `Bot` exactly when the body exits (the `branch_terminates?` test
/// `join_case_branch_scopes` applies to each arm).
pub(crate) fn case_arm_exits(arm: &PrismNode<'_>) -> bool {
    let statements = if let Some(when) = arm.as_when_node() {
        when.statements().map(|s| s.as_node())
    } else if let Some(in_node) = arm.as_in_node() {
        in_node.statements().map(|s| s.as_node())
    } else if let Some(else_node) = arm.as_else_node() {
        else_node.statements().map(|s| s.as_node())
    } else {
        None
    };
    statements.is_some_and(|s| unconditional_exit(&s))
}


/// The strict, syntactic-only mirror of `branch_unconditionally_exits?` —
/// the verdict `eval_rescue_modifier` alone applies to its rescue arm.
/// Recognises `return`/`next`/`break`, a receiverless `raise`/`throw`/
/// `exit`/`abort`/`fail` call, a statement list or parenthesised group
/// whose final expression exits, and an `if`/`unless` whose then-branch
/// AND else-slot exit — where the else slot is handed over RAW
/// (`node.subsequent` / `node.else_clause`): an explicit `else` arrives as
/// an `ElseNode`, which the dispatch does not unwrap, so an `if`/`unless`
/// NEVER exits at this site even when both arms do. `retry`/`redo` and
/// `Bot`-typed endings are absent — those terminate only via
/// `branch_terminates?`, which the rescue modifier does not consult.
fn rescue_arm_exits(node: &PrismNode<'_>) -> bool {
    if node.as_return_node().is_some()
        || node.as_next_node().is_some()
        || node.as_break_node().is_some()
    {
        return true;
    }
    if let Some(call) = node.as_call_node() {
        return call.receiver().is_none()
            && matches!(
                call.name().as_slice(),
                b"raise" | b"throw" | b"exit" | b"abort" | b"fail"
            );
    }
    if let Some(stmts) = node.as_statements_node() {
        return stmts
            .body()
            .iter()
            .last()
            .is_some_and(|last| rescue_arm_exits(&last));
    }
    if let Some(paren) = node.as_parentheses_node() {
        return paren.body().is_some_and(|b| rescue_arm_exits(&b));
    }
    if let Some(if_node) = node.as_if_node() {
        let Some(sub) = if_node.subsequent() else {
            return false;
        };
        return if_node
            .statements()
            .is_some_and(|s| rescue_arm_exits(&s.as_node()))
            && rescue_arm_exits(&sub);
    }
    if let Some(unless_node) = node.as_unless_node() {
        let Some(else_clause) = unless_node.else_clause() else {
            return false;
        };
        return unless_node
            .statements()
            .is_some_and(|s| rescue_arm_exits(&s.as_node()))
            && rescue_arm_exits(&else_clause.as_node());
    }
    false
}

/// `JumpTargets.boundary?` — a nested block, lambda, `def`, loop or class
/// body retargets the `next`/`break` jumps below it.
fn is_jump_boundary(node: &PrismNode<'_>) -> bool {
    node.as_block_node().is_some()
        || node.as_lambda_node().is_some()
        || node.as_def_node().is_some()
        || node.as_while_node().is_some()
        || node.as_until_node().is_some()
        || node.as_for_node().is_some()
        || node.as_class_node().is_some()
        || node.as_module_node().is_some()
        || node.as_singleton_class_node().is_some()
}

/// `JumpTargets.any?(node, Prism::NextNode)` — whether `node` holds a
/// `next` targeting the construct whose body it lives in, i.e. one
/// reachable without crossing a [`is_jump_boundary`] construct.
pub(crate) fn has_targeted_next(node: &PrismNode<'_>) -> bool {
    node.as_next_node().is_some() || has_targeted_jump(node, Jump::Next)
}

/// `JumpTargets.any?(node, Prism::BreakNode)` — the `break` counterpart
/// of [`has_targeted_next`]: a `break` inside a `while`/`until`/block
/// body lands its scope on the construct's break-edge
/// (`join_break_scopes` unions the break-path locals into the
/// continuation); a `for` body's `break` does NOT land — `eval_for`
/// collects no break scopes.
pub(crate) fn has_targeted_break(node: &PrismNode<'_>) -> bool {
    node.as_break_node().is_some() || has_targeted_jump(node, Jump::Break)
}

/// `JumpTargets.any?(node, Prism::RetryNode)` — whether `node` holds a
/// `retry` reaching the enclosing `begin`/`rescue`. `retry` is lexical:
/// only a REAL `begin` frame (one with `rescue`/`ensure` — the
/// `DeadPositions::clause_retries` notion) or a fresh lexical scope
/// (`def`/`class`/`module`/`class <<`) bounds it; loops, blocks and
/// lambdas pass it through. A clause holding one lands its scope on the
/// `retry` edge (`retry_edge_for`/`widen_entry_for_retry`), so it is
/// never fully dead for write purposes even when its tail exits.
pub(crate) fn has_targeted_retry(node: &PrismNode<'_>) -> bool {
    node.as_retry_node().is_some() || has_targeted_jump(node, Jump::Retry)
}

#[derive(Clone, Copy, PartialEq)]
enum Jump {
    Next,
    Break,
    Retry,
}

fn has_targeted_jump(node: &PrismNode<'_>, want: Jump) -> bool {
    use ruby_prism::Visit;
    struct Scan {
        found: bool,
        want: Jump,
    }
    impl<'pr> Visit<'pr> for Scan {
        fn visit_next_node(&mut self, _node: &ruby_prism::NextNode<'pr>) {
            self.found |= self.want == Jump::Next;
        }
        fn visit_break_node(&mut self, _node: &ruby_prism::BreakNode<'pr>) {
            self.found |= self.want == Jump::Break;
        }
        fn visit_retry_node(&mut self, _node: &ruby_prism::RetryNode<'pr>) {
            self.found |= self.want == Jump::Retry;
        }
        // Boundaries retarget the jumps below them — do not descend. A
        // `def`/`class`/`module`/`class <<` retargets every jump; a
        // `while`/`until`/`for`/block/lambda retargets `next`/`break`
        // only (`retry` passes through to the lexical `begin`); a nested
        // `begin` bounds `retry` exactly when it is a real frame — one
        // carrying `rescue` or `ensure` (`clause_retries`'s test) — and
        // is otherwise a wrapper a `retry` passes through.
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            if self.want != Jump::Retry {
                return;
            }
            ruby_prism::visit_block_node(self, node);
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            if self.want != Jump::Retry {
                return;
            }
            ruby_prism::visit_lambda_node(self, node);
        }
        fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
        fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
            if self.want != Jump::Retry {
                return;
            }
            ruby_prism::visit_while_node(self, node);
        }
        fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
            if self.want != Jump::Retry {
                return;
            }
            ruby_prism::visit_until_node(self, node);
        }
        fn visit_for_node(&mut self, node: &ruby_prism::ForNode<'pr>) {
            if self.want != Jump::Retry {
                return;
            }
            ruby_prism::visit_for_node(self, node);
        }
        fn visit_begin_node(&mut self, node: &ruby_prism::BeginNode<'pr>) {
            if self.want == Jump::Retry
                && node.rescue_clause().is_none()
                && node.ensure_clause().is_none()
            {
                ruby_prism::visit_begin_node(self, node);
            }
        }
        fn visit_class_node(&mut self, _node: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _node: &ruby_prism::ModuleNode<'pr>) {}
        fn visit_singleton_class_node(
            &mut self,
            _node: &ruby_prism::SingletonClassNode<'pr>,
        ) {
        }
    }
    match want {
        Jump::Retry => {
            if node.as_def_node().is_some()
                || node.as_class_node().is_some()
                || node.as_module_node().is_some()
                || node.as_singleton_class_node().is_some()
                || node.as_begin_node().is_some_and(|b| {
                    b.rescue_clause().is_some() || b.ensure_clause().is_some()
                })
            {
                return false;
            }
        }
        _ => {
            if is_jump_boundary(node) {
                return false;
            }
        }
    }
    let mut scan = Scan { found: false, want };
    scan.visit(node);
    scan.found
}

/// `OperandEffects.written_variables` restricted to locals, over a closure:
/// the ENCLOSING locals `closure` writes — every local write whose `depth`
/// reaches past the closures crossed to it (`depth >= nesting`, the closure
/// itself counting as one), nested blocks and lambdas included, never
/// descending a `def` / `class` / `module` / `class <<` / `defined?`
/// (`OPAQUE_NODES`). Used for the reference's `closure_scope` widening
/// (rigor-rs#493; see [`Recovered::widened`]).
fn closure_written_locals(closure: &PrismNode<'_>) -> Vec<String> {
    use ruby_prism::Visit;
    struct Written {
        nesting: u32,
        names: Vec<String>,
    }
    impl Written {
        fn note(&mut self, depth: u32, name: &[u8]) {
            if depth >= self.nesting {
                let name = String::from_utf8_lossy(name).into_owned();
                if !self.names.contains(&name) {
                    self.names.push(name);
                }
            }
        }
    }
    impl<'pr> Visit<'pr> for Written {
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            self.nesting += 1;
            ruby_prism::visit_block_node(self, node);
            self.nesting -= 1;
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            self.nesting += 1;
            ruby_prism::visit_lambda_node(self, node);
            self.nesting -= 1;
        }
        fn visit_local_variable_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableWriteNode<'pr>,
        ) {
            self.note(node.depth(), node.name().as_slice());
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        fn visit_local_variable_operator_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>,
        ) {
            self.note(node.depth(), node.name().as_slice());
            ruby_prism::visit_local_variable_operator_write_node(self, node);
        }
        fn visit_local_variable_or_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableOrWriteNode<'pr>,
        ) {
            self.note(node.depth(), node.name().as_slice());
            ruby_prism::visit_local_variable_or_write_node(self, node);
        }
        fn visit_local_variable_and_write_node(
            &mut self,
            node: &ruby_prism::LocalVariableAndWriteNode<'pr>,
        ) {
            self.note(node.depth(), node.name().as_slice());
            ruby_prism::visit_local_variable_and_write_node(self, node);
        }
        fn visit_local_variable_target_node(
            &mut self,
            node: &ruby_prism::LocalVariableTargetNode<'pr>,
        ) {
            self.note(node.depth(), node.name().as_slice());
        }
        fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
        fn visit_class_node(&mut self, _node: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _node: &ruby_prism::ModuleNode<'pr>) {}
        fn visit_singleton_class_node(
            &mut self,
            _node: &ruby_prism::SingletonClassNode<'pr>,
        ) {
        }
        fn visit_defined_node(&mut self, _node: &ruby_prism::DefinedNode<'pr>) {}
    }
    let mut w = Written { nesting: 0, names: Vec::new() };
    w.visit(closure);
    w.names
}
