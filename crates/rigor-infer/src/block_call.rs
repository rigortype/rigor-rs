//! Block calls: typing a call that carries a literal block
//! ([`Typer::type_block_call`] / [`Typer::block_call_result`]) — the
//! exactly-once (`tap` / `then` / `yield_self`) and never-completes (`bot`)
//! analyses, `break` arm types, the block's `self` and entry env, and
//! block-parameter splat tables.

use std::collections::HashSet;
use std::rc::Rc;

use rigor_index::RbsConstantShape;
use rigor_parse::object_effects_tables::EXACTLY_ONCE_IMMEDIATE;
use rigor_parse::{BlockParamKind, JumpKind, LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Interner, Scalar, Type, TypeId};

use crate::reach_index::FoldWrite;
use crate::{shape_key_to_scalar, DefKind, TypeEnv, Typer};

/// rigor-rs#140 (upstream rigor#1105): the `(owner, method)` catalogue of
/// callees that invoke a literal block EXACTLY ONCE, immediately, and before
/// returning — `Kernel#tap` / `#then` / `#yield_self`. Keyed by owner in the
/// reference (`BlockCallTiming::EXACTLY_ONCE_IMMEDIATE`, generated as
/// `EXACTLY_ONCE_IMMEDIATE`); here the Kernel row is the cheap pre-gate and
/// [`Typer::exactly_once_kernel_receiver`] proves the resolved declaration is
/// Kernel's.
fn exactly_once_block_calls() -> &'static [&'static str] {
    EXACTLY_ONCE_IMMEDIATE
        .iter()
        .find_map(|&(owner, calls)| (owner == "Kernel").then_some(calls))
        .unwrap_or(&[])
}

/// rigor-rs#140: receiver-less (or `self.`/`Kernel.`-spelled) calls that never
/// return normally — they raise, throw, or end the process
/// (`BlockCallTiming::NON_RETURNING_CALLS`). `loop` is deliberately absent:
/// its declared `bot` notwithstanding, a `StopIteration` ends it normally.
pub(crate) const NON_RETURNING_KERNEL_CALLS: &[&str] =
    &["raise", "fail", "throw", "exit", "exit!", "abort"];

/// One union member's auto-splat arm — the `arm_of` half of the reference's
/// `BlockAutoSplat` (rigor-rs#140).
enum SplatArm {
    /// `Array[T]` or a Tuple member — fills the fixed positions with its
    /// element type; the second slot is the named `*r` rest element
    /// (`Some` only for `Array[T]`; a Tuple leaves the `Array[Dynamic[top]]`
    /// default, as in the reference's `tuple_table`).
    Elem(TypeId, Option<TypeId>),
    /// An array the table cannot decompose — a raw `Array`, an
    /// `Array[untyped]`/`Array[top]`, or a `Dynamic` over any array — every
    /// slot takes `Dynamic[top]`.
    Opaque,
    /// A `nil` member — fills every slot with `nil`, softened away whenever
    /// a firm member fills the same slot.
    Nilish,
    /// Any other member — fills every slot with `Dynamic[top]` but does not
    /// license the spread on its own.
    Unknown,
}

/// The positions a `find`-family per-element fold may stop at — the port of
/// the reference's `first_match_candidates` / `NO_MATCH` pair
/// (`expression_typer.rb:5271`).
enum FoldMatch {
    /// Every position folded falsey (all `Constant`) — the call answers `nil`.
    NoMatch,
    /// The undecided positions before the first truthy `Constant`, plus that
    /// position itself (the search ends there whatever it answers).
    At(Vec<usize>),
}

// `type_block_call` entries on THIS analysis thread — the rigor-rs#427/#731
// chain pins: a memoized driver visit per chain node must not re-type the
// receiver suffix, and even an unmemoized large-env visit types the receiver
// once per level. (Before #731 the #479 literal-concat gate and
// `type_block_call` typed it separately, so each visit DOUBLED: 2^k − 1
// events for the k-th link, 757 for an 8-link chain.)
// Thread-local because the analysis is single-threaded per file while the
// test harness runs tests in parallel on one global binary. (A plain
// comment: a doc comment on a macro item is `unused_doc_comment`, which
// CI's `-D warnings` turns fatal.)
#[cfg(test)]
thread_local! {
    static BLOCK_CALL_EVENTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Test seam for [`BLOCK_CALL_EVENTS`] — reset before driving the driver
/// pattern over an AST.
#[cfg(test)]
pub(crate) fn reset_block_call_events() {
    BLOCK_CALL_EVENTS.with(|c| c.set(0));
}

/// Test seam for [`BLOCK_CALL_EVENTS`].
#[cfg(test)]
pub(crate) fn block_call_events() -> u64 {
    BLOCK_CALL_EVENTS.with(std::cell::Cell::get)
}

/// A block-level jump the [`Typer::block_level_jumps`] scan collected: its
/// span, its control-flow kind, and the lowered VALUE expressions of a valued
/// `break e` / `next e` (empty for the argument-less forms).
struct BlockJump {
    span: rigor_parse::Span,
    kind: JumpKind,
    values: Vec<NodeId>,
}

impl<'i> Typer<'i> {
    /// Type a method call that carries a BLOCK (`recv.method { ... }`), modeling
    /// the block-form return like the reference's block-overload selection
    /// (`OverloadSelector` with `block_required: true`, `rbs_dispatch.rb`):
    /// resolve the receiver's concrete class, look up the method's
    /// block-overload return via [`rigor_index::method_return_with_block`], and
    /// intern it as a `Nominal` so a chained call on the result is checkable.
    ///
    /// Declines to `Dynamic[top]` (silent — zero-FP) whenever the receiver isn't
    /// a concrete modeled class, the block form isn't modeled for the method, or
    /// the returned class isn't registered. We never fall back to the no-block
    /// return for a block call (that was the FP the placeholder guarded against).
    // The `explicit_arg_list`/`block_params`/`safe_nav` additions took this
    // past clippy's limit; all are call-site descriptors, so bundling them
    // would be ceremony for a single caller (matches
    // `exactly_once_block_call`'s allow above).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn type_block_call(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        recv_ty: TypeId,
        method: &str,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        block_locals: &[String],
        block_params: &[(String, BlockParamKind)],
        explicit_arg_list: bool,
        plain_arg_count: Option<usize>,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        safe_nav: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        #[cfg(test)]
        {
            BLOCK_CALL_EVENTS.with(|c| c.set(c.get() + 1));
        }
        // A block-bearing `X.new(...) { ... }` still constructs an `X` instance
        // (e.g. `Array.new(n) { |i| … } : Array`, `Hash.new { … } : Hash`), so it
        // types via the SHARED `.new` path — not the block-overload return below.
        if method == "new" {
            // The block form carries no positional-arg view here; the curated
            // constant-constructor lifts key on pinned positionals, so pass
            // none (a block-bearing `Pathname.new("x") { }` keeps its mint —
            // the lift shapes do not occur with blocks in practice). The
            // reference's `SetFolding.fold_new` declines any block-bearing
            // `Set.new`, so `has_block` suppresses that lift and keeps the
            // plain `Nominal[Set]` mint.
            if let Some(ty) = self.type_dot_new(ast, receiver, &[], env, interner, true) {
                return ty;
            }
        }
        if safe_nav {
            // `recv&.m { … }` — `safe_navigation_call_type`
            // (`expression_typer.rb:1673`): a LITERAL `nil&.m` is the
            // statically-skipped call and folds to nil without dispatching —
            // `nil&.tap { break "s" }` is `nil`, not `"s"`. An INFERRED
            // exactly-nil receiver deliberately does NOT fold (#540/#541 —
            // the nil traces to a wrong uplink), so its `Bot` non-nil
            // fragment keeps the plain pipeline on the unaltered receiver —
            // `c = nil; c&.tap { break "s" }` answers `"s"` in the reference,
            // and the probe that pins it is `x.frobnicate_zzz` firing
            // `for "s"`. Everything else dispatches on the nil-stripped
            // receiver and unions the skipped-call nil back in.
            // `(nil)` unwraps to `NilLit` but is NOT a `NilNode` in the
            // reference's syntax-level reading — `(nil)&.tap` follows the
            // inferred-nil path, not the literal fold (rigor-rs#140).
            if matches!(ast.get(receiver), Node::NilLit { .. })
                && !ast.paren_unwrapped(receiver)
            {
                return interner.intern(Type::Constant(Scalar::Nil));
            }
            let non_nil = self.narrow_non_nil(recv_ty, interner);
            if !matches!(interner.get(non_nil), Type::Bottom | Type::Dynamic(_))
                && non_nil != recv_ty
            {
                let inner = self.block_call_result(
                    ast,
                    receiver,
                    method,
                    block_body,
                    block_span,
                    block_locals,
                    block_params,
                    explicit_arg_list,
                    plain_arg_count,
                    arg_classes,
                    arg_shapes,
                    non_nil,
                    env,
                    interner,
                );
                let nil_ty = interner.intern(Type::Constant(Scalar::Nil));
                return rigor_types::Algebra::join(interner, inner, nil_ty);
            }
        }
        self.block_call_result(
            ast,
            receiver,
            method,
            block_body,
            block_span,
            block_locals,
            block_params,
            explicit_arg_list,
            plain_arg_count,
            arg_classes,
            arg_shapes,
            recv_ty,
            env,
            interner,
        )
    }

    /// rigor-rs#863 — the block-bearing twin of [`Self::union_element_read`].
    /// A literal block does not defeat a union element read: `first { }` /
    /// `last { }` / `at(i) { }` / `min { }` ignore the block (no block overload
    /// in RBS), `fetch(k) { ... }` takes the block overload `-> Elem | T` and
    /// joins the block's tail type, and `sample(random:) { }` keeps its
    /// optional keyword call. A block-pass (`&blk`) or a block with a
    /// block-level jump declines to the pre-existing block cascade.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn union_block_element_read(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        recv_ty: TypeId,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        block_params: &[(String, BlockParamKind)],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !matches!(interner.get(recv_ty), Type::Union(_)) {
            return None;
        }
        let span = block_span?;
        let (pos_args, kw_tail) = if args_plain_positional && !args_static_kwhash_tail {
            (args, false)
        } else if args_static_kwhash_tail {
            (&args[..args.len().saturating_sub(1)], true)
        } else {
            return None;
        };
        if kw_tail && method != "sample" {
            return None;
        }
        // ShapeDispatch declines a block-bearing call (ADR-78 WD1), so the
        // member keeps its erased `dispatch_one` answer: `first { }` reads the
        // full element envelope, not each Tuple's first slot.
        let base =
            self.union_element_read(ast, method, pos_args, recv_ty, false, env, interner)?;
        if method != "fetch" || pos_args.len() != 1 {
            return Some(base);
        }
        if !self.block_level_jumps(ast, span).is_empty() {
            return None;
        }
        let tail_offset = block_body
            .last()
            .map(|&t| ast.get(t).span().0)
            .unwrap_or(0);
        let benv = self.block_entry_env(
            ast,
            block_body,
            tail_offset,
            block_params,
            recv_ty,
            env,
            interner,
        );
        let tail = match block_body.last() {
            Some(&tail) => self.stmt_value_type(ast, tail, &benv, interner),
            None => interner.intern(Type::Constant(Scalar::Nil)),
        };
        Some(self.union_members(vec![base, tail], interner))
    }

    /// The block-overload dispatch shared by the plain and `&.` paths of
    /// [`Self::type_block_call`]: the receiver class's `block_required` RBS
    /// return plus the rigor-rs#140 exactly-once/break-arm adjustment, then
    /// the reference's `call_break_arm_types` union for any other block call
    /// whose literal block carries a block-level `break` (`y = [1].each {
    /// |x| break "a" }` is `"a" | Array`, so `y.class` is plain `Class`).
    #[allow(clippy::too_many_arguments)]
    fn block_call_result(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        block_locals: &[String],
        block_params: &[(String, BlockParamKind)],
        explicit_arg_list: bool,
        plain_arg_count: Option<usize>,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let result = self.block_call_result_inner(
            ast,
            receiver,
            method,
            block_body,
            block_span,
            block_locals,
            block_params,
            explicit_arg_list,
            plain_arg_count,
            arg_classes,
            arg_shapes,
            recv_ty,
            env,
            interner,
        );
        let Some(span) = block_span else { return result };
        let arms = self.block_level_live_break_arms(
            ast,
            span,
            block_body,
            block_params,
            recv_ty,
            env,
            interner,
        );
        if arms.is_empty() {
            return result;
        }
        // rigor-rs#1395: a `break` of a local whose every write is a truthy
        // literal, but which a nested write keeps out of the flat overlay, is
        // certainly truthy on the reference (`"a" | Array`). Joining that arm
        // as `Dynamic` makes `x ? 1 : nil` keep the nil arm and fires
        // `call.possible-nil-receiver`. A truthy marker elides the condition
        // without pinning a class the overlay cannot see. A literal `break`
        // (the coverage-loss rows) is not this marker and stays a union.
        let stale_truthy = arms.iter().any(|&arm| {
            matches!(
                interner.get(arm),
                Type::Refined { base, refinement }
                    if *refinement == rigor_types::RefinementId::STATIC_TRUTHY
                        && matches!(interner.get(*base), Type::Dynamic(_))
            )
        });
        if stale_truthy {
            let base = interner.untyped();
            return interner.intern(Type::Refined {
                base,
                refinement: rigor_types::RefinementId::STATIC_TRUTHY,
            });
        }
        // A block call whose ordinary result is already `Dynamic` (an
        // unmodelled block-overload selection, e.g. #1389's
        // `only_nonblk(1) { break "z" }`) stays Dynamic: unioning the arm into
        // the top facet would change the downstream ternary/condition
        // answer that master's `Dynamic` already carries.
        if matches!(interner.get(result), Type::Dynamic(_) | Type::Top) {
            return result;
        }
        // A truthy-marker result (e.g. #1384's `RBS_TRUTHY` over a nominal)
        // stays as-is when every break arm is also truthy: the reference's
        // union is all-truthy, and the port's condition truthiness only reads
        // the marker, not a union of truthy members.
        if matches!(
            interner.get(result),
            Type::Refined { refinement, .. }
                if *refinement == rigor_types::RefinementId::RBS_TRUTHY
                    || *refinement == rigor_types::RefinementId::STATIC_TRUTHY
        ) && arms.iter().all(|&arm| {
            match interner.get(arm) {
                Type::Constant(s) => !matches!(s, Scalar::Nil | Scalar::Bool(false)),
                Type::Nominal { .. } | Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => true,
                _ => false,
            }
        }) {
            return result;
        }
        let joined = arms.iter().fold(result, |acc, &arm| {
            rigor_types::Algebra::join(interner, acc, arm)
        });
        // rigor-rs#1395 comment B row 2: `break v.size if v` joins
        // `Array | non-negative-int`. Every integer is truthy in Ruby, so the
        // reference elides `x ? 1 : nil`. The port's `predicate_polarity`
        // does not, and a general all-truthy-union elision would also make
        // the string-literal `break 'a'` coverage-loss row fire. Mark only an
        // all-integer break join.
        if self.break_arms_are_truthy_integers(&arms, interner)
            && self.carrier_is_certainly_truthy(result, interner)
        {
            return interner.intern(Type::Refined {
                base: joined,
                refinement: rigor_types::RefinementId::STATIC_TRUTHY,
            });
        }
        joined
    }

    /// Every break arm is an integer carrier (`Integer`, an integer range, or
    /// an integer constant, including `0`). Strings and nil are not.
    fn break_arms_are_truthy_integers(&self, arms: &[TypeId], interner: &Interner) -> bool {
        !arms.is_empty()
            && arms.iter().all(|&arm| self.truthy_integer_carrier(arm, interner))
    }

    fn truthy_integer_carrier(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::IntegerRange { .. } => true,
            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) => true,
            Type::Nominal { class, .. } => {
                self.index.class_name_for_id(*class) == Some("Integer")
            }
            Type::Refined { base, .. } => self.truthy_integer_carrier(*base, interner),
            _ => false,
        }
    }

    fn carrier_is_certainly_truthy(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Nominal { class, .. } => {
                let name = self.index.class_name_for_id(*class);
                !matches!(name, Some("NilClass" | "FalseClass"))
            }
            Type::Tuple(_) | Type::HashShape(_, _) | Type::Singleton(_) => true,
            Type::Constant(s) => !matches!(s, Scalar::Nil | Scalar::Bool(false)),
            Type::IntegerRange { .. } | Type::FloatRange(_) => true,
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn block_call_result_inner(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        block_locals: &[String],
        block_params: &[(String, BlockParamKind)],
        explicit_arg_list: bool,
        plain_arg_count: Option<usize>,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        // rigor-rs#1353: the reference's `meta_class` runs for block calls too
        // (the precise tiers precede block-overload RBS selection), so
        // `1.class { }.zork` witnesses `singleton(Integer)`.
        if method == "class" {
            let site = ast.get(receiver).span();
            let recv_class = match interner.get(recv_ty) {
                Type::Nominal { class, .. } => self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .map(str::to_string),
                Type::Constant(scalar) => Some(crate::folding::scalar_class(scalar).to_string()),
                Type::Singleton(class) => self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .map(str::to_string),
                _ => None,
            };
            if recv_class
                .as_deref()
                .is_some_and(|rc| self.refined_class_object_method(ast, site, rc, method, false))
            {
                return interner.untyped();
            }
            if let Some(ty) = self.meta_class_call_type(ast, receiver, recv_ty, env, interner) {
                return ty;
            }
        }
        // rigor-rs#293 — `block_call_fallback` (`no_match_fallback.rb`,
        // upstream #2429): a block call that NO overload of the method admits
        // by positional count (the collapsed envelope `call.wrong-arity`
        // reads, so neither the block overloads nor the block-ignored retry
        // can match) answers by arity among the block overloads, finds none,
        // and types `Dynamic[top]`. `[1, 2].map(2) { |x| x }.frob` is silent
        // on the reference; the RBS block return below would witness `frob`
        // on `Array`. Only a plain positional list is counted — a splat may
        // expand to an admitted count, and a keyword hash may be taken as
        // keywords.
        if let Some(given) = plain_arg_count {
            if let Some(class_name) = self.index.class_name_of(interner, recv_ty) {
                if let Some((min, max)) = self.index.method_arity(class_name, method) {
                    if given < min || max.is_some_and(|m| given > m) {
                        return interner.untyped();
                    }
                }
            }
        }
        // rigor-rs#194 — the reference's `try_per_element_block_fold`
        // (`expression_typer.rb:4506`) answers BEFORE the dispatcher's RBS
        // projection for `PER_ELEMENT_TUPLE_METHODS` on a finite Tuple
        // receiver.
        if let Some(folded) = self.per_element_block_fold(
            ast,
            method,
            block_body,
            block_span,
            block_locals,
            block_params,
            explicit_arg_list,
            recv_ty,
            env,
            interner,
        ) {
            return folded;
        }
        // A class/module object receiver. A project-sig class's own singleton
        // block overloads answer first (`W.with_block { … }`, rigor-rs#1381;
        // merged overloads #1368; block-level `break` declines #1388/#1386);
        // an inherited base-instance block method (`Kernel#tap` -> `self`,
        // `then`/`yield_self`) then resolves through the base overload tables
        // with the class object as `self`. One resolution of the receiver
        // class, one fallback chain: the singleton answer is used when it has
        // one, otherwise the base answer (or Dynamic) is returned.
        if let Type::Singleton(class_id) = interner.get(recv_ty).clone() {
            let Some(name) = self
                .index
                .class_name_for_id(class_id)
                .or_else(|| self.source.class_name_for_id(class_id))
            else {
                return interner.untyped();
            };
            let project_sig = self.index.is_qualified_project_sig_class(name)
                || self.index.is_project_sig_class(name);
            let empty: [&str; 0] = [];
            let arg_classes =
                arg_classes.or_else(|| (plain_arg_count == Some(0)).then_some(&empty[..]));
            let empty_shapes: [RbsConstantShape; 0] = [];
            let arg_shapes =
                arg_shapes.or_else(|| (plain_arg_count == Some(0)).then_some(&empty_shapes[..]));
            if project_sig {
                // rigor-rs#1388: a block-level `break` can leave the call
                // with an arbitrary value, so the declared singleton return
                // is not the whole answer. Decline to untyped (the same
                // #181/#929/#1027 family as instance receivers); nested
                // block/loop `break`, `next` and `return` do not count.
                if let Some(span) = block_span {
                    if self
                        .block_level_jumps(ast, span)
                        .iter()
                        .any(|j| matches!(j.kind, JumpKind::Break))
                    {
                        return interner.untyped();
                    }
                }
                // Prefer the selected overload's exact shape (keeps type
                // arguments and `self` as `singleton(C)`); unrepresentable
                // shapes (`Comparable`, intersections) fall through to the
                // #1381 truthiness twin below, both reading the same merged
                // singleton overload list.
                if let Some(selected) = self.index.select_singleton_overloads_for_call(
                    name,
                    method,
                    plain_arg_count,
                    true,
                    arg_classes,
                    arg_shapes,
                ) {
                    if selected.len() == 1 {
                        let arg_binding_permitted =
                            self.arg_binding_permitted(name, method, DefKind::Singleton)
                                && !selected[0].block_return_method_var;
                        let vars = self.singleton_shape_type_vars(
                            name,
                            &selected[0],
                            arg_classes,
                            arg_shapes,
                            arg_binding_permitted,
                        );
                        if let Some(ty) = self.intern_method_return_shape(
                            &selected[0].return_shape,
                            interner,
                            &vars,
                            name,
                            true,
                        ) {
                            if selected[0].implicitly_returns_nil {
                                self.note_optimistic_call();
                            }
                            return ty;
                        }
                    }
                }
            }
            let arg_binding_permitted = plain_arg_count == Some(0)
                && self.arg_binding_permitted(name, method, DefKind::Singleton);
            if let Some(ret) = self
                .index
                .concrete_singleton_return_for_call_with_receiver_args_and_binding(
                    name,
                    method,
                    plain_arg_count,
                    true,
                    arg_classes,
                    arg_shapes,
                    &[],
                    arg_binding_permitted,
                )
            {
                return self.intern_rbs_concrete_return(ret, interner);
            }
            let result = self.singleton_base_method_answer(
                name,
                class_id,
                method,
                plain_arg_count,
                true,
                arg_classes,
                arg_shapes,
                interner,
            );
            if let Some(ty) = self.exactly_once_block_call(
                ast,
                name,
                method,
                block_body,
                block_span,
                block_params,
                explicit_arg_list,
                result,
                recv_ty,
                env,
                interner,
            ) {
                return ty;
            }
            return result.unwrap_or_else(|| interner.untyped());
        }
        // The receiver must resolve to a concrete class the index models (or a
        // project-sig/source class for the RBS truthiness fallback); a Dynamic
        // / unknown receiver ⇒ silent (never guess the block return).
        let core_class = self.index.class_name_of(interner, recv_ty);
        let source_class = self.source.class_name_for_id_of(interner, recv_ty);
        let Some(class_name) = core_class.or(source_class) else {
            return interner.untyped();
        };
        // The block-overload return for `class_name#method`. `None` ⇒ the block
        // form isn't precisely modeled ⇒ decline to Dynamic (silent).
        let mut result = core_class
            .and_then(|class_name| self.index.method_return_with_block(class_name, method))
            .and_then(|ret_class| self.index.class_id(ret_class))
            .map(|class_id| interner.intern(Type::Nominal { class: class_id, args: vec![] }));
        // rigor-rs#1311: a block call's RBS return truthiness (`def m: ()
        // { () -> void } -> Time`) was dropped when the return class was not
        // internable or the receiver was a project-sig class. Consult the
        // call-shape-aware RBS answer with `has_block = true` as a fallback.
        if result.is_none() {
            let empty: [&str; 0] = [];
            let arg_classes =
                arg_classes.or_else(|| (plain_arg_count == Some(0)).then_some(&empty[..]));
            let empty_shapes: [RbsConstantShape; 0] = [];
            let arg_shapes = arg_shapes
                .or_else(|| (plain_arg_count == Some(0)).then_some(&empty_shapes[..]));
            let receiver_type_args: Vec<RbsConstantShape> = match interner.get(recv_ty) {
                Type::Nominal { args, .. } if !args.is_empty() => args
                    .iter()
                    .map(|&a| self.rbs_shape_for_type(a, interner))
                    .collect(),
                _ => Vec::new(),
            };
            let selected_for_binding = self.index.select_instance_overloads_for_call(
                class_name,
                method,
                plain_arg_count,
                true,
                arg_classes,
                arg_shapes,
            );
            let block_binds_var = selected_for_binding
                .as_ref()
                .is_some_and(|ovs| ovs.iter().any(|ov| ov.block_return_method_var));
            let arg_binding_permitted =
                self.arg_binding_permitted(class_name, method, DefKind::Instance)
                    && selected_for_binding.is_some()
                    && !block_binds_var;
            let own_def =
                self.source.project_declares_method(self.file_key, class_name, method);
            if let Some(crate::source_index::RbsInstanceAnswer::Return(ret)) = self
                .source
                .rbs_instance_answer_for_call_with_receiver_args(
                    self.index,
                    class_name,
                    method,
                    false,
                    own_def,
                    plain_arg_count,
                    true,
                    arg_classes,
                    arg_shapes,
                    &receiver_type_args,
                    arg_binding_permitted,
                )
            {
                result = Some(self.intern_rbs_concrete_return(ret, interner));
            }
        }

        // rigor-rs#140 (upstream rigor#1105): `Kernel#tap` / `#then` /
        // `#yield_self` run a literal block exactly once, immediately, before
        // returning — so a block that cannot complete normally makes the
        // callee's ordinary return unreachable, and the call types to its
        // `break` arms alone (`bot` when none). The block's `break` values also
        // join the result when it CAN complete (upstream #853), scoped here to
        // the same three candidates.
        if let Some(ty) = self.exactly_once_block_call(
            ast,
            class_name,
            method,
            block_body,
            block_span,
            block_params,
            explicit_arg_list,
            result,
            recv_ty,
            env,
            interner,
        ) {
            return ty;
        }
        result.unwrap_or_else(|| interner.untyped())
    }

    /// rigor-rs#194 — the reference's `try_per_element_block_fold`
    /// (`expression_typer.rb:4506`, `PER_ELEMENT_TUPLE_METHODS`). A finite
    /// `Tuple` receiver folds its literal block ONCE PER POSITION: the first
    /// positional parameter binds that position's own element type, the body
    /// tail is re-typed under it, and the per-position results assemble per
    /// the method — `tuple_of` for `map`/`collect`, a kept-subset `Tuple` for
    /// the filter family, a first-match `union`/`nil` for `find`/`detect`,
    /// index constants for `find_index`/`index`, and a flattened `Tuple` for
    /// `flat_map`/`filter_map` — strictly tighter than the RBS block-overload
    /// `Array`, and with `undecided_fold_floor`'s honest answers
    /// (`Array[union]` / `elem | nil` / `Integer | nil`) where the fold can
    /// prove positions but not decide them.
    ///
    /// `None` declines to the untouched dispatch chain (the RBS `Array`
    /// projection — strictly wider, never an FP). The reference's own gates
    /// port exactly: the method-name set, `call_node.arguments.nil?` (the
    /// port's `explicit_arg_list`), a literal `BlockNode` (`block_span` — a
    /// `&:sym` / `&proc` pass declines, where the reference additionally
    /// folds the SymbolNode shorthand), a non-empty body, and a Tuple with
    /// at least one element or a finite integer-bounded `Constant<Range>` of
    /// at most eight elements (`PER_ELEMENT_RANGE_LIMIT`).
    ///
    /// Three further gates are the port's FP-safe subset of machinery the
    /// reference threads and this walk does not:
    ///
    /// - a block-level `break`/`next`/`return`/`redo`/`retry` — the reference
    ///   joins `next` arms and re-routes `break` through its evaluator, while
    ///   a tail-only read would answer the jump node itself;
    /// - a write or in-place shape mutation that touches a CAPTURED outer
    ///   local — the reference's `captured` bindings thread values across
    ///   positions (`seen += 1`), which a flat per-position overlay would pin
    ///   wrongly;
    /// - a destructured first parameter `|(a, b)|` — the names flatten to one
    ///   `DestructuredSelfArg` group, and a nested `|(a, (b, c))|` binds
    ///   element-wise only through the reference's real destructure, which a
    ///   flat positional bind would pin wrongly.
    #[allow(clippy::too_many_arguments)]
    fn per_element_block_fold(
        &self,
        ast: &LoweredAst,
        method: &str,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        block_locals: &[String],
        block_params: &[(String, BlockParamKind)],
        explicit_arg_list: bool,
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // `PER_ELEMENT_TUPLE_METHODS` (expression_typer.rb:4483).
        const METHODS: &[&str] = &[
            "map", "collect", "filter_map", "flat_map", "select", "filter", "reject", "find",
            "detect", "find_index", "index",
        ];
        if !METHODS.contains(&method) {
            return None;
        }
        if explicit_arg_list {
            return None;
        }
        let block_span = block_span?;
        let &tail = block_body.last()?;
        let (elements, from_range) = match interner.get(recv_ty).clone() {
            Type::Tuple(elements) => (elements, false),
            // Reference `constant_range_elements` (`expression_typer.rb:6627`):
            // a finite Integer-bounded `Constant<Range>` with at most
            // `PER_ELEMENT_RANGE_LIMIT` (8) elements folds per position too.
            Type::Constant(Scalar::Range(range)) => {
                let (Some(Scalar::Int(begin)), Some(Scalar::Int(end))) =
                    (range.begin(), range.end())
                else {
                    return None;
                };
                const PER_ELEMENT_RANGE_LIMIT: i128 = 8;
                let begin = i128::from(*begin);
                let end = i128::from(*end);
                let cardinality = if range.exclude_end() {
                    end - begin
                } else {
                    end - begin + 1
                };
                if cardinality <= 0 || cardinality > PER_ELEMENT_RANGE_LIMIT {
                    return None;
                }
                let elements: Vec<TypeId> = (0..cardinality)
                    .map(|offset| {
                        interner.intern(Type::Constant(Scalar::Int((begin + offset) as i64)))
                    })
                    .collect();
                (elements, true)
            }
            _ => return None,
        };
        // Reference `ARRAY_ONLY_PER_ELEMENT_METHODS`: `index` (and the
        // unported `rindex` / `rfind`) only fold on a Tuple receiver.
        if from_range && matches!(method, "index" | "rindex" | "rfind") {
            return None;
        }
        if elements.is_empty()
            || !self.block_level_jumps(ast, block_span).is_empty()
            || self.fold_body_has_unmodelled_write(ast, block_body, block_span, block_locals, env)
            // Only a bare single-positional block (`|x|`, `|x = 1|`, `it`,
            // `_1`, `|;local|` declarations bind nothing) folds. A second
            // positional, a destructure, `*rest`, keywords or `&blk` invoke
            // CRuby's yield-time spread (`BlockAutoSplat`-per-element,
            // nil-padding, destructure grouping) — the reference's
            // `BlockParameterBinder` — which a flat `expected[0]` bind would
            // pin wrongly; declining keeps the wider answer (never an FP).
            || block_params.iter().any(|(_, k)| {
                !matches!(
                    k,
                    BlockParamKind::SelfArg | BlockParamKind::SelfOpt | BlockParamKind::Local
                )
            })
        {
            return None;
        }
        let per_position: Vec<TypeId> = elements
            .iter()
            .map(|&element| {
                let benv =
                    self.fold_position_env(ast, block_body, block_params, element, env, interner);
                self.stmt_value_type(ast, tail, &benv, interner)
            })
            .collect();
        self.assemble_fold_result(method, &per_position, &elements, from_range, interner)
    }

    /// `assemble_per_element_result` (`expression_typer.rb:5178`) over the
    /// port's carriers, with `undecided_fold_floor` (`:4549`) folded in —
    /// `None` declines to the dispatcher exactly as the reference does.
    fn assemble_fold_result(
        &self,
        method: &str,
        per_position: &[TypeId],
        elements: &[TypeId],
        from_range: bool,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let constant = |t: TypeId| matches!(interner.get(t), Type::Constant(_));
        let truthy = |t: TypeId| {
            matches!(interner.get(t), Type::Constant(s)
                if !matches!(s, Scalar::Nil | Scalar::Bool(false)))
        };
        let all_constant = per_position.iter().all(|&t| constant(t));
        match method {
            "map" | "collect" => Some(interner.intern(Type::Tuple(per_position.to_vec()))),
            // `assemble_filter_result` — every position decisive: keep the
            // receiver ELEMENTS whose predicate reads truthy (`select` /
            // `filter`) or falsey (`reject`); an empty keep is the sound
            // `[]`. Undecided positions take the `filter_family_floor` —
            // `Array[union(elements)]` for a Tuple receiver (pins kept).
            "select" | "filter" | "reject" => {
                if !all_constant {
                    return self.filter_family_floor(elements, from_range, interner);
                }
                let keep_on_truthy = method != "reject";
                let kept: Vec<TypeId> = elements
                    .iter()
                    .zip(per_position.iter().copied())
                    .filter(|(_, r)| truthy(*r) == keep_on_truthy)
                    .map(|(&e, _)| e)
                    .collect();
                Some(interner.intern(Type::Tuple(kept)))
            }
            // `assemble_filter_map_result` — every position decisive; nil /
            // false results drop, the rest keep THEIR OWN types.
            "filter_map" => all_constant.then(|| {
                let kept: Vec<TypeId> = per_position
                    .iter()
                    .copied()
                    .filter(|&r| {
                        !matches!(
                            interner.get(r),
                            Type::Constant(Scalar::Nil | Scalar::Bool(false))
                        )
                    })
                    .collect();
                interner.intern(Type::Tuple(kept))
            }),
            // `assemble_flat_map_result` — Tuple positions contribute their
            // elements, Constant positions contribute themselves (a `Constant`
            // never holds an array literal), anything else declines.
            "flat_map" => {
                let mut flattened: Vec<TypeId> = Vec::new();
                for &r in per_position {
                    match interner.get(r) {
                        Type::Tuple(inner) => flattened.extend(inner.iter().copied()),
                        Type::Constant(_) => flattened.push(r),
                        _ => return None,
                    }
                }
                Some(interner.intern(Type::Tuple(flattened)))
            }
            // `assemble_find_result` / `assemble_find_index_result` — the
            // positions the search may stop at: the first decisive truthy one
            // plus every undecided one before it (never `nil` once a truthy
            // position exists). All-falsey-and-decisive ⇒ `nil`; undecided
            // with no truthy ⇒ the `undecided_fold_floor`.
            "find" | "detect" | "find_index" | "index" => {
                let candidates = match self.first_match_candidates(per_position, interner) {
                    Some(c) => c,
                    // `undecided_fold_floor`: `find`/`detect` hand back an
                    // element or `nil`; `find_index`/`index` a position or
                    // `nil` — the floor keeps the pins (the element answer is
                    // never computed, so they stay true).
                    None => {
                        let nil = interner.intern(Type::Constant(Scalar::Nil));
                        let base = if matches!(method, "find" | "detect") {
                            elements
                                .iter()
                                .copied()
                                .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                                .expect("non-empty tuple")
                        } else {
                            match self.index.class_id("Integer") {
                                Some(class) => interner
                                    .intern(Type::Nominal { class, args: vec![] }),
                                None => return None,
                            }
                        };
                        return Some(rigor_types::Algebra::join(interner, base, nil));
                    }
                };
                match candidates {
                    FoldMatch::NoMatch => {
                        Some(interner.intern(Type::Constant(Scalar::Nil)))
                    }
                    FoldMatch::At(indices) => {
                        let is_find = matches!(method, "find" | "detect");
                        let mapped: Vec<TypeId> = indices
                            .into_iter()
                            .map(|ix| {
                                if is_find {
                                    elements[ix]
                                } else {
                                    interner.intern(Type::Constant(Scalar::Int(ix as i64)))
                                }
                            })
                            .collect();
                        Some(
                            mapped
                                .into_iter()
                                .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                                .expect("non-empty candidates"),
                        )
                    }
                }
            }
            _ => None,
        }
    }

    /// `filter_family_floor` (`expression_typer.rb:4565`): `Array[union]` over
    /// the receiver's elements — which positions survive is undecided, what
    /// they are is not. A `Constant<Range>` receiver widens the element pin
    /// (`widen_value_pinned`), so the floor is `Array[Integer]` rather than
    /// `Array[1 | 2 | 3]`. `None` — the decline — when `Array` is not a known
    /// class.
    fn filter_family_floor(
        &self,
        elements: &[TypeId],
        from_range: bool,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let class = self.index.class_id("Array")?;
        let joined = elements
            .iter()
            .copied()
            .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
            .expect("non-empty tuple");
        let joined = if from_range {
            self.widen_value_pinned(joined, interner)
        } else {
            joined
        };
        Some(interner.intern(Type::Nominal { class, args: vec![joined] }))
    }

    /// `first_match_candidates` (`expression_typer.rb:5271`): the positions a
    /// `find`-family search may stop at — every undecided (non-`Constant`)
    /// position before the first truthy `Constant`, plus that truthy
    /// position; `NoMatch` when every position folds falsey (all
    /// `Constant`); `None` when an undecided position exists with NO truthy
    /// one after it (the floor answers instead of the assembler).
    fn first_match_candidates(
        &self,
        per_position: &[TypeId],
        interner: &Interner,
    ) -> Option<FoldMatch> {
        let truthy = |t: TypeId| {
            matches!(interner.get(t), Type::Constant(s)
                if !matches!(s, Scalar::Nil | Scalar::Bool(false)))
        };
        let is_constant = |t: TypeId| matches!(interner.get(t), Type::Constant(_));
        let Some(first_truthy) = per_position.iter().position(|&t| truthy(t)) else {
            return per_position
                .iter()
                .all(|&t| is_constant(t))
                .then_some(FoldMatch::NoMatch);
        };
        let mut indices: Vec<usize> = (0..first_truthy)
            .filter(|&ix| !is_constant(per_position[ix]))
            .collect();
        indices.push(first_truthy);
        Some(FoldMatch::At(indices))
    }

    /// One fold position's entry env: the caller's `env` with every block
    /// parameter hidden (a `|x|` redeclares the name — the reference's
    /// `BlockParameterBinder` opens a fresh scope), the FIRST positional
    /// bound to this position's element type (the reference's
    /// `expected_param_types[0]` — `|x|`, `|x = 1|`, `it`, `_1`; a
    /// destructured `|(a, b)|`, later positionals and `*rest`/`k:`/`&blk`
    /// stay unbound — `Dynamic[top]` on read, strictly wider than the
    /// reference's binding and never an FP), then the same top-level
    /// `LocalVariableWrite` overlay [`Self::block_entry_env`] applies so a
    /// block-local `y = x; y + 1` reads `y` at this position's element.
    fn fold_position_env(
        &self,
        ast: &LoweredAst,
        block_body: &[NodeId],
        block_params: &[(String, BlockParamKind)],
        element: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeEnv {
        let mut benv = env.clone();
        let mut bound_first = false;
        for (name, kind) in block_params {
            benv.remove(name.as_str());
            if !bound_first
                && !name.is_empty()
                && matches!(kind, BlockParamKind::SelfArg | BlockParamKind::SelfOpt)
            {
                benv.insert(Rc::from(name.as_str()), element);
                bound_first = true;
            }
        }
        let tail_offset = block_body
            .last()
            .map(|&t| ast.get(t).span().1)
            .unwrap_or(usize::MAX);
        for &id in block_body {
            let Node::LocalVariableWrite { name, value, span, .. } = ast.get(id) else {
                continue;
            };
            if span.1 <= tail_offset {
                let vty = self.type_of(ast, *value, &benv, interner);
                benv.insert(Rc::from(name.as_str()), vty);
            }
        }
        benv
    }

    /// Whether the fold body contains a write or in-place mutation the flat
    /// per-position overlay cannot replay — the reference's threaded body
    /// evaluation answers such a tail with the POST-write state (or the
    /// tail-only `Dynamic[top]` floor); answering with the entry binding mints
    /// a wrong constant — a false-positive vector, not a safe decline
    /// (`[1, 2].map { |x| x += 1; x }` must not answer `[1, 2]`).
    ///
    /// The overlay replays exactly one write form: a `LocalVariableWrite`
    /// that is a direct member of `block_body` before the tail (a block-local
    /// `y = x; y + 1` reads `y` per position). Everything else declines:
    ///
    /// - op-writes (`x += 1`, `y ||= z`) — read-modify-write, unmodeled;
    /// - compound index writes (`x[i] += 1`, `x[i] ||= v` — [`Node::IndexWrite`]):
    ///   a store through `[]=` on a binding the overlay replays as a value, so
    ///   the tail would answer with the pre-write slot (rigor-rs#135);
    /// - compound attribute writes (`x.attr ||= v` — [`Node::AttrWrite`]):
    ///   the same decline for a `attr=` store (rigor-rs#343);
    /// - multiwrites, `for`/`while`/`until` loops, `rescue => e` binds;
    /// - ivar/cvar/gvar/constant writes and [`Node::UnmodeledWrite`] markers
    ///   (operator writes the lowering cannot reproduce, `in`/`=>` pattern
    ///   binds);
    /// - a plain write that is NESTED (`if c; x = 9; end` — conditional
    ///   rebinding) or targets a captured outer local (`block_locals` is the
    ///   block's own name set — Prism `BlockNode#locals` — so a write outside
    ///   it is a capture the flat overlay threads wrongly);
    /// - a shape-mutator or setter call on a read binding (`x << 3`,
    ///   `x.attr = v`, `k[i] = v` — the element's own state changes between
    ///   write and tail read).
    ///
    /// Writes anywhere inside the span count — a write inside a nested
    /// `def`/`lambda` over-declines, which is the safe side. The one
    /// exemption is `Statements{Inert}` contents (`yield`/`super`/`defined?`/
    /// `BEGIN`/`END` operands): the reference's evaluator never enters them,
    /// so their writes genuinely cannot move the tail (measured: `yield (x =
    /// 9); x` folds to the entry element on both engines).
    fn fold_body_has_unmodelled_write(
        &self,
        ast: &LoweredAst,
        block_body: &[NodeId],
        block_span: rigor_parse::Span,
        block_locals: &[String],
        env: &TypeEnv,
    ) -> bool {
        let locals: HashSet<&str> = block_locals.iter().map(String::as_str).collect();
        let captured = |name: &str| !locals.contains(name) && env.contains_key(name);
        let tail_end = block_body
            .last()
            .map(|&t| ast.get(t).span().1)
            .unwrap_or(usize::MAX);
        let index = self.reach_index(ast);
        index.block_folds.writes(block_span).any(|(span, write)| match write {
            FoldWrite::Local(id) => {
                let Node::LocalVariableWrite { name, .. } = ast.get(id) else {
                    unreachable!("local fold-write site is a plain local write");
                };
                captured(name) || !(block_body.contains(&id) && span.1 <= tail_end)
            }
            FoldWrite::Unmodelled => true,
            FoldWrite::Mutation(receiver) => index
                .block_folds
                .receiver_reads_binding(ast.get(receiver).span()),
        })
    }

    /// The rigor-rs#140 block-timing answer for `receiver.method { … }`, or
    /// `None` to keep the pre-#140 `result`. Two adjustments, both ported from
    /// upstream `ExpressionTyper#call_dispatch_type_for`
    /// (`expression_typer.rb:1763`):
    ///
    /// - **arms union (#853, scoped)**: the `break` values a literal block
    ///   carries out join the call's ordinary result — `x.tap { break "s" if
    ///   c }` is `X | "s"`, which keeps `tap`'s receiver in the answer where
    ///   the block might not break at all.
    /// - **exactly-once drop (#1105)**: when the resolved declaration is
    ///   `Kernel#tap`/`#then`/`#yield_self` AND the block provably never
    ///   completes normally, the ordinary return is unreachable — the call is
    ///   its `break` arms alone, `bot` when there are none (`tap { break "s" }`
    ///   : `"s"`, `tap { raise "x" }` : `bot`).
    ///
    /// Every gate the reference checks is mirrored; anything unproven keeps
    /// `result`, the zero-FP direction.
    #[allow(clippy::too_many_arguments)]
    fn exactly_once_block_call(
        &self,
        ast: &LoweredAst,
        class_name: &str,
        method: &str,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        block_params: &[(String, BlockParamKind)],
        explicit_arg_list: bool,
        result: Option<TypeId>,
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // Cheap name-only pre-gate — `BlockCallTiming.candidate_name?`.
        if !exactly_once_block_calls().contains(&method) {
            return None;
        }
        // A literal `BlockNode` — `block_span` is `None` for a `&blk`
        // block-pass, whose `block_body` holds the passed expression, not a
        // body to prove anything about.
        let block_span = block_span?;
        let jumps = self.block_level_jumps(ast, block_span);

        // `exactly_once_block_never_completes?` — the reference ANDs four
        // proofs: candidate name (above), a literal block with a body, no
        // ArgumentsNode (`tap 1` / `tap(1)` declines — none of the three takes
        // an argument; `tap()` has no ArgumentsNode and does NOT decline, just
        // like the reference's `node.arguments` check), the syntactic
        // never-completes walk, the resolved Kernel owner, and a block-return
        // pass that must answer exactly `bot`. That last half is
        // `block_return_type_for(...).is_a?(Type::Bot)` — what the body's
        // evaluation types to, NOT whether it can complete: `tap { [raise
        // "x"] }` never completes yet evaluates to `Array[Integer]`, and
        // `tap { raise "x"; next "s" }` evaluates to `"s"` because a live
        // block-level `next` joins the block's return. [`Self::block_value_bot`]
        // is the port of that evaluation.
        if !explicit_arg_list
            && self.block_never_completes(ast, block_body)
            && self.block_value_bot(
                ast,
                block_body,
                &jumps,
                block_params,
                recv_ty,
                env,
                interner,
            )
            && self.exactly_once_kernel_receiver(class_name, method)
        {
            let arms = self.block_break_arm_types(
                ast,
                block_body,
                &jumps,
                block_params,
                recv_ty,
                env,
                interner,
            );
            return Some(if arms.is_empty() {
                interner.intern(Type::Bottom)
            } else {
                arms.into_iter()
                    .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                    .expect("non-empty arms")
            });
        }

        // The block completes normally (or the proof declines): the #853
        // union — the ordinary result beside its `break` arms. When the
        // ordinary result itself is not modelled (`yield_self`'s generic
        // block-typed return), the port keeps its prior `Dynamic` answer
        // rather than minting an arms-only type the reference never computes.
        let result = result?;
        if jumps.iter().any(|j| matches!(j.kind, JumpKind::Break)) {
            let arms = self.block_break_arm_types(
                ast,
                block_body,
                &jumps,
                block_params,
                recv_ty,
                env,
                interner,
            );
            let combined = arms
                .into_iter()
                .fold(result, |acc, arm| rigor_types::Algebra::join(interner, acc, arm));
            Some(combined)
        } else {
            None
        }
    }

    /// `BlockCallTiming.exactly_once_call?` for an instance receiver whose
    /// class resolved to `class_name`: does `class_name#method` dispatch to the
    /// catalogued `Kernel` declaration? Declines (false) on anything unproven —
    /// a toplevel/`Object`/`Kernel`/`BasicObject` def of the name (a private
    /// `Object` method or a monkey-patch shadows Kernel's), a project def on
    /// the class or any RBS ancestor, an incomplete chain, or a resolved owner
    /// that is not `Kernel` (a receiver-side override keeps the old behavior).
    fn exactly_once_kernel_receiver(&self, class_name: &str, method: &str) -> bool {
        // `project_redefines_root?`: `is_toplevel_def` already covers both the
        // toplevel `def` case and defs on the `Object`/`Kernel`/`BasicObject`
        // patchable roots, whose methods the harvest merges into it.
        if self.source.is_toplevel_def(self.file_key, method) {
            return false;
        }
        // ADR-17 `pre_eval:` — `project_redefines_root?`'s and
        // `rbs_ancestor_patched?`'s patch half, coarse by name (declines more).
        if self.source.pre_eval_defines_name(method) {
            return false;
        }
        // `discovered_method_through_ancestors?` + `rbs_ancestor_patched?` —
        // a project reopening of the receiver class or any of its RBS
        // ancestors (`module Enumerable; def tap`) redefines the method
        // without touching RBS. The chain is asked of every ancestor; an
        // incomplete chain declines.
        let Some(ancestors) = self.index.ancestor_names(class_name) else {
            return false;
        };
        if ancestors
            .iter()
            .any(|a| self.source.project_declares_method(self.file_key, a, method))
        {
            return false;
        }
        // `exactly_once_owner?` — the declaration the call resolves to must be
        // Kernel's, not merely share the name.
        self.index.declaring_ancestor(class_name, method) == Some("Kernel")
    }

    /// The `never_completes_normally?` walk of `BlockCallTiming`
    /// (`block_call_timing.rb:147`), ported over the lowered arena: whether
    /// EVERY path through a block-body statement list ends in a block-level
    /// `break`, `return`, `redo`/`retry`, or a non-returning Kernel call. `any`
    /// over the statements is the faithful port — a statement that never
    /// completes makes every later statement unreachable.
    fn block_never_completes(&self, ast: &LoweredAst, body: &[NodeId]) -> bool {
        body.iter().any(|&s| self.stmt_never_completes(ast, s))
    }

    /// One statement of [`Self::block_never_completes`]. Only unconditionally-
    /// evaluated children are descended — a nested block, lambda, `def` or loop
    /// is never entered (its body may not run, and it retargets `break`), a
    /// `&&`/`||` counts only its left operand, a `begin`/`rescue` qualifies only
    /// when its own body and EVERY rescue clause must exit, and an `ensure`
    /// that must exit qualifies on its own — exactly the reference's shape.
    pub(crate) fn stmt_never_completes(&self, ast: &LoweredAst, id: NodeId) -> bool {
        match ast.get(id) {
            // A jump statement: `break`/`return`/`redo`/`retry` end the path;
            // `next` completes the block normally (Prism's `NextNode` is not in
            // the reference's accepted set).
            Node::Statements { kind: StatementsKind::Jump(kind), .. }
            | Node::Other { jump: Some(kind), .. } => !matches!(kind, JumpKind::Next),
            Node::Return { .. } => true,
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                self.block_never_completes(ast, body)
            }
            Node::Call { .. } => self.call_never_returns(ast, id),
            Node::If { predicate, then_body, else_body, .. } => {
                // `conditional_never_completes?` — a never-completing predicate
                // settles it; otherwise BOTH arms must exist and never
                // complete. The lowered `else_body` already normalises
                // `elsif` (`[If]`) and `else` (`[BeginRescue]`), so one
                // `block_never_completes` call covers `branch_never_completes?`.
                self.stmt_never_completes(ast, *predicate)
                    || (!then_body.is_empty()
                        && !else_body.is_empty()
                        && self.block_never_completes(ast, then_body)
                        && self.block_never_completes(ast, else_body))
            }
            Node::Logical { left, .. } => self.stmt_never_completes(ast, *left),
            Node::BeginRescue { main_body, ensure_body, clauses, .. } => {
                // `begin_never_completes?` — an `ensure` that must exit proves
                // it alone; else the protected body must exit AND every rescue
                // clause must too. `main_body` excludes the merged `else`
                // statements, which run only on normal completion.
                (!ensure_body.is_empty() && self.block_never_completes(ast, ensure_body))
                    || (self.block_never_completes(ast, main_body)
                        && clauses
                            .iter()
                            .all(|c| self.block_never_completes(ast, &c.body)))
            }
            Node::ArrayLit { elements, .. } => {
                elements.iter().any(|&e| self.stmt_never_completes(ast, e))
            }
            Node::LocalVariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. } => {
                self.stmt_never_completes(ast, *value)
            }
            _ => false,
        }
    }

    /// `call_never_returns?` — a call never completes normally when its
    /// receiver or any argument can't, or when it names a NON-RETURNING Kernel
    /// function spelled the way Kernel's own is reached (`raise`, `fail`,
    /// `throw`, `exit`, `exit!`, `abort` — receiver-less, `self.`, `Kernel.` or
    /// `::Kernel.`) and the project redefines the name nowhere. Anything else —
    /// including `loop`, which a `StopIteration` ends normally — proves nothing.
    fn call_never_returns(&self, ast: &LoweredAst, id: NodeId) -> bool {
        let Node::Call { receiver, args, .. } = ast.get(id) else {
            return false;
        };
        if receiver.is_some_and(|r| self.stmt_never_completes(ast, r)) {
            return true;
        }
        if args.iter().any(|&a| self.stmt_never_completes(ast, a)) {
            return true;
        }
        self.call_declares_bot(ast, id)
    }

    /// The callee half of [`Self::call_never_returns`]: does the call ITSELF
    /// name a non-returning Kernel function? Receiver and argument evaluation
    /// are deliberately NOT consulted — `x.push(raise "y")` can never complete
    /// yet its VALUE is `push`'s return (`Array`), which is what
    /// [`Self::expr_value_bot`] needs to know (probed: `tap { [1, 2].push(raise
    /// "x") }` keeps the receiver, i.e. the call's value is non-bot).
    ///
    /// The `project_defines_anywhere` veto is block-call timing's alone
    /// (`block_call_timing.rb`). `dead.rs`'s `branch_terminates?` port asks
    /// its own question ([`Typer::kernel_call_terminates`]), which reads the
    /// call's dispatch, not that coarse gate (rigor-rs#398).
    pub(crate) fn call_declares_bot(&self, ast: &LoweredAst, id: NodeId) -> bool {
        let Node::Call { receiver, method, .. } = ast.get(id) else {
            return false;
        };
        if !NON_RETURNING_KERNEL_CALLS.contains(&method.as_str()) {
            return false;
        }
        self.kernel_spelled_receiver(ast, *receiver) && !self.project_defines_anywhere(method)
    }

    /// The block's RETURN value — the `bot` half of the reference's
    /// `exactly_once_block_never_completes?`, which asks
    /// `block_return_type_for(...).is_a?(Type::Bot)` — i.e. what evaluating the
    /// body types to, a different question from [`Self::block_never_completes`]
    /// (control flow). Two things give the block a non-bot value
    /// (`block_body_type_joining_nexts`):
    ///
    /// - the fall-through TAIL — the last statement's evaluated type, per
    ///   [`Self::expr_value_bot`];
    /// - every live block-level `next` arm, which the evaluator's next-sink
    ///   joins into the return: `raise "x"; next "s"; raise "y"` still types
    ///   the block `"s"`, and `next raise "x"` contributes nothing (bot). A
    ///   `next` on a dead branch is never collected — the same
    ///   [`Self::span_on_dead_branch`] gate the `break` arms use.
    ///
    /// `bot` only when the tail is `bot` AND every live `next` carries a `bot`
    /// value — `tap { [raise "x"] }` keeps `Array[Integer]`, `tap { raise "x";
    /// break "s" }` drops to `"s"`, `tap { break "s"; 1 }` keeps
    /// `"s" | Array[Integer]`.
    // Same allow as `type_block_call` — ast/body/jumps/params/receiver/env/
    // interner are each a distinct call-site descriptor; bundling them is
    // ceremony for single-caller helpers.
    #[allow(clippy::too_many_arguments)]
    fn block_value_bot(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        jumps: &[BlockJump],
        block_params: &[(String, BlockParamKind)],
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        for jump in jumps {
            if !matches!(jump.kind, JumpKind::Next) {
                continue;
            }
            let benv = self.block_entry_env(
                ast,
                body,
                jump.span.0,
                block_params,
                recv_ty,
                env,
                interner,
            );
            if self.span_on_dead_branch(ast, jump.span, &benv, interner) {
                continue;
            }
            // A bare `next` carries nil and a multi-value `next` a tuple —
            // both non-bot; only a single carried value can be bot.
            let carried_bot = matches!(jump.values.as_slice(), [single] if
                self.expr_value_bot(ast, *single, &benv, interner));
            if !carried_bot {
                return false;
            }
        }
        // The tail reads the block-entry env at its own offset (`y = "a"; case
        // y` folds `y` to its pinned constant).
        let tail_offset = body.last().map(|&t| ast.get(t).span().0).unwrap_or(0);
        let benv = self.block_entry_env(
            ast,
            body,
            tail_offset,
            block_params,
            recv_ty,
            env,
            interner,
        );
        self.stmt_seq_value_bot(ast, body, &benv, interner)
    }

    /// Whether a statement sequence's VALUE — its last statement's evaluated
    /// type — is `bot`. The tail-only view used by [`Self::block_value_bot`]
    /// and the branch joins inside [`Self::expr_value_bot`].
    fn stmt_seq_value_bot(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        body.last()
            .is_some_and(|&tail| self.expr_value_bot(ast, tail, env, interner))
    }

    /// Whether the VALUE `id` evaluates to is `bot` — the evaluator's answer,
    /// not [`Self::stmt_never_completes`]'s control-flow one. The two diverge
    /// exactly where a non-completing PART still leaves the whole expression a
    /// normal type: `[raise "x"]` is `Array[Integer]` (the array's own value),
    /// `x.push(raise "y")` is `push`'s return, `if raise "x"; break "s"; else
    /// 1; end` is `1`, and `break "s" if raise "x"` is `nil` — every one of
    /// them keeps the ordinary `tap` result, per the reference's
    /// `block_return_type_for` pass (probed at e59b7b89).
    ///
    /// The join-modelled constructs follow the evaluator's union of arm
    /// values: `if`/`case` are `bot` only when EVERY arm's value is (a missing
    /// `else` keeps the implicit `nil` arm — `break "s" unless false` keeps
    /// `Array`), `a && b` / `a || b` join their operands (`raise("x") && 1`
    /// and `raise("x") || 1` both keep `Array`), and `begin`/`rescue` joins
    /// the protected tail with every rescue tail — `ensure` never contributes
    /// a value (`begin 1; ensure raise "x"; end` still types the block's tail
    /// `1`; its non-completion is [`Self::stmt_never_completes`]' question).
    ///
    /// A `break`/`redo`/`retry` tail is `bot`; a `next` tail is NOT — the
    /// statement itself falls through to the block's return with `nil`
    /// (`tap { next raise "x" }` keeps `Array`), its carried value reaching
    /// the return through [`Self::block_value_bot`]'s arm join instead.
    fn expr_value_bot(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        match ast.get(id) {
            Node::Statements { kind: StatementsKind::Jump(kind), .. }
            | Node::Other { jump: Some(kind), .. } => !matches!(kind, JumpKind::Next),
            Node::Return { .. } => true,
            Node::Statements { body, kind: StatementsKind::Sequence, .. } => {
                self.stmt_seq_value_bot(ast, body, env, interner)
            }
            Node::If { then_body, else_body, .. } => {
                // The evaluator joins arm values without folding the predicate
                // — `if 1; break "s"; else 1; end` still unions `1` in
                // (probed), so a missing or non-bot arm keeps the block.
                !then_body.is_empty()
                    && !else_body.is_empty()
                    && self.stmt_seq_value_bot(ast, then_body, env, interner)
                    && self.stmt_seq_value_bot(ast, else_body, env, interner)
            }
            Node::Case { predicate, branches, else_body, .. } => {
                let all_whens_bot = !branches.is_empty()
                    && branches
                        .iter()
                        .all(|&b| self.when_tail_value_bot(ast, b, env, interner));
                if !all_whens_bot {
                    return false;
                }
                match predicate {
                    Some(p) => {
                        let pty = self.type_of(ast, *p, env, interner);
                        match interner.get(pty) {
                            // A value-pinned subject folds: a `when` whose
                            // condition is the same constant is the definite
                            // match and contributes its value alone
                            // (`case 1; when 1 then break "b"` gives `bot`);
                            // one provably matching NOTHING yields the `else`
                            // — or `nil` when it is absent (`case 1; when 2
                            // then …` keeps the ordinary result, probed).
                            Type::Constant(s) => {
                                let s = s.clone();
                                let matched = branches.iter().copied().find(|&b| {
                                    matches!(ast.get(b), Node::When { conditions, .. } if
                                        conditions.iter().any(|&c| {
                                            let cty = self.type_of(ast, c, env, interner);
                                            matches!(
                                                interner.get(cty),
                                                Type::Constant(cs) if *cs == s
                                            )
                                        }))
                                });
                                match matched {
                                    Some(b) => self.when_tail_value_bot(ast, b, env, interner),
                                    None => {
                                        !else_body.is_empty()
                                            && self.stmt_seq_value_bot(
                                                ast, else_body, env, interner,
                                            )
                                    }
                                }
                            }
                            // An unanswerable subject (Dynamic / Top) lets the
                            // evaluator join only the arm values it can see —
                            // no no-match `nil` (`case <untyped>; when 1 then
                            // break 1; end` drops, probed): `bot` iff every
                            // `when` and the `else` (when present) are.
                            Type::Dynamic(_) | Type::Top | Type::Bottom => {
                                else_body.is_empty()
                                    || self.stmt_seq_value_bot(ast, else_body, env, interner)
                            }
                            // A concrete-but-unpinned subject may match
                            // nothing — the no-match path contributes the
                            // `else` or `nil` (`case <Integer>; when 1 then
                            // break 1; end` unions, probed).
                            _ => {
                                !else_body.is_empty()
                                    && self.stmt_seq_value_bot(ast, else_body, env, interner)
                            }
                        }
                    }
                    None => {
                        !else_body.is_empty()
                            && self.stmt_seq_value_bot(ast, else_body, env, interner)
                    }
                }
            }
            Node::Logical { left, right, .. } => {
                self.expr_value_bot(ast, *left, env, interner)
                    && self.expr_value_bot(ast, *right, env, interner)
            }
            Node::BeginRescue { body, main_body, ensure_body, clauses, .. } => {
                // The evaluator joins the protected tail — or the `else`'s
                // when the body completes — with every rescue tail; `ensure`
                // contributes NO value (`begin 1; ensure raise "x"; end`
                // still types its tail `1`, probed — the non-completion it
                // causes is `stmt_never_completes`' question). `body` is the
                // flat carrier: the `else` statements are those past
                // `main_body` that belong to neither a clause nor `ensure`.
                let clause_ids: HashSet<NodeId> = clauses
                    .iter()
                    .flat_map(|c| c.body.iter().copied())
                    .collect();
                let ensure_ids: HashSet<NodeId> = ensure_body.iter().copied().collect();
                let else_tail = body[main_body.len()..]
                    .iter()
                    .copied()
                    .filter(|id| !clause_ids.contains(id) && !ensure_ids.contains(id))
                    .next_back();
                self.stmt_seq_value_bot(ast, main_body, env, interner)
                    && clauses
                        .iter()
                        .all(|c| self.stmt_seq_value_bot(ast, &c.body, env, interner))
                    && else_tail
                        .is_none_or(|t| self.expr_value_bot(ast, t, env, interner))
            }
            Node::LocalVariableWrite { value, .. }
            | Node::LocalVariableOpWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::ConstantWrite { value, .. } => {
                self.expr_value_bot(ast, *value, env, interner)
            }
            Node::Call { .. } => self.call_declares_bot(ast, id),
            _ => false,
        }
    }

    /// One `when` clause's contribution to [`Self::expr_value_bot`]'s `case`
    /// join: the clause's value is its last body statement — or, for a
    /// bodiless `when X`, its last condition (the `When` node documents the
    /// same rule for the typer).
    fn when_tail_value_bot(
        &self,
        ast: &LoweredAst,
        branch: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        match ast.get(branch) {
            Node::When { conditions, body, .. } => match body.last() {
                Some(&tail) => self.expr_value_bot(ast, tail, env, interner),
                None => conditions
                    .last()
                    .is_some_and(|&c| self.expr_value_bot(ast, c, env, interner)),
            },
            _ => false,
        }
    }

    /// `kernel_spelled_receiver?` — implicit self or the `Kernel` module
    /// itself (`Kernel.` / `::Kernel.`). The lowered `ConstantRead` renders
    /// `::Kernel` bare as `"Kernel"` and leaves a dynamic-base path's leaf
    /// name on `name` too, so the `dynamic_base` flag is what keeps
    /// `x::Kernel.raise` from passing.
    ///
    /// `self.` is deliberately NOT accepted although the reference's syntactic
    /// `kernel_spelled_receiver?` lists `SelfNode`: an explicit-self call to a
    /// private Kernel function (`self.raise`) resolves to nothing in the
    /// reference's own dispatch, so its block-return pass types the call
    /// `Dynamic`, not `bot` — the `bot` half of
    /// `exactly_once_block_never_completes?` declines and the union stays
    /// (probed: `tap { self.raise "x" }` keeps `x : Array` and the reference
    /// FIRES `x.upcase`). Declining the spelling here reproduces that.
    pub(crate) fn kernel_spelled_receiver(
        &self,
        ast: &LoweredAst,
        receiver: Option<NodeId>,
    ) -> bool {
        match receiver {
            None => true,
            Some(r) => match ast.get(r) {
                Node::ConstantRead { name, dynamic_base, .. } => {
                    name == "Kernel" && !dynamic_base
                }
                _ => false,
            },
        }
    }

    /// `project_defines_anywhere?` — deliberately coarse, like the reference:
    /// ANY project `def` of the name, on any class or module and either side,
    /// disables the non-returning-call proof.
    pub(crate) fn project_defines_anywhere(&self, method: &str) -> bool {
        self.source.is_toplevel_def(self.file_key, method)
            || self.source.project_defines_method_name(method)
            || self.source.pre_eval_defines_name(method)
    }

    /// Every jump node (`Other{jump}` or the `Jump` carrier) whose span sits
    /// inside `block_span` but outside every boundary a `break`/`next` would
    /// retarget onto — a nested literal block, `->`, `def`, class/module body,
    /// or `while`/`until`/`for`/`loop` — and outside the inert carriers
    /// (`defined?` operand, `super`/`yield` args, `BEGIN`/`END` body) whose
    /// contents the reference's own tree-walks skip. This is the port of the
    /// reference's `block_level_jump_nodes` (`JUMP_BOUNDARY_NODES`): the
    /// lowered arena has no parent links, so the reach index ranges over
    /// boundary and jump spans instead of pruning a traversal.
    fn block_level_jumps(&self, ast: &LoweredAst, block_span: rigor_parse::Span) -> Vec<BlockJump> {
        let index = self.reach_index(ast);
        index
            .block_folds
            .jumps(block_span)
            .filter(|&(span, _)| !ast.in_inert_carrier(span))
            .map(|(span, id)| {
                let (kind, values) = match ast.get(id) {
                    Node::Other { jump: Some(kind), .. } => (*kind, Vec::new()),
                    Node::Statements { kind: StatementsKind::Jump(kind), body, .. } => {
                        (*kind, body.clone())
                    }
                    _ => unreachable!("block jump site is a jump node"),
                };
                BlockJump { span, kind, values }
            })
            .collect()
    }

    /// Whether the literal block at `block_span` carries a block-level
    /// `break` — one retargeted onto the yielding call, not into a nested
    /// boundary. `Kernel#loop`'s declared `bot` stands down when one is
    /// present: the loop returns the `break`'s value (`loop { break }`
    /// types `nil` on the oracle, `loop { break 5 }` `Integer`).
    /// `next`/`redo` re-enter the loop and a `return` escapes the method —
    /// neither completes the call (`loop { next }` / `loop { return }`
    /// stay `bot`).
    pub(crate) fn block_level_break(
        &self,
        ast: &LoweredAst,
        block_span: rigor_parse::Span,
    ) -> bool {
        self.block_level_jumps(ast, block_span)
            .iter()
            .any(|j| matches!(j.kind, JumpKind::Break))
    }

    /// The dead-branch-filtered values a block-level `break` can carry out
    /// of the yielding call. This is the caller-facing subset of
    /// [`Self::block_break_arm_types`]: empty either when there is no
    /// block-level `break` or when every one sits on a branch the block-entry
    /// scopes prove dead.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn block_level_live_break_arms(
        &self,
        ast: &LoweredAst,
        block_span: rigor_parse::Span,
        block_body: &[NodeId],
        block_params: &[(String, BlockParamKind)],
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<TypeId> {
        let jumps = self.block_level_jumps(ast, block_span);
        if !jumps.iter().any(|j| matches!(j.kind, JumpKind::Break)) {
            return Vec::new();
        }
        self.block_break_arm_types(
            ast,
            block_body,
            &jumps,
            block_params,
            recv_ty,
            env,
            interner,
        )
    }

    /// `call_break_arm_types` — the types the block-level `break`s carry out of
    /// the call, in source order. A bare `break` carries `nil`. A `break` on a
    /// branch the analysis proved dead contributes nothing (the reference's
    /// sink never reaches it); the port's syntactic mirror is the literal
    /// `if false` / `unless true` branch check, which is also what keeps the
    /// `break "s" if false` row's `undefined-method` firing instead of going
    /// silent on a phantom union member.
    ///
    /// Each arm is typed in a block-entry env extended with the top-level
    /// `LocalVariableWrite`s that precede it — `y = "s"; break y` contributes
    /// `"s"`, matching the reference's "typed in the scope that actually
    /// reaches it". A write the flat overlay can't see (inside an `if`, a
    /// `begin`, a nested carrier) leaves the read to the outer env — the same
    /// Dynamic a miss yields everywhere else, never a wrong type.
    #[allow(clippy::too_many_arguments)]
    fn block_break_arm_types(
        &self,
        ast: &LoweredAst,
        block_body: &[NodeId],
        jumps: &[BlockJump],
        block_params: &[(String, BlockParamKind)],
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Vec<TypeId> {
        let block_span = block_body
            .first()
            .map(|&id| ast.get(id).span())
            .and_then(|first| {
                block_body
                    .last()
                    .map(|&last| (first.0, ast.get(last).span().1))
            });
        let nested_writes: HashSet<String> = block_span
            .map(|span| {
                let top_level: HashSet<NodeId> = block_body.iter().copied().collect();
                let mut names = HashSet::new();
                for (id, node) in ast.iter() {
                    let ns = node.span();
                    if ns.0 < span.0 || span.1 < ns.1 {
                        continue;
                    }
                    match node {
                        // Top-level plain writes before the jump are applied
                        // by `block_entry_env`; every other write (nested in
                        // an if/begin/case/while, an op-write, or an
                        // unmodeled pattern bind) can leave a stale value in
                        // that flat overlay.
                        Node::LocalVariableWrite { .. } if top_level.contains(&id) => {}
                        Node::LocalVariableWrite { name, .. }
                        | Node::LocalVariableOpWrite { name, .. } => {
                            names.insert(name.clone());
                        }
                        Node::UnmodeledWrite { names: bound, .. } => {
                            names.extend(bound.iter().cloned());
                        }
                        _ => {}
                    }
                }
                names
            })
            .unwrap_or_default();
        let mut arms = Vec::new();
        for jump in jumps {
            if !matches!(jump.kind, JumpKind::Break) {
                continue;
            }
            // Block-entry env: outer env + every top-level write before this arm.
            let benv = self.block_entry_env(
                ast,
                block_body,
                jump.span.0,
                block_params,
                recv_ty,
                env,
                interner,
            );
            // A predicate that reads a nested-written local is not the stale
            // `nil` the flat overlay still holds (`break w.size if w` after
            // `w = 'a' if v`). Skipping the arm as dead leaves only a later
            // `break nil` and fires `call.possible-nil-receiver`
            // (rigor-rs#1395). Keep the arm as `Dynamic` instead.
            if self.enclosing_predicate_reads_stale(ast, jump.span, &nested_writes) {
                arms.push(interner.untyped());
                continue;
            }
            if self.span_on_dead_branch(ast, jump.span, &benv, interner) {
                continue;
            }
            // A break operand that is a local the flat overlay cannot see
            // (written by a nested statement, an op-write or a pattern bind),
            // or a break reached after a control-flow statement that may have
            // skipped it (`next unless w`), is typed `Dynamic` instead of the
            // stale `nil` — the reference types it in the scope that reaches
            // the break.
            if let Some(replacement) = self.stale_break_replacement(
                ast,
                jump,
                block_body,
                block_span,
                &nested_writes,
                interner,
            ) {
                arms.push(replacement);
                continue;
            }
            let arm = match jump.values.as_slice() {
                [] => interner.intern(Type::Constant(Scalar::Nil)),
                [single] => self.type_of(ast, *single, &benv, interner),
                many => {
                    let elems: Vec<TypeId> = many
                        .iter()
                        .map(|&v| self.type_of(ast, v, &benv, interner))
                        .collect();
                    interner.intern(Type::Tuple(elems))
                }
            };
            arms.push(arm);
        }
        arms
    }

    /// `Narrowing.narrow_non_nil` (`narrowing.rb:112`) — the non-nil fragment
    /// of a type: `Constant(nil)` and `Nominal[NilClass]` narrow to `bot`
    /// (which `Algebra::join` drops out of a union), a `Union` distributes,
    /// and every other shape — `Top`, `Dynamic`, `Singleton`, `Tuple`,
    /// `HashShape`, `Bot` — is its own non-nil fragment. Used by the
    /// `safe_navigation_call_type` port in [`Self::type_block_call`] and in
    /// the block-less call path (`expr_type.rs`'s `Node::Call` arm).
    pub(crate) fn narrow_non_nil(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty).clone() {
            Type::Constant(Scalar::Nil) => interner.intern(Type::Bottom),
            Type::Nominal { class, .. }
                if self.index.class_name_for_id(class) == Some("NilClass") =>
            {
                interner.intern(Type::Bottom)
            }
            Type::Union(members) => {
                let kept: Vec<TypeId> = members
                    .into_iter()
                    .map(|m| self.narrow_non_nil(m, interner))
                    .collect();
                kept.into_iter()
                    .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                    .unwrap_or_else(|| interner.intern(Type::Bottom))
            }
            _ => ty,
        }
    }

    /// The `self` a `tap` / `then` / `yield_self` block's first positional
    /// binds — the reference's `extract_block_param_types` self slot
    /// (`rbs_dispatch.rb:1617`): `Nominal[class_name]`, upgraded to
    /// `Nominal[class_name, *receiver_args]` when the `SelfSubstitute`
    /// keep-verdict holds — which for these three non-mutating names reduces
    /// to "the receiver's own type args are non-empty and not every one
    /// deep-widens to `Dynamic[top]`". The slot is NEVER the value-pinned
    /// carrier: `receiver_descriptor` projects a `Constant` to its class's
    /// raw nominal (`1.tap { |a| }` reads `a` as `Integer`, `nil` as
    /// `NilClass`, `"ab"` as `String`, `:a` as `Symbol`, `true` as
    /// `TrueClass`, `1.5` as `Float`), a `Tuple` / `HashShape` projects to
    /// `Array` / `Hash` applied to its OWN unions — constants KEPT, so
    /// `[1, 2]` → `Array[1 | 2]` and `{a: 1}` → `Hash[:a, 1]` — and a
    /// `Singleton` receiver stays `Singleton` (`String.tap`). A `Refined` /
    /// `Difference` / `Dynamic` unwraps to its base / static facet, the
    /// substitute's `Dynamic` re-wrap being verdict-only (the built
    /// `self_type` is the plain `nominal_of(class_name, type_args: …)`).
    ///
    /// A `Union` receiver answers the member-wise self type only when EVERY
    /// member's probe agrees — `probe_block_param_types_union`'s all-equal
    /// rule — so `[1] | [2]` or `[1, 2] | nil` produces the empty probe and
    /// the slot defaults to `Dynamic[top]`. Anything the descriptor does not
    /// project declines the same way.
    pub(crate) fn block_self_type(&self, recv_ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(recv_ty).clone() {
            Type::Union(members) => {
                let mut selves = members
                    .iter()
                    .map(|&m| self.block_self_member_type(m, interner));
                let Some(first) = selves.next() else {
                    return interner.untyped();
                };
                if selves.all(|t| t == first) {
                    first
                } else {
                    interner.untyped()
                }
            }
            _ => self.block_self_member_type(recv_ty, interner),
        }
    }

    /// One member of [`Self::block_self_type`] — `receiver_descriptor`'s
    /// `(class_name, kind, receiver_args)` triple plus the `SelfSubstitute`
    /// keep-verdict, reduced for the always-non-mutating
    /// `tap`/`then`/`yield_self` names (none is a `KNOWN_MUTATORS` /
    /// `ARRAY_MUTATORS` / `HASH_MUTATORS` entry, none ends `!`, so
    /// `preserves_type_args?` holds and the verdict is `projected_self`'s).
    fn block_self_member_type(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        self.block_self_member_type_with_gradual(ty, interner, false)
    }

    fn block_self_member_type_with_gradual(
        &self,
        ty: TypeId,
        interner: &mut Interner,
        gradual: bool,
    ) -> TypeId {
        let (class, singleton, receiver_args) = match interner.get(ty).clone() {
            Type::Nominal { class, args } => (class, false, args),
            Type::Singleton(class) => (class, true, Vec::new()),
            Type::Tuple(elems) => {
                let Some(class) = self.index.class_id("Array") else {
                    return interner.untyped();
                };
                // `tuple_type_args` — `[union(*elements)]`, pins kept.
                let args = if elems.is_empty() {
                    Vec::new()
                } else {
                    vec![elems
                        .into_iter()
                        .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                        .expect("non-empty tuple")]
                };
                (class, false, args)
            }
            Type::HashShape(members, open) => {
                let Some(class) = self.index.class_id("Hash") else {
                    return interner.untyped();
                };
                // `hash_shape_type_args` — `[union(constant keys),
                // union(values)]`, with a `Dynamic[top]` arm on BOTH sides
                // for an open shape's unseen pairs.
                let args = if members.is_empty() {
                    Vec::new()
                } else {
                    let mut keys: Vec<TypeId> = Vec::with_capacity(members.len() + 1);
                    for m in &members {
                        keys.push(match shape_key_to_scalar(&m.key) {
                            Some(s) => interner.intern(Type::Constant(s)),
                            None => interner.untyped(),
                        });
                    }
                    let mut vals: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                    if open {
                        let u = interner.untyped();
                        keys.push(u);
                        vals.push(u);
                    }
                    vec![
                        rigor_types::Algebra::union(interner, &keys),
                        rigor_types::Algebra::union(interner, &vals),
                    ]
                };
                (class, false, args)
            }
            Type::Constant(_) | Type::IntegerRange { .. } | Type::FloatRange(_) => {
                // `value.class.name` — the descriptor hands a Constant /
                // bounded-number receiver its class's RAW nominal.
                let Some(class) = self
                    .index
                    .class_name_of(interner, ty)
                    .and_then(|name| self.index.class_id(name))
                else {
                    return interner.untyped();
                };
                (class, false, Vec::new())
            }
            Type::DataInstance { class, .. } => (class, false, Vec::new()),
            // The descriptor recurses through the wrapper to the base /
            // static facet; `SelfSubstitute`'s matching arms do the same for
            // the verdict, and the built `self_type` is the plain nominal.
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                return self.block_self_member_type_with_gradual(base, interner, gradual);
            }
            Type::Dynamic(facet) => {
                return self.block_self_member_type_with_gradual(facet, interner, true);
            }
            _ => return interner.untyped(),
        };
        if singleton {
            // `kind == :singleton` → `singleton_of(class_name)`; no
            // `SelfSubstitute` arm matches a `Singleton` receiver.
            return interner.intern(Type::Singleton(class));
        }
        // `SelfSubstitute.for` on a non-mutating name: nil when the args are
        // empty (`return nil if receiver_args.empty?`) and when EVERY arg
        // deep-widens to `Dynamic[top]` (`projected_self`'s bail). Under
        // `gradual:` (a `Dynamic` receiver) the substitute is truthy even
        // with every arg untyped, so the block path keeps the receiver's own
        // args (#4031: `xs.tap { |y| }` binds `Array[Dynamic[top]]`).
        let keep = (gradual && !receiver_args.is_empty())
            || receiver_args
                .iter()
                .any(|&a| self.self_substitute_arg_informative(a, interner));
        interner.intern(Type::Nominal {
            class,
            args: if keep { receiver_args } else { Vec::new() },
        })
    }

    /// `!untyped?(deep_widen(arg))` — `projected_self`'s informativeness
    /// test. `deep_widen` produces `Dynamic[top]` only from a `Dynamic` arg
    /// whose facet is — or unions a member that deep-widens to — `Top`;
    /// every other shape maps to a non-Dynamic carrier and so counts as
    /// informative (`Array[top]` keeps its `Top` arg: `widen_value_pinned`
    /// leaves `Top` untouched and `untyped?` reads `Dynamic`, not `Top`).
    fn self_substitute_arg_informative(&self, arg: TypeId, interner: &Interner) -> bool {
        let Type::Dynamic(facet) = interner.get(arg) else {
            return true;
        };
        !Self::deep_widen_is_top(*facet, interner)
    }

    /// `deep_widen(ty) == Top` — `Top` survives `widen_value_pinned`
    /// unchanged and a union absorbs to `Top` when any member widens there;
    /// a `Dynamic` facet re-wraps (`Dynamic[…]` is never bare `Top`).
    fn deep_widen_is_top(ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Top => true,
            Type::Union(members) => members
                .iter()
                .any(|&m| Self::deep_widen_is_top(m, interner)),
            _ => false,
        }
    }

    /// The env a statement at `offset` inside the block actually runs under:
    /// the caller's `env` overlaid with the block's own top-level
    /// `LocalVariableWrite`s that precede it — `y = "s"; break y` contributes
    /// `"s"`, matching the reference's "typed in the scope that actually
    /// reaches it". A write the flat overlay can't see (inside an `if`, a
    /// `begin`, a nested carrier) leaves the read to the outer env — the same
    /// Dynamic a miss yields everywhere else, never a wrong type.
    ///
    /// Every block parameter name is REMOVED first: `|v|` redeclares `v`
    /// inside the block, so an outer local by the same name must not leak
    /// into arm typing — `v = "s"; [1].tap { |v| break v }` contributes the
    /// receiver type, not `"s"` (the reference's `BlockParameterBinder` opens
    /// a fresh scope for the parameter list). The params `tap`/`then`/
    /// `yield_self` feed — a `yield self` — are then bound: the first
    /// positional (`|v|`, `|v = 1|`, `it`, `_1`) gets the receiver's
    /// SELF-TYPE ([`Self::block_self_type`] — a nominal of its class, never
    /// the value-pinned carrier) and `*rest` binds `Array`. Destructured `|(v, w)|` names stay unbound:
    /// the reference's `MultiTargetBinder`
    /// DOES project a Tuple receiver element-wise, but every destructure slot
    /// bound from a nominal `Array[T]` — the shape a `tap` receiver actually
    /// reaches the binder as — is reported OPTIMISTIC (issue #1093's
    /// short-array pad), and an optimistic slot declines diagnostics wherever
    /// it flows. Unbound ⇒ `Dynamic[top]` reproduces the observable
    /// diagnostics exactly: probe `[1, 2].tap { |(f, w)| break f }; x.upcase`
    /// is silent in the reference while a concrete `1` binding would fire.
    /// `**kw` binds `Hash` and `&blk` binds `Proc` — the reference's nominal
    /// answers for both. Plain keywords and `|;local|` declarations stay
    /// unbound — the reference leaves them `Dynamic[top]` too (a `|;local|`
    /// is bound nowhere, not even to `nil`).
    ///
    /// ## Auto-splat (`BlockAutoSplat`, upstream #1116/#1093)
    ///
    /// When the parameter list is one CRuby spreads a lone array argument
    /// across (`ParameterShape.splats?` — a required/post positional, or two
    /// optionals, except a bare `|a|`) AND the receiver carries an array
    /// member, the positions bind from [`Self::block_splat_table`] instead:
    /// `[1, 2].tap { |v, w| break v }` reads `v` as the array's element type
    /// (`1 | 2`), not the whole `[1, 2]`. The element type the port binds is
    /// the JOIN of a Tuple's members — the reference reaches the same shape
    /// because its array literal is `Array[1 | 2]`, whose slots all take the
    /// `1 | 2` element. Optimistic-slot bookkeeping does not port: the
    /// observable answer it produces — `x = 1 | 2` declining the union rule
    /// as a same-class join — the port's own union check already makes.
    #[allow(clippy::too_many_arguments)]
    fn block_entry_env(
        &self,
        ast: &LoweredAst,
        block_body: &[NodeId],
        offset: usize,
        block_params: &[(String, BlockParamKind)],
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeEnv {
        let mut benv = env.clone();
        // `ParameterShape.splats?` — the parameter-shape counts CRuby's
        // `setup_parameters_complex` spreads on: `required + post > 0`, or
        // more than one optional, minus the ambiguous `|a|` case. `Other`
        // names are non-first destructure members; each contiguous group
        // holds one positional slot (adjacent groups merge harmlessly — an
        // undercount there can never produce the `mandatory == 1` boundary
        // case the gate distinguishes).
        let (mut required, mut optional, mut post, mut rest) = (0usize, 0usize, 0usize, false);
        let mut counted_destructure = false;
        let mut in_other_group = false;
        for (_, kind) in block_params {
            match kind {
                BlockParamKind::SelfArg | BlockParamKind::RequiredArg => {
                    required += 1;
                    in_other_group = false;
                }
                BlockParamKind::DestructuredSelfArg => {
                    if !counted_destructure {
                        required += 1;
                        counted_destructure = true;
                    }
                    in_other_group = true;
                }
                BlockParamKind::SelfOpt | BlockParamKind::OptionalArg => {
                    optional += 1;
                    in_other_group = false;
                }
                BlockParamKind::PostArg => {
                    post += 1;
                    in_other_group = false;
                }
                BlockParamKind::Other => {
                    if !in_other_group {
                        required += 1;
                    }
                    in_other_group = true;
                }
                BlockParamKind::Rest | BlockParamKind::ImplicitRest => {
                    rest = true;
                    in_other_group = false;
                }
                BlockParamKind::Keyword
                | BlockParamKind::KwRest
                | BlockParamKind::Block
                | BlockParamKind::Local => {
                    in_other_group = false;
                }
            }
        }
        let mandatory = required + post;
        let splats = (mandatory > 0 || optional > 1) && !(mandatory == 1 && optional == 0 && !rest);
        // The `yield self` value the three catalogued methods hand the block
        // is the reference's `self_type` — `Nominal[class]` (plus the
        // receiver's own type args when `SelfSubstitute` keeps them), never
        // the value-pinned carrier — and it is also the auto-splat carrier:
        // `BlockAutoSplat.for` reads `expected_param_types[0]`, the projected
        // `Array[1 | 2]`, so a splatted slot keeps its pinned element
        // constants.
        let self_ty = self.block_self_type(recv_ty, interner);
        let splat = if splats {
            self.block_splat_table(self_ty, interner)
        } else {
            None
        };
        for (name, kind) in block_params {
            benv.remove(name.as_str());
            let bound = match kind {
                BlockParamKind::SelfArg | BlockParamKind::SelfOpt => {
                    Some(match &splat {
                        // A splatted optional slot takes `Dynamic[top]`; a
                        // required/first-required slot takes the carrier's
                        // element; no splat keeps the whole `self` type.
                        None => self_ty,
                        Some((slot, _)) if matches!(kind, BlockParamKind::SelfArg) => *slot,
                        Some(_) => interner.untyped(),
                    })
                }
                BlockParamKind::RequiredArg | BlockParamKind::PostArg => {
                    splat.map(|(slot, _)| slot)
                }
                BlockParamKind::OptionalArg => splat.map(|_| interner.untyped()),
                // Destructured names hide the outer name but bind no type —
                // see the doc comment above for why the reference's
                // optimistic Array-slot read declines either way.
                BlockParamKind::DestructuredSelfArg
                | BlockParamKind::Other
                | BlockParamKind::Keyword
                | BlockParamKind::Local
                | BlockParamKind::ImplicitRest => None,
                BlockParamKind::Rest => Some(match &splat {
                    Some((_, rest_elem)) => self
                        .index
                        .class_id("Array")
                        .map(|class| {
                            interner.intern(Type::Nominal { class, args: vec![*rest_elem] })
                        })
                        .unwrap_or_else(|| self.nominal_or_untyped("Array", interner)),
                    None => self.nominal_or_untyped("Array", interner),
                }),
                BlockParamKind::KwRest => Some(self.nominal_or_untyped("Hash", interner)),
                BlockParamKind::Block => Some(self.nominal_or_untyped("Proc", interner)),
            };
            if let Some(ty) = bound {
                benv.insert(Rc::from(name.as_str()), ty);
            }
        }
        for &id in block_body {
            let Node::LocalVariableWrite { name, value, span, .. } = ast.get(id) else {
                continue;
            };
            if span.1 <= offset {
                let vty = self.type_of(ast, *value, &benv, interner);
                benv.insert(Rc::from(name.as_str()), vty);
            }
        }
        benv
    }

    /// `BlockAutoSplat.for` (`block_auto_splat.rb`) over the port's type
    /// shapes: the `(positional, rest-element)` pair a splatted block binds
    /// when the one yielded value decomposes, or `None` when no receiver
    /// member is an array carrier — a lone non-array carrier leaves the
    /// declared binding alone (the first positional takes the whole value).
    ///
    /// Member arms (`arm_of`): a `Tuple` and an `Array[T]` both fill the
    /// fixed positions with their element — for a `Tuple` the port joins the
    /// members, matching the reference where an array literal types
    /// `Array[1 | 2]` (a real per-position `Tuple` carrier is the one case
    /// the join over-approximates, and only ever toward silence). An OPAQUE
    /// carrier — a raw `Array`, an `Array[untyped]`/`Array[top]`, a
    /// `Refined`/`Difference` over either, or a `Dynamic` over any array —
    /// fills the positions with `Dynamic[top]`. A `nil` member contributes
    /// `nil`, which drops out of any position a firm member fills (the
    /// reference's cross-member softening). Every other member fills the
    /// positions with `Dynamic[top]` but does not license the spread on its
    /// own.
    ///
    /// The `rest` element is the member's element type only when EVERY
    /// member supplies one (a sole `Array[T]`); the reference's named-rest
    /// default `Array[Dynamic[top]]` stands otherwise.
    fn block_splat_table(&self, recv_ty: TypeId, interner: &mut Interner) -> Option<(TypeId, TypeId)> {
        let members: Vec<TypeId> = match interner.get(recv_ty).clone() {
            Type::Union(m) => m,
            _ => vec![recv_ty],
        };
        let arms: Vec<SplatArm> = members
            .iter()
            .map(|&m| self.splat_member_arm(m, interner))
            .collect();
        // `arms_of` — the spread needs at least one Tuple / Array / opaque
        // carrier; a union of non-array members leaves the binding alone.
        if !arms
            .iter()
            .any(|a| matches!(a, SplatArm::Elem(..) | SplatArm::Opaque))
        {
            return None;
        }
        let slot = if arms
            .iter()
            .any(|a| matches!(a, SplatArm::Opaque | SplatArm::Unknown))
        {
            interner.untyped()
        } else {
            let firm: Vec<TypeId> = arms
                .iter()
                .filter_map(|a| match a {
                    SplatArm::Elem(t, _) => Some(*t),
                    _ => None,
                })
                .collect();
            firm.into_iter()
                .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                .unwrap_or_else(|| interner.intern(Type::Constant(Scalar::Nil)))
        };
        // `join`'s named-rest rule: only when every member supplies one;
        // otherwise the binder's `Array[Dynamic[top]]` default stands.
        let rest_elems: Vec<TypeId> = arms
            .iter()
            .filter_map(|a| match a {
                SplatArm::Elem(_, Some(r)) => Some(*r),
                _ => None,
            })
            .collect();
        let rest_elem = if rest_elems.len() == arms.len() && !arms.is_empty() {
            rest_elems
                .into_iter()
                .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                .expect("non-empty")
        } else {
            interner.untyped()
        };
        Some((slot, rest_elem))
    }

    /// `arm_of` — one union member's auto-splat arm.
    fn splat_member_arm(&self, ty: TypeId, interner: &mut Interner) -> SplatArm {
        match interner.get(ty).clone() {
            // A Tuple's port element is the join of its members — the shape
            // the reference's `Array[union]` literal yields on every slot.
            Type::Tuple(elems) => {
                let slot = elems
                    .into_iter()
                    .reduce(|a, b| rigor_types::Algebra::join(interner, a, b))
                    .unwrap_or_else(|| interner.untyped());
                SplatArm::Elem(slot, None)
            }
            Type::Nominal { class, args }
                if self.index.class_name_for_id(class) == Some("Array") =>
            {
                match args.as_slice() {
                    // `array_element_type` declines an untyped / top element —
                    // that carrier is OPAQUE, not `Elem(untyped)`.
                    [t] => match interner.get(*t) {
                        Type::Dynamic(_) | Type::Top => SplatArm::Opaque,
                        _ => SplatArm::Elem(*t, Some(*t)),
                    },
                    _ => SplatArm::Opaque,
                }
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.splat_member_arm(base, interner)
            }
            // `opaque_array_carrier?` — a `Dynamic` over ANY array carrier is
            // opaque; over anything else it is just an unknown member.
            Type::Dynamic(facet) => {
                let members: Vec<TypeId> = match interner.get(facet).clone() {
                    Type::Union(m) => m,
                    _ => vec![facet],
                };
                let array_facet = members.iter().any(|&m| {
                    matches!(
                        self.splat_member_arm(m, interner),
                        SplatArm::Elem(..) | SplatArm::Opaque
                    )
                });
                if array_facet {
                    SplatArm::Opaque
                } else {
                    SplatArm::Unknown
                }
            }
            Type::Constant(Scalar::Nil) => SplatArm::Nilish,
            _ => SplatArm::Unknown,
        }
    }

    /// Whether `span` sits inside an `if`/`unless` branch the analysis proves
    /// unreachable — the syntactic mirror of the reference's sink, which
    /// evaluates `break "s" if false`'s branch never. Two predicate shapes
    /// prove a dead branch:
    ///
    /// - **Literal predicates** — the `flow.unreachable-branch` rule's own
    ///   literal set (`TRUTHY_LITERAL_NODES` / `FALSEY_LITERAL_NODES`):
    ///   `true`, integer, float, string and symbol literals are always truthy
    ///   (a regex literal is too, but it has no owned node here and declines);
    ///   `false` and `nil` are always falsey.
    /// - **Any predicate expression that evaluates to a `Constant` scalar** —
    ///   the arm-collecting pass is the reference's `StatementEvaluator`
    ///   under a break-value sink, NOT the literal-only
    ///   `flow.unreachable-branch` rule: the evaluator types `if P` itself
    ///   and never enters a branch whose `P` folds to a known truthy/falsey
    ///   constant. A bare local read pinned `a = nil` decides `if a`, and so
    ///   does a tuple fold — `v = [1]; break "s" if v.empty?` never collects
    ///   the arm because `[1].empty?` evaluates to `Constant(false)` in both
    ///   engines (probe row: the reference types the call `Array[Integer]`,
    ///   not the `Array[Integer] | "s"` a kept arm would union).
    ///
    /// `unless` swaps the branches: `unless false`'s `then` RUNS.
    /// The replacement type for a `break` the flat overlay would type from a
    /// stale `nil`, or `None` when the operand can be typed normally.
    ///
    /// A bare local read of a nested-written name, a local read inside a
    /// larger operand (`break w ? 1 : nil`), or a local read in a predicate
    /// that guards the arm (`if w then break 1 else break nil end`) all read
    /// the old `nil` (rigor-rs#1395). Those arms are `Dynamic`. When every
    /// write of that bare local is a truthy literal, the arm is a truthy
    /// marker instead: the reference's join is truthy, and `Dynamic` would
    /// make a later condition keep a nil arm.
    fn stale_break_replacement(
        &self,
        ast: &LoweredAst,
        jump: &BlockJump,
        block_body: &[NodeId],
        block_span: Option<rigor_parse::Span>,
        nested_writes: &HashSet<String>,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let bare = match jump.values.as_slice() {
            [single] => match ast.get(*single) {
                Node::LocalVariableRead { name, .. } => Some(name.clone()),
                _ => None,
            },
            _ => None,
        };
        let bare_stale = bare.as_ref().is_some_and(|name| {
            nested_writes.contains(name)
                || block_body.iter().any(|&id| {
                    let stmt = ast.get(id);
                    stmt.span().1 <= jump.span.0
                        && matches!(
                            stmt,
                            Node::If { .. }
                                | Node::Case { .. }
                                | Node::Loop { .. }
                                | Node::BeginRescue { .. }
                                | Node::Logical { .. }
                                | Node::Return { .. }
                                | Node::Statements {
                                    kind: StatementsKind::Jump(_),
                                    ..
                                }
                                | Node::Other { jump: Some(_), .. }
                        )
                })
        });
        let operand_stale = jump.values.iter().any(|&value| {
            self.span_reads_nested_local(ast, ast.get(value).span(), nested_writes)
        });
        let predicate_stale = self.enclosing_predicate_reads_stale(ast, jump.span, nested_writes);
        if !bare_stale && !operand_stale && !predicate_stale {
            return None;
        }
        if let Some(name) = bare.as_deref() {
            if block_span.is_some_and(|span| {
                self.local_writes_all_truthy_literals(ast, span, name)
            }) {
                let base = interner.untyped();
                return Some(interner.intern(Type::Refined {
                    base,
                    refinement: rigor_types::RefinementId::STATIC_TRUTHY,
                }));
            }
        }
        Some(interner.untyped())
    }

    fn span_reads_nested_local(
        &self,
        ast: &LoweredAst,
        span: rigor_parse::Span,
        nested_writes: &HashSet<String>,
    ) -> bool {
        ast.iter().any(|(_, node)| {
            let ns = node.span();
            ns.0 >= span.0
                && ns.1 <= span.1
                && matches!(
                    node,
                    Node::LocalVariableRead { name, .. } if nested_writes.contains(name)
                )
        })
    }

    fn enclosing_predicate_reads_stale(
        &self,
        ast: &LoweredAst,
        jump_span: rigor_parse::Span,
        nested_writes: &HashSet<String>,
    ) -> bool {
        ast.iter().any(|(_, node)| {
            let Node::If {
                predicate,
                then_body,
                else_body,
                ..
            } = node
            else {
                return false;
            };
            let in_body = |body: &[NodeId]| {
                body.iter().any(|&stmt| {
                    let ss = ast.get(stmt).span();
                    ss.0 <= jump_span.0 && jump_span.1 <= ss.1
                })
            };
            if !in_body(then_body) && !in_body(else_body) {
                return false;
            }
            self.span_reads_nested_local(ast, ast.get(*predicate).span(), nested_writes)
        })
    }

    /// Every write of `name` inside `span` is a truthy literal (`'a'`, `1`,
    /// `:s`, `true`). An op-write, a non-literal, or `nil`/`false`/`0` is not.
    fn local_writes_all_truthy_literals(
        &self,
        ast: &LoweredAst,
        span: rigor_parse::Span,
        name: &str,
    ) -> bool {
        let mut saw = false;
        for (_, node) in ast.iter() {
            let ns = node.span();
            if ns.0 < span.0 || span.1 < ns.1 {
                continue;
            }
            match node {
                Node::LocalVariableWrite { name: written, value, .. } if written == name => {
                    saw = true;
                    if !Self::truthy_literal(ast.get(*value)) {
                        return false;
                    }
                }
                Node::LocalVariableOpWrite { name: written, .. } if written == name => {
                    return false;
                }
                _ => {}
            }
        }
        saw
    }

    fn truthy_literal(node: &Node) -> bool {
        match node {
            Node::StringLit { .. } | Node::SymbolLit { .. } | Node::TrueLit { .. } => true,
            Node::IntegerLit { value, .. } => value.is_none_or(|n| n != 0),
            Node::FloatLit { value, .. } => *value != 0.0,
            _ => false,
        }
    }

    fn span_on_dead_branch(
        &self,
        ast: &LoweredAst,
        span: rigor_parse::Span,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        for (_, node) in ast.iter() {
            let Node::If { predicate, then_body, else_body, is_unless, .. } = node else {
                continue;
            };
            // Check containment BEFORE typing the predicate: a predicate may
            // itself hold the block call being typed (the review's stack
            // overflow: `y = 1 if ARGV.each { |v| break 1 if v }`), and typing
            // it would re-enter `block_call_result` → `block_break_arm_types`
            // → this scan forever.
            let in_body = |body: &[NodeId]| {
                body.iter().any(|&s| {
                    let ss = ast.get(s).span();
                    ss.0 <= span.0 && span.1 <= ss.1
                })
            };
            if !in_body(then_body) && !in_body(else_body) {
                continue;
            }
            let pred_ty = self.type_of(ast, *predicate, env, interner);
            let nominal_truth = match interner.get(pred_ty) {
                Type::Nominal { class, .. } => self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .map(|name| name != "NilClass" && name != "FalseClass"),
                _ => None,
            };
            let truthy = matches!(
                ast.get(*predicate),
                Node::TrueLit { .. }
                    | Node::IntegerLit { .. }
                    | Node::FloatLit { .. }
                    | Node::StringLit { .. }
                    | Node::SymbolLit { .. }
            ) || nominal_truth == Some(true)
                // A class/module object is always truthy (`unless Integer`).
                || matches!(interner.get(pred_ty), Type::Singleton(_))
                || matches!(
                    interner.get(pred_ty),
                    Type::Constant(
                        Scalar::Int(_) | Scalar::Float(_) | Scalar::Str(_) | Scalar::BrokenStr(_)
                            | Scalar::Sym(_) | Scalar::Bool(true)
                    )
                );
            let falsey = matches!(
                ast.get(*predicate),
                Node::FalseLit { .. } | Node::NilLit { .. }
            ) || nominal_truth == Some(false)
                || matches!(
                    interner.get(pred_ty),
                    Type::Constant(Scalar::Nil | Scalar::Bool(false))
                );
            let (then_dead, else_dead) = match (*is_unless, truthy, falsey) {
                // `if P`: a truthy literal kills `else`, a falsey one kills `then`.
                (false, true, false) => (false, true),
                (false, false, true) => (true, false),
                // `unless P`: the branches swap.
                (true, true, false) => (true, false),
                (true, false, true) => (false, true),
                _ => (false, false),
            };
            if !then_dead && !else_dead {
                continue;
            }
            if (then_dead && in_body(then_body)) || (else_dead && in_body(else_body)) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};

    #[test]
    fn block_jumps_keep_source_order_and_skip_retargeted_and_inert_jumps() {
        let source = br#"1.tap do
  [1].each { break :inner }
  -> { next :lambda }
  while unknown; break :loop; end
  defined?(break :inert)
  break 1, 2 if unknown
  next if unknown
  break :tail
end
1.tap { break :sibling }
"#;
        let ast = lower(&parse(source));
        let span = ast
            .iter()
            .find_map(|(_, node)| match node {
                Node::Call { method, block_span, .. } if method == "tap" => *block_span,
                _ => None,
            })
            .unwrap();
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let jumps = typer.block_level_jumps(&ast, span);
        let got: Vec<_> = jumps
            .iter()
            .map(|jump| (jump.kind, &source[jump.span.0..jump.span.1], jump.values.len()))
            .collect();
        assert_eq!(
            got,
            [
                (JumpKind::Break, b"break 1, 2".as_slice(), 2),
                (JumpKind::Next, b"next".as_slice(), 0),
                (JumpKind::Break, b"break :tail".as_slice(), 1),
            ],
        );
    }

    #[test]
    fn fold_write_gate_keeps_block_relative_inertness_and_receiver_containment() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        for (source, declines) in [
            ("[1].map { |x| defined?(x += 1); x }", false),
            ("def f; yield([1].map { |x| x += 1; x }); end", true),
            ("[1].map { |x| [].push(x); x }", false),
            ("[1].map { |x| x[0].push(1); x }", true),
            ("[1].map { |x| x.foo = 1; x }", true),
            ("[1].map { |x| x == 1; x }", false),
            ("[1].map { |x| def f; y = 1; end; x }", true),
        ] {
            let ast = lower(&parse(source.as_bytes()));
            let (span, body, locals) = ast
                .iter()
                .find_map(|(_, node)| match node {
                    Node::Call { method, block_span: Some(span), block_body, block_locals, .. }
                        if method == "map" =>
                    {
                        Some((*span, block_body, block_locals))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no literal map block in {source}"));
            assert_eq!(
                typer.fold_body_has_unmodelled_write(&ast, body, span, locals, &TypeEnv::new()),
                declines,
                "{source}",
            );
        }
    }
}
