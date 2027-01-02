//! The receiver rules: `call.undefined-method` (scalar, union,
//! class-narrowed and collection-shape receivers) and
//! `call.possible-nil-receiver`.

use rigor_index::CoreIndex;
use rigor_infer::Typer;
use rigor_parse::LoweredAst;
use rigor_types::{Interner, Scalar, Type};

use crate::{
    catalog, render_receiver, Diagnostic, Severity, CALL_POSSIBLE_NIL_RECEIVER,
    CALL_UNDEFINED_METHOD,
};
use crate::driver::{refinement_declined, RefineRegion, PRIME_INTEGER_METHODS};

/// The reference `concrete_class_name` answer for a receiver type: `Constant`
/// projects only its eight `CONSTANT_CLASSES` scalars (`Regexp`, `Set`,
/// `Pathname`, `Date` constants are non-enumerable on the reference and stay
/// silent), every other carrier delegates to [`CoreIndex::class_name_of`].
fn witness_class_name_of(
    index: &CoreIndex,
    interner: &Interner,
    ty: rigor_types::TypeId,
) -> Option<&'static str> {
    match interner.get(ty) {
        Type::Constant(scalar) => scalar.constant_class_name(),
        _ => index.class_name_of(interner, ty),
    }
}

// ---------------------------------------------------------------------------
// Rule implementations
// ---------------------------------------------------------------------------

/// The reference's `METACLASS_ARMS` (`analysis/check_rules.rb`), verbatim: a value
/// typed `Class` or `Module` is SOME class or module object, and its singleton
/// methods cannot be read off the metaclass — `def self.included(base)` receives
/// the includer, so `base.class_attribute :main_menu` is a call on whatever
/// included the module.
const METACLASS_ARMS: &[&str] = &["Class", "Module"];

/// Whether `call.undefined-method` must DECLINE on a receiver whose resolved class
/// is `class_name`, because that class's method surface is not enumerable.
///
/// The port of upstream #742 / PR #743 (`23341a87`) — `unenumerable_receiver?`,
/// which is `METACLASS_ARMS ∪ unbounded_receiver_surface?` and runs on BOTH the
/// instance and the singleton side. rigor-rs has no `unbounded_receiver_surface?`
/// analogue at this seam (ADR-26 open classes and synthesized stubs are handled by
/// the conservative `class_has_method` completeness gate), so only the metaclass
/// half needs porting. Measured at pin `ffb456b0`: `Class.frobnicate` and
/// `Module.frobnicate` — SINGLETON reads of the two constants — are silent on the
/// oracle and were rigor-rs false positives (rows x3/x4 of
/// `docs/notes/20260909-repin-v038-rules-families.md`).
pub(crate) fn unenumerable_metaclass_receiver(class_name: &str) -> bool {
    METACLASS_ARMS.contains(&class_name.strip_prefix("::").unwrap_or(class_name))
}

/// Upstream #1456/#1982 `CORE_OVERLAY_OPEN_RECEIVERS` (v0.4.4): the classes a
/// `data/core_overlay/` declaration knows to be partial. `OpenStruct` answers
/// every field through `method_missing`, so no signature enumerates its surface.
/// The reference's `unbounded_receiver_surface?` names it by the BARE class name
/// on both the instance and the singleton side, with no load gate (the core
/// overlay loads into every environment). A subclass (`class Cfg < OpenStruct`)
/// is NOT named and keeps firing. Read by `call.undefined-method`,
/// `call.raise-non-exception` and, for inherited signatures,
/// `call.argument-type-mismatch`.
const CORE_OVERLAY_OPEN_RECEIVERS: &[&str] = &["OpenStruct"];

fn core_overlay_open_receiver(class_name: &str) -> bool {
    CORE_OVERLAY_OPEN_RECEIVERS.contains(&class_name.strip_prefix("::").unwrap_or(class_name))
}

/// The ADR-26 open receivers of `unbounded_receiver_surface?`: the
/// core-overlay ones, and those a loaded plugin or gem overlay names
/// (`open_receiver?`, `GEM_OVERLAY_OPEN_RECEIVERS` behind
/// `gem_overlay_loaded?` — `ActiveSupport::Duration` / `::Concern`), on
/// both sides and whether or not the plugin's file stood down (#170).
pub(crate) fn open_receiver(index: &CoreIndex, class_name: &str) -> bool {
    core_overlay_open_receiver(class_name) || index.plugin_open_receiver(class_name)
}

/// The receiver classes `call.undefined-method` declines on BOTH sides: the
/// generic metaclasses, the open receivers, and Rigor's SYNTHESIZED stubs.
///
/// rigor-rs#1280: a type name project `sig/` only REFERENCES (never declares)
/// gets an empty placeholder entry, which the reference's
/// `unbounded_receiver_surface?` declines on both sides (`synthesized_stub_receiver?`,
/// via `try_synthesized_stub_type`). On a namespaced stub the singleton path
/// otherwise witnesses against the empty qualified entry and fires a false
/// `call.undefined-method` (`Google::Protobuf::Any.pack`,
/// `Arel::Nodes.build_quoted`) where the oracle is silent. A declared
/// namespaced class beside it keeps witnessing (`Ns::Missing.zork` in the
/// control), so the gate is the stub set, not the `::` spelling.
fn unenumerable_receiver_class(index: &CoreIndex, class_name: &str) -> bool {
    unenumerable_metaclass_receiver(class_name)
        || open_receiver(index, class_name)
        || index.is_synthesized_stub(class_name.strip_prefix("::").unwrap_or(class_name))
}

/// Whether `call.undefined-method` must DECLINE on an INSTANCE-side receiver whose
/// resolved class is `class_name`.
///
/// The port of upstream #739 / PR #741 (`3636649f`) joined with the metaclass half
/// above. A value typed as a mixin MODULE is an instance of whatever class includes
/// the module, and that class contributes an arbitrary surface: in RBS a parameter
/// typed `Taggable` means "something whose class includes Taggable", not "something
/// whose methods are Taggable's". Nothing there can prove a method absent, so the
/// reference stopped retrying the lookup against `Object` and declines outright
/// (`module_mixin_receiver?` in `last_resort_surface_answers?`).
///
/// SCOPE, three ways, each measured rather than argued:
///
/// * INSTANCE side only for the module half. The reference's `module_mixin_receiver?`
///   tests `receiver_type.is_a?(Type::Nominal)`, so a SINGLETON module receiver keeps
///   firing — `Comparable.typo`, `Digest::Instance.typo` (rows c4/c5) — because a
///   namespace module's `module_function` / `def self.` surface is real and
///   enumerable. Declining every `Singleton` receiver would silence those and `String
///   .typo` (c11); that is the control an over-broad fix fails.
/// * `call.undefined-method` only. Upstream moved nothing else: `unenumerable_receiver?`
///   is called from the undefined-method diagnostic alone, and the arity rule reads the
///   narrower `unbounded_receiver_surface?`. Probed at the pin: `v.hexdigest(1, 2, 3)`
///   behind a `Digest::Instance` guard still reports `call.wrong-arity` on the oracle
///   (row x1) — rigor-rs is silent there for an unrelated, pre-existing reason.
/// * The QUALIFIED name, not the short key. `is_qualified_module` asks the isolated
///   registry exactly as the reference's `rbs_module?` asks `env.class_decls`; the
///   short-key map answers `false` for `Digest::Instance` and would leak a nested
///   module's moduleness onto an unrelated project class of the same leaf name.
///
/// The one shape upstream keys on SYNTAX rather than type — `mixin_self_class_receiver?`,
/// i.e. `v.class.typo` where `v` is mixin-typed — needs no port: rigor-rs is already
/// silent there on both engines (row c6), because `.class` on a Dynamic receiver
/// yields no witnessable carrier.
///
/// rigor-rs#288 / #1280: the synthesized-stub half now lives in
/// [`unenumerable_receiver_class`], because the reference declines stubs on
/// both sides (`unbounded_receiver_surface?` is asked by
/// `unenumerable_receiver?` for instance and singleton receivers alike).
/// Instance-only additions stay here: an RBS module's instance surface is its
/// includers' arbitrary surface.
fn unenumerable_instance_receiver(index: &CoreIndex, class_name: &str) -> bool {
    unenumerable_receiver_class(index, class_name) || index.is_qualified_module(class_name)
}

/// Upstream v0.4.8 (#2991/#3006, `last_resort_surface_answers?`'s
/// `unknown_mixin_includer?` arm): a class on the receiver's instance chain whose
/// include side names a module the walk cannot name — `include(*MODS)`,
/// `include m`, `include M, h`, a computed `send` that may be a mixin, a hook's
/// `base.include M` — is open: the unnamed module may define any name, so the
/// scalar rule declines exactly as it does on a module-typed receiver. Order-only
/// taints (`include M; prepend M`, `extend(*EMODS)`, a receiverless `send` in a
/// `def`, the `Module.new` argument #2975 keeps) still fire, as the oracle
/// measures.
///
/// Read ONLY on the scalar path — the reference's `union_arm_blocks_undefined_fire?`
/// and `arm_surface_may_answer?` do not ask it, so a `"a" | Foo` union over a
/// `?`-open `Foo` still fires on both engines.
fn unnamed_mixin_includer(source: &rigor_infer::SourceIndex, class_name: &str) -> bool {
    source.unnamed_mixin_on_chain(class_name)
}

/// Upstream v0.4.5 (#2086 / issue #1722, `subclass_instance_may_answer?`'s
/// `exact_literal_receiver?`): a value the engine built from a literal is
/// exactly its class — a literal type, a tuple or a hash shape, or a union
/// of them.
fn exact_literal_receiver(interner: &Interner, ty: rigor_types::TypeId) -> bool {
    let exact = |t: rigor_types::TypeId| {
        matches!(interner.get(t), Type::Constant(_) | Type::Tuple(_) | Type::HashShape(_, _))
    };
    match interner.get(ty) {
        Type::Union(members) => members.iter().all(|m| exact(*m)),
        _ => exact(ty),
    }
}

/// Upstream #1699 (`single_class_literal_union`, `check_rules.rb`): a union
/// of one class's literals, alone or beside that class's plain nominal
/// (`0 | Integer`, `"a" | "b"`, `1 | 2`), holds nothing but instances of
/// that class, so it answers a method-existence question exactly as the
/// class does. The union rule declines it through its distinct-class guard
/// (which exists for SHAPE joins) and the scalar rule declines it for
/// having no single concrete class, so neither judges it — this collapses
/// it to `Nominal[class]` for the check; the caller keeps the original for
/// the message. Literal-and-plain-nominal arms only: a generic, shape or
/// refinement arm keeps the union declined, and so does a union spanning
/// two classes.
fn single_class_literal_union(
    interner: &mut Interner,
    index: &CoreIndex,
    typer: &Typer,
    ty: rigor_types::TypeId,
) -> rigor_types::TypeId {
    let Type::Union(members) = interner.get(ty) else {
        return ty;
    };
    let members = members.clone();
    if !members
        .iter()
        .any(|&m| matches!(interner.get(m), Type::Constant(_)))
    {
        return ty;
    }
    if !members.iter().all(|&m| match interner.get(m) {
        Type::Constant(_) => true,
        Type::Nominal { args, .. } => args.is_empty(),
        _ => false,
    }) {
        return ty;
    }
    let mut class_names: Vec<&str> = Vec::with_capacity(members.len());
    for m in &members {
        match witness_class_name_of(index, interner, *m)
            .or_else(|| typer.source().class_name_for_id_of(interner, *m))
        {
            Some(name) => class_names.push(name),
            None => return ty,
        }
    }
    class_names.sort_unstable();
    class_names.dedup();
    let [class_name] = class_names[..] else {
        return ty;
    };
    if class_name == "NilClass" {
        return ty;
    }
    match index.class_id(class_name) {
        Some(class) => interner.intern(Type::Nominal { class, args: vec![] }),
        // A registry-only name cannot mint a core `Nominal` — keep the union.
        None => ty,
    }
}

/// `LITERAL_RECEIVER_NODES`: a receiver WRITTEN as a String / xstring /
/// Array / Hash / Regexp literal. A parenthesised one is a `ParenthesesNode`
/// on the reference, so an unwrapped receiver is not a literal here.
fn literal_receiver_node(ast: &LoweredAst, receiver: rigor_parse::NodeId) -> bool {
    !ast.paren_unwrapped(receiver)
        && matches!(
            ast.get(receiver),
            rigor_parse::Node::StringLit { .. }
                | rigor_parse::Node::InterpolatedString { .. }
                | rigor_parse::Node::ArrayLit { .. }
                | rigor_parse::Node::HashLit { .. }
        )
}

/// Upstream v0.4.5 (#2086 / issue #1722) — the program may answer an
/// instance call the RBS lookup found absent on `class_name`: a
/// `method_missing` or project mixin on an RBS ancestor
/// (`rbs_ancestor_may_answer?`), or, for a receiver typed by its class's
/// name rather than built from a literal (`exact` false), a project subclass
/// that defines the method (`subclass_instance_may_answer?`). Asked last,
/// once every other gate has come back "absent".
fn core_instance_may_answer(
    source: &rigor_infer::SourceIndex,
    index: &CoreIndex,
    class_name: &str,
    method: &str,
    exact: bool,
) -> bool {
    source.core_ancestor_may_answer(index, class_name, method)
        || (!exact && source.project_subclass_may_define(class_name, method))
}

/// ADR-17 `pre_eval:` — whether a patch the project's `pre_eval:` files
/// declare may answer `method` on a receiver of `class_name` (`singleton`:
/// the class object): the reference's `source_declared_method?` patch half
/// (before the RBS gates) together with `last_resort_surface_answers?`'s
/// `project_patched_through_ancestors?`. A private patch, or a protected one
/// called from the top level, answers nothing on an explicit receiver
/// (`patch_callable?`), so the undefined-method row stands there as it does on
/// the reference. A `self` receiver is not explicit.
#[allow(clippy::too_many_arguments)]
fn pre_eval_answers(
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    message_span: (usize, usize),
    typer: &Typer,
    index: &CoreIndex,
    class_name: &str,
    method: &str,
    singleton: bool,
) -> bool {
    let source = typer.source();
    if !source.pre_eval_defines_name(method) {
        return false;
    }
    let call = rigor_infer::patch_call_for(ast, Some(receiver), message_span);
    source.pre_eval_may_answer(index, class_name, method, singleton, call)
}

/// The instance-side `call.undefined-method` message — the reference's
/// `build_undefined_method_diagnostic` with the class name it judged by.
/// ADR-17: when the project itself defines `class_name#method` in its file
/// set (`Scope#user_def_site_for`, instance side only), the message names
/// that site and points at `pre_eval:`, and the site rides the
/// diagnostic's `project_definition_site` field (rigor-rs#185).
fn undefined_method_message(
    source: &rigor_infer::SourceIndex,
    class_name: &str,
    method: &str,
    receiver_render: &str,
) -> (String, Option<String>) {
    let mut message = format!("undefined method `{method}' for {receiver_render}");
    let site = source.project_def_site(class_name, method).map(str::to_string);
    if let Some(site) = &site {
        message.push_str(&format!(
            "; the project defines `{class_name}#{method}' at {site} \u{2014} Rigor does not apply \
             project monkey-patches cross-file; list that file in `.rigor.yml`'s `pre_eval:` (ADR-17)"
        ));
    }
    (message, site)
}

/// Apply `call.undefined-method` to a single call with a receiver.
///
/// Zero-false-positive gate (ADR-0023): emit *only* when the receiver's concrete
/// class is **RBS-known in the core surface** AND that class is known to lack the
/// method. If the receiver is `Dynamic`/unknown, or its class is a project-defined
/// (in-source) or non-core `.new` instance, emit nothing — never guess.
///
/// ## Why in-source / non-core `.new` instances are NOT witnessed
///
/// The reference gates this rule on `rbs_class_known?(class_name)`
/// (`check_rules.rb:556`): a project-defined class — or a non-core class reached
/// only through `X.new` — is treated **leniently**. A method MISS on such a
/// receiver stays `Dynamic[top]` and silent, because Ruby routinely defines
/// methods dynamically (ADR-0023 tier-4: "on a miss, the call stays Dynamic").
/// Empirically the reference is silent on `Point.new.typo`, `MyError.new.typo`,
/// `Pathname.new.typo`, `Set.new.typo`, and `Struct.new(...).new`, while it DOES
/// witness on literals, RBS-method returns, and core `X.new` (`Array.new.typo`).
///
/// The in-source/registry surface ([`rigor_infer::SourceIndex`]) still types such
/// instances — for chained RETURN inference and `X.new` identity — but it is
/// never a *witnessing* surface for this rule. Honouring that boundary is the
/// keystone that keeps real project code (incl. Rails models) false-positive-free.
/// Issue #1522 (upstream #3597) — the `call.undefined-method` answer for a
/// call the source does not write: `UndefinedMethod.reports_call?` asked of
/// the synthetic `<argument>.<method>` call (`RequiredCall`: no arguments,
/// not `&.`, location = the receiver's). `call.argument-type-mismatch` asks
/// it whether an argument's class lacks a method an interface parameter
/// requires, so the interface rule reports only where this rule would.
///
/// Reuses [`check_call`]'s full exemption ladder and the driver's post-pass
/// declines (`refinement_declined`, `require "prime"`, the project's
/// Object-mixin). The reference's `plugin_member_possible?` asks whether a
/// plugin `dynamic_return` rule body or a synthetic-method check may answer
/// the method on this receiver; the port has no rule body for a synthetic
/// call node and no such check dispatch, so `plugin_member_possible?` is
/// treated as false.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reports_call(
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    method: &str,
    env: &rigor_infer::TypeEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    regions: &[(usize, usize, RefineRegion)],
) -> bool {
    // `finding_for` yields for a receiver with no single concrete class (a
    // union), and `reports_call?`'s block answers false there. A union of one
    // class's literals still collapses to that class, as in `check_call`.
    let recv_ty = typer.type_of(ast, receiver, env, interner);
    let collapsed = single_class_literal_union(interner, index, typer, recv_ty);
    if matches!(interner.get(collapsed), Type::Union(_)) {
        return false;
    }
    // `lexical_sites.singleton_local_def?`: `def o.m`, `o.extend(M)` etc. on
    // the argument's local; the driver asks this before `check_call`.
    let span = ast.get(receiver).span();
    if let rigor_parse::Node::LocalVariableRead { name, .. } = ast.get(receiver) {
        if ast.ancestry_facts().singleton_locals.holds(name, method, span.0) {
            return false;
        }
    }
    let Some(diag) = check_call(
        ast, receiver, method, span, false, env, typer, interner, index,
    ) else {
        return false;
    };
    let source = typer.source();
    if refinement_declined(index, source, regions, &diag) {
        return false;
    }
    if source.requires_vendored_feature("prime")
        && diag
            .method_name
            .as_deref()
            .is_some_and(|m| PRIME_INTEGER_METHODS.contains(&m))
    {
        return false;
    }
    if source.object_mixin_may_define(index, method, true) {
        return false;
    }
    // `plugin_member_possible?` is treated as false (see rustdoc above).
    true
}

// too_many_arguments: a rule-check fn threading the full typing context (ast, receiver,
// span, env, typer, interner, index); bundling into a struct would obscure the call sites.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_call(
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    method: &str,
    message_span: (usize, usize),
    safe_nav: bool,
    env: &rigor_infer::TypeEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
) -> Option<Diagnostic> {
    let recv_ty = typer.type_of(ast, receiver, env, interner);
    let recv_ty = if recv_ty == interner.untyped() {
        typer.published_constant_receiver(ast, receiver, interner).unwrap_or(recv_ty)
    } else {
        recv_ty
    };

    // Issue #1699 (`single_class_literal_union`): a union of one class's
    // literals — alone or beside that class's plain nominal — is judged as
    // its one class; the message still names the union (`for 1 | 4`,
    // `for <literal> | Integer` on the widened op-write union, rigor-rs#694).
    let rendered_ty = recv_ty;
    let recv_ty = single_class_literal_union(interner, index, typer, recv_ty);

    // Singleton (class-object) receiver: a bare constant `C` typed to
    // `Type::Singleton(class)` (see the typer's `ConstantRead` arm + its zero-FP
    // gate). Witness a CLASS-method typo (`Time.current`) against the RBS
    // class-method surface. This branch MUST come first: `class_name_of` returns
    // `None` for a Singleton carrier, so the instance path below would skip it.
    if let Type::Singleton(class) = interner.get(recv_ty) {
        let class = *class;
        // rigor-rs#1353: `meta_class` mints core classes that the analyzed
        // source never names (`nil.class`, `true.class`, `(1..2).class`) with
        // a core-range id, so resolve through the core index as well as the
        // source registry (the same two-step as `render_receiver`).
        let Some(name) = typer
            .source()
            .class_name_for_id(class)
            .or_else(|| index.class_name_for_id(class))
        else {
            return None; // not round-trippable ⇒ silent (never guess).
        };
        // Upstream #742 — `Class.typo` / `Module.typo`. The reference's
        // `unenumerable_receiver?` runs before the surface lookup on BOTH sides,
        // so the two generic metaclasses decline here as well. The MODULE half of
        // the retraction deliberately does NOT reach this branch: a named module's
        // singleton surface is real and enumerable, and `Comparable.typo` /
        // `Digest::Instance.typo` keep firing (rows c4/c5).
        if unenumerable_receiver_class(index, name) {
            return None;
        }
        // Upstream v0.4.6 (#2264) — `unbounded_receiver_surface?`'s
        // `ruby_library_reopen?` arm, on both sides.
        if typer.source().ruby_library_reopen(index, name) {
            return None;
        }
        // `class_has_singleton_method` is conservative: `false` only when the
        // class-method surface is fully known and lacks the method (handles
        // `extend`ed modules; incomplete/unknown ⇒ `true` ⇒ silent).
        if index.class_has_singleton_method(name, method) {
            return None;
        }
        // Upstream v0.4.5 (#2086) — `singleton_hook?`.
        if typer.source().core_singleton_hook(index, name) {
            return None;
        }
        // Upstream #2792 — an RBS-declared `method_missing` on the singleton
        // side (a project `sig/` `def self.method_missing`) answers any name.
        if index.singleton_missing_hook_declared(name) {
            return None;
        }
        // Upstream v0.4.6 (#2269 / #2094) — `singleton_mixin_may_answer?`.
        if typer.source().core_singleton_mixin_may_answer(index, name, method) {
            return None;
        }
        // rigor-rs#666 — `source_declared_method?` /
        // `ancestry_declares_method?` for the singleton kind: a project `def`
        // on the class (`def self.x`, `def C.x`, `class << …`), an `extend`ed
        // module's instance def, or the written superclass chain may answer
        // it. Needed once a project reopening no longer shadows the RBS
        // singleton mint (`class Integer` still resolves `::Integer`).
        if typer.source().singleton_def_may_be_declared(name, method) {
            return None;
        }
        // Upstream v0.5.1 (#3732, `ClassMixed.open?`): a listed module the
        // project mixed in off a receiver no table names may answer `method`.
        if typer.source().class_mixed_singleton_open(index, name, method) {
            return None;
        }
        // Reference #735 `project_sidecar_owns_method?` for a named
        // `module_function :m` copy: the reference files that copy only in
        // `discovered_singleton_def_nodes`, so only a project `sig/`-declared
        // class's sidecar owns it (a core reopen keeps firing).
        if (index.is_project_sig_class(name) || index.is_qualified_project_sig_class(name))
            && typer
                .source()
                .project_declares_module_function_singleton(name, method)
        {
            return None;
        }
        // rigor-rs#813 — `open_names_through_ancestors?` for the singleton
        // kind: a sideless Forwardable open delegation or a computed
        // singleton definer anywhere on the class object's project chain
        // means no singleton name is provably absent.
        if typer.source().singleton_open_names_through_ancestors(name) {
            return None;
        }
        // rigor-rs#666 — `unknown_mixin_includer?`'s singleton half: an
        // `include`/`prepend` on the reopened class naming a module no side
        // declares opens the class object's surface too.
        if typer.source().singleton_unknown_mixin(index, name) {
            return None;
        }
        // ADR-17 — a `pre_eval:` patch on the class object's walk.
        if pre_eval_answers(ast, receiver, message_span, typer, index, name, method, true) {
            return None;
        }
        // upstream #2438 — `open_project_singleton?`: a member-less project
        // `sig/` declaration + an OPEN source (no class body, a hook on
        // either side, an `extend`, an external superclass, a member-less
        // sig superclass or a truncated chain) ⇒ the singleton surface is
        // unenumerable ⇒ decline the witness. The reference still fires on
        // a CLOSED source (`sig class Foo::Bar` + `class Foo::Bar; end`
        // reports `Foo::Bar.bogus`); in the port a project `class`/`module`
        // decl shadows `singleton_for_name` upstream of this arm, so that
        // witness is unreachable today — the `open_source_class` port stays
        // faithful for when the mint gap closes.
        if index.memberless_project_class(name) && typer.source().open_source_class(name, index) {
            return None;
        }
        let receiver_render = format!("singleton({name})");
        let message = format!("undefined method `{method}' for {receiver_render}");
        let severity = catalog(CALL_UNDEFINED_METHOD)
            .map(|e| e.default_severity)
            .unwrap_or(Severity::Error);
        return Some(Diagnostic {
            rule_id: CALL_UNDEFINED_METHOD,
            start_offset: message_span.0,
            end_offset: message_span.1,
            message,
            severity,
            source_family: "builtin",
            receiver_type: Some(receiver_render.clone()),
receiver_classes: Some(vec![receiver_render]),
            method_name: Some(method.to_string()),
            project_definition_site: None,
        });
    }

    // RBS-known class instance carried by a source-registry `Nominal` that
    // `class_name_of` (core-id only) will not resolve — recover the name from
    // the source registry and witness when the loaded RBS models the class
    // (`knows_class`): a project-`sig/` class (ADR-0033, `Widget.new` — project
    // sig is authoritative) AND a stdlib/core instance minted by a
    // declaration-driven path (a singleton RBS return — `Date.today`,
    // `Time.now` — or a C5 `Range` constant), which the reference witnesses
    // identically (probed: `Date.today.end_of_month`, `R.frobnicate` for a
    // Range constant both fire there). An in-source-only class (not in any
    // loaded RBS) stays lenient, and the stdlib `.new` leniency
    // (`Pathname.new("x").nope`) now lives in `type_dot_new`, which declines
    // the mint for a bundled non-core class, so no such Nominal reaches this
    // gate. `class_has_method` keeps its conservative completeness gate (an
    // incomplete ancestor chain ⇒ `true` ⇒ silent).
    // Gated on `knows_toplevel_class` (∪ project-sig), NOT `knows_class`: a
    // name the index knows only via a namespaced short-key registration
    // (`Instance` = some RBS `…::Instance`; the defect-2 set) can equally be a
    // PROJECT model's bare name (`Clusters::Instance` — gitlab), which the
    // reference resolves lexically to the project class and stays silent on;
    // witnessing it against the unrelated stdlib surface is an FP (caught by
    // fp_audit on gitlab app/models the first time this gate was
    // `knows_class`-wide).
    // The receiver's concrete class for the scalar verdict. A union of
    // scalar CONSTANTS sharing one class collapses to that class — the
    // reference fires `for 0 | 1` where `check_union_call`'s "fewer than two
    // distinct arm classes" decline already defers the answer here. A
    // mixed-class union, or one holding a non-Constant arm (Tuple/HashShape
    // are reference-SILENT this way — `[1] | [2]` / `{a: 1} | {b: 2}`),
    // resolves to `None` and keeps the memberwise union verdict.
    let resolved_class = witness_class_name_of(index, interner, recv_ty).or_else(|| {
        let Type::Union(ms) = interner.get(recv_ty) else { return None };
        let mut name: Option<&'static str> = None;
        for &m in ms.iter() {
            if !matches!(interner.get(m), Type::Constant(_)) {
                return None;
            }
            let n = witness_class_name_of(index, interner, m)?;
            match name {
                Some(prev) if prev != n => return None,
                _ => name = Some(n),
            }
        }
        name
    });
    if resolved_class.is_none() {
        // UNION receiver — the reference's `union_undefined_method_diagnostic`
        // (`check_rules.rb:1921`), reached exactly where the scalar path finds
        // no single concrete class (`class_name.nil?`). Fire only when EVERY
        // arm is a fully-known, bounded, non-nil instance class that lacks the
        // method — `x = [1, 2].tap { break "s"; break 1 }; x.push 3` witnesses
        // `"s" | 1` (rigor-rs#140). Any nil-bearing, safe-navigated,
        // Dynamic/unknown, singleton, metaclass, or module-mixin arm — or a
        // union whose arms collapse to ONE class — declines to silence, the
        // zero-FP direction the same reference encodes (`any?` permissive on
        // uncertainty). A single-class union (`"a" | "b"` — both String) is a
        // join artifact the scalar rule already owns.
        if let Type::Union(_) = interner.get(recv_ty) {
            return check_union_call(recv_ty, method, message_span, safe_nav, typer, interner, index);
        }
        if let Some(name) = typer.source().class_name_for_id_of(interner, recv_ty) {
            // `knows_toplevel_class` ALONE (ADR-0042 gate probe s5): a
            // TOPLEVEL project-sig class (`Widget`) is in the toplevel set via
            // its authoritative registration, so the former
            // `|| is_project_sig_class` arm only ever ADDED nested-only sig
            // classes (`module Outer; class Inner` reached by a bare `Inner`
            // read) — a short-key artifact door the reference does not have:
            // it witnesses `Outer::Inner` through the QUALIFIED path only and
            // keeps bare `Inner` (which resolves to nothing at runtime)
            // silent. Probed: rigor-rs fired `spni' for Inner` where the
            // reference is silent — an oracle FP shape, now closed.
            // ADR-0042 Slice 3: check the ISOLATED qualified surface, not the
            // short-key merge. A toplevel project-sig `Status` colliding with a
            // NESTED stdlib `Process::Status` no longer silently inherits
            // `exited?` from the stdlib class (fixture 70 — residual defect-2
            // unsoundness). For a non-colliding class or a toplevel-vs-toplevel
            // collision, this is identical to `class_has_method`.
            // ADR-0042 Slice 4: fire for a TOPLEVEL known class (unchanged) OR
            // a NESTED project-sig class (`Outer::Inner`) — the reference
            // witnesses the latter through the qualified path, which
            // `knows_toplevel_class` refuses for the defect-2 reason. Both use
            // the ISOLATED qualified surface.
            // MultiWrite substrate Slice 2: fire for a NESTED name the loaded
            // RBS models under its QUALIFIED key (`Process::Status`, reached
            // through `Process.wait2`'s tuple return). `knows_toplevel_class`
            // refuses every namespaced name for the defect-2 reason (a SHORT key
            // like `Status` may be a project class), but the qualified key is an
            // isolated entry that no project name can collide with — the same
            // argument the typer's `ConstantRead` arm already makes for
            // `ERB::Util`, and the same surface `qualified_class_has_method`
            // checks. Adds nothing for a bare name: a top-level class is already
            // in `knows_toplevel_class`, and a nested-only class's SHORT key has
            // no qualified entry.
            //
            // The DECLARATION-ONLY restriction was measured, not theorised —
            // but on a premise that has since EXPIRED. In 2026-07 rigor-rs's
            // surface for a namespaced GEM class was weaker than the oracle's
            // (the reference's `data/vendored_gem_sigs/`, then unvendored) and
            // `Gem::Version.new("1.0").segments` fired here while the oracle
            // stayed silent. `800b3a1` vendored those sigs on 2026-07-31; the
            // port's surface for those classes is now COMPLETE and that FP
            // cannot re-open (measured 2026-09-09, 651 names per class). The
            // restriction then waited on rigor-rs#123's 26 ancestor-closure
            // holes, which PR #126 closed. rigor-rs#288 lifted it for a
            // `::`-qualified name: a source-read `Digest::SHA256.new` now
            // witnesses as the oracle does. A bare (toplevel) name still
            // needs the declaration-only provenance on this arm — the qualified
            // map also holds toplevel names, and a project `Foo::Logger`
            // registered under its short key `Logger` must not reach stdlib
            // `Logger`'s surface past the `constant_shadowed` gate the
            // `bundled_toplevel` arm applies. Whether a qualified path names
            // the bundled class at all (`module Foo; module Digest; class
            // SHA256`, an `include Lib` with `Lib::Digest`) is decided where
            // the receiver is typed (`toplevel_answer_preempted`,
            // rigor-rs#817), so a preempted read never mints the bundled
            // class.
            // A project class carries only its SHORT key here, so a bundled RBS
            // class of the same bare name is a DIFFERENT class and its method
            // table is the wrong surface to witness against — WHEREVER Ruby's
            // lexical lookup would reach the project one. The reference resolves
            // the constant lexically and stays silent there
            // (`RSpec::Core::DidYouMean#call` vs stdlib's `module DidYouMean`).
            // The gate is the SAME lexical predicate the C1 constant-shadow gate
            // uses, not a global "the project defines this name somewhere": a
            // gitlab-foss `Gitlab::Database::Partitioning::Time` must not silence
            // `Time.parse(x).in_time_zone` over in `Gitlab::GithubImport`, where
            // the project `Time` is not visible and the oracle does fire.
            // The shadow test applies ONLY to the bundled-RBS arm. A project
            // SIG class is authoritative for its own name (fixture 70), and the
            // declaration-only arm is already isolated by its qualified key.
            // Upstream #739/#742 — an INSTANCE receiver whose class is an RBS
            // module (its includer contributes an arbitrary surface) or the
            // generic `Class`/`Module`. Placed before the resolution gates for the
            // same reason the reference puts `unenumerable_receiver?` at the top of
            // the diagnostic: the question is about the receiver, not about which
            // surface happens to model it.
            if unenumerable_instance_receiver(index, name)
                || typer.source().ruby_library_reopen(index, name)
                || unnamed_mixin_includer(typer.source(), name)
            {
                return None;
            }
            let use_prefix = typer.enclosing_prefix(message_span);
            let bundled_toplevel = index.knows_toplevel_class(name)
                && !typer.source().constant_shadowed(name, use_prefix);
            if (bundled_toplevel
                || index.is_qualified_project_sig_class(name)
                || (index.knows_qualified_class(name)
                    && (name.contains("::") || typer.source().is_declaration_only_class(name))))
                && !index.qualified_class_has_method(name, method)
                // The reference's `source_declared_method?` runs before the
                // RBS surface here too: a method the project's source declares
                // on the class — a `def` in any file, an `attr_*` member,
                // `define_method` or alias (upstream #2120 extended the macro
                // spellings) — answers. Read over every file (`None`): the
                // reference is silent on a sibling file's `def` as well.
                && !typer.source().project_declares_method(None, name, method)
                && !typer
                    .source()
                    .project_declares_method_through_ancestors(None, name, method)
                // rigor-rs#288: a same-file project `def` on one of the
                // class's RBS ancestors (`module Kernel; def m`).
                && !typer
                    .source()
                    .rbs_ancestor_declares_method(index, typer.file_key(), name, method)
                && !core_instance_may_answer(
                    typer.source(),
                    index,
                    name,
                    method,
                    exact_literal_receiver(interner, recv_ty) || literal_receiver_node(ast, receiver),
                )
                // ADR-17 — a `pre_eval:` patch on the receiver's walk.
                && !pre_eval_answers(ast, receiver, message_span, typer, index, name, method, false)
            {
                let receiver_render = render_receiver(interner, index, typer.source(), recv_ty);
                let (message, project_definition_site) =
                    undefined_method_message(typer.source(), name, method, &receiver_render);
                let severity = catalog(CALL_UNDEFINED_METHOD)
                    .map(|e| e.default_severity)
                    .unwrap_or(Severity::Error);
                return Some(Diagnostic {
                    rule_id: CALL_UNDEFINED_METHOD,
                    start_offset: message_span.0,
                    end_offset: message_span.1,
                    message,
                    severity,
                    source_family: "builtin",
                    receiver_type: Some(receiver_render),
receiver_classes: Some(vec![name.to_string()]),
                    method_name: Some(method.to_string()),
                    project_definition_site,
                });
            }
        }
    }

    // Witness ONLY over a class the core (RBS/CORE_CLASSES) surface models and
    // round-trips by id. A receiver that resolves only through the in-source /
    // registry surface (a project class, or a non-core `X.new` like Pathname)
    // returns `None` here ⇒ silent (reference leniency, see the rustdoc above).
    let class_name = resolved_class?;
    // Upstream #739/#742 — the core-id twin of the decline above. `class_name_of`
    // answers only with a `CORE_CLASSES` name; that array now includes the generic
    // metaclass `Class` (rigor-rs#1342), so the metaclass half is live rather than
    // defence in depth, and this keeps the two instance paths answering the same
    // question the same way as the array widens.
    if unenumerable_instance_receiver(index, class_name)
        || unnamed_mixin_includer(typer.source(), class_name)
    {
        return None;
    }
    if !index.knows_class(class_name) {
        return None;
    }
    if index.class_has_method(class_name, method) {
        return None;
    }
    // The project's OWN declaration of the method on this class wins over the RBS
    // surface, exactly as the reference's `source_declared_method?` gate does
    // (checked before it reaches `Reflection.rbs_class_known?`). A reopened core
    // class contributes methods RBS cannot know about — rake's `class String`
    // adds `#ext` and `#pathmap_explode` — and witnessing their absence against
    // RBS alone is a false positive.
    if typer.source().project_declares_method(typer.file_key(), class_name, method) {
        return None;
    }
    // `last_resort_surface_answers?`'s `ancestry_declares_method?` — the same
    // question asked through the project's OWN ancestry (`class String;
    // include M` makes `String#m` exist for Rigor without touching RBS).
    // Asked last, exactly like the reference: this is the one probe that
    // walks the class graph.
    if typer
        .source()
        .project_declares_method_through_ancestors(typer.file_key(), class_name, method)
    {
        return None;
    }
    // rigor-rs#288: the same question asked of the class's RBS ancestors —
    // a same-file `module Comparable; def m` reaches `String#m` on the
    // reference (its `ResolutionChain` holds RBS ancestors as entries).
    if typer
        .source()
        .rbs_ancestor_declares_method(index, typer.file_key(), class_name, method)
    {
        return None;
    }
    if core_instance_may_answer(
        typer.source(),
        index,
        class_name,
        method,
        exact_literal_receiver(interner, rendered_ty) || literal_receiver_node(ast, receiver),
    ) {
        return None;
    }
    // ADR-17 — a `pre_eval:` patch on the receiver's walk.
    if pre_eval_answers(ast, receiver, message_span, typer, index, class_name, method, false) {
        return None;
    }

    // We have witnessed absence over a core/RBS class. Render the receiver in the
    // reference's spelling (value-pinned for a Constant/Tuple, else the class
    // name) via the shared display layer. `rendered_ty` names a single-class
    // literal union it collapsed for the check (`for 1 | 4`).
    let receiver_render = render_receiver(interner, index, typer.source(), rendered_ty);
    let (message, project_definition_site) =
        undefined_method_message(typer.source(), class_name, method, &receiver_render);

    let severity = catalog(CALL_UNDEFINED_METHOD)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);

    // `receiver_type` in the structured field matches the reference's rendering:
    // for a Constant receiver it is the rendered value (e.g. `"\"Hello\""` for
    // a String literal, `"nil"` for nil), not the bare class name. This matches
    // the reference's JSON output which sets `receiver_type` to `"\"Hello\""`.
    Some(Diagnostic {
        rule_id: CALL_UNDEFINED_METHOD,
        start_offset: message_span.0,
        end_offset: message_span.1,
        message,
        severity,
        source_family: "builtin",
        receiver_type: Some(receiver_render),
receiver_classes: Some(vec![class_name.to_string()]),
        method_name: Some(method.to_string()),
        project_definition_site,
    })
}

/// `call.undefined-method` over a UNION receiver — the port of the reference's
/// `union_undefined_method_diagnostic` (`check_rules.rb:1921`), reached where
/// the scalar path finds no single concrete class. It fires only when EVERY
/// arm is a fully-known, bounded, non-nil, instance-side class that lacks the
/// method (`"s" | 1` calling `push`), mirroring the reference's gate order:
///
/// - `safe_navigation?` declines outright;
/// - any nil arm (`Constant[nil]` / `NilClass`) keeps `T | nil` silent — the
///   deliberate N3 decision (ADR-62);
/// - any UNANSWERABLE arm — neither `class_name_of` nor the source-registry
///   `class_name_for_id_of` resolving a name (Dynamic / Top / Bot /
///   Singleton — the reference's explicit singleton bail), a metaclass
///   (`Class` / `Module`), an RBS module mixin, or a registry name that fails
///   the scalar path's witness gates — declines, since no sound "absent on
///   every arm" verdict exists there;
/// - a class the bundled surface does not model (`!knows_class`) is likewise
///   unanswerable — the reference's permissive `return true` from
///   `method_present_anywhere?`;
/// - the method PRESENT on any arm (project `def` — `source_declared_method?`
///   — or the conservative `class_has_method` surface) declines;
/// - fewer than two DISTINCT arm classes (`"a" | "b"`, one `String`) is a
///   join artifact — the scalar rule's job, never this one's.
fn check_union_call(
    recv_ty: rigor_types::TypeId,
    method: &str,
    message_span: (usize, usize),
    safe_nav: bool,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
) -> Option<Diagnostic> {
    let Type::Union(members) = interner.get(recv_ty) else {
        return None;
    };
    let members = members.clone();
    if safe_nav {
        return None;
    }
    let mut arm_classes: Vec<String> = Vec::new();
    for member in members {
        let is_nil_member = matches!(interner.get(member), Type::Constant(Scalar::Nil))
            || witness_class_name_of(index, interner, member) == Some("NilClass");
        if is_nil_member {
            return None;
        }
        // A member's class resolves two ways: a core-id name (`class_name_of`)
        // or a source-registry `Nominal` (`class_name_for_id_of`) — the latter
        // is what `rescue A, B => e` mints for a named RBS class
        // (`rescue ArgumentError, TypeError => e` binds `e` to
        // `ArgumentError | TypeError` on the oracle, and `e.w` fires the
        // union diagnostic).
        match witness_class_name_of(index, interner, member)
            .map(|n| (n.to_string(), false))
            .or_else(|| {
                typer
                    .source()
                    .class_name_for_id_of(interner, member)
                    .map(|n| (n.to_string(), true))
            }) {
            None => return None,
            Some((class_name, registry_arm)) => {
                if unenumerable_instance_receiver(index, &class_name)
                    || typer.source().ruby_library_reopen(index, &class_name)
                {
                    return None;
                }
                if registry_arm {
                    // The scalar path's source-registry gate: witness only a
                    // bundled toplevel class the use site does not shadow, a
                    // project-sig class, or a qualified one (rigor-rs#288:
                    // any `::` name, else declaration-only).
                    let use_prefix = typer.enclosing_prefix(message_span);
                    let witnessable = (index.knows_toplevel_class(&class_name)
                        && !typer
                            .source()
                            .constant_shadowed(&class_name, use_prefix))
                        || index.is_qualified_project_sig_class(&class_name)
                        || (index.knows_qualified_class(&class_name)
                            && (class_name.contains("::")
                                || typer.source().is_declaration_only_class(&class_name)));
                    if !witnessable
                        || index.qualified_class_has_method(&class_name, method)
                        || typer.source().project_declares_method(
                            typer.file_key(),
                            &class_name,
                            method,
                        )
                        || typer.source().project_declares_method_through_ancestors(
                            typer.file_key(),
                            &class_name,
                            method,
                        )
                    {
                        return None;
                    }
                } else {
                    if !index.knows_class(&class_name) {
                        return None;
                    }
                    if typer.source().project_declares_method(
                        typer.file_key(),
                        &class_name,
                        method,
                    ) || index.class_has_method(&class_name, method)
                        || typer.source().project_declares_method_through_ancestors(
                            typer.file_key(),
                            &class_name,
                            method,
                        )
                    {
                        return None;
                    }
                }
                // ADR-17 — `method_present_anywhere?`'s
                // `project_patched_through_ancestors?`, asked with no call
                // node, so any patch on the arm's walk answers.
                if typer.source().pre_eval_may_answer(
                    index,
                    &class_name,
                    method,
                    false,
                    rigor_infer::PatchCall::Implicit,
                ) {
                    return None;
                }
                // Upstream v0.4.5 (#2086, `arm_surface_may_answer?`).
                if core_instance_may_answer(
                    typer.source(),
                    index,
                    &class_name,
                    method,
                    exact_literal_receiver(interner, member),
                ) || typer.source().rbs_ancestor_declares_method(
                    index,
                    typer.file_key(),
                    &class_name,
                    method,
                ) {
                    return None;
                }
                arm_classes.push(class_name);
            }
        }
    }
    if arm_classes
        .iter()
        .collect::<std::collections::HashSet<_>>()
        .len()
        < 2
    {
        return None;
    }
    let receiver_render = render_receiver(interner, index, typer.source(), recv_ty);
    let message = format!("undefined method `{method}' for {receiver_render}");
    let severity = catalog(CALL_UNDEFINED_METHOD)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);
    Some(Diagnostic {
        rule_id: CALL_UNDEFINED_METHOD,
        start_offset: message_span.0,
        end_offset: message_span.1,
        message,
        severity,
        source_family: "builtin",
        receiver_type: Some(receiver_render),
receiver_classes: Some(arm_classes),
        method_name: Some(method.to_string()),
        project_definition_site: None,
    })
}

/// Apply `call.undefined-method` to a call whose bare-local receiver was
/// class-narrowed by the flow pass (census mechanism 1) — the `is_a?`/
/// `case-when` counterpart of [`check_call`], firing from the precomputed
/// [`rigor_infer::Typer::class_narrowing_snapshots`] map.
///
/// The FP-delicate flow reasoning (which guard shapes narrow, truthy-edge-only,
/// invalidation, block-scope discipline) lives in the snapshot pass; here we
/// apply the residual gates, each `None` FP-safe:
/// 1. NOT a safe-nav call (belt-and-braces — the pass also skips them).
/// 2. The call node is in the snapshot map with a class name `C`.
/// 3. The receiver still types `Dynamic`/`Top` at the use site (the narrowing
///    only ever REPLACES a Dynamic/Top carrier — `narrow_class_other`
///    semantics; any concrete carrier means the ordinary [`check_call`] path
///    owns the site and has already declined).
/// 4. The witnessing tail mirrors [`check_call`]'s QUALIFIED path over
///    `Nominal[C]`: `C` resolves on one of the three accepted surfaces (a
///    genuine top-level RBS class, a project-`sig/` class, or the bundled
///    qualified registry), the method is certainly ABSENT on its ISOLATED
///    qualified surface, and the project does not reopen `C` with the method
///    (`project_declares_method`). `C` arrives already resolved to a qualified
///    key — see `Typer::resolve_constant_as_written`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_narrowed_call(
    call_id: rigor_parse::NodeId,
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    method: &str,
    message_span: (usize, usize),
    safe_nav: bool,
    env: &rigor_infer::TypeEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    snapshots: &std::collections::HashMap<rigor_parse::NodeId, String>,
) -> Option<Diagnostic> {
    // (1) Safe-nav dispatch is out of the narrowed envelope.
    if safe_nav {
        return None;
    }
    // (2) The flow pass must have narrowed this exact call's receiver.
    let class_name = snapshots.get(&call_id)?.as_str();
    // (3) Dynamic/Top-only: any concrete carrier at the use site declines.
    let rty = typer.type_of(ast, receiver, env, interner);
    if !matches!(interner.get(rty), Type::Dynamic(_) | Type::Top) {
        return None;
    }
    // (4) Witness absence over the RESOLVED surface, exactly as `check_call`'s
    // qualified tail. S2 (2026-08-08) replaced the old pair of gates —
    // `knows_toplevel_class` AND `CoreIndex::class_id` — with ONE resolution
    // path. Each was an independent blocker:
    //   * `knows_toplevel_class` refuses EVERY namespaced name (the defect-2
    //     rule, which stays in force for every other consumer — this slice adds
    //     a path, it does not invert the gate);
    //   * `class_id` interns over `CORE_CLASSES`, a NINE-element array, so the
    //     witness fired for those nine names only. `Time`/`Range`/`Struct`/
    //     `Pathname` guards are reference-firing and were rigor-rs-silent
    //     (probes u1/u2/u4/u5) despite passing `knows_toplevel_class`.
    // The name arrives already resolved to a qualified key
    // (`Typer::resolve_constant_as_written`, at mint time where the use site's
    // lexical prefix is available), so all three spellings of a class — bare,
    // qualified, `::`-absolute — reach the same surface and the same rendering.
    //
    // Upstream #739/#742 (pin `v0.3.8`) — the guard NAMES the receiver's class,
    // and when that class is an RBS module or the generic `Class` / `Module` the
    // surface is not enumerable. This is the path the whole F-C family actually
    // fires from: `return unless v.is_a?(Digest::Instance)` types `v` through the
    // narrowing snapshot, not through a carrier `check_call` can see. `class_name`
    // arrives already resolved to a QUALIFIED key
    // (`Typer::resolve_constant_as_written`), which is exactly the spelling
    // `is_qualified_module` wants.
    //
    // Note what this does NOT touch: an `Enumerable` guard on a value already
    // typed `Array` keeps the `Array` bound (subclass ordering), so `class_name`
    // there is `"Array"` and the witness still fires on both engines — row x11,
    // the control an "any module in the guard" test would have silenced.
    if unenumerable_instance_receiver(index, class_name)
        || unnamed_mixin_includer(typer.source(), class_name)
    {
        return None;
    }
    // Accepted surfaces: the existing top-level one, the project's own `sig/`
    // (nested included — probes q2/q3/q8), and the bundled qualified registry.
    // Everything else DECLINES, which is free: an unresolvable name (p2/p2b)
    // and an in-source-only project class (ADR-0033 provenance, p5/q1) are both
    // reference-silent.
    if !index.knows_toplevel_class(class_name)
        && !index.is_qualified_project_sig_class(class_name)
        && !index.knows_qualified_class(class_name)
    {
        return None;
    }
    // The ISOLATED qualified surface, as ADR-0042 Slice 3 established for
    // `check_call`: a project class named `Status` must not inherit stdlib
    // `Process::Status`'s methods. For a top-level name the qualified key IS the
    // short key, so this is the same surface the old `class_has_method` read,
    // minus the short-key merge.
    if index.qualified_class_has_method(class_name, method) {
        return None;
    }
    // A project reopen MERGES with the RBS surface rather than replacing it
    // (probe q6): the reopened method silences, the still-absent one still
    // fires. Keyed as written, so `Proj::Thing` matches.
    if typer.source().project_declares_method(typer.file_key(), class_name, method) {
        return None;
    }
    // Upstream v0.4.5 (#2086) — a narrowed receiver is typed by its class.
    // rigor-rs#288: and a same-file project `def` on an RBS ancestor answers.
    if core_instance_may_answer(typer.source(), index, class_name, method, false)
        || typer
            .source()
            .rbs_ancestor_declares_method(index, typer.file_key(), class_name, method)
    {
        return None;
    }
    // ADR-17 — a `pre_eval:` patch on the receiver's walk.
    if pre_eval_answers(ast, receiver, message_span, typer, index, class_name, method, false) {
        return None;
    }
    // Render the narrowed receiver as the reference does — the FULL resolved
    // path ("undefined method `frobnicate_zzz' for URI::HTTP", probes §1/§3),
    // which for a core name is the same plain class name `Nominal[C]` rendered
    // before ("… for Hash"). No `ClassId` is needed: `render_receiver` on a
    // `Nominal` yields exactly its class name.
    let receiver_render = class_name.to_string();
    let (message, project_definition_site) =
        undefined_method_message(typer.source(), class_name, method, &receiver_render);
    let severity = catalog(CALL_UNDEFINED_METHOD)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);
    Some(Diagnostic {
        rule_id: CALL_UNDEFINED_METHOD,
        start_offset: message_span.0,
        end_offset: message_span.1,
        message,
        severity,
        source_family: "builtin",
        receiver_type: Some(receiver_render),
receiver_classes: Some(vec![class_name.to_string()]),
        method_name: Some(method.to_string()),
        project_definition_site,
    })
}

/// Apply `call.undefined-method` to a call whose bare-local receiver carries a
/// COLLECTION shape the flow pass threaded — the mutation/local-binding
/// counterpart of [`check_call`], firing from the precomputed
/// [`rigor_infer::Typer::collection_shape_snapshots`] map (spec
/// docs/notes/20260807-collection-shape-slice-spec.md, stage 1).
///
/// All the FP-delicate flow reasoning (which seeds mint a carrier, which
/// mutators keep the nominal, how branch joins and block bodies decline) lives in
/// the snapshot pass. Here we apply the residual gates, each `None` FP-safe, in
/// exact parallel with [`check_narrowed_call`]:
/// 1. NOT a safe-nav call (belt-and-braces — the pass also skips them).
/// 2. The call node is in the snapshot map with a class name `C` ("Array"/"Hash").
/// 3. The receiver still types `Dynamic`/`Top` at the use site. This is what
///    keeps the rule to its intended job: at TOP level [`ScopedEnv`] already
///    binds the local, so [`check_call`] owns the site and has already decided
///    it; only a use inside a `def` body (empty scoped env ⇒ Dynamic) reaches
///    here, which is exactly the coverage gap the slice closes.
/// 4. The witnessing tail mirrors [`check_call`]'s core path over `Nominal[C]`.
///
/// [`ScopedEnv`]: crate::ScopedEnv
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_collection_call(
    call_id: rigor_parse::NodeId,
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    method: &str,
    message_span: (usize, usize),
    safe_nav: bool,
    env: &rigor_infer::TypeEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    snapshots: &std::collections::HashMap<rigor_parse::NodeId, rigor_infer::CollSnap>,
) -> Option<Diagnostic> {
    // (1) Safe-nav dispatch is out of the envelope.
    if safe_nav {
        return None;
    }
    // (2) The flow pass must have typed this exact call's receiver.
    let rigor_infer::CollSnap { class: class_name, carrier } = *snapshots.get(&call_id)?;
    // A union carrier (a retry re-run's JOIN of every pass's env) is owned by
    // the reference's union rule (its `nope` on `[1] | [2]` is silent while
    // `zark` on `"s" | [1]` fires `for "s" | [1]`), a surface this snapshot
    // cannot reach. The snapshot pass already drops a site whose passes
    // disagree (`record_coll_snap`, rigor-rs#969); this stays as the guard.
    if matches!(interner.get(carrier), Type::Union(_)) {
        return None;
    }
    // (3) Dynamic/Top-only: any concrete carrier at the use site declines.
    let rty = typer.type_of(ast, receiver, env, interner);
    if !matches!(interner.get(rty), Type::Dynamic(_) | Type::Top) {
        return None;
    }
    // (4) Witness absence over the core surface, exactly as `check_call`'s tail.
    if !index.knows_toplevel_class(class_name) {
        return None;
    }
    if index.class_has_method(class_name, method) {
        return None;
    }
    if typer.source().project_declares_method(typer.file_key(), class_name, method) {
        return None;
    }
    // Upstream v0.4.5 (#2086) — the carrier's exactness is not read here, so
    // the subclass half is asked too (declines more). #2991's open-chain arm
    // rides beside it, as the scalar last-resort does.
    if core_instance_may_answer(typer.source(), index, class_name, method, false)
        || unnamed_mixin_includer(typer.source(), class_name)
    {
        return None;
    }
    // ADR-17 — a `pre_eval:` patch on the receiver's walk.
    if pre_eval_answers(ast, receiver, message_span, typer, index, class_name, method, false) {
        return None;
    }
    // The message names the carrier the flow pass holds at this site when it
    // is a literal seed no mutator has widened (`c = [1]; c.nope` inside a
    // `def` reads `for [1]`, as the reference's scope does, rigor-rs#472).
    // Anything else (a mutator-widened nominal, a tier fold, a seed with a
    // non-literal element the two engines may type apart) keeps the bare class.
    let recv_ty = if literal_seed(interner, carrier) {
        carrier
    } else {
        let class = index.class_id(class_name)?;
        interner.intern(Type::Nominal { class, args: vec![] })
    };
    let receiver_render = render_receiver(interner, index, typer.source(), recv_ty);
    let (message, project_definition_site) =
        undefined_method_message(typer.source(), class_name, method, &receiver_render);
    let severity = catalog(CALL_UNDEFINED_METHOD)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);
    Some(Diagnostic {
        rule_id: CALL_UNDEFINED_METHOD,
        start_offset: message_span.0,
        end_offset: message_span.1,
        message,
        severity,
        source_family: "builtin",
        receiver_type: Some(receiver_render),
receiver_classes: Some(vec![class_name.to_string()]),
        method_name: Some(method.to_string()),
        project_definition_site,
    })
}

/// Whether `ty` is an array or hash shape built from literals alone: a `Tuple`
/// or `HashShape` whose every element (recursively) is a `Constant`, a
/// `Tuple` or a required `HashShape` member of one of these. The allow-list
/// keeps out a `Dynamic[top]` element (a block parameter the reference types
/// and the port does not) and every element whose rendering depends on how
/// the two engines type a call.
///
/// Iterative: an inferred carrier's depth is unbounded (rigor-rs#427), so the
/// walk runs on an explicit stack. The ROOT must be a container — a bare
/// `Constant` carrier is no seed — while descendants may be `Constant`
/// leaves; a `HashShape` node additionally requires every member present
/// (`!optional`), checked before its values descend.
fn literal_seed(interner: &Interner, ty: rigor_types::TypeId) -> bool {
    let mut stack: Vec<rigor_types::TypeId> = match interner.get(ty) {
        Type::Tuple(members) => members.clone(),
        Type::HashShape(members, false) => {
            if members.iter().any(|m| m.optional) {
                return false;
            }
            members.iter().map(|m| m.value).collect()
        }
        _ => return false,
    };
    while let Some(id) = stack.pop() {
        match interner.get(id) {
            Type::Constant(_) => {}
            Type::Tuple(members) => stack.extend(members.iter().copied()),
            Type::HashShape(members, false) => {
                if members.iter().any(|m| m.optional) {
                    return false;
                }
                stack.extend(members.iter().map(|m| m.value));
            }
            _ => return false,
        }
    }
    true
}

/// Apply `call.possible-nil-receiver` to a single call, firing from the
/// precomputed ADR-0038 Slice-1 snapshot map.
///
/// The FP-delicate flow reasoning (which receiver is certainly `C | nil` and
/// unguarded) lives in [`rigor_infer::Typer::nilable_receiver_snapshots`], which
/// threads the nilability fact straight-line through the program INCLUDING block
/// bodies (the treemaps cluster). Here we only apply the two RBS gates the arm
/// still needs, in order (every `None` is FP-safe):
/// 1. NOT a safe-nav call (`x&.foo` short-circuits on nil ⇒ not a bug). The
///    snapshot pass also skips safe-nav uses; this is a belt-and-braces re-check.
/// 2. The call node is in `snapshots` with a non-nil core arm `C` (the pass
///    proved a certain `C | nil`, unguarded receiver).
/// 3. `method` is ABSENT on `NilClass` (else the call is sound on the nil arm —
///    `to_s`/`to_a`/`inspect`/`nil?`/… live on NilClass and must not fire).
/// 4. `method` is PRESENT on `C` (the non-nil arm defines it — otherwise this is
///    `call.undefined-method`'s job, one diagnostic per call site).
pub(crate) fn check_nil_receiver(
    call_id: rigor_parse::NodeId,
    method: &str,
    message_span: (usize, usize),
    safe_nav: bool,
    snapshots: &std::collections::HashMap<rigor_parse::NodeId, &'static str>,
    index: &CoreIndex,
) -> Option<Diagnostic> {
    // (1) Safe-nav calls short-circuit on nil at runtime ⇒ never a bug.
    if safe_nav {
        return None;
    }
    // (2) The flow pass must have proved a certain `C | nil`, unguarded receiver.
    let core_arm = *snapshots.get(&call_id)?;
    // (3) The method must be ABSENT on NilClass (else sound on the nil arm).
    if index.class_has_method("NilClass", method) {
        return None;
    }
    // (4) The method must be PRESENT on the non-nil arm `C` (else this is
    // `call.undefined-method`'s call, not ours — one diagnostic per site).
    if !index.class_has_method(core_arm, method) {
        return None;
    }
    // Fire. Message is byte-exact with the reference's
    // `build_nil_receiver_diagnostic`: ``possible nil receiver: `m' is undefined
    // on NilClass``. Severity resolves to the catalog default (`error` under
    // balanced — matching the reference's severity_profile).
    let message = format!("possible nil receiver: `{method}' is undefined on NilClass");
    let severity = catalog(CALL_POSSIBLE_NIL_RECEIVER)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);
    Some(Diagnostic {
        rule_id: CALL_POSSIBLE_NIL_RECEIVER,
        start_offset: message_span.0,
        end_offset: message_span.1,
        message,
        severity,
        source_family: "builtin",
        receiver_type: None,
        receiver_classes: None,

        method_name: Some(method.to_string()),
        project_definition_site: None,
    })
}

#[cfg(test)]
mod literal_seed_tests {
    //! rigor-rs#427: `literal_seed` walks an inferred carrier of unbounded
    //! depth; the explicit-stack version keeps the same `all`/`element`
    //! semantics (root must be a container, leaves `Constant`, `HashShape`
    //! members all required).
    use super::*;
    use rigor_types::ty::{ClassId, ShapeKey, ShapeMember};

    /// `D` levels of `Tuple([…])` wrapped around `inner`.
    fn nest(i: &mut Interner, inner: rigor_types::TypeId, d: usize) -> rigor_types::TypeId {
        let mut t = inner;
        for _ in 0..d {
            t = i.intern(Type::Tuple(vec![t]));
        }
        t
    }

    fn member(key: &str, value: rigor_types::TypeId, optional: bool) -> ShapeMember {
        ShapeMember {
            key: ShapeKey::Sym(key.to_string()),
            value,
            optional,
        }
    }

    #[test]
    fn literal_seed_shape_semantics() {
        let mut i = Interner::new();
        let one = i.int(1);
        // A bare Constant is not a seed — the root must be a container.
        assert!(!literal_seed(&i, one));
        // [1], [[1]], and the vacuous [] are seeds.
        let t1 = i.intern(Type::Tuple(vec![one]));
        assert!(literal_seed(&i, t1));
        let t3 = nest(&mut i, one, 3);
        assert!(literal_seed(&i, t3));
        let empty = i.intern(Type::Tuple(vec![]));
        assert!(literal_seed(&i, empty));
        // A Dynamic/top element — or any non-Constant leaf — breaks the seed.
        let top = i.top();
        let t = i.intern(Type::Tuple(vec![one, top]));
        assert!(!literal_seed(&i, t));
        let nom = i.intern(Type::Nominal {
            class: ClassId(9),
            args: vec![],
        });
        let t = i.intern(Type::Tuple(vec![nom]));
        assert!(!literal_seed(&i, t));
        // HashShape: all-required literal members seed; an optional member —
        // or a non-literal value — does not, nested or at the root.
        let hs = i.intern(Type::HashShape(vec![member("a", one, false)], false));
        assert!(literal_seed(&i, hs));
        let hs_opt = i.intern(Type::HashShape(vec![member("a", one, true)], false));
        assert!(!literal_seed(&i, hs_opt));
        let wrapped = i.intern(Type::Tuple(vec![hs_opt]));
        assert!(!literal_seed(&i, wrapped));
        // …while a required HashShape inside a Tuple still seeds.
        let wrapped = i.intern(Type::Tuple(vec![hs]));
        assert!(literal_seed(&i, wrapped));
    }

    #[test]
    fn literal_seed_deep_chain_uses_no_call_stack() {
        // A `x = [x]` wrap chain grows a literal seed one level per line —
        // deeper than any bounded thread stack held the recursion.
        const DEPTH: usize = 200_000;
        let mut i = Interner::new();
        let one = i.int(1);
        let t = nest(&mut i, one, DEPTH);
        let handle = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || literal_seed(&i, t))
            .unwrap();
        assert!(handle.join().unwrap());
    }
}
