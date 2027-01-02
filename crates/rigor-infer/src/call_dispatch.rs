//! Call dispatch: typing a block-less method call ([`Typer::type_call`]) —
//! `X.new` instances, literal folding, and the RBS return lookup (singleton
//! and object-constant receivers included), with its untyped-argument and
//! bare-nominal-join declines and in-source parameter bounds.

use rigor_index::{OverloadSignature, RbsConstantShape, RetainedParamType};
use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_parse::object_effects_tables::{
    COLLECTION_ADDERS, CONSTANT_SELF_RETURNERS, ELEMENT_ADDERS, TYPE_PRESERVING_MUTATORS,
};
use rigor_types::{Interner, RefinementId, Scalar, Type, TypeId};

use crate::{folding, DefKind, ParamBoundReturn, TypeEnv, Typer};

/// The reference `TopLevelDef.explicit_receiver_verdict` three-way answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExplicitReceiverVerdict {
    Answers,
    MayAnswer,
    Never,
}

/// The index's private `overload_arity_admits`, copied so finding 4 can
/// admit a call without a new public API on the owned RBS module.
fn overload_arity_admits(ov: &OverloadSignature, n: usize) -> bool {
    let min = ov.required_positionals.len() + usize::from(ov.has_trailing_positionals);
    n >= min && (ov.has_rest_positionals || n <= min + ov.optional_positionals.len())
}

impl<'i> Typer<'i> {
    /// Type a method call with a receiver, running the conservative head of the
    /// dispatch cascade (ADR-0023):
    ///
    /// 1. **Constant folding** (ADR-0008 Rust core): if the receiver types to a
    ///    value-pinned `Constant(scalar)` and [`folding::fold`] yields a result,
    ///    return that pinned `Constant`.
    /// 2. **RBS-ish return resolution**: else resolve the receiver's class via
    ///    the index and look up [`rigor_index::method_return`]; intern the
    ///    result as a `Nominal { class }` so the *next* call in a chain can be
    ///    typed (and a typo on it flagged).
    /// 3. **Fallback**: otherwise `Dynamic[top]` — silence over a guess.
    ///
    // TODO(spec): tier-2 shape dispatch, tier-4 in-source bodies, argument
    // contracts, the Ruby sidecar for non-Rust-foldable calls (ADR-0008/0023).
    // too_many_arguments: the call context (receiver, args and their
    // plain-positional flag, env, interner) is one logical bundle.
    // `receiver_override`: the `safe_navigation_call_type` port substitutes
    // the nil-stripped fragment for the receiver TYPE the dispatch reads
    // (node-keyed gates still see the call's own receiver node), exactly the
    // reference's `call_dispatch_type_for(node, receiver_override:)`
    // (`expression_typer.rb:2132`). `None` on every other path.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn type_call(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_literal_empty_double_splat_tail: bool,
        args_unknown_correspondence: bool,
        splat_operands: &[(usize, NodeId)],
        has_block: bool,
        env: &TypeEnv,
        interner: &mut Interner,
        receiver_override: Option<TypeId>,
    ) -> TypeId {
        self.type_call_impl(
            ast,
            receiver,
            method,
            args,
            args_plain_positional,
            args_static_kwhash_tail,
            args_literal_empty_double_splat_tail,
            args_unknown_correspondence,
            splat_operands,
            has_block,
            env,
            interner,
            receiver_override,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn type_call_impl(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_literal_empty_double_splat_tail: bool,
        args_unknown_correspondence: bool,
        splat_operands: &[(usize, NodeId)],
        has_block: bool,
        env: &TypeEnv,
        interner: &mut Interner,
        receiver_override: Option<TypeId>,
        allow_literal_send: bool,
    ) -> TypeId {
        if allow_literal_send && !has_block {
            if let Some(ty) = self.literal_send_type(
                ast,
                receiver,
                method,
                args,
                args_plain_positional,
                args_static_kwhash_tail,
                args_literal_empty_double_splat_tail,
                args_unknown_correspondence,
                env,
                interner,
                receiver_override,
            ) {
                return ty;
            }
        }
        // Even an empty block changes the selected overload of `ENV.fetch`.
        if !has_block && args_plain_positional && receiver_override.is_none() {
            if let Some(ty) =
                self.constant_receiver_rbs_return(ast, receiver, method, args.len(), env, interner)
            {
                return ty;
            }
        }
        let ty = self.type_call_declines(
            ast,
            receiver,
            method,
            args,
            args_plain_positional,
            args_static_kwhash_tail,
            args_literal_empty_double_splat_tail,
            args_unknown_correspondence,
            splat_operands,
            env,
            interner,
            true,
            receiver_override,
        );
        self.decline_fold_gap(ast, receiver, env, ty, interner)
    }

    /// The reference's `CallLadder::LiteralSend` rung (`literal_send.rb`):
    /// `recv.send(:name, …)` / `__send__` / `public_send` with a literal
    /// Symbol first argument and no block types as `recv.name(…)`. A `send`
    /// whose receiver's own `send` is not genuine `Kernel#send`
    /// (`GenuineSend.type?`) is called as the project `send` body instead
    /// (`own_send_type`). Declines a non-literal selector, a block, a splat /
    /// forwarded argument, or a call whose own-send inference declines.
    #[allow(clippy::too_many_arguments)]
    fn literal_send_type(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_literal_empty_double_splat_tail: bool,
        args_unknown_correspondence: bool,
        env: &TypeEnv,
        interner: &mut Interner,
        receiver_override: Option<TypeId>,
    ) -> Option<TypeId> {
        if !matches!(method, "send" | "__send__" | "public_send") {
            return None;
        }
        // The reference declines a `SplatNode` / `ForwardingArgumentsNode`
        // anywhere in the argument list. The port's flag also covers a
        // trailing `**kw`; declining that too is the safe side.
        if args_unknown_correspondence {
            return None;
        }
        let &first = args.first()?;
        let inner_name = match ast.get(first) {
            Node::SymbolLit { value, .. } => value.clone(),
            _ => return None,
        };
        let recv_ty = receiver_override.unwrap_or_else(|| {
            self.self_receiver_type(ast, receiver, interner)
                .or_else(|| self.project_constant_receiver_singleton_type(ast, receiver, interner))
                .unwrap_or_else(|| self.type_of(ast, receiver, env, interner))
        });
        if method == "send" {
            if let Some(name) = self.project_constant_receiver(ast, receiver) {
                if !self.genuine_send_class_side(&name, true) {
                    return self.own_send_singleton_type(
                        ast,
                        &name,
                        args,
                        args_plain_positional,
                        args_static_kwhash_tail,
                        args_literal_empty_double_splat_tail,
                        env,
                        interner,
                    );
                }
            } else if !self.genuine_send_type(recv_ty, interner) {
                return self.own_send_type(
                    ast,
                    recv_ty,
                    args,
                    args_plain_positional,
                    args_static_kwhash_tail,
                    env,
                    interner,
                );
            }
        }
        let rest = &args[1..];
        // The reference `CallLadder::LiteralSend` asks `TopLevelDef.try_call`
        // for the target ahead of the dispatcher (and ahead of
        // `OverridingDef`, which the port reaches through `type_call_impl`):
        // an explicit-receiver `send` / `__send__` target reaches the
        // project's top-level `def` (#3970); `public_send` cannot reach the
        // private `Object` method and stays out.
        let nested_sender = (inner_name == "send"
            || inner_name == "__send__"
            || inner_name == "public_send")
            && !rest.is_empty();
        if (method == "send" || method == "__send__") && !nested_sender {
            if let Some(ty) = self.explicit_send_toplevel_def_type(
                &inner_name,
                recv_ty,
                rest.len(),
                interner,
            ) {
                return Some(ty);
            }
        }
        let ty = self.type_call_impl(
            ast,
            receiver,
            &inner_name,
            rest,
            args_plain_positional,
            args_static_kwhash_tail,
            args_literal_empty_double_splat_tail,
            false,
            &[],
            false,
            env,
            interner,
            receiver_override,
            false,
        );
        Some(ty)
    }

    /// The project class/module constant receiver as `Singleton[C]`, for the
    /// explicit-send top-level-def veto. `type_of` leaves a source-only
    /// constant untyped, but the reference types `C.send(:m)`'s receiver as
    /// `Singleton[C]` and judges its singleton chain.
    fn project_constant_receiver_singleton_type(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let name = self.project_constant_receiver(ast, receiver)?;
        let class_id = self
            .index
            .class_id(&name)
            .or_else(|| self.source.class_id(&name))?;
        Some(interner.intern(Type::Singleton(class_id)))
    }

    /// The reference `CallLadder::TopLevelDef.try_call` for an explicit-
    /// receiver `send` / `__send__` target (`explicit_send_target?`): the
    /// raw project-wide top-level-def table, then the explicit-send receiver
    /// veto. `None` declines to the ordinary ladder; `Some(ty)` answers the
    /// target (`Dynamic[top]` when the bind cannot be folded here).
    fn explicit_send_toplevel_def_type(
        &self,
        method_name: &str,
        receiver_ty: TypeId,
        arg_count: usize,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !self.source.is_project_toplevel_def(method_name) {
            return None;
        }
        match self.explicit_receiver_verdict(receiver_ty, method_name, interner) {
            ExplicitReceiverVerdict::Answers => None,
            ExplicitReceiverVerdict::MayAnswer => Some(interner.untyped()),
            ExplicitReceiverVerdict::Never => {
                Some(self.toplevel_def_send_answer(method_name, arg_count, interner))
            }
        }
    }

    /// The reference `TopLevelDef.try_call` implicit-self entry for a literal
    /// `send` / `__send__` / `public_send` target: the confidence-gated
    /// top-level-def bind with `binding_veto`'s implicit arm. `None` declines
    /// to the ordinary path; `Some(ty)` answers the target.
    fn implicit_send_toplevel_def_type(
        &self,
        ast: &LoweredAst,
        site: rigor_parse::Span,
        method_name: &str,
        arg_count: usize,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !self.source.is_project_toplevel_def(method_name) {
            return None;
        }
        if self.self_answers(ast, site, method_name) {
            return None;
        }
        // The port's conservative stand-in for the reference's #316 opaque
        // block-self gate: decline inside a literal block.
        if self.inside_block(ast, site) {
            return None;
        }
        if let crate::dead::CallSelf::Instance(qual) = self.call_self(ast, site) {
            if !qual.is_empty() && self.object_unreachable(&qual) {
                return Some(interner.untyped());
            }
        }
        Some(self.toplevel_def_send_answer(method_name, arg_count, interner))
    }

    /// The bound top-level def's answer for a send target: the literal-tail
    /// fold when it hits, else `Dynamic[top]` (the reference's `try_call`
    /// shadow: a bound def never falls through to the dispatcher/RBS tiers).
    fn toplevel_def_send_answer(
        &self,
        method_name: &str,
        arg_count: usize,
        interner: &mut Interner,
    ) -> TypeId {
        match self.source.toplevel_def_literal(method_name, arg_count) {
            Some(scalar) => interner.intern(Type::Constant(scalar)),
            None => interner.untyped(),
        }
    }

    /// The implicit-self literal-send entry (`LiteralSend.try_call` for a
    /// receiverless `send(:name, …)`): the literal selector and the target's
    /// top-level-def rung. A non-literal selector, a splat/forwarded argument,
    /// a block, or a non-genuine own `send` declines.
    pub(crate) fn implicit_literal_send_target_type(
        &self,
        ast: &LoweredAst,
        site: rigor_parse::Span,
        outer_method: &str,
        args: &[NodeId],
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !(outer_method == "send" || outer_method == "__send__" || outer_method == "public_send") {
            return None;
        }
        let &first = args.first()?;
        let inner_name = match ast.get(first) {
            Node::SymbolLit { value, .. } => value.as_str(),
            _ => return None,
        };
        let rest = &args[1..];
        if rest
            .iter()
            .any(|&a| matches!(ast.get(a), Node::Other { .. } | Node::Statements { .. }))
        {
            return None;
        }
        if outer_method == "send" && !self.implicit_self_genuine_send(ast, site) {
            return None;
        }
        self.implicit_send_toplevel_def_type(ast, site, inner_name, rest.len(), interner)
    }

    /// `GenuineSend.type?` for an implicit-self call's receiver: the scope's
    /// `self_type` (or `Nominal[Object]` at top level) reaches `Kernel#send`
    /// rather than a project-defined `send`.
    fn implicit_self_genuine_send(&self, ast: &LoweredAst, site: rigor_parse::Span) -> bool {
        match self.call_self(ast, site) {
            crate::dead::CallSelf::Instance(q) if !q.is_empty() => {
                self.genuine_send_class_side(&q, false)
            }
            crate::dead::CallSelf::Singleton(q) if !q.is_empty() => {
                self.genuine_send_class_side(&q, true)
            }
            crate::dead::CallSelf::Unmodelled => self.genuine_send_class_side("Object", false),
            _ => true,
        }
    }

    /// The reference `TopLevelDef.explicit_receiver_verdict` (`#3970`): where
    /// the explicit send's receiver stands against the private `Object`
    /// top-level `def`.
    fn explicit_receiver_verdict(
        &self,
        receiver_ty: TypeId,
        method_name: &str,
        interner: &Interner,
    ) -> ExplicitReceiverVerdict {
        match interner.get(receiver_ty) {
            Type::Union(members) => {
                if members.is_empty() {
                    return ExplicitReceiverVerdict::MayAnswer;
                }
                let mut all_answers = true;
                let mut all_never = true;
                for &member in members {
                    match self.explicit_receiver_verdict(member, method_name, interner) {
                        ExplicitReceiverVerdict::Answers => all_never = false,
                        ExplicitReceiverVerdict::Never => all_answers = false,
                        ExplicitReceiverVerdict::MayAnswer => {
                            all_answers = false;
                            all_never = false;
                        }
                    }
                }
                if all_answers {
                    ExplicitReceiverVerdict::Answers
                } else if all_never {
                    ExplicitReceiverVerdict::Never
                } else {
                    ExplicitReceiverVerdict::MayAnswer
                }
            }
            Type::DataInstance { class, members } => {
                if members.iter().any(|(name, _)| name == method_name) {
                    return ExplicitReceiverVerdict::Answers;
                }
                match self.class_name_for_class_id(*class) {
                    Some(name) => self.instance_receiver_verdict(&name, method_name),
                    None => self.instance_receiver_verdict("Data", method_name),
                }
            }
            Type::Nominal { class, .. } => match self.class_name_for_class_id(*class) {
                Some(name) => self.instance_receiver_verdict(&name, method_name),
                None => ExplicitReceiverVerdict::MayAnswer,
            },
            Type::Singleton(class) => match self.class_name_for_class_id(*class) {
                Some(name) => self.singleton_receiver_verdict(&name, method_name),
                None => ExplicitReceiverVerdict::MayAnswer,
            },
            Type::Constant(scalar) => {
                self.instance_receiver_verdict(scalar_class_name(scalar), method_name)
            }
            Type::Tuple(_) => self.instance_receiver_verdict("Array", method_name),
            Type::HashShape(_, _) => self.instance_receiver_verdict("Hash", method_name),
            _ => ExplicitReceiverVerdict::MayAnswer,
        }
    }

    /// The instance side of [`Self::explicit_receiver_verdict`]: proven
    /// answers ahead of `::Object` decline, open/unnamed/unreachable chains
    /// may answer, and the rest bind the top-level def.
    fn instance_receiver_verdict(
        &self,
        class_name: &str,
        method_name: &str,
    ) -> ExplicitReceiverVerdict {
        let name = class_name.trim_start_matches("::");
        if name.is_empty() {
            return ExplicitReceiverVerdict::MayAnswer;
        }
        if self
            .source
            .project_declares_method_through_ancestors(self.file_key(), name, method_name)
            || self.rbs_ancestor_answers(name, method_name)
        {
            return ExplicitReceiverVerdict::Answers;
        }
        if self.object_unreachable(name)
            || self.source.instance_open_names_on_chain(name)
            || self.source.unnamed_mixin_on_chain(name)
        {
            return ExplicitReceiverVerdict::MayAnswer;
        }
        ExplicitReceiverVerdict::Never
    }

    /// The singleton side of [`Self::explicit_receiver_verdict`].
    fn singleton_receiver_verdict(
        &self,
        class_name: &str,
        method_name: &str,
    ) -> ExplicitReceiverVerdict {
        let name = class_name.trim_start_matches("::");
        if name.is_empty() {
            return ExplicitReceiverVerdict::MayAnswer;
        }
        if self.source.singleton_def_may_be_declared(name, method_name)
            || self.index.singleton_declared_own(name, method_name)
        {
            return ExplicitReceiverVerdict::Answers;
        }
        if self.source.singleton_unnamed_mixin_on_chain(name) {
            return ExplicitReceiverVerdict::MayAnswer;
        }
        ExplicitReceiverVerdict::Never
    }

    /// `TopLevelDef.object_unreachable?` (`#3970`): a `BasicObject`
    /// descendant's instance MRO never reaches `::Object`, so the private
    /// top-level def cannot bind through it.
    fn object_unreachable(&self, class_name: &str) -> bool {
        let name = class_name.trim_start_matches("::");
        let ancestors = self.index.instance_ancestor_names(name);
        if !ancestors.is_empty() {
            return ancestors.contains(&"BasicObject") && !ancestors.contains(&"Object");
        }
        let mut seen = std::collections::HashSet::new();
        let mut current = name.to_string();
        while seen.insert(current.clone()) {
            let Some(next) = self.source.superclass_or_written(&current) else {
                return false;
            };
            let next = next.trim_start_matches("::");
            if next == "BasicObject" {
                return true;
            }
            if next == "Object" || next.is_empty() {
                return false;
            }
            current = next.to_string();
        }
        false
    }

    /// The type of an explicit `self` receiver for the literal-send
    /// classification. The reference types `SelfNode` to `scope.self_type`
    /// (`Nominal[enclosing]` in an instance method, `Singleton[enclosing]` in
    /// a singleton method or class body), so `GenuineSend.type?` sees a
    /// project `send` on the enclosing class; the port keeps `SelfExpr`
    /// untyped. Recover that carrier from `call_self`. Declines an unmodelled
    /// self and a self-rebinding block, where the syntax-only answer cannot
    /// prove the type.
    fn self_receiver_type(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Node::SelfExpr { span } = ast.get(receiver) else {
            return None;
        };
        if self
            .reach_index(ast)
            .inside_self_rebinding_block_span(*span)
        {
            return None;
        }
        let (qual, singleton) = match self.call_self(ast, *span) {
            crate::dead::CallSelf::Instance(q) if !q.is_empty() => (q, false),
            crate::dead::CallSelf::Singleton(q) if !q.is_empty() => (q, true),
            _ => return None,
        };
        let class_id = self
            .index
            .class_id(&qual)
            .or_else(|| self.source.class_id(&qual))?;
        Some(if singleton {
            interner.intern(Type::Singleton(class_id))
        } else {
            interner.intern(Type::Nominal {
                class: class_id,
                args: vec![],
            })
        })
    }

    /// The reference `LiteralSend.own_send_type` + `UserMethod.infer`: a
    /// `send` call on a receiver whose project `send` (own or inherited from
    /// an included module) is not `Kernel#send` is answered from that body.
    /// The body is resolved through the receiver's project ancestry
    /// (`resolve_instance_owner`), not only the receiver's own name.
    #[allow(clippy::too_many_arguments)]
    fn own_send_type(
        &self,
        ast: &LoweredAst,
        recv_ty: TypeId,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let class_name = match interner.get(recv_ty) {
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => {
                self.class_name_for_class_id(*class)?
            }
            _ => return None,
        };
        if !self.rbs_genuine_instance_send(&class_name) {
            return None;
        }
        let owner = self.source.resolve_instance_owner(self.index, &class_name, "send")?;
        self.instance_method_body_type(
            ast,
            &owner,
            "send",
            args,
            args_plain_positional,
            args_static_kwhash_tail,
            env,
            interner,
        )
    }

    /// The project singleton `send` body for a project class/module constant
    /// receiver (`C.send(...)` / `M.send(...)`): `resolve_singleton_definer`
    /// follows own `def self.send`, extended modules' instance defs, singleton
    /// prepends and the superclass chain. An instance-kind owner (an extended
    /// module) is typed through its instance tables; a singleton-kind owner
    /// through the folded singleton literal table.
    #[allow(clippy::too_many_arguments)]
    fn own_send_singleton_type(
        &self,
        ast: &LoweredAst,
        class_name: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_literal_empty_double_splat_tail: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let (owner, kind) = self.source.resolve_singleton_definer(self.index, class_name, "send")?;
        match kind {
            DefKind::Instance => self.instance_method_body_type(
                ast,
                &owner,
                "send",
                args,
                args_plain_positional,
                args_static_kwhash_tail,
                env,
                interner,
            ),
            DefKind::Singleton => {
                let arg_count = crate::source_index::positional_arg_count(
                    args_literal_empty_double_splat_tail,
                    false,
                    args.len(),
                );
                if let Some(scalar) =
                    self.source.const_singleton_literal_for_call(&owner, "send", arg_count)
                {
                    return Some(interner.intern(Type::Constant(scalar)));
                }
                Some(interner.untyped())
            }
        }
    }

    /// The reference `UserMethod.infer` return for a project instance body
    /// `owner#method`: binds the call's arguments to the harvested parameter
    /// shapes, then reads the literal / nominal return tables and the
    /// param-bound descriptor. `None` when the body cannot bind the call.
    #[allow(clippy::too_many_arguments)]
    fn instance_method_body_type(
        &self,
        ast: &LoweredAst,
        owner: &str,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let params = self.source.instance_def_params(owner, method);
        if !params.iter().all(|p| {
            crate::dead::explicit_call_binds_params(
                ast,
                args,
                args_plain_positional,
                args_static_kwhash_tail,
                p,
            )
        }) {
            return None;
        }
        if self.source.instance_return_overridden(owner, method) {
            return Some(interner.untyped());
        }
        if let Some(ret_core) = self.source.method_return(owner, method) {
            if let Some(scalar) = self.source.instance_literal_return(owner, method) {
                if scalar_class_name(&scalar) == ret_core {
                    return Some(interner.intern(Type::Constant(scalar)));
                }
            }
            if let Some(class_id) = self.index.class_id(ret_core) {
                return Some(interner.intern(Type::Nominal { class: class_id, args: vec![] }));
            }
        }
        if let Some(pb) = self.source.param_bound_return(owner, method) {
            if let Some(ty) = self.resolve_param_bound_type(ast, pb, args, env, interner) {
                return Some(ty);
            }
        }
        // The reference `UserMethod.infer` answers `Dynamic[top]` when a
        // project body exists but its return cannot be inferred.
        Some(interner.untyped())
    }

    /// `resolve_param_bound` returning the bound argument's own type for a
    /// bare-param tail (`chain.is_empty()`): the reference re-types `def
    /// send(n, x) = x` with the argument bound, so a `Constant` argument
    /// stays a constant.
    fn resolve_param_bound_type(
        &self,
        ast: &LoweredAst,
        pb: &ParamBoundReturn,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if pb.chain.is_empty() {
            let &arg_id = args.get(pb.param_index)?;
            return Some(self.type_of(ast, arg_id, env, interner));
        }
        let core_class = self.resolve_param_bound(ast, pb, args, env, interner)?;
        let class_id = self.index.class_id(&core_class)?;
        Some(interner.intern(Type::Nominal { class: class_id, args: vec![] }))
    }

    fn class_name_for_class_id(&self, class: rigor_types::ClassId) -> Option<String> {
        self.source
            .class_name_for_id(class)
            .map(str::to_string)
            .or_else(|| self.index.class_name_for_id(class).map(str::to_string))
    }

    /// The reference `GenuineSend.type?`: whether every member of `ty` reaches
    /// `Kernel#send` rather than a project-defined `send`.
    fn genuine_send_type(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Union(ms) => ms.iter().all(|&m| self.genuine_send_type(m, interner)),
            Type::Nominal { class, .. } | Type::DataInstance { class, .. } => {
                match self.class_name_for_class_id(*class) {
                    Some(name) => self.genuine_send_class_side(&name, false),
                    None => true,
                }
            }
            Type::Singleton(class) => match self.class_name_for_class_id(*class) {
                Some(name) => self.genuine_send_class_side(&name, true),
                None => true,
            },
            _ => true,
        }
    }

    /// The reference `GenuineSend.class_side?`: a project source `send` on the
    /// class or a project ancestor makes it non-genuine; otherwise the RBS
    /// declaration Ruby reaches must be `Kernel`'s or `BasicObject`'s (or none).
    fn genuine_send_class_side(&self, class_name: &str, singleton: bool) -> bool {
        if singleton {
            if self.source.project_singleton_definer_exists(class_name, "send") {
                return false;
            }
            if self.index.singleton_declared_own(class_name, "send") {
                let base = class_name.trim_start_matches("::");
                if base != "Kernel" && base != "BasicObject" {
                    return false;
                }
            }
            return true;
        }
        if self.source.project_instance_definer_exists(class_name, "send") {
            return false;
        }
        self.rbs_genuine_instance_send(class_name)
    }

    /// A project class/module constant receiver's qualified name, resolved
    /// lexically like `project_sig_singleton_return`: the port's
    /// `ConstantRead` for a project declaration types `Dynamic`, so the
    /// reference `Singleton[C]` carrier must be recovered from the syntax to
    /// ask the singleton side of `GenuineSend.class_side?`.
    fn project_constant_receiver(&self, ast: &LoweredAst, receiver: NodeId) -> Option<String> {
        let Node::ConstantRead { name, dynamic_base, self_anchored, rooted, span } =
            ast.get(receiver)
        else {
            return None;
        };
        if *dynamic_base || *self_anchored {
            return None;
        }
        let prefix = self.enclosing_prefix_in(ast, *span);
        let raw = if *rooted { format!("::{name}") } else { name.to_string() };
        self.source.resolve_declared_constant_at(&prefix, &raw)
    }

    /// The reference `GenuineSend.rbs_genuine?` on the instance side: the RBS
    /// declaration of `send` on `class_name` or a written RBS ancestor is
    /// `Kernel`'s or `BasicObject`'s, or none is found.
    fn rbs_genuine_instance_send(&self, class_name: &str) -> bool {
        let rbs_known = |n: &str| crate::source_index::rbs_known(self.index, n);
        let mut queue = std::collections::VecDeque::new();
        let mut seen = std::collections::HashSet::new();
        queue.push_back(class_name.trim_start_matches("::").to_string());
        while let Some(current) = queue.pop_front() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if seen.len() > crate::source_index::OVERRIDE_ANCESTOR_WALK_LIMIT {
                return true;
            }
            if rbs_known(&current) {
                if let Some((owner, _)) = self.index.instance_declaration(&current, "send") {
                    let owner = owner.trim_start_matches("::");
                    return matches!(owner, "Kernel" | "BasicObject");
                }
            }
            for raw in self.source.written_ancestor_names(&current) {
                let next = self
                    .source
                    .resolve_override_ancestor(&current, &raw)
                    .unwrap_or(raw);
                queue.push_back(next);
            }
        }
        true
    }

    /// sig-gen's def-local typing (rigor-rs#546): a call on a def-local
    /// constant-carrier (`a = 1.5; a.to_s`, `s = "ab"; s.strip`, `t = [1, 2];
    /// t.join`) that the port does not fold types to the method's RBS nominal
    /// (`String`, `Integer`, `Array[..]`), where the reference folds it to a
    /// constant (`"1.5"`, `"ab"`, `"12"`). The fold tables differ, so the
    /// answer is not the reference's — decline (`untyped`; the method is
    /// skipped). A folded result (a `Constant`) is kept. A literal receiver
    /// (`1.5.to_s`) is the pre-existing fold gap master shares and is left alone.
    fn decline_fold_gap(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        env: &TypeEnv,
        ty: TypeId,
        interner: &mut Interner,
    ) -> TypeId {
        if self.def_scope.get().is_none()
            || !match ast.get(receiver) {
                Node::LocalVariableRead { .. } => true,
                Node::VariableRead { name, .. } => crate::def_local_marks::is_ivar(name),
                _ => false,
            }
            || !self.is_scalar_nominal_result(interner, ty)
        {
            return ty;
        }
        let recv = self.type_of(ast, receiver, env, interner);
        if Self::is_constant_carrier(interner, recv) {
            interner.untyped()
        } else {
            ty
        }
    }

    fn is_constant_carrier(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Constant(_)
            | Type::Tuple(_)
            | Type::HashShape(_, _)
            | Type::IntegerRange { .. }
            | Type::FloatRange(_) => true,
            Type::Union(ms) => ms.iter().all(|&m| Self::is_constant_carrier(interner, m)),
            _ => false,
        }
    }

    fn is_scalar_nominal_result(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Nominal { class, .. } => matches!(
                self.index.class_name_for_id(*class),
                Some(
                    "String" | "Integer" | "Float" | "Symbol" | "Rational" | "Complex" | "Array" | "Hash"
                        | "TrueClass" | "FalseClass"
                )
            ),
            Type::Union(ms) => ms.iter().all(|&m| {
                matches!(interner.get(m), Type::Constant(Scalar::Bool(_)))
                    || self.is_scalar_nominal_result(interner, m)
            }),
            _ => false,
        }
    }

    /// `type_call` for the internal `recv[k]` / `recv.attr` current-read a
    /// compound write performs (rigor-rs#178). A user-facing `x[9]`
    /// declines the nilable lookup, but declining here would erase the
    /// stored-slot record to `Dynamic` (`s = "abc"; s[0] ||= nil; x =
    /// s[0]; x.upcase` lost its `possible-nil` row); the read keeps the
    /// flat nominal so the record's join stands as on master.
    pub(crate) fn type_call_for_write_value(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        // The synthesized `recv[k]`/`recv.attr` read carries only the index /
        // plain exprs — plain positional by construction.
        self.type_call_declines(ast, receiver, method, args, true, false, false, false, &[], env, interner, false, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn type_call_declines(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        // `Node::Call::args_static_kwhash_tail`: the list is plain
        // positionals then one bare static-keyed keyword hash (rigor-rs#202).
        args_static_kwhash_tail: bool,
        args_literal_empty_double_splat_tail: bool,
        args_unknown_correspondence: bool,
        splat_operands: &[(usize, NodeId)],
        env: &TypeEnv,
        interner: &mut Interner,
        user_facing: bool,
        receiver_override: Option<TypeId>,
    ) -> TypeId {
        // Tier 4 (in-source / RBS `.new`): `X.new` where `X` is a constant
        // naming a class known to the RBS index OR the SourceIndex types to a
        // Nominal INSTANCE of `X`, so a chained `X.new.method` can be checked.
        // We resolve the receiver constant's NAME directly (the bare constant
        // read itself stays Dynamic — we never type a class object). A core
        // (RBS) class wins its core ClassId; a source-only class gets a
        // source-range ClassId from the SourceIndex.
        if method == "new" {
            if let Some(ty) = self.type_dot_new(ast, receiver, args, env, interner, false) {
                return ty;
            }
            // Not a typeable `.new` (metaclass constructor / unknown constant /
            // a reference constant-constructor lift) ⇒ fall through to the
            // folding / RBS-return cascade below.
        }

        // Tier 4c (ADR-0038): interprocedural literal-tail fold on a `Const.method`
        // SINGLETON call. When `receiver` is a project class/module constant whose
        // OWN singleton `method` provably returns one scalar literal (and is not
        // overridable), the call types that pinned `Constant` — feeding
        // `flow.always-truthy-condition` (`Gitlab::Database.read_only? -> false`).
        // A dedicated, minimal-blast-radius tier: it consults the definers index
        // directly and does NOT type the bare constant as `Singleton`, so no other
        // rule's view of a project constant changes. Any miss falls through
        // (Dynamic, silent) — a project constant still types Dynamic as before.
        if let Node::ConstantRead { name, dynamic_base: false, .. } = ast.get(receiver) {
            if !name.is_empty()
                && !self
                    .source
                    .class_mixed_singleton_open(self.index, name, method)
            {
                // rigor-rs#450: a project-sig declaration answers ahead of
                // the body fold, resolved lexically — `T.one` inside `module
                // A` reads `A::T`'s signature, not a toplevel `T`'s fold.
                if let Some(ty) = self.project_sig_singleton_return(
                    ast,
                    receiver,
                    name,
                    method,
                    args,
                    args_plain_positional,
                    args_static_kwhash_tail,
                    env,
                    interner,
                ) {
                    return ty;
                }
                let arg_count = crate::source_index::positional_arg_count(
                    args_literal_empty_double_splat_tail,
                    args_unknown_correspondence,
                    args.len(),
                );
                if let Some(scalar) =
                    self.source.const_singleton_literal_for_call(name, method, arg_count)
                {
                    return interner.intern(Type::Constant(scalar));
                }
            }
        }

        // C3a Part A: `self.class.name` / `self.class.to_s` inside a lexical
        // class/module returns the class name as a `String` (the reference
        // unwraps the `Module#name : String?` optional to `String` for
        // witnessing). This lights the `self.class.name.demodulize` /
        // `.underscore` idiom.
        //
        // We match the SPECIFIC `(self.class).name` shape and type ONLY the tail,
        // WITHOUT ever typing `self.class` itself to a witnessable `Singleton`.
        // Typing `self.class` to a project `Singleton` would route
        // `self.class.<class_method>` (calling one of the class's OWN class
        // methods — a ubiquitous idiom) through the class-method witnessing path,
        // which sees only the core RBS surface and cannot verify a project-defined
        // class method ⇒ a flood of false positives (`valid_provider?`,
        // `with_redis`, …). The reference resolves those against the project class
        // and stays silent, so `self.class` itself must remain untyped (Dynamic)
        // here — only the always-String `name`/`to_s` tail is resolved. Toplevel
        // (`enclosing_prefix` empty) declines → silent, matching the reference.
        if (method == "name" || method == "to_s") && args.is_empty() {
            if let Node::Call { receiver: Some(inner), method: inner_m, args: inner_args, .. } =
                ast.get(receiver)
            {
                if inner_m == "class"
                    && inner_args.is_empty()
                    && matches!(ast.get(*inner), Node::SelfExpr { .. })
                {
                    if let Node::SelfExpr { span } = ast.get(*inner) {
                        let prefix = self.enclosing_prefix(*span);
                        if !prefix.is_empty() {
                            // rigor-rs#1378/#1400: the reference resolves
                            // `self.class.name` / `.to_s` through `meta_class`
                            // and RBS dispatch. Three shapes matter:
                            //  * an UNDECLARED class/module has no singleton
                            //    build, so `Singleton[X]` falls back to
                            //    `Singleton[Class]` — only `Class`'s singleton
                            //    build matters;
                            //  * a declared CLASS's `Singleton[X]` build
                            //    (`singleton_receiver_failed`) includes its own
                            //    singleton failure and the Class/Module base
                            //    instance chain, matching every class body /
                            //    `def self.` / instance method;
                            //  * a declared MODULE's instance method gets
                            //    `Dynamic[Class]` (only `Class`'s instance
                            //    build matters), while its module OBJECT
                            //    (`def self.` / module body) is a
                            //    `Singleton[M]` whose `.class` needs the
                            //    module singleton build and whose `.name`/`.to_s`
                            //    then needs `Class`'s instance build.
                            // Module-ness is the EXACT qualified entry
                            // (`is_qualified_module`), so a nested `Out::Ke`
                            // module twin never makes an undeclared top-level
                            // `Ke` class look like a module.
                            let enclosing = prefix.join("::");
                            let declared = self.index.knows_qualified_class(&enclosing);
                            let module_self = matches!(
                                self.call_self(ast, *span),
                                crate::dead::CallSelf::Instance(_)
                            );
                            let failed = if !declared {
                                self.index.singleton_receiver_failed("Class")
                            } else if !self.index.is_qualified_module(&enclosing) {
                                self.index.singleton_receiver_failed(&enclosing)
                            } else if module_self {
                                self.index.instance_receiver_failed("Class")
                            } else {
                                self.index.singleton_receiver_failed(&enclosing)
                                    || self.index.instance_receiver_failed("Class")
                            };
                            if failed {
                                return interner.untyped();
                            }
                            return self.nominal_or_untyped("String", interner);
                        }
                    }
                }
            }
        }

        let recv_ty =
            receiver_override.unwrap_or_else(|| self.type_of(ast, receiver, env, interner));

        // `Random.new.rand(...)` instance dispatch: the flat RBS return slot
        // collapses the divergent `Random#rand` overloads, so select the
        // overload by the argument shape (literal Range endpoints,
        // Integer/Float argument classes). A source-range `Random` id is
        // resolved through the source registry; a project `def rand` declines.
        if method == "rand"
            && args_plain_positional
            && !self.source.project_defines_method_name(method)
        {
            let random_instance = match interner.get(recv_ty) {
                Type::Nominal { class, args } if args.is_empty() => {
                    self.index.class_name_of(interner, recv_ty) == Some("Random")
                        || self.source.class_name_for_id(*class) == Some("Random")
                }
                _ => false,
            };
            if random_instance {
                if let Some(ty) = self.random_instance_rand_type(ast, args, env, interner) {
                    return ty;
                }
            }
        }

        // Phase 2.4 pin-safe broken-String dispatch: the floor keeps a broken
        // String literal fully gradual behind `BROKEN_STRING_FLOOR` so the
        // `upcase`/`downcase`/`capitalize`/`swapcase` folds stay silent on
        // v0.4.9. `valid_encoding?` is not one of those folds — both oracles
        // report its concrete result (`false` at v0.4.9, `bool` at v0.5.1) —
        // so answer the RBS `bool` here and leave every other selector to the
        // gradual fallthrough.
        if method == "valid_encoding?"
            && args.is_empty()
            && matches!(
                interner.get(recv_ty),
                Type::Refined { refinement, .. }
                    if *refinement == RefinementId::BROKEN_STRING_FLOOR
            )
        {
            let t = interner.true_();
            let f = interner.false_();
            return rigor_types::Algebra::join(interner, t, f);
        }

        // N9 inline-RBS decline (issue #1465): a member carrying an inline
        // annotation (or a member of a class-level annotated class/module) is
        // declared-but-unread — its return is `Dynamic` and no body-derived
        // contract applies at the call site.
        if let Some(declined_class) = match interner.get(recv_ty) {
            Type::Nominal { class, .. } | Type::Singleton(class) => self
                .source
                .class_name_for_id(*class)
                .or_else(|| self.index.class_name_for_id(*class))
                .map(str::to_string),
            _ => None,
        } {
            if self.source.inline_rbs_declined(&declined_class, method) {
                return interner.untyped();
            }
        }

        // rigor-rs#1353: the reference's meta-introspection `:class` arm
        // (`try_meta_introspection` -> `meta_class` -> `constant_metaclass`,
        // `method_dispatcher.rb:1347-1372, 1805-1820`) runs in
        // `dispatch_precise_tiers` ahead of ConstantFolding / ShapeDispatch /
        // RBS dispatch and user-method inference. `Nominal[C].class` is
        // `Singleton[C]` (an RBS module is `Dynamic[Class]`), and a core
        // value literal answers its singleton class; other carriers decline
        // here and keep the later tiers.
        if method == "class" {
            // ADR-121 WD2: an in-effect refinement of `class` wins ahead of
            // meta-introspection on the reference, so `'a'.class` under
            // `refine(String) { def class = ... }` answers the refinement's
            // Dynamic/body type instead of minting `singleton(String)`.
            let site = ast.get(receiver).span();
            let recv_class = match interner.get(recv_ty) {
                Type::Nominal { class, .. } => self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .map(str::to_string),
                Type::Constant(scalar) => Some(folding::scalar_class(scalar).to_string()),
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

        // A source-only class/module constant (`class Foo; end; Foo.inspect`)
        // stays `Dynamic` at the constant read (the zero-FP constant gate), but
        // the reference types the class object as `Singleton[Foo]` and resolves
        // its inherited `Class` / `Module` instance methods. Answer those base
        // methods here; a source singleton definition on `Foo` (or a source
        // reopen of a base class) still wins and the base fallback declines.
        if let Node::ConstantRead { name, dynamic_base: false, .. } = ast.get(receiver) {
            if !name.is_empty()
                && matches!(interner.get(recv_ty), Type::Dynamic(_) | Type::Top)
                && !self.index.knows_class(name)
                && !self.index.knows_qualified_class(name)
                && self.source.knows_discovered_class(name)
            {
                if let Some(class_id) = self.source.class_id(name) {
                    let arg_count = (args_plain_positional && !args_static_kwhash_tail)
                        .then_some(args.len());
                    let arg_classes = if args.is_empty() {
                        Some(Vec::new())
                    } else if args_plain_positional && !args_static_kwhash_tail {
                        self.rbs_arg_classes(ast, args, env, interner)
                    } else {
                        None
                    };
                    let arg_shapes = if args_plain_positional && !args_static_kwhash_tail {
                        self.rbs_arg_shapes(ast, args, env, interner)
                    } else {
                        None
                    };
                    let arg_refs: Option<Vec<&str>> =
                        arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
                    // rigor-rs#1395: a source-only constant stays `Dynamic`, so
                    // the Singleton-receiver refinement check below never sees
                    // `Foo.inspect` under `refine Class` / `refine Foo.singleton_class`.
                    // The refinement wins ahead of the inherited base answer.
                    let site = ast.get(receiver).span();
                    if self.refined_class_object_method(ast, site, name, method, true) {
                        return interner.untyped();
                    }
                    if let Some(ty) = self.singleton_base_method_answer(
                        name,
                        class_id,
                        method,
                        arg_count,
                        false,
                        arg_refs.as_deref(),
                        arg_shapes.as_deref(),
                        interner,
                    ) {
                        return ty;
                    }
                }
            }
        }

        // Upstream v0.4.3 (#1836, rigor #1752): a class-object call whose
        // name a root refinement in scope defines types `Dynamic` — so a
        // call chained after `Integer.name` stays silent (rigor-rs#467). The
        // rules driver's `refinement_reaches` decline withholds the
        // diagnostic on the refined call itself but left the `String` typing
        // for `.zz_chain` to witness on.
        if let Type::Singleton(class) = interner.get(recv_ty) {
            let recv_name = self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class));
            if let Some(recv_name) = recv_name {
                let site = ast.get(receiver).span();
                if self.refined_class_object_method(ast, site, recv_name, method, false) {
                    return interner.untyped();
                }
            }
        }

        if self.literal_concat_declines(ast, receiver, recv_ty, method, args, env, interner) {
            return interner.untyped();
        }

        // Issue #352 — port of the reference's `try_non_nil_receiver_retry`
        // (expression_typer.rb, upstream #519): a `T | nil` union receiver
        // whose dispatch exhausts every tier retries the whole cascade on the
        // non-nil fragment — `s[0]` post-mutation types `String | nil`, so
        // `s[0].strip` still answers `String` and a chained `.frobnicate`
        // witnesses on it. The flat env has no memberwise union dispatch, so
        // this retry IS the union's only dispatch here — which is exactly why
        // the reference's `nil_class_defines?` guard must ride along: when
        // NilClass defines `method` (`to_s`, `inspect`, `nil?`, `itself`,
        // `==`, …) the nil arm is a live answerer (`x.to_s` joins a carrier
        // `.frobnicate` must not witness on), not the veto that triggers the
        // retry. Diagnostics read the receiver's own type and are untouched —
        // this substitution only feeds the call's RESULT type.
        let recv_ty = match interner.get(recv_ty) {
            Type::Union(_) => match self.non_nil_fragment(recv_ty, interner) {
                Some(non_nil) if !self.index.class_has_method("NilClass", method) => non_nil,
                _ => recv_ty,
            },
            _ => recv_ty,
        };

        // Kernel#nil? is `() -> false`; NilClass#nil? is `() -> true`. The
        // reference's `RbsTypeTranslator.translate_literal` turns those RBS
        // literals into `Constant[false]` / `Constant[true]`, so a never-nil
        // receiver (Range, tuple, `Array[T]`, HashShape, …) folds the
        // predicate and the dead arm never joins `nil` (rigor-rs#1207). The
        // port's flat return slot is a class name and cannot carry a
        // Constant, so Kernel#nil? currently types `Dynamic` and the
        // subsequent use fires `call.possible-nil-receiver`. Answer from
        // inhabitance instead, matching `Narrowing.narrow_nil`: never-nil
        // → `false`, only-nil → `true`. Decline on Dynamic / Top / mixed
        // unions / `%a{implicitly-returns-nil}` (the optimistic mark the
        // reference's `widen_optimistic_predicate_constant` would restore to
        // bool).
        if method == "nil?" && args.is_empty() {
            if matches!(ast.get(receiver), Node::SelfExpr { .. }) {
                // Explicit `self.nil?` inside a modelled class/module body or
                // method body (rigor-rs#1212): the reference types `self` as
                // the enclosing Nominal/Singleton, so Kernel#nil? folds false
                // (NilClass#nil? true). At file top level / an unmodelled
                // `def Foo.m` the reference's `self_type` is nil and `self`
                // types Dynamic — keep the predicate unknown there.
                if let Some(ty) = self.fold_explicit_self_nil_question(
                    ast,
                    ast.get(receiver).span(),
                    interner,
                ) {
                    return ty;
                }
            } else if let Some(ty) = self.fold_nil_question(recv_ty, interner) {
                return ty;
            }
        }

        // Indexed stored-slot narrowing (rigor-rs#325): a `h[k]` read with a
        // stable `(local, literal key)` address answers the record an
        // `operand`-flagged `h[k] ||= v` left (`eval_index_or_write` →
        // `Scope#with_indexed_narrowing`), ahead of the `[]` dispatch — the
        // reference's `indexed_narrowing_for` "sits ahead of
        // MethodDispatcher.dispatch so the standard `Hash#[]` answer does
        // not override the narrowing" (expression_typer.rb:1394).
        if method == "[]" && args.len() == 1 {
            if let Node::LocalVariableRead { name, .. } = ast.get(receiver) {
                if let Some(key) = crate::stable_index_key(ast.get(args[0])) {
                    if let Some(&recorded) =
                        env.get(crate::indexed_narrowing_key(name, &key).as_str())
                    {
                        return recorded;
                    }
                }
            }

            // rigor-rs#770 — the `recv[k]` read on a verbatim-carrier UNION.
            // The reference's `dispatch_union` erases each union member to
            // `Hash[K,V]` / `Array[E]` (`hash_shape_type_args` /
            // `tuple_type_args`) and unions the `[]` returns, so `{a:1} | [1]`
            // `h[0]` answers the element envelope `1`, and `{a:1} | {b:2}`
            // `h[0]` answers `1 | 2` — never a memberwise slot lookup (the
            // single-member path owns those) and never `Dynamic`. This is
            // also the `current` half `slot_stored_type` reads for the
            // `h[k] ||= v` record, which `verbatim_slot?` already admits for
            // every-member-verbatim unions. A union holding a non-verbatim
            // member declines whole — as `dispatch_union` declines when any
            // member does — apart from the scalar Integer member's core
            // `Integer#[]` dispatch; otherwise it falls through to the same
            // tiers that decline today.
            if let Some(ty) = self.union_index_read(ast, args[0], recv_ty, env, interner) {
                return ty;
            }
        }

        // `dispatch_union` memberwise-erases array carriers for `+` too:
        // inside a union the Tuple shape-concatenation tier is not what runs —
        // each member dispatches as `Array[E]`, so the result is the nominal
        // array of the joined receiver/argument elements. This is the edge a
        // retrying `d = c; d += [2]` re-entered pass needs: without it the
        // widened `Array[…] | [1]` receiver cannot type the rebind at all and
        // the whole exception scope collapses to Dynamic.
        if method == "+" && args.len() == 1 && args_plain_positional {
            if let Some(ty) = self.union_array_concat(ast, args[0], recv_ty, env, interner) {
                return ty;
            }
        }

        // rigor-rs#863 — the other element reads on a verbatim-carrier
        // UNION (`fetch`, `first`, `last`, `at`, `slice`, `sample`, `min`,
        // `max`): the same `dispatch_union` erasure answers the element /
        // value envelope. A splat, keyword or forwarded argument hides the
        // arity that selects the overload, so only plain positionals reach
        // it; the one keyword-bearing member is `Array#sample`'s optional
        // `random:` (a static keyword tail with zero positionals). Block
        // calls never get here (`union_block_element_read` owns them).
        let union_pos_args = if args_plain_positional && !args_static_kwhash_tail {
            Some(args)
        } else if args_static_kwhash_tail && method == "sample" {
            Some(&args[..args.len().saturating_sub(1)])
        } else {
            None
        };
        if let Some(pos_args) = union_pos_args {
            if let Some(ty) =
                self.union_element_read(ast, method, pos_args, recv_ty, true, env, interner)
            {
                return ty;
            }
        }

        // C3a Part B: `Module#name` / `Class#name` / `#to_s` on a CLASS OBJECT
        // (`Singleton` receiver) returns the class name as a `String`. This is a
        // real (core-RBS) `Singleton` — from the `ConstantRead` arm's zero-FP gate
        // (`Time.name`, `Foo.name` where `Foo` is a known top-level class) — so it
        // is NOT the project-class hazard Part A avoids: a core `Singleton` already
        // witnesses class-method typos against a KNOWN surface. `name`/`to_s` are
        // always valid on a class object and always yield `String`, so this is
        // zero-FP; the returned `String` is NON-nilable, so the possible-nil
        // channel (which resolves the receiver via `class_name_of`, `None` for a
        // `Singleton`) never mints a nilable fact from it.
        if method == "name" || method == "to_s" {
            if let Type::Singleton(class) = interner.get(recv_ty) {
                // rigor-rs#1347: a class object whose singleton definition failed
                // to build (its own, or the Class/Module base instance definition
                // it builds on) reads `Dynamic[top]` on the reference, so the
                // always-String `name` / `to_s` answer must decline too.
                let failed = self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .is_some_and(|name| self.index.singleton_receiver_failed(name));
                if failed {
                    return interner.untyped();
                }
                // A zero-arg `name` / `to_s` on a class object is `String`.
                // A project call with arguments may select an overload that
                // continues that original (`def to_s: (Integer) -> Integer
                // | ...`); forcing String there reports `abs` on String
                // where the reference answered Integer (rigor-rs#1390).
                // Core class objects keep the String answer. Only a project
                // sig with arguments falls through to overload selection.
                let project_sig = self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .is_some_and(|name| {
                        self.index.is_qualified_project_sig_class(name)
                            || self.index.is_project_sig_class(name)
                    });
                if args.is_empty() || !project_sig {
                    return self.nominal_or_untyped("String", interner);
                }
            }
        }

        // Kernel intrinsic explicit-receiver spelling: `Kernel.p(x)` /
        // `Kernel.format(...)` / `Kernel.String(x)` etc. `module_function` exposes
        // each Kernel intrinsic as a public singleton on the Kernel module object,
        // so the explicit `Kernel.` receiver dispatches to the SAME fold as the
        // implicit-self spelling (reference `kernel_owned_call?` +
        // `kernel_module_receiver?`, upstream c9d2e473 — pinned after the rigor-rs
        // port's harness found `Kernel.p` declining while `Kernel.format` folded).
        // Gated on the receiver TYPE resolving to `Singleton[Kernel]` (not the node
        // spelling), so a namespaced user `Kernel` constant — which types Dynamic,
        // never `Singleton[Kernel]` — cannot slip through. The shared fold carries
        // the same user-redefinition / splat decline guards; a non-fold Kernel
        // method (`Kernel.puts`) returns `None` and falls through unchanged.
        let kernel_module_receiver = matches!(
            interner.get(recv_ty),
            Type::Singleton(class) if self.source.class_name_for_id(*class) == Some("Kernel")
        );
        if kernel_module_receiver && !self.index.instance_receiver_failed("Kernel") {
            // rigor-rs#1378: `KernelDispatch` answers before RBS dispatch, so
            // a failed Kernel singleton build only declines when the intrinsic
            // fold itself declines (then the RBS tier sees the failure). A
            // failed Kernel INSTANCE definition also fails the classes its
            // results belong to (String, Integer, Array, ...) on the reference,
            // so the chained call stays silent and the fold declines.
            let intrinsic_only = self.index.singleton_receiver_failed("Kernel");
            if let Some(ty) = self.type_implicit_self_call(
                ast,
                method,
                args,
                false,
                None,
                env,
                interner,
                false,
                intrinsic_only,
            ) {
                return ty;
            }
        }

        // rigor-rs#1378: the reference `MathFolding` singleton folder runs
        // before RBS dispatch. Fold `Math.sqrt` on a numeric constant so a
        // failed `Math` definition does not silence the literal call (and the
        // chained receiver keeps its constant message).
        if method == "sqrt"
            && args_plain_positional
            && args.len() == 1
            && matches!(
                interner.get(recv_ty),
                Type::Singleton(class)
                    if self.source.class_name_for_id(*class) == Some("Math")
                        || self.index.class_name_for_id(*class) == Some("Math")
            )
        {
            if let Some(ty) = self.math_sqrt_fold(ast, args[0], env, interner) {
                return ty;
            }
        }

        // Singleton-method RBS return typing (M2-GO slice 4): a CLASS-method
        // call on a core `Singleton` receiver types its RBS return when that
        // return is unanimous across every overload (`Date.today -> Date`,
        // `Time.at -> Time`), so a chained AS-method typo witnesses
        // (`Date.today.end_of_month` — probed: the reference fires, rigor-rs
        // was silent). Divergent-overload returns (`Regexp.last_match`:
        // `MatchData?` vs `String?`) are `None` by the index's
        // all-overloads-agree collapse — decline, fall through (the receiver
        // stays `Singleton`, so class-method typo witnessing is unchanged).
        // `.new` never reaches here (intercepted by `type_dot_new` above).
        if let Type::Singleton(class) = interner.get(recv_ty) {
            let class = *class;
            // `RegexpFolding.fold_last_match` (regexp_folding.rb:89):
            // `Regexp.last_match` reads the same match-data slot `$~`
            // tracks. On a proven-match edge the flow engine narrowed `$~`
            // to a non-nil `MatchData` (the match-edge writer,
            // `Narrowing#regex_match_predicate_scopes`), so the call
            // resolves to `MatchData` (0-arg) or, for a pinned positive
            // Integer N, to the tracked `$N`: `String` when the group is
            // unconditional, `String | nil` when it is not. An unproven
            // `$~` falls to the RBS tier's arity answer (`MatchData?` /
            // `String?`), which the port's all-overloads-agree collapse
            // declines — the fold answers that tier's union itself (the
            // same arity reading the legacy nilable source made, fixture
            // 65). Never invents a match, and rides the same
            // `Scope#forget_match_globals` invalidation because it reads
            // the same binding. The name resolves core-index-first, as the
            // refinement gate above resolves it.
            let fold_class_name = self
                .index
                .class_name_for_id(class)
                .or_else(|| self.source.class_name_for_id(class));
            if crate::evaluator::MATCH_FRAME_SWITCH_DEFAULT
                && fold_class_name == Some("Regexp")
                && method == "last_match"
                && !self.source.project_defines_method_name(method)
            {
                if let Some(ty) =
                    self.fold_last_match(ast, args, args_plain_positional, env, interner)
                {
                    return ty;
                }
            }
            let resolved_class_name = self
                .source
                .class_name_for_id(class)
                .or_else(|| self.index.class_name_for_id(class))
                .map(str::to_string);
            if let Some(class_name) = resolved_class_name {
                let class_name = class_name.as_str();
                // Issue #168: a PROJECT-sig class object's `def self.m` return —
                // `Foo::Impl.make` behind `use Foo::*`. The member names a
                // project signature stores (`::`-anchored / `use`-mapped)
                // resolve only through the qualified path, so this rides
                // `receiver_singleton_*` — which falls back to the identical
                // short-key answer for bundled names — gated the same way the
                // instance arm is: project-sig provenance requires the
                // reference's `build_singleton` to succeed
                // (`project_sig_chain_ok`); a SYNTHESIZED stub receiver is
                // `Dynamic[top]` upstream, never a mintable carrier.
                if self.index.is_synthesized_stub(class_name) {
                    return interner.untyped();
                }
                // ADR-109 (rigor-rs#130): the reference's `RandomFolding`, a
                // precise tier ahead of RBS dispatch, reads a one-argument
                // `Random.rand` over a range literal through its endpoints —
                // `Random.rand(1..6)` is `Integer[1..6]` (`Typer::
                // random_draw_type`). The RBS `Random.rand` overloads diverge, so nothing
                // below answers the call either way; a draw the fold declines
                // stays Dynamic. A project `def rand` in any form declines it:
                // the coarse stand-in for a reopened `Random`.
                if class_name == "Random"
                    && method == "rand"
                    && args_plain_positional
                    && !self.source.project_defines_method_name(method)
                {
                    if let [only] = args {
                        if let Some(ty) = self.random_draw_type(ast, *only, env, interner) {
                            return ty;
                        }
                    }
                }
                if self.index.is_qualified_project_sig_class(class_name)
                    && self.index.project_sig_chain_ok(class_name)
                {
                    let (pos_args, arg_count) = Self::project_sig_call_args(
                        args,
                        args_plain_positional,
                        args_static_kwhash_tail,
                    );
                    if let Some(ty) = self.project_sig_singleton_answer(
                        class_name,
                        method,
                        arg_count,
                        ast,
                        pos_args,
                        env,
                        interner,
                    ) {
                        return ty;
                    }
                }
                // A TUPLE return (`Process.wait2 : [Integer, Process::Status]`)
                // types to a `Type::Tuple` of its element classes — the shape the
                // flat `singleton_method_return` slot collapses to `None`. Same
                // all-overloads-agree discipline (the index declines a divergent
                // set), so this only ever REPLACES a `Dynamic[top]` result.
                if let Some(shapes) = self.index.singleton_method_tuple_return(class_name, method) {
                    return self.intern_rbs_tuple(shapes, interner);
                }
                // Collection-shape stage 2a: `Dir.glob(…)` / `Dir[…]` declare a
                // BLOCK overload returning `nil`, which breaks the flat slot's
                // all-overloads-agree collapse even though THIS call site — the
                // block-free path (a block routes to `type_block_call`) —
                // unambiguously yields `Array[String]`. The block-free slot is
                // populated only for methods with BOTH overload kinds and only
                // when every block-free overload agrees on one concrete class,
                // so it can only ever REPLACE a `Dynamic[top]` result.
                if let Some(ret) = self
                    .index
                    .singleton_method_return(class_name, method)
                    .or_else(|| self.index.singleton_method_return_block_free(class_name, method))
                {
                    // Mint the return instance with the type_dot_new id
                    // resolution: a core (CORE_CLASSES) nominal id when
                    // available, else the source-registry id in the high range
                    // (`Time`/`Date` are not in the 9-class core id space; the
                    // rules recover their name via `class_name_for_id_of`).
                    if let Some(class_id) = self.index.class_id(ret) {
                        return interner.intern(Type::Nominal { class: class_id, args: vec![] });
                    }
                    if let Some(class_id) = self.source.class_id(ret) {
                        return interner.intern(Type::Nominal { class: class_id, args: vec![] });
                    }
                }
                // Inherited base-instance methods on a class/module object:
                // `1.class.inspect`, `1.class.hash`, `1.class.superclass`,
                // `1.class.class`, `1.class.dup`, `Comparable.inspect`, …
                // The reference's RBS `build_singleton` definition carries
                // the `Class` (or `Module`) instance chain; this port resolves
                // it through the ordinary instance-method overload tables with
                // the class object as the `self`/`instance` context.
                let arg_count = (args_plain_positional && !args_static_kwhash_tail)
                    .then_some(args.len());
                let arg_classes = if args.is_empty() {
                    Some(Vec::new())
                } else if args_plain_positional && !args_static_kwhash_tail {
                    self.rbs_arg_classes(ast, args, env, interner)
                } else {
                    None
                };
                let arg_shapes = if args_plain_positional && !args_static_kwhash_tail {
                    self.rbs_arg_shapes(ast, args, env, interner)
                } else {
                    None
                };
                let arg_refs: Option<Vec<&str>> =
                    arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
                // Reference `RbsDispatch.translate_return_type` for a literal
                // RBS return on a class/module object (`Kernel.puts -> nil`,
                // `Dir.chdir -> 0`, `File.link -> 0`): the flat slot above
                // carries only class names, so translate the selected
                // overloads' literal/nil/bool shapes here.
                if let Some(ty) = self.rbs_literal_return(class_name, method, true, false, interner)
                {
                    return ty;
                }
                // rigor-rs#1395: a splat or keyword call whose inherited
                // overloads disagree. A pure splat is `Dynamic` on the
                // reference (the imprecise join erases). A keyword, or a
                // splat beside a definite positional, falls back to the
                // receiver-affinity overload rather than joining every
                // return. Agreeing overloads (`name(*[])`) keep the ordinary
                // answer, including a splat the reference resolves.
                if !args_plain_positional
                    && self.class_object_block_free_returns_disagree(class_name, method)
                {
                    if let Some((definite, unknown)) =
                        self.call_positional_flags(ast, receiver, method)
                    {
                        if unknown && !definite {
                            return interner.untyped();
                        }
                        if let Some(ty) = self.singleton_base_method_answer(
                            class_name,
                            class,
                            method,
                            Some(usize::MAX),
                            false,
                            None,
                            None,
                            interner,
                        ) {
                            return ty;
                        }
                        return interner.untyped();
                    }
                }
                if let Some(ty) = self.singleton_base_method_answer(
                    class_name,
                    class,
                    method,
                    arg_count,
                    false,
                    arg_refs.as_deref(),
                    arg_shapes.as_deref(),
                    interner,
                ) {
                    return ty;
                }
            }
        }

        // Collection-shape stage 2b: an RBS TOP-LEVEL **object constant**
        // receiver — `ENV`, declared `ENV: RBS::Unnamed::ENVClass` in core RBS.
        // The reference resolves the constant's declared type and types
        // `ENV.keys` as `Array[String]`; rigor-rs left `ENV` `Dynamic[top]`, so
        // the whole `(ENV.keys.select { … } - base).present?` chain went
        // unwitnessed.
        //
        // The legacy path reads the flat return slots, with the same lexical
        // shadow checks as constant reads. It covers selectors outside #907's
        // retained-return slice above.
        if let Node::ConstantRead { name, span, dynamic_base: false, .. } = ast.get(receiver) {
            if let Some(decl_class) = self.index.object_constant_class(name) {
                let prefix = self.enclosing_prefix(*span);
                if !self.source.constant_shadowed(name, prefix)
                    && !self.toplevel_answer_preempted(
                        name,
                        prefix,
                        &self.enclosing_ns_boundaries(*span),
                    )
                    && !self.source.project_writes_constant(name)
                    && !self.source.literal_constant_visible_any_file(name, prefix)
                {
                    // ShapeDispatch precedes the flat RBS fallback. In
                    // particular, `RUBY_VERSION.upcase` must keep its
                    // non-empty-string refinement rather than erase to String.
                    if matches!(interner.get(recv_ty), Type::Difference { .. }) {
                        if let Some(ty) =
                            self.refinement_projection(ast, recv_ty, method, args, env, interner)
                        {
                            return ty;
                        }
                    }
                    // NILABLE RETURNS DECLINE. `ENVClass#[]` is `(String) ->
                    // String?`; the reference carries the `String | nil` union
                    // and dispatch on it declines, so typing the chain as a bare
                    // `String` fired `ENV['X'].present?` where the oracle is
                    // silent (measured: 13 of the sweep's 15 FPs on the first
                    // cut of this arm). The flat `method_return` slot drops the
                    // nil bit, so this arm reads `method_return_nilable`
                    // instead. The block-free slot records only bare concrete
                    // returns, so it is non-nilable by construction.
                    if let Some(ret) = self
                        .index
                        .method_return_nilable(decl_class, method)
                        .and_then(|(c, nilable)| (!nilable).then_some(c))
                        .or_else(|| self.index.method_return_block_free(decl_class, method))
                    {
                        if let Some(class_id) =
                            self.index.class_id(ret).or_else(|| self.source.class_id(ret))
                        {
                            return interner
                                .intern(Type::Nominal { class: class_id, args: vec![] });
                        }
                    }
                }
            }
        }

        // Tier 1: constant folding on a value-pinned receiver. Fold only when
        // EVERY argument also types to a value-pinned `Constant` (ADR-0008
        // zero-FP: a non-pinned arg means we can't prove the result, so we
        // decline and widen to the nominal return / Dynamic below — never
        // guess). The nullary case (`args` empty) folds the no-arg core.
        //
        // A union of `Constant<Range>` receivers (rigor-rs#1259) folds its
        // members through the reference's `ConstantFolding` generic set path
        // (`numeric_set_of` -> `try_fold_unary_set`): the range-specific
        // single-receiver arm declines for `receiver_values.size != 1`, so
        // only the `RANGE_CATALOG` leaf methods (`size`, `to_s`, `begin`, `end`,
        // `exclude_end?`) fold — `count`/`first`/... stay for the RBS tier.
        if args.is_empty() {
            if let Type::Union(members) = interner.get(recv_ty).clone() {
                if !members.is_empty()
                    && members
                        .iter()
                        .all(|&m| matches!(interner.get(m), Type::Constant(Scalar::Range(_))))
                {
                    match self.fold_constant_range_union(&members, method, interner) {
                        ConstantRangeUnionFold::Folded(ty) => return ty,
                        ConstantRangeUnionFold::Capped => {
                            if let Some(ty) = self.range_union_rbs_fallback(method, interner) {
                                return ty;
                            }
                        }
                        ConstantRangeUnionFold::NotApplicable => {}
                    }
                }
            }
        }
        if let Type::Constant(scalar) = interner.get(recv_ty).clone() {
            if let Some(arg_scalars) = self.pin_arg_scalars(ast, args, env, interner) {
                // ConstantFolding `try_fold_self_return`
                // (constant_folding.rb:318): a no-arg `freeze` / `itself` /
                // `dup` / `clone` on a value-pinned receiver returns THE PIN
                // — `"a".dup.zork` witnesses `for "a"` (rigor-rs#489).
                if arg_scalars.is_empty()
                    && CONSTANT_SELF_RETURNERS.contains(&method)
                {
                    return interner.intern(Type::Constant(scalar));
                }
                // Upstream v0.4.6 (#2125 / #2247): a String fold past the byte
                // limit declines whole; the reference's next tier answers a
                // `literal-string` carrier the port does not model, so the
                // call types untyped (silent) rather than as a giant constant
                // or a bare `String` whose message would drift.
                if folding::string_fold_oversized(&scalar, method, &arg_scalars) {
                    return interner.untyped();
                }
                // A String lookup can answer `nil`, so a stale value flips the
                // result's CLASS. The top-level flat env keeps a local's first
                // literal across `<<`, `+=`, branch and block writes, so a lookup
                // that reads a local declines to the RBS answer (#149 review:
                // `buf = ""; buf << "x"; buf[0].upcase` fired `for nil`).
                // `Float#<=>` joins them: its `nil` arm has the same problem.
                // rigor-rs#499: the risk is a STALE pin, not a local read —
                // `s = "abc"; s[9]` folds to `nil` on the oracle because its
                // env tracks the literal through the binding. A local whose
                // only mark is the seeding write still proves its pin
                // (`stale_local` counts a second rebind or any content
                // mutation); a composite expression reading any local keeps
                // the old any-read decline — the port cannot see which of
                // its names the value pinned on.
                let stale_risk = folding::is_nilable_fold(&scalar, method)
                    && !self.scope_flow_exact.get()
                    && std::iter::once(receiver)
                        .chain(args.iter().copied())
                        .any(|id| match ast.get(id) {
                            Node::LocalVariableRead { name, .. } => {
                                self.stale_local(ast, name)
                            }
                            _ => ast.reads_local_within(ast.get(id).span()),
                        });
                if !stale_risk {
                    // rigor-rs#1347: the reference's `ConstantFolding` does not
                    // own `nil?` on a non-nil scalar (only `NIL_UNARY` does), so
                    // a failed receiver class reaches RBS dispatch and reads
                    // `Dynamic[top]` instead of folding to `false`. A `nil`
                    // literal stays on the constant-fold arm.
                    let nil_on_failed_receiver = method == "nil?"
                        && arg_scalars.is_empty()
                        && !matches!(scalar, Scalar::Nil)
                        && self
                            .index
                            .instance_receiver_failed(folding::scalar_class(&scalar));
                    if !nil_on_failed_receiver {
                        match folding::fold_outcome(&scalar, method, &arg_scalars) {
                            folding::FoldOutcome::Value(folded) => {
                                if folding::oversized_string_result(&folded) {
                                    return interner.untyped();
                                }
                                return interner.intern(Type::Constant(folded));
                            }
                            // `lift_array_result` / `try_fold_divmod`: a
                            // Tuple of pinned constants — `big.divmod(3)`
                            // types `for [33333333333333333333, 0]` like the
                            // oracle (rigor-rs#877).
                            folding::FoldOutcome::Tuple(elems) => {
                                let ids: Vec<TypeId> = elems
                                    .into_iter()
                                    .map(|s| interner.intern(Type::Constant(s)))
                                    .collect();
                                return interner.intern(Type::Tuple(ids));
                            }
                            // The reference folds to a Rational/Complex
                            // constant `Scalar` cannot hold; its pinned
                            // carrier is silent downstream, so untyped — the
                            // RBS `Rational`/`Complex` nominal would fire a
                            // diagnostic the oracle never emits (rigor-rs#877).
                            folding::FoldOutcome::Unrepresentable => {
                                return interner.untyped();
                            }
                            // Upstream #2115's `WidenedResult`: a fold past
                            // `INTEGER_FOLD_BIT_LIMIT` still knows its class —
                            // the reference answers `Nominal[Integer]` (or
                            // `Rational` for a negative exponent), where the
                            // port's plain decline landed on `Dynamic` and
                            // `x.zz` stayed silent (rigor-rs#694).
                            folding::FoldOutcome::Widened(class) => {
                                return self.nominal_or_untyped(class, interner);
                            }
                            folding::FoldOutcome::Declined => {}
                        }
                    }
                }
                // rigor-rs#499 — a STALE pin cannot fold (the env literal is
                // not the runtime value) but the oracle still answers the RBS
                // signature: `s << "x"; s[9]` types `String?`, `s.index` types
                // `Integer?`. A bare untyped loses the nil (`x = s[0]; x.upcase`
                // keeps its `possible-nil` row on the oracle), and a bare
                // nominal would invent the flat `String` the pin's decline was
                // introduced to erase — so the fallback is the SAME
                // `method_return_nilable` answer tier 3 gives a Nominal
                // receiver: `T | nil` for a nilable return, the flat nominal
                // otherwise, untyped only when the class does not define the
                // method at all.
                if stale_risk {
                    return match self
                        .index
                        .method_return_nilable(folding::scalar_class(&scalar), method)
                    {
                        Some((ret, nilable)) => {
                            let nominal = self.nominal_or_untyped(ret, interner);
                            if nilable {
                                rigor_types::Algebra::join(interner, nominal, interner.nil())
                            } else {
                                nominal
                            }
                        }
                        None => interner.untyped(),
                    };
                }
                // Issue #164: for these `Integer?` lookups an unfolded literal
                // call must not reach tier 3's bare `Integer` (see the predicate).
                // Issue #178 widened the set to the whole `is_str_lookup` family,
                // but only for the user-facing read: a compound write's internal
                // `current` read keeps the flat nominal (its slot record joins
                // `String | nil` / `Integer | nil` from it).
                if folding::declines_unfolded(&scalar, method)
                    && (user_facing || !folding::declines_str_index_family(&scalar, method))
                {
                    return interner.untyped();
                }
                // ADR-0008 sidecar fallback: the Rust core declined, but if this
                // is a `sidecar_foldable` pure call and a real-Ruby folder is
                // wired (full-fidelity mode), execute it there. A declined /
                // absent folder leaves the value widened (sound subset).
                if let Some(folder) = self.folder {
                    if folding::sidecar_foldable(folding::scalar_class(&scalar), method)
                        && !folding::sidecar_blows_up(method, &arg_scalars)
                    {
                        if let Some(folded) = folder.fold(&scalar, method, &arg_scalars) {
                            if folding::oversized_string_result(&folded) {
                                return interner.untyped();
                            }
                            return interner.intern(Type::Constant(folded));
                        }
                    }
                }
            } else if user_facing && folding::is_str_lookup(&scalar, method) {
                // Issue #178: the fold never runs when an argument does not
                // pin (a Range or Regexp literal, a local bound to one), but
                // a nilable String lookup can still answer `nil` — the
                // reference folds the real call and is silent on the miss,
                // where tier 3's bare `String` / `Integer` fires on the
                // chained call. Decline as `declines_unfolded` does for the
                // pinned-but-unfolded path.
                return interner.untyped();
            }
        }

        // `Constant<Range>#count` that did not fold (the range-specific arm
        // requires BOTH Integer endpoints) reaches the reference's RbsDispatch,
        // whose `Range#count: () -> (Integer | Float)` returns the union — a
        // carrier `call.undefined-method` witnesses on (`(1..).count.upcase`
        // is `for Float | Integer` on the oracle, rigor-rs#1259). The
        // nominal `Range` path keeps ShapeDispatch's `non-negative-int`; this
        // arm is only the Constant / Constant-union receiver.
        if method == "count"
            && args.is_empty()
            && Self::is_constant_range_receiver(interner, recv_ty)
        {
            let float = self.nominal_or_untyped("Float", interner);
            let int = self.nominal_or_untyped("Integer", interner);
            return rigor_types::Algebra::join(interner, float, int);
        }

        // Tier 2: value-pinned shape projection on a `Tuple` receiver (reference
        // ShapeDispatch). A no-arg accessor / constant-index read on a
        // value-pinned Tuple folds to the pinned element or arity — `[1, 2].first`
        // → `1`, `[1, 2].size` → `2`, `[1, 2][0]` → `1` — sharpening `type-of` /
        // `annotate` and chained witnessing (`[1, 2].first.frist` flags on `1`).
        // Only reached for BLOCK-FREE calls (the Call arm routes block calls to
        // `type_block_call`), so a block form never mis-folds here.
        if let Some(folded) = self.fold_tuple_projection(recv_ty, method, ast, args, env, interner) {
            return folded;
        }

        // Tier 2b: value-pinned shape projection on a `HashShape` receiver
        // (reference ShapeDispatch's HashShape catalogue). A static-key lookup /
        // slice / inversion folds to the precise member type — `{ a: 1 }[:a]` →
        // `1`, `{ a: 1 }.has_key?(:a)` → `true`. Declines (→ None) on any
        // uncertainty, so the RBS `Hash` dispatch below still answers (and a
        // typo'd method still witnesses via `class_name_of(HashShape) == Hash`).
        // Block-free only (block calls never reach `type_call`), so no over-fold.
        if let Some(folded) = self.fold_hash_shape_projection(
            recv_ty,
            method,
            ast,
            args,
            args_static_kwhash_tail,
            env,
            interner,
        ) {
            return folded;
        }

        // Issue #146: a call whose argument reaches more than one distinct
        // precise value (`v = 1; v = 2 if c`) is folded MEMBER-WISE on the
        // reference when the receiver is a value-pinned `Constant` —
        // `"abc"[v]` answers the `"b" | "c"` union and `1.fdiv(v)` the
        // `1.0 | 0.5` union, both carriers `call.undefined-method` never
        // witnesses on — never the flat `method_return` class tier 3 would
        // mint (the row's FP). Withhold the nominal only on that exact
        // shape: a single reaching literal still folds or pins (`"abc"[1]`
        // fires `for "b"`, and `v = 1` keeps its `String`), the untyped /
        // guarded declines keep their own gates, and non-Constant receivers
        // never entered the member fold to begin with.
        //
        // Issue #332: the multi-valuedness is the ARGUMENT's, not its type's.
        // The old conjunct (`arg_ty == untyped || Union`) only asked about the
        // carrier rigor-rs types the argument with, and missed the nominal
        // ones: `"abc"[1 + v]` types `Integer` while `v` is `1 | 2`, and
        // `"abc"[v..]` types `Nominal[Range]` — the reference still member-
        // folds `1 + v` to `2 | 3` (then `"abc"[2 | 3]` to `"c" | nil`) or
        // leaves `String | nil` for a range it cannot pin. `arg_reach` now
        // composes the operands of an arg expression, so `.multi` carries the
        // union through the nominal shell; nominal-typed single values keep
        // their own decline below (`rbs_dispatch_declines_on_untyped_arg`'s
        // `pins_one_constant`).
        if matches!(interner.get(recv_ty), Type::Constant(_)) {
            let multi_arg = args.iter().any(|&a| self.arg_reach(ast, a).multi);
            if multi_arg {
                // A block-free `Range` call is not constant-folded by the
                // reference: its `RbsDispatch` distributes the union argument
                // across the overloads and answers the selected structured
                // return (`(1..10).step(flag ? 2 : 0.5)` is still an
                // `Enumerator[Dynamic[top], Range]`, rigor-rs#1534).
                if Self::is_constant_range_receiver(interner, recv_ty)
                    && let Some(ty) = self.block_free_enumerator_return(
                        "Range",
                        method,
                        recv_ty,
                        ast,
                        args,
                        args_plain_positional,
                        args_static_kwhash_tail,
                        args_unknown_correspondence,
                        env,
                        interner,
                    )
                {
                    return ty;
                }
                return interner.untyped();
            }
        }

        // Tier 3 (-ish): resolve receiver class -> method return class.
        if let Some(class_name) = self.dispatch_class_name(interner, recv_ty) {
            // The reference `RbsDispatch.selection_args` (`rbs_dispatch.rb:181`):
            // a splat of a known tuple array literal is spelled out as its
            // elements before overload selection. The ShapeDispatch arms below
            // (`refinement_projection`, `clamp`, the tuple folds) still read the
            // original argument list.
            let expansion = self.tuple_expansion(ast, args, splat_operands, env, interner);
            let splat_expanded = expansion.is_some();
            let selection_args: &[NodeId] = expansion.as_deref().unwrap_or(args);
            let selection_plain = args_plain_positional || splat_expanded;
            let selection_static_kwhash_tail =
                !splat_expanded && args_static_kwhash_tail;
            let selection_unknown = !splat_expanded && args_unknown_correspondence;
            // `Array[E]#[]` binds the receiver's element type variable on the
            // `(int)` overload. The port's flat return table cannot represent
            // that substitution (and the overload set also carries the Range
            // slice), so answer the one proven case the union-read residual
            // needs: a plain positional, value-pinned Integer index. A Range
            // or imprecise index keeps the existing decline. A project reopen
            // of `Array#[]` does not displace the core signature on this
            // dispatch path (probed against the reference).
            if method == "[]"
                && selection_plain
                && selection_args.len() == 1
                && class_name == "Array"
            {
                let elem = match interner.get(recv_ty) {
                    Type::Nominal { args: type_args, .. } if type_args.len() == 1 => {
                        Some(type_args[0])
                    }
                    _ => None,
                };
                if let Some(elem) = elem {
                    let arg_ty = self.type_of(ast, selection_args[0], env, interner);
                    if matches!(
                        interner.get(arg_ty),
                        Type::Constant(Scalar::Int(_) | Scalar::BigInt(_))
                    ) {
                        self.note_optimistic_call();
                        return self.wrap_optimistic_nil_free(elem, interner);
                    }
                }
            }
            // `Array[E]#first` / `#last` bind the receiver's single type
            // argument: the no-arg form answers `E` (`Array#first: () -> E`;
            // its `%a{implicitly-returns-nil}` annotation is an optimistic
            // side channel, not a nil union), and the 1-arg count form answers
            // `Array[E]` itself (rigor-rs#1273). Without this, `Array(1..3)`
            // and every scalar `Array(5)` lost the element's chained
            // diagnostics once #1270 made `Array(v)` a `Nominal`.
            if matches!(method, "first" | "last")
                && selection_plain
                && selection_args.len() <= 1
                && class_name == "Array"
            {
                if let Type::Nominal { args: type_args, .. } = interner.get(recv_ty) {
                    if type_args.len() == 1 {
                        if selection_args.is_empty() {
                            self.note_optimistic_call();
                            let elem = type_args[0];
                            return self.wrap_optimistic_nil_free(elem, interner);
                        }
                        return recv_ty;
                    }
                }
            }
            // Reference `MethodDispatcher::ShapeDispatch` (`shape_dispatch.rb`)
            // refinement projections: `Integer#to_s` / `#inspect` (and
            // `Float#to_s`) answer the `decimal-int-string` /
            // `non-empty-string` refinement carriers ahead of the flat RBS
            // `String` (rigor-rs#696), and those carriers keep their
            // refinement through the transformations ShapeDispatch knows.
            if let Some(projected) =
                self.refinement_projection(ast, recv_ty, method, args, env, interner)
            {
                return projected;
            }
            // ADR-109 (rigor-rs#130): `clamp` on a bare `Integer` / `Float`
            // (`i.clamp(1..9)` / `i.clamp(1, 9)`), a bounded `IntegerRange` /
            // `FloatRange` receiver (chained clamps), or a value-pinned
            // receiver whose constant fold declined. The fold answers the
            // bounded carrier; every declined bracket reaches the RBS
            // `self | A | B` / `self | A` union (`clamp_fallback_type`). A
            // project `def clamp` in any form declines the answer.
            if method == "clamp"
                && args_plain_positional
                && !self.source.project_defines_method_name(method)
            {
                let folded = match interner.get(recv_ty).clone() {
                    Type::Nominal { args: type_args, .. } if type_args.is_empty() => match args {
                        [only] => self.clamp_range_type(class_name, ast, *only, env, interner),
                        [lo, hi] => {
                            self.clamp_pair_type(class_name, ast, *lo, *hi, env, interner)
                        }
                        _ => None,
                    },
                    Type::IntegerRange { min, max } => match args {
                        [only] => {
                            self.clamp_integer_range_range(min, max, ast, *only, env, interner)
                        }
                        [lo, hi] => self.clamp_integer_range_pair(
                            min, max, ast, *lo, *hi, env, interner,
                        ),
                        _ => None,
                    },
                    Type::FloatRange(range) => match args {
                        [only] => {
                            self.clamp_float_range_range(range, ast, *only, env, interner)
                        }
                        [lo, hi] => {
                            self.clamp_float_range_pair(range, ast, *lo, *hi, env, interner)
                        }
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(ty) = folded {
                    return ty;
                }
                if let Some(ty) =
                    self.clamp_fallback_type(class_name, ast, args, env, interner)
                {
                    return ty;
                }
            }
            // The instance twin of the singleton tuple arm above
            // (`"a-b".partition("-") : [String, String, String]`): a tuple return
            // types per-position instead of collapsing to `Dynamic[top]`.
            if let Some(shapes) = self.index.method_tuple_return(class_name, method) {
                if self.index.method_implicitly_returns_nil(class_name, method) {
                    self.note_optimistic_call();
                }
                return self.intern_rbs_tuple(shapes, interner);
            }
            // A block-free `Range` call that selects an `Enumerator[...]`
            // return overload (`select`/`find_all`/`filter`/`map`/`each`/
            // `step`/`%`/…): the reference's `RbsDispatch` runs
            // `OverloadSelector` over the call's argument types, then
            // translates the selected overload's generic
            // `Enumerator[E, Array[E]]` / `Enumerator[E, self]` return, with
            // an unbound `E` erased to `Dynamic[top]` (rigor-rs#1259,
            // rigor-rs#1534). The flat/block-free slots only carry the bare
            // head class, so answer the structured return here.
            if let Some(ty) = self.block_free_enumerator_return(
                class_name,
                method,
                recv_ty,
                ast,
                selection_args,
                selection_plain,
                selection_static_kwhash_tail,
                selection_unknown,
                env,
                interner,
            ) {
                return ty;
            }
            // Collection-shape stage 2c: the instance twin of the singleton
            // block-free arm above. `String#split: (…) -> Array[String] | (…)
            // { … } -> self` loses its return to the flat slot's
            // all-overloads-agree collapse; a BLOCK-FREE `x.split(':', 2)` (the
            // only kind that reaches `type_call`) is unambiguously an `Array`,
            // which is what the reference's `block_required: false` overload
            // selection resolves too.
            if let Some(ret_class) = self
                .index
                .method_return(class_name, method)
                .or_else(|| self.index.method_return_block_free(class_name, method))
            {
                // A bare `Enumerator` head is only a placeholder for the
                // structured `Enumerator[...]` return the Range translation
                // above already minted; without it, stay Dynamic instead of
                // emitting the reference-drifted bare class name.
                if ret_class == "Enumerator" {
                    if let Some(ty) = self.block_free_overload_return(
                        class_name,
                        recv_ty,
                        method,
                        ast,
                        selection_args,
                        selection_plain,
                        selection_static_kwhash_tail,
                        selection_unknown,
                        splat_expanded,
                        env,
                        interner,
                    ) {
                        return ty;
                    }
                    return interner.untyped();
                }
                // rigor-rs#863 — a non-union generic `Hash[K, V]` receiver
                // reads its RBS type arguments on the single-receiver path:
                // `{k => 1}.values` is `Array[1]`, `.keys` `Array[String]`,
                // `[]` / `fetch` `V`, `to_a` `Array[[K, V]]`. The flat return
                // slot erased them to a bare head, so reuse the block-free
                // overload selector/translator (it binds the receiver's class
                // type parameters). The same receiver-descriptor translation
                // applies to an `Enumerator[E, R]` receiver
                // (`(1..10).step(2).to_a` -> `Array[Dynamic[top]]`). A receiver
                // with no type arguments keeps the existing flat answer.
                let generic_receiver = match interner.get(recv_ty) {
                    Type::Nominal { args, .. } => {
                        (class_name == "Hash" && args.len() == 2)
                            || (class_name == "Enumerator" && !args.is_empty())
                    }
                    _ => false,
                };
                if generic_receiver {
                    if let Some(ty) = self.block_free_overload_return(
                        class_name,
                        recv_ty,
                        method,
                        ast,
                        selection_args,
                        selection_plain,
                        selection_static_kwhash_tail,
                        selection_unknown,
                        splat_expanded,
                        env,
                        interner,
                    ) {
                        return ty;
                    }
                }
                // #521 in the GENERIC dispatch (issue #118). The flat return
                // slot answers a BARE `Nominal[C]`; the reference answers what
                // the surviving overloads actually join to. When those differ —
                // a nilable `C?`, or two candidates the erased head hid — a
                // REFERENCE-UNTYPED argument means the reference cannot fold the
                // call to a value either, so its carrier is the union and no
                // negative rule fires on it. Decline to `Dynamic[top]` there.
                let untyped_arg = self.rbs_dispatch_declines_on_untyped_arg(
                    class_name, method, ast, selection_args, env, interner,
                );
                if untyped_arg {
                    return interner.untyped();
                }
                // #4031 — `SelfSubstitute` on a `Dynamic` receiver keeps the
                // gradual top: a floored `[1, 2]` (`Dynamic[Array[Dynamic[top]]]`)
                // calling `dup` reads `Dynamic[Array]`, not the raw `Array`
                // that would refute a declared `non-empty-array[Integer]`
                // return on correct code.
                if let Some(ty) =
                    self.self_substitute_dynamic_return(recv_ty, class_name, method, interner)
                {
                    return ty;
                }
                if let Some(class_id) = self.index.class_id(ret_class) {
                    let optimistic_return =
                        self.index.method_implicitly_returns_nil(class_name, method);
                    if optimistic_return {
                        self.note_optimistic_call();
                    }
                    let nominal = interner.intern(Type::Nominal {
                        class: class_id,
                        args: vec![],
                    });
                    let nominal = if optimistic_return {
                        self.wrap_optimistic_nil_free(nominal, interner)
                    } else {
                        nominal
                    };
                    // Issue #352 — the nil bit the flat slot erases. A `T?`
                    // RBS return on a Nominal receiver is `T | nil` in the
                    // reference (`String#[]` joins `String?` across all four
                    // overloads): a chained `.frobnicate` declines on the nil
                    // arm instead of witnessing on bare `String`, while the
                    // non-nil fragment keeps feeding `non_nil_fragment`'s
                    // retry above (`s[0].strip -> String`) and the
                    // `x = s[0]` local's possible-nil channel. A `Constant`
                    // receiver is folded/pinned upstream, so it keeps the
                    // bare nominal — `s = "abc"; s[0].frobnicate` still fires
                    // — and `class_name_of` only reaches here for carriers
                    // whose reads the reference also runs RBS dispatch on.
                    if matches!(
                        interner.get(recv_ty),
                        Type::Nominal { .. } | Type::Dynamic(_)
                    ) && matches!(
                        self.index.method_return_nilable(class_name, method),
                        Some((ret, true)) if ret == ret_class
                    ) {
                        return rigor_types::Algebra::join(interner, nominal, interner.nil());
                    }
                    return nominal;
                }
            }
            // rigor-rs#775 — when the flat `method_return` slot collapses on a
            // divergent overload set (`Integer#/` is `(Integer) -> Integer |
            // (Float) -> Float | …`, so the slot holds no answer), the
            // reference's `OverloadSelector` still answers the call from the
            // argument types — pass 0 (`ProvenOverload`) for a call whose
            // every argument is a plain value, else the first-overload
            // fallback. `x = 2 ** 20000 / 3` is the headline row: the `**`
            // widened the receiver to `Nominal[Integer]`, the fold had
            // nothing to pin, and the slot had nothing to give.
            // Only a plain-positional call reaches the selector: a splat, a
            // bare keyword-hash (`f.round(2, half: :even)` — rigor-rs#775
            // review) or `...` is counted in `args` but carries no plain
            // argument's class for its slot, and the reference's
            // `KeywordArguments` / `keywords_last` engagement is unmodeled —
            // the call declines rather than mis-select.
            // rigor-rs#191 — the reference's `translate_bool` rung for the
            // Hash key predicates. Their RBS return is the literal type
            // `bool`, which the flat `method_return` class slot cannot name
            // and so collapses to `None`; upstream it translates to the union
            // `true | false` (rendered `bool`). The return is independent of
            // the key argument and even of arity validation, so a wrong-arity
            // call still carries `bool` for the chained witness exactly as the
            // oracle does. A project definition of the name declines the core
            // answer conservatively (under-emit, never a wrong carrier).
            if matches!(method, "key?" | "has_key?" | "member?" | "include?")
                && !self.source.project_defines_method_name(method)
                && self.rbs_unanimous_bool_return(class_name, method)
            {
                let (t, f) = (interner.true_(), interner.false_());
                return rigor_types::Algebra::join(interner, t, f);
            }
            // Reference `RbsDispatch.translate_return_type` for literal RBS
            // returns (`Integer#denominator -> 1`, `NilClass#to_i -> 0`,
            // `Kernel#<=> -> 0?`, `String#empty? -> bool`, …): the flat
            // `method_return` slot carries class names only, so translate the
            // unanimous overload return shape here.
            if let Some(ty) = self.rbs_literal_return(class_name, method, false, false, interner) {
                return self.widen_optimistic_predicate_constant(recv_ty, method, ty, interner);
            }
            // A block-free call whose flat return slot collapsed on a
            // divergent overload set (`String#gsub`'s 2-arg `String` vs
            // 1-arg `Enumerator`) still has one arity-matching block-free
            // overload the reference selects and translates with the
            // receiver's generic arguments.
            if self.index.method_return(class_name, method).is_none()
                && self
                    .index
                    .method_return_block_free(class_name, method)
                    .is_none()
            {
                if let Some(ty) = self.block_free_overload_return(
                    class_name,
                    recv_ty,
                    method,
                    ast,
                    selection_args,
                    selection_plain,
                    selection_static_kwhash_tail,
                    selection_unknown,
                    splat_expanded,
                    env,
                    interner,
                ) {
                    return ty;
                }
            }
            if selection_plain {
                if let Some(overloads) = self.index.method_overloads(class_name, method) {
                    if let Some(ty) = self.proven_overload_return(
                        &overloads, recv_ty, ast, selection_args, env, interner,
                    ) {
                        return ty;
                    }
                }
            }
        }

        // Tier 4b (ADR-0023): in-source method RETURN inference. A SOURCE-class
        // receiver (a project `X.new` instance) whose called method has a
        // precomputed concrete CORE return interns that CORE nominal, so the
        // chained call witnesses against the real RBS (e.g. `user.full_name :
        // String`, then `.lenght` flags against String). The source receiver is
        // recovered from a source-range id, OR from a core-range id whose class
        // the project reopens with THIS method (`class Enumerator; def foo = 1;
        // end` — adding Enumerator to CORE_CLASSES moved its instances to the
        // core id, which the source table alone could not name; rigor-rs#1273).
        // A core-range id without a project declaration must NOT enter this
        // tier: on master `rbs_instance_answer_for` runs unconditionally below,
        // and re-answering core RBS methods here would override tier 3's
        // deliberate declines (`Float#/` gradual superclass, `Integer#divmod`
        // non-bare tuple return). A non-Nominal carrier (`Constant`, `Tuple`,
        // ...) keeps the old source-only path so a literal receiver never picks
        // up a reopened core class's body (the reference is silent on `"".foo`
        // there). Any miss falls through to Dynamic (silent; zero-FP).
        let src_name = match interner.get(recv_ty) {
            Type::Nominal { class, .. } => {
                if let Some(name) = self.source.class_name_for_id(*class) {
                    Some(name.to_string())
                } else {
                    self.index.class_name_for_id(*class).and_then(|name| {
                        self.source
                            .project_declares_method(self.file_key, name, method)
                            .then(|| name.to_string())
                    })
                }
            }
            _ => None,
        };
        if let Some(src_name) = src_name {
            // Issue #168: a SYNTHESIZED missing-type stub receiver is
            // `Dynamic[top]` in the reference (`try_synthesized_stub_type`) —
            // never a carrier a source method table may answer for either
            // (the stub exists exactly because nothing declared the name).
            if self.index.is_synthesized_stub(&src_name) {
                return interner.untyped();
            }
            // Issue #168 (tier-4b RBS half): a receiver typed by a PROJECT-sig
            // class gets its method returns from the loaded RBS — `x.make`
            // where `use Foo::*` mapped the receiver's signature. The member
            // names a project signature stores (`::`-anchored / `use`-mapped /
            // root-only) resolve only through the qualified path, which
            // `receiver_method_*` prefers for exactly these names; a bundled
            // qualified-only name (`Process::Status`, reached through a tuple
            // element mint) takes the same ADR-0042 Slice-5 routing it already
            // had via `method_return_nilable`. Two gates keep it
            // zero-false-positive:
            //   * `project_sig_chain_ok` — the reference's `build_instance`
            //     collapses the whole definition to `Dynamic[top]` when the
            //     chain is incomplete / a module sits where a superclass
            //     belongs / a module self-type never declared (project-sig
            //     names only; bundled names keep prefix semantics);
            //   * nilable — a `C?` return is `C | nil` upstream, a carrier no
            //     negative rule fires on (the `ENV['X']` arm's discipline).
            let qualified_receiver = self.index.is_qualified_project_sig_class(&src_name)
                || (self.index.knows_qualified_class(&src_name)
                    && !self.index.knows_class(&src_name));
            if qualified_receiver
                && (!self.index.is_qualified_project_sig_class(&src_name)
                    || self.index.project_sig_chain_ok(&src_name))
            {
                if let Some(ty) = self.project_sig_variable_instance_return(
                    &src_name,
                    method,
                    ast,
                    args,
                    args_plain_positional,
                    args_static_kwhash_tail,
                    args_unknown_correspondence,
                    env,
                    interner,
                    recv_ty,
                ) {
                    return ty;
                }
                if let Some(shapes) =
                    self.index.receiver_method_tuple_return(&src_name, method)
                {
                    return self.intern_rbs_tuple(&shapes, interner);
                }
                if let Some((ret, nilable)) =
                    self.index.receiver_method_return(&src_name, method)
                {
                    let core_nilable = nilable && self.index.class_id(ret).is_some();
                    if let Some(class_id) = self
                        .index
                        .class_id(ret)
                        .or_else(|| self.source.class_id(ret))
                    {
                        let nominal = interner
                            .intern(Type::Nominal { class: class_id, args: vec![] });
                        // A core-class `T?` return is the same `T | nil`
                        // carrier the core-RBS arm above mints: union
                        // dispatch keeps a typo on the whole union silent,
                        // the non-nil retry types a defined chained call,
                        // and the nilable-source pass can prove
                        // `call.possible-nil-receiver`. A project-class
                        // nilable return still declines to Dynamic (the
                        // pre-existing conservative answer).
                        if core_nilable {
                            return rigor_types::Algebra::join(interner, nominal, interner.nil());
                        }
                        if !nilable {
                            // rigor-rs#1391 finding 4. Project-sig instances
                            // are source-range ids, so `dispatch_class_name`
                            // never enters tier 3. The flat slot here erased
                            // `Box[String]` to `Box`. A single admitting
                            // overload keeps the arguments. A nilable return
                            // already declined above.
                            if let Some(ty) = self.project_sig_generic_instance_return(
                                &src_name,
                                method,
                                args,
                                args_plain_positional,
                                args_static_kwhash_tail,
                                args_unknown_correspondence,
                                interner,
                            ) {
                                return ty;
                            }
                            return nominal;
                        }
                    }
                    if nilable {
                        return interner.untyped();
                    }
                } else if let Some(ty) = self.project_sig_union_instance_return(
                    &src_name,
                    method,
                    ast,
                    args,
                    args_plain_positional,
                    args_static_kwhash_tail,
                    args_unknown_correspondence,
                    env,
                    interner,
                ) {
                    return ty;
                } else if let Some(ty) = self.project_sig_disagreeing_instance_return(
                    &src_name,
                    method,
                    ast,
                    args,
                    args_plain_positional,
                    args_static_kwhash_tail,
                    args_unknown_correspondence,
                    env,
                    interner,
                    recv_ty,
                ) {
                    // Flat slot missed (heads disagree). Select from argument
                    // shapes. Does not run when the generic-return arm above
                    // answered: `RbsConcreteReturn::Class` cannot carry type
                    // arguments.
                    return ty;
                }
            }
            // Upstream v0.4.1 (#1594): a call reached through an ancestry the
            // file cannot order — a conditional / block / hook / receiver-form
            // mixin, a fork, an external ahead of the definer, a possible def
            // — types `Dynamic`, even for the class's own `def`.
            if !self.source.own_def_typing_settled(self.index, &src_name, method) {
                return interner.untyped();
            }
            // ADR-17: a `pre_eval:` patch of the name may answer ahead of the
            // class's own `def` (the reference's patched tier sits above the
            // discovered-method tier and answers `Dynamic`) — but only one on
            // the RECEIVER's walk (`lookup_through_ancestors`): a patch of the
            // name on an unrelated class leaves the call to the def. The
            // `defines_name` guard keeps the no-registry run free of the
            // `main_self_at` AST walk `patch_call_for` pays per call (#422's
            // per-node-hook hazard); it does not change the verdict, which
            // `may_answer` would return false for anyway (its own first two
            // checks are the same `opaque` / `names.contains`).
            if self.source.pre_eval_defines_name(method) {
                let patch_call = crate::patch_call_for(
                    ast,
                    Some(receiver),
                    ast.get(receiver).span(),
                );
                if self
                    .source
                    .pre_eval_may_answer(self.index, &src_name, method, false, patch_call)
                {
                    return interner.untyped();
                }
            }
            // Arguments the def cannot bind leave the body untyped on the
            // reference (`bind_params_from_call_types` answers nil; probed:
            // `def bar = 1` then `Foo.new.bar(1).zzz` is silent there, with
            // `call.wrong-arity` alone). Every harvested site must bind.
            if !self
                .source
                .instance_def_params(&src_name, method)
                .iter()
                .all(|p| {
                    crate::dead::explicit_call_binds_params(
                        ast,
                        args,
                        args_plain_positional,
                        args_static_kwhash_tail,
                        p,
                    )
                })
            {
                return interner.untyped();
            }
            // rigor-rs#1113: an RBS declaration answers ahead of either body
            // tier below. rigor-rs#1241: answer the RBS return where it is a
            // concrete, non-nilable one; otherwise decline to Dynamic.
            // rigor-rs#1258: consult it even when the project body has no
            // inferable return (`def yes = compute`), and before the
            // overridable degrade below — the reference dispatches to RBS
            // ahead of both.
            let plain_args = args_plain_positional && !args_static_kwhash_tail;
            let arg_shape = plain_args.then_some(args.len());
            let arg_classes = plain_args
                .then(|| self.rbs_arg_classes(ast, args, env, interner))
                .flatten();
            let arg_shapes = plain_args
                .then(|| self.rbs_arg_shapes(ast, args, env, interner))
                .flatten();
            let arg_refs: Option<Vec<&str>> =
                arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
            let receiver_type_args: Vec<RbsConstantShape> = match interner.get(recv_ty) {
                Type::Nominal { args, .. } if !args.is_empty() => args
                    .iter()
                    .map(|&a| self.rbs_shape_for_type(a, interner))
                    .collect(),
                _ => Vec::new(),
            };
            let arg_binding_permitted =
                self.arg_binding_permitted(&src_name, method, DefKind::Instance);
            let own_def =
                self.source.project_declares_method(self.file_key, &src_name, method);
            if let Some(answer) = self.source.rbs_instance_answer_for_call_with_receiver_args(
                self.index,
                &src_name,
                method,
                false,
                own_def,
                arg_shape,
                false,
                arg_refs.as_deref(),
                arg_shapes.as_deref(),
                &receiver_type_args,
                arg_binding_permitted,
            ) {
                return match answer {
                    crate::source_index::RbsInstanceAnswer::Dynamic => {
                        let ty = self
                            .rbs_literal_return(&src_name, method, false, false, interner)
                            .unwrap_or_else(|| interner.untyped());
                        self.widen_optimistic_predicate_constant(recv_ty, method, ty, interner)
                    }
                    crate::source_index::RbsInstanceAnswer::Return(ret) => {
                        self.intern_rbs_concrete_return(ret, interner)
                    }
                };
            }
            // rigor-rs#202: the reference types the body
            // (`try_user_method_inference`), so a literal tail answers its
            // value (`for 1`, not `for Integer`). It then degrades a pinned
            // return to `Dynamic[top]` when a related class overrides the
            // method (`degrade_if_overridable`). The tier-4b tables cannot
            // tell pinned from nominal, so every overridden key declines.
            if self.source.instance_return_overridden(&src_name, method) {
                return interner.untyped();
            }
            if let Some(ret_core) = self.source.method_return(&src_name, method) {
                // The literal REFINES tier 4b's own answer, so every tier-4b
                // gate (a superseding `attr_*` / `alias_method`, an explicit
                // `return`, the empty-env typing) still applies. A literal
                // of another class than the nominal answer is not trusted.
                // An RBS surface that declares the name answers ahead of the
                // body on the reference, and the body's value never reaches
                // the call (`rbs_surface_may_answer`).
                if let Some(scalar) = self.source.instance_literal_return(&src_name, method) {
                    if scalar_class_name(&scalar) == ret_core
                        && !self.rbs_surface_may_answer(&src_name, method)
                    {
                        return interner.intern(Type::Constant(scalar));
                    }
                }
                if let Some(class_id) = self.index.class_id(ret_core) {
                    return interner.intern(Type::Nominal { class: class_id, args: vec![] });
                }
            }
            // Tier 4b call-site PARAMETER BINDING (ADR-0023): a source method
            // whose return DEFERS to a positional argument. We bind the ARG's
            // type to the rooted param, then re-derive the core return — the
            // param-independent path above never fired for it (its tail is param-
            // rooted, hence Dynamic under the empty build-time env). The whole
            // safety argument is a STRICT under-approximation: we resolve only
            // when the bound arg AND every chain step land on a concrete CORE
            // class via the same `method_return` table tier 3 uses; any miss
            // (arg out of range, non-core arg, a chain step with no core return)
            // ⇒ Dynamic (silent). No AST/node-id is needed — the descriptor
            // carries the param index + the no-arg core chain, so this is fully
            // cross-file safe. No re-entry into `infer_method_returns` (the
            // chain walks the core return table only, never an in-source body),
            // so there is no recursion into the build pass.
            if let Some(pb) = self.source.param_bound_return(&src_name, method) {
                if let Some(core_class) =
                    self.resolve_param_bound(ast, pb, args, env, interner)
                {
                    if let Some(class_id) = self.index.class_id(&core_class) {
                        return interner.intern(Type::Nominal { class: class_id, args: vec![] });
                    }
                }
            }
        }

        // rigor-rs#1311: a chained `to_s` on an RBS truthiness marker answers
        // the non-nil String the reference's RBS dispatch resolves for the
        // underlying class (`Time#to_s`, `nil.to_s`, `false.to_s`), so a
        // condition on the result narrows like the reference.
        if method == "to_s"
            && args.is_empty()
            && matches!(
                interner.get(recv_ty),
                Type::Refined { refinement, .. }
                    if *refinement == RefinementId::RBS_TRUTHY
                        || *refinement == RefinementId::RBS_FALSEY
            )
        {
            return self.nominal_or_untyped("String", interner);
        }

        // rigor-rs#1258: `x.class` is always a truthy Class object. The
        // reference's meta-introspection answers `Singleton[receiver]` for a
        // known receiver (and leaves a `Dynamic` receiver untyped — probed);
        // when no earlier tier minted a concrete carrier, keep the truthiness
        // for a known receiver so branch narrowing matches. The marker's base
        // is `Dynamic[top]`, so dispatch stays silent.
        //
        // rigor-rs#1342: the reference's `meta_class`
        // (`method_dispatcher.rb:1354`) answers `Dynamic[Class]` when the
        // receiver is an instance of an RBS-known module
        // (`environment.rbs_module?`), which does not narrow but still
        // dispatches `Class`'s instance surface (`.nil?`, `.class`, …).
        // Enclosing instance `self` reaches it through `CallSelf::Instance`
        // (the port leaves `self` untyped), and a typed nominal through its
        // receiver class name. A module the RBS environment does not know
        // answers `Singleton[M]` and stays truthy.
        if method == "class" && args.is_empty() {
            let rbs_module_receiver = match ast.get(receiver) {
                Node::SelfExpr { span } => matches!(
                    self.call_self(ast, *span),
                    crate::dead::CallSelf::Instance(ref qual)
                        if self.index.is_qualified_module(qual)
                ),
                _ => match interner.get(recv_ty) {
                    Type::Nominal { class, .. } => self
                        .index
                        .class_name_for_id(*class)
                        .or_else(|| self.source.class_name_for_id(*class))
                        .is_some_and(|name| self.index.is_qualified_module(name)),
                    _ => false,
                },
            };
            if rbs_module_receiver {
                return self.dynamic_class_nominal(interner);
            }
        }
        let modelled_self = match ast.get(receiver) {
            Node::SelfExpr { span } => !self.enclosing_prefix(*span).is_empty(),
            _ => false,
        };
        if method == "class"
            && args.is_empty()
            && (modelled_self
                || self.class_receiver_known_non_nil(ast, receiver)
                || !matches!(
                    interner.get(recv_ty),
                    Type::Dynamic(_) | Type::Top | Type::Bottom
                ))
        {
            // rigor-rs#1378: when `Class`'s instance definition or a receiver
            // member class failed, dispatch on the resulting `Class` object
            // reads `Dynamic[top]` on the reference (`.class.to_s.nope` and
            // `.class.nil?.nope` stay silent) while the value stays truthy.
            // A dispatchless truthiness marker (a failed-class return read
            // through the implicit-self route) keeps that same silence.
            let dispatchless_receiver = matches!(
                interner.get(recv_ty),
                Type::Refined { refinement, .. }
                    if *refinement == rigor_types::RefinementId::STATIC_TRUTHY
                        || *refinement == rigor_types::RefinementId::STATIC_FALSEY
            );
            if self.index.instance_receiver_failed("Class")
                || self.receiver_type_build_failed(recv_ty, interner)
                || dispatchless_receiver
            {
                return self.intern_rbs_dispatchless_truthiness(true, interner);
            }
            return self.intern_rbs_truthiness(true, interner);
        }

        // Explicit `self.method` shares the implicit-self route: the reference
        // types `self` to the enclosing class/module's instance or singleton
        // type, so its RBS/literal answer is the same as the receiverless
        // spelling. Earlier tiers keep their explicit-self answers (`self.class`,
        // `self.nil?`, `self.class.name`); this fills the untyped remainder.
        if let Some(ty) = self.type_explicit_self_call(
            ast,
            receiver,
            method,
            args,
            false,
            env,
            interner,
        ) {
            return ty;
        }

        // Tier 5: unknown -> Dynamic[top].
        interner.untyped()
    }

    /// Whether the tier-3 flat-slot answer for `class_name#method` must be
    /// WITHHELD at this call site — the generic-dispatch half of upstream #521
    /// (`3d5dddbb`, PR #537), issue #118.
    ///
    /// ## What the reference does, and where the flat slot diverges
    ///
    /// The reference selects the overloads that match the call's arity and block
    /// shape and joins their translated returns (`join_candidate_returns`): one
    /// candidate answers its own return, several with the SAME return answer it,
    /// several with distinct returns answer `Dynamic[union]` — a carrier no
    /// negative rule fires on. rigor-rs has no RBS type translator, so tier 3
    /// reads a per-method flat slot instead, which is right only when the
    /// reference's join is a single BARE nominal. Two measured ways it is not
    /// (both oracle-measured at pin `ffb456b0`):
    ///
    /// 1. **A nilable return.** `String#[]`'s four overloads all return
    ///    `String?`; the reference answers `String | nil` and stays silent,
    ///    while `method_return` drops the nil bit and hands tier 3 a bare
    ///    `String` that `call.undefined-method` witnesses on — issue #118's
    ///    `"abc"[u].frobnicate` (rows a15, and the `slice` / `byteslice` /
    ///    `index` / `rindex` / `getbyte` / `byteindex` / `assoc` / `rassoc` /
    ///    `Float#<=>` twins).
    /// 2. **Returns that agree only after ERASURE.** `method_signature` compares
    ///    the head class NAME, so `Array[[E, X]]` and `Array[Array[E | U]]`
    ///    "agree" on `Array`; the reference joins them to `Dynamic[union]` and
    ///    stays silent. This is #521's own `[true] * n` class of defect — here
    ///    `Array#product`, `Array#zip` and `String#scan`, whose candidate sets
    ///    this predicate reproduces exactly.
    ///
    /// ## The gate
    ///
    /// Withhold when some argument is one the reference cannot value-fold to
    /// a single reportable value ([`Typer::arg_reach`], the same analysis the
    /// Kernel folds use):
    ///
    /// - a REFERENCE-IMPRECISE argument — untyped, or since #1021 (`5496acd6`)
    ///   a union with an untyped member — skips the strict and alias passes,
    ///   so the gradual join keeps `Dynamic[union]` standing (`s = 1 if
    ///   s.nil?; "abc"[s]` and `"abc".index(s)` are reference-silent, rows
    ///   r01/r11);
    /// - on a NILABLE join, an argument that is not one pinned `Constant`
    ///   (`pins_one_constant`): a multi-valued local member-folds to a union
    ///   (#146), and a precise-but-never-`Constant` one — a nominal like
    ///   `i = rand.to_i` or `1 + v`, a range with a non-static endpoint
    ///   (`"abc"[v..]`), a guarded parameter (#121), an interpolated /
    ///   Tuple / Hash literal — leaves the `C?` overload's nil arm in place,
    ///   so the reference answers `C | nil` and is silent (rigor-rs#332:
    ///   the old gate asked `arg_ty == untyped`, which saw none of these).
    ///
    /// With a LITERAL argument the reference folds `"abc"[0]` to `"a"` and
    /// fires, and rigor-rs's bare `String` matches that row — so the foldable
    /// shapes keep their diagnostic (`"abc"[0]`, `"abc"[1..]`, `v = "x"` then
    /// `"abc"[v]`, `v = 0` — `0` is `Constant[0]` upstream despite its `rand`
    /// opacity — all measured).
    ///
    /// A disagreeing NON-nilable join keeps the flat slot for an unpinned
    /// precise argument on purpose: the argument's own nominal can narrow
    /// the overload set back to one agreeing return — `[1, 2].product(u)`
    /// with `u` guarded `Integer` fires on the reference — so only the
    /// imprecise arm declines there.
    ///
    /// The index test runs FIRST and the arena walk only if it says the answer
    /// is at risk: `arg_reach` is two arena scans per root visited (see its own
    /// COST note), and tier 3 is the hot dispatch path. An argument the
    /// reference would pin but this analysis cannot see as such — a chain over
    /// a pinned local (`v = s.length`), a `Constant`-valued range endpoint —
    /// declines into a coverage loss, never a false positive.
    fn rbs_dispatch_declines_on_untyped_arg(
        &self,
        class_name: &str,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        if args.is_empty() || self.rbs_join_is_one_bare_nominal(class_name, method, args.len()) {
            return false;
        }
        let nilable = matches!(self.index.method_return_nilable(class_name, method), Some((_, true)));
        args.iter().any(|&a| {
            let arg_ty = self.type_of(ast, a, env, interner);
            // A port-pinned arg — `K = 5; "abc"[K]`, an inline literal — is
            // what the fold itself sees; leave it alone.
            if matches!(interner.get(arg_ty), Type::Constant(_)) {
                return false;
            }
            let reach = self.arg_reach(ast, a);
            // An imprecise argument (bare `Dynamic[top]` or a union carrying
            // it) skips the strict/alias passes on ANY non-bare join — the
            // gradual answer is the union and no negative rule fires on it.
            if reach.untyped {
                return true;
            }
            // A precise argument that is not one pinned `Constant` keeps the
            // nil arm of a `C?` overload — `C | nil` is silent — but can
            // still narrow a disagreeing NON-nilable join back to one
            // agreeing return (`[1, 2].product(u)` with `u` guarded
            // `Integer` fires on the reference), so only the nilable join
            // declines.
            nilable && !self.arg_pins_one_constant(ast, a)
        })
    }

    /// Whether `arg` resolves to exactly one `Type::Constant` on the
    /// reference ([`Reach::pins_one_constant`]) — looking through an
    /// `is_a?`/`kind_of?`/`instance_of?` guard the way issue #121's
    /// `arg_is_guarded_parameter` did: a class guard only NARROWS the value,
    /// so `u = 1; return unless u.is_a?(Integer)` still leaves `u` a pinned
    /// `Constant[1]` that `"abc"[u]` folds through (it fires `for "b"`).
    fn arg_pins_one_constant(&self, ast: &LoweredAst, arg: NodeId) -> bool {
        if self.arg_reach(ast, arg).pins_one_constant() {
            return true;
        }
        match ast.get(arg) {
            Node::LocalVariableRead { name, span, .. } => self
                .local_reach(ast, name, *span, &mut vec![format!("{name}@{}", span.0)], true)
                .0
                .pins_one_constant(),
            _ => false,
        }
    }

    /// rigor-rs#907: the block-free call shapes proven against the oracle.
    /// Other selectors (including `ARGV.first(n)` and `ENV.fetch(key, default)`)
    /// need the rest of `OverloadSelector` / `RbsTypeTranslator` and keep the
    /// old dispatch. Matching the resolved receiver as well as its syntax
    /// keeps a project constant named `ARGV`, `ENV` or `NAN` from inheriting
    /// the core constant's answer merely by spelling.
    fn constant_receiver_rbs_return(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        argc: usize,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Node::ConstantRead { name, dynamic_base: false, .. } = ast.get(receiver) else {
            return None;
        };
        let owner = match (name.trim_start_matches("::"), method, argc) {
            ("ENV", "fetch" | "[]", 1) | ("ENV", "values_at", _) => "RBS::Unnamed::ENVClass",
            ("ARGV", "first", 0) => "Array",
            ("Float::NAN", "nan?", 0) => "Float",
            _ => return None,
        };
        let recv = self.type_of(ast, receiver, env, interner);
        let owner_id = self.index.class_id(owner).or_else(|| self.source.class_id(owner));
        let receiver_args = match interner.get(recv) {
            Type::Nominal { class, args } if owner_id == Some(*class) => args.clone(),
            Type::Constant(Scalar::Float(f)) if owner == "Float" && f.is_nan() => Vec::new(),
            _ => return None,
        };
        let overloads = self.index.qualified_method_overloads(owner, method)?;
        // Selection does not need argument types: in the pinned RBS, the
        // single arity-eligible, block-free overload is also the reference's
        // no-match fallback. Decline if a signature reopen changes that fact.
        let mut block_free = overloads.iter().filter(|ov| !ov.block_required);
        let ov = block_free.next()?;
        let arity_matches = |ov: &OverloadSignature| {
            argc >= ov.required_positionals.len()
                && (ov.has_rest_positionals
                    || argc <= ov.required_positionals.len() + ov.optional_positionals.len())
        };
        if !arity_matches(ov)
            || overloads
                .iter()
                .any(|ov| ov.has_required_keywords || ov.has_trailing_positionals)
            || block_free.any(arity_matches)
        {
            return None;
        }
        let params = self.index.class_type_param_names(owner).unwrap_or_default();
        let ty = self.translate_constant_receiver_return(
            &ov.return_type,
            ov,
            params,
            &receiver_args,
            interner,
            0,
        )?;
        if !ov.implicitly_returns_nil {
            return Some(ty);
        }
        // `%a{implicitly-returns-nil}` leaves the rendered/dispatch type
        // unchanged but is not evidence for eliding a falsey edge. Record the
        // side-channel mark for every carrier; the type-level wrapper stays
        // Nominal-only for the typing readers.
        self.note_optimistic_call();
        Some(if matches!(interner.get(ty), Type::Nominal { .. }) {
            interner.intern(Type::Refined {
                base: ty,
                refinement: RefinementId::OPTIMISTIC_NIL_FREE,
            })
        } else {
            ty
        })
    }

    /// The retained return shapes this slice consumes. Decline the whole
    /// answer if a leaf cannot be translated, rather than guessing a facet.
    #[allow(clippy::too_many_arguments)]
    fn translate_constant_receiver_return(
        &self,
        shape: &RetainedParamType,
        ov: &OverloadSignature,
        params: &[&str],
        receiver_args: &[TypeId],
        interner: &mut Interner,
        depth: usize,
    ) -> Option<TypeId> {
        if depth >= 8 {
            return None;
        }
        match shape {
            RetainedParamType::ClassInstance(name, args) => {
                let class = self.index.class_id(name.strip_prefix("::").unwrap_or(name))?;
                let args = args
                    .iter()
                    .map(|arg| {
                        self.translate_constant_receiver_return(
                            arg, ov, params, receiver_args, interner, depth + 1,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(interner.intern(Type::Nominal { class, args }))
            }
            RetainedParamType::Variable(name) => {
                let receiver_param = params.iter().position(|param| param == name);
                if receiver_param.is_some()
                    && (ov.type_param_names.contains(name)
                        || ov.captured_type_params.contains(name))
                {
                    // A method type parameter shadowing the receiver class's
                    // deletes the class binding; captured names read
                    // `Dynamic[top]` (upstream #4077).
                    return Some(interner.untyped());
                }
                if ov.captured_type_params.contains(name) {
                    return Some(interner.untyped());
                }
                if ov.type_param_names.contains(name) {
                    return None;
                }
                receiver_param.and_then(|pos| receiver_args.get(pos).copied())
            }
            RetainedParamType::Literal(scalar) => {
                Some(interner.intern(Type::Constant(scalar.clone())))
            }
            RetainedParamType::Optional(inner) => {
                let value = self.translate_constant_receiver_return(
                    inner, ov, params, receiver_args, interner, depth + 1,
                )?;
                let nil = interner.nil();
                Some(rigor_types::Algebra::join(interner, value, nil))
            }
            RetainedParamType::Other(written) if written == "bool" => {
                let t = interner.intern(Type::Constant(Scalar::Bool(true)));
                let f = interner.intern(Type::Constant(Scalar::Bool(false)));
                Some(rigor_types::Algebra::join(interner, t, f))
            }
            _ => None,
        }
    }

    /// `SelfSubstitute.for` for a `Dynamic` receiver whose RBS return is
    /// `self` (#4031): the gradual top stays on the result. `None` for any
    /// other receiver/return, a receiver with no type arguments (the older
    /// `Dynamic[String]` gap), or a mutator verdict that drops them.
    fn self_substitute_dynamic_return(
        &self,
        recv_ty: TypeId,
        class_name: &str,
        method: &str,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Type::Dynamic(facet) = interner.get(recv_ty).clone() else {
            return None;
        };
        let Type::Nominal { class, args } = interner.get(facet).clone() else {
            return None;
        };
        let facet_class = self
            .index
            .class_name_for_id(class)
            .or_else(|| self.source.class_name_for_id(class))?;
        if facet_class != class_name || args.is_empty() {
            return None;
        }
        let overloads = self.index.method_overloads(class_name, method)?;
        if overloads.is_empty()
            || !overloads
                .iter()
                .all(|ov| matches!(ov.return_shape, RbsConstantShape::SelfType))
        {
            return None;
        }
        let preserves = TYPE_PRESERVING_MUTATORS.contains(&method)
            || (!ELEMENT_ADDERS.contains(&method)
                && !COLLECTION_ADDERS.contains(&method)
                && method != "insert"
                && !crate::ARRAY_MUTATORS.contains(&method)
                && !crate::HASH_MUTATORS.contains(&method)
                && !method.ends_with('!'));
        if !preserves {
            return None;
        }
        let widened: Vec<TypeId> = args
            .iter()
            .map(|&a| self.deep_widen_for_self(a, interner))
            .collect();
        let all_untyped = widened.iter().all(|&a| {
            matches!(interner.get(a), Type::Dynamic(f) if *f == interner.top())
        });
        let inner = if all_untyped {
            interner.intern(Type::Nominal {
                class,
                args: Vec::new(),
            })
        } else {
            interner.intern(Type::Nominal {
                class,
                args: widened,
            })
        };
        Some(interner.intern(Type::Dynamic(inner)))
    }

    /// rigor-rs#775 — the reference `OverloadSelector` pass 0
    /// (`proven_overload.rb`, `overload_selector.rb:find_proven_overload`)
    /// plus its `no_match_fallback`, consulted only where the flat
    /// `method_return` slot found nothing. With every argument a plain value
    /// (a `Constant`, or a `Nominal` with no type arguments —
    /// `ProvenOverload.applies?`), the FIRST overload in declared order that
    /// gradually matches answers the call, but only when it is PROVEN: every
    /// positional parameter it engages is a lone class naming its argument's
    /// own class (`names_arg_class?`), and every overload declared before it
    /// is proven out (`contested?` — each of its parameters disjoint from
    /// every argument's class under both class orderings). When no overload
    /// matches at all the reference fails soft onto the first overload that
    /// does not require a block; the same fallback applies here.
    ///
    /// The strict / alias / gradual passes and the receiver-affinity reorder
    /// the reference falls to when pass 0 declines are NOT ported: a gradual
    /// match that fails the proven tests, and every imprecise-argument call
    /// (whose `#521` union-of-matches this slice does not model), declines
    /// back to the cascade's `Dynamic[top]` — silence, never a guessed class.
    /// Only a BARE class-name `return_form` translates to a `Nominal` (the
    /// reference's translator answers unions, tuples, `self` and literal
    /// returns too); anything else declines.
    fn proven_overload_return(
        &self,
        overloads: &[OverloadSignature],
        recv_ty: TypeId,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // `applies?`: at least one argument and every argument a `Constant`
        // or a `Nominal` with no type arguments.
        if args.is_empty() {
            return None;
        }
        let mut arg_classes: Vec<String> = Vec::with_capacity(args.len());
        let mut all_constant_args = true;
        for &a in args {
            let arg_ty = self.type_of(ast, a, env, interner);
            let name = match interner.get(arg_ty) {
                Type::Constant(s) => folding::scalar_class(s).to_string(),
                Type::Nominal { class, args } if args.is_empty() => {
                    all_constant_args = false;
                    self.index
                        .class_name_for_id(*class)
                        .map(str::to_string)
                        .or_else(|| self.source.class_name_for_id(*class).map(str::to_string))?
                }
                _ => return None,
            };
            arg_classes.push(name);
        }
        // The receiver must be a carrier the reference's RbsDispatch actually
        // reaches. A `Constant` ran ConstantFolding first, so it is admitted
        // only when an argument the fold cannot pin proves the fold declined
        // upstream too: an all-`Constant` call may fold there to a literal
        // (`x = 1; x / 3.0` prints `0.333…`, not `Float`) or a widened
        // nominal this answer would drift — the port's fold is the narrower
        // one. A `BigInt` receiver is that same fold gap (rigor-rs#695),
        // gate or no gate.
        match interner.get(recv_ty) {
            Type::Nominal { .. } => {}
            Type::Constant(s) if !matches!(s, Scalar::BigInt(_)) && !all_constant_args => {}
            _ => return None,
        }
        let argc = arg_classes.len();
        let mut uncontested = true;
        // The `no_match_fallback` answers only where the reference reached the
        // end of EVERY selector pass. An arity-eligible overload that rejected
        // an argument is a safe fallback base only when its `no` came through
        // a lone `ClassInstance` param — a class disjointness the gradual pass
        // proves the same way. An `Alias` / `Interface` / `Variable` / `Other`
        // param rejects here but can still match in the reference's alias or
        // gradual pass, so the fallback would answer an overload its selector
        // never reached (`f.round("x")` — rigor-rs#775 review).
        let mut fallback_ok = true;
        for ov in overloads {
            // A block-free call site never engages a block-REQUIRED overload,
            // and a call carrying no keyword arguments (the caller gates on
            // `args_plain_positional`) never satisfies a required one —
            // `engages_block_shape?` and `KeywordArguments.accepted_by?`.
            let engages = !ov.block_required && !ov.has_required_keywords;
            // Rest and trailing positionals are presence-only in the retained
            // shapes. A trailing param is unreadable whenever the overload
            // could engage; a rest param is unreadable only when the call
            // actually spills into it (`argc > required + optional` — below
            // that it contributes no engaged slot, so the overload is still
            // decidable). An overload that could engage either is neither a
            // safe pick NOR a safe fallback: it might be the match.
            if engages
                && (ov.has_trailing_positionals
                    || (ov.has_rest_positionals
                        && argc > ov.required_positionals.len() + ov.optional_positionals.len()))
                && argc >= ov.required_positionals.len()
            {
                return None;
            }
            let arity_ok = argc >= ov.required_positionals.len()
                && argc <= ov.required_positionals.len() + ov.optional_positionals.len();
            if engages && arity_ok {
                let needed = argc - ov.required_positionals.len();
                let engaged: Vec<&RetainedParamType> = ov
                    .required_positionals
                    .iter()
                    .chain(ov.optional_positionals.iter().take(needed))
                    .collect();
                if engaged
                    .iter()
                    .zip(&arg_classes)
                    .all(|(p, a)| self.index.param_accepts_arg_class(p, a))
                {
                    // The FIRST gradual match — pass 0's pick, contingent on
                    // the proof: uncontested, and every engaged param a lone
                    // class naming its argument's own class.
                    let named = engaged
                        .iter()
                        .zip(&arg_classes)
                        .all(|(p, a)| Self::names_arg_class(p, a));
                    if !uncontested || !named {
                        return None;
                    }
                    return self.overload_bare_class_return(ov, interner);
                }
                if engaged
                    .iter()
                    .any(|p| !matches!(p, RetainedParamType::ClassInstance(..)))
                {
                    fallback_ok = false;
                }
            }
            if !self.overload_proven_out(ov, &arg_classes) {
                uncontested = false;
            }
        }
        if !fallback_ok {
            return None;
        }
        // `no_match_fallback`: nothing matched, so the first overload that
        // does not require a block answers (else `method_types.first`) —
        // read in RECEIVER-AFFINITY order, as the reference reads it: an
        // overlay that prepends a disjoint-sibling arm (`bigdecimal`'s
        // `Integer#/(BigDecimal) -> BigDecimal`) cannot win by position, so
        // `x / "a"` answers `Integer`, not `BigDecimal`.
        let ordered =
            self.receiver_affinity_order(overloads, self.index.class_name_of(interner, recv_ty)?);
        ordered
            .iter()
            .find(|ov| !ov.block_required)
            .or_else(|| ordered.first())
            .and_then(|ov| self.overload_bare_class_return(ov, interner))
    }

    /// The reference `ReceiverAffinity.reorder` (`receiver_affinity.rb`): a
    /// stable partition pulling forward every overload whose positional
    /// parameters all name the receiver's class or a proper RBS ancestor of
    /// it (`param_class_in_ancestry?` — a ClassInstance whose name equals the
    /// receiver's class, or sits above it in `param_arg_ordering`; Optional
    /// and Union walk their members, every other shape disqualifies). A
    /// nullary overload and one with unreadable trailing params carry no
    /// affinity; the rest param is unexamined, as upstream.
    fn receiver_affinity_order<'o>(
        &self,
        overloads: &'o [OverloadSignature],
        self_class: &str,
    ) -> Vec<&'o OverloadSignature> {
        let mut affinity: Vec<&OverloadSignature> = Vec::new();
        let mut other: Vec<&OverloadSignature> = Vec::new();
        for ov in overloads {
            if self.overload_has_receiver_affinity(ov, self_class) {
                affinity.push(ov);
            } else {
                other.push(ov);
            }
        }
        affinity.extend(other);
        affinity
    }

    fn overload_has_receiver_affinity(&self, ov: &OverloadSignature, self_class: &str) -> bool {
        // `required.empty? && optional.empty? && trailing.empty?` disqualifies
        // — a nullary (or rest-only) overload has no param classes to compare.
        // Trailing params are unreadable in the retained shape, so a `(*T, U)`
        // overload lands in the non-affinity bucket either way upstream could.
        if ov.has_trailing_positionals
            || (ov.required_positionals.is_empty() && ov.optional_positionals.is_empty())
        {
            return false;
        }
        ov.required_positionals
            .iter()
            .chain(&ov.optional_positionals)
            .all(|p| self.param_class_in_ancestry(p, self_class))
    }

    fn param_class_in_ancestry(&self, param: &RetainedParamType, self_class: &str) -> bool {
        match param {
            RetainedParamType::ClassInstance(name, _) => {
                let name = name.strip_prefix("::").unwrap_or(name);
                name == self_class
                    || matches!(
                        self.index.param_arg_ordering(self_class, name),
                        rigor_index::ClassOrdering::Subclass
                    )
            }
            RetainedParamType::Optional(inner) => {
                self.param_class_in_ancestry(inner, self_class)
            }
            RetainedParamType::Union(members) => members
                .iter()
                .all(|m| self.param_class_in_ancestry(m, self_class)),
            _ => false,
        }
    }

    /// `names_arg_class?` — the param is a lone class-instance spelling whose
    /// name IS the argument's class (`(Integer)` for an `Integer` arg). The
    /// retained name is already lexically resolved (`(Queue)` inside
    /// `class Thread` stored as `Thread::Queue`), as the reference's
    /// translated `param.class_name` is; a `::`-rooted spelling reads bare.
    fn names_arg_class(param: &RetainedParamType, arg_class: &str) -> bool {
        match param {
            RetainedParamType::ClassInstance(name, _) => {
                name.strip_prefix("::").unwrap_or(name) == arg_class
            }
            _ => false,
        }
    }

    /// `ProvenOverload.proven_out?` — an overload declared before the pick is
    /// proven out when EVERY positional parameter is a plain class disjoint
    /// from every argument's class under both orderings. Union and optional
    /// params recurse; a rest / trailing param is unreadable here and an
    /// alias / interface / variable / literal proves nothing — either way the
    /// overload stays a live contestant and the pick is contested.
    fn overload_proven_out(&self, ov: &OverloadSignature, arg_classes: &[String]) -> bool {
        if ov.has_rest_positionals || ov.has_trailing_positionals {
            return false;
        }
        ov.required_positionals
            .iter()
            .chain(&ov.optional_positionals)
            .all(|p| self.param_proven_disjoint(p, arg_classes))
    }

    fn param_proven_disjoint(&self, param: &RetainedParamType, arg_classes: &[String]) -> bool {
        match param {
            RetainedParamType::ClassInstance(name, _) => arg_classes
                .iter()
                .all(|a| self.index.classes_proven_disjoint(a, name)),
            RetainedParamType::Optional(inner) => {
                self.param_proven_disjoint(inner, arg_classes)
            }
            RetainedParamType::Union(members) => members
                .iter()
                .all(|m| self.param_proven_disjoint(m, arg_classes)),
            _ => false,
        }
    }

    /// The call's answer when the selected overload's `return_form` is a
    /// single class name (`Integer`, `A::B`): its `Nominal`. Every other
    /// written shape — a union, a tuple, `self`/`instance`, `bool`, a literal,
    /// a generic application — is more than this slice translates; `None`
    /// declines back to the cascade's `Dynamic[top]`.
    fn overload_bare_class_return(
        &self,
        ov: &OverloadSignature,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let return_form = ov.return_form.as_str();
        let name = return_form.strip_prefix("::").unwrap_or(return_form);
        // A method type parameter's name is a variable, not a class —
        // `Object#to_yaml`'s `[IO] (IO, …) -> IO` would otherwise resolve
        // `IO` to the class through `class_id` (rigor-rs#775 review).
        // `type_param_bounds` records only BOUNDED params, so an unbounded
        // `[T]` shows up as a `Variable` leaf in the param shapes instead;
        // `type_param_names` covers every method-level parameter directly
        // (including one named in the return alone, rigor-rs#1367).
        if ov.type_param_bounds.iter().any(|(n, _)| *n == name)
            || ov.type_param_names.contains(&name)
            || ov.required_positionals
                .iter()
                .chain(&ov.optional_positionals)
                .any(|p| Self::param_mentions_variable(p, name))
        {
            return None;
        }
        let bare = name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':');
        if !bare {
            return None;
        }
        let class_id = self
            .index
            .class_id(name)
            .or_else(|| self.source.class_id(name))?;
        Some(interner.intern(Type::Nominal {
            class: class_id,
            args: vec![],
        }))
    }

    /// Does `name` occur as a bare type `Variable` anywhere inside a retained
    /// param shape (a `[T]`/bounded `[I < _ToInt]` method parameter's own
    /// spellings — used to spot a `return_form` that is really a variable)?
    fn param_mentions_variable(p: &RetainedParamType, name: &str) -> bool {
        match p {
            RetainedParamType::Variable(v) => *v == name,
            RetainedParamType::ClassInstance(_, args)
            | RetainedParamType::Alias(_, args)
            | RetainedParamType::Interface(_, args)
            | RetainedParamType::Union(args)
            | RetainedParamType::Intersection(args)
            | RetainedParamType::Tuple(args) => {
                args.iter().any(|a| Self::param_mentions_variable(a, name))
            }
            RetainedParamType::Optional(inner) => Self::param_mentions_variable(inner, name),
            RetainedParamType::Record(fields) => fields
                .iter()
                .any(|(_, t, _)| Self::param_mentions_variable(t, name)),
            RetainedParamType::Bool
            | RetainedParamType::Singleton(_)
            | RetainedParamType::Proc(_)
            | RetainedParamType::Other(_)
            | RetainedParamType::Literal(_) => false,
        }
    }

    /// The index half of [`Typer::rbs_dispatch_declines_on_untyped_arg`]:
    /// whether the reference's join over the overloads that match `argc` and a
    /// BLOCK-FREE call site is a single bare nominal — the only shape tier 3's
    /// flat slot can spell faithfully.
    ///
    /// Whether every retained RBS overload of `class_name#method` writes the
    /// literal return type `bool`. This is deliberately a small outcome test,
    /// not a general RBS-type translator: the verbatim forms are already
    /// resolved over the ancestor chain by `method_overloads`, and unanimity
    /// makes overload selection immaterial (including wrong-arity calls, whose
    /// reference value type is still the declared return).
    pub(crate) fn rbs_unanimous_bool_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> bool {
        self.index
            .method_overloads(class_name, method)
            .is_some_and(|overloads| {
                !overloads.is_empty()
                    && overloads.iter().all(|o| o.return_form == "bool")
            })
    }

    /// Translate a core RBS return through the literal arms of the reference
    /// `RbsDispatch.translate_return_type` -> `RbsTypeTranslator`
    /// (`rbs_type_translator.rb`). The flat `method_return` slot names a class
    /// only, so literal returns (`nil`, `bool`, `0`, `"s"`, `:sym`, `true`,
    /// `false`) and optional/union spellings of them (`0?`, `true | false`)
    /// collapsed to `None` and fell through to `Dynamic[top]`. Every retained
    /// overload's return shape is translated with
    /// [`Self::intern_method_return_shape`]; when they all agree on a
    /// constant-valued carrier, that carrier answers. Nominal returns stay on
    /// the existing flat-slot path, and a disagreement or non-constant shape
    /// declines (`None`) so no caller gains a guessed type. `Kernel#<=>`
    /// inherited by another class is the reference's `SPACESHIP_ENVELOPE`
    /// (`Integer | nil`), not the owner's `0?`.
    pub(crate) fn rbs_literal_return(
        &self,
        class_name: &str,
        method: &str,
        singleton: bool,
        has_block: bool,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let bare = class_name.strip_prefix("::").unwrap_or(class_name);
        if method == "<=>"
            && !singleton
            && !matches!(bare, "Kernel" | "Object" | "BasicObject")
            && self
                .index
                .declaring_ancestor(class_name, method)
                .is_some_and(|owner| {
                    matches!(
                        owner.strip_prefix("::").unwrap_or(owner),
                        "Kernel" | "Object" | "BasicObject"
                    )
                })
        {
            let integer = self.nominal_or_untyped("Integer", interner);
            let nil = interner.nil();
            return Some(rigor_types::Algebra::join(interner, integer, nil));
        }
        let overloads = if singleton {
            self.index.singleton_method_overloads(class_name, method)?
        } else {
            self.index.method_overloads(class_name, method)?
        };
        if overloads.is_empty() || overloads.iter().any(|ov| ov.return_override) {
            return None;
        }
        let applicable: Vec<&OverloadSignature> = overloads
            .iter()
            .filter(|ov| has_block || !ov.block_required)
            .collect();
        if applicable.is_empty() {
            return None;
        }
        let mut agreed: Option<TypeId> = None;
        for ov in applicable {
            if const_shape_has_variable(&ov.return_shape) {
                return None;
            }
            let ty = self.intern_method_return_shape(
                &ov.return_shape,
                interner,
                &[],
                class_name,
                singleton,
            )?;
            if !Self::is_constant_shaped(interner, ty) {
                return None;
            }
            match agreed {
                Some(prev) if prev != ty => return None,
                _ => agreed = Some(ty),
            }
        }
        agreed
    }

    /// Reference `ExpressionTyper#widen_optimistic_predicate_constant`
    /// (issue #1172): a folded `true`/`false` nil-collapsing predicate answer
    /// over an `%a{implicitly-returns-nil}` optimistic carrier is a bet, not a
    /// proof, so widen it to the `true | false` union and keep both branches
    /// live (`x = ARGV.first; x = nil if x.nil?; x.upcase` still fires
    /// `call.possible-nil-receiver`). The carrier itself keeps its optimistic
    /// nil-free type.
    fn widen_optimistic_predicate_constant(
        &self,
        recv_ty: TypeId,
        method: &str,
        ty: TypeId,
        interner: &mut Interner,
    ) -> TypeId {
        if !matches!(method, "nil?" | "!")
            || !matches!(interner.get(ty), Type::Constant(Scalar::Bool(_)))
            || !Self::has_optimistic_nil_free(interner, recv_ty)
        {
            return ty;
        }
        let t = interner.intern(Type::Constant(Scalar::Bool(true)));
        let f = interner.intern(Type::Constant(Scalar::Bool(false)));
        rigor_types::Algebra::join(interner, t, f)
    }

    /// The type-level half of the `%a{implicitly-returns-nil}` mark: wrap a
    /// `Nominal` answer so branch certainty declines it (the reference's
    /// `optimistic_carrier?` veto). Non-nominal carriers keep the side-channel
    /// mark in `optimistic_calls` instead; the type-level wrapper stays
    /// Nominal-only so the typing readers are unchanged.
    fn wrap_optimistic_nil_free(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        if matches!(interner.get(ty), Type::Nominal { .. }) {
            interner.intern(Type::Refined {
                base: ty,
                refinement: RefinementId::OPTIMISTIC_NIL_FREE,
            })
        } else {
            ty
        }
    }

    /// Whether `ty` carries the optimistic nil-free marker (directly or inside
    /// a union/refinement carrier), the port's `OptimisticOrigin` mark.
    fn has_optimistic_nil_free(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Refined { refinement, .. }
                if *refinement == RefinementId::OPTIMISTIC_NIL_FREE =>
            {
                true
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                Self::has_optimistic_nil_free(interner, *base)
            }
            Type::Union(members) => members
                .iter()
                .any(|&m| Self::has_optimistic_nil_free(interner, m)),
            Type::Dynamic(facet) => Self::has_optimistic_nil_free(interner, *facet),
            _ => false,
        }
    }

    /// Whether a translated return is a literal/constant carrier (or a union of
    /// them): the narrow surface [`Self::rbs_literal_return`] owns.
    fn is_constant_shaped(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Constant(_) => true,
            Type::Union(members) => {
                !members.is_empty()
                    && members
                        .iter()
                        .all(|&m| matches!(interner.get(m), Type::Constant(_)))
            }
            _ => false,
        }
    }

    /// `true` (keep the flat answer) when the return is non-nilable AND every
    /// candidate declares the same verbatim return. `true` also when the method
    /// retains no overload shapes (nothing to contradict the slot) or when no
    /// candidate matches the arity — the reference then falls back to a SINGLE
    /// overload (`overloads.find { !requires_block } || overloads.first`) and
    /// pins it, exactly as the flat slot does.
    ///
    /// Candidate selection is deliberately PERMISSIVE where the retained shapes
    /// are coarse (a trailing positional does not raise the minimum arity, and
    /// no per-argument type filtering is applied): admitting an extra candidate
    /// can only turn agreement into disagreement, i.e. make the port answer
    /// LESS, which is FP-safe.
    fn rbs_join_is_one_bare_nominal(&self, class_name: &str, method: &str, argc: usize) -> bool {
        // (1) A nilable return — the reference's carrier is `C | nil`.
        if matches!(self.index.method_return_nilable(class_name, method), Some((_, true))) {
            return false;
        }
        // (2) The candidates the reference would join.
        let Some(overloads) = self.index.method_overloads(class_name, method) else {
            return true;
        };
        let mut agreed: Option<&str> = None;
        for ov in &overloads {
            // A block-less call site never engages a block-REQUIRING overload,
            // and the reference skips an overload with a required keyword
            // (`rejects_keyword_required?`) because no keyword is passed here.
            if ov.block_required || ov.has_required_keywords {
                continue;
            }
            if argc < ov.required_positionals.len() {
                continue;
            }
            if !ov.has_rest_positionals
                && !ov.has_trailing_positionals
                && argc > ov.required_positionals.len() + ov.optional_positionals.len()
            {
                continue;
            }
            match agreed {
                None => agreed = Some(ov.return_form.as_str()),
                Some(prev) if prev == ov.return_form => {}
                Some(_) => return false,
            }
        }
        true
    }

    /// Resolve a tier-4b call-site PARAMETER-BINDING descriptor against the
    /// actual call arguments, returning the concrete CORE class NAME the method
    /// returns for THIS call, or `None` to decline (Dynamic, silent).
    ///
    /// 1. The arg at `pb.param_index` must exist (arg count > index) — fewer args
    ///    than required positional params ⇒ decline.
    /// 2. Type that arg under the CURRENT call-site `env` and resolve its CORE
    ///    class; a Dynamic / non-core / source-only arg ⇒ decline (we can only
    ///    witness against core/RBS classes, the existing witness gate).
    /// 3. Walk `pb.chain` through the SAME `method_return` table tier 3 uses: each
    ///    no-arg core method must yield a registered core return; any miss ⇒
    ///    decline. The chain is core-only and uses the already-built index — it
    ///    cannot re-enter the in-source return inference, so there is no recursion
    ///    into the build pass and no fixpoint in this slice.
    fn resolve_param_bound(
        &self,
        ast: &LoweredAst,
        pb: &ParamBoundReturn,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<String> {
        // Gate 1: the bound positional arg must be present.
        let &arg_id = args.get(pb.param_index)?;
        // Gate 2: type the arg under the call-site env; keep only a concrete CORE
        // class (a Dynamic / Constant-of-unknown / source-only carrier ⇒ None).
        let arg_ty = self.type_of(ast, arg_id, env, interner);
        let mut class_name = self.index.class_name_of(interner, arg_ty)?.to_string();
        if !self.index.knows_class(&class_name) {
            return None;
        }
        // Gate 3: walk the no-arg core chain. Each step must yield a registered
        // core return; otherwise decline.
        for step in &pb.chain {
            let ret = self.index.method_return(&class_name, step)?;
            if !self.index.knows_class(ret) {
                return None;
            }
            class_name = ret.to_string();
        }
        Some(class_name)
    }

    /// The positional slice and count a project-`sig/` overload selection
    /// reads: all args for a plain positional call, all but the trailing
    /// static keyword hash for a keyword call (`Widget.with_kw(x: 1)` still
    /// selects the one overload and keeps its union return), and `None` for a
    /// splat/forwarded argument whose positional correspondence is unknown.
    fn project_sig_call_args(
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
    ) -> (&[NodeId], Option<usize>) {
        if args_plain_positional && !args_static_kwhash_tail {
            (args, Some(args.len()))
        } else if args_static_kwhash_tail {
            let n = args.len().saturating_sub(1);
            (&args[..n], Some(n))
        } else {
            (args, None)
        }
    }

    /// rigor-rs#450: the project-`sig/` return of a `Const.method` singleton
    /// call whose receiver constant names a class or module the PROJECT
    /// declares — the singleton twin of tier 4b's project-sig arm, in the
    /// same order (signature ahead of the body), as the reference's
    /// `RbsDispatch` tier sits above its body-inference tiers.
    ///
    /// A project-declared constant types `Dynamic` (the C1 shadow gate), so
    /// the `Singleton` arm below never sees it; this resolves the receiver
    /// NAME lexically instead (longest enclosing prefix first, as Ruby's
    /// lookup does) and types only the call's return, never the class
    /// object. A `::T` receiver resolves at the top level; `expr::T` and
    /// `self::T` decline (no lexical answer). Gated like the instance arm:
    /// the qualified name must be a project-sig class whose chain the
    /// reference can build (`project_sig_chain_ok`). The return comes from
    /// [`Self::project_sig_singleton_answer`] (a nilable return ⇒ `Dynamic`;
    /// a union is `None` in the flat slot ⇒ decline). A root refinement of
    /// the name in scope declines too (`refined_class_object_method`).
    #[allow(clippy::too_many_arguments)]
    fn project_sig_singleton_return(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        name: &str,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Node::ConstantRead { dynamic_base, self_anchored, rooted, .. } = ast.get(receiver) else {
            return None;
        };
        if *dynamic_base || *self_anchored {
            return None;
        }
        let site = ast.get(receiver).span();
        let prefix = self.enclosing_prefix_in(ast, site);
        let raw = if *rooted { format!("::{name}") } else { name.to_string() };
        let qualified = self.source.resolve_declared_constant_at(&prefix, &raw)?;
        if !self.index.is_qualified_project_sig_class(&qualified)
            || !self.index.project_sig_chain_ok(&qualified)
            || self.index.is_synthesized_stub(&qualified)
        {
            return None;
        }
        if self.refined_class_object_method(ast, site, &qualified, method, false) {
            return None;
        }
        let (pos_args, arg_count) =
            Self::project_sig_call_args(args, args_plain_positional, args_static_kwhash_tail);
        self.project_sig_singleton_answer(
            &qualified,
            method,
            arg_count,
            ast,
            pos_args,
            env,
            interner,
        )
    }

    /// rigor-rs#1391 finding 4, hole 1. A project-`sig/` instance method
    /// the receiver's class itself declares, with exactly one overload that
    /// admits this block-free plain-positional call, whose return is a
    /// non-nilable `ClassInstance` with type arguments (`Mk#bs: () ->
    /// Box[String]`). The flat slot already collapsed that to the bare head.
    /// Intern the shape. `None` leaves the bare nominal in place.
    ///
    /// Gates run before [`CoreIndex::qualified_method_overloads`]. These
    /// receivers are source-range ids (`Mk.new`), so they never enter tier 3;
    /// the call site is the tier-4b project-sig return. The same gates keep a
    /// core `String` / `Array` / `Integer` call, and a method the file also
    /// `def`s, off the overload walk.
    #[allow(clippy::too_many_arguments)]
    fn project_sig_generic_instance_return(
        &self,
        class_name: &str,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let ov = self.project_sig_single_admitting_overload(
            class_name,
            method,
            args.len(),
            args_plain_positional,
            args_static_kwhash_tail,
            args_unknown_correspondence,
        )?;
        match &ov.return_shape {
            RbsConstantShape::ClassInstance(_, type_args) if !type_args.is_empty() => {
                let ty = self.intern_method_return_shape(
                    &ov.return_shape,
                    interner,
                    &[],
                    class_name,
                    false,
                );
                if ty.is_some() && ov.implicitly_returns_nil {
                    self.note_optimistic_call();
                }
                ty
            }
            _ => None,
        }
    }

    /// The reference overload selector translates a method `Variable` through
    /// the receiver's class `type_vars` map, so a method variable spelled like
    /// a receiver class parameter is tested against the receiver's type
    /// argument during selection (upstream #4077 shadows it only on the return
    /// path). Returns `false` when a positional parameter that way names a
    /// bound class variable rejects the landed argument's class.
    #[allow(clippy::too_many_arguments)]
    fn project_sig_selection_accepts(
        &self,
        ov: &OverloadSignature,
        class_name: &str,
        receiver_type_args: &[RbsConstantShape],
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        argc: usize,
    ) -> bool {
        let Some(params) = self.index.class_type_param_names(class_name) else {
            return true;
        };
        if params.is_empty() || receiver_type_args.is_empty() {
            return true;
        }
        let positional = ov
            .required_positionals
            .iter()
            .chain(ov.optional_positionals.iter());
        for (idx, param) in positional.enumerate().take(argc) {
            let RetainedParamType::Variable(name) = param else {
                continue;
            };
            let Some((_, bound)) = params
                .iter()
                .zip(receiver_type_args)
                .find(|(n, _)| **n == *name)
            else {
                continue;
            };
            let arg_class = arg_classes
                .and_then(|classes| classes.get(idx).copied())
                .or_else(|| {
                    arg_shapes.and_then(|shapes| shapes.get(idx)).and_then(|shape| {
                        match shape {
                            RbsConstantShape::ClassInstance(n, _) => Some(*n),
                            RbsConstantShape::Literal(scalar) => {
                                Some(folding::scalar_class(scalar))
                            }
                            RbsConstantShape::Nil => Some("NilClass"),
                            _ => None,
                        }
                    })
                });
            let Some(arg_class) = arg_class else {
                continue;
            };
            if !self.index.shape_accepts_arg_class(bound, arg_class) {
                return false;
            }
        }
        true
    }

    /// Project-`sig/` instance return whose selected overload's retained shape
    /// mentions type variables (a method/class parameter, a variable-bearing
    /// tuple or generic application). The concrete-return carrier cannot hold
    /// a tuple, union or parameterized class, so translate through
    /// `intern_method_return_shape` with the shadowed receiver/method type
    /// variables (rigor-rs#1517, upstream #4077). `None` leaves the existing
    /// path in place.
    #[allow(clippy::too_many_arguments)]
    fn project_sig_variable_instance_return(
        &self,
        class_name: &str,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
        env: &TypeEnv,
        interner: &mut Interner,
        recv_ty: TypeId,
    ) -> Option<TypeId> {
        if !(args_plain_positional || args_static_kwhash_tail)
            || args_unknown_correspondence
            || !self.index.is_qualified_project_sig_class(class_name)
            || self
                .source
                .project_declares_method(self.file_key, class_name, method)
        {
            return None;
        }
        let (pos_args, arg_count) =
            Self::project_sig_call_args(args, args_plain_positional, args_static_kwhash_tail);
        let argc = arg_count?;
        let arg_classes = self.rbs_arg_classes(ast, pos_args, env, interner);
        let arg_shapes = self.rbs_arg_shapes(ast, pos_args, env, interner);
        let arg_refs: Option<Vec<&str>> = arg_classes
            .as_ref()
            .map(|v| v.iter().map(String::as_str).collect());
        let receiver_type_args: Vec<RbsConstantShape> = match interner.get(recv_ty) {
            Type::Nominal { args, .. } if !args.is_empty() => args
                .iter()
                .map(|&a| self.rbs_shape_for_type(a, interner))
                .collect(),
            _ => Vec::new(),
        };
        let selected = self.index.select_instance_overloads_for_call(
            class_name,
            method,
            Some(argc),
            false,
            arg_refs.as_deref(),
            arg_shapes.as_deref(),
        )?;
        let [selected_ov] = selected.as_slice() else {
            return None;
        };
        let ov = if self.project_sig_selection_accepts(
            selected_ov,
            class_name,
            &receiver_type_args,
            arg_refs.as_deref(),
            arg_shapes.as_deref(),
            argc,
        ) {
            selected_ov.clone()
        } else {
            // The reference's no-match fallback reads the first non-block-required
            // overload in declared order.
            self.index
                .qualified_method_overloads(class_name, method)?
                .into_iter()
                .find(|candidate| !candidate.block_required)?
        };
        if !const_shape_has_variable(&ov.return_shape) {
            return None;
        }
        let arg_binding_permitted =
            self.arg_binding_permitted(class_name, method, DefKind::Instance);
        let vars = self.project_sig_instance_type_vars(
            &ov,
            class_name,
            &receiver_type_args,
            arg_refs.as_deref(),
            arg_shapes.as_deref(),
            arg_binding_permitted,
        );
        let ty = self.intern_method_return_shape(
            &ov.return_shape,
            interner,
            &vars,
            class_name,
            false,
        )?;
        if ov.implicitly_returns_nil {
            self.note_optimistic_call();
        }
        Some(ty)
    }

    /// A project-`sig/` instance method whose selected overload returns a
    /// union (`def k: () -> (Integer | String)`) or a nilable union
    /// (`Optional(Union)`): the flat return slot drops a union to `None`, and
    /// the concrete-return selector keeps only its truthiness marker. Select
    /// the call-shape-admitting overload through the same
    /// `select_overloads_for_shape` the singleton arm uses (so a keyword call
    /// counts its positional slice, a required keyword does not defeat the
    /// no-argument call, and two compatible no-arg overloads answer the first),
    /// then translate the retained return shape so a local bound from the call
    /// carries the union the reference sees — the exhaustive `case`/`when`
    /// subject needs both members to drop its `nil` arm (issue #1412). Gated
    /// like the generic return arm and restricted to union / optional-union
    /// shapes without type variables.
    #[allow(clippy::too_many_arguments)]
    fn project_sig_union_instance_return(
        &self,
        class_name: &str,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !self.project_sig_instance_shape_gated(
            class_name,
            method,
            args_plain_positional,
            args_static_kwhash_tail,
            args_unknown_correspondence,
        ) {
            return None;
        }
        let (pos_args, arg_count) =
            Self::project_sig_call_args(args, args_plain_positional, args_static_kwhash_tail);
        let argc = arg_count?;
        let arg_classes = self.rbs_arg_classes(ast, pos_args, env, interner);
        let arg_shapes = self.rbs_arg_shapes(ast, pos_args, env, interner);
        let arg_refs: Option<Vec<&str>> =
            arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
        let selected = self.index.select_instance_overloads_for_call(
            class_name,
            method,
            Some(argc),
            false,
            arg_refs.as_deref(),
            arg_shapes.as_deref(),
        )?;
        let [ov] = selected.as_slice() else {
            return None;
        };
        let is_union = matches!(&ov.return_shape, RbsConstantShape::Union(_));
        let is_optional_union = matches!(
            &ov.return_shape,
            RbsConstantShape::Optional(inner)
                if matches!(inner.as_ref(), RbsConstantShape::Union(_))
        );
        if !(is_union || is_optional_union) || const_shape_has_variable(&ov.return_shape) {
            return None;
        }
        let ty = self.intern_method_return_shape(&ov.return_shape, interner, &[], class_name, false);
        if ty.is_some() && ov.implicitly_returns_nil {
            self.note_optimistic_call();
        }
        ty
    }

    /// The positional-correspondence gate for a project-`sig/` instance return
    /// whose retained shape carries a union / optional union: plain positional
    /// or a static keyword tail (positional count excludes the keyword hash),
    /// never a splat / forwarded argument; the method must be the project-sig
    /// class's own declaration and not a Ruby `def` in the file.
    fn project_sig_instance_shape_gated(
        &self,
        class_name: &str,
        method: &str,
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
    ) -> bool {
        (args_plain_positional || args_static_kwhash_tail)
            && !args_unknown_correspondence
            && self.index.is_qualified_project_sig_class(class_name)
            && self.index.instance_declared_own(class_name, method)
            && !self
                .source
                .project_declares_method(self.file_key, class_name, method)
    }

    /// The implicit-self twin of [`Self::project_sig_union_instance_return`]:
    /// a bare `value` / `k` call inside a project-`sig/` class whose own RBS
    /// method returns a union. Without it the implicit-self path answers only
    /// the union's truthiness marker, and an exhaustive `case`/`when` on the
    /// bound local keeps its `nil` arm (issue #1412).
    pub(crate) fn project_sig_union_implicit_self_return(
        &self,
        qual: &str,
        kind: DefKind,
        method: &str,
        args: &[NodeId],
        has_block: bool,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !args.is_empty() || has_block {
            return None;
        }
        if !self.index.is_qualified_project_sig_class(qual)
            && !self.index.is_project_sig_class(qual)
        {
            return None;
        }
        let overloads = match kind {
            DefKind::Instance => self.index.qualified_method_overloads(qual, method),
            DefKind::Singleton => self.index.qualified_singleton_method_overloads(qual, method),
        }?;
        let mut admitted = overloads
            .into_iter()
            .filter(|ov| !ov.block_required && !ov.has_required_keywords && overload_arity_admits(ov, 0));
        let ov = admitted.next()?;
        if admitted.next().is_some() {
            return None;
        }
        if !matches!(ov.return_shape, RbsConstantShape::Union(_))
            || const_shape_has_variable(&ov.return_shape)
        {
            return None;
        }
        let ty = self.intern_method_return_shape(
            &ov.return_shape,
            interner,
            &[],
            qual,
            kind == DefKind::Singleton,
        );
        if ty.is_some() && ov.implicitly_returns_nil {
            self.note_optimistic_call();
        }
        ty
    }

    /// rigor-rs#1391 finding 4, hole 2. The flat return slot missed because
    /// the overloads disagree (`Foo#b2: (Box[Integer]) -> nil |
    /// (Box[String]) -> Integer`). Feed the call's argument shapes to the
    /// concrete-return selector the source-named and singleton arms already
    /// use. `None` leaves the existing decline (`Dynamic`).
    #[allow(clippy::too_many_arguments)]
    fn project_sig_disagreeing_instance_return(
        &self,
        class_name: &str,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
        env: &TypeEnv,
        interner: &mut Interner,
        recv_ty: TypeId,
    ) -> Option<TypeId> {
        if !self.project_sig_instance_return_args_gated(
            class_name,
            method,
            args_plain_positional,
            args_static_kwhash_tail,
            args_unknown_correspondence,
        ) {
            return None;
        }
        let arg_classes = self.rbs_arg_classes(ast, args, env, interner);
        let arg_shapes = self.rbs_arg_shapes(ast, args, env, interner);
        let arg_refs: Option<Vec<&str>> = arg_classes
            .as_ref()
            .map(|v| v.iter().map(String::as_str).collect());
        let receiver_type_args: Vec<RbsConstantShape> = match interner.get(recv_ty) {
            Type::Nominal { args, .. } if !args.is_empty() => args
                .iter()
                .map(|&a| self.rbs_shape_for_type(a, interner))
                .collect(),
            _ => Vec::new(),
        };
        let arg_binding_permitted =
            self.arg_binding_permitted(class_name, method, DefKind::Instance);
        let ret = self
            .index
            .concrete_instance_return_for_call_with_receiver_args_and_binding(
                class_name,
                method,
                Some(args.len()),
                false,
                arg_refs.as_deref(),
                arg_shapes.as_deref(),
                &receiver_type_args,
                arg_binding_permitted,
            )?;
        Some(self.intern_rbs_concrete_return(ret, interner))
    }

    /// The one overload that admits a block-free plain-positional call, when
    /// the method is an own project-`sig/` instance declaration and no other
    /// overload admits. A multi-overload method (`b2`) is `None` so it goes
    /// through the concrete-return selector instead of the first overload's
    /// shape.
    fn project_sig_single_admitting_overload(
        &self,
        class_name: &str,
        method: &str,
        argc: usize,
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
    ) -> Option<OverloadSignature> {
        if !self.project_sig_instance_return_args_gated(
            class_name,
            method,
            args_plain_positional,
            args_static_kwhash_tail,
            args_unknown_correspondence,
        ) {
            return None;
        }
        let overloads = self.index.qualified_method_overloads(class_name, method)?;
        let mut admitted = overloads.into_iter().filter(|ov| {
            !ov.block_required
                && !ov.has_required_keywords
                && overload_arity_admits(ov, argc)
        });
        let ov = admitted.next()?;
        if admitted.next().is_some() {
            return None;
        }
        Some(ov)
    }

    /// Shared fence for finding 4. Both index checks run before any overload
    /// walk. A method the project also `def`s in Ruby is left to tier 4b.
    fn project_sig_instance_return_args_gated(
        &self,
        class_name: &str,
        method: &str,
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
    ) -> bool {
        args_plain_positional
            && !args_static_kwhash_tail
            && !args_unknown_correspondence
            && self.index.is_qualified_project_sig_class(class_name)
            && self.index.instance_declared_own(class_name, method)
            && !self
                .source
                .project_declares_method(self.file_key, class_name, method)
    }

    /// The reference's `arg_binding_permitted?` gate (rigor-rs#1372): binding
    /// method type variables from argument positions is declined when a
    /// project top-level def or a project definition of the method on the
    /// receiver's own class (same kind) shadows the RBS method. A source
    /// superclass or mixin definition is deliberately not consulted (the
    /// reference's `discovered_method?` is a direct-owner read).
    pub(crate) fn arg_binding_permitted(
        &self,
        class_name: &str,
        method: &str,
        kind: DefKind,
    ) -> bool {
        if self.source.is_toplevel_def(self.file_key, method) {
            return false;
        }
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        match kind {
            DefKind::Instance => {
                !self.source.project_declares_method(self.file_key, key, method)
            }
            DefKind::Singleton => {
                !self.source.project_declares_singleton_method(key, method)
            }
        }
    }

    /// The project-`sig/` answer for `qualified.method`, shared by the
    /// `Singleton` arm (issue #168) and [`Self::project_sig_singleton_return`]
    /// once each has gated the receiver: a tuple return, else the flat
    /// bare class. A NILABLE return (`String?`, `instance?`) answers
    /// `Dynamic` — the instance arm's `method_return_nilable` decline; the
    /// flat slot alone would answer the non-nil class (rigor-rs#450). `None`
    /// when the signature names no return the index can mint.
    #[allow(clippy::too_many_arguments)]
    fn project_sig_singleton_answer(
        &self,
        qualified: &str,
        method: &str,
        arg_count: Option<usize>,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // A union/intersection/alias/generic return is invisible to the flat
        // head-class slot. When exactly one overload admits the call shape,
        // lower it through the method-return translator (alias expansion and
        // method type-variable substitution included); `Array[Integer] |
        // Array[String]` and `Box[top]` then keep their type arguments, which
        // downstream dispatch consumes. Optional and rest positionals admit
        // the call, while trailing positionals, required keywords and a
        // required block do not.
        if let Some(n) = arg_count {
            let arg_classes = (args.len() == n)
                .then(|| self.rbs_arg_classes(ast, args, env, interner))
                .flatten();
            let arg_shapes = (args.len() == n)
                .then(|| self.rbs_arg_shapes(ast, args, env, interner))
                .flatten();
            let arg_refs: Option<Vec<&str>> = arg_classes
                .as_ref()
                .map(|v| v.iter().map(String::as_str).collect());
            if let Some(selected) = self.index.select_singleton_overloads_for_call(
                qualified,
                method,
                arg_count,
                false,
                arg_refs.as_deref(),
                arg_shapes.as_deref(),
            ) {
                if selected.len() == 1 {
                    let ov = &selected[0];
                    let arg_binding_permitted =
                        self.arg_binding_permitted(qualified, method, DefKind::Singleton);
                    let vars = self.singleton_shape_type_vars(
                        qualified,
                        ov,
                        arg_refs.as_deref(),
                        arg_shapes.as_deref(),
                        arg_binding_permitted,
                    );
                    if let Some(ty) = self.intern_method_return_shape(
                        &ov.return_shape,
                        interner,
                        &vars,
                        qualified,
                        true,
                    ) {
                        if ov.implicitly_returns_nil {
                            self.note_optimistic_call();
                        }
                        return Some(ty);
                    }
                }
            }
        }
        if let Some(shapes) = self.index.receiver_singleton_tuple_return(qualified, method) {
            return Some(self.intern_rbs_tuple(&shapes, interner));
        }
        if let Some((ret, nilable)) =
            self.index.receiver_singleton_method_return_nilable(qualified, method)
        {
            if nilable {
                return Some(interner.untyped());
            }
            if let Some(class_id) = self.index.class_id(ret).or_else(|| self.source.class_id(ret)) {
                return Some(interner.intern(Type::Nominal { class: class_id, args: vec![] }));
            }
        }
        // rigor-rs#1381: a plain return whose static type the port cannot
        // intern (`Comparable`, an alias record, `self`, a proc, an
        // intersection) still carries the reference's truthiness. Keep the
        // legacy short-key flat tier's answer ahead of this fallback: the
        // extends/inheritance tests rely on that slot (which resolves a
        // different owner than the qualified overload walk in some chains).
        if let Some(ret) = self
            .index
            .singleton_method_return(qualified, method)
            .or_else(|| self.index.singleton_method_return_block_free(qualified, method))
        {
            if self.index.class_id(ret).or_else(|| self.source.class_id(ret)).is_some() {
                return None;
            }
        }
        let arg_classes = arg_count.and_then(|n| {
            (args.len() == n)
                .then(|| self.rbs_arg_classes(ast, args, env, interner))
                .flatten()
        });
        let arg_shapes = arg_count.and_then(|n| {
            (args.len() == n)
                .then(|| self.rbs_arg_shapes(ast, args, env, interner))
                .flatten()
        });
        let arg_refs: Option<Vec<&str>> =
            arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
        let arg_binding_permitted =
            self.arg_binding_permitted(qualified, method, DefKind::Singleton);
        if let Some(ret) = self
            .index
            .concrete_singleton_return_for_call_with_receiver_args_and_binding(
                qualified,
                method,
                arg_count,
                false,
                arg_refs.as_deref(),
                arg_shapes.as_deref(),
                &[],
                arg_binding_permitted,
            )
        {
            return Some(self.intern_rbs_concrete_return(ret, interner));
        }
        None
    }

    /// The method type-variable bindings for one project-sig overload: the
    /// receiver class's declared type parameters zipped with its type
    /// arguments, after the reference's `receiver_variables_shadowed`
    /// (#4027/#4077), plus the method's own positional bindings. A colliding
    /// method parameter shadows the class parameter (leaving the map so the
    /// argument position can bind it); a name the ancestor substitution
    /// captured reads `Dynamic[top]` and binds from nothing.
    #[allow(clippy::too_many_arguments)]
    fn project_sig_instance_type_vars(
        &self,
        ov: &OverloadSignature,
        class_name: &str,
        receiver_type_args: &[RbsConstantShape],
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        arg_binding_permitted: bool,
    ) -> Vec<(&'static str, RbsConstantShape)> {
        let mut vars = Vec::new();
        if let Some(params) = self.index.class_type_param_names(class_name) {
            for (name, arg) in params.iter().zip(receiver_type_args) {
                vars.push((*name, arg.clone()));
            }
        }
        for name in &ov.type_param_names {
            if let Some(pos) = vars.iter().position(|(n, _)| n == name) {
                if ov.captured_type_params.contains(name) {
                    vars[pos].1 = RbsConstantShape::Unknown;
                } else {
                    vars.remove(pos);
                }
            }
        }
        if !arg_binding_permitted {
            return vars;
        }
        let argc = arg_shapes
            .map(|s| s.len())
            .or_else(|| arg_classes.map(|c| c.len()));
        let Some(argc) = argc else {
            return vars;
        };
        let required = ov.required_positionals.len();
        let arity_admits = ov.has_rest_positionals
            || (argc >= required && argc <= required + ov.optional_positionals.len());
        if !arity_admits {
            return vars;
        }
        let params = ov
            .required_positionals
            .iter()
            .chain(ov.optional_positionals.iter());
        for (idx, param) in params.enumerate().take(argc) {
            let RetainedParamType::Variable(name) = param else {
                continue;
            };
            if !ov.type_param_names.contains(name)
                || ov.captured_type_params.contains(name)
            {
                continue;
            }
            let bound = arg_shapes
                .and_then(|shapes| shapes.get(idx))
                .cloned()
                .or_else(|| {
                    arg_classes
                        .and_then(|classes| classes.get(idx))
                        .map(|class| self.rbs_shape_for_arg_class(class))
                });
            let Some(bound) = bound else {
                continue;
            };
            if let Some(entry) = vars.iter_mut().find(|(n, _)| *n == *name) {
                entry.1 = RbsConstantShape::union_of([entry.1.clone(), bound]);
            } else {
                vars.push((*name, bound));
            }
        }
        vars
    }

    /// Method type-variable bindings for a singleton project-sig return:
    /// a positional parameter that is a bare `Variable(X)` binds `X` to the
    /// argument's shape (`[X] (X) -> (X? & String)` called with `nil`).
    pub(crate) fn singleton_shape_type_vars(
        &self,
        class_name: &str,
        ov: &OverloadSignature,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        arg_binding_permitted: bool,
    ) -> Vec<(&'static str, RbsConstantShape)> {
        self.project_sig_instance_type_vars(
            ov,
            class_name,
            &[],
            arg_classes,
            arg_shapes,
            arg_binding_permitted,
        )
    }

    fn rbs_shape_for_arg_class(&self, class: &str) -> RbsConstantShape {
        match class {
            "NilClass" => RbsConstantShape::Nil,
            "FalseClass" => RbsConstantShape::Literal(Scalar::Bool(false)),
            "TrueClass" => RbsConstantShape::Literal(Scalar::Bool(true)),
            _ => self
                .index
                .class_id(class)
                .and_then(|id| self.index.class_name_for_id(id))
                .map(|name| RbsConstantShape::ClassInstance(name, Vec::new()))
                .unwrap_or(RbsConstantShape::Unknown),
        }
    }

    /// The `'static` spelling of a project-`sig/` class the source registry
    /// named. Source-range ids are not in [`CoreIndex::class_name_for_id`],
    /// and [`RbsConstantShape::ClassInstance`] needs the index's interned key
    /// so overload selection can see `Box[String]` rather than `Unknown`.
    fn static_project_class_name(&self, name: &str) -> Option<&'static str> {
        if !self.index.is_qualified_project_sig_class(name)
            && !self.index.is_project_sig_class(name)
        {
            return None;
        }
        self.index
            .project_sig_declared_names()
            .into_iter()
            .find(|n| *n == name)
    }

    /// Convert an interned receiver type argument into the retained shape the
    /// index's RBS translator reads (`Box[top]` ⇒ `T = top`).
    pub(crate) fn rbs_shape_for_type(
        &self,
        ty: TypeId,
        interner: &Interner,
    ) -> RbsConstantShape {
        match interner.get(ty) {
            Type::Top => RbsConstantShape::Top,
            Type::Bottom => RbsConstantShape::Bot,
            Type::Constant(Scalar::Nil) => RbsConstantShape::Nil,
            Type::Constant(scalar) => RbsConstantShape::Literal(scalar.clone()),
            Type::Nominal { class, args } => {
                let name = self.index.class_name_for_id(*class).or_else(|| {
                    self.source
                        .class_name_for_id(*class)
                        .and_then(|n| self.static_project_class_name(n))
                });
                match name {
                    Some(name) => RbsConstantShape::ClassInstance(
                        name,
                        args.iter()
                            .map(|&a| self.rbs_shape_for_type(a, interner))
                            .collect(),
                    ),
                    None => RbsConstantShape::Unknown,
                }
            }
            Type::Singleton(class) => self
                .index
                .class_name_for_id(*class)
                .map(RbsConstantShape::ClassSingleton)
                .unwrap_or(RbsConstantShape::Unknown),
            Type::Union(members) => RbsConstantShape::Union(
                members
                    .iter()
                    .map(|&m| self.rbs_shape_for_type(m, interner))
                    .collect(),
            ),
            Type::Intersection(members) => RbsConstantShape::Intersection(
                members
                    .iter()
                    .map(|&m| self.rbs_shape_for_type(m, interner))
                    .collect(),
            ),
            Type::Tuple(elems) => RbsConstantShape::Tuple(
                elems
                    .iter()
                    .map(|&e| self.rbs_shape_for_type(e, interner))
                    .collect(),
            ),
            Type::Refined { base, .. } => self.rbs_shape_for_type(*base, interner),
            Type::FloatRange(_) => RbsConstantShape::ClassInstance("Float", Vec::new()),
            _ => RbsConstantShape::Unknown,
        }
    }

    /// Whether a refinement in effect at `site` (a `using M` of a project
    /// module, whose lexical region runs from the call to the end of its
    /// innermost class/module scope — or of the file) defines `method` on a
    /// root a class object reaches — `Object` / `Module` / `Kernel` /
    /// `BasicObject`, `Class` when the receiver is not itself a module
    /// (`refine(Class)` does not reach `Comparable.name` — rigor-rs#467's
    /// control), or a module the object may extend (an unreadable term
    /// answers `true` — the decline side). Mirrors the rules driver's
    /// `refinement_reaches` / `refined_using_regions` scan.
    /// Whether the block-free overloads of an inherited class-object method
    /// disagree on their return form. A single overload (or an agreeing set)
    /// is not this case: `Integer.name(*[])` still answers `String`.
    fn class_object_block_free_returns_disagree(&self, class_name: &str, method: &str) -> bool {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        let receiver_is_module = self.index.is_module(key)
            || self.index.is_qualified_module(key)
            || self.source.project_declares_module(key) == Some(true);
        let base = if receiver_is_module { "Module" } else { "Class" };
        let Some(overloads) = self.index.method_overloads(base, method) else {
            return false;
        };
        let mut forms = overloads
            .iter()
            .filter(|ov| !ov.block_required)
            .map(|ov| ov.return_form.as_str());
        let Some(first) = forms.next() else {
            return false;
        };
        forms.any(|form| form != first)
    }

    /// `(definite positional, unknown correspondence)` of the call whose
    /// receiver node is `receiver`. Only consulted for a non-plain class-object
    /// call, so the scan is not on the plain-positional hot path.
    fn call_positional_flags(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
    ) -> Option<(bool, bool)> {
        ast.iter().find_map(|(_, node)| match node {
            Node::Call {
                receiver: Some(r),
                method: m,
                args_have_definite_positional,
                args_unknown_correspondence,
                ..
            } if *r == receiver && m == method => {
                Some((*args_have_definite_positional, *args_unknown_correspondence))
            }
            _ => None,
        })
    }

    /// Bind a lone method-level type variable from the call's argument shapes
    /// (`[T] (T) -> Array[T]` with `1` → `T = 1`). Declines unless exactly one
    /// block-free overload declares the variable as a positional parameter,
    /// and unless [`Self::class_object_arg_binding_permitted`] — the
    /// reference's `arg_binding_permitted?`. A source-only class object is
    /// dispatched with a nil scope, so `Foo.const_set(:A, 1)` stays unbound
    /// while `Integer.const_set` still binds.
    fn class_object_method_type_vars(
        &self,
        class_name: &str,
        method: &str,
        receiver_is_module: bool,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Vec<(&'static str, RbsConstantShape)> {
        if !self.class_object_arg_binding_permitted(class_name, method) {
            return Vec::new();
        }
        let Some(shapes) = arg_shapes else {
            return Vec::new();
        };
        let base = if receiver_is_module { "Module" } else { "Class" };
        let Some(overloads) = self.index.method_overloads(base, method) else {
            return Vec::new();
        };
        let block_free: Vec<&OverloadSignature> = overloads
            .iter()
            .filter(|ov| !ov.block_required)
            .collect();
        let [ov] = block_free.as_slice() else {
            return Vec::new();
        };
        let mut vars = Vec::new();
        for (param, shape) in ov
            .required_positionals
            .iter()
            .chain(ov.optional_positionals.iter())
            .zip(shapes.iter())
        {
            if let RetainedParamType::Variable(name) = param {
                if ov.type_param_names.contains(name) {
                    if ov.captured_type_params.contains(name) {
                        if !vars.iter().any(|(n, _)| *n == *name) {
                            vars.push((*name, RbsConstantShape::Unknown));
                        }
                    } else if let Some(entry) =
                        vars.iter_mut().find(|(n, _)| *n == *name)
                    {
                        entry.1 =
                            RbsConstantShape::union_of([entry.1.clone(), shape.clone()]);
                    } else {
                        vars.push((*name, shape.clone()));
                    }
                }
            }
        }
        vars
    }

    /// The reference's `arg_binding_permitted?` for an inherited class-object
    /// method (`rbs_dispatch.rb`).
    ///
    /// A class the RBS environment does not know — including `class Foo <
    /// String` — is retried through `try_user_class_fallback` with `scope:
    /// nil, call_node: nil`, so the presence gate declines binding before the
    /// discovery probes. An RBS-known receiver (bundled or project `sig/`)
    /// keeps the direct dispatch; binding then declines for a top-level def
    /// or a discovered singleton method on that class. `discovered_method?`
    /// is a direct-owner read and the call-site kind is `:singleton` (the
    /// receiver is a class object), so an instance `def` or a def on a
    /// different class does not decline.
    fn class_object_arg_binding_permitted(&self, class_name: &str, method: &str) -> bool {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        // `rbs_class_known?`: qualified registry, or a genuine top-level decl.
        // `knows_class` would treat a short-key collision (`class Status` vs
        // `Process::Status`) as known and bind.
        let known = self.index.knows_qualified_class(key)
            || (!key.contains("::") && self.index.knows_toplevel_class(key));
        known && self.arg_binding_permitted(key, method, DefKind::Singleton)
    }

    /// Resolve an inherited base-instance method on a class/module object
    /// (`Class` -> `Module` -> `Object` -> `Kernel` -> `BasicObject`, or
    /// `Module` -> `Object` -> ... for a module object) through the ordinary
    /// instance-method overload tables, with `self` bound to the class object
    /// (`Singleton[class_id]`) and `instance` to `Nominal[class_id]`.
    ///
    /// Source definitions in a class the RBS environment does not know
    /// (`class Foo; def self.inspect = nil; end`, `class << self`, `extend M`,
    /// or a source reopen of `Class` / `Module` / `Object` / `Kernel`) run
    /// ahead of the base RBS answer on the reference, so the base fallback
    /// declines there. For an RBS-known class the reference's RBS dispatch
    /// still answers the inherited declaration; the caller's source tier does
    /// not override it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn singleton_base_method_answer(
        &self,
        class_name: &str,
        class_id: rigor_types::ClassId,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if self.index.singleton_receiver_failed(class_name)
            || self.index.is_synthesized_stub(class_name)
        {
            return None;
        }
        if self.singleton_base_source_declines(class_name, method) {
            return None;
        }
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        let receiver_is_module = self.index.is_module(key)
            || self.index.is_qualified_module(key)
            || self.source.project_declares_module(key) == Some(true);
        let shape = self.index.singleton_base_method_return_shape(
            class_name,
            receiver_is_module,
            method,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
        )?;
        // A single method-level type variable (`[T] (T) -> Array[T]`) binds
        // to the argument's shape when `arg_binding_permitted?` allows it, so
        // `Integer.zlist(1)` is `Array[1]` rather than `Array[Dynamic[top]]`
        // (rigor-rs#1395). A source-only receiver does not bind. Multi-overload
        // returns are not rewritten.
        let type_vars = self.class_object_method_type_vars(
            class_name,
            method,
            receiver_is_module,
            arg_shapes,
        );
        match self.intern_method_return_shape_for_receiver(
            &shape,
            interner,
            &type_vars,
            class_name,
            class_id,
            true,
        ) {
            Some(ty) => Some(ty),
            // The base method resolved, but its return is `untyped` / `class`
            // or a class with no `ClassId` in the port's core id table. Keep
            // the reference translator's static truthiness (`Method` and
            // `UnboundMethod` are truthy even though this port cannot mint
            // their Nominal), so a condition on the result does not invent a
            // nil arm; otherwise answer `Dynamic[top]` (not a later tier's
            // guess).
            None => Some(match self.index.constant_shape_truthiness(&shape) {
                Some(true) => self.intern_rbs_truthiness(true, interner),
                Some(false) => self.intern_rbs_truthiness(false, interner),
                None => interner.untyped(),
            }),
        }
    }

    /// Whether a project SOURCE definition on a class the RBS environment does
    /// not know (`!knows_class && !knows_qualified_class`) wins over the
    /// inherited base RBS method on the reference. RBS-known classes keep
    /// their RBS answer (`Integer.inspect` with a source `def self.inspect`
    /// still reads `String` on the oracle).
    fn singleton_base_source_declines(&self, class_name: &str, method: &str) -> bool {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.index.knows_class(key) || self.index.knows_qualified_class(key) {
            return false;
        }
        if self.source.singleton_def_may_be_declared(key, method)
            || self.source.singleton_open_names_through_ancestors(key)
            || self.source.singleton_unknown_mixin(self.index, key)
        {
            return true;
        }
        const BASES: [&str; 5] = ["Class", "Module", "Object", "Kernel", "BasicObject"];
        BASES.iter().any(|base| {
            self.source.project_declares_method(self.file_key(), base, method)
                || self
                    .source
                    .project_declares_method_through_ancestors(self.file_key(), base, method)
        })
    }

    /// Whether `ast` mentions any `using` / `refine` call, memoized by AST
    /// address (one Typer types many files in sig-gen / annotate).
    fn file_has_using_or_refine(&self, ast: &LoweredAst) -> bool {
        let key = ast.uid() as usize;
        let mut memo = self.file_refinement_memo.borrow_mut();
        if let Some((k, v)) = *memo {
            if k == key {
                return v;
            }
        }
        let has = ast.iter().any(|(_, node)| {
            matches!(
                node,
                Node::Call { method, .. } if method == "using" || method == "refine"
            )
        });
        *memo = Some((key, has));
        has
    }

    pub(crate) fn refined_class_object_method(
        &self,
        ast: &LoweredAst,
        site: rigor_parse::Span,
        receiver_class: &str,
        method: &str,
        source_only: bool,
    ) -> bool {
        if !self.file_has_using_or_refine(ast) {
            return false;
        }
        // Prefer the driver-populated scope table; recompute only when this
        // Typer was built without one (sig-gen / annotate paths).
        let owned_scopes;
        let scopes: &[(rigor_parse::Span, Vec<String>)] = if self.lexical_scopes.is_empty() {
            owned_scopes = crate::lexical_scopes(ast);
            &owned_scopes
        } else {
            self.lexical_scopes
        };
        let file_end = ast.iter().map(|(_, n)| n.span().1).max().unwrap_or(0);
        // A QUALIFIED name (`File::Constants`) needs the qualified lookup —
        // `refine(Class)` must not silence a module object's `name`
        // (rigor-rs#467 review).
        let recv_is_module: bool = self.index.is_module(receiver_class)
            || self.index.is_qualified_module(receiver_class)
            || self.source.project_declares_module(receiver_class) == Some(true);
        for (_, n) in ast.iter() {
            let Node::Call {
                receiver: None,
                method: m,
                args,
                span,
                ..
            } = n
            else {
                continue;
            };
            if m != "using" || args.len() != 1 || span.1 > site.0 {
                continue;
            }
            let Node::ConstantRead {
                name,
                dynamic_base: false,
                self_anchored: false,
                rooted,
                ..
            } = ast.get(args[0])
            else {
                continue;
            };
            let enclosing = scopes
                .iter()
                .filter(|(s, _)| s.0 <= span.0 && span.1 <= s.1)
                .min_by_key(|(s, _)| s.1 - s.0);
            let (end, prefix): (usize, &[String]) = match enclosing {
                Some((s, p)) => (s.1, p.as_slice()),
                None => (file_end, &[]),
            };
            if !(span.1 <= site.0 && site.0 < end) {
                continue;
            }
            let raw = if *rooted { format!("::{name}") } else { name.to_string() };
            let Some(module) = self.source.resolve_declared_constant_at(prefix, &raw) else {
                continue;
            };
            for row in self.source.refinements_of(&module) {
                if !(row.names_wildcard || row.names.iter().any(|x| x == method)) {
                    continue;
                }
                match row.target.as_deref() {
                    None => return true,
                    // A source-only class object's own name is not on its
                    // singleton lookup (`refine Foo` does not replace
                    // `Class#inspect`). Known singletons keep the exact match.
                    Some(t)
                        if !source_only
                            && t.strip_prefix("::").unwrap_or(t)
                                == receiver_class
                                    .strip_prefix("::")
                                    .unwrap_or(receiver_class) =>
                    {
                        return true
                    }
                    // `Module#inspect` sits on the class-object walk, so a
                    // refinement of it wins. `Object` / `Kernel` /
                    // `BasicObject` do not win over `Class#inspect` on a
                    // source-only class (the reference keeps `String`).
                    Some(t)
                        if ["Object", "Module", "Kernel", "BasicObject"].contains(&t)
                            && !(source_only && t != "Module") =>
                    {
                        return true
                    }
                    Some("Class") => {
                        if !recv_is_module {
                            return true;
                        }
                    }
                    // A module the class object may extend; an unknown
                    // constant may be one.
                    Some(t) => {
                        let known_not_module =
                            match self.source.resolve_declared_constant_at(prefix, t) {
                                Some(q) => self.source.project_declares_module(&q) == Some(false),
                                None => {
                                    self.index.knows_class(t)
                                        || self.index.knows_qualified_class(t)
                                }
                            };
                        if !known_not_module {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Reference `MethodDispatcher::ShapeDispatch` (`shape_dispatch.rb`)
    /// refinement projections over the carriers the port can name
    /// (rigor-rs#696):
    ///
    /// - `integer_to_s_projection` — `Integer#to_s` / `#inspect` on a bare
    ///   `Nominal[Integer]` answer `decimal-int-string` (no argument, or a
    ///   `Constant[10]` base); any other single argument answers
    ///   `non-empty-string` (`to_s(base)` never returns `""`, but a
    ///   non-decimal base's digits match no registered refinement). More
    ///   than one argument declines.
    /// - `float_to_s_projection` — `Float#to_s` / `#inspect` (no argument)
    ///   answer `non-empty-string`: a bare `Float` admits `NaN` / the
    ///   infinities, so the floor is the total non-empty conversion.
    /// - `dispatch_integer_range` — `to_s` on an `IntegerRange` whose lower
    ///   bound is provably `>= 0` (a signed range declines entirely — the
    ///   result could carry a `-`). The base argument must be statically
    ///   known: a non-`Constant` base declines to RBS, unlike the
    ///   `Nominal[Integer]` tier's non-empty floor.
    /// - `REFINED_STRING_PROJECTIONS` (the `decimal_int` rows) —
    ///   `upcase` / `downcase` on `decimal-int-string` are `refined_self`:
    ///   digit-only strings are case-invariant.
    /// - `dispatch_string_binary_from_arg` — `String + non-empty-string` is
    ///   `non-empty-string` (the argument guarantees it) and `String * 0` is
    ///   `""`; these apply to ANY `String`-typed receiver in the reference,
    ///   so the arms sit on the `Nominal`/`Refined`/`Difference` rows alike.
    /// - `empty_removal_projection` on `non-empty-string` —
    ///   `size`/`length`/`bytesize` are `positive-int`, `empty?` is `false`,
    ///   the `NON_EMPTY_STRING_PRESERVING_UNARY` family keeps the
    ///   difference, `+` keeps it for any argument, and `*` repeats it for a
    ///   provably positive count (`* 0` is `""`).
    ///
    /// Returns `None` (declines) for every other method or receiver — the
    /// caller then runs ordinary RBS dispatch on the carrier's erased base
    /// class, which is exactly what ShapeDispatch's own
    /// `dispatch_nominal_size` fallback does.
    fn refinement_projection(
        &self,
        ast: &LoweredAst,
        recv_ty: TypeId,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match interner.get(recv_ty).clone() {
            Type::Nominal { class, .. } => match self.index.class_name_for_id(class) {
                Some("Integer") => self
                    .integer_to_s_projection(ast, method, args, env, interner)
                    .or_else(|| {
                        self.integer_binary_projection(ast, method, args, env, interner)
                    }),
                Some("Float") => self.float_to_s_projection(method, args, interner),
                // `nominal_projection` + `dispatch_nominal_size`: the
                // arg-driven String rows first, then the size selectors.
                Some(name @ ("String" | "Array" | "Hash" | "Set" | "Range")) => {
                    (if name == "String" {
                        self.string_binary_projection(ast, method, args, env, interner)
                    } else {
                        None
                    })
                    .or_else(|| self.size_returning_projection(name, method, args, interner))
                }
                _ => None,
            },
            Type::IntegerRange { min, .. } => {
                // `dispatch_integer_range` handles `to_s` only, and only when
                // the range cannot produce a leading `-` (`inspect` declines).
                if method == "to_s" && min.is_some_and(|lo| lo >= 0) {
                    let base = self.to_s_base_argument(ast, args, env, interner)?;
                    Some(if base == 10 {
                        self.decimal_int_string(interner)?
                    } else {
                        self.non_empty_string(interner)?
                    })
                } else if method == "abs" && args.is_empty() && min.is_some_and(|lo| lo >= 0) {
                    // A non-negative `IntegerRange#abs` is the range itself
                    // (ShapeDispatch keeps the bounded carrier rather than
                    // widening to `Nominal[Integer]`).
                    Some(recv_ty)
                } else {
                    None
                }
            }
            Type::FloatRange(range) => {
                // A non-negative `FloatRange#abs` is the range itself
                // (`try_fold_unary_float_range`); other FloatRange unary folds
                // decline to the RBS Float tier.
                if method == "abs" && args.is_empty() && range.min_value() >= 0.0 {
                    Some(recv_ty)
                } else {
                    None
                }
            }
            Type::Refined { base, refinement } => {
                if !self.is_refined_string(interner, base, refinement) {
                    return None;
                }
                match method {
                    // `%i[decimal_int upcase|downcase] => :refined_self`.
                    "upcase" | "downcase" if args.is_empty() => Some(recv_ty),
                    // `dispatch_refined` delegates the size selectors to the
                    // String nominal tier (`non-negative-int`).
                    "size" | "length" | "bytesize" if args.is_empty() => {
                        Some(interner.intern(Type::IntegerRange { min: Some(0), max: None }))
                    }
                    // The `Refined` rows ShapeDispatch delegates to the
                    // String nominal fallback for.
                    "+" | "*" => {
                        self.string_binary_projection(ast, method, args, env, interner)
                    }
                    _ => None,
                }
            }
            Type::Difference { base, removed } => {
                if self.empty_witness_base_class(interner, base, removed) != Some("String") {
                    return None;
                }
                self.non_empty_string_projection(ast, recv_ty, method, args, env, interner)
            }
            _ => None,
        }
    }

    /// `integer_to_s_projection` (`shape_dispatch.rb`): `to_s` /
    /// `inspect` on a bare `Nominal[Integer]`.
    fn integer_to_s_projection(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match method {
            "inspect" if args.is_empty() => self.decimal_int_string(interner),
            "to_s" => match args.len() {
                0 => self.decimal_int_string(interner),
                1 => {
                    let arg_ty = self.type_of(ast, args[0], env, interner);
                    if Self::decimal_base(interner, arg_ty) {
                        self.decimal_int_string(interner)
                    } else {
                        self.non_empty_string(interner)
                    }
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// `float_to_s_projection` (`shape_dispatch.rb`): `to_s` / `inspect`
    /// (no argument) on a bare `Nominal[Float]` floor at `non-empty-string`.
    fn float_to_s_projection(
        &self,
        method: &str,
        args: &[NodeId],
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if matches!(method, "to_s" | "inspect") && args.is_empty() {
            self.non_empty_string(interner)
        } else {
            None
        }
    }

    /// `dispatch_integer_binary_from_arg` (`shape_dispatch.rb`):
    /// `Integer * Constant[0]` is `Constant[0]` on any Integer receiver.
    fn integer_binary_projection(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if method != "*" || args.len() != 1 {
            return None;
        }
        let arg_ty = self.type_of(ast, args[0], env, interner);
        if matches!(interner.get(arg_ty), Type::Constant(Scalar::Int(0))) {
            Some(interner.intern(Type::Constant(Scalar::Int(0))))
        } else {
            None
        }
    }

    /// `SIZE_RETURNING_NOMINALS` + `dispatch_nominal_size` / the
    /// `Refined`/`Difference` delegation (`shape_dispatch.rb`): the
    /// `size`-family selectors on a nominal collection/String tighten the
    /// RBS `Integer` to `non_negative_int`. The `Refined[String]` delegate
    /// takes the same `0..` answer (a `decimal-int-string` may be `"0"`);
    /// the `non-empty-string` `Difference` has its own `positive-int` arm in
    /// [`Self::non_empty_string_projection`].
    fn size_returning_projection(
        &self,
        class_name: &str,
        method: &str,
        args: &[NodeId],
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !args.is_empty() {
            return None;
        }
        let selector = match class_name {
            "String" => matches!(method, "length" | "size" | "bytesize"),
            "Array" | "Hash" | "Set" | "Range" => matches!(method, "size" | "length" | "count"),
            _ => return None,
        };
        if selector {
            Some(interner.intern(Type::IntegerRange { min: Some(0), max: None }))
        } else {
            None
        }
    }

    /// `decimal_base?` (`shape_dispatch.rb`): the `to_s` base argument is
    /// decimal iff it pins `Constant[10]`.
    fn decimal_base(interner: &Interner, arg_ty: TypeId) -> bool {
        matches!(interner.get(arg_ty), Type::Constant(Scalar::Int(10)))
    }

    /// `base_argument` (`shape_dispatch.rb`) for the `IntegerRange` tier:
    /// the `to_s` base must be a statically known `Constant` Integer —
    /// anything else declines (`None`), including an untyped argument.
    fn to_s_base_argument(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<i64> {
        match args {
            [] => Some(10),
            [arg] => {
                let arg_ty = self.type_of(ast, *arg, env, interner);
                match interner.get(arg_ty) {
                    Type::Constant(Scalar::Int(v)) => Some(*v),
                    // A Bignum `Constant` is an Integer too, and never 10.
                    Type::Constant(Scalar::BigInt(_)) => Some(-1),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `dispatch_string_binary_from_arg` (`shape_dispatch.rb`): the
    /// arg-driven `String` projections shared by every `String`-typed
    /// receiver — `+` on a `non-empty-string` argument and `* 0`.
    fn string_binary_projection(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let [arg] = args else { return None };
        let arg_ty = self.type_of(ast, *arg, env, interner);
        match method {
            "+" if self.non_empty_string_compatible(interner, arg_ty) => {
                self.non_empty_string(interner)
            }
            "*" if matches!(interner.get(arg_ty), Type::Constant(Scalar::Int(0))) => {
                Some(interner.intern(Type::Constant(Scalar::Str(String::new()))))
            }
            _ => None,
        }
    }

    /// The `+`-only half of the String projections an op-write expands to
    /// (`local_variable_operator_write` dispatches `a + v` as the plain
    /// call, `shape_dispatch.rb`): a `non-empty-string` ENTRY keeps its
    /// difference for any argument (`empty_string_binary` — concatenation
    /// cannot empty a non-empty buffer), a String-typed entry with a
    /// `non-empty-string` argument takes the arg-driven fold
    /// (`dispatch_string_binary_from_arg`), and a String-typed argument
    /// alone answers the RBS erasure `String#+(String) -> String` the
    /// plain-call dispatch already gives (`s.clear; s += ""` is `String`
    /// on the oracle, rigor-rs#774). `None` — the caller falls to the
    /// constant fold / decline — for a `Constant` entry (the literal fold
    /// owns it) or a non-String side.
    pub(crate) fn string_op_write_projection(
        &self,
        entry: TypeId,
        v_ty: TypeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // `non_empty_string_projection`'s `("+", 1)` row — first, because a
        // `Difference` entry answers for ANY argument type.
        if let Type::Difference { base, removed } = interner.get(entry).clone() {
            if self.empty_witness_base_class(interner, base, removed) == Some("String") {
                return Some(entry);
            }
        }
        // "Any String-typed receiver (including Nominal, Refined, and
        // Difference fallbacks)" — a `Constant` entry (or a union of
        // them) is the literal fold's (`LiteralStringFolding` answers it
        // first upstream: `c ? "a" : "b"` then `+= "c"` folds exactly),
        // and every other carrier declines.
        let constant_carrier = |ty: TypeId| match interner.get(ty) {
            Type::Constant(_) => true,
            Type::Union(ms) => {
                !ms.is_empty()
                    && ms.iter()
                        .all(|&m| matches!(interner.get(m), Type::Constant(_)))
            }
            _ => false,
        };
        if constant_carrier(entry) {
            return None;
        }
        if !self.string_erased_carrier(interner, entry) {
            return None;
        }
        if self.non_empty_string_compatible(interner, v_ty) {
            return self.non_empty_string(interner);
        }
        if self.string_erased_carrier(interner, v_ty) {
            return self
                .index
                .class_id("String")
                .map(|class| interner.intern(Type::Nominal { class, args: vec![] }));
        }
        None
    }

    /// Whether `ty` erases to `String` — the carrier set the `String#+`
    /// dispatch answers for: a `String` `Nominal`, a String predicate
    /// `Refined`, a String-witnessed `Difference`, a String `Constant`, or
    /// a `Union` whose members all do.
    fn string_erased_carrier(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty).clone() {
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => true,
            Type::Nominal { class, .. } => self.index.class_name_for_id(class) == Some("String"),
            Type::Refined { base, .. } => match interner.get(base).clone() {
                Type::Nominal { class, .. } => {
                    self.index.class_name_for_id(class) == Some("String")
                }
                _ => false,
            },
            Type::Difference { base, removed } => {
                self.empty_witness_base_class(interner, base, removed) == Some("String")
            }
            Type::Union(ms) => {
                !ms.is_empty() && ms.iter().all(|&m| self.string_erased_carrier(interner, m))
            }
            _ => false,
        }
    }

    /// `empty_removal_projection` (`shape_dispatch.rb`) over a
    /// `non-empty-string` (`Difference[String, Constant[""]]`) receiver.
    fn non_empty_string_projection(
        &self,
        ast: &LoweredAst,
        recv_ty: TypeId,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match (method, args.len()) {
            // `size_returning_for_empty_removal` — String selectors.
            ("size" | "length" | "bytesize", 0) => Some(interner.intern(
                Type::IntegerRange { min: Some(1), max: None },
            )),
            // `empty_predicate_projection` — a non-empty String's `empty?`.
            ("empty?", 0) => Some(interner.intern(Type::Constant(Scalar::Bool(false)))),
            // `NON_EMPTY_STRING_PRESERVING_UNARY` — case and order
            // transforms never reduce a string to `""`.
            ("upcase" | "downcase" | "capitalize" | "swapcase" | "reverse", 0) => {
                Some(recv_ty)
            }
            // `empty_string_binary`: concatenation keeps non-emptiness for
            // ANY argument type.
            ("+", 1) => Some(recv_ty),
            // `non_empty_string_repeat`: `* 0` is `""`, a provably positive
            // count keeps the difference, anything else declines to RBS.
            ("*", 1) => {
                let arg_ty = self.type_of(ast, args[0], env, interner);
                match interner.get(arg_ty) {
                    Type::Constant(Scalar::Int(0)) => {
                        Some(interner.intern(Type::Constant(Scalar::Str(String::new()))))
                    }
                    Type::Constant(Scalar::Int(v)) if *v > 0 => Some(recv_ty),
                    // A positive Bignum is past `i64` — always `>= 1`.
                    Type::Constant(Scalar::BigInt(d)) if !d.starts_with('-') => {
                        Some(recv_ty)
                    }
                    Type::IntegerRange { min: Some(0), max: Some(0) } => {
                        Some(interner.intern(Type::Constant(Scalar::Str(String::new()))))
                    }
                    Type::IntegerRange { min: Some(lo), .. } if *lo >= 1 => Some(recv_ty),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `Type::Combinator.non_empty_string_compatible?` — the carrier is a
    /// non-empty String `Constant`, a `non-empty-string` `Difference`
    /// itself, an `Intersection` with such a member, or a `Union` whose
    /// members all are.
    fn non_empty_string_compatible(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty).clone() {
            // `Constant then type.value.is_a?(String) && !type.value.empty?`
            // — the arm the `+` fold's argument takes: a non-empty literal
            // guarantees the concatenation is non-empty
            // (`dispatch_string_binary_from_arg`, rigor-rs#774).
            Type::Constant(Scalar::Str(s)) => !s.is_empty(),
            // A broken-UTF-8 String is never empty (rigor-rs#280).
            Type::Constant(Scalar::BrokenStr(_)) => true,
            Type::Difference { base, removed } => {
                self.empty_witness_base_class(interner, base, removed) == Some("String")
            }
            Type::Intersection(ms) => ms
                .iter()
                .any(|&m| self.non_empty_string_compatible(interner, m)),
            Type::Union(ms) => {
                !ms.is_empty()
                    && ms.iter()
                        .all(|&m| self.non_empty_string_compatible(interner, m))
            }
            _ => false,
        }
    }

    /// `Difference#removes_empty_witness?` (`type/difference.rb`): `removed`
    /// is the empty witness of a `Nominal` base (`""` for String, `0` for
    /// Integer, `Tuple[]` for Array, `HashShape{}` for Hash); answers the
    /// base's class name when it is.
    fn empty_witness_base_class(
        &self,
        interner: &Interner,
        base: TypeId,
        removed: TypeId,
    ) -> Option<&'static str> {
        let Type::Nominal { class, .. } = interner.get(base) else {
            return None;
        };
        let name = self.index.class_name_for_id(*class)?;
        let is_empty_witness = match name {
            "String" => {
                matches!(interner.get(removed), Type::Constant(Scalar::Str(s)) if s.is_empty())
            }
            "Integer" => matches!(interner.get(removed), Type::Constant(Scalar::Int(0))),
            "Array" => matches!(interner.get(removed), Type::Tuple(elems) if elems.is_empty()),
            "Hash" => {
                matches!(interner.get(removed), Type::HashShape(members, false) if members.is_empty())
            }
            _ => return None,
        };
        is_empty_witness.then_some(name)
    }

    /// The receiver is the `Refined[String, decimal_int]` carrier —
    /// `decimal-int-string`, the only `Refined` the port mints today.
    fn is_refined_string(&self, interner: &Interner, base: TypeId, refinement: RefinementId) -> bool {
        refinement == RefinementId::DECIMAL_INT
            && matches!(
                interner.get(base),
                Type::Nominal { class, .. }
                    if self.index.class_name_for_id(*class) == Some("String")
            )
    }

    /// Explicit `self.nil?` in a modelled self context (rigor-rs#1212).
    /// Mirrors the reference's `type_of(SelfNode)` → `scope.self_type`:
    /// `Nominal[path]` / `Singleton[path]` fold from the core nil? signature,
    /// while a nil `self_type` (top level, receiver-bearing def) stays
    /// Dynamic.
    fn fold_explicit_self_nil_question(
        &self,
        ast: &LoweredAst,
        site: rigor_parse::Span,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let (qual, singleton) = match self.call_self(ast, site) {
            crate::dead::CallSelf::Instance(qual) => (qual, false),
            crate::dead::CallSelf::Singleton(qual) => (qual, true),
            crate::dead::CallSelf::Unmodelled => return None,
        };
        let scalar = match self.core_nil_answer(&qual, singleton) {
            Some(is_nil) => Scalar::Bool(is_nil),
            None => self.self_nil_literal(&qual, singleton)?,
        };
        Some(interner.intern(Type::Constant(scalar)))
    }

    /// Reference `MathFolding#try_dispatch` / `fold_unary` for `sqrt` on a
    /// numeric constant (rigor-rs#1378). Other Math functions are left as a
    /// coverage gap.
    fn math_sqrt_fold(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let arg_ty = self.type_of(ast, arg, env, interner);
        let value = match interner.get(arg_ty) {
            Type::Constant(Scalar::Int(n)) => *n as f64,
            Type::Constant(Scalar::Float(f)) if f.is_finite() => *f,
            _ => return None,
        };
        if value < 0.0 {
            return None;
        }
        let result = value.sqrt();
        if !result.is_finite() {
            return None;
        }
        Some(interner.intern(Type::Constant(Scalar::Float(result))))
    }

    /// Kernel#nil? / NilClass#nil? inhabitance fold (rigor-rs#1207).
    /// `Some(Constant[bool])` when every inhabitant is nil or none is;
    /// `None` when the receiver may be either (or is an optimistic nil-free
    /// read the reference would widen back to `bool`).
    fn fold_nil_question(&self, ty: TypeId, interner: &mut Interner) -> Option<TypeId> {
        self.nil_question_answer(ty, interner)
            .map(|is_nil| interner.intern(Type::Constant(Scalar::Bool(is_nil))))
    }

    /// The concrete class names of a plain positional argument list when every
    /// argument types to a scalar or nominal (rigor-rs#1311). `None` keeps
    /// the overload selection on arity/block shape alone.
    pub(crate) fn rbs_arg_classes(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Vec<String>> {
        let mut out = Vec::with_capacity(args.len());
        for &arg in args {
            let ty = self.type_of(ast, arg, env, interner);
            let name = match interner.get(ty) {
                Type::Constant(scalar) => folding::scalar_class(scalar).to_string(),
                Type::Nominal { class, .. } => self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .map(str::to_string)?,
                _ => return None,
            };
            out.push(name);
        }
        Some(out)
    }

    /// The retained type shapes of a plain positional argument list when every
    /// argument types to a scalar or nominal (rigor-rs#1361): literal ranges
    /// keep their endpoints and nominal arguments keep their type arguments so
    /// overload selection can check generic parameter type arguments instead of
    /// treating every generic parameter as undecidable.
    pub(crate) fn rbs_arg_shapes(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Vec<RbsConstantShape>> {
        let mut out = Vec::with_capacity(args.len());
        for &arg in args {
            let ty = self.type_of(ast, arg, env, interner);
            match interner.get(ty) {
                Type::Constant(_) | Type::Nominal { .. } => {
                    out.push(self.rbs_shape_for_type(ty, interner));
                }
                _ => return None,
            }
        }
        Some(out)
    }

    /// Whether the receiver of a `.class` call is a construct the reference
    /// types as a non-nil value while the port leaves it untyped
    /// (rigor-rs#1311): regexp/proc literals, `__FILE__`, `binding`,
    /// `method(...)`, an anonymous `Struct`/`Data`/`Class` instance, or an
    /// ivar whose class-level writes the reach index proves precise.
    fn class_receiver_known_non_nil(&self, ast: &LoweredAst, receiver: NodeId) -> bool {
        match ast.get(receiver) {
            Node::RegexpLit { .. } | Node::Lambda { .. } => true,
            Node::Other { span, jump: None } => ast.is_source_file(*span),
            Node::VariableRead { name, span } if crate::def_local_marks::is_ivar(name) => {
                self.ivar_reach_is_typed(ast, name, *span)
            }
            Node::Call { receiver: None, method, args, block_body, .. } if block_body.is_empty() => {
                match method.as_str() {
                    "binding" => {
                        args.is_empty()
                            && !self.source.project_defines_method_name("binding")
                    }
                    "method" => {
                        args.len() == 1
                            && !self.source.project_defines_method_name("method")
                    }
                    _ => false,
                }
            }
            Node::Call { receiver: Some(inner), method, .. } if method == "new" => {
                matches!(
                    ast.get(*inner),
                    Node::Call { receiver: Some(base), method: inner_method, .. }
                        if matches!(inner_method.as_str(), "new" | "define")
                            && matches!(
                                ast.get(*base),
                                Node::ConstantRead { name, dynamic_base: false, .. }
                                    if matches!(name.as_str(), "Struct" | "Data" | "Class")
                            )
                )
            }
            _ => false,
        }
    }

    /// The class name RBS dispatch reads off a receiver, unwrapping a
    /// `Dynamic` static facet the way the reference's `receiver_descriptor`
    /// does (`rbs_dispatch.rb:530`: `when Type::Dynamic then
    /// facet_descriptor(receiver.static_facet)`). `Dynamic[top]` still
    /// resolves to `None`; `CoreIndex::class_name_of` itself stays
    /// Dynamic-blind for the rule-side witnesses, as the reference's
    /// `concrete_class_name` also declines a `Dynamic`.
    fn dispatch_class_name(&self, interner: &Interner, ty: TypeId) -> Option<&'static str> {
        match interner.get(ty) {
            Type::Dynamic(facet) => self.dispatch_class_name(interner, *facet),
            _ => self.index.class_name_of(interner, ty),
        }
    }

    /// rigor-rs#1347: whether the receiver type's definition failed to build
    /// on the reference, so a `nil?` call reads `Dynamic[top]` there instead
    /// of folding to a `Constant[bool]`. A `nil` literal is exempt: the
    /// reference's `NIL_UNARY` constant fold answers `nil.nil?` even when
    /// `NilClass` fails to build.
    fn receiver_type_build_failed(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Constant(Scalar::Nil) => false,
            Type::Constant(scalar) => {
                self.index.instance_receiver_failed(folding::scalar_class(scalar))
            }
            Type::Nominal { class, .. } => self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class))
                .is_some_and(|name| {
                    // rigor-rs#1378: a failed MODULE still answers `nil?`
                    // through the reference's `Object` fallback; only a failed
                    // CLASS reads `Dynamic[top]`. Prefer the exact qualified
                    // entry (`receiver_is_module`) so a nested module twin
                    // never hides a failed top-level class (#1400).
                    if self.index.receiver_is_module(name) {
                        return false;
                    }
                    // rigor-rs#1400: a class whose qualified chain is
                    // incomplete (e.g. `class X < Nope`, a failed superclass or
                    // mixin link) fails `build_instance` on the reference even
                    // when the entry itself was not blanked.
                    self.index.instance_receiver_failed(name)
                        || (self.index.knows_qualified_class(name)
                            && !self.index.qualified_chain_complete(name))
                }),
            Type::Tuple(_) => self.index.instance_receiver_failed("Array"),
            Type::HashShape(_, _) => self.index.instance_receiver_failed("Hash"),
            // rigor-rs#1363: an `IntegerRange` is an `Integer` value, not a
            // `Range` instance (reference `value_class` maps it to `"Integer"`).
            Type::IntegerRange { .. } => self.index.instance_receiver_failed("Integer"),
            Type::FloatRange(_) => self.index.instance_receiver_failed("Float"),
            Type::Singleton(class) => self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class))
                .is_some_and(|name| self.index.singleton_receiver_failed(name)),
            Type::Union(members) => members
                .iter()
                .any(|&member| self.receiver_type_build_failed(member, interner)),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.receiver_type_build_failed(*base, interner)
            }
            _ => false,
        }
    }

    fn nil_question_answer(&self, ty: TypeId, interner: &Interner) -> Option<bool> {
        if self.receiver_type_build_failed(ty, interner) {
            return None;
        }
        match interner.get(ty) {
            Type::Refined { refinement, .. }
                if *refinement == RefinementId::RBS_TRUTHY =>
            {
                Some(false)
            }
            Type::Refined { refinement, .. }
                if *refinement == RefinementId::RBS_FALSEY =>
            {
                Some(true)
            }
            Type::Constant(Scalar::Nil) => Some(true),
            Type::Constant(_) => Some(false),
            Type::Nominal { class, .. } => {
                let name = self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class));
                Some(name == Some("NilClass"))
            }
            Type::Tuple(_)
            | Type::HashShape(_, _)
            | Type::Singleton(_)
            | Type::IntegerRange { .. }
            | Type::FloatRange(_) => Some(false),
            Type::Union(members) => {
                let mut saw_true = false;
                let mut saw_false = false;
                for &m in members {
                    match self.nil_question_answer(m, interner) {
                        Some(true) => saw_true = true,
                        Some(false) => saw_false = true,
                        None => return None,
                    }
                    if saw_true && saw_false {
                        return None;
                    }
                }
                match (saw_true, saw_false) {
                    (true, false) => Some(true),
                    (false, true) => Some(false),
                    _ => None,
                }
            }
            Type::Refined {
                refinement: RefinementId::OPTIMISTIC_NIL_FREE,
                ..
            } => None,
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.nil_question_answer(*base, interner)
            }
            // A `Dynamic` facet dispatches `nil?` through its facet class
            // (`Dynamic[Class]` → `Class` → `false`), matching the reference's
            // `receiver_descriptor` unwrap. A union facet has no single
            // descriptor there, so the predicate stays unknown.
            Type::Dynamic(facet) => match interner.get(*facet) {
                Type::Union(_) | Type::Top | Type::Bottom => None,
                _ => self.nil_question_answer(*facet, interner),
            },
            _ => None,
        }
    }

    /// `Type::Combinator.decimal_int_string` — `Refined[String, :decimal_int]`.
    fn decimal_int_string(&self, interner: &mut Interner) -> Option<TypeId> {
        let class = self.index.class_id("String")?;
        let base = interner.intern(Type::Nominal { class, args: vec![] });
        Some(interner.intern(Type::Refined {
            base,
            refinement: RefinementId::DECIMAL_INT,
        }))
    }

    /// `Type::Combinator.non_empty_string` —
    /// `Difference[String, Constant[""]]`.
    pub(crate) fn non_empty_string(&self, interner: &mut Interner) -> Option<TypeId> {
        let class = self.index.class_id("String")?;
        let base = interner.intern(Type::Nominal { class, args: vec![] });
        let empty = interner.intern(Type::Constant(Scalar::Str(String::new())));
        Some(rigor_types::Algebra::difference(interner, base, empty))
    }

    /// Issue #479 — reference `LiteralStringFolding.fold_concat`
    /// (`literal_string_folding.rb`, the tier after ConstantFolding, which
    /// never folds these two mutators): `<<` / `concat` with one argument, a
    /// literal-bearing receiver and a literal-bearing argument answers
    /// `literal-string` (`& non-empty-string`), a carrier the port does not
    /// model. The caller types the call untyped (silent), as the oversized-fold
    /// decline does, instead of the RBS `-> self` `String`, which witnessed
    /// `"a".concat("b").zzz`. (A `Dynamic[String]` would still dispatch a
    /// chained call on its `String` facet, `.upcase.zzz`, where the reference's
    /// carrier stays a refinement.) A Dynamic argument may be a
    /// `literal-string` the port lost (an oversized fold), so it declines too.
    /// The reference ignores a block here, and so does this check.
    ///
    /// A bare-local receiver typed plain `String` declines as well (and so
    /// does a self-returning call on one, see below): a rule
    /// re-types an enclosing call's receiver (`c.concat("d").zzz`) under the
    /// env AT that enclosing call, which already carries this very call's
    /// content-mutation widening of `c` (`"c"` → `String`), while the reference
    /// typed `c` before the mutation. The port cannot tell that widening from a
    /// genuine `String` binding, so both stay silent (a coverage loss on the
    /// genuine one, never a diagnostic).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn literal_concat_declines(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        recv_ty: TypeId,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        if !matches!(method, "<<" | "concat") || args.len() != 1 {
            return false;
        }
        // The reference folds these to the receiver `Constant` (`ConstantFolding
        // CONSTANT_SELF_RETURNERS`, the unary `+@` / `-@`, `to_s` / `to_str`);
        // the port types them `String`, so `"a".dup.concat("b")` reads a plain
        // `String` receiver the reference keeps literal.
        let self_returner = |n: &Node| match n {
            Node::Call { receiver: Some(_), method, args, block_body, .. } => {
                args.is_empty()
                    && block_body.is_empty()
                    && matches!(
                        method.as_str(),
                        "freeze" | "itself" | "dup" | "clone" | "+@" | "-@" | "to_s" | "to_str"
                    )
            }
            _ => false,
        };
        let recv_node = ast.get(receiver);
        let local_string_receiver = (matches!(recv_node, Node::LocalVariableRead { .. })
            || self_returner(recv_node))
            && matches!(interner.get(recv_ty), Type::Nominal { args, .. } if args.is_empty())
            && self.index.class_name_of(interner, recv_ty) == Some("String");
        // Phase 2.4: a floored local is `Dynamic[String]`; v0.4.9's literal
        // concat/`<<` stays silent downstream, so decline here too rather than
        // dispatching the RBS `-> self` `String` and inventing a chained typo.
        let dynamic_string_receiver = matches!(interner.get(recv_ty), Type::Dynamic(_))
            && self.dispatch_class_name(interner, recv_ty) == Some("String");
        if !(literal_string_compatible(recv_ty, interner)
            || local_string_receiver
            || dynamic_string_receiver)
        {
            return false;
        }
        let arg_ty = self.type_of(ast, args[0], env, interner);
        literal_string_compatible(arg_ty, interner)
            || matches!(interner.get(arg_ty), Type::Dynamic(_))
    }
}

/// Reference `Type::Combinator.literal_string_compatible?`, over the carriers
/// the port models: a `Constant<String>`, or a union whose every member is
/// one. (The `literal-string` refinement itself the port never mints.)
fn literal_string_compatible(ty: TypeId, interner: &Interner) -> bool {
    match interner.get(ty) {
        Type::Constant(rigor_types::Scalar::Str(_) | rigor_types::Scalar::BrokenStr(_)) => true,
        Type::Union(members) => {
            !members.is_empty() && members.iter().all(|&m| literal_string_compatible(m, interner))
        }
        _ => false,
    }
}

/// Outcome of folding a `Constant<Range>` union through the reference's
/// generic `ConstantFolding` set path.
enum ConstantRangeUnionFold {
    /// The deduped results fit the reference's `UNION_FOLD_OUTPUT_LIMIT`.
    Folded(TypeId),
    /// The result set exceeded the output cap; the reference declines the
    /// fold and lets `RbsDispatch` distribute over the union members.
    Capped,
    /// The method is not a `RANGE_CATALOG` leaf for this path, a member's
    /// fold declined, or no member produced a foldable result.
    NotApplicable,
}

impl crate::Typer<'_> {
    /// Whether `ty` is a single `Constant<Range>` or a union whose every
    /// member is one (rigor-rs#1259).
    fn is_constant_range_receiver(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Constant(Scalar::Range(_)) => true,
            Type::Union(members) => {
                !members.is_empty()
                    && members
                        .iter()
                        .all(|&m| matches!(interner.get(m), Type::Constant(Scalar::Range(_))))
            }
            _ => false,
        }
    }

    /// Fold a union of `Constant<Range>` members through the reference's
    /// generic `ConstantFolding` set path (`try_fold_unary_set`): each member
    /// runs the `RANGE_CATALOG` leaf `fold_range_catalog_unary`, and the
    /// successful results are deduped by value and capped at the reference's
    /// `UNION_FOLD_OUTPUT_LIMIT` (8) distinct results. Past the cap the fold
    /// declines (`Capped`) so the caller can run the `RbsDispatch` fallback —
    /// never an uncapped union of constants (rigor-rs#1273). Widened results
    /// (`WidenedResult`) are kept out of the cap and unioned by class name,
    /// matching `build_constant_type`.
    fn fold_constant_range_union(
        &self,
        members: &[TypeId],
        method: &str,
        interner: &mut Interner,
    ) -> ConstantRangeUnionFold {
        const UNION_FOLD_OUTPUT_LIMIT: usize = 8;
        if !folding::range_catalog_unary_allowed(method) {
            return ConstantRangeUnionFold::NotApplicable;
        }
        let mut scalars: Vec<Scalar> = Vec::new();
        let mut widened: Vec<&'static str> = Vec::new();
        for &member in members {
            let Type::Constant(Scalar::Range(range)) = interner.get(member).clone() else {
                return ConstantRangeUnionFold::NotApplicable;
            };
            // `None` — this member's fold was skipped (Ruby raised / result not
            // scalar); a `Declined` outcome is the whole-fold oversized-String
            // decline.
            let Some(outcome) = folding::fold_range_catalog_unary(&range, method) else {
                continue;
            };
            match outcome {
                folding::FoldOutcome::Value(scalar) => {
                    if !scalars.contains(&scalar) {
                        scalars.push(scalar);
                    }
                }
                folding::FoldOutcome::Widened(class) => {
                    if !widened.contains(&class) {
                        widened.push(class);
                    }
                }
                folding::FoldOutcome::Declined
                | folding::FoldOutcome::Tuple(_)
                | folding::FoldOutcome::Unrepresentable => {
                    return ConstantRangeUnionFold::NotApplicable;
                }
            }
        }
        if scalars.is_empty() && widened.is_empty() {
            return ConstantRangeUnionFold::NotApplicable;
        }
        let constants = if scalars.is_empty() {
            None
        } else if scalars.len() <= UNION_FOLD_OUTPUT_LIMIT {
            let ids: Vec<TypeId> = scalars
                .iter()
                .map(|scalar| interner.intern(Type::Constant(scalar.clone())))
                .collect();
            Some(rigor_types::Algebra::union(interner, &ids))
        } else {
            return ConstantRangeUnionFold::Capped;
        };
        let mut results: Vec<TypeId> = Vec::new();
        if let Some(constants) = constants {
            results.push(constants);
        }
        for class in widened {
            results.push(self.nominal_or_untyped(class, interner));
        }
        if results.is_empty() {
            return ConstantRangeUnionFold::NotApplicable;
        }
        ConstantRangeUnionFold::Folded(self.union_members(results, interner))
    }

    /// Reference `ImpreciseArgument.imprecise?` over a rigor-rs carrier: the
    /// bare `Dynamic[top]` (or a `Dynamic` whose facet holds it), or a union
    /// holding one. A `Dynamic` with a concrete static facet still
    /// discriminates, so the selector keeps its strict pass for it.
    fn arg_type_imprecise(ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Dynamic(facet) => {
                matches!(interner.get(*facet), Type::Top)
                    || Self::arg_type_imprecise(*facet, interner)
            }
            Type::Union(members) => members
                .iter()
                .any(|&m| Self::arg_type_imprecise(m, interner)),
            _ => false,
        }
    }

    /// Reference `ProvenOverload.applies?`'s per-argument test: a `Constant`
    /// or a `Nominal` with no type arguments.
    fn arg_is_plain_value(ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Constant(_) => true,
            Type::Nominal { args, .. } => args.is_empty(),
            _ => false,
        }
    }

    /// Reference `OverloadSelector.engages_block_shape?` for a block-free call:
    /// skip an overload that requires a block or a keyword the call cannot
    /// supply.
    fn overload_engages_block_free(ov: &OverloadSignature) -> bool {
        !ov.block_required && !ov.has_required_keywords
    }

    /// Reference `OverloadSelector.arity_compatible?` over the retained
    /// positional shape. Trailing positionals are unreadable in the retained
    /// shape and a spilled rest positional has no retained param type, so an
    /// overload that would engage either declines.
    fn overload_arity_matches_block_free(ov: &OverloadSignature, argc: usize) -> bool {
        if ov.has_trailing_positionals {
            return false;
        }
        let max = ov.required_positionals.len() + ov.optional_positionals.len();
        if ov.has_rest_positionals && argc > max {
            return false;
        }
        argc >= ov.required_positionals.len() && argc <= max
    }

    /// The formal parameters the call's positional count engages
    /// (`positional_params_for`): required first, then as many optionals as
    /// needed. Callers check arity first so the count is always `argc`.
    fn overload_engaged_params(
        ov: &OverloadSignature,
        argc: usize,
    ) -> Vec<&RetainedParamType> {
        let needed = argc.saturating_sub(ov.required_positionals.len());
        ov.required_positionals
            .iter()
            .chain(ov.optional_positionals.iter().take(needed))
            .collect()
    }

    /// Reference `OverloadSelector.alias_or_interface_param?`: an alias,
    /// interface, intersection or explicit `untyped` parameter is not strict
    /// (Optional/Union recurse; every other retained shape is strict).
    fn retained_param_strict(param: &RetainedParamType) -> bool {
        match param {
            RetainedParamType::Alias(..)
            | RetainedParamType::Interface(..)
            | RetainedParamType::Intersection(_) => false,
            RetainedParamType::Other(written) if written.trim() == "untyped" => false,
            RetainedParamType::Optional(inner) => Self::retained_param_strict(inner),
            RetainedParamType::Union(members) => {
                members.iter().all(Self::retained_param_strict)
            }
            _ => true,
        }
    }

    /// Reference `Acceptance.accepts` for one retained formal against an
    /// argument carrier. A union argument is accepted only when every member
    /// is (`accepts_union_other`'s strict AND); a `Dynamic` gradually accepts
    /// every boundary. Class-head acceptance uses the port's
    /// `param_accepts_arg_class` (accept-by-default on unknown classes).
    fn arg_type_accepts_param(
        &self,
        param: &RetainedParamType,
        arg_ty: TypeId,
        interner: &Interner,
    ) -> bool {
        match interner.get(arg_ty) {
            Type::Dynamic(_) | Type::Top | Type::Bottom => true,
            Type::Union(members) => members
                .iter()
                .all(|&m| self.arg_type_accepts_param(param, m, interner)),
            Type::Intersection(members) => members
                .iter()
                .any(|&m| self.arg_type_accepts_param(param, m, interner)),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.arg_type_accepts_param(param, *base, interner)
            }
            Type::Constant(scalar) => self
                .index
                .param_accepts_arg_class(param, folding::scalar_class(scalar)),
            Type::Nominal { class, .. } => self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class))
                .is_none_or(|name| self.index.param_accepts_arg_class(param, name)),
            Type::Tuple(_) => self.index.param_accepts_arg_class(param, "Array"),
            Type::HashShape(_, _) => self.index.param_accepts_arg_class(param, "Hash"),
            Type::IntegerRange { .. } => {
                self.index.param_accepts_arg_class(param, "Integer")
            }
            Type::FloatRange(_) => self.index.param_accepts_arg_class(param, "Float"),
            // Singleton and other shape carriers stay accept-by-default, like
            // `param_accepts_arg_class`'s conservative fallback.
            _ => true,
        }
    }

    /// Reference `AliasStrictNominals.strict_nominal_names_for`: the closed
    /// nominal set a formal reduces to in the alias-resolved pass. `None` when
    /// the shape is not a plain class, a known core alias, or an
    /// Optional/Union of them.
    fn retained_param_alias_strict_nominals(
        param: &RetainedParamType,
    ) -> Option<Vec<&'static str>> {
        match param {
            RetainedParamType::ClassInstance(name, _) => Some(vec![*name]),
            RetainedParamType::Alias(name, _) => match name.strip_prefix("::").unwrap_or(name) {
                "int" => Some(vec!["Integer"]),
                "string" | "path" => Some(vec!["String"]),
                "interned" => Some(vec!["Symbol", "String"]),
                "io" => Some(vec!["IO"]),
                "encoding" => Some(vec!["Encoding", "String"]),
                "boolean" => Some(vec!["TrueClass", "FalseClass"]),
                "range" => Some(vec!["Range"]),
                _ => None,
            },
            RetainedParamType::Optional(inner) => {
                Self::retained_param_alias_strict_nominals(inner)
            }
            RetainedParamType::Union(members) => {
                let mut out = Vec::new();
                for member in members {
                    out.extend(Self::retained_param_alias_strict_nominals(member)?);
                }
                Some(out)
            }
            _ => None,
        }
    }

    fn alias_param_accepts_arg_type(
        &self,
        param: &RetainedParamType,
        arg_ty: TypeId,
        interner: &Interner,
    ) -> bool {
        let Some(names) = Self::retained_param_alias_strict_nominals(param) else {
            return false;
        };
        names.iter().any(|name| {
            let nominal = RetainedParamType::ClassInstance(name, Vec::new());
            self.arg_type_accepts_param(&nominal, arg_ty, interner)
        })
    }

    /// Whether one overload engages the block-free call, matches its positional
    /// arity, and accepts every engaged argument under the gradual acceptance
    /// table.
    fn overload_accepts_arg_types(
        &self,
        ov: &OverloadSignature,
        arg_types: &[TypeId],
        interner: &Interner,
    ) -> bool {
        let argc = arg_types.len();
        if !Self::overload_engages_block_free(ov)
            || !Self::overload_arity_matches_block_free(ov, argc)
        {
            return false;
        }
        Self::overload_engaged_params(ov, argc)
            .iter()
            .zip(arg_types.iter())
            .all(|(param, &arg)| self.arg_type_accepts_param(param, arg, interner))
    }

    fn overload_strictly_typed(ov: &OverloadSignature, argc: usize) -> bool {
        Self::overload_engaged_params(ov, argc)
            .iter()
            .all(|param| Self::retained_param_strict(param))
    }

    /// Port the reference `OverloadSelector` for a block-free call with plain
    /// positional arguments (`OverloadSelector.select` / `select_candidates`
    /// with `block_required: false`):
    ///
    /// 1. Pass 0 (`ProvenOverload`): with every argument a plain value, the
    ///    first declared overload the arguments do not rule out wins when its
    ///    every engaged parameter names its argument's own class and every
    ///    earlier overload is proven disjoint.
    /// 2. Pass 1 (strict): the first receiver-affinity-ordered overload whose
    ///    engaged parameters are all strictly typed and accept the arguments.
    ///    Skipped when any argument is imprecise (`Dynamic[top]` / a union
    ///    holding one).
    /// 3. Pass 1.5 (alias-resolved): the first overload whose every engaged
    ///    parameter reduces to a closed nominal set accepting the arguments.
    /// 4. Pass 2 (gradual): the first accepting overload, or every accepting
    ///    overload when an argument is imprecise (the reference's #521 join).
    /// 5. No-match fallback: the first overload that does not require a block
    ///    in receiver-affinity order, else the first declared.
    ///
    /// Returns `None` only when the method declares no overloads at all.
    fn select_block_free_overloads<'o>(
        &self,
        class_name: &str,
        overloads: &'o [OverloadSignature],
        arg_types: &[TypeId],
        interner: &Interner,
    ) -> Option<Vec<&'o OverloadSignature>> {
        if overloads.is_empty() {
            return None;
        }
        let argc = arg_types.len();
        let imprecise = arg_types
            .iter()
            .any(|&ty| Self::arg_type_imprecise(ty, interner));
        // The vendored `rbs_shims/enumerable.rbs` overlay adds an unreadable
        // `(2)` overload beside the real one (`each_slice`); prefer the
        // overloads whose engaged positional parameters are readable shapes,
        // as `block_free_overload_return` does.
        let readable = |ov: &OverloadSignature| {
            Self::overload_engaged_params(ov, argc)
                .iter()
                .all(|param| !matches!(param, RetainedParamType::Other(_)))
        };
        let has_readable = overloads.iter().any(|ov| {
            Self::overload_engages_block_free(ov)
                && Self::overload_arity_matches_block_free(ov, argc)
                && readable(ov)
        });
        let skip_unreadable = |ov: &OverloadSignature| {
            has_readable
                && Self::overload_engages_block_free(ov)
                && Self::overload_arity_matches_block_free(ov, argc)
                && !readable(ov)
        };

        // Pass 0 — proven overload, in declared order.
        if !arg_types.is_empty()
            && arg_types
                .iter()
                .all(|&ty| Self::arg_is_plain_value(ty, interner))
        {
            let mut arg_classes: Vec<String> = Vec::with_capacity(argc);
            let mut classes_ok = true;
            for &ty in arg_types {
                let class = match interner.get(ty) {
                    Type::Constant(scalar) => {
                        Some(folding::scalar_class(scalar).to_string())
                    }
                    Type::Nominal { class, args } if args.is_empty() => self
                        .index
                        .class_name_for_id(*class)
                        .or_else(|| self.source.class_name_for_id(*class))
                        .map(str::to_string),
                    _ => None,
                };
                match class {
                    Some(class) => arg_classes.push(class),
                    None => {
                        classes_ok = false;
                        break;
                    }
                }
            }
            if classes_ok
                && let Some(index) = overloads.iter().position(|ov| {
                    !skip_unreadable(ov)
                        && self.overload_accepts_arg_types(ov, arg_types, interner)
                })
            {
                let first = &overloads[index];
                let named = Self::overload_engaged_params(first, argc)
                    .iter()
                    .zip(arg_classes.iter())
                    .all(|(param, class)| Self::names_arg_class(param, class));
                let strictly = Self::overload_strictly_typed(first, argc);
                let uncontested = overloads[..index]
                    .iter()
                    .all(|ov| self.overload_proven_out(ov, &arg_classes));
                if named && strictly && uncontested {
                    return Some(vec![first]);
                }
            }
        }

        let ordered = self.receiver_affinity_order(overloads, class_name);

        // Pass 1 — strict.
        if !imprecise {
            for ov in &ordered {
                if !skip_unreadable(ov)
                    && self.overload_accepts_arg_types(ov, arg_types, interner)
                    && Self::overload_strictly_typed(ov, argc)
                {
                    return Some(vec![*ov]);
                }
            }
            // Pass 1.5 — alias-resolved.
            for ov in &ordered {
                if skip_unreadable(ov)
                    || !Self::overload_engages_block_free(ov)
                    || !Self::overload_arity_matches_block_free(ov, argc)
                {
                    continue;
                }
                if Self::overload_engaged_params(ov, argc)
                    .iter()
                    .zip(arg_types.iter())
                    .all(|(param, &arg)| {
                        self.alias_param_accepts_arg_type(param, arg, interner)
                    })
                {
                    return Some(vec![*ov]);
                }
            }
        }

        // Pass 2 — gradual. With an imprecise argument every match is a
        // candidate (the reference joins their returns); otherwise the first
        // match keeps the historical single-winner answer.
        let mut matches = Vec::new();
        for ov in &ordered {
            if !skip_unreadable(ov)
                && self.overload_accepts_arg_types(ov, arg_types, interner)
            {
                matches.push(*ov);
                if !imprecise {
                    break;
                }
            }
        }
        if !matches.is_empty() {
            return Some(matches);
        }
        // `no_match_fallback`: the first overload that does not require a
        // block (receiver-affinity order), else the first declared.
        let fallback = ordered
            .iter()
            .find(|ov| !ov.block_required)
            .or_else(|| ordered.first())?;
        Some(vec![*fallback])
    }

    /// Translate the selected block-free overloads' returns and join them as
    /// the reference `ReturnTranslation.join_candidate_returns` does: one
    /// return as-is, differing returns wrapped in `Dynamic[union]`. Returns
    /// `None` unless every selected return is an `Enumerator[...]` /
    /// `Enumerator::Lazy[...]` carrier.
    fn join_selected_enumerator_returns(
        &self,
        selected: &[&OverloadSignature],
        class_name: &str,
        recv_ty: TypeId,
        method: &str,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let params: &[&'static str] =
            self.index.class_type_param_names(class_name).unwrap_or(&[]);
        let receiver_args = self.dispatch_receiver_args(interner, recv_ty);
        let mut returns: Vec<TypeId> = Vec::new();
        for ov in selected {
            match &ov.return_type {
                RetainedParamType::ClassInstance(name, _)
                    if *name == "Enumerator" || *name == "Enumerator::Lazy" => {}
                _ => return None,
            }
            let method_vars: Vec<(&'static str, RbsConstantShape)> = ov
                .type_param_names
                .iter()
                .map(|name| (*name, RbsConstantShape::Unknown))
                .collect();
            let ty = self.translate_block_free_return(
                &ov.return_type,
                ov,
                class_name,
                recv_ty,
                method,
                params,
                &receiver_args,
                &method_vars,
                interner,
                0,
            )?;
            if !returns.contains(&ty) {
                returns.push(ty);
            }
        }
        if returns.is_empty() {
            return None;
        }
        if returns.len() == 1 {
            return Some(returns[0]);
        }
        let joined = rigor_types::Algebra::union(interner, &returns);
        Some(interner.intern(Type::Dynamic(joined)))
    }

    /// Reference `RbsDispatch` after the range-union fold exceeds
    /// `UNION_FOLD_OUTPUT_LIMIT`: each `Constant<Range>` member erases to the
    /// `Range` class with no receiver type arguments, so the method's declared
    /// return translates with an unbound `E` erased to `Dynamic[top]` (e.g.
    /// `to_s` -> `String`, `size` -> `Float | Integer | nil`, `begin`/`end` ->
    /// `Dynamic[top]`). The overload is chosen through the same selector as
    /// `block_free_enumerator_return` (an arity-0 call), not by assuming a
    /// unique block-free no-required-parameter overload.
    fn range_union_rbs_fallback(
        &self,
        method: &str,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let overloads = self.index.method_overloads("Range", method)?;
        let selected = self.select_block_free_overloads(
            "Range",
            &overloads,
            &[],
            interner,
        )?;
        let mut returns: Vec<TypeId> = Vec::new();
        for ov in selected {
            let ty = self.translate_retained_return(&ov.return_type, "Range", interner)?;
            if !returns.contains(&ty) {
                returns.push(ty);
            }
        }
        if returns.is_empty() {
            return None;
        }
        if returns.len() == 1 {
            return Some(returns[0]);
        }
        let joined = rigor_types::Algebra::union(interner, &returns);
        Some(interner.intern(Type::Dynamic(joined)))
    }

    /// A block-free `Range` call that selects an `Enumerator[...]` return
    /// overload (`select`/`find_all`/`filter`/`map`/`collect`/`reject`/`each`/
    /// `each_with_index`/`step`/`%`/…): select the overloads through the
    /// reference `OverloadSelector` passes over the call's argument types, then
    /// translate the retained return shape as the reference's `RbsDispatch`
    /// does. An unbound type variable (`E`) erases to `Dynamic[top]`; `self`
    /// resolves to the receiver's widened type (`Range[Elem]` keeps its
    /// argument); `Array[E]` becomes `Array[Dynamic[top]]`. Returns `None` for
    /// every other receiver/method/return shape (rigor-rs#1259, #1534).
    #[allow(clippy::too_many_arguments)]
    fn block_free_enumerator_return(
        &self,
        class_name: &str,
        method: &str,
        recv_ty: TypeId,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if class_name != "Range"
            || !args_plain_positional
            || args_static_kwhash_tail
            || args_unknown_correspondence
        {
            return None;
        }
        let overloads = self.index.method_overloads(class_name, method)?;
        if overloads.is_empty()
            || overloads.iter().any(|ov| {
                ov.return_override || ov.inferred_signature || ov.has_untyped_overload
            })
        {
            return None;
        }
        let arg_types: Vec<TypeId> = args
            .iter()
            .map(|&arg| self.type_of(ast, arg, env, interner))
            .collect();
        let selected =
            self.select_block_free_overloads(class_name, &overloads, &arg_types, interner)?;
        self.join_selected_enumerator_returns(
            &selected,
            class_name,
            recv_ty,
            method,
            interner,
        )
    }

    /// Translate a retained RBS return type into a rigor-rs carrier for
    /// [`Self::block_free_enumerator_return`]: class instances keep their type
    /// arguments, an unbound type variable erases to `Dynamic[top]`, `self`
    /// resolves to `receiver_class`, and unions/optionals/tuples recurse.
    pub(crate) fn translate_retained_return(
        &self,
        ty: &RetainedParamType,
        receiver_class: &str,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match ty {
            RetainedParamType::ClassInstance(name, args) => {
                let class = self
                    .index
                    .class_id(name)
                    .or_else(|| self.source.class_id(name))?;
                let args = args
                    .iter()
                    .map(|a| self.translate_retained_return(a, receiver_class, interner))
                    .collect::<Option<Vec<_>>>()?;
                Some(interner.intern(Type::Nominal { class, args }))
            }
            RetainedParamType::Variable(_) => Some(interner.untyped()),
            RetainedParamType::Optional(inner) => {
                let inner = self.translate_retained_return(inner, receiver_class, interner)?;
                let nil = interner.nil();
                Some(rigor_types::Algebra::join(interner, inner, nil))
            }
            RetainedParamType::Union(members) => {
                let members = members
                    .iter()
                    .map(|m| self.translate_retained_return(m, receiver_class, interner))
                    .collect::<Option<Vec<_>>>()?;
                Some(rigor_types::Algebra::union(interner, &members))
            }
            RetainedParamType::Tuple(members) => {
                let members = members
                    .iter()
                    .map(|m| self.translate_retained_return(m, receiver_class, interner))
                    .collect::<Option<Vec<_>>>()?;
                Some(interner.intern(Type::Tuple(members)))
            }
            RetainedParamType::Other(written) => match written.as_str() {
                "self" | "instance" => Some(self.nominal_or_untyped(receiver_class, interner)),
                "untyped" => Some(interner.untyped()),
                "nil" => Some(interner.nil()),
                "bool" => {
                    let t = interner.true_();
                    let f = interner.false_();
                    Some(rigor_types::Algebra::join(interner, t, f))
                }
                _ => None,
            },
            RetainedParamType::Literal(scalar) => {
                Some(interner.intern(Type::Constant(scalar.clone())))
            }
            RetainedParamType::Bool => {
                let t = interner.true_();
                let f = interner.false_();
                Some(rigor_types::Algebra::join(interner, t, f))
            }
            RetainedParamType::Singleton(name) => {
                let class = self
                    .index
                    .class_id(name)
                    .or_else(|| self.source.class_id(name))?;
                Some(interner.intern(Type::Singleton(class)))
            }
            RetainedParamType::Alias(_, _)
            | RetainedParamType::Interface(_, _)
            | RetainedParamType::Intersection(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_) => None,
        }
    }

    /// The receiver's generic type arguments for RBS dispatch, unwrapping a
    /// `Dynamic` facet the way [`Self::dispatch_class_name`] unwraps the
    /// class name, and projecting `Tuple` / `HashShape` receivers to their
    /// Array / Hash descriptor arguments (reference `receiver_descriptor`).
    fn dispatch_receiver_args(&self, interner: &mut Interner, ty: TypeId) -> Vec<TypeId> {
        let mut cur = ty;
        loop {
            match interner.get(cur).clone() {
                Type::Dynamic(facet) => cur = facet,
                Type::Refined { base, .. } | Type::Difference { base, .. } => cur = base,
                Type::Nominal { args, .. } => return args,
                Type::Tuple(elems) => {
                    return if elems.is_empty() {
                        Vec::new()
                    } else {
                        vec![rigor_types::Algebra::union(interner, &elems)]
                    };
                }
                Type::HashShape(members, open) => {
                    if members.is_empty() {
                        return Vec::new();
                    }
                    let mut keys: Vec<TypeId> = members
                        .iter()
                        .map(|m| match crate::expr_type::shape_key_to_scalar(&m.key) {
                            Some(s) => interner.intern(Type::Constant(s)),
                            None => interner.untyped(),
                        })
                        .collect();
                    let mut vals: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                    if open {
                        let u = interner.untyped();
                        keys.push(u);
                        vals.push(u);
                    }
                    return vec![
                        rigor_types::Algebra::union(interner, &keys),
                        rigor_types::Algebra::union(interner, &vals),
                    ];
                }
                _ => return Vec::new(),
            }
        }
    }

    /// Translate one block-free overload's retained return shape with the
    /// receiver's class type parameters bound to its descriptor arguments and
    /// its method-level type parameters bound from the call's argument shapes
    /// (`fetch(k, default)`'s `[X] (K, X) -> (V | X)`). An unbound method
    /// parameter declines, an unbound class parameter erases to
    /// `Dynamic[top]`, and `self` follows the reference's `SelfSubstitute`
    /// (the receiver's projected nominal, bare when the call is a mutator).
    #[allow(clippy::too_many_arguments)]
    fn translate_block_free_return(
        &self,
        shape: &RetainedParamType,
        ov: &OverloadSignature,
        class_name: &str,
        recv_ty: TypeId,
        method: &str,
        params: &[&'static str],
        receiver_args: &[TypeId],
        method_vars: &[(&'static str, RbsConstantShape)],
        interner: &mut Interner,
        depth: usize,
    ) -> Option<TypeId> {
        if depth >= 8 {
            return None;
        }
        match shape {
            RetainedParamType::ClassInstance(name, args) => {
                let bare = name.strip_prefix("::").unwrap_or(name);
                let class = self
                    .index
                    .class_id(bare)
                    .or_else(|| self.source.class_id(bare))?;
                let args = args
                    .iter()
                    .map(|a| {
                        self.translate_block_free_return(
                            a,
                            ov,
                            class_name,
                            recv_ty,
                            method,
                            params,
                            receiver_args,
                            method_vars,
                            interner,
                            depth + 1,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(interner.intern(Type::Nominal { class, args }))
            }
            RetainedParamType::Variable(name) => {
                let receiver_param = params.iter().position(|p| p == name);
                if ov.captured_type_params.contains(name) && receiver_param.is_some() {
                    // A name the ancestor substitution captured may stand for
                    // the class parameter or the method's own; read Dynamic[top]
                    // and bind from nothing (upstream #4077).
                    return Some(interner.untyped());
                }
                if ov.type_param_names.contains(name) {
                    if let Some((_, bound)) = method_vars.iter().find(|(n, _)| *n == *name) {
                        if matches!(bound, RbsConstantShape::Unknown) {
                            return Some(interner.untyped());
                        }
                        return self.intern_const_shape(bound, interner);
                    }
                    if receiver_param.is_some() {
                        // The method's own parameter shadows the receiver
                        // class's: the receiver binding is gone, so the
                        // variable translates to `Dynamic[top]`.
                        return Some(interner.untyped());
                    }
                    // A non-colliding unbound method parameter keeps the
                    // pre-existing decline (it never had a receiver binding
                    // to shadow).
                    return None;
                }
                Some(
                    receiver_param
                        .and_then(|pos| receiver_args.get(pos).copied())
                        .unwrap_or_else(|| interner.untyped()),
                )
            }
            RetainedParamType::Literal(scalar) => {
                Some(interner.intern(Type::Constant(scalar.clone())))
            }
            RetainedParamType::Optional(inner) => {
                let value = self.translate_block_free_return(
                    inner,
                    ov,
                    class_name,
                    recv_ty,
                    method,
                    params,
                    receiver_args,
                    method_vars,
                    interner,
                    depth + 1,
                )?;
                let nil = interner.nil();
                Some(rigor_types::Algebra::join(interner, value, nil))
            }
            RetainedParamType::Union(members) => {
                let members = members
                    .iter()
                    .map(|m| {
                        self.translate_block_free_return(
                            m,
                            ov,
                            class_name,
                            recv_ty,
                            method,
                            params,
                            receiver_args,
                            method_vars,
                            interner,
                            depth + 1,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(rigor_types::Algebra::union(interner, &members))
            }
            RetainedParamType::Tuple(members) => {
                let members = members
                    .iter()
                    .map(|m| {
                        self.translate_block_free_return(
                            m,
                            ov,
                            class_name,
                            recv_ty,
                            method,
                            params,
                            receiver_args,
                            method_vars,
                            interner,
                            depth + 1,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(interner.intern(Type::Tuple(members)))
            }
            RetainedParamType::Other(written) => match written.as_str() {
                "self" => {
                    let mutating = method.ends_with('!')
                        || crate::ARRAY_MUTATORS.contains(&method)
                        || crate::HASH_MUTATORS.contains(&method);
                    if mutating {
                        Some(self.nominal_or_untyped(class_name, interner))
                    } else {
                        let args = self.dispatch_receiver_args(interner, recv_ty);
                        let all_untyped = args.is_empty()
                            || args.iter().all(|&a| {
                                matches!(
                                    interner.get(a),
                                    Type::Dynamic(f) if matches!(interner.get(*f), Type::Top)
                                )
                            });
                        if all_untyped {
                            Some(self.nominal_or_untyped(class_name, interner))
                        } else {
                            let widened = self.deep_widen_for_self(recv_ty, interner);
                            if matches!(
                                interner.get(widened),
                                Type::Dynamic(f) if matches!(interner.get(*f), Type::Top)
                            ) {
                                Some(self.nominal_or_untyped(class_name, interner))
                            } else {
                                Some(widened)
                            }
                        }
                    }
                }
                "instance" => Some(self.nominal_or_untyped(class_name, interner)),
                "untyped" => Some(interner.untyped()),
                "nil" => Some(interner.nil()),
                "bool" => {
                    let t = interner.true_();
                    let f = interner.false_();
                    Some(rigor_types::Algebra::join(interner, t, f))
                }
                _ => None,
            },
            RetainedParamType::Bool => {
                let t = interner.true_();
                let f = interner.false_();
                Some(rigor_types::Algebra::join(interner, t, f))
            }
            RetainedParamType::Alias(_, _)
            | RetainedParamType::Interface(_, _)
            | RetainedParamType::Intersection(_)
            | RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_) => None,
        }
    }

    /// The reference `SplatArity.tuple_expansion` (`splat_arity.rb`): `args`
    /// with each splat argument replaced by the elements of the array literal
    /// its operand writes, or `None` to keep the splat open. The parser records
    /// a splat operand only when it is an array literal (or one parenthesised
    /// single-statement array literal, `tuple_operand`), and only when every
    /// other argument is plain positional; here the operand must type as a
    /// `Tuple` whose elements are all provably not a `Hash`
    /// (`ArgumentNodes.provably_not_hash?`), so a splatted `ruby2_keywords`
    /// hash cannot turn into keywords.
    fn tuple_expansion(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        splat_operands: &[(usize, NodeId)],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Vec<NodeId>> {
        if args.is_empty() || splat_operands.is_empty() {
            return None;
        }
        let mut expanded = Vec::with_capacity(args.len());
        let mut splat = splat_operands.iter().peekable();
        for (index, &arg) in args.iter().enumerate() {
            if let Some(&&(splat_index, operand)) = splat.peek() {
                if splat_index == index {
                    splat.next();
                    let elements = self.tuple_elements(ast, operand, env, interner)?;
                    expanded.extend(elements);
                    continue;
                }
                if splat_index < index {
                    return None;
                }
            }
            expanded.push(arg);
        }
        if splat.peek().is_some() {
            return None;
        }
        Some(expanded)
    }

    /// The elements of a splat's array-literal operand when it types as a
    /// `Tuple` of provably non-`Hash` elements (`SplatArity.tuple_elements`).
    fn tuple_elements(
        &self,
        ast: &LoweredAst,
        operand: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Vec<NodeId>> {
        let Node::ArrayLit { elements, .. } = ast.get(operand) else {
            return None;
        };
        let ty = self.type_of(ast, operand, env, interner);
        let Type::Tuple(types) = interner.get(ty) else {
            return None;
        };
        if types.len() != elements.len()
            || !types
                .iter()
                .all(|&element| self.provably_not_hash(element, interner))
        {
            return None;
        }
        Some(elements.clone())
    }

    /// The reference `ArgumentNodes.provably_not_hash?` (`argument_nodes.rb`):
    /// whether no value of `ty` is a `Hash`. Anything unrecognised answers
    /// `false`, so the splat keeps the open joined answer.
    fn provably_not_hash(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Constant(_) | Type::Tuple(_) | Type::IntegerRange { .. } => true,
            Type::Nominal { class, .. } => {
                let name = self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class))
                    .map(|name| name.strip_prefix("::").unwrap_or(name));
                matches!(
                    name,
                    Some(
                        "Integer" | "Float" | "Rational" | "Complex" | "String" | "Symbol"
                            | "Array" | "Range" | "Regexp" | "NilClass" | "TrueClass"
                            | "FalseClass" | "Proc"
                    )
                )
            }
            Type::Union(members) => members
                .iter()
                .all(|&member| self.provably_not_hash(member, interner)),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.provably_not_hash(*base, interner)
            }
            _ => false,
        }
    }

    /// The reference `RbsDispatch` answer for a block-free call whose flat
    /// return slot collapsed on a divergent overload set: the one overload
    /// accepting the call's positional arity (or several that all declare the
    /// same return type) answers with the receiver's generic arguments bound.
    /// Plain positional calls with plain-value arguments only; anything else
    /// declines (Dynamic, silent).
    #[allow(clippy::too_many_arguments)]
    fn block_free_overload_return(
        &self,
        class_name: &str,
        recv_ty: TypeId,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        args_static_kwhash_tail: bool,
        args_unknown_correspondence: bool,
        splat_expanded: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !args_plain_positional || args_static_kwhash_tail || args_unknown_correspondence {
            return None;
        }
        let overloads = self.index.method_overloads(class_name, method)?;
        if overloads.is_empty()
            || overloads.iter().any(|ov| {
                ov.return_override || ov.inferred_signature || ov.has_untyped_overload
            })
        {
            return None;
        }
        let mut arg_classes: Vec<String> = Vec::with_capacity(args.len());
        for &a in args {
            let mut arg_ty = self.type_of(ast, a, env, interner);
            // A refinement/difference (e.g. `ARGV[0]`'s optimistic nil-free
            // String) and a Dynamic static facet dispatch by their base/class,
            // the same way `dispatch_class_name` reads the receiver.
            while let Type::Refined { base, .. }
            | Type::Difference { base, .. }
            | Type::Dynamic(base) = interner.get(arg_ty)
            {
                arg_ty = *base;
            }
            let class = match interner.get(arg_ty) {
                Type::Constant(s) => folding::scalar_class(s).to_string(),
                Type::Nominal { class, args } if args.is_empty() => self
                    .index
                    .class_name_for_id(*class)
                    .map(str::to_string)
                    .or_else(|| self.source.class_name_for_id(*class).map(str::to_string))?,
                _ => return None,
            };
            arg_classes.push(class);
        }
        let argc = args.len();
        let mut matches: Vec<&OverloadSignature> = overloads
            .iter()
            .filter(|ov| {
                !ov.block_required
                    && !ov.has_required_keywords
                    && !ov.has_optional_keywords
                    && !ov.has_rest_keywords
                    && !ov.has_trailing_positionals
                    && !ov.has_rest_positionals
                    && argc >= ov.required_positionals.len()
                    && argc <= ov.required_positionals.len() + ov.optional_positionals.len()
            })
            .collect();
        if matches.is_empty() {
            // A spelled-out splat call reaches the reference's
            // `no_match_fallback` like any other call with no matching
            // overload: the first overload that does not require a block
            // (receiver-affinity order), else the first declared. Other
            // non-plain calls keep the existing decline.
            if !splat_expanded {
                return None;
            }
            let ordered = self.receiver_affinity_order(&overloads, class_name);
            let fallback = ordered
                .iter()
                .find(|ov| !ov.block_required)
                .or_else(|| ordered.first())
                .copied()?;
            matches.push(fallback);
        }
        // The vendored `rbs_shims/enumerable.rbs` overlay adds an unreadable
        // `(2)` overload beside the real one (`each_slice`); prefer the
        // overloads whose engaged positional parameters are readable shapes.
        let readable: Vec<&OverloadSignature> = matches
            .iter()
            .copied()
            .filter(|ov| {
                ov.required_positionals
                    .iter()
                    .chain(
                        ov.optional_positionals
                            .iter()
                            .take(argc - ov.required_positionals.len()),
                    )
                    .all(|p| !matches!(p, RetainedParamType::Other(_)))
            })
            .collect();
        let matches = if readable.is_empty() { matches } else { readable };
        let first = matches[0];
        if matches.iter().any(|ov| ov.return_type != first.return_type) {
            return None;
        }
        let engaged: Vec<&RetainedParamType> = first
            .required_positionals
            .iter()
            .chain(
                first
                    .optional_positionals
                    .iter()
                    .take(argc - first.required_positionals.len()),
            )
            .collect();
        if !engaged
            .iter()
            .zip(&arg_classes)
            .all(|(p, a)| self.index.param_accepts_arg_class(p, a))
        {
            return None;
        }
        let params: &[&'static str] =
            self.index.class_type_param_names(class_name).unwrap_or(&[]);
        let receiver_args = self.dispatch_receiver_args(interner, recv_ty);
        let mut method_vars: Vec<(&'static str, RbsConstantShape)> = Vec::new();
        if !splat_expanded
            && !first.type_param_names.is_empty()
            && class_name == "Hash"
            && !receiver_args.is_empty()
            && self.arg_binding_permitted(class_name, method, DefKind::Instance)
        {
            let arg_shapes: Vec<RbsConstantShape> = args
                .iter()
                .map(|&a| {
                    let ty = self.type_of(ast, a, env, interner);
                    self.rbs_shape_for_type(ty, interner)
                })
                .collect();
            for (param, shape) in first
                .required_positionals
                .iter()
                .chain(first.optional_positionals.iter())
                .zip(arg_shapes.iter())
            {
                if let RetainedParamType::Variable(name) = param {
                    if first.type_param_names.contains(name)
                        && !first.captured_type_params.contains(name)
                    {
                        if let Some(entry) =
                            method_vars.iter_mut().find(|(n, _)| *n == *name)
                        {
                            entry.1 =
                                RbsConstantShape::union_of([entry.1.clone(), shape.clone()]);
                        } else {
                            method_vars.push((*name, shape.clone()));
                        }
                    }
                }
            }
        }
        let ty = self.translate_block_free_return(
            &first.return_type,
            first,
            class_name,
            recv_ty,
            method,
            params,
            &receiver_args,
            &method_vars,
            interner,
            0,
        )?;
        if first.implicitly_returns_nil {
            self.note_optimistic_call();
            Some(if matches!(interner.get(ty), Type::Nominal { .. }) {
                interner.intern(Type::Refined {
                    base: ty,
                    refinement: RefinementId::OPTIMISTIC_NIL_FREE,
                })
            } else {
                ty
            })
        } else {
            Some(ty)
        }
    }

    /// rigor-rs#202: whether an RBS surface may answer `qual#name` ahead of
    /// the project body on the reference. `MethodDispatcher.dispatch` runs
    /// before `try_user_method_inference`, so the body's literal never
    /// reaches the call when any of these declares the name:
    /// * the class's own signature (a project `sig/`, or a reopened bundled
    ///   class);
    /// * an RBS ancestor written on the class or a project ancestor
    ///   (`class Foo < String`, `include Comparable`; `RbsDispatch`'s
    ///   ancestor tiers);
    /// * `Object`, `Kernel` or `BasicObject` (`try_user_class_fallback`:
    ///   `to_s`, `==`, `frozen?`, ...).
    ///
    /// An ancestor that is neither a project class nor RBS-known answers
    /// `true`. Over-answering only keeps master's nominal answer, so the cost
    /// is coverage (`nil?` and `respond_to_missing?`, which the reference
    /// types from the body). It never adds a fire.
    fn rbs_surface_may_answer(&self, qual: &str, name: &str) -> bool {
        if self.index.class_has_method("Object", name) {
            return true;
        }
        let rbs_known = |n: &str| crate::source_index::rbs_known(self.index, n);
        let mut queue: Vec<String> = vec![qual.to_string()];
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        while let Some(current) = queue.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if seen.len() > crate::source_index::OVERRIDE_ANCESTOR_WALK_LIMIT {
                return true;
            }
            if rbs_known(&current) && self.index.declaring_ancestor(&current, name).is_some() {
                return true;
            }
            for raw in self.source.written_ancestor_names(&current) {
                match self.source.resolve_override_ancestor(&current, &raw) {
                    Some(project) => queue.push(project),
                    None if rbs_known(&raw) => {
                        if self.index.declaring_ancestor(&raw, name).is_some() {
                            return true;
                        }
                    }
                    // Neither a project class nor RBS: its surface is
                    // unknown, so it may declare the name.
                    None => return true,
                }
            }
        }
        false
    }
}

/// Whether a retained RBS constant shape mentions a type variable anywhere.
fn const_shape_has_variable(shape: &RbsConstantShape) -> bool {
    match shape {
        RbsConstantShape::Variable(_) => true,
        RbsConstantShape::ClassInstance(_, args)
        | RbsConstantShape::Alias(_, args)
        | RbsConstantShape::Union(args)
        | RbsConstantShape::Intersection(args)
        | RbsConstantShape::Tuple(args) => args.iter().any(const_shape_has_variable),
        RbsConstantShape::Optional(inner) => const_shape_has_variable(inner),
        RbsConstantShape::Record(fields) => {
            fields.iter().any(|(_, ty, _)| const_shape_has_variable(ty))
        }
        _ => false,
    }
}

/// The core class a folded scalar literal is an instance of (rigor-rs#202).
fn scalar_class_name(scalar: &rigor_types::Scalar) -> &'static str {
    use rigor_types::Scalar;
    match scalar {
        Scalar::Int(_) | Scalar::BigInt(_) => "Integer",
        Scalar::Str(_) | Scalar::BrokenStr(_) => "String",
        Scalar::Sym(_) => "Symbol",
        Scalar::Bool(true) => "TrueClass",
        Scalar::Bool(false) => "FalseClass",
        Scalar::Nil => "NilClass",
        Scalar::Float(_) => "Float",
        Scalar::Range(_) => "Range",
        Scalar::Regexp(_) => "Regexp",
        Scalar::Opaque(o) => o.class,
    }
}
