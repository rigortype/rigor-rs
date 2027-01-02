//! `Builder::lower_calls` holds the call-shaped arms of `Builder::lower_node`:
//! the compound index and attribute writes, and `CallNode`.

use crate::ruby_prism::Node as PrismNode;

use super::operand_effects;
use super::{
    block_param_names, collect_recoverable_children, constant_list_names, constant_string, span_of,
    Builder, Compound, HandOff, HandOffArg, HandOffKind, Node, NodeId, Span, StatementsKind,
    UNMATCHED,
};

/// The array-literal operand of a splat (`SplatArity.tuple_operand`): the
/// expression itself, or the single statement inside one `ParenthesesNode`.
/// Double parentheses and any other operand decline.
fn tuple_array_operand<'pr>(splat: &ruby_prism::SplatNode<'pr>) -> Option<PrismNode<'pr>> {
    let mut node = splat.expression()?;
    if let Some(parens) = node.as_parentheses_node() {
        let body = parens.body()?;
        let statements = body.as_statements_node()?;
        let mut only = statements.body().iter();
        let inner = only.next()?;
        if only.next().is_some() {
            return None;
        }
        node = inner;
    }
    node.as_array_node().map(|_| node)
}

impl<'src> Builder<'src> {
    /// [`Self::lower_node`]'s call-shaped arms: the compound index writes
    /// (`h[k] ||= v`), the compound attribute writes (`recv.attr ||= v`) and
    /// `CallNode` (receiver, arguments, block).
    // Not a perf hint: keeps this frame out of `lower_node`'s recursion.
    // Inlined, the release nesting limit on a 2 MiB thread roughly halves (#413).
    #[inline(never)]
    pub(super) fn lower_calls(&mut self, node: &PrismNode<'_>, span: Span) -> NodeId {
        // `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` — Prism's three compound
        // index-write nodes. A plain `h[k] = v` stays a `[]=` `Node::Call`;
        // the compound forms read the slot AND store through `[]=`, so they
        // need a dedicated shape the reference's `IndexWriteWidening`
        // (`index_write_widening.rb`) consumes — receiver, index args, value.
        // They are NOT `Node::Call`s: the reference's `eval_index_write` /
        // `eval_index_or_write` widen the receiver binding and type the node
        // without dispatching `call.*` rules on the synthesized `[]` / `[]=`
        // (`c[0] ||= 1` is silent for a `class C; end` receiver — probed at
        // `e59b7b89`); a `Call` here would fire `call.undefined-method` /
        // `call.wrong-arity` the reference never emits.
        let index_write = node
            .as_index_or_write_node()
            .map(|w| (Compound::Or, w.receiver(), w.arguments(), w.value()))
            .or_else(|| {
                node.as_index_and_write_node()
                    .map(|w| (Compound::And, w.receiver(), w.arguments(), w.value()))
            })
            .or_else(|| {
                node.as_index_operator_write_node().map(|w| {
                    (
                        Compound::Op(
                            constant_string(w.binary_operator().as_slice()),
                        ),
                        w.receiver(),
                        w.arguments(),
                        w.value(),
                    )
                })
            });
        if let Some((compound, receiver, arguments, value)) = index_write {
            // The receiver and the index arguments are TYPED operands —
            // `eval_index_or_write` reads `scope.type_of(node.receiver)` and
            // `index_write_arg_types` types the indices; only the RHS value is
            // `sub_eval`'d (`statement_evaluator.rb:754-789`, rigor-rs#343).
            // `type_of` is the dead half of the operand gate: no
            // `OperandEffects.any?` can re-enter it, so a compound attribute
            // write buried in `h[h.default ||= (y = 1)] ||= 0` stays
            // `evaluated: false` (rigor-rs#361).
            self.dead_operand += 1;
            let receiver = receiver.as_ref().map(|r| self.lower_node(r));
            let indices = arguments
                .map(|a| self.lower_body(&a.arguments()))
                .unwrap_or_default();
            self.dead_operand -= 1;
            let value = self.lower_node(&value);
            // `operand`: the write lowered where it EVALUATES inline —
            // straight-line code or a scope-transparent recovery position
            // (the collector only `push`es it there now — see
            // `index_write_transparent` in `recovery.rs`). A joined position
            // leaves the flag off: the reference's scope join erases the
            // `h[k] -> stored` narrowing an `||=` would otherwise record
            // (rigor-rs#325), so the flow machinery treats the write as a
            // plain conditional `[]=` mutation.
            let operand = self.recovery_joined == 0
                && self.recovery_blocked == 0
                && self.recovery_iterative == 0
                && self.recovery_next_sink == 0
                && self.recovery_suppressed == 0;
            return self.push(Node::IndexWrite {
                receiver,
                indices,
                value,
                compound,
                operand,
                span,
            });
        }

        // `recv.attr ||= v` / `recv.attr &&= v` / `recv.attr op= v` — Prism's
        // compound ATTRIBUTE-write nodes. Like `Node::IndexWrite` above, this
        // is deliberately NOT a `Node::Call`: the reference dispatches them to
        // `eval_attribute_compound_write` (`statement_evaluator.rb`), which
        // types the node via `call_or_write_type_for` and applies
        // `widen_attribute_write(receiver, node.write_name, s)` — a synthesized
        // `attr`/`attr=` `call.*` dispatch would mint diagnostics the oracle
        // never emits (rigor-rs#343).
        let attr_write = node
            .as_call_or_write_node()
            .map(|w| {
                (
                    Compound::Or,
                    w.receiver(),
                    w.value(),
                    w.read_name(),
                    w.write_name(),
                    w.is_safe_navigation(),
                )
            })
            .or_else(|| {
                node.as_call_and_write_node().map(|w| {
                    (
                        Compound::And,
                        w.receiver(),
                        w.value(),
                        w.read_name(),
                        w.write_name(),
                        w.is_safe_navigation(),
                    )
                })
            })
            .or_else(|| {
                node.as_call_operator_write_node().map(|w| {
                    (
                        Compound::Op(constant_string(w.binary_operator().as_slice())),
                        w.receiver(),
                        w.value(),
                        w.read_name(),
                        w.write_name(),
                        w.is_safe_navigation(),
                    )
                })
            });
        if let Some((compound, receiver, value, read_name, write_name, safe_nav)) = attr_write {
            // `evaluated`: whether the occurrence sits where
            // `eval_attribute_compound_write` can run — NOT under a
            // never-evaluated position (`dead_operand`: an
            // `OperandEffects`-free operand element, a `return` operand's
            // `jump_value_type`, an `in` pattern, another write's
            // receiver/indices/value), a `defined?`/`super`/`yield`
            // suppression carrier (`suppressed`), or a literal
            // block/lambda body (`closure_depth`: `evaluate_invocation`'s
            // `OperandEffects.any?` writeback check excludes them too —
            // `x.each { h.default ||= 0 }` keeps `h`'s indexed
            // narrowings). Under a TYPED operand (`typed_depth`,
            // rigor-rs#343) the reference's `thread_operand` gates the
            // write on `OperandEffects.any?(subtree)` — an outliving
            // effect inside (a local/ivar/gvar write, a compound index
            // write, a targeted `next`/`break`, a shape-mutator call on
            // an outliving receiver) keeps it EVALUATED so the widening
            // still lands: `puts(h.default ||= (y = 1))` is silent on
            // the oracle while `puts(h.default ||= 0)` keeps the `(h, k)`
            // narrowing (rigor-rs#361). Joined/iterated/`for` positions
            // still EVALUATE (measured: a joining `if` arm, a `while`
            // predicate or body, an `ensure` body all land the writer's
            // widening) — a `Recovered::blocked` position does not:
            // `Narrowing.case_when_scopes` shape-narrows `when`/`in`
            // conditions without `sub_eval` (so
            // `eval_attribute_compound_write` never runs there), and a
            // terminated arm's scope is discarded before the join —
            // `when (h.default ||= 0)`, `if c; h.default ||= 0; return;
            // end`, `rescue; h.default ||= 0; raise; end` all keep the
            // receiver's indexed narrowings on the oracle (rigor-rs#362).
            // The iterated-body content-writeback scan covers `[]=`/
            // mutator `CallNode`s only — never this node — so `blocked`
            // excludes unconditionally.
            let evaluated = self.dead_operand == 0
                && self.closure_depth == 0
                && self.recovery_suppressed == 0
                && self.recovery_blocked == 0
                && (self.typed_depth == 0
                    || operand_effects::any(node));
            // `closure_evaluated` — `evaluated` minus the `closure_depth`
            // clause: whether the INNERMOST deferred body (a literal
            // block/lambda — `typed_depth` restarts at its boundary) runs
            // this write in its own scope. The block-scope
            // `widen_attribute_write` still drops the receiver's indexed
            // narrowings for the reads that follow it in the body
            // (rigor-rs#366) even though the effect never lands on the
            // enclosing scope. A blocked position stays blocked inside
            // the block's own scope too — `each { case c; when (h.default
            // ||= 0); end; h[:a].m }` keeps the record in-body on the
            // oracle (rigor-rs#401).
            let closure_evaluated = self.dead_operand == 0
                && self.recovery_suppressed == 0
                && self.recovery_blocked == 0
                && (self.typed_depth == 0
                    || operand_effects::any(node));
            // The receiver and RHS are `type_of` operands of the write —
            // `call_or_write_type_for` types them; a compound attribute write
            // nested inside never evaluates (`h.default ||= (h.x ||= 1)`
            // widens `h` once, through the outer `default=`).
            self.dead_operand += 1;
            let receiver = receiver.as_ref().map(|r| self.lower_node(r));
            let value = self.lower_node(&value);
            self.dead_operand -= 1;
            return self.push(Node::AttrWrite {
                receiver,
                read_name: constant_string(read_name.as_slice()),
                write_name: constant_string(write_name.as_slice()),
                compound,
                safe_nav,
                evaluated,
                closure_evaluated,
                value,
                span,
            });
        }

        if let Some(call) = node.as_call_node() {
            // The receiver, the positional arguments and the `&expr`
            // block-pass are OPERAND positions — `OperandWalk.thread_operand`
            // gates each on `OperandEffects.any?` (`lower_typed_operand`):
            // an element carrying an outliving effect keeps evaluating, so a
            // compound attribute write inside it still lands its widening —
            // `puts(h.default ||= (y = 1))` is silent on the oracle; an
            // element without one is `type_of`'d whole — `puts(h.default ||=
            // 0)` keeps the `(h, k)` narrowing (rigor-rs#343, #361).
            self.typed_depth += 1;
            let receiver = call.receiver().map(|r| self.lower_typed_operand(&r));
            let method = constant_string(call.name().as_slice());
            // Lower positional arguments in source order (ADR-0023: argument
            // contracts + arg-dependent folding). Splat/keyword/forwarding args
            // lower like any other node — a downstream rule that needs to
            // distinguish them reads `args_plain_positional` / `args_all_plain`
            // / `first_arg_nonplain`, never the lowered children.
            let prism_args: Vec<PrismNode<'_>> = call
                .arguments()
                .map(|a| a.arguments().iter().collect())
                .unwrap_or_default();
            let mut splat_array_operands: Vec<(usize, PrismNode<'_>)> = Vec::new();
            let mut splat_correspondence = true;
            for (index, arg) in prism_args.iter().enumerate() {
                if let Some(splat) = arg.as_splat_node() {
                    match tuple_array_operand(&splat) {
                        Some(array) => splat_array_operands.push((index, array)),
                        None => splat_correspondence = false,
                    }
                } else if arg.as_keyword_hash_node().is_some()
                    || arg.as_block_argument_node().is_some()
                    || arg.as_forwarding_arguments_node().is_some()
                {
                    splat_correspondence = false;
                }
            }
            let args: Vec<NodeId> = prism_args
                .iter()
                .map(|arg| self.lower_typed_operand(arg))
                .collect();
            // Splat operands that are array literals (or one parenthesised
            // single-statement array literal) are exposed for typing by
            // overload selection (`SplatArity.tuple_expansion`). The argument
            // keeps its recovered carrier; the operand array literal reuses
            // the recovered element nodes (or lowers a subtree that recovered
            // none), and declines when recovery flattened an element so the
            // carrier's scope marks stay exact.
            let mut splat_operands: Vec<(usize, NodeId)> = Vec::new();
            if splat_correspondence && !splat_array_operands.is_empty() {
                for (index, array) in &splat_array_operands {
                    let Some(array_node) = array.as_array_node() else {
                        splat_operands.clear();
                        break;
                    };
                    let Some(operand) =
                        self.splat_operand_array_literal(args[*index], &array_node)
                    else {
                        splat_operands.clear();
                        break;
                    };
                    splat_operands.push((*index, operand));
                }
            }
            self.typed_depth -= 1;
            // Whether the FIRST positional argument is a non-plain shape
            // (splat / bare keyword-hash / forwarded args) — recorded here
            // because the lowered subtree does not preserve the distinction
            // (a `KeywordHashNode` and a braced `HashNode` both become
            // `Node::HashLit`). `call.raise-non-exception` bails on it, mirroring
            // the reference's `first_positional_raise_operand`.
            let first_arg_nonplain = call
                .arguments()
                .and_then(|a| a.arguments().iter().next().map(|first| {
                    first.as_splat_node().is_some()
                        || first.as_keyword_hash_node().is_some()
                        || first.as_forwarding_arguments_node().is_some()
                }))
                .unwrap_or(false);
            // The reference's `plain_positional_call?` (`check_rules.rb:1680`):
            // EVERY argument in `call.arguments()` is `simple_positional?` —
            // no splat, no bare keyword-hash, no block-argument, no forwarded
            // `...`. The check is over `arguments()` ONLY: a `&blk` block-pass
            // rides Prism's `block()` and never enters `arguments()`, so it
            // does not disqualify here (the oracle arity-checks `first(1, 2, &)`);
            // an ordinary trailing block (a `BlockNode`) does not either.
            let args_plain_positional = call
                .arguments()
                .map(|a| {
                    a.arguments().iter().all(|x| {
                        x.as_splat_node().is_none()
                            && x.as_keyword_hash_node().is_none()
                            && x.as_block_argument_node().is_none()
                            && x.as_forwarding_arguments_node().is_none()
                    })
                })
                .unwrap_or(true);
            // `args_all_plain` adds the `&blk` block-pass decline
            // `call.argument-type-mismatch` wants on top of the
            // plain-positional argument test.
            let block_is_pass = call
                .block()
                .map(|b| b.as_block_argument_node().is_some())
                .unwrap_or(false);
            let args_all_plain = args_plain_positional && !block_is_pass;
            // At least one argument that is neither splat nor forwarded `...`
            // definitely contributes a syntactic positional. A bare keyword
            // hash counts here: for a zero-arity core-call overload the
            // reference treats its presence like a positional argument even
            // though `plain_positional_call?` separately declines it.
            let args_have_definite_positional = call.arguments().is_some_and(|a| {
                a.arguments().iter().any(|x| {
                    x.as_splat_node().is_none() && x.as_forwarding_arguments_node().is_none()
                })
            });
            // `attribute_write_value`'s `rhs.is_a?(Prism::SplatNode)` guard
            // (expression_typer.rb:2026): a direct splat last argument keeps
            // the dispatch result instead of typing the RHS (a defensive
            // mirror — an assignment RHS `*a` parses inside an implicit
            // `ArrayNode`; rigor-rs#1128).
            let last_arg_splat = call
                .arguments()
                .and_then(|a| a.arguments().iter().last())
                .is_some_and(|last| last.as_splat_node().is_some());
            // Plain positionals then one bare keyword hash of static-keyed
            // pairs — `static_hash_shape_for` / `static_hash_key`
            // (`expression_typer.rb`) type it a `HashShape` (rigor-rs#979).
            let args_static_kwhash_tail = call.arguments().is_some_and(|a| {
                let list: Vec<_> = a.arguments().iter().collect();
                let Some((last, init)) = list.split_last() else {
                    return false;
                };
                let plain = |x: &ruby_prism::Node<'_>| {
                    x.as_splat_node().is_none()
                        && x.as_keyword_hash_node().is_none()
                        && x.as_block_argument_node().is_none()
                        && x.as_forwarding_arguments_node().is_none()
                };
                init.iter().all(plain)
                    && last.as_keyword_hash_node().is_some_and(|h| {
                        h.elements().iter().all(|e| {
                            e.as_assoc_node().is_some_and(|assoc| {
                                let k = assoc.key();
                                k.as_symbol_node().is_some_and(|s| s.value_loc().is_some())
                                    || k.as_string_node().is_some()
                                    || k.as_integer_node().is_some()
                                    || k.as_float_node().is_some()
                                    || k.as_true_node().is_some()
                                    || k.as_false_node().is_some()
                                    || k.as_nil_node().is_some()
                            })
                        })
                    })
            });
            let arg_nodes: Vec<ruby_prism::Node<'_>> = call
                .arguments()
                .map(|a| a.arguments().iter().collect())
                .unwrap_or_default();
            let literal_empty_double_splat = |arg: &ruby_prism::Node<'_>| -> bool {
                arg.as_keyword_hash_node().is_some_and(|h| {
                    let elements: Vec<_> = h.elements().iter().collect();
                    !elements.is_empty()
                        && elements.iter().all(|e| {
                            e.as_assoc_splat_node().is_some_and(|splat| {
                                splat.value().is_some_and(|v| {
                                    v.as_hash_node().is_some_and(|hash| {
                                        hash.elements().is_empty()
                                    })
                                })
                            })
                        })
                })
            };
            let args_literal_empty_double_splat_tail = arg_nodes
                .last()
                .is_some_and(literal_empty_double_splat);
            let args_unknown_correspondence = arg_nodes.iter().enumerate().any(|(i, arg)| {
                if arg.as_splat_node().is_some()
                    || arg.as_forwarding_arguments_node().is_some()
                {
                    return true;
                }
                if i + 1 == arg_nodes.len() {
                    if let Some(hash) = arg.as_keyword_hash_node() {
                        let has_splat = hash
                            .elements()
                            .iter()
                            .any(|e| e.as_assoc_splat_node().is_some());
                        return has_splat && !literal_empty_double_splat(arg);
                    }
                }
                false
            });
            // Lower an attached block so calls/reads inside it reach the walk.
            //   * a BlockNode (`{ … }` / `do…end`) — lower its body statements.
            //   * a `&expr` block-pass (BlockArgumentNode) — lower the passed
            //     EXPRESSION. A `foo(&blk)` genuinely passes a block, and its `blk`
            //     read MUST surface in the arena: `flow.dead-assignment` gathers
            //     reads by arena span-scan, so an unlowered `&action` would leave
            //     `while action = q.pop; f(&action); end` with no read of `action`
            //     and FALSELY flag the write. `&` alone (argument forwarding) has
            //     no expression and lowers to nothing.
            let mut block_param_defaults = Vec::new();
            let block_body = match call.block() {
                None => Vec::new(),
                Some(b) => {
                    if let Some(bn) = b.as_block_node() {
                        // An iterated body — `evaluate_invocation` /
                        // `content_writeback_block_captures` land every
                        // wrapped index write's `[]=` widening
                        // (rigor-rs#312). It is also a DEFERRED scope for a
                        // compound ATTRIBUTE write: `OperandEffects.any?`
                        // does not list `Call*WriteNode`s, so
                        // `x.each { h.default ||= 0 }` keeps `h`'s indexed
                        // narrowings on the OUTER scope (rigor-rs#343) —
                        // the block's own scope still drops them via
                        // `AttrWrite::closure_evaluated` (rigor-rs#366).
                        // And it is NOT an
                        // operand position — `call_operand_scope` threads
                        // receiver/args/`&expr` only — so the operand gate
                        // is cleared while its body lowers.
                        self.recovery_iterative += 1;
                        self.closure_depth += 1;
                        let operand_typed = std::mem::replace(&mut self.typed_depth, 0);
                        // A `break` inside the block targets the yielding
                        // call, not an enclosing lexical loop — its
                        // argument scope never lands on `join_break_scopes`
                        // (rigor-rs#363).
                        let lexical_loop = std::mem::replace(&mut self.lexical_loop, 0);
                        if let Some(b) = bn.body() {
                            self.iterated_body_spans.push(span_of(&b.location()));
                        }
                        if let Some(params) = bn.parameters() {
                            if let Some(bp) = params.as_block_parameters_node() {
                                block_param_defaults = self.lower_closure_param_defaults(&bp);
                            }
                        }
                        let body = self.lower_optional_body(bn.body().as_ref());
                        self.typed_depth = operand_typed;
                        self.lexical_loop = lexical_loop;
                        self.recovery_iterative -= 1;
                        self.closure_depth -= 1;
                        body
                    } else if let Some(ba) = b.as_block_argument_node() {
                        // `&expr` is an operand like any other argument.
                        self.typed_depth += 1;
                        let pass = ba
                            .expression()
                            .map(|e| vec![self.lower_typed_operand(&e)])
                            .unwrap_or_default();
                        self.typed_depth -= 1;
                        pass
                    } else {
                        Vec::new()
                    }
                }
            };
            let has_block = call.block().is_some();
            let block_span = call
                .block()
                .and_then(|b| b.as_block_node().map(|bn| span_of(&bn.location())));
            // The block's OWN local names (Prism's `BlockNode#locals`): params
            // of every form + `;`-declared block-locals + block-scoped writes,
            // never a captured outer local — the exact shadow set
            // `toplevel_rebinds` needs (rigor-rs#166). Empty when there is no
            // literal block (a `&expr` pass binds nothing).
            let block_locals = call
                .block()
                .and_then(|b| b.as_block_node())
                .map(|bn| constant_list_names(&bn.locals()))
                .unwrap_or_default();
            let block_params = call
                .block()
                .and_then(|b| b.as_block_node())
                .map(|bn| block_param_names(&bn))
                .unwrap_or_default();
            // `{ || }` / `{ |;l| }` still declare a parameters node — the
            // clause's presence, not its names, is what
            // `STOP_ITERATION_FREE_NODES`'s `block.parameters` veto reads
            // (rigor-rs#1011).
            let block_param_clause = call
                .block()
                .and_then(|b| b.as_block_node())
                .is_some_and(|bn| bn.parameters().is_some());
            // The message_loc is the method-name token; fall back to the whole
            // call span if Prism elides it (e.g. operator-ish forms).
            let message_span = call
                .message_loc()
                .map(|l| span_of(&l))
                .unwrap_or(span);
            // `UnmodelledUse.argument_floor`'s argument shape: the lowered
            // local-read candidates in source order, splat/keyword-splat
            // marked copied, and the `&expr` block-pass. Recorded only when
            // the call hands something.
            let mut hand_args: Vec<HandOffArg> = Vec::new();
            for (prism_arg, &lowered) in arg_nodes.iter().zip(args.iter()) {
                if prism_arg.as_splat_node().is_some() {
                    if let Some(read) = self.unwrap_hand_off_read(lowered) {
                        hand_args.push(HandOffArg { node: read, copied: true });
                    }
                } else if let Some(kh) = prism_arg.as_keyword_hash_node() {
                    let elements = match self.nodes.get(lowered.0 as usize) {
                        Some(Node::HashLit { elements, .. }) => elements.clone(),
                        _ => Vec::new(),
                    };
                    let mut ei = 0usize;
                    for el in kh.elements().iter() {
                        if el.as_assoc_node().is_some() {
                            if let Some(&value_id) = elements.get(ei + 1) {
                                if let Some(read) = self.unwrap_hand_off_read(value_id) {
                                    hand_args.push(HandOffArg { node: read, copied: false });
                                }
                            }
                            ei += 2;
                        } else if el.as_assoc_splat_node().is_some() {
                            if let Some(&value_id) = elements.get(ei) {
                                if let Some(read) = self.unwrap_hand_off_read(value_id) {
                                    hand_args.push(HandOffArg { node: read, copied: true });
                                }
                            }
                            ei += 1;
                        } else {
                            ei += 1;
                        }
                    }
                } else if let Some(read) = self.unwrap_hand_off_read(lowered) {
                    hand_args.push(HandOffArg { node: read, copied: false });
                }
            }
            let block_pass = call
                .block()
                .and_then(|b| b.as_block_argument_node().map(|_| block_body.first().copied()))
                .flatten();
            let call_span = span_of(&call.location());
            let id = self.push(Node::Call {
                receiver,
                method,
                args,
                block_body,
                has_block,
                block_span,
                block_locals,
                block_params,
                block_param_clause,
                block_param_defaults,
                explicit_arg_list: call.arguments().is_some(),
                message_span,
                // `x&.foo` ⇒ safe-nav; `x.foo` ⇒ plain dot. Threaded so
                // `call.possible-nil-receiver` can faithfully suppress on `&.`.
                safe_nav: call.is_safe_navigation(),
                // `o.attr = v` / `h[k] = v` ⇒ attribute write (also the
                // explicit `o.attr=(v)` and `o&.attr = v` spellings); the
                // explicit `h.[]=(k, v)` call is NOT one — the reference's
                // `attribute_write_value` keys the RHS-value typing on this
                // flag (rigor-rs#964).
                attribute_write: call.is_attribute_write(),
                last_arg_splat,
                first_arg_nonplain,
                args_plain_positional,
                args_have_definite_positional,
                args_all_plain,
                args_static_kwhash_tail,
                args_literal_empty_double_splat_tail,
                args_unknown_correspondence,
                splat_operands,
                span: call_span,
            });
            if !hand_args.is_empty() || block_pass.is_some() {
                self.hand_offs.push(HandOff {
                    node: id,
                    kind: HandOffKind::Call,
                    args: hand_args,
                    block_pass,
                    end_offset: call_span.1,
                });
            }
            return id;
        }

        UNMATCHED
    }

    /// Build the array-literal operand node of a splat argument from the
    /// recovered carrier the generic lowering produced: each element reuses
    /// the recovered node when recovery kept that exact element, or lowers
    /// normally when the element subtree recovered nothing. An element whose
    /// subtree recovery flattened (a control wrapper around a write) declines
    /// the operand, leaving the splat unexpanded.
    fn splat_operand_array_literal(
        &mut self,
        arg: NodeId,
        array: &ruby_prism::ArrayNode<'_>,
    ) -> Option<NodeId> {
        let recovered: Vec<NodeId> = match self.nodes.get(arg.0 as usize) {
            Some(Node::Statements {
                kind: StatementsKind::Recovered,
                body,
                ..
            }) => body.clone(),
            Some(Node::Other { .. }) => Vec::new(),
            _ => return None,
        };
        let mut matched = 0usize;
        let mut elements = Vec::with_capacity(array.elements().len());
        for element in array.elements().iter() {
            let span = span_of(&element.location());
            if let Some(&id) = recovered.iter().find(|&&id| {
                self.nodes
                    .get(id.0 as usize)
                    .is_some_and(|node| node.span() == span)
            }) {
                matched += 1;
                elements.push(id);
                continue;
            }
            if !collect_recoverable_children(&element, self.recovery_marks()).is_empty() {
                return None;
            }
            elements.push(self.lower_node(&element));
        }
        if matched != recovered.len() {
            return None;
        }
        Some(self.push(Node::ArrayLit {
            elements,
            span: span_of(&array.location()),
        }))
    }
}
