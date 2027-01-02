//! ADR-0038 interprocedural literal-tail fold: the Pass-4a tail capture (issue #113), the Pass-4b
//! fold with its overridable degrade (#94), and its lookups.

use rigor_index::{CoreIndex, RbsConcreteReturn, RbsConstantShape};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use rigor_parse::{LoweredAst, Node, NodeId, Span};
use rigor_types::Scalar;

use super::{DefKind, FoldDefs, HarvestedFoldDef, SourceIndex, OVERRIDE_ANCESTOR_WALK_LIMIT};

/// Interprocedural literal-tail fold: the syntactic depth cap the tail capture
/// applies ([`capture_fold_tail`]; bodies calling bodies — `read_write? =
/// !read_only?`). Past it the fold declines (a missed witness, never a false
/// positive). Bodies this deep are vanishingly rare; the cap just backstops a
/// pathological chain the per-key cycle guard would otherwise still terminate but
/// slowly. **Issue #113 moved the check** from the (retired) `fold_expr` walk to
/// the capture; it is now applied exactly once, at harvest time.
pub(crate) const FOLD_DEPTH_CAP: usize = 16;

/// **Issue #113 — the captured tail of one project `def`.** Either a mini-tree
/// [`SourceIndex::fold_tail`] can fold, or `Decline`.
///
/// `SourceIndex::fold_expr` — the pre-capture fold, now retired and kept only as
/// the `probes_s92` oracle — inspected exactly 10 of the 37 [`Node`] variants and declined everything else at its `_ => None` arm,
/// and **every one of those declines is decided by SYNTAX alone**: the shape tag,
/// `args.is_empty()`, `block_body.is_empty()`, `name.is_empty()`. None of them
/// consults merged state. So [`capture_fold_tail`] can make the decision at
/// HARVEST time and the prune is exact by construction — not a subset argument
/// (`docs/notes/20260826-ast-eviction-probe.md` §1.1).
///
/// `Decline` is the overwhelmingly common case (an ivar read, a block-bearing
/// call, an `if`/`case` carrier, a local read — all `_ => None`), and it costs
/// exactly the null niche of the `Box`: a declining def carries 8 bytes and no
/// heap node at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FoldTail {
    /// `fold_expr`'s `_ => None`, decided by syntax at harvest time — including
    /// the [`FOLD_DEPTH_CAP`] cut-off (see [`capture_fold_tail`]).
    Decline,
    Expr(Box<FoldExpr>),
}

/// One node of a captured tail — the 10 shapes the pre-capture `fold_expr` read,
/// with the AST indirection already resolved away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FoldExpr {
    /// The seven scalar literal shapes (`StringLit` / `IntegerLit` / `FloatLit` /
    /// `SymbolLit` / `NilLit` / `TrueLit` / `FalseLit`), already converted.
    Scalar(Scalar),
    /// A block-free implicit-self call (`read_only?`). The call's positional
    /// argument COUNT is captured for the binding check; argument values are
    /// deliberately not: the fold is param-INDEPENDENT.
    SelfCall { method: String, arg_count: Option<usize> },
    /// A block-free, arg-free call on a non-empty `ConstantRead` receiver
    /// (`Gitlab::Database.read_only?`) — an OWN-CLASS singleton project call.
    /// `owner` already has the `::` prefix stripped, exactly as `fold_expr` did.
    ConstCall { owner: String, method: String },
    /// `!expr` — Prism lowers unary not to a receiver-bearing call named `!` with
    /// no args.
    Not { operand: FoldTail },
    /// Any other block-free receiver-bearing call: a core fold on a value-pinned
    /// receiver + args (`1 + 1`, `"x" == "y"`), applied by [`crate::folding::fold`].
    CoreCall { recv: FoldTail, method: String, args: Vec<FoldTail> },
}

/// Issue #94: the per-MERGE memo of transitive project-ancestor closures, keyed
/// by definer-candidate name. One entry answers every later
/// `(candidate, *owner*)` relatedness query of that merge as a set membership
/// test, replacing one BFS per PAIR with one BFS per CANDIDATE (measured reuse:
/// 12.5× at gitlab-foss/lib, 21.5× at mastodon/app —
/// `docs/notes/20260825-s94-pass4b-cost-probe.md` §2).
///
/// It is deliberately a plain local threaded by `&mut` through the Pass-4b call
/// chain, NOT a [`SourceIndex`] field and NOT interior mutability: its soundness
/// rests on `override_classes` being frozen for the whole of
/// [`SourceIndex::compute_literal_returns`], and on nothing outliving that call
/// (the LSP rebuilds the index per dispatch, so a longer-lived cache keyed by
/// class name alone would serve stale answers across keystrokes).
pub(crate) type AncestorClosures = HashMap<String, HashSet<String>>;

/// What an RBS surface answers for an instance call that shadows a project
/// body (rigor-rs#1113 / #1241). `Dynamic` keeps the silent decline; `Return`
/// carries the concrete, non-nilable RBS return the reference types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RbsInstanceAnswer {
    Dynamic,
    Return(RbsConcreteReturn),
}

/// The answer an implicit-self call resolves to: either the project body's
/// literal fold, or the RBS return that answers ahead of it (rigor-rs#1241).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImplicitSelfAnswer {
    Literal(Scalar),
    Rbs(RbsConcreteReturn),
}

/// Whether `name` is declared by the loaded RBS (core, gems or project `sig/`).
pub(crate) fn rbs_known(core: &CoreIndex, name: &str) -> bool {
    core.knows_toplevel_class(name)
        || core.knows_qualified_class(name)
        || core.is_qualified_project_sig_class(name)
}

/// The positional argument count a call site contributes to the fold's
/// binding check, or `None` when the correspondence is unknown (`*xs`,
/// `**kw`): the reference binds such a call without positional
/// correspondence. A literal empty `**{}` tail is no argument at all.
pub(crate) fn positional_arg_count(
    literal_empty_double_splat_tail: bool,
    unknown_correspondence: bool,
    arg_len: usize,
) -> Option<usize> {
    if unknown_correspondence {
        None
    } else if literal_empty_double_splat_tail {
        Some(arg_len.saturating_sub(1))
    } else {
        Some(arg_len)
    }
}

impl SourceIndex {
    /// ADR-0038 interprocedural literal-tail fold — the folded scalar literal a
    /// `Const.method` SINGLETON call yields, or `None` to decline (Dynamic,
    /// silent). `receiver_name` is the receiver constant's dotted name as written
    /// (`Gitlab::Database`, `::Gitlab::Database`); resolution is OWN-CLASS only
    /// (the reference `try_singleton_method_inference` walks no singleton
    /// ancestry) and the returned value already has the overridable degrade
    /// applied. The call site interns the result as a `Type::Constant`.
    pub fn const_singleton_literal(&self, receiver_name: &str, method: &str) -> Option<Scalar> {
        let owner = receiver_name.strip_prefix("::").unwrap_or(receiver_name);
        if self.inline_rbs_declined(owner, method) {
            return None;
        }
        self.literal_returns
            .get(&(owner.to_string(), method.to_string(), DefKind::Singleton))
            .cloned()
    }

    /// [`Self::const_singleton_literal`] for a call site with `arg_count`
    /// positional arguments: declines where the folded `def` cannot bind them
    /// (a missing required argument types `Dynamic` on the reference).
    pub fn const_singleton_literal_for_call(
        &self,
        receiver_name: &str,
        method: &str,
        arg_count: Option<usize>,
    ) -> Option<Scalar> {
        let owner = receiver_name.strip_prefix("::").unwrap_or(receiver_name);
        if let Some(arg_count) = arg_count {
            if !self.fold_arity_ok(owner, method, DefKind::Singleton, arg_count) {
                return None;
            }
        }
        self.const_singleton_literal(receiver_name, method)
    }

    /// Whether the site that supplied the folded value of `(owner, method,
    /// kind)` accepts `arg_count` positional arguments.
    pub(crate) fn fold_arity_ok(
        &self,
        owner: &str,
        method: &str,
        kind: DefKind,
        arg_count: usize,
    ) -> bool {
        let Some((lo, hi)) = self
            .fold_arities
            .get(&(owner.to_string(), method.to_string(), kind))
        else {
            return true;
        };
        arg_count >= *lo && arg_count <= *hi
    }

    /// ADR-0038 interprocedural literal-tail fold — the folded scalar literal an
    /// IMPLICIT-SELF call `method` yields inside the enclosing scope `self_qual`
    /// (a qualified class/module name) whose method kind is `self_kind`, or `None`
    /// to decline. A singleton enclosing method (`def self.x`) resolves `method`
    /// against `self_qual`'s OWN singleton table; an instance method resolves it
    /// through `self_qual`'s project ancestry (nearest ancestor defining it), the
    /// same ancestor walk the override-visibility rule uses — so an unrelated
    /// same-name method elsewhere is NOT resolved (the cross-class zero-FP
    /// keystone). The value already has the overridable degrade applied.
    pub fn implicit_self_literal(
        &self,
        core: &CoreIndex,
        self_qual: &str,
        self_kind: DefKind,
        method: &str,
    ) -> Option<Scalar> {
        match self.implicit_self_answer(core, self_qual, self_kind, method)? {
            ImplicitSelfAnswer::Literal(scalar) => Some(scalar),
            ImplicitSelfAnswer::Rbs(_) => None,
        }
    }

    /// The implicit-self call's answer: the project body's literal fold, or
    /// the RBS return where an RBS declaration answers ahead of it
    /// (rigor-rs#1113 / #1241).
    pub fn implicit_self_answer(
        &self,
        core: &CoreIndex,
        self_qual: &str,
        self_kind: DefKind,
        method: &str,
    ) -> Option<ImplicitSelfAnswer> {
        self.implicit_self_answer_for(core, self_qual, self_kind, method, Some(0), false)
    }

    /// Call-shape-aware twin of [`Self::implicit_self_answer`]
    /// (rigor-rs#1258): overload selection for the RBS return's truthiness
    /// reads the call's positional arity and block shape.
    pub fn implicit_self_answer_for(
        &self,
        core: &CoreIndex,
        self_qual: &str,
        self_kind: DefKind,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
    ) -> Option<ImplicitSelfAnswer> {
        self.implicit_self_answer_for_call(
            core, self_qual, self_kind, method, arg_count, has_block, None, None, true,
        )
    }

    /// Argument-type-aware twin of [`Self::implicit_self_answer_for`]
    /// (rigor-rs#1311).
    #[allow(clippy::too_many_arguments)]
    pub fn implicit_self_answer_for_call(
        &self,
        core: &CoreIndex,
        self_qual: &str,
        self_kind: DefKind,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        arg_binding_permitted: bool,
    ) -> Option<ImplicitSelfAnswer> {
        // A patch on the receiver's walk BETWEEN `self_qual` and the
        // resolved `owner` answers ahead of the def (the reference walks
        // from the receiver, not the definer); the fold key's own check
        // covers only `owner`'s walk.
        if self.pre_eval_may_answer(
            core,
            self_qual,
            method,
            self_kind == DefKind::Singleton,
            crate::PatchCall::Implicit,
        ) {
            return None;
        }
        let resolved = match self_kind {
            DefKind::Singleton => self
                .resolve_singleton_slot(core, self_qual, method)
                .map(|(owner, kind)| {
                    let own = owner == self_qual;
                    (owner, kind, own)
                }),
            DefKind::Instance => self
                .resolve_instance_owner(core, self_qual, method)
                .map(|owner| {
                    let own = owner == self_qual;
                    (owner, DefKind::Instance, own)
                }),
        };
        // An RBS-declared member with no fold-harvested `def` body (a source
        // `attr_reader`, or a sig-only method) still answers through the RBS
        // surface on the receiver's own class (rigor-rs#1311).
        let (owner, kind, own_def) = match resolved {
            Some(v) => v,
            None if !self_qual.is_empty() && rbs_known(core, self_qual) => {
                let own = match self_kind {
                    DefKind::Instance => self.project_declares_method(None, self_qual, method),
                    DefKind::Singleton => self
                        .singleton_methods
                        .get(self_qual)
                        .is_some_and(|m| m.contains(method)),
                };
                (self_qual.to_string(), self_kind, own)
            }
            None => return None,
        };
        // A folded def that cannot bind the call's arguments does not type
        // the call on the reference (`bind_params_from_call_types`). An
        // unknown positional correspondence (`*xs`, `**kw`) binds.
        if let Some(arg_count) = arg_count {
            if !self.fold_arity_ok(&owner, method, kind, arg_count) {
                return None;
            }
        }
        let scalar = self.literal_returns.get(&(owner, method.to_string(), kind));
        if kind == DefKind::Instance {
            if method == "nil?" {
                // rigor-rs#1237 owns `nil?`: a body that agrees keeps its fold,
                // and any RBS answer declines the fold rather than exposing an
                // RBS return to the nil? dispatch.
                if scalar == Some(&Scalar::Bool(false)) {
                    return Some(ImplicitSelfAnswer::Literal(Scalar::Bool(false)));
                }
                if self
                    .rbs_instance_answer_for_call(
                        core,
                        self_qual,
                        method,
                        true,
                        own_def,
                        arg_count,
                        has_block,
                        arg_classes,
                        arg_shapes,
                        arg_binding_permitted,
                    )
                    .is_some()
                {
                    return None;
                }
                return scalar.cloned().map(ImplicitSelfAnswer::Literal);
            }
            match self.rbs_instance_answer_for_call(
                core,
                self_qual,
                method,
                true,
                own_def,
                arg_count,
                has_block,
                arg_classes,
                arg_shapes,
                arg_binding_permitted,
            ) {
                Some(RbsInstanceAnswer::Return(ret)) => {
                    return Some(ImplicitSelfAnswer::Rbs(ret));
                }
                Some(RbsInstanceAnswer::Dynamic) => return None,
                None => {}
            }
        } else if let Some(ret) = core
            .concrete_singleton_return_for_call_with_receiver_args_and_binding(
                self_qual,
                method,
                arg_count,
                has_block,
                arg_classes,
                arg_shapes,
                &[],
                arg_binding_permitted,
            )
        {
            // rigor-rs#1381: an implicit-self call inside a singleton method
            // resolves the class's RBS singleton surface, including the
            // truthiness of an unrepresentable static return.
            return Some(ImplicitSelfAnswer::Rbs(ret));
        }
        scalar.cloned().map(ImplicitSelfAnswer::Literal)
    }

    /// rigor-rs#1113: whether an RBS declaration answers the instance call
    /// `qual#method` on the reference, so the project body must not.
    /// `MethodDispatcher.dispatch` runs ahead of the body inference tiers.
    ///
    /// * `qual` has its own RBS: any declaration on its chain answers, except
    ///   one inherited from a project `sig/` ancestor when `qual` has its own
    ///   `def` (ADR-110).
    /// * otherwise only the `Object` fallback answers: public methods, or any
    ///   for a `self` receiver, unless a written RBS ancestor declares the name.
    ///   A `def` shadows every other inherited declaration.
    ///
    /// rigor-rs#1241: when the answering declaration resolves a concrete,
    /// non-nilable RBS return, that return is answered instead of `Dynamic`.
    pub fn rbs_answers_instance(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
        self_receiver: bool,
        own_def: bool,
    ) -> bool {
        self.rbs_instance_answer(core, qual, method, self_receiver, own_def)
            .is_some()
    }

    pub fn rbs_instance_answer(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
        self_receiver: bool,
        own_def: bool,
    ) -> Option<RbsInstanceAnswer> {
        self.rbs_instance_answer_for(core, qual, method, self_receiver, own_def, Some(0), false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn rbs_instance_answer_for(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
        self_receiver: bool,
        own_def: bool,
        arg_count: Option<usize>,
        has_block: bool,
    ) -> Option<RbsInstanceAnswer> {
        self.rbs_instance_answer_for_call(
            core, qual, method, self_receiver, own_def, arg_count, has_block, None, None, true,
        )
    }

    /// Argument-type-aware twin of [`Self::rbs_instance_answer_for`]
    /// (rigor-rs#1311).
    #[allow(clippy::too_many_arguments)]
    pub fn rbs_instance_answer_for_call(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
        self_receiver: bool,
        own_def: bool,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        arg_binding_permitted: bool,
    ) -> Option<RbsInstanceAnswer> {
        self.rbs_instance_answer_for_call_with_receiver_args(
            core,
            qual,
            method,
            self_receiver,
            own_def,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
            &[],
            arg_binding_permitted,
        )
    }

    /// Receiver-type-argument-aware twin of
    /// [`Self::rbs_instance_answer_for_call`] (rigor-rs#1351): a `Box[top]`
    /// receiver binds the generic class's type parameters before the RBS
    /// return is translated.
    #[allow(clippy::too_many_arguments)]
    pub fn rbs_instance_answer_for_call_with_receiver_args(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
        self_receiver: bool,
        own_def: bool,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        receiver_type_args: &[RbsConstantShape],
        arg_binding_permitted: bool,
    ) -> Option<RbsInstanceAnswer> {
        // The reference's static refinement answers `__dir__` on any receiver;
        // its type is a nilable refinement, so keep the silent Dynamic decline.
        if method == "__dir__" {
            return Some(RbsInstanceAnswer::Dynamic);
        }
        let answer_for = |definer: &str| {
            match core.concrete_instance_return_for_call_with_receiver_args_and_binding(
                definer,
                method,
                arg_count,
                has_block,
                arg_classes,
                arg_shapes,
                receiver_type_args,
                arg_binding_permitted,
            ) {
                Some(ret) => RbsInstanceAnswer::Return(ret),
                None => RbsInstanceAnswer::Dynamic,
            }
        };
        if rbs_known(core, qual) {
            // A class whose RBS definition does not build has no signature
            // surface on the reference (`instance_definition` is nil), so the
            // project body answers instead of an RBS declaration. A module
            // still reaches the reference's `user_class_fallback_receiver`
            // (`Nominal[Object]`) for Object/Kernel names. rigor-rs#1269.
            if !core.instance_definition_buildable(qual) {
                if core.is_module(qual) || core.is_qualified_module(qual) {
                    return core
                        .instance_declaration("Object", method)
                        .map(|(definer, _)| answer_for(definer));
                }
                return None;
            }
            if let Some((definer, _)) = core.instance_declaration(qual, method) {
                let project_sig = core.is_project_sig_class(definer)
                    || core.is_qualified_project_sig_class(definer);
                if definer == qual || !(own_def && project_sig) {
                    // rigor-rs#1390: a project `| ...` continues an original
                    // declared on a sibling include or the class itself. The
                    // first definer's own definition does not contain that
                    // continuation, so select from the receiver's merged list.
                    // rigor-rs#1517: a project-sig receiver's layer-substituted
                    // overloads are written in the RECEIVER's class parameters
                    // (`include M[T]`, `< Base[Integer]`), so the receiver class
                    // is the one whose type arguments bind them.
                    let receiver_project_sig = core.is_project_sig_class(qual)
                        || core.is_qualified_project_sig_class(qual);
                    let answered = if receiver_project_sig
                        || core.has_project_overload_continuation(qual, method)
                    {
                        qual
                    } else {
                        definer
                    };
                    return Some(answer_for(answered));
                }
                return None;
            }
            return core
                .instance_declaration("Object", method)
                .map(|(definer, _)| answer_for(definer));
        }
        match core.instance_declaration("Object", method) {
            // rigor-rs#1310 — the reference's `try_discovered_method` sits
            // ahead of `try_user_class_fallback`: a name the project class
            // defines without a re-typable `def` body (`attr_*`,
            // `define_method`, a Forwardable delegator, a `Struct` / `Data`
            // member) answers `Dynamic[top]`, not Object's RBS return.
            Some(_)
                if self
                    .discovered_methods
                    .get(qual)
                    .is_some_and(|m| m.contains(method)) =>
            {
                Some(RbsInstanceAnswer::Dynamic)
            }
            // rigor-rs#1325 — a closed `Struct.new` / `Data.define` member
            // layout makes the instance a member carrier on the reference
            // (`StructInstance` / `DataInstance`), which
            // `try_user_class_fallback` does not route through `Object`. An
            // explicit receiver of such a class therefore gets no `Object`
            // RBS fallback; a `self` receiver keeps it (the reference types a
            // method body's `self` as the nominal).
            Some(_)
                if !self_receiver && self.meta_member_layouts.contains(qual) =>
            {
                None
            }
            None => None,
            Some((_, true)) if !self_receiver => None,
            Some((definer, _)) => {
                if self.external_ancestor_declares(core, qual, method) {
                    None
                } else {
                    Some(answer_for(definer))
                }
            }
        }
    }

    /// Whether an RBS ancestor written on `qual` or a project ancestor, other
    /// than the `Object` surface, declares `method`.
    fn external_ancestor_declares(&self, core: &CoreIndex, qual: &str, method: &str) -> bool {
        let mut queue = vec![qual.to_string()];
        let mut seen = HashSet::new();
        while let Some(current) = queue.pop() {
            if seen.len() > OVERRIDE_ANCESTOR_WALK_LIMIT || !seen.insert(current.clone()) {
                continue;
            }
            for raw in self.written_ancestor_names(&current) {
                match self.resolve_override_ancestor(&current, &raw) {
                    Some(project) => queue.push(project),
                    None => {
                        // A written `include Kernel` counts; `< Object` does not.
                        let kernel = raw.trim_start_matches("::") == "Kernel";
                        let declared = rbs_known(core, &raw)
                            && core.instance_declaration(&raw, method).is_some_and(|(d, _)| {
                                kernel || !matches!(d, "Object" | "Kernel" | "BasicObject")
                            });
                        if declared {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// rigor-rs#202: the folded scalar literal an EXPLICIT-receiver instance
    /// call `recv.method` yields when the receiver is the project class
    /// `class` itself (`Foo.new.bar` over `def bar = 1` answers `1`, as the
    /// reference's `try_user_method_inference` types the body). Own-class
    /// only, like tier-4b's `method_return`. The value already has the
    /// overridable degrade applied. A key that a related class overrides
    /// is in [`Self::instance_return_overridden`] instead, and the call
    /// declines.
    pub fn instance_literal_return(&self, class: &str, method: &str) -> Option<Scalar> {
        self.literal_returns
            .get(&(class.to_string(), method.to_string(), DefKind::Instance))
            .cloned()
    }

    /// rigor-rs#202: whether a related project class or module overrides
    /// `class#method`, a tier-4b key. The reference degrades such a
    /// method's value-pinned return to `Dynamic[top]`
    /// (`degrade_if_overridable`), so the explicit-receiver call declines.
    pub fn instance_return_overridden(&self, class: &str, method: &str) -> bool {
        self.overridden_instance_returns
            .contains(&(class.to_string(), method.to_string()))
    }

    /// Whether the analysed project overrides `class#method` on `kind`'s side
    /// (the reference's `overridden_in_project?`): a project class or module
    /// distinct from `class` that is related to it redefines the method.
    pub fn method_overridden(&self, class: &str, method: &str, singleton: bool) -> bool {
        let kind = if singleton { DefKind::Singleton } else { DefKind::Instance };
        let mut closures = AncestorClosures::new();
        self.overridden_in_project(class, method, kind, &mut closures)
    }

    /// rigor-rs#202: the parameter list of each harvested instance `def`
    /// site of `class#method` (empty when none was harvested).
    pub(crate) fn instance_def_params(&self, class: &str, method: &str) -> &[rigor_parse::ParamShape] {
        self.instance_def_params
            .get(&(class.to_string(), method.to_string()))
            .map_or(&[], Vec::as_slice)
    }

    /// Build [`Self::overridden_instance_returns`] over the tier-4b keys.
    pub(crate) fn compute_overridden_instance_returns(&self) -> HashSet<(String, String)> {
        let mut closures = AncestorClosures::new();
        self.method_returns
            .keys()
            .chain(self.param_bound_returns.keys())
            .filter(|(class, method)| {
                self.overridden_in_project(class, method, DefKind::Instance, &mut closures)
            })
            .cloned()
            .collect()
    }

    /// A bare call folds a TOPLEVEL `def`'s literal tail across files
    /// (rigor-rs#462): `helpers.rb` `def format(x) = 42` types `script.rb`'s
    /// `format(1)` to `42`, which outranks `Kernel#format`'s `String` return —
    /// the `def_nodes["<toplevel>"]` merge is project-wide on the oracle.
    /// `None` when no toplevel def of the name folds a scalar.
    ///
    /// rigor-rs#491 review F2: this fold does NOT consult the `pre_eval:`
    /// registry — the reference folds a toplevel `def f7(x) = 42` at a bare
    /// `f7(1)` even while a patch binds the name on `Kernel` or `Object`
    /// (probed on both engines: `zz9 for 42` fires), so an on-walk patch must
    /// not decline it.
    pub fn toplevel_def_literal(&self, method: &str, arg_count: usize) -> Option<Scalar> {
        if self.inline_rbs_declined(TOPLEVEL_FOLD_OWNER, method) {
            return None;
        }
        // The call must satisfy SOME def site's arity — `format("%d", 2)`
        // against `def format(x)` keeps `Kernel#format` on the reference.
        let arity_ok = self
            .toplevel_def_arities
            .get(method)
            .is_some_and(|ranges| ranges.iter().any(|(lo, hi)| arg_count >= *lo && arg_count <= *hi));
        if !arity_ok {
            return None;
        }
        self.literal_returns
            .get(&(
                TOPLEVEL_FOLD_OWNER.to_string(),
                method.to_string(),
                DefKind::Instance,
            ))
            .cloned()
    }

    /// The `(owner, kind)` an implicit-self call inside a SINGLETON self
    /// (`def self.x`, `class <<`, a class/module body statement) resolves
    /// `method` against — the reference's `singleton_def_through_ancestors`
    /// (`scope.rb`): the class's own singleton table first, then each
    /// `extend`ed module's INSTANCE surface (ScopeIndexer folds `extend M`
    /// into the extender's own singleton), then the SUPERCLASS chain alone —
    /// an `include`d module's `def self.x` is not callable on the includer.
    fn resolve_singleton_slot(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
    ) -> Option<(String, DefKind)> {
        self.resolve_singleton_definer(core, qual, method)
    }

    // -----------------------------------------------------------------------
    // ADR-0038 — interprocedural literal-tail return folding
    // -----------------------------------------------------------------------

    /// Compute the `(qualified owner, method, kind) -> folded scalar` table from
    /// the harvested `defs` (which carry each method's CAPTURED tail — issue
    /// #113, no AST), applying the overridable-method degrade. A per-key memo
    /// makes the recursive body-to-body fold (`read_write? = !read_only?`)
    /// linear; a per-resolution `visiting` set makes a recursive method
    /// (`def loopy; loopy; end`) decline rather than spin. A per-candidate
    /// [`AncestorClosures`] memo (#94) makes the degrade gate's ancestor walk run
    /// once per definer-candidate instead of once per `(candidate, owner)` pair.
    pub(crate) fn compute_literal_returns(
        &self,
        core: &CoreIndex,
        defs: &FoldDefs<'_>,
    ) -> HashMap<(String, String, DefKind), Scalar> {
        let mut memo: HashMap<(String, String, DefKind), Option<Scalar>> = HashMap::new();
        // Born here, dies here: the closure memo is valid exactly as long as
        // `override_classes` is frozen, which is exactly this call (every reader
        // below takes `&self`, and M1's replay finished before M3 started).
        let mut closures: AncestorClosures = AncestorClosures::new();
        for key in defs.keys() {
            let mut visiting: HashSet<(String, String, DefKind)> = HashSet::new();
            self.resolve_fold_key(core, key, defs, &mut memo, &mut visiting, &mut closures);
        }
        memo.into_iter().filter_map(|(k, v)| v.map(|s| (k, s))).collect()
    }

    /// Resolve one `(owner, method, kind)`'s folded literal (memoized), applying
    /// the overridable degrade: a value-pinned base return is dropped when a
    /// RELATED subclass/includer redefines the method (else adopting the base's
    /// literal as a flow constant is unsound — the reference `degrade_if_overridable`).
    fn resolve_fold_key(
        &self,
        core: &CoreIndex,
        key: &(String, String, DefKind),
        defs: &FoldDefs<'_>,
        memo: &mut HashMap<(String, String, DefKind), Option<Scalar>>,
        visiting: &mut HashSet<(String, String, DefKind)>,
        closures: &mut AncestorClosures,
    ) -> Option<Scalar> {
        if let Some(v) = memo.get(key) {
            return v.clone();
        }
        // ADR-17: a `pre_eval:` patch of the name on the DEFINER's walk may
        // be the method that runs (the reference's patched tier answers
        // `Dynamic` ahead of the project's own `def`), so its body is no
        // evidence. Asked of `key.0` through `lookup_through_ancestors` — a
        // patch of the name on an unrelated class leaves the def to fold.
        // `Implicit`: the fold is call-site-agnostic, so a patch of ANY
        // visibility declines (a coverage loss next to the reference's
        // `callable?`, never a wrong literal).
        if self.pre_eval_may_answer(
            core,
            &key.0,
            &key.1,
            key.2 == DefKind::Singleton,
            crate::PatchCall::Implicit,
        ) {
            return None;
        }
        // rigor-rs#450: a project-`sig/` class whose singleton surface
        // answers the name types the call from its signature — the
        // reference's `RbsDispatch` tier sits above the body-inference
        // tiers, so `def self.one(_x) = nil` under `def self.one: (Integer)
        // -> String` answers `String`, not the folded `nil`. The same
        // precedence the instance path already gives a project-sig receiver
        // (tier 4b's `receiver_method_return` ahead of `method_return`).
        // A signature the reference cannot BUILD (a missing superclass,
        // include or self-type: `project_sig_chain_ok`) answers nothing, so
        // the body still types the call — probed: `class U < Missing` with
        // `def self.u: () -> String` over `def self.u = nil` fires `U.u.upcase`
        // `for nil` on the oracle, as the instance arm's fall-through does.
        if key.2 == DefKind::Singleton
            && core.is_qualified_project_sig_class(&key.0)
            && core.project_sig_chain_ok(&key.0)
            && core.class_has_singleton_method(&key.0, &key.1)
        {
            return None;
        }
        if visiting.contains(key) {
            return None; // cycle (recursive method) ⇒ decline, don't memoize.
        }
        visiting.insert(key.clone());
        let raw = self.fold_key_sites(core, key, defs, memo, visiting, closures);
        let result = match raw {
            Some(_) if self.overridden_in_project(&key.0, &key.1, key.2, closures) => None,
            other => other,
        };
        visiting.remove(key);
        memo.insert(key.clone(), result.clone());
        result
    }

    /// Fold every (re)definition site of `key` and require they AGREE on one
    /// scalar (a disagreeing reopen declines). Any site with an explicit `return`
    /// declines the whole method (we read only the tail).
    fn fold_key_sites(
        &self,
        core: &CoreIndex,
        key: &(String, String, DefKind),
        defs: &FoldDefs<'_>,
        memo: &mut HashMap<(String, String, DefKind), Option<Scalar>>,
        visiting: &mut HashSet<(String, String, DefKind)>,
        closures: &mut AncestorClosures,
    ) -> Option<Scalar> {
        let sites = defs.get(key)?;
        // N9 inline-RBS decline (issue #1465): a declined last site still owns
        // its def slot — decline the key instead of letting an earlier
        // same-named def win.
        if sites.last().is_some_and(|s| s.inline_rbs_declined) {
            return None;
        }
        // Within ONE file a later `def`/reopen wins (Ruby's redefinition, and
        // the reference's def table's last writer); across files a
        // disagreement is load order the port declines.
        let last_file = sites.last()?.file;
        let has_decline = sites.iter().any(|s| matches!(s.tail, FoldTail::Decline));
        if sites.iter().all(|s| s.file == last_file)
            && (sites.iter().all(|s| !s.from_singleton_class) || has_decline)
        {
            let site = sites.last()?;
            if site.has_explicit_return {
                return None;
            }
            return self.fold_tail(
                core,
                site.tail,
                &key.0,
                key.2,
                defs,
                memo,
                visiting,
                closures,
            );
        }
        // Across files a singleton def's later empty `def` does not replace
        // the first file's literal (the reference folds it); a later-file
        // literal disagreement still declines below.
        let mut acc: Option<Scalar> = None;
        for (index, site) in sites.iter().enumerate() {
            if key.2 == DefKind::Singleton
                && index > 0
                && matches!(site.tail, FoldTail::Decline)
            {
                continue;
            }
            if site.has_explicit_return {
                return None;
            }
            let s = self.fold_tail(core, site.tail, &key.0, key.2, defs, memo, visiting, closures)?;
            match &acc {
                None => acc = Some(s),
                Some(prev) if *prev != s => return None, // disagreeing reopen.
                _ => {}
            }
        }
        acc
    }

    /// Fold one CAPTURED tail ([`FoldTail`]) to a scalar literal, or `None` to
    /// decline. Handles literals, `!expr`, an implicit-self project call (resolved
    /// against `self_qual`/`self_kind`), a `Const.method` singleton call, and a
    /// core fold on a value-pinned receiver + args. A `Decline` — a param / ivar /
    /// non-folding call / branch carrier / anything past [`FOLD_DEPTH_CAP`] —
    /// declines the whole fold, which is why an if/case/loop-carrier tail or a
    /// param-dependent body never folds.
    ///
    /// **Issue #113: this is the post-capture half of the old `fold_expr`.** The
    /// syntactic half moved to [`capture_fold_tail`] at harvest time; what is
    /// left is exactly the part that needs merged state — `resolve_instance_owner`
    /// (the override ancestry), `resolve_fold_key` (the cross-file def table) and
    /// `folding::fold`. Hence no `&LoweredAst`, no `&[&LoweredAst]`, and no
    /// `depth` (the cap is applied by the capture — see there).
    #[allow(clippy::too_many_arguments)]
    fn fold_tail(
        &self,
        core: &CoreIndex,
        tail: &FoldTail,
        self_qual: &str,
        self_kind: DefKind,
        defs: &FoldDefs<'_>,
        memo: &mut HashMap<(String, String, DefKind), Option<Scalar>>,
        visiting: &mut HashSet<(String, String, DefKind)>,
        closures: &mut AncestorClosures,
    ) -> Option<Scalar> {
        let FoldTail::Expr(expr) = tail else {
            return None;
        };
        match &**expr {
            FoldExpr::Scalar(s) => Some(s.clone()),
            // An implicit-self project call (`read_only?`). Args were never read —
            // the fold is param-INDEPENDENT; if the body reads a param the
            // recursive fold declines on that param leaf.
            FoldExpr::SelfCall { method, arg_count } => {
                // A patch on the receiver's walk between `self_qual` and the
                // resolved owner answers the call ahead of the def, exactly
                // as it does at [`Self::implicit_self_literal`].
                if self.pre_eval_may_answer(
                    core,
                    self_qual,
                    method,
                    self_kind == DefKind::Singleton,
                    crate::PatchCall::Implicit,
                ) {
                    return None;
                }
                let (owner, kind) = match self_kind {
                    DefKind::Singleton => self.resolve_singleton_slot(core, self_qual, method)?,
                    DefKind::Instance => {
                        (self.resolve_instance_owner(core, self_qual, method)?, DefKind::Instance)
                    }
                };
                if let Some(arg_count) = arg_count {
                    if !self.fold_arity_ok(&owner, method, kind, *arg_count) {
                        return None;
                    }
                }
                self.resolve_fold_key(core, &(owner, method.clone(), kind), defs, memo, visiting, closures)
            }
            // `Const.method` — an OWN-CLASS singleton project call.
            FoldExpr::ConstCall { owner, method } => {
                if !self.fold_arity_ok(owner, method, DefKind::Singleton, 0) {
                    return None;
                }
                self.resolve_fold_key(
                    core,
                    &(owner.clone(), method.clone(), DefKind::Singleton),
                    defs,
                    memo,
                    visiting,
                    closures,
                )
            }
            // `!expr`: the oracle folds `!` only through BOOL_UNARY /
            // NIL_UNARY (`constant_folding.rb:174-175`) — `read_write? =
            // !read_only?` still folds because its operand resolves to a
            // Bool scalar, but `def neg; !"x"; end` must DECLINE: the
            // reference types that tail `bool` NOMINAL (universal dispatch),
            // so `if neg` keeps both arms live and pinning `Constant[false]`
            // here mints a `flow.always-truthy-condition` the oracle never
            // emits. `folding::fold` holds exactly that boundary.
            FoldExpr::Not { operand } => {
                let s =
                    self.fold_tail(core, operand, self_qual, self_kind, defs, memo, visiting, closures)?;
                crate::folding::fold(&s, "!", &[])
            }
            // A core fold on a value-pinned receiver + args (`1 + 1`, `"x" ==
            // "y"`). Declines unless every part folds.
            FoldExpr::CoreCall { recv, method, args } => {
                let recv =
                    self.fold_tail(core, recv, self_qual, self_kind, defs, memo, visiting, closures)?;
                let mut arg_scalars = Vec::with_capacity(args.len());
                for a in args {
                    arg_scalars.push(self.fold_tail(
                        core,
                        a, self_qual, self_kind, defs, memo, visiting, closures,
                    )?);
                }
                // rigor-rs#1347: a failed receiver class reads `Dynamic[top]`
                // for `nil?` (except the `NIL_UNARY` constant fold on a nil
                // literal), so the interprocedural tail fold must decline.
                if method == "nil?"
                    && arg_scalars.is_empty()
                    && !matches!(recv, Scalar::Nil)
                    && core.instance_receiver_failed(crate::folding::scalar_class(&recv))
                {
                    return None;
                }
                crate::folding::fold(&recv, method, &arg_scalars)
            }
        }
    }

    /// The nearest project ancestor of `qual` (itself first, then its ancestry in
    /// MRO order) that defines instance `method`, or `None`. Mirrors the reference
    /// `resolve_user_def_with_owner`: an unrelated same-name method elsewhere is
    /// never reached, so an implicit-self call resolves ONLY through the enclosing
    /// class's own project chain (the cross-class zero-FP keystone).
    pub(crate) fn resolve_instance_owner(
        &self,
        core: &CoreIndex,
        qual: &str,
        method: &str,
    ) -> Option<String> {
        let owner = self.resolve_instance_owner_bfs(qual, method)?;
        // Upstream v0.4.1 (#1594, ADR-119 C2-b1): the typing read answers only
        // where `DefinerResolution` is `Known` on the Ruby-order chain, and
        // names the same definer the breadth-first walk found.
        let settled = self.settled_definer(core, qual, method, false, false, |n| {
            self.owner_defines(n, method, DefKind::Instance)
        })?;
        (settled == owner).then_some(owner)
    }

    /// The breadth-first walk the typing read replaced (kept for the
    /// gate's same-definer check and the legacy-fold probe).
    pub(crate) fn resolve_instance_owner_bfs(&self, qual: &str, method: &str) -> Option<String> {
        if self.owner_defines(qual, method, DefKind::Instance) {
            return Some(qual.to_string());
        }
        let mut queue: Vec<String> = self.override_ancestor_names(qual);
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(qual.to_string());
        let mut visited = 0usize;
        while !queue.is_empty() {
            let current = queue.remove(0);
            if !seen.insert(current.clone()) {
                continue;
            }
            visited += 1;
            if visited > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return None;
            }
            if self.owner_defines(&current, method, DefKind::Instance) {
                return Some(current);
            }
            for next in self.override_ancestor_names(&current) {
                queue.push(next);
            }
        }
        None
    }

    /// Whether the qualified `owner` has its OWN project `def` of `(method, kind)`.
    pub(crate) fn owner_defines(&self, owner: &str, method: &str, kind: DefKind) -> bool {
        self.definers
            .get(&(method.to_string(), kind))
            .is_some_and(|owners| owners.iter().any(|o| o == owner))
            // The `:singleton` half of the reference's `classes[:methods]` —
            // `record_def_method` stamps `def self.x`, `def C.x`, `class <<`,
            // `instance_eval` defs and the singleton-side macros there, while
            // `definers` holds only the fold walk's subset (rigor-rs#666).
            || (kind == DefKind::Singleton
                && self
                    .singleton_methods
                    .get(owner)
                    .is_some_and(|m| m.contains(method)))
    }

    /// The overridable-method degrade gate (reference `overridden_in_project?`):
    /// true when some project class/module DISTINCT from `owner` redefines
    /// `(method, kind)` AND is RELATED to `owner` (a transitive subclass of an
    /// owner class, or an includer/prepender of an owner module). A same-name
    /// method in an UNRELATED class is not an override — so the two unrelated
    /// `force_pipeline_creation_to_continue?` definers each still fold.
    pub(crate) fn overridden_in_project(
        &self,
        owner: &str,
        method: &str,
        kind: DefKind,
        closures: &mut AncestorClosures,
    ) -> bool {
        let Some(candidates) = self.definers.get(&(method.to_string(), kind)) else {
            return false;
        };
        candidates
            .iter()
            .any(|c| c != owner && self.ancestor_closure(c, closures).contains(owner))
    }

    /// `candidate`'s transitive project-ancestor closure, from the per-merge
    /// [`AncestorClosures`] memo — built on first use, then reused by every later
    /// `(candidate, *)` query. `closure(candidate).contains(owner)` IS the old
    /// per-pair `related_to_owner(candidate, owner)` (#94); the `#[cfg(test)]`
    /// copy of that walk below is the equivalence oracle that pins it.
    pub(crate) fn ancestor_closure<'a>(
        &self,
        candidate: &str,
        closures: &'a mut AncestorClosures,
    ) -> &'a HashSet<String> {
        // `contains_key` + `insert` rather than the `entry` API on purpose: a HIT
        // (12–22× more frequent than a miss) must not pay for a key allocation,
        // and `entry` would force `candidate.to_string()` on every query.
        if !closures.contains_key(candidate) {
            let closure = self.build_ancestor_closure(candidate);
            closures.insert(candidate.to_string(), closure);
        }
        &closures[candidate]
    }

    /// Build `candidate`'s transitive project-ancestor closure: every class name
    /// the pre-#94 per-pair walk could ever have popped off its queue — same MRO
    /// BFS order, same cycle guard, same visited cap — collected instead of
    /// stopping at the first match. So `closure.contains(owner)` answers exactly
    /// what `related_to_owner(candidate, owner)` answered: `candidate` is a
    /// transitive subclass of an owner class, or an includer/prepender of an
    /// owner module.
    ///
    /// ## Cap-boundary fidelity (the one subtle equivalence)
    ///
    /// In the old loop the `current == owner` test ran on POP — BEFORE the
    /// seen-skip AND BEFORE the `visited > OVERRIDE_ANCESTOR_WALK_LIMIT` return.
    /// So the node that OVERFLOWS the cap is still owner-checkable (it can still
    /// answer `true`), while the nodes left behind in the queue never are. This
    /// builder reproduces that boundary exactly: it RECORDS each node at its
    /// first pop, and when the recorded count passes the cap it records the
    /// overflowing node but does NOT expand it and stops — leaving the rest of
    /// the queue out of the closure, exactly as the old walk left them
    /// unreachable. That is also why BFS ORDER is load-bearing here and must stay
    /// byte-identical to the old walk: under the cap, WHICH nodes make it into
    /// the closure depends on the order they were popped in.
    ///
    /// A DUPLICATE pop needs no recording — its first pop already put it in the
    /// set — with ONE exception: `candidate` itself is pre-seeded into `seen`
    /// (the old walk's cycle guard) and so is never recorded by a first pop, yet
    /// a cycle that walks back to it DID make it owner-checkable in the old loop.
    /// That case is recorded explicitly.
    pub(crate) fn build_ancestor_closure(&self, candidate: &str) -> HashSet<String> {
        // `seen` doubles as the closure being built: a node is inserted exactly
        // when the old walk would have owner-checked it for the first time.
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(candidate.to_string());
        let mut candidate_popped = false;
        let mut queue: VecDeque<String> = self.override_ancestor_names(candidate).into();
        let mut visited = 0usize;
        while let Some(current) = queue.pop_front() {
            if seen.contains(&current) {
                if current == candidate {
                    candidate_popped = true;
                }
                continue;
            }
            visited += 1;
            if visited > OVERRIDE_ANCESTOR_WALK_LIMIT {
                // Cap exceeded: this node was popped, so it stays owner-checkable;
                // it is NOT expanded and the queue behind it is abandoned.
                seen.insert(current);
                break;
            }
            // The expansion is moved into the queue and `current` is moved into
            // `seen` — no per-pop `String` re-allocation (the old walk cloned
            // `current` on every pop).
            queue.extend(self.override_ancestor_names(&current));
            seen.insert(current);
        }
        if !candidate_popped {
            // Pre-seeded as the cycle guard, never actually reached ⇒ not part of
            // its own closure.
            seen.remove(candidate);
        }
        seen
    }

    /// The PRE-#94 per-pair walk, verbatim, kept as the equivalence oracle for
    /// [`SourceIndex::build_ancestor_closure`] (the #92 `build_project_legacy`
    /// pattern). Whether `candidate`'s transitive project ancestry reaches
    /// `owner` — i.e. `candidate` is a subclass of an owner class or an includer
    /// of an owner module. Nothing but `probes_s94` calls it.
    #[cfg(test)]
    pub(crate) fn related_to_owner(&self, candidate: &str, owner: &str) -> bool {
        let mut queue: Vec<String> = self.override_ancestor_names(candidate);
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(candidate.to_string());
        let mut visited = 0usize;
        while !queue.is_empty() {
            let current = queue.remove(0);
            if current == owner {
                return true;
            }
            if !seen.insert(current.clone()) {
                continue;
            }
            visited += 1;
            if visited > OVERRIDE_ANCESTOR_WALK_LIMIT {
                return false;
            }
            for next in self.override_ancestor_names(&current) {
                queue.push(next);
            }
        }
        false
    }
}

/// ADR-0038 — harvest ONE FILE's project instance + singleton `def` bodies by
/// QUALIFIED owner name (the same lexical walk `collect_override_classes` uses,
/// so `module Gitlab; module Database` keys `Gitlab::Database`), appending each
/// site (tail node + explicit-return flag) to `out` in walk order. Only DIRECT
/// `def` children of a class/module body are harvested — a def nested in a
/// conditional / inner method is out of scope, matching the tier-4b / override
/// discovery inclusion rule.
///
/// Issue #113: each site's tail is CAPTURED here into an owned [`FoldTail`], so
/// nothing downstream needs this file's AST (or its slice position) again.
/// The `def_nodes` key a bare toplevel `def` files under — mirrors the
/// reference's `"<toplevel>"` table entry (rigor-rs#462).
const TOPLEVEL_FOLD_OWNER: &str = "<toplevel>";

/// `[min, max]` positional args `param_shape` accepts — `usize::MAX` for
/// `*rest`; each keyword slot may also arrive as one trailing positional
/// hash, so `keywords` and `**kwrest` widen the upper bound.
fn fold_arity(shape: &rigor_parse::ParamShape) -> (usize, usize) {
    let min = shape.required;
    let max = if shape.has_rest || shape.has_kwrest {
        usize::MAX
    } else {
        shape.required + shape.optional + shape.keywords.len()
    };
    (min, max)
}

/// The WRITTEN-name chain of enclosing `class`/`module` declarations as a
/// persistent list (`module A::V` pushes ONE link `"A::V"`; see
/// `walk_fold_defs`'s comment on the reference's `qualified_prefix`). Pushing
/// and cloning are O(1), so a D-deep nest costs O(D) total — the `Vec<String>`
/// chain's `to_vec` per level cost O(D²) clones and ~1.5 GB at 4,000 nested
/// `class` (rigor-rs#424).
#[derive(Clone, Default)]
pub(crate) struct WrittenChain(Option<Rc<WrittenLink>>);

struct WrittenLink {
    name: String,
    parent: WrittenChain,
}

impl WrittenChain {
    fn push(&self, name: String) -> Self {
        WrittenChain(Some(Rc::new(WrittenLink {
            name,
            parent: self.clone(),
        })))
    }

    /// `self[len - segs.len()..] == segs` on the old `Vec<String>` — compare
    /// the LAST `segs.len()` written names (innermost last), false when the
    /// chain is shorter than `segs`.
    fn tail_is(&self, segs: &[&str]) -> bool {
        let mut cur = &self.0;
        for seg in segs.iter().rev() {
            match cur {
                Some(link) if link.name == *seg => cur = &link.parent.0,
                _ => return false,
            }
        }
        true
    }
}

/// `qualify` on an already-joined parent name — `prefix.join("::")` IS the
/// parent qualified name, so passing it down avoids re-splitting and
/// re-cloning the whole segment vector per level (rigor-rs#424).
fn qualify_str(parent_qual: &str, name: &str) -> String {
    if parent_qual.is_empty() {
        name.to_string()
    } else {
        format!("{parent_qual}::{name}")
    }
}

/// The reference's `discovered_def_nodes` / `discovered_singleton_def_nodes`
/// as `(owner, method, kind)` candidates for the overridable-method degrade
/// (`redefiners_of`): every `def` node the definition walk files, including
/// one under a conditional or modifier (`def helper = 1 if $x`) that
/// [`walk_fold_defs`] does not capture as a direct fold site. Refine bodies
/// in a module/top-level context file nowhere in the reference's class
/// tables, and foreign receiver defs (`def Const.x`) are opaque envelopes
/// rather than def-node slots.
pub(crate) fn collect_def_node_candidates(
    ast: &LoweredAst,
) -> Vec<(String, String, DefKind)> {
    struct Ctx {
        owner: String,
        in_singleton: bool,
        refine_applies: bool,
    }
    fn walk(
        ast: &LoweredAst,
        id: NodeId,
        ctx: &Ctx,
        out: &mut Vec<(String, String, DefKind)>,
    ) {
        match ast.get(id) {
            Node::Program { body, .. } | Node::Statements { body, .. } => {
                for &child in body {
                    walk(ast, child, ctx, out);
                }
            }
            Node::ClassDef { name, rooted, body, .. }
            | Node::ModuleDef { name, rooted, body, .. } => {
                if name.is_empty() {
                    return;
                }
                let parent = if rigor_parse::DECL_SITE_NESTING_SWITCH && *rooted {
                    ""
                } else {
                    ctx.owner.as_str()
                };
                let owner = qualify_str(parent, name);
                let is_module = matches!(ast.get(id), Node::ModuleDef { .. });
                let child = Ctx {
                    owner,
                    in_singleton: false,
                    refine_applies: is_module,
                };
                for &stmt in body {
                    walk(ast, stmt, &child, out);
                }
            }
            Node::Definition {
                is_singleton_class: true,
                singleton_operand,
                body,
                ..
            } => {
                let owner = match singleton_operand.map(|op| ast.get(op)) {
                    Some(Node::SelfExpr { .. }) => ctx.owner.clone(),
                    Some(Node::ConstantRead { name, .. }) if !name.is_empty() => {
                        name.strip_prefix("::").unwrap_or(name).to_string()
                    }
                    _ => return,
                };
                let child = Ctx {
                    owner,
                    in_singleton: true,
                    refine_applies: ctx.refine_applies,
                };
                for &stmt in body {
                    walk(ast, stmt, &child, out);
                }
            }
            Node::Definition {
                name,
                singleton_name,
                receiver_def_name,
                ..
            } => {
                let owner = if ctx.owner.is_empty() {
                    TOPLEVEL_FOLD_OWNER.to_string()
                } else {
                    ctx.owner.clone()
                };
                match (name, singleton_name, receiver_def_name) {
                    (Some(m), _, None) => {
                        let kind =
                            if ctx.in_singleton { DefKind::Singleton } else { DefKind::Instance };
                        out.push((owner, m.clone(), kind));
                    }
                    (None, Some(m), None) if !ctx.in_singleton => {
                        out.push((owner, m.clone(), DefKind::Singleton));
                    }
                    _ => {}
                }
            }
            Node::Call {
                receiver,
                method,
                args,
                block_body,
                ..
            } => {
                if !block_body.is_empty()
                    && (INSTANCE_EVALS.contains(&method.as_str())
                        || CLASS_EVALS.contains(&method.as_str()))
                {
                    return;
                }
                let meta_new = receiver.is_some_and(|r| {
                    matches!(
                        ast.get(r),
                        Node::ConstantRead { name, .. }
                            if matches!(
                                (name.as_str(), method.as_str()),
                                ("Class", "new")
                                    | ("Module", "new")
                                    | ("Struct", "new")
                                    | ("Data", "define")
                            )
                    )
                });
                if meta_new && !block_body.is_empty() {
                    return;
                }
                if method == "refine"
                    && receiver.is_none()
                    && ctx.refine_applies
                    && !block_body.is_empty()
                    && args.first().is_some_and(|&a| {
                        matches!(
                            ast.get(a),
                            Node::ConstantRead { dynamic_base: false, .. }
                        )
                    })
                {
                    return;
                }
                let mut children = Vec::new();
                super::def_attribution::def_walk_children(ast.get(id), &mut children);
                for child in children {
                    walk(ast, child, ctx, out);
                }
            }
            node => {
                let mut children = Vec::new();
                super::def_attribution::def_walk_children(node, &mut children);
                for child in children {
                    walk(ast, child, ctx, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    let root = Ctx {
        owner: String::new(),
        in_singleton: false,
        refine_applies: true,
    };
    walk(ast, ast.root(), &root, &mut out);
    out
}

pub(crate) fn walk_fold_defs(
    ast: &LoweredAst,
    node: NodeId,
    parent_qual: &str,
    written: &WrittenChain,
    out: &mut Vec<HarvestedFoldDef>,
) {
    match ast.get(node) {
        Node::Program { body, .. } => {
            for &child in body {
                // A top-level `class << C` is a direct program statement, so
                // its `def`s file on C's SINGLETON under the same key a
                // `def self.x` inside `class C` uses — missing it let a later
                // singleton reopen go unseen by the disagree-decline merge
                // (`class C; def self.off? = false; end; …; class << C; def
                // off? = true; end` folded `false` where the reference's last
                // definition binds `true`, rigor-rs#386 review).
                if let Node::Definition {
                    is_singleton_class: true,
                    singleton_operand,
                    body: sclass_body,
                    ..
                } = ast.get(child)
                {
                    let sowner = match singleton_operand.map(|op| ast.get(op)) {
                        Some(Node::ConstantRead { name, .. }) if !name.is_empty() => {
                            Some(name.strip_prefix("::").unwrap_or(name).to_string())
                        }
                        _ => None,
                    };
                    if let Some(sowner) = sowner {
                        walk_singleton_fold_defs(ast, sclass_body, &sowner, out);
                    }
                } else if let Node::Definition {
                    name: Some(method),
                    receiver_def_name: None,
                    singleton_name: None,
                    body: def_body,
                    has_explicit_return,
                    param_shape,
                    span,
                    ..
                } = ast.get(child)
                {
                    let declined = ast.inline_rbs_declined_def(*span);
                    // A bare TOPLEVEL `def` — the `<toplevel>` slot the
                    // reference's `def_nodes` files these under, so a call in
                    // ANOTHER file can fold its tail (rigor-rs#462: a
                    // cross-file `def format(x) = 42` types `format(1)` to
                    // `42`, shadowing `Kernel#format` — both engines silent
                    // at top level and inside a `def`). A declined site stays
                    // in the table so it still owns the key.
                    let tail = if declined {
                        FoldTail::Decline
                    } else {
                        def_body
                            .last()
                            .map_or(FoldTail::Decline, |&tail| capture_fold_tail(ast, tail, 0))
                    };
                    out.push(HarvestedFoldDef {
                        owner: TOPLEVEL_FOLD_OWNER.to_string(),
                        method: method.clone(),
                        kind: DefKind::Instance,
                        tail,
                        has_explicit_return: *has_explicit_return,
                        arity: fold_arity(param_shape),
                        params: param_shape.clone(),
                        from_singleton_class: false,
                        inline_rbs_declined: declined,
                    });
                } else {
                    walk_fold_defs(ast, child, parent_qual, written, out);
                }
            }
        }
        Node::Statements { body, .. } => {
            for &child in body {
                walk_fold_defs(ast, child, parent_qual, written, out);
            }
        }
        Node::ClassDef { name, body, rooted, .. } | Node::ModuleDef { name, body, rooted, .. } => {
            if name.is_empty() {
                return;
            }
            // K4 (#1184), switch ON: a `::`-rooted header RESETS the fold
            // walk's qualified owner exactly as its written-name chain
            // already resets (`declaration_prefix`, the comment below) —
            // the definer tables (#141) and the registry key the re-anchored
            // name, so a literal-tail def inside `module Outer; class
            // ::Rooted` files under `Rooted` where `Rooted.new.m` resolves
            // it, not under the `Outer::Rooted` no call site spells.
            let parent_qual: &str = if rigor_parse::DECL_SITE_NESTING_SWITCH && *rooted {
                ""
            } else {
                parent_qual
            };
            let qualified = qualify_str(parent_qual, name);
            // The reference's `qualified_prefix` holds each declaration's
            // WRITTEN name as one element (`module A::V` pushes `"A::V"`,
            // where `module A; module V` pushes two) — `def_receiver_targets_
            // lexical_self?` reads it, so a `def V.x` directly in the body
            // files the singleton only under the former's `"V"`. A `::`-rooted
            // header resets the chain (`declaration_prefix`).
            let child_written = if *rooted {
                WrittenChain::default()
            } else {
                written.clone()
            };
            let child_written = child_written.push(name.clone());
            let is_module = matches!(ast.get(node), Node::ModuleDef { .. });
            for &child in body {
                match ast.get(child) {
                    // `class << <operand>` — its `def`s file on the
                    // operand's SINGLETON (`singleton_context_for`):
                    // `self` keeps the enclosing owner, a constant names
                    // itself, anything else names nothing.
                    Node::Definition {
                        is_singleton_class: true,
                        singleton_operand,
                        body: sclass_body,
                        ..
                    } => {
                        let sowner = match singleton_operand.map(|op| ast.get(op)) {
                            Some(Node::SelfExpr { .. }) => Some(qualified.clone()),
                            Some(Node::ConstantRead { name, .. }) if !name.is_empty() => {
                                Some(name.strip_prefix("::").unwrap_or(name).to_string())
                            }
                            _ => None,
                        };
                        if let Some(sowner) = sowner {
                            walk_singleton_fold_defs(ast, sclass_body, &sowner, out);
                        }
                    }
                    Node::Definition {
                        name,
                        singleton_name,
                        receiver_def_name,
                        def_receiver_path,
                        body: def_body,
                        has_explicit_return,
                        param_shape,
                        span,
                        ..
                    } => {
                        let declined = ast.inline_rbs_declined_def(*span);
                        let entry = match (name, singleton_name) {
                            (Some(m), _) => Some((m.clone(), DefKind::Instance)),
                            (None, Some(m)) => Some((m.clone(), DefKind::Singleton)),
                            // `def <path>.x` whose receiver names this class
                            // by the WRITTEN-name chain
                            // (`def_receiver_targets_lexical_self?` — `V`
                            // inside `module A; module V`, not inside
                            // `module A::V`): the reference files it on this
                            // class's singleton, like `def self.x` (#490,
                            // review finding 1).
                            (None, None) => match (receiver_def_name, def_receiver_path) {
                                (Some(m), Some(p))
                                    if receiver_path_targets_written(p, &child_written) =>
                                {
                                    Some((m.clone(), DefKind::Singleton))
                                }
                                _ => None,
                            },
                        };
                        if let Some((method, kind)) = entry {
                            let tail = if declined {
                                FoldTail::Decline
                            } else {
                                def_body
                                    .last()
                                    .map_or(FoldTail::Decline, |&tail| capture_fold_tail(ast, tail, 0))
                            };
                            out.push(HarvestedFoldDef {
                                owner: qualified.clone(),
                                method,
                                kind,
                                // Depth 0: `fold_key_sites` always entered
                                // `fold_expr` at 0, so the cap resets per SITE
                                // exactly as it did per key.
                                tail,
                                has_explicit_return: *has_explicit_return,
                                arity: fold_arity(param_shape),
                                params: param_shape.clone(),
                                from_singleton_class: false,
                                inline_rbs_declined: declined,
                            });
                        }
                    }
                    // The synthetic modules a concern's blocks define on:
                    // `class_methods do; def x = …` ⇒ `Owner::ClassMethods`,
                    // `included do; def self.x = …` ⇒ `Owner::<included>`
                    // (#2986/#3005). The reference's literal fold reads the
                    // def nodes filed on those synthetic owners.
                    Node::Call { receiver: None, method, block_body, .. }
                        if is_module
                            && !block_body.is_empty()
                            && matches!(
                                method.as_str(),
                                "class_methods" | "included" | "prepended"
                            ) =>
                    {
                        let (owner, mode) = if method == "class_methods" {
                            (format!("{qualified}::ClassMethods"), SyntheticBlockDefs::ClassMethods)
                        } else {
                            (
                                format!("{qualified}::<{method}>"),
                                SyntheticBlockDefs::IncludedBlock,
                            )
                        };
                        walk_synthetic_block_fold_defs(ast, block_body, &owner, mode, out);
                    }
                    _ => {}
                }
            }
            for &child in body {
                walk_fold_defs(ast, child, &qualified, &child_written, out);
            }
        }
        _ => {}
    }
}

/// Which synthetic concern-block owner a fold-def walk is collecting for.
#[derive(Clone, Copy)]
enum SyntheticBlockDefs {
    /// `class_methods do … end` ⇒ `Owner::ClassMethods`, receiverless defs.
    ClassMethods,
    /// `included do … end` / `prepended do … end` ⇒ `Owner::<hook>`,
    /// `def self.x` (and receiverless defs in `class << self`).
    IncludedBlock,
}

/// Walks a concern block body like the reference's
/// `record_class_methods_block` / `record_hook_block_singleton_defs`,
/// capturing the defs it files on the synthetic owner (`Owner::ClassMethods`,
/// `Owner::<included>`). Stops at a nested def, class, module or
/// `class << self` body the way `CONCERN_BLOCK_STOPS` does.
fn walk_synthetic_block_fold_defs(
    ast: &LoweredAst,
    ids: &[NodeId],
    owner: &str,
    mode: SyntheticBlockDefs,
    out: &mut Vec<HarvestedFoldDef>,
) {
    for &id in ids {
        let node = ast.get(id);
        match node {
            Node::Definition {
                is_singleton_class: true,
                body: sclass_body,
                ..
            } => {
                if matches!(mode, SyntheticBlockDefs::IncludedBlock) {
                    for &child in sclass_body {
                        if let Node::Definition {
                            name: Some(method),
                            singleton_name: None,
                            receiver_def_name: None,
                            body: def_body,
                            has_explicit_return,
                            param_shape,
                            span,
                            ..
                        } = ast.get(child)
                        {
                            let declined = ast.inline_rbs_declined_def(*span);
                            let tail = if declined {
                                FoldTail::Decline
                            } else {
                                def_body
                                    .last()
                                    .map_or(FoldTail::Decline, |&tail| capture_fold_tail(ast, tail, 0))
                            };
                            out.push(HarvestedFoldDef {
                                owner: owner.to_string(),
                                method: method.clone(),
                                kind: DefKind::Instance,
                                tail,
                                has_explicit_return: *has_explicit_return,
                                arity: fold_arity(param_shape),
                                params: param_shape.clone(),
                                from_singleton_class: false,
                                inline_rbs_declined: declined,
                            });
                        }
                    }
                }
            }
            Node::Definition {
                name,
                singleton_name,
                receiver_def_name,
                body: def_body,
                has_explicit_return,
                param_shape,
                span,
                ..
            } => {
                let declined = ast.inline_rbs_declined_def(*span);
                let method = match mode {
                    SyntheticBlockDefs::ClassMethods
                        if receiver_def_name.is_none() && singleton_name.is_none() =>
                    {
                        name.clone()
                    }
                    SyntheticBlockDefs::IncludedBlock
                        if receiver_def_name.is_none() && name.is_none() =>
                    {
                        singleton_name.clone()
                    }
                    _ => None,
                };
                if let Some(method) = method {
                    let tail = if declined {
                        FoldTail::Decline
                    } else {
                        def_body
                            .last()
                            .map_or(FoldTail::Decline, |&tail| capture_fold_tail(ast, tail, 0))
                    };
                    out.push(HarvestedFoldDef {
                        owner: owner.to_string(),
                        method,
                        kind: DefKind::Instance,
                        tail,
                        has_explicit_return: *has_explicit_return,
                        arity: fold_arity(param_shape),
                        params: param_shape.clone(),
                        from_singleton_class: false,
                        inline_rbs_declined: declined,
                    });
                }
            }
            Node::ClassDef { .. } | Node::ModuleDef { .. } | Node::Lambda { .. } => {}
            Node::Call {
                receiver,
                args,
                ..
            } => {
                // `CONCERN_BLOCK_STOPS`: a nested block (a call's block body)
                // defines elsewhere, so do not descend into it.
                let mut children: Vec<NodeId> = Vec::new();
                children.extend(receiver.iter().copied());
                children.extend(args.iter().copied());
                walk_synthetic_block_fold_defs(ast, &children, owner, mode, out);
            }
            _ => {
                let mut children = Vec::new();
                super::def_attribution::def_walk_children(node, &mut children);
                walk_synthetic_block_fold_defs(ast, &children, owner, mode, out);
            }
        }
    }
}

/// Upstream #1936 / v0.4.5 #2045 (`scope_indexer.rb`
/// `supersede_singleton_def_nodes`): a non-`def` definer written on the
/// class's own singleton class replaces the singleton method an earlier
/// `def self.x` installed, so the reference contests the slot and the typing
/// read declines. The definers: `singleton_class.alias_method` /
/// `define_method` / `remove_method` / `undef_method` / `attr_*` (`attr_writer`
/// only `x=`) and its `class_eval` family and `send` (any name),
/// `define_singleton_method`, and in a `class << self` body the receiverless
/// calls of the same names and `alias`. Certain or possible alike — under an
/// `if`, in a block — and a call whose names are not all literal contests
/// every name. A `def` written after the definer wins again, read across the
/// file's bodies of the class (a same-file reopening counts). The superseded
/// singleton sites in `out` (this file's harvest) capture a `Decline` tail.
///
/// Issue #476 — the reference's singleton slot is last-writer-wins
/// (`SingletonDefTable#write`), and more writers fill it than the harvest
/// captures as sites: a `module_function` copy (the bare toggle's later
/// `def x`, or `module_function :x`), a `def` in an `instance_eval` /
/// `instance_exec` block, a `def self.x` in a `class_eval`-family block, a
/// `def C.x`, and a `def self.x` the reference writes as POSSIBLE (under an
/// `if`, in a block), which leaves the slot contested. The port folds none
/// of these, so each counts as a superseding event here and the earlier site
/// declines: where the reference folds the later writer's body instead (a
/// certain `module_function` copy) the port is silent, a coverage loss and
/// never a false positive. Only a site the harvest itself captured (a direct
/// body `def self.x`, a `class << self` body `def`) wins the slot back. The
/// explicit-receiver forms (`V.instance_eval { def x }`,
/// `V.singleton_class.alias_method`, `def V.x`) may sit anywhere in the
/// file, and match an owner by the receiver path's last segment, a superset
/// of the lexical resolutions.
pub(crate) fn decline_superseded_singletons(ast: &LoweredAst, out: &mut [HarvestedFoldDef]) {
    let mut owners: Vec<(NodeId, String, WrittenChain)> = Vec::new();
    qualified_bodies(ast, ast.root(), "", &WrittenChain::default(), &mut owners);
    let idx = supersede_index(ast, &owners);
    let mut events: HashMap<String, Vec<SingletonEvent>> = HashMap::new();
    for (id, owner, written) in &owners {
        events
            .entry(owner.clone())
            .or_default()
            .extend(singleton_events(ast, *id, owner, written, &idx));
    }
    let foreign = foreign_singleton_events(ast);
    for (owner, evs) in &mut events {
        let tail = owner.rsplit("::").next().unwrap_or(owner);
        evs.extend(
            foreign
                .iter()
                .filter(|(path, _)| path.rsplit("::").next() == Some(tail))
                .map(|(_, e)| e.clone()),
        );
        evs.sort_by_key(|(off, _)| *off);
        for d in out.iter_mut() {
            if d.owner == *owner && d.kind == DefKind::Singleton && superseded(evs, &d.method) {
                d.tail = FoldTail::Decline;
            }
        }
    }
}

/// `(offset, Ok(def name) | Err(superseded names, None = every name))`.
type SingletonEvent = (usize, Result<String, Option<Vec<String>>>);

/// Whether a `def <path>.x` receiver names `owner` — used for contexts
/// whose owner prefix is a RESOLVED segment chain (an eval receiver's
/// `eval_receiver_prefix`, a `class << Const` owner): `path` is a TAIL of
/// `owner`'s qualified segments (`V` or `A::V` inside `module A::V`; never
/// a longer path than the prefix, and never under an empty one).
fn receiver_path_is_owner(path: &str, owner: &str) -> bool {
    owner == path || owner.strip_suffix(path).is_some_and(|h| h.ends_with("::"))
}

/// `def_receiver_targets_lexical_self?` — the same check over the WRITTEN
/// declaration-name chain, where each `class`/`module` keyword contributes
/// its header text as ONE element: `def V.x` inside `module A; module V`
/// names `V`, inside `module A::V` it names nothing (the innermost written
/// name is `"A::V"`, #490 review). A receiver of more segments than the
/// chain is long can only defensively match `A::V`-style spellings Ruby
/// cannot actually parse.
fn receiver_path_targets_written(path: &str, written: &WrittenChain) -> bool {
    let path = path.strip_prefix("::").unwrap_or(path);
    let segs: Vec<&str> = path.split("::").collect();
    written.tail_is(&segs)
}

fn superseded(events: &[SingletonEvent], name: &str) -> bool {
    let last_def = events
        .iter()
        .filter(|(_, e)| matches!(e, Ok(m) if m == name))
        .map(|(off, _)| *off)
        .max();
    events.iter().any(|(off, e)| match e {
        Err(None) => last_def.is_none_or(|d| *off > d),
        Err(Some(ns)) => ns.iter().any(|m| m == name) && last_def.is_none_or(|d| *off > d),
        Ok(_) => false,
    })
}

/// Every named class/module body with its qualified name, as
/// [`walk_fold_defs`] qualifies it, and its WRITTEN-name chain (one element
/// per declaration keyword — see `receiver_path_targets_written`).
fn qualified_bodies(
    ast: &LoweredAst,
    node: NodeId,
    parent_qual: &str,
    written: &WrittenChain,
    out: &mut Vec<(NodeId, String, WrittenChain)>,
) {
    match ast.get(node) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                qualified_bodies(ast, child, parent_qual, written, out);
            }
        }
        Node::ClassDef { name, body, rooted, .. } | Node::ModuleDef { name, body, rooted, .. } => {
            if name.is_empty() {
                return;
            }
            // K4 (#1184): the same rooted reset as [`walk_fold_defs`] — the
            // owners `decline_superseded_singletons` matches against the
            // folded defs' `owner` must key the same name, or a later
            // `undef_method` / `define_singleton_method` inside `module
            // Outer; class ::Rooted` missed the `Rooted` def and a stale
            // literal folded (PR #1199 review, finding 1).
            let parent_qual: &str = if rigor_parse::DECL_SITE_NESTING_SWITCH && *rooted {
                ""
            } else {
                parent_qual
            };
            let qualified = qualify_str(parent_qual, name);
            let child_written = if *rooted {
                WrittenChain::default()
            } else {
                written.clone()
            };
            let child_written = child_written.push(name.clone());
            out.push((node, qualified.clone(), child_written.clone()));
            for &child in body {
                qualified_bodies(ast, child, &qualified, &child_written, out);
            }
        }
        _ => {}
    }
}

/// One node kind the old `nested` scope list carried: every `Definition`,
/// `ClassDef` and `ModuleDef` inside an owner's span, flagged by whether it
/// is a `class << self` (`own` in the old tuple).
#[derive(Clone, Copy)]
enum ScopeKind {
    /// `ClassDef` / `ModuleDef`, named or not — an unnamed one is never an
    /// owner but still blocks attribution to outer owners, as `nested` did.
    ClassModule,
    /// A plain `def` (non-singleton-class `Definition`).
    MethodDef,
    /// `class << self` (`nested`'s `own: true`).
    SclassSelf,
    /// `class << <non-self>` (`nested`'s `own: false`).
    SclassOther,
}

/// One `*_eval` / `*_exec` call with a literal block — the union of the old
/// `self_eval_blocks` / `foreign_eval_blocks` domains. Whether a receiver is
/// "self" is owner-dependent, so the receiver is kept unclassified.
struct EvalSite {
    /// The whole CALL's span — the `within(n.span(), class_span)` side of the
    /// old scan (an eval is a candidate only for owners containing the call).
    call: Span,
    /// The literal block's span — the `within(span, *b)` side.
    block: Span,
    /// `instance_eval` / `instance_exec` vs the `class_eval` family.
    instance: bool,
    recv: EvalRecv,
}

enum EvalRecv {
    /// No receiver or a `self` receiver — self for every owner.
    Bare,
    /// A `ConstantRead` receiver (raw `name`, `::`-prefix stripped at check)
    /// — self iff the path tail-matches the owner.
    Const(String),
    /// Any other receiver — foreign to every owner.
    Other,
}

/// rigor-rs#424 — the per-file indexes `singleton_events` needs, computed
/// ONCE instead of the per-owner `ast.iter()` scans (three per owner plus an
/// O(scopes) `nested` search per node — cubic on a deep `class` nest).
///
/// The owner a node reports to is decided by its innermost enclosing scope
/// alone: for an owner `O`, `nested` held every scope inside `O`, so the
/// innermost one containing the node is simply the node's own innermost
/// scope `s1` (every scope inside `O` and containing the node is inside
/// `s1`'s chain... `s1` is by definition the innermost ANYWHERE). A node
/// therefore reports to `s1` when `s1` is a class/module, to EVERY enclosing
/// class/module when `s1` is a `class << self` (`nested`'s `own` arm — the
/// transparency the old code had, where an outer owner's innermost was also
/// `s1`), and to no one otherwise.
struct SupersedeIndex {
    /// Per arena node (indexed by `NodeId`), `scopes` index +1 of its
    /// innermost enclosing scope — 0 for top-level nodes.
    inner_scope: Vec<u32>,
    /// Scope `(id, span, kind)` in arena order (the `nested` list's domain).
    scopes: Vec<(NodeId, Span, ScopeKind)>,
    /// Per scope, its parent scope's `scopes` index +1.
    scope_parent: Vec<u32>,
    /// Per arena node, `evals` index +1 of the innermost eval BLOCK
    /// containing it.
    inner_eval: Vec<u32>,
    evals: Vec<EvalSite>,
    /// Per eval, the `evals` index +1 of the eval block containing ITS
    /// block — walking `inner_eval` then `eval_parent` enumerates a node's
    /// enclosing eval blocks innermost-first.
    eval_parent: Vec<u32>,
    /// Owner `NodeId` → its reporting nodes, in arena order.
    attributed: HashMap<NodeId, Vec<NodeId>>,
}

/// One merged containment sweep: `containers` (scope spans, eval BLOCK
/// spans) and `queries` (every node's span) sorted by (start, end desc); a
/// container still open when an item passes is its innermost enclosing one —
/// the same `within` semantics the per-node `min_by_key` searches applied,
/// at O(sort) instead of O(containers × queries). Returns each query's
/// innermost container +1 and each container's parent container +1.
/// Shared with `method_returns::superseded_defs` (rigor-rs#424).
pub(crate) fn containment_links(containers: &[Span], queries: &[Span]) -> (Vec<u32>, Vec<u32>) {
    use std::cmp::Reverse;
    let mut items: Vec<(usize, Reverse<usize>, bool, u32)> =
        Vec::with_capacity(containers.len() + queries.len());
    for (i, s) in containers.iter().enumerate() {
        items.push((s.0, Reverse(s.1), false, i as u32));
    }
    for (i, s) in queries.iter().enumerate() {
        items.push((s.0, Reverse(s.1), true, i as u32));
    }
    items.sort_unstable();
    let mut inner = vec![0u32; queries.len()];
    let mut parent = vec![0u32; containers.len()];
    let mut stack: Vec<u32> = Vec::new();
    for (_, _, is_query, i) in items {
        let end = if is_query {
            queries[i as usize].1
        } else {
            containers[i as usize].1
        };
        while stack.last().is_some_and(|&t| containers[t as usize].1 < end) {
            stack.pop();
        }
        if is_query {
            inner[i as usize] = stack.last().map_or(0, |&t| t + 1);
        } else {
            parent[i as usize] = stack.last().map_or(0, |&t| t + 1);
            stack.push(i);
        }
    }
    (inner, parent)
}

fn supersede_index(
    ast: &LoweredAst,
    owners: &[(NodeId, String, WrittenChain)],
) -> SupersedeIndex {
    let owner_pos: HashMap<NodeId, usize> = owners
        .iter()
        .enumerate()
        .map(|(i, (id, _, _))| (*id, i))
        .collect();
    let mut scopes: Vec<(NodeId, Span, ScopeKind)> = Vec::new();
    let mut scope_spans: Vec<Span> = Vec::new();
    let mut evals: Vec<EvalSite> = Vec::new();
    let mut eval_spans: Vec<Span> = Vec::new();
    // Queries are EVERY node's span, indexed by `NodeId` (`iter()` walks the
    // arena in id order).
    let mut queries: Vec<Span> = Vec::new();
    for (id, n) in ast.iter() {
        queries.push(n.span());
        match n {
            Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                scopes.push((id, n.span(), ScopeKind::ClassModule));
                scope_spans.push(n.span());
            }
            Node::Definition {
                is_singleton_class,
                singleton_operand,
                ..
            } => {
                let kind = if *is_singleton_class {
                    if singleton_operand
                        .is_some_and(|op| matches!(ast.get(op), Node::SelfExpr { .. }))
                    {
                        ScopeKind::SclassSelf
                    } else {
                        ScopeKind::SclassOther
                    }
                } else {
                    ScopeKind::MethodDef
                };
                scopes.push((id, n.span(), kind));
                scope_spans.push(n.span());
            }
            _ => {}
        }
        if let Node::Call {
            receiver,
            method,
            block_span: Some(block),
            ..
        } = n
        {
            let instance = INSTANCE_EVALS.contains(&method.as_str());
            if instance || CLASS_EVALS.contains(&method.as_str()) {
                let recv = match receiver.map(|r| ast.get(r)) {
                    None | Some(Node::SelfExpr { .. }) => EvalRecv::Bare,
                    Some(Node::ConstantRead { name, .. }) => EvalRecv::Const(name.to_string()),
                    Some(_) => EvalRecv::Other,
                };
                evals.push(EvalSite {
                    call: n.span(),
                    block: *block,
                    instance,
                    recv,
                });
                eval_spans.push(*block);
            }
        }
    }
    let (inner_scope, scope_parent) = containment_links(&scope_spans, &queries);
    let (inner_eval, eval_parent) = containment_links(&eval_spans, &queries);
    // Attribute each node to the owners it reports to (arena order, so each
    // owner's list comes out id-sorted exactly like the old `ast.iter()`
    // loop). `class << self` interiors fan out to EVERY enclosing
    // class/module — the transparency the old `nested` searches had.
    let mut attributed: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    for (id, _) in ast.iter() {
        // A scope node's own span contains its query, so its innermost
        // container is ITSELF — step out to the innermost OTHER scope first,
        // exactly the old searches' `*sid != id` exclusion (without this a
        // direct-body `def` would see itself as its scope and file nowhere).
        let si = match inner_scope[id.0 as usize] {
            si if si > 0 && scopes[(si - 1) as usize].0 == id => {
                scope_parent[(si - 1) as usize]
            }
            si => si,
        };
        if si == 0 {
            continue;
        }
        let (sid, _, kind) = scopes[(si - 1) as usize];
        match kind {
            ScopeKind::ClassModule => {
                if owner_pos.contains_key(&sid) {
                    attributed.entry(sid).or_default().push(id);
                }
            }
            ScopeKind::SclassSelf => {
                let mut a = scope_parent[(si - 1) as usize];
                while a > 0 {
                    let (aid, _, akind) = scopes[(a - 1) as usize];
                    if matches!(akind, ScopeKind::ClassModule) && owner_pos.contains_key(&aid) {
                        attributed.entry(aid).or_default().push(id);
                    }
                    a = scope_parent[(a - 1) as usize];
                }
            }
            _ => {}
        }
    }
    SupersedeIndex {
        inner_scope,
        scopes,
        scope_parent,
        inner_eval,
        evals,
        eval_parent,
        attributed,
    }
}

/// The `*_eval` / `*_exec` calls whose block body runs with `self` the
/// receiver: an `instance_*` block's every `def` binds on the receiver's
/// singleton, a `class_eval`-family block's `def self.x` does.
const INSTANCE_EVALS: [&str; 2] = ["instance_eval", "instance_exec"];
const CLASS_EVALS: [&str; 4] = ["class_eval", "class_exec", "module_eval", "module_exec"];

fn literal_name(ast: &LoweredAst, id: NodeId) -> Option<String> {
    match ast.get(id) {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => Some(value.clone()),
        _ => None,
    }
}

/// `None` = every name.
fn all_literal_names(ast: &LoweredAst, args: &[NodeId]) -> Option<Vec<String>> {
    let names: Vec<String> = args.iter().filter_map(|&a| literal_name(ast, a)).collect();
    (!names.is_empty() && names.len() == args.len()).then_some(names)
}

/// The names a naming call on a singleton class replaces
/// (`singleton_naming_call_names`): `Some(None)` for every name, `None` for a
/// call that names nothing.
fn singleton_naming(ast: &LoweredAst, method: &str, args: &[NodeId]) -> Option<Option<Vec<String>>> {
    Some(match method {
        "class_eval" | "class_exec" | "module_eval" | "module_exec" | "instance_eval"
        | "instance_exec" | "send" | "public_send" | "__send__" => None,
        "alias_method" | "define_method" => all_literal_names(ast, &args[..args.len().min(1)]),
        "remove_method" | "undef_method" => all_literal_names(ast, args),
        "attr_reader" => all_literal_names(ast, args),
        "attr_writer" => {
            all_literal_names(ast, args).map(|ns| ns.iter().map(|n| format!("{n}=")).collect())
        }
        "attr_accessor" => all_literal_names(ast, args)
            .map(|ns| ns.iter().flat_map(|n| [n.clone(), format!("{n}=")]).collect()),
        _ => return None,
    })
}

/// The `def` ids of `class_id`'s body the harvest captures as singleton
/// sites ([`walk_fold_defs`] / [`walk_singleton_fold_defs`]): a direct
/// `def self.x`, and every `def` of a direct `class << self` body except
/// `def self.x`. Inside `class <<` a non-self receiver still files on the
/// owner whatever it names (`def W.x`, `def obj.x` — #490 review); a
/// SelfNode receiver does not (`def_side` returns nil, rigor-rs #975).
/// These are the reference's certain slot writes; every other singleton
/// write is possible or not folded.
fn certain_singleton_defs(
    ast: &LoweredAst,
    body: &[NodeId],
    in_sc: bool,
    written: &WrittenChain,
    out: &mut HashSet<NodeId>,
) {
    for &child in body {
        match ast.get(child) {
            Node::Definition { is_singleton_class: true, singleton_operand, body: inner, .. } => {
                if !in_sc && singleton_operand.is_some_and(|op| matches!(ast.get(op), Node::SelfExpr { .. })) {
                    certain_singleton_defs(ast, inner, true, written, out);
                }
            }
            Node::Definition { name: Some(_), .. } if in_sc => {
                out.insert(child);
            }
            // A direct-body `def self.x` (`in_sc == false`) is a certain write.
            // Inside `class <<` it is not: `def_side` returns nil for a
            // SelfNode when `in_singleton_class == true` (rigor-rs #975).
            // The #490 reading that this arm is unconditional is stale
            // against pin v0.4.8.
            Node::Definition { singleton_name: Some(_), .. } if !in_sc => {
                out.insert(child);
            }
            // `def <recv>.x`: inside `class <<` it is certain whatever the
            // receiver; in a direct body it must name the class by the
            // written-name chain (`module A::V` does not take `def V.x`).
            Node::Definition { receiver_def_name: Some(_), def_receiver_path, .. }
                if in_sc
                    || def_receiver_path
                        .as_ref()
                        .is_some_and(|p| receiver_path_targets_written(p, written)) =>
            {
                out.insert(child);
            }
            _ => {}
        }
    }
}

fn singleton_events(
    ast: &LoweredAst,
    class_id: NodeId,
    owner: &str,
    written: &WrittenChain,
    idx: &SupersedeIndex,
) -> Vec<SingletonEvent> {
    let within = |a: Span, b: Span| b.0 <= a.0 && a.1 <= b.1;
    let class_node = ast.get(class_id);
    let class_span = class_node.span();
    let mut certain: HashSet<NodeId> = HashSet::new();
    if let Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } = class_node {
        certain_singleton_defs(ast, body, false, written, &mut certain);
    }
    let self_or_none =
        |r: &Option<NodeId>| r.is_none_or(|r| matches!(ast.get(r), Node::SelfExpr { .. }));
    // Whether one of the index's eval sites keeps THIS class's self
    // (`eval_named_receiver?`): a bare or `self` receiver, or a constant
    // receiver tail-matching this class. The index kept the receiver
    // unclassified because the answer is owner-dependent; any other
    // receiver moves the block's self to the receiver (`W.instance_eval
    // { def x }` inside `module V` binds `W.x`, and an unnameable
    // receiver's interior names nothing — both are
    // [`foreign_singleton_events`]' domain, not this class's).
    let eval_is_self = |e: &EvalSite| match &e.recv {
        EvalRecv::Bare => true,
        EvalRecv::Const(name) => {
            receiver_path_is_owner(name.strip_prefix("::").unwrap_or(name), owner)
        }
        EvalRecv::Other => false,
    };
    let mut events: Vec<SingletonEvent> = Vec::new();
    // Bare `module_function` toggles of this body, and the receiverless
    // instance `def`s of this body (each a copy candidate).
    let mut mf_toggles: Vec<usize> = Vec::new();
    let mut instance_defs: Vec<(usize, String)> = Vec::new();
    // The old scan's domain in index terms: every node the body holds whose
    // innermost OTHER scope is this class itself (the direct body, `in_sc`
    // false) or a `class << self` somewhere inside it (`in_sc` true), and
    // which no foreign eval block encloses. `supersede_index` attributed
    // exactly those nodes per owner, in arena order.
    for &id in idx.attributed.get(&class_id).into_iter().flatten() {
        let n = ast.get(id);
        let span = n.span();
        // The innermost scope holding `n`, not `n` itself — a scope node's
        // own span contains its query, so step out to the parent first (the
        // old search's `*sid != id`). Attribution guarantees the result is
        // this class or a `class << self` inside it; anything else files
        // under another owner.
        let mut si = idx.inner_scope[id.0 as usize];
        if si > 0 && idx.scopes[(si - 1) as usize].0 == id {
            si = idx.scope_parent[(si - 1) as usize];
        }
        let (in_sc, sclass_span) = match si.checked_sub(1).map(|i| idx.scopes[i as usize]) {
            Some((sid, _, ScopeKind::ClassModule)) if sid == class_id => (false, None),
            Some((_, ss, ScopeKind::SclassSelf)) => (true, Some(ss)),
            _ => continue,
        };
        // The node's enclosing eval blocks, innermost first. An eval counts
        // for this owner only when its CALL sits inside the body (the old
        // collection scan's `within(n.span(), class_span)` — an eval
        // ENCLOSING the class is another owner's business, and its blocks
        // hold no node the body could report).
        let mut foreign = false;
        let mut self_ei = 0u32;
        let mut ei = idx.inner_eval[id.0 as usize];
        while ei > 0 {
            let e = &idx.evals[(ei - 1) as usize];
            if within(e.call, class_span) {
                if eval_is_self(e) {
                    if self_ei == 0 {
                        self_ei = ei;
                    }
                } else {
                    // An eval-block interior whose block runs under another
                    // self files its writes on THAT owner, not this class.
                    foreign = true;
                    break;
                }
            }
            ei = idx.eval_parent[(ei - 1) as usize];
        }
        if foreign {
            continue;
        }
        // The innermost self-eval block holding `n` — eval blocks nest
        // between `Definition` scopes, so which context governs a def or a
        // call depends on the INNERMOST of the two: a `class <<` inside a
        // self-eval is `in_singleton_class` territory (it outranks the
        // eval's `call_singleton`), while an eval nested INSIDE a
        // `class <<` rebinds the defs its body reaches. `self_ei` is that
        // block's index from the chain walk above (0 = none).
        let sclass_innermost = match sclass_span {
            Some(ss) => self_ei == 0 || within(ss, idx.evals[(self_ei - 1) as usize].block),
            None => false,
        };
        // A certain site wins the slot back; any other write of the name
        // contests it.
        let write = |m: &String| {
            if certain.contains(&id) {
                (span.0, Ok(m.clone()))
            } else {
                (span.0, Err(Some(vec![m.clone()])))
            }
        };
        // Whether `n`'s innermost scope is a `class << self` whose body holds
        // an `instance_*` eval `n` sits in — its `def`s bind on the
        // singleton's own singleton (`defs_singleton == :unnameable`), which
        // nothing names, so the reference skips the write entirely. An eval
        // OUTSIDE the `class <<` (`instance_eval { class << self; def x }`)
        // does not match: the def still contests this class's slot. Eval
        // blocks nest, so the chain walk can stop at the first block past
        // the `class <<`.
        let in_singleton_self_eval = sclass_span.is_some_and(|ss| {
            let mut ei = idx.inner_eval[id.0 as usize];
            while ei > 0 {
                let e = &idx.evals[(ei - 1) as usize];
                if !within(e.block, ss) {
                    break;
                }
                if e.instance && eval_is_self(e) {
                    return true;
                }
                ei = idx.eval_parent[(ei - 1) as usize];
            }
            false
        });
        match n {
            // A direct-body `def self.x` writes the slot. Inside `class <<`
            // (`in_sc`) it is not an event: not `Ok` (that resurrects an
            // outer literal across `define_singleton_method`) and not `Err`
            // (that contests an outer `def self.x` the reference keeps).
            // `def_side` returns nil here (rigor-rs #975). An `instance_eval`
            // body is not this skip — `in_sc` is only `class << self`.
            Node::Definition { singleton_name: Some(m), .. } if !in_sc => {
                events.push(write(m))
            }
            // `def <recv>.x` — the eval context outranks the `class <<`
            // one: inside an `instance_*` self-eval the def binds the eval
            // owner's singleton unconditionally (`defs_singleton`), except
            // under a `class <<` interior where it binds the singleton's
            // own singleton — `:unnameable`, skipped. Inside a `class_eval`
            // self-eval it binds only when the receiver names the eval's
            // owner. Inside `class <<` outside any eval ANY receiver files
            // the owner's slot (`in_singleton_class` is unconditional —
            // `def W.x`, `def obj.x`). In a direct body the receiver must
            // name the class by the WRITTEN-name chain
            // (`def_receiver_targets_lexical_self?`). A def that names
            // another class's singleton stays
            // [`foreign_singleton_events`]' domain.
            Node::Definition { receiver_def_name: Some(m), def_receiver_path, .. } => {
                if sclass_innermost {
                    // `class <<` governs — inside it ANY receiver files
                    // the owner's slot (`in_singleton_class` is
                    // unconditional — `def W.x`, `def obj.x`).
                    events.push(write(m));
                } else if self_ei > 0 {
                    let self_eval = &idx.evals[(self_ei - 1) as usize];
                    if self_eval.instance {
                        // `instance_*` eval — `defs_singleton` binds every
                        // def, except under a `class <<` interior where
                        // it binds the singleton's own singleton
                        // (`:unnameable`, skipped).
                        if !in_singleton_self_eval {
                            events.push((span.0, Err(Some(vec![m.clone()]))));
                        }
                    } else if def_receiver_path
                        .as_ref()
                        .is_some_and(|p| receiver_path_is_owner(p, owner))
                    {
                        events.push((span.0, Err(Some(vec![m.clone()]))));
                    }
                } else if def_receiver_path
                    .as_ref()
                    .is_some_and(|p| receiver_path_targets_written(p, written))
                {
                    // A direct-body `def <recv>.x` must name the class by
                    // the WRITTEN-name chain
                    // (`def_receiver_targets_lexical_self?`). A def that
                    // names another class's singleton stays
                    // [`foreign_singleton_events`]' domain.
                    events.push(write(m));
                }
            }
            Node::Definition { name: Some(m), .. } => {
                // A bare `def x` binds the singleton under an `instance_*`
                // self-eval (unless it is the `:unnameable` shape) and under
                // `class <<`; under `class_eval` it is an ordinary instance
                // def of the eval's owner — no singleton write at all.
                if sclass_innermost {
                    events.push(write(m));
                } else if self_ei > 0 && idx.evals[(self_ei - 1) as usize].instance {
                    if !in_singleton_self_eval {
                        events.push((span.0, Err(Some(vec![m.clone()]))));
                    }
                } else if self_ei == 0 {
                    instance_defs.push((span.0, m.clone()));
                }
                // `class_eval` interior — instance-side, no event.
            }
            Node::Alias { new_name, .. } if in_sc => {
                events.push((span.0, Err(literal_name(ast, *new_name).map(|m| vec![m]))));
            }
            Node::Call { receiver: None, method, args, .. } if method == "module_function" && !in_sc => {
                if args.is_empty() {
                    mf_toggles.push(span.0);
                } else {
                    // `module_function :x` copies `x` at the call; a
                    // `module_function def x` argument copies nothing
                    // (`each_singleton_copy`).
                    let names: Vec<String> = args.iter().filter_map(|&a| literal_name(ast, a)).collect();
                    if !names.is_empty() {
                        events.push((span.0, Err(Some(names))));
                    }
                }
            }
            Node::Call { receiver, method, args, .. } => {
                let on_singleton_class = receiver.is_some_and(|r| {
                    matches!(ast.get(r), Node::Call { method, receiver: rr, .. }
                        if method == "singleton_class" && self_or_none(rr))
                });
                // `singleton_call_target` — `singleton_class.X` and a bare
                // `define_singleton_method` need `!in_singleton_class`
                // (inside `class <<` they are instance-of-singleton-side),
                // while inside `class <<` every bare/`self.` naming call
                // supersedes. `sclass_innermost` applies the same nesting
                // rule as the def arms.
                let names = if on_singleton_class && !sclass_innermost {
                    singleton_naming(ast, method, args)
                } else if self_or_none(receiver) && method == "define_singleton_method" && !sclass_innermost {
                    Some(all_literal_names(ast, &args[..args.len().min(1)]))
                } else if self_or_none(receiver) && sclass_innermost {
                    singleton_naming(ast, method, args)
                } else {
                    None
                };
                if let Some(names) = names {
                    events.push((span.0, Err(names)));
                }
            }
            _ => {}
        }
    }
    // A bare `module_function` copies every later receiverless `def` onto the
    // singleton, up to a bare `public` / `private` / `protected` that ends
    // the mode (`each_singleton_sibling`, #1968). The toggle is read wherever
    // it sits and a reset only as a direct body statement, where it surely
    // runs: an over-approximation, so only more declines.
    let resets: Vec<usize> = match class_node {
        Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => body
            .iter()
            .filter_map(|&c| match ast.get(c) {
                Node::Call { receiver, method, args, span, .. }
                    if args.is_empty()
                        && self_or_none(receiver)
                        && matches!(method.as_str(), "public" | "private" | "protected") =>
                {
                    Some(span.0)
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    for (off, m) in instance_defs {
        let on = mf_toggles
            .iter()
            .filter(|&&t| t < off)
            .max()
            .is_some_and(|&t| !resets.iter().any(|&r| t < r && r < off));
        if on {
            events.push((off, Err(Some(vec![m]))));
        }
    }
    events
}

/// The singleton writes of the file whose owner a CONSTANT receiver names, as
/// `(receiver path, event)`: `C.instance_eval { def x }` (every `def`),
/// `C.class_eval { def self.x }` (a singleton `def`, or one in a `class <<`
/// there), `C.singleton_class.<naming call>`, `def C.x`, and — issue #490 —
/// the singleton-slot writers the reference reads INSIDE an eval block: a
/// bare/`self.` `define_singleton_method`, a bare/`self.`-`singleton_class`
/// naming call (`singleton_class.alias_method`, `.define_method`, `.attr_*`,
/// the eval/`send` family), and `alias` under an `instance_*` eval
/// (`supersede_singleton_def_nodes` under `defs_singleton`).
fn foreign_singleton_events(ast: &LoweredAst) -> Vec<(String, SingletonEvent)> {
    use rigor_parse::Span;
    let within = |a: Span, b: Span| b.0 <= a.0 && a.1 <= b.1;
    let const_path = |r: Option<NodeId>| match r.map(|r| ast.get(r)) {
        Some(Node::ConstantRead { name, .. }) if !name.is_empty() => Some(name.to_string()),
        _ => None,
    };
    let self_or_none =
        |r: &Option<NodeId>| r.is_none_or(|r| matches!(ast.get(r), Node::SelfExpr { .. }));
    // (receiver path, block span, `instance_*`?)
    let mut eval_blocks: Vec<(String, Span, bool)> = Vec::new();
    let mut out: Vec<(String, SingletonEvent)> = Vec::new();
    // `class <<` spans, used before `sclasses` below to keep
    // `Const.singleton_class.X` quiet inside them: the reference's first
    // `singleton_call_target` arm is gated on `!in_singleton_class`.
    let sclass_all: Vec<Span> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Definition { is_singleton_class: true, .. } => Some(n.span()),
            _ => None,
        })
        .collect();
    for (_, n) in ast.iter() {
        let Node::Call { receiver, method, args, block_span, span, .. } = n else {
            continue;
        };
        if let (Some(path), Some(b)) = (const_path(*receiver), block_span) {
            if INSTANCE_EVALS.contains(&method.as_str()) {
                eval_blocks.push((path, *b, true));
            } else if CLASS_EVALS.contains(&method.as_str()) {
                eval_blocks.push((path, *b, false));
            }
        }
        let sc_path = receiver.and_then(|r| match ast.get(r) {
            Node::Call { method, receiver: rr, .. } if method == "singleton_class" => const_path(*rr),
            _ => None,
        });
        if let Some(path) = sc_path {
            if !sclass_all.iter().any(|s| within(*span, *s)) {
                if let Some(names) = singleton_naming(ast, method, args) {
                    out.push((path, (span.0, Err(names))));
                }
            }
        }
    }
    // `class <<` interiors OUTSIDE a class body's own scan — at top level,
    // inside a `class << Const`, inside a `def`, inside an eval block —
    // still read `in_singleton_class` writers on the reference
    // (`walk_singleton_body`): a bare/`self.` naming call (`alias_method`,
    // `define_method`, `attr_*`, the eval/`send` family — never
    // `define_singleton_method`, which the naming list does not reach) and
    // the `alias` keyword supersede the `class <<` TARGET's slots. `self`
    // names the innermost enclosing eval receiver (`class << self` inside
    // `V.instance_eval` opens V's singleton); `class << self` inside a
    // class body is already covered by `singleton_events`' in_sc arm, and
    // `class << self` inside another `class <<` names the singleton's own
    // singleton — `:unnameable`, skipped.
    let sclasses: Vec<(NodeId, Span, Option<String>)> = ast
        .iter()
        .filter_map(|(id, n)| match n {
            Node::Definition { is_singleton_class: true, singleton_operand, .. } => {
                let owner = match singleton_operand.map(|op| ast.get(op)) {
                    Some(Node::ConstantRead { name, .. }) if !name.is_empty() => {
                        Some(name.strip_prefix("::").unwrap_or(name).to_string())
                    }
                    Some(Node::SelfExpr { .. }) => eval_blocks
                        .iter()
                        .filter(|(_, b, _)| within(n.span(), *b))
                        .min_by_key(|(_, b, _)| b.1 - b.0)
                        .map(|(p, _, _)| p.clone()),
                    _ => None,
                };
                Some((id, n.span(), owner))
            }
            _ => None,
        })
        .collect();
    // A containment index, not a scan of every `def` per node
    // (rigor-rs#1107).
    let defs = crate::span_index::SpanCover::new(
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::Definition { is_singleton_class: false, .. } => Some(n.span()),
                _ => None,
            })
            .collect(),
    );
    for (_, n) in ast.iter() {
        let span = n.span();
        if matches!(n, Node::Definition { .. }) {
            continue;
        }
        // Exclude nodes inside a `def` body — def interiors are never
        // reached by the reference's singleton walk.
        if defs.strictly_covers(span) {
            continue;
        }
        // Its innermost `class <<` — a deeper one owns the interior.
        let Some((_, sc_span, owner)) = sclasses
            .iter()
            .filter(|(_, s, _)| within(span, *s) && *s != span)
            .min_by_key(|(_, s, _)| s.1 - s.0)
        else {
            continue;
        };
        // An eval block nested inside that `class <<` governs its own
        // interior; a `class <<` inside an eval is still `class <<`
        // territory (`in_singleton_class` outranks `call_singleton`).
        if eval_blocks
            .iter()
            .any(|(_, b, _)| within(span, *b) && within(*b, *sc_span))
        {
            continue;
        }
        let Some(owner) = owner.clone() else {
            continue;
        };
        match n {
            Node::Call { receiver, method, args, .. } => {
                if self_or_none(receiver) {
                    if let Some(names) = singleton_naming(ast, method, args) {
                        out.push((owner, (span.0, Err(names))));
                    }
                }
            }
            Node::Alias { new_name, .. } => {
                out.push((owner, (span.0, Err(literal_name(ast, *new_name).map(|m| vec![m])))));
            }
            _ => {}
        }
    }
    if eval_blocks.is_empty() {
        return out;
    }
    // The eval block a node belongs to is its INNERMOST one — the reference's
    // walk threads a single def-owner prefix, so a call inside
    // `V.instance_eval { W.class_eval { … } }` contests `W`, not `V`.
    let innermost = |span: Span| {
        eval_blocks
            .iter()
            .filter(|(_, b, _)| within(span, *b))
            .min_by_key(|(_, b, _)| b.1 - b.0)
    };
    for (_, n) in ast.iter() {
        let span = n.span();
        let Some((path, _, instance)) = innermost(span) else {
            continue;
        };
        match n {
            Node::Call { receiver, method, args, .. } => {
                let on_bare_singleton_class = receiver.is_some_and(|r| {
                    matches!(ast.get(r), Node::Call { method, receiver: rr, .. }
                        if method == "singleton_class" && self_or_none(rr))
                });
                let names = if self_or_none(receiver) && method == "define_singleton_method" {
                    Some(all_literal_names(ast, &args[..args.len().min(1)]))
                } else if on_bare_singleton_class {
                    singleton_naming(ast, method, args)
                } else {
                    None
                };
                if let Some(names) = names {
                    out.push((path.clone(), (span.0, Err(names))));
                }
            }
            // `alias` binds on the singleton only under an `instance_*` split;
            // under `class_eval` the keyword stays instance-side.
            Node::Alias { new_name, .. } if *instance => {
                out.push((path.clone(), (span.0, Err(literal_name(ast, *new_name).map(|m| vec![m])))));
            }
            _ => {}
        }
    }
    for (_, n) in ast.iter() {
        let Node::Definition { is_singleton_class: false, name, singleton_name, receiver_def_name, def_receiver_path, .. } = n
        else {
            continue;
        };
        let Some(m) = name.as_ref().or(singleton_name.as_ref()).or(receiver_def_name.as_ref()) else {
            continue;
        };
        let span = n.span();
        let Some((path, b, instance)) = innermost(span) else {
            continue;
        };
        // Under an `instance_*` split every `def` binds on the eval owner's
        // singleton (`defs_singleton` is unconditional). Under `class_eval`
        // a `def` binds only when `def_singleton?` says so: `def self.x`, a
        // receiver def naming the eval's owner (`def V.x` — its last
        // segment), or a def inside a `class <<` nested in the block. A
        // bare `def x` or `def W.x` there is an ordinary instance def.
        // Inside a nested `class <<` the def files on the SCLASS's owner —
        // `self` names the eval's receiver, `class << W` names `W`.
        let inner_sclass = sclasses
            .iter()
            .filter(|(_, s, _)| within(*s, *b) && within(span, *s))
            .min_by_key(|(_, s, _)| s.1 - s.0);
        let target = match inner_sclass {
            Some((_, _, owner)) => owner.clone(),
            None => {
                if *instance
                    || singleton_name.is_some()
                    || def_receiver_path
                        .as_ref()
                        .is_some_and(|p| receiver_path_is_owner(p, path))
                {
                    Some(path.clone())
                } else {
                    None
                }
            }
        };
        if let Some(target) = target {
            out.push((target, (span.0, Err(Some(vec![m.clone()])))));
        }
    }
    out
}

/// The `def` children of a `class << <operand>` body. A receiverless `def`
/// and a non-self receiver def file on the resolved singleton owner
/// ([`walk_fold_defs`]'s sclass arm) as `DefKind::Singleton`. A `def self.x`
/// does not: `def_side` returns nil for a SelfNode when
/// `in_singleton_class == true`, so the method is on the singleton's
/// singleton, which no `Const.x` call reaches (rigor-rs #975). The #490
/// reading that `def_singleton?` files that def here is stale against pin
/// v0.4.8. Nested `class <<` bodies re-resolve their operand the same way,
/// except `class << self`: `self` in a `class <<` body is the singleton
/// class itself, so a nested `class << self` opens the singleton's own
/// singleton, which no `Const.x` call reaches (issue #476; the reference
/// walks that body as unnameable).
fn walk_singleton_fold_defs(
    ast: &LoweredAst,
    body: &[NodeId],
    owner: &str,
    out: &mut Vec<HarvestedFoldDef>,
) {
    for &child in body {
        match ast.get(child) {
            Node::Definition {
                is_singleton_class: true,
                singleton_operand,
                body: inner,
                ..
            } => {
                let inner_owner = match singleton_operand.map(|op| ast.get(op)) {
                    Some(Node::ConstantRead { name, .. }) if !name.is_empty() => {
                        Some(name.strip_prefix("::").unwrap_or(name).to_string())
                    }
                    _ => None,
                };
                if let Some(inner_owner) = inner_owner {
                    walk_singleton_fold_defs(ast, inner, &inner_owner, out);
                }
            }
            Node::Definition {
                name,
                receiver_def_name,
                body: def_body,
                has_explicit_return,
                param_shape,
                span,
                ..
            } => {
                let declined = ast.inline_rbs_declined_def(*span);
                // `def self.x` (`singleton_name`) is not filed. `def_side`
                // returns nil for a SelfNode when `in_singleton_class == true`
                // (rigor-rs #975; the #490 reading that every `def` here files
                // on the owner is stale against pin v0.4.8). A receiverless
                // `def x` (`name`) and a non-self receiver
                // (`receiver_def_name`, including `def V.x`) still file on
                // the owner.
                let method = name.as_ref().or(receiver_def_name.as_ref()).cloned();
                if let Some(method) = method {
                    let tail = if declined {
                        FoldTail::Decline
                    } else {
                        def_body
                            .last()
                            .map_or(FoldTail::Decline, |&tail| capture_fold_tail(ast, tail, 0))
                    };
                    out.push(HarvestedFoldDef {
                        owner: owner.to_string(),
                        method,
                        kind: DefKind::Singleton,
                        tail,
                        has_explicit_return: *has_explicit_return,
                        arity: fold_arity(param_shape),
                        params: param_shape.clone(),
                        from_singleton_class: true,
                        inline_rbs_declined: declined,
                    });
                }
            }
            _ => {}
        }
    }
}

/// **Issue #113 — capture one def's tail into an owned [`FoldTail`].**
///
/// The exact structural mirror of the pre-capture `fold_expr`: the same match
/// arms, in the same order, reading the same fields, with the same
/// `block_body.is_empty()` / `args.is_empty()` / `name.is_empty()` guards. Every
/// arm `fold_expr` did not have is this function's `_ => Decline`.
///
/// **Why this is exact and not a subset argument.** `fold_expr`'s decline is
/// decided by SYNTAX alone at every arm — the shape tag, `args.is_empty()`,
/// `block_body.is_empty()`, `name.is_empty()`. Nothing in the declining path
/// consults merged state, the `CoreIndex`, or another file. So the decision is
/// already available at harvest time and a `Decline` here is provably the `None`
/// `fold_expr` would have returned (`docs/notes/20260826-ast-eviction-probe.md`
/// §1.1). What is NOT decidable here — `resolve_instance_owner`, the definers
/// index, the overridable degrade, `folding::fold`'s own table — is exactly what
/// stays behind as an unresolved [`FoldExpr`] node for the merge to apply.
///
/// **`depth` is the cap, and it is now the ONLY place it lives.** `fold_expr`
/// checked `depth > FOLD_DEPTH_CAP` on ENTRY and `fold_key_sites` always entered
/// at 0, so nodes at depth `0..=16` were evaluated and a node at depth 17
/// declined without being looked at. The capture cuts at exactly that boundary
/// and [`SourceIndex::fold_tail`] carries no depth at all — which keeps the two
/// halves from disagreeing, and makes an off-by-one here observable rather than
/// masked by a second check downstream. `probes_s92`'s `fold_depth_cap_*` tests
/// pin the 15/16/17 boundary against the verbatim pre-capture oracle.
fn capture_fold_tail(ast: &LoweredAst, node_id: NodeId, depth: usize) -> FoldTail {
    if depth > FOLD_DEPTH_CAP {
        return FoldTail::Decline;
    }
    let expr = match ast.get(node_id) {
        Node::StringLit { value, broken, .. } => {
            FoldExpr::Scalar(Scalar::string_lit(value, broken.as_deref()))
        }
        Node::IntegerLit { value: Some(value), .. } => FoldExpr::Scalar(Scalar::Int(*value)),
        Node::FloatLit { value, .. } => FoldExpr::Scalar(Scalar::Float(*value)),
        Node::SymbolLit { raw, .. } => FoldExpr::Scalar(Scalar::Sym(raw.clone())),
        Node::NilLit { .. } => FoldExpr::Scalar(Scalar::Nil),
        Node::TrueLit { .. } => FoldExpr::Scalar(Scalar::Bool(true)),
        Node::FalseLit { .. } => FoldExpr::Scalar(Scalar::Bool(false)),
        Node::Call {
            receiver: None,
            method,
            args,
            block_body,
            args_literal_empty_double_splat_tail,
            args_unknown_correspondence,
            ..
        } if block_body.is_empty() => FoldExpr::SelfCall {
            method: method.clone(),
            arg_count: positional_arg_count(
                *args_literal_empty_double_splat_tail,
                *args_unknown_correspondence,
                args.len(),
            ),
        },
        Node::Call { receiver: Some(r), method, args, block_body, .. }
            if block_body.is_empty() =>
        {
            if method == "!" && args.is_empty() {
                FoldExpr::Not { operand: capture_fold_tail(ast, *r, depth + 1) }
            } else {
                // `Const.method` — an OWN-CLASS singleton project call. Reached
                // ONLY here: a bare `ConstantRead` anywhere else falls to
                // `_ => Decline`, exactly as it hit `fold_expr`'s `_ => None`.
                let const_owner = match (args.is_empty(), ast.get(*r)) {
                    (true, Node::ConstantRead { name, .. }) if !name.is_empty() => {
                        Some(name.strip_prefix("::").unwrap_or(name).to_string())
                    }
                    _ => None,
                };
                match const_owner {
                    Some(owner) => FoldExpr::ConstCall { owner, method: method.clone() },
                    None => FoldExpr::CoreCall {
                        recv: capture_fold_tail(ast, *r, depth + 1),
                        method: method.clone(),
                        args: args
                            .iter()
                            .map(|&a| capture_fold_tail(ast, a, depth + 1))
                            .collect(),
                    },
                }
            }
        }
        _ => return FoldTail::Decline,
    };
    FoldTail::Expr(Box::new(expr))
}

/// ADR-0038 — invert the merged def sites into the `(method, kind) -> [qualified
/// owners]` definers index that drives the overridable degrade and implicit-self
/// resolution. Every read of the owner `Vec` is an `.any(…)` (`owner_defines`,
/// `overridden_in_project`), so its order is not semantic — which is just as
/// well: it comes from `HashMap` key iteration and is already unstable between
/// processes on the same input (issue #92 §3.4).
pub(crate) fn invert_definers(defs: &FoldDefs<'_>) -> HashMap<(String, DefKind), Vec<String>> {
    let mut definers: HashMap<(String, DefKind), Vec<String>> = HashMap::new();
    for (owner, method, kind) in defs.keys() {
        let owners = definers.entry((method.clone(), *kind)).or_default();
        if !owners.contains(owner) {
            owners.push(owner.clone());
        }
    }
    definers
}
