//! The rules that read a method's RBS parameters: `call.wrong-arity`
//! and `call.argument-type-mismatch` (ADR-64).

use rigor_index::{CoreIndex, OverloadSignature, RetainedParamType};
use rigor_infer::Typer;
use rigor_parse::{LoweredAst, NodeId};
use rigor_types::{Interner, Type};

use crate::{
    catalog, concrete_class_name, render_receiver, Diagnostic, ScopedEnv, Severity,
    CALL_ARGUMENT_TYPE_MISMATCH, CALL_WRONG_ARITY,
};
use crate::driver::RefineRegion;

/// Apply `call.wrong-arity` to a single call with a receiver.
///
/// Zero-false-positive gate (ADR-0023), mirroring the reference's conservative
/// envelope: emit *only* when
///   - the receiver types to a concrete class the [`CoreIndex`] models,
///   - that class is known to DEFINE the method (so this is genuinely an arity
///     violation, not an undefined method — that's the other rule's job),
///   - [`rigor_index::method_arity`] returns a known `(min, max)` envelope, AND
///   - the positional-argument count is definitely outside `[min, max]`.
///
/// A variadic method (`max == None`) only triggers on `args < min`. Any
/// Dynamic / unknown receiver, unmodeled method, or unmodeled arity => silent.
// too_many_arguments: a rule-check fn threading the full typing context (ast, receiver,
// args, span, env, typer, interner, index); bundling into a struct would obscure the call sites.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_wrong_arity(
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    method: &str,
    args: &[rigor_parse::NodeId],
    args_plain_positional: bool,
    has_block: bool,
    message_span: (usize, usize),
    env: &rigor_infer::TypeEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
) -> Option<Diagnostic> {
    // The reference's `plain_positional_call?` gate (`check_rules.rb:1510`,
    // `simple_positional?`): a call carrying ANY non-positional argument
    // shape — a `*splat`, a bare keyword-hash `a: 1`, or forwarded `...` —
    // is never arity-checked, because `args.len()` is then not the runtime
    // positional count. A `&blk` block-pass does NOT disqualify (the
    // reference reads only `call_node.arguments`, and the oracle fires on
    // `first(1, 2, &)`); `has_block` below handles the block shapes the
    // port cannot yet arity-check.
    if !args_plain_positional {
        return None;
    }

    // The reference arity-checks a block-bearing call too: its
    // `compute_arity_envelope` is a min/max collapse over EVERY overload and
    // the oracle fires that collapsed message on a block call (measured:
    // `[1, 2].map(1) { |z| z }` -> `given 1, expected 0`). We store the same
    // collapsed envelope but stay silent on any block-bearing call: firing a
    // collapse that includes block-less overloads against a call the runtime
    // will dispatch on the block overload has not been verified FP-safe, so
    // until per-overload arity is stored this is a conservative coverage gap
    // (a missed witness, never an extra one). Block-form RETURN typing IS
    // modeled (see `Typer::type_block_call`), so chained undefined-method on
    // a block result is still witnessed — only the block-call's own arity is
    // deferred.
    if has_block {
        return None;
    }

    let recv_ty = typer.type_of(ast, receiver, env, interner);

    // Resolve the receiver's class; `None` => Dynamic/unknown => silent. Use
    // the shared concrete-class resolver so project `sig/` classes (which live
    // in the source index's class-id table, not `CORE_CLASSES`) are arity-checked
    // too (rigor-rs#1302).
    let source = typer.source();
    let singleton_receiver = matches!(interner.get(recv_ty), Type::Singleton(_));
    let class_name = match interner.get(recv_ty) {
        Type::Singleton(class) => {
            let class = *class;
            index
                .class_name_for_id(class)
                .or_else(|| source.class_name_for_id(class))?
                .to_string()
        }
        _ => concrete_class_name(interner, index, source, recv_ty)?,
    };
    let bare = strip_root(&class_name);
    if source.inline_rbs_declined(&class_name, method) || source.inline_rbs_declined(bare, method) {
        return None;
    }

    // The reference's `rbs_class_known?` reads the isolated RBS registry; the
    // short-key map merges every same-leaf declaration (`Status` collides with
    // `Process::Status`, `Node` with `RubyVM::AbstractSyntaxTree::Node`, …), so
    // only a qualified-registry hit is a real RBS signature to check.
    if !index.knows_qualified_class(bare) {
        return None;
    }

    // Reference `wrong_arity_diagnostic` receiver gates:
    // - `unenumerable_receiver_shape?`: generic metaclasses (`Class`/`Module`)
    //   and an instance-side mixin module receiver have no enumerable surface;
    // - `trustworthy_signature` / `unauthoritative_inherited_signature?`: on an
    //   open receiver only a signature the class itself declares is trusted;
    // - `inferred_signature?`: a fully defaulted rbs-inline skeleton is not an
    //   authored parameter contract.
    if crate::call_receiver::unenumerable_metaclass_receiver(bare) {
        return None;
    }
    if matches!(interner.get(recv_ty), Type::Nominal { .. })
        && index.is_qualified_module(bare)
    {
        return None;
    }
    if singleton_receiver {
        if unbounded_receiver_surface(index, source, &class_name)
            && !index.singleton_declared_own(&class_name, method)
        {
            return None;
        }
    } else if unbounded_receiver_surface(index, source, &class_name)
        && index
            .declaring_ancestor(bare, method)
            .is_none_or(|owner| strip_root(owner) != bare)
    {
        return None;
    }
    if index.method_has_inferred_signature(&class_name, method) {
        return None;
    }

    // Only check arity for a method the class actually defines — otherwise the
    // undefined-method rule owns this call site (no double-emit).
    // A class object with no own singleton method still reaches the inherited
    // `Class` / `Module` instance method (`Integer.zork(1, 2)`, rigor-rs#1395).
    let inherited_base = if singleton_receiver
        && !index.class_has_singleton_method(&class_name, method)
    {
        let base = if index.is_module(&class_name)
            || index.is_qualified_module(&class_name)
            || source.project_declares_module(&class_name) == Some(true)
        {
            "Module"
        } else {
            "Class"
        };
        if index.class_has_method(base, method) {
            Some(base)
        } else {
            return None;
        }
    } else {
        None
    };
    if singleton_receiver {
        if inherited_base.is_none() && !index.class_has_singleton_method(&class_name, method) {
            return None;
        }
    } else if !index.qualified_class_has_method(bare, method) {
        return None;
    }

    // A known arity envelope is required — never guess on an unmodeled method.
    // The singleton arity slot does not carry inherited `Class` / `Module`
    // instance envelopes (`Integer.inspect(1)`), so fall back to that base
    // when the own slot is empty (rigor-rs#1395).
    let (min, max) = if let Some(base) = inherited_base {
        index.method_arity(base, method)?
    } else if singleton_receiver {
        index
            .singleton_method_arity(&class_name, method)
            .or_else(|| {
                let base = if index.is_module(&class_name)
                    || index.is_qualified_module(&class_name)
                    || source.project_declares_module(&class_name) == Some(true)
                {
                    "Module"
                } else {
                    "Class"
                };
                index.method_arity(base, method)
            })?
    } else {
        index.method_arity(&class_name, method)?
    };

    let given = args.len();
    let too_few = given < min;
    let too_many = max.is_some_and(|m| given > m);
    if !(too_few || too_many) {
        return None;
    }

    // Render the expected envelope the reference's way: a bare count when the
    // arity is fixed (`min == max`), else `min..max`. A variadic upper bound is
    // not reachable here (too_few only), but render it defensively as `min..`.
    let expected = match max {
        Some(m) if m == min => min.to_string(),
        Some(m) => format!("{min}..{m}"),
        None => format!("{min}.."),
    };
    let message = format!(
        "wrong number of arguments to `{method}' on {class_name} (given {given}, expected {expected})"
    );

    let severity = catalog(CALL_WRONG_ARITY)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);

    Some(Diagnostic {
        rule_id: CALL_WRONG_ARITY,
        start_offset: message_span.0,
        end_offset: message_span.1,
        message,
        severity,
        source_family: "builtin",
        receiver_type: Some(class_name.to_string()),
receiver_classes: Some(vec![class_name.to_string()]),
        method_name: Some(method.to_string()),
        project_definition_site: None,
    })
}

// ---------------------------------------------------------------------------
// call.argument-type-mismatch (ADR-64) — the reference `argument_type_diagnostic`
// (`check_rules.rb:1943`). Ported at the CLASS-name level: rigor-rs has no
// `Inference::Acceptance` engine, so acceptance is decided via the ATM substrate
// (`param_admits_nil` / `param_accepts_arg_class`, both over `class_ordering`)
// exactly as the reference's Slice-2 twins were designed to substitute.
// ---------------------------------------------------------------------------

/// Ruby's universal-equality methods (`Object#==` / `#eql?` / …) accept any
/// object by contract and RETURN false on a type mismatch rather than raise, so
/// a tight RBS param over-specifies — skip them wholesale (reference
/// `UNIVERSAL_EQUALITY_METHODS`, `check_rules.rb:1925`).
fn is_universal_equality_method(method: &str) -> bool {
    matches!(method, "==" | "!=" | "eql?" | "equal?" | "<=>")
}

/// The binary arithmetic / bit / ordering operators that dispatch through Ruby's
/// `coerce` protocol (`5 + Money.new` is valid via `Money#coerce`), so a non-nil
/// argument to them is NOT statically refutable — the MULTI-overload non-nil
/// channel excludes them (reference `COERCE_DISPATCH_METHODS`,
/// `check_rules.rb:1940`). `nil` never coerces, so the nil channel stays in force.
fn is_coerce_dispatch_method(method: &str) -> bool {
    matches!(
        method,
        "+" | "-" | "*" | "/" | "%" | "**" | "&" | "|" | "^" | "<<" | ">>" | "<" | ">" | "<=" | ">="
    )
}

/// An overload is eligible for argument checking iff it has none of the shapes
/// the substrate keeps only as presence flags — rest positionals, any keyword,
/// or trailing positionals (reference `argument_check_eligible?`,
/// `check_rules.rb:2303`).
fn argument_check_eligible(ov: &OverloadSignature) -> bool {
    !ov.has_rest_positionals
        && !ov.has_required_keywords
        && !ov.has_optional_keywords
        && !ov.has_rest_keywords
        && !ov.has_trailing_positionals
}

/// Whether a parameter type is FAITHFULLY translatable to a concrete class check
/// with NO interface degradation — the gate the single-overload non-nil channel
/// needs so it matches the reference's `translate_param_type` → `Acceptance`. A
/// `ClassInstance` (`String`) is faithful; a union of faithful members is; a
/// bare `Interface` (`_ToStr`) / `Other` is NOT (the translator would hand the
/// acceptance engine a `Dynamic`, which never refutes, so `"abc".center("s")` —
/// param `int`, whose expansion contains `_ToInt` — stays silent). At the
/// v0.4.8 pin the reference's translator expands a `type` alias before
/// translating it (#529), so `Alias` is admitted here and
/// [`translated_param_accepts`] decides the expansion: an interface or
/// unresolvable alias still answers gradual-accept, while `type mine = String`
/// carries the static evidence that rejects an Integer (rigor-rs#812).
/// `Optional(T)` translates to `union(T, nil)` (`translate_optional`) — never
/// Dynamic — so it is faithful exactly when its inner type is (an unfaithful
/// inner yields a Dynamic union member that gradually admits everything, so
/// declining there is outcome-equal).
fn is_faithful_param(t: &RetainedParamType) -> bool {
    match t {
        RetainedParamType::ClassInstance(..)
        | RetainedParamType::Alias(..)
        | RetainedParamType::Tuple(_)
        | RetainedParamType::Bool
        | RetainedParamType::Singleton(_)
        | RetainedParamType::Record(_)
        | RetainedParamType::Proc(_) => true,
        RetainedParamType::Union(members) => members.iter().all(is_faithful_param),
        RetainedParamType::Optional(inner) => is_faithful_param(inner),
        RetainedParamType::Interface(..)
        | RetainedParamType::Variable(_)
        | RetainedParamType::Intersection(_)
        | RetainedParamType::Literal(_)
        | RetainedParamType::Other(_) => false,
    }
}

/// The RBS `to_s` spelling of a retained parameter type in its ABSOLUTE form
/// (reference `param.type.to_s` — every named leaf is `::`-rooted and carries
/// its `name[arg, arg]` type arguments; `check_rules.rb`'s
/// `overload_param_expected_label` then strips ONE leading `::`). `Other`
/// leaves keep the verbatim written form, which coincides with `to_s` for the
/// base types and literals that dominate it.
fn render_tos(t: &RetainedParamType) -> String {
    render_tos_level(t, 0)
}

/// `RBS::Types::*#to_s(level)` precedence: `Union#to_s(level)` parenthesises
/// itself above level 0 (and renders intersection members at level ≥ 1),
/// `Intersection#to_s(level)` renders members at level 2 and parenthesises
/// itself above level 0, and `Optional#to_s` renders its inner type at level
/// one. This is what makes `Array[(Nd | String) & Mx]` print its union member
/// with parentheses (rigor-rs#1351).
fn render_tos_level(t: &RetainedParamType, level: usize) -> String {
    match t {
        RetainedParamType::ClassInstance(name, args)
        | RetainedParamType::Alias(name, args) => {
            let name = format!("::{}", name.strip_prefix("::").unwrap_or(name));
            if args.is_empty() {
                name
            } else {
                format!(
                    "{name}[{}]",
                    args.iter().map(render_tos).collect::<Vec<_>>().join(", ")
                )
            }
        }
        // `Interface#to_s` prints the absolute name `::_Name` with its args in
        // brackets — `::_Each[::Integer]`; `render_retained_param` strips the
        // one leading `::` of the whole label.
        RetainedParamType::Interface(name, args) => {
            let name = format!("::{}", name.strip_prefix("::").unwrap_or(name));
            if args.is_empty() {
                name
            } else {
                format!(
                    "{name}[{}]",
                    args.iter().map(render_tos).collect::<Vec<_>>().join(", ")
                )
            }
        }
        RetainedParamType::Variable(name) => name.to_string(),
        RetainedParamType::Union(members) => {
            let strs: Vec<String> = members
                .iter()
                .map(|m| match m {
                    RetainedParamType::Intersection(_) => {
                        render_tos_level(m, level.max(1))
                    }
                    _ => render_tos_level(m, 0),
                })
                .collect();
            let joined = strs.join(" | ");
            if level > 0 {
                format!("({joined})")
            } else {
                joined
            }
        }
        RetainedParamType::Intersection(members) => {
            let strs: Vec<String> = members
                .iter()
                .map(|m| render_tos_level(m, 2))
                .collect();
            let joined = strs.join(" & ");
            if level > 0 {
                format!("({joined})")
            } else {
                joined
            }
        }
        RetainedParamType::Optional(inner) => match inner.as_ref() {
            // RBS `Optional#to_s`: a union or intersection inner parenthesises
            // through `to_s(1)` — `(A | B)?`, `(A & B)?`; a proc inner
            // parenthesises; every other shape is `T?` flat (`:sym?`,
            // `::Set[::String]?`, `untyped?`).
            RetainedParamType::Other(s) if s.starts_with('^') => format!("({s})?"),
            _ => format!("{}?", render_tos_level(inner, 1)),
        },
        // rbs `Tuple#to_s` keeps spaces inside the brackets: `[ A, B ]`.
        RetainedParamType::Tuple(members) if members.is_empty() => "[]".to_string(),
        RetainedParamType::Tuple(members) => format!(
            "[ {} ]",
            members.iter().map(render_tos).collect::<Vec<_>>().join(", ")
        ),
        RetainedParamType::Bool => "bool".to_string(),
        RetainedParamType::Singleton(name) => format!(
            "singleton(::{})",
            name.strip_prefix("::").unwrap_or(name)
        ),
        RetainedParamType::Record(fields) if fields.is_empty() => "{}".to_string(),
        RetainedParamType::Record(fields) => format!(
            "{{ {} }}",
            fields
                .iter()
                .map(|(k, t, opt)| format!(
                    "{} {}",
                    render_record_key(k, *opt),
                    render_tos(t)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        RetainedParamType::Proc(written) => written.clone(),
        RetainedParamType::Literal(scalar) => rigor_types::scalar_inspect(scalar),
        RetainedParamType::Other(s) => s.clone(),
    }
}

/// The reference `HashShape#key_prefix` spelling of one record key, shared by
/// the RBS `to_s` and `describe(:short)` renderings (rigor-rs#812).
fn render_record_key(key: &rigor_types::ShapeKey, optional: bool) -> String {
    let prefix = if optional { "?" } else { "" };
    match key {
        rigor_types::ShapeKey::Sym(s) if is_bare_record_key(s) => {
            format!("{prefix}{s}:")
        }
        rigor_types::ShapeKey::Sym(s) => format!(
            "{prefix}{} =>",
            rigor_types::scalar_inspect(&rigor_types::Scalar::Sym(s.clone()))
        ),
        rigor_types::ShapeKey::Str(s) => {
            format!("{prefix}{} =>", rigor_types::scalar_inspect(&rigor_types::Scalar::Str(s.clone())))
        }
        rigor_types::ShapeKey::BrokenStr(bytes) => format!(
            "{prefix}{} =>",
            rigor_types::scalar_inspect(&rigor_types::Scalar::BrokenStr(bytes.clone()))
        ),
        rigor_types::ShapeKey::Int(n) => {
            format!("{prefix}{} =>", rigor_types::scalar_inspect(&rigor_types::Scalar::Int(*n)))
        }
        rigor_types::ShapeKey::BigInt(d) => format!(
            "{prefix}{} =>",
            rigor_types::scalar_inspect(&rigor_types::Scalar::BigInt(d.clone()))
        ),
        rigor_types::ShapeKey::Float(bits) => format!(
            "{prefix}{} =>",
            rigor_types::scalar_inspect(&rigor_types::Scalar::Float(f64::from_bits(*bits)))
        ),
        rigor_types::ShapeKey::Bool(b) => format!(
            "{prefix}{} =>",
            rigor_types::scalar_inspect(&rigor_types::Scalar::Bool(*b))
        ),
        rigor_types::ShapeKey::Nil => format!(
            "{prefix}{} =>",
            rigor_types::scalar_inspect(&rigor_types::Scalar::Nil)
        ),
        rigor_types::ShapeKey::Other => format!("{prefix}? =>"),
    }
}

/// The reference `HashShape::BARE_RECORD_KEY` test: `\A[A-Za-z_][A-Za-z0-9_]*[?!]?\z`.
fn is_bare_record_key(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    let mut rest: Vec<char> = chars.collect();
    if matches!(rest.last(), Some('?') | Some('!')) {
        rest.pop();
    }
    rest.iter().all(|c| c.is_ascii_alphanumeric() || *c == '_')
}

/// The written-form label of a parameter type (reference
/// `param.type.to_s.delete_prefix("::")`), used verbatim in the diagnostic
/// message. The single leading `::` is stripped AFTER the absolute-form
/// render, so inner names keep their roots (`::Range[::int]` ⇒ `Range[::int]`).
fn render_retained_param(t: &RetainedParamType) -> String {
    let tos = render_tos(t);
    tos.strip_prefix("::").map(str::to_string).unwrap_or(tos)
}

/// The `describe(:short)` form of a param's TRANSLATED type — the label the
/// single-overload non-nil channel emits (reference `expected: param_type`,
/// rendered by `expected.describe(:short)`): generic args survive
/// (`Hash[E, Integer]` ⇒ `Hash[Dynamic[top], Integer]`), a `type` alias
/// expands through `resolve_type_alias` with its declared params substituted,
/// an interface / unbound variable / `untyped` degrades to `Dynamic[top]`, and
/// unions render describe-sorted with the `T?` / `bool` collapses.
fn render_describe(t: &RetainedParamType, index: &CoreIndex, depth: usize) -> String {
    match t {
        RetainedParamType::ClassInstance(name, args) => {
            let name = name.strip_prefix("::").unwrap_or(name);
            if args.is_empty() {
                name.to_string()
            } else {
                format!(
                    "{name}[{}]",
                    args.iter()
                        .map(|a| render_describe(a, index, depth))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
        RetainedParamType::Alias(name, args) => {
            if depth >= 8 {
                return "Dynamic[top]".to_string();
            }
            match expand_alias(name, args, index) {
                Some(expanded) => render_describe(&expanded, index, depth + 1),
                // An unexpandable alias degrades to `untyped` (reference
                // `translate_alias` returns `Dynamic[Top]` when the expander
                // misses).
                None => "Dynamic[top]".to_string(),
            }
        }
        // An interface translates to `untyped`, as does a variable with no
        // binding in `translate_param_type`'s context (`type_vars.fetch`
        // default) and the `self`/`instance`/`class` bases without a self
        // type — all read `Dynamic[top]`.
        RetainedParamType::Interface(..) | RetainedParamType::Variable(_) => {
            "Dynamic[top]".to_string()
        }
        // `translate_optional` = `union(inner, nil)`; `Combinator.union`
        // flattens nested unions, so a member optional / union contributes its
        // own members (`String | Integer?` ⇒ `Integer | String | nil`,
        // `(Integer?)?` ⇒ `Integer?`).
        RetainedParamType::Union(_) | RetainedParamType::Optional(_) => {
            let mut members = Vec::new();
            describe_union_members(t, index, depth, &mut members);
            union_describe(members)
        }
        // `translate_intersection` reads the first member that is neither
        // `Dynamic[top]` nor `top`; none degrades to `Dynamic[top]`.
        RetainedParamType::Intersection(members) => members
            .iter()
            .map(|m| render_describe(m, index, depth))
            .find(|d| d != "Dynamic[top]" && d != "top")
            .unwrap_or_else(|| "Dynamic[top]".to_string()),
        RetainedParamType::Tuple(members) => format!(
            "[{}]",
            members
                .iter()
                .map(|m| render_describe(m, index, depth))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        RetainedParamType::Bool => "bool".to_string(),
        RetainedParamType::Singleton(name) => format!(
            "singleton({})",
            name.strip_prefix("::").unwrap_or(name)
        ),
        RetainedParamType::Record(fields) if fields.is_empty() => "{}".to_string(),
        RetainedParamType::Record(fields) => format!(
            "{{ {} }}",
            fields
                .iter()
                .map(|(k, t, opt)| format!(
                    "{} {}",
                    render_record_key(k, *opt),
                    render_describe(t, index, depth)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        RetainedParamType::Proc(_) => "Proc".to_string(),
        RetainedParamType::Literal(scalar) => rigor_types::scalar_inspect(scalar),
        RetainedParamType::Other(s) => match s.as_str() {
            "untyped" | "self" | "instance" | "class" => "Dynamic[top]".to_string(),
            "void" | "top" => "top".to_string(),
            "bot" => "bot".to_string(),
            "bool" => "bool".to_string(),
            "nil" => "nil".to_string(),
            // A `^(...) -> T` proc translates to bare `Proc`.
            _ if s.starts_with('^') => "Proc".to_string(),
            // Literals / singletons / records describe close to their written
            // form once the `::` roots are gone (`singleton(::String)` ⇒
            // `singleton(String)`); internal separators and quoted literal
            // text survive (`singleton(::A::B)` ⇒ `singleton(A::B)`,
            // `"a::b"` stays `"a::b"`).
            _ => strip_root_colons(s),
        },
    }
}

/// `expand_alias2(name, args)`: the alias's right-hand side with its own
/// declared params substituted positionally by `args`; `None` when the
/// alias does not resolve.
fn expand_alias(
    name: &str,
    args: &[RetainedParamType],
    index: &CoreIndex,
) -> Option<RetainedParamType> {
    let rhs = index.resolve_type_alias(name)?;
    Some(match index.type_alias_params(name) {
        Some(params) if !params.is_empty() => {
            let subst: Vec<(&'static str, RetainedParamType)> =
                params.iter().copied().zip(args.iter().cloned()).collect();
            rhs.substitute_vars(&subst)
        }
        _ => rhs.clone(),
    })
}

/// Collect the described members of a (possibly nested) union, flattening
/// member unions, optionals and union-valued aliases the way
/// `Combinator.union` does; any other member contributes its own
/// `render_describe` string.
fn describe_union_members(
    t: &RetainedParamType,
    index: &CoreIndex,
    depth: usize,
    out: &mut Vec<String>,
) {
    match t {
        RetainedParamType::Union(members) => {
            for m in members {
                describe_union_members(m, index, depth, out);
            }
        }
        RetainedParamType::Optional(inner) => {
            describe_union_members(inner, index, depth, out);
            out.push("nil".to_string());
        }
        RetainedParamType::Alias(name, args) if depth < 8 => {
            match expand_alias(name, args, index) {
                Some(expanded) => describe_union_members(&expanded, index, depth + 1, out),
                None => out.push("Dynamic[top]".to_string()),
            }
        }
        RetainedParamType::Bool => {
            out.push("true".to_string());
            out.push("false".to_string());
        }
        _ => out.push(render_describe(t, index, depth)),
    }
}

/// Drop every ROOT-position `::` (one not preceded by a name character) from
/// a written type form, leaving namespace separators (`A::B`) and anything
/// inside a quoted string / symbol literal untouched.
fn strip_root_colons(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut quote: Option<char> = None;
    let mut prev: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == q {
                quote = None;
            }
            prev = Some(c);
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
        } else if c == ':'
            && chars.peek() == Some(&':')
            && !prev.is_some_and(|p| p.is_alphanumeric() || p == '_')
        {
            chars.next();
            continue;
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Render a union of already-described member strings the way
/// `Type::Union#describe` does after `Combinator.union` normalisation: `bot`
/// members drop, `top` absorbs, survivors are describe-sorted and deduped, a
/// lone-member-plus-`nil` union collapses to `T?`, and the `true | false`
/// pair leads as `bool`.
fn union_describe(mut members: Vec<String>) -> String {
    if members.iter().any(|m| m == "top") {
        return "top".to_string();
    }
    members.retain(|m| m != "bot");
    members.sort();
    members.dedup();
    let bool_pair = members.iter().any(|m| m == "true") && members.iter().any(|m| m == "false");
    let non_nil: Vec<&String> = members.iter().filter(|m| m.as_str() != "nil").collect();
    if members.iter().any(|m| m == "nil") && non_nil.len() - usize::from(bool_pair) == 1 {
        let inner = if bool_pair { "bool" } else { non_nil[0].as_str() };
        return format!("{inner}?");
    }
    if bool_pair {
        let rest: Vec<&String> = members
            .iter()
            .filter(|m| m.as_str() != "true" && m.as_str() != "false")
            .collect();
        let mut out = vec!["bool"];
        out.extend(rest.iter().map(|m| m.as_str()));
        return out.join(" | ");
    }
    match members.len() {
        0 => "bot".to_string(),
        _ => members.join(" | "),
    }
}

/// The per-overload written-form label for a multi-overload mismatch: each
/// overload's param at the index rendered, uniq'd in first-seen order, `" | "`
/// joined (reference `overload_param_expected_label`, `check_rules.rb:3022`).
fn expected_label_multi(params: &[RetainedParamType]) -> String {
    let mut seen: Vec<String> = Vec::new();
    for p in params {
        let label = render_retained_param(p);
        if !seen.contains(&label) {
            seen.push(label);
        }
    }
    seen.join(" | ")
}

/// The parameter-side missing-class gate (reference `stub_typed_param?` /
/// `undefined_param_class?`, `check_rules.rb:2836-2857`, issue #661): when the
/// param's class name carries no definition anywhere — or is one of the
/// loader's SYNTHESIZED stubs minted to fill a dangling reference — a
/// rejection is the missing signature restated, not a finding, so the channel
/// declines. Only the arms a verdict can rest on are walked: union members, an
/// optional's inner type, an expanded alias — deliberately NOT type ARGUMENTS
/// (`Array[Missing]` still refutes on `Array` alone). `Other` leaves carry no
/// class head, so they answer false.
fn stub_typed_param(index: &CoreIndex, param: &RetainedParamType, depth: usize) -> bool {
    match param {
        RetainedParamType::Union(members) => {
            members.iter().any(|m| stub_typed_param(index, m, depth))
        }
        RetainedParamType::Optional(inner) => stub_typed_param(index, inner, depth),
        RetainedParamType::Alias(name, _) => {
            if depth >= 8 {
                return false;
            }
            match index.resolve_type_alias(name) {
                // `resolve_type_alias` borrows `index`; clone the small tag so
                // the recursive `&index` call does not alias the borrow.
                Some(rhs) => stub_typed_param(index, &rhs.clone(), depth + 1),
                None => false,
            }
        }
        RetainedParamType::ClassInstance(name, _)
        | RetainedParamType::Singleton(name) => {
            // The oracle resolves the written name to its absolute form and
            // consults `env.class_decls ∪ env.class_alias_decls`
            // (`undefined_param_class?` → `rbs_class_known?`). `knows_class` is
            // leaf-keyed, so a QUALIFIED head (`Outer::Inner`,
            // `Thread::Backtrace::Location`) must also consult the qualified
            // registry (rigor-rs#383). No leaf fallback: `Foo::Bar` missing
            // must decline even when a different `Bar` exists. Class-alias
            // heads reach here already resolved to their TARGET
            // (`class Aliased = Thread::Mutex` ⇒ `Thread::Mutex`,
            // rigor-rs#811), which is exactly the name the oracle renders.
            index.is_synthesized_stub(name)
                || !(index.knows_class(name) || index.knows_qualified_class(name))
        }
        RetainedParamType::Interface(..)
        | RetainedParamType::Variable(_)
        | RetainedParamType::Intersection(_)
        | RetainedParamType::Tuple(_)
        | RetainedParamType::Bool
        | RetainedParamType::Record(_)
        | RetainedParamType::Proc(_)
        | RetainedParamType::Literal(_)
        | RetainedParamType::Other(_) => false,
    }
}

/// Whether the argument type is a PURE `nil` (reference `nil_member?` applied to
/// the whole arg type: a `Constant nil` / `Nominal NilClass`, NOT a `T | nil`
/// union). A union-with-nil takes the non-nil translated-acceptance channel.
pub(crate) fn arg_is_pure_nil(
    interner: &Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    arg_ty: rigor_types::TypeId,
) -> bool {
    concrete_class_name(interner, index, source, arg_ty).as_deref() == Some("NilClass")
}

fn arg_is_dynamic_or_top(interner: &Interner, arg_ty: rigor_types::TypeId) -> bool {
    matches!(interner.get(arg_ty), Type::Dynamic(_) | Type::Top)
}

/// The single concrete RBS-known class an argument types to for the MULTI-overload
/// non-nil channel, or `None` (reference `single_concrete_arg_class?`,
/// `check_rules.rb:2120`): a union arg (deferred), a class/module object
/// (`Singleton`, special acceptance surface), or a non-RBS project class (its
/// duck-typed conversion protocol is invisible) all decline.
fn single_concrete_arg_class(
    interner: &Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    arg_ty: rigor_types::TypeId,
) -> Option<String> {
    if matches!(interner.get(arg_ty), Type::Union(_) | Type::Singleton(_)) {
        return None;
    }
    let class_name = concrete_class_name(interner, index, source, arg_ty)?;
    // `rbs_class_known?` (`class_decls ∪ class_alias_decls`) resolves the
    // written name absolutely — a qualified nominal (`Thread::Mutex`, a
    // project-sig `Outer::Inner`) counts too (rigor-rs#383).
    if !(index.knows_class(&class_name) || index.knows_qualified_class(&class_name)) {
        return None;
    }
    Some(class_name)
}

/// A translated parameter type for the single-overload acceptance walk
/// (reference `RbsTypeTranslator` → `Inference::Acceptance`, rigor-rs#812).
/// `Dynamic` and `Other` both admit every argument conservatively; only a
/// proven `no` from [`atm_accepts`] lets the channel fire.
#[derive(Clone, Debug)]
enum AtmParamType {
    Nominal(String, Vec<AtmParamType>),
    Singleton(String),
    Constant(rigor_types::Scalar),
    Tuple(Vec<AtmParamType>),
    HashShape(Vec<(rigor_types::ShapeKey, AtmParamType, bool)>),
    Union(Vec<AtmParamType>),
    Dynamic,
    Other,
}

/// An argument type in the same translated vocabulary, converted from the
/// interned [`Type`] carrier the typer produced.
#[derive(Clone, Debug)]
enum AtmArgType {
    Dynamic,
    Other,
    Nominal(String, Vec<AtmArgType>),
    Singleton(String),
    Constant(rigor_types::Scalar),
    Tuple(Vec<AtmArgType>),
    HashShape(Vec<(rigor_types::ShapeKey, AtmArgType, bool)>, bool),
    IntegerRange,
    Union(Vec<AtmArgType>),
    Refined(Box<AtmArgType>),
    Difference(Box<AtmArgType>),
}

fn translate_atm_param(
    param: &RetainedParamType,
    index: &CoreIndex,
    depth: usize,
) -> AtmParamType {
    match param {
        RetainedParamType::ClassInstance(name, args) => AtmParamType::Nominal(
            name.to_string(),
            args.iter()
                .map(|a| translate_atm_param(a, index, depth))
                .collect(),
        ),
        RetainedParamType::Alias(name, args) => {
            if depth >= 8 {
                return AtmParamType::Dynamic;
            }
            match expand_alias(name, args, index) {
                Some(expanded) => translate_atm_param(&expanded, index, depth + 1),
                None => AtmParamType::Dynamic,
            }
        }
        RetainedParamType::Interface(..) | RetainedParamType::Variable(_) => {
            AtmParamType::Dynamic
        }
        RetainedParamType::Union(members) => AtmParamType::Union(
            members
                .iter()
                .map(|m| translate_atm_param(m, index, depth))
                .collect(),
        ),
        RetainedParamType::Optional(inner) => AtmParamType::Union(vec![
            translate_atm_param(inner, index, depth),
            AtmParamType::Constant(rigor_types::Scalar::Nil),
        ]),
        RetainedParamType::Intersection(_) | RetainedParamType::Literal(_) => {
            AtmParamType::Other
        }
        RetainedParamType::Tuple(members) => AtmParamType::Tuple(
            members
                .iter()
                .map(|m| translate_atm_param(m, index, depth))
                .collect(),
        ),
        RetainedParamType::Bool => AtmParamType::Union(vec![
            AtmParamType::Constant(rigor_types::Scalar::Bool(true)),
            AtmParamType::Constant(rigor_types::Scalar::Bool(false)),
        ]),
        RetainedParamType::Singleton(name) => AtmParamType::Singleton(name.to_string()),
        RetainedParamType::Record(fields) => AtmParamType::HashShape(
            fields
                .iter()
                .map(|(k, t, opt)| {
                    (k.clone(), translate_atm_param(t, index, depth), *opt)
                })
                .collect(),
        ),
        RetainedParamType::Proc(_) => {
            AtmParamType::Nominal("Proc".to_string(), Vec::new())
        }
        // An interface, an unbound variable and every opaque `Other` leaf
        // translate to the reference translator's `Dynamic[top]` (or a shape
        // the port declines conservatively) and admit everything.
        RetainedParamType::Other(_) => AtmParamType::Dynamic,
    }
}

fn atm_class_name(
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    class: rigor_types::ClassId,
) -> Option<String> {
    index
        .class_name_for_id(class)
        .map(str::to_string)
        .or_else(|| source.class_name_for_id(class).map(str::to_string))
}

fn atm_arg_type(
    interner: &Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    ty: rigor_types::TypeId,
    depth: usize,
) -> AtmArgType {
    if depth >= 16 {
        return AtmArgType::Other;
    }
    match interner.get(ty) {
        Type::Dynamic(_) | Type::Top | Type::Bottom => AtmArgType::Dynamic,
        Type::Nominal { class, args } => match atm_class_name(index, source, *class) {
            Some(name) => AtmArgType::Nominal(
                name,
                args.iter()
                    .map(|a| atm_arg_type(interner, index, source, *a, depth + 1))
                    .collect(),
            ),
            None => AtmArgType::Other,
        },
        Type::Singleton(class) => match atm_class_name(index, source, *class) {
            Some(name) => AtmArgType::Singleton(name),
            None => AtmArgType::Other,
        },
        Type::Constant(scalar) => AtmArgType::Constant(scalar.clone()),
        Type::Tuple(elems) => AtmArgType::Tuple(
            elems
                .iter()
                .map(|e| atm_arg_type(interner, index, source, *e, depth + 1))
                .collect(),
        ),
        Type::HashShape(members, open) => AtmArgType::HashShape(
            members
                .iter()
                .map(|m| {
                    (
                        m.key.clone(),
                        atm_arg_type(interner, index, source, m.value, depth + 1),
                        m.optional,
                    )
                })
                .collect(),
            *open,
        ),
        Type::IntegerRange { .. } => AtmArgType::IntegerRange,
        Type::Union(members) => AtmArgType::Union(
            members
                .iter()
                .map(|m| atm_arg_type(interner, index, source, *m, depth + 1))
                .collect(),
        ),
        Type::Refined { base, .. } => AtmArgType::Refined(Box::new(atm_arg_type(
            interner,
            index,
            source,
            *base,
            depth + 1,
        ))),
        Type::Difference { base, .. } => AtmArgType::Difference(Box::new(atm_arg_type(
            interner,
            index,
            source,
            *base,
            depth + 1,
        ))),
        _ => AtmArgType::Other,
    }
}

/// Whether `param` accepts `arg` (reference `Inference::Acceptance.accepts` in
/// gradual mode, collapsed to "not proven `no`": a `maybe` accepts).
fn atm_accepts(index: &CoreIndex, param: &AtmParamType, arg: &AtmArgType) -> bool {
    // `accepts` checks the OTHER side's combinators first: a union argument is
    // rejected iff ANY member is rejected.
    match arg {
        AtmArgType::Dynamic | AtmArgType::Other => return true,
        AtmArgType::Union(members) => {
            return members
                .iter()
                .all(|m| atm_accepts(index, param, m));
        }
        _ => {}
    }
    match param {
        AtmParamType::Dynamic | AtmParamType::Other => true,
        AtmParamType::Union(members) => members
            .iter()
            .any(|m| atm_accepts(index, m, arg)),
        AtmParamType::Nominal(name, args) => {
            atm_nominal_accepts(index, name, args, arg)
        }
        AtmParamType::Singleton(name) => atm_singleton_accepts(index, name, arg),
        AtmParamType::Constant(scalar) => atm_constant_accepts(scalar, arg),
        AtmParamType::Tuple(elems) => atm_tuple_accepts(index, elems, arg),
        AtmParamType::HashShape(fields) => {
            atm_hash_shape_accepts(index, fields, arg)
        }
    }
}

fn atm_nominal_accepts(
    index: &CoreIndex,
    name: &str,
    args: &[AtmParamType],
    arg: &AtmArgType,
) -> bool {
    match arg {
        AtmArgType::Constant(scalar) => {
            let Some(arg_class) = scalar.constant_class_name() else {
                return true;
            };
            if !index.param_name_accepts_arg_class(name, arg_class) {
                return false;
            }
            if args.is_empty() {
                return true;
            }
            // Issue #833 (`accepts_range_constant_type_arg`): a
            // `Constant<Range>` pins its endpoints, so a `Range[T]` parameter
            // is refuted when an endpoint is rejected by `T`.
            if let rigor_types::Scalar::Range(range) = scalar {
                if args.len() == 1 {
                    let endpoints: Vec<&rigor_types::Scalar> =
                        [range.begin(), range.end()].into_iter().flatten().collect();
                    if endpoints.is_empty() {
                        return true;
                    }
                    for endpoint in endpoints {
                        if !atm_accepts(
                            index,
                            &args[0],
                            &AtmArgType::Constant(endpoint.clone()),
                        ) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        AtmArgType::Nominal(other_name, other_args) => {
            if !index.param_name_accepts_arg_class(name, other_name) {
                return false;
            }
            let projected = project_nominal_args(name, args, other_name, other_args);
            let other_args: &[AtmArgType] = projected.as_deref().unwrap_or(other_args);
            if args.is_empty() || other_args.is_empty() {
                return true;
            }
            if args.len() != other_args.len() {
                return false;
            }
            args.iter()
                .zip(other_args)
                .all(|(p, a)| atm_accepts(index, p, a))
        }
        AtmArgType::Tuple(elems) => {
            let projected = if elems.is_empty() {
                AtmArgType::Nominal("Array".to_string(), Vec::new())
            } else {
                AtmArgType::Nominal(
                    "Array".to_string(),
                    vec![AtmArgType::Union(elems.clone())],
                )
            };
            atm_nominal_accepts(index, name, args, &projected)
        }
        AtmArgType::HashShape(members, _) => {
            let projected = project_hash_shape(members);
            atm_nominal_accepts(index, name, args, &projected)
        }
        AtmArgType::IntegerRange => {
            if !args.is_empty() {
                return false;
            }
            matches!(
                strip_root(name),
                "Integer" | "Numeric" | "Comparable" | "Object" | "BasicObject"
            )
        }
        AtmArgType::Singleton(_) => matches!(
            strip_root(name),
            "Module" | "Class" | "Object" | "Kernel" | "BasicObject"
        ),
        AtmArgType::Refined(base) | AtmArgType::Difference(base) => {
            atm_nominal_accepts(index, name, args, base)
        }
        AtmArgType::Dynamic | AtmArgType::Other | AtmArgType::Union(_) => true,
    }
}

fn atm_singleton_accepts(index: &CoreIndex, name: &str, arg: &AtmArgType) -> bool {
    match arg {
        AtmArgType::Singleton(other) => index.param_name_accepts_arg_class(name, other),
        _ => false,
    }
}

fn atm_constant_accepts(scalar: &rigor_types::Scalar, arg: &AtmArgType) -> bool {
    match arg {
        AtmArgType::Constant(other) => scalar == other,
        AtmArgType::Nominal(name, args) if args.is_empty() => matches!(
            (scalar, strip_root(name)),
            (rigor_types::Scalar::Bool(true), "TrueClass")
                | (rigor_types::Scalar::Bool(false), "FalseClass")
                | (rigor_types::Scalar::Nil, "NilClass")
        ),
        _ => false,
    }
}

fn atm_tuple_accepts(
    index: &CoreIndex,
    elems: &[AtmParamType],
    arg: &AtmArgType,
) -> bool {
    match arg {
        AtmArgType::Tuple(other_elems) => {
            elems.len() == other_elems.len()
                && elems
                    .iter()
                    .zip(other_elems)
                    .all(|(p, a)| atm_accepts(index, p, a))
        }
        AtmArgType::Nominal(name, args) if strip_root(name) == "Array" => {
            if let Some(element) = args.first() {
                let members: Vec<&AtmArgType> = match element {
                    AtmArgType::Union(ms) => ms.iter().collect(),
                    other => vec![other],
                };
                for formal in elems {
                    if members
                        .iter()
                        .all(|m| !atm_accepts(index, formal, m))
                    {
                        return false;
                    }
                }
            }
            true
        }
        AtmArgType::Difference(base) => atm_tuple_accepts(index, elems, base),
        _ => false,
    }
}

fn hash_is_gradual(args: &[AtmArgType]) -> bool {
    if args.is_empty() {
        return true;
    }
    args.iter().any(|a| match a {
        AtmArgType::Dynamic => true,
        AtmArgType::Union(ms) => ms
            .iter()
            .any(|m| matches!(m, AtmArgType::Dynamic)),
        _ => false,
    })
}

fn shape_key_to_scalar(key: &rigor_types::ShapeKey) -> Option<rigor_types::Scalar> {
    use rigor_types::ShapeKey;
    Some(match key {
        ShapeKey::Sym(s) => rigor_types::Scalar::Sym(s.clone()),
        ShapeKey::Str(s) => rigor_types::Scalar::Str(s.clone()),
        ShapeKey::BrokenStr(b) => rigor_types::Scalar::BrokenStr(b.clone()),
        ShapeKey::Int(n) => rigor_types::Scalar::Int(*n),
        ShapeKey::BigInt(d) => rigor_types::Scalar::BigInt(d.clone()),
        ShapeKey::Float(bits) => {
            rigor_types::Scalar::Float(f64::from_bits(*bits))
        }
        ShapeKey::Bool(b) => rigor_types::Scalar::Bool(*b),
        ShapeKey::Nil => rigor_types::Scalar::Nil,
        ShapeKey::Other => return None,
    })
}

/// Re-read an argument-side carrier as a parameter-side one, for the one
/// reversed query the reference makes (`key_type.accepts(Constant[key])` in
/// `gradual_hash_verdict`). Shapes with no parameter twin stay conservative.
fn atm_arg_as_param(arg: &AtmArgType, depth: usize) -> AtmParamType {
    if depth >= 16 {
        return AtmParamType::Other;
    }
    match arg {
        AtmArgType::Dynamic | AtmArgType::Other | AtmArgType::IntegerRange => {
            AtmParamType::Dynamic
        }
        AtmArgType::Nominal(name, args) => AtmParamType::Nominal(
            name.clone(),
            args.iter()
                .map(|a| atm_arg_as_param(a, depth + 1))
                .collect(),
        ),
        AtmArgType::Singleton(name) => AtmParamType::Singleton(name.clone()),
        AtmArgType::Constant(scalar) => AtmParamType::Constant(scalar.clone()),
        AtmArgType::Tuple(elems) => AtmParamType::Tuple(
            elems
                .iter()
                .map(|e| atm_arg_as_param(e, depth + 1))
                .collect(),
        ),
        AtmArgType::HashShape(members, _) => AtmParamType::HashShape(
            members
                .iter()
                .map(|(k, v, opt)| {
                    (k.clone(), atm_arg_as_param(v, depth + 1), *opt)
                })
                .collect(),
        ),
        AtmArgType::Union(members) => AtmParamType::Union(
            members
                .iter()
                .map(|m| atm_arg_as_param(m, depth + 1))
                .collect(),
        ),
        AtmArgType::Refined(base) | AtmArgType::Difference(base) => {
            atm_arg_as_param(base, depth + 1)
        }
    }
}

fn project_hash_shape(
    members: &[(rigor_types::ShapeKey, AtmArgType, bool)],
) -> AtmArgType {
    if members.is_empty() {
        return AtmArgType::Nominal("Hash".to_string(), Vec::new());
    }
    let mut keys = Vec::with_capacity(members.len());
    let mut values = Vec::with_capacity(members.len());
    for (key, value, _) in members {
        let Some(scalar) = shape_key_to_scalar(key) else {
            return AtmArgType::Other;
        };
        keys.push(AtmArgType::Constant(scalar));
        values.push(value.clone());
    }
    let key_type = if keys.len() == 1 {
        keys.pop().expect("one key")
    } else {
        AtmArgType::Union(keys)
    };
    let value_type = if values.len() == 1 {
        values.pop().expect("one value")
    } else {
        AtmArgType::Union(values)
    };
    AtmArgType::Nominal("Hash".to_string(), vec![key_type, value_type])
}

fn project_nominal_args(
    param_name: &str,
    param_args: &[AtmParamType],
    other_name: &str,
    other_args: &[AtmArgType],
) -> Option<Vec<AtmArgType>> {
    if param_args.len() == other_args.len()
        || param_args.is_empty()
        || other_args.is_empty()
    {
        return None;
    }
    if strip_root(param_name) == "Enumerable"
        && strip_root(other_name) == "Hash"
        && param_args.len() == 1
        && other_args.len() == 2
    {
        return Some(vec![AtmArgType::Tuple(other_args.to_vec())]);
    }
    if strip_root(param_name) == "Enumerator"
        && strip_root(other_name) == "Enumerator::ArithmeticSequence"
        && param_args.len() == 2
        && other_args.len() == 1
    {
        return Some(vec![other_args[0].clone(), AtmArgType::Dynamic]);
    }
    None
}

fn atm_hash_shape_accepts(
    index: &CoreIndex,
    fields: &[(rigor_types::ShapeKey, AtmParamType, bool)],
    arg: &AtmArgType,
) -> bool {
    match arg {
        AtmArgType::HashShape(other_fields, _other_open) => {
            for (key, _, optional) in fields {
                if !*optional {
                    let Some((_, _, other_optional)) = other_fields
                        .iter()
                        .find(|(other_key, _, _)| other_key == key)
                    else {
                        return false;
                    };
                    if *other_optional {
                        return false;
                    }
                }
            }
            for (other_key, _, _) in other_fields {
                if !fields.iter().any(|(key, _, _)| key == other_key) {
                    return false;
                }
            }
            for (key, formal, _) in fields {
                if let Some((_, actual, _)) = other_fields
                    .iter()
                    .find(|(other_key, _, _)| other_key == key)
                {
                    if !atm_accepts(index, formal, actual) {
                        return false;
                    }
                }
            }
            true
        }
        AtmArgType::Nominal(name, args)
            if strip_root(name) == "Hash" && hash_is_gradual(args) =>
        {
            if let Some(key_type) = args.first() {
                if !hash_is_gradual(std::slice::from_ref(key_type)) {
                    for (key, _, optional) in fields {
                        if *optional {
                            continue;
                        }
                        let Some(scalar) = shape_key_to_scalar(key) else {
                            continue;
                        };
                        if !atm_accepts(
                            index,
                            &atm_arg_as_param(key_type, 0),
                            &AtmArgType::Constant(scalar),
                        ) {
                            return false;
                        }
                    }
                }
            }
            if let Some(value_type) = args.get(1) {
                if !hash_is_gradual(std::slice::from_ref(value_type)) {
                    let members: Vec<&AtmArgType> = match value_type {
                        AtmArgType::Union(ms) => ms.iter().collect(),
                        other => vec![other],
                    };
                    for (_, formal, optional) in fields {
                        if *optional {
                            continue;
                        }
                        if members
                            .iter()
                            .all(|m| !atm_accepts(index, formal, m))
                        {
                            return false;
                        }
                    }
                }
            }
            true
        }
        AtmArgType::Difference(base) => {
            atm_hash_shape_accepts(index, fields, base)
        }
        _ => false,
    }
}

fn admits_class_objects(param: &AtmParamType) -> bool {
    match param {
        AtmParamType::Singleton(_) => true,
        AtmParamType::Union(members) => members.iter().any(admits_class_objects),
        _ => false,
    }
}

fn is_class_or_module_nominal(arg: &AtmArgType) -> bool {
    matches!(
        arg,
        AtmArgType::Nominal(name, args)
            if args.is_empty() && matches!(strip_root(name), "Class" | "Module")
    )
}

fn atm_param_rejects(index: &CoreIndex, param: &AtmParamType, arg: &AtmArgType) -> bool {
    if atm_accepts(index, param, arg) {
        return false;
    }
    if !admits_class_objects(param) {
        return true;
    }
    // Issue #2855 (`rejects_beyond_class_objects?`): an unparameterised
    // `Class` / `Module` nominal against a `singleton(X)`-admitting param is a
    // class object whose identity inference was lost — withhold that member.
    let members: Vec<&AtmArgType> = match arg {
        AtmArgType::Union(ms) => ms.iter().collect(),
        other => vec![other],
    };
    let rest: Vec<AtmArgType> = members
        .iter()
        .filter(|m| !is_class_or_module_nominal(m))
        .map(|m| (*m).clone())
        .collect();
    if rest.len() == members.len() {
        return true;
    }
    if rest.is_empty() {
        return false;
    }
    let rest_arg = if rest.len() == 1 {
        rest[0].clone()
    } else {
        AtmArgType::Union(rest)
    };
    !atm_accepts(index, param, &rest_arg)
}

/// Whether a FAITHFUL parameter provably rejects the (non-nil) argument type —
/// the single-overload non-nil channel's acceptance (reference
/// `translate_param_type` → `Inference::Acceptance.accepts` →
/// `argument_genuinely_mismatches?`, rigor-rs#812). The parameter translates
/// through alias expansion, `Optional`/`bool` unions, tuples, records, procs
/// and `singleton(C)`, and the argument keeps its generic arguments, tuple /
/// record structure and static range endpoints so covariance and endpoint
/// refutation are decided on the translated pair.
fn faithful_param_rejects_arg(
    interner: &Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    arg_ty: rigor_types::TypeId,
    param: &RetainedParamType,
) -> bool {
    let translated = translate_atm_param(param, index, 0);
    let arg = atm_arg_type(interner, index, source, arg_ty, 0);
    atm_param_rejects(index, &translated, &arg)
}

/// One resolved argument-type mismatch: the argument node to anchor on, the
/// rendered `expected` label, and the argument's `TypeId` for the `got` render.
struct AtmMismatch {
    arg: NodeId,
    /// The declared RBS parameter name (single-overload channel only — the
    /// multi-overload channel matches the reference's `name: nil`, no prefix).
    param_name: Option<&'static str>,
    expected: String,
    actual: rigor_types::TypeId,
}

/// The single-overload channel (reference `first_argument_mismatch` /
/// `single_argument_mismatch`): per positional arg with a matching param, a pure
/// `nil` arg the param rejects (alias-aware `param_admits_nil`) OR a non-nil arg
/// a FAITHFUL param provably rejects OR (issue #1522, upstream #3597) a
/// non-nil arg a project-authored interface parameter refuses.
#[allow(clippy::too_many_arguments)]
fn single_overload_mismatch(
    ov: &OverloadSignature,
    method: &str,
    args: &[NodeId],
    ast: &LoweredAst,
    scoped: &ScopedEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    regions: &[(usize, usize, RefineRegion)],
) -> Option<AtmMismatch> {
    if !argument_check_eligible(ov) {
        return None;
    }
    let params: Vec<&RetainedParamType> = ov
        .required_positionals
        .iter()
        .chain(ov.optional_positionals.iter())
        .collect();
    let names: Vec<Option<&'static str>> = ov
        .required_positional_names
        .iter()
        .chain(ov.optional_positional_names.iter())
        .copied()
        .collect();

    for (i, &arg) in args.iter().enumerate() {
        let Some(param) = params.get(i) else {
            continue; // arity mismatch is the wrong-arity rule's concern.
        };
        // `stub_typed_param?` — a param naming an undefined (or synthesized-
        // stub) class can never justify a verdict on it; decline the arg.
        if stub_typed_param(index, param, 0) {
            continue;
        }
        let param_name = names.get(i).copied().flatten();
        // `argument_scope(arg)`: each argument types from the scope it was
        // ENTERED from (rigor-rs#136) — a later arg's env still sees the
        // earlier args' effects, the first arg's does not.
        let arg_env = scoped.at(ast, typer, ast.get(arg).span(), arg, interner);
        let arg_ty = typer.type_of(ast, arg, &arg_env, interner);

        if arg_is_pure_nil(interner, index, source, arg_ty) {
            if index.param_admits_nil(param) {
                continue;
            }
            return Some(AtmMismatch {
                arg,
                param_name,
                expected: render_retained_param(param),
                actual: arg_ty,
            });
        }

        if arg_is_dynamic_or_top(interner, arg_ty) {
            continue;
        }
        if is_faithful_param(param)
            && faithful_param_rejects_arg(interner, index, source, arg_ty, param)
        {
            return Some(AtmMismatch {
                arg,
                param_name,
                // The reference labels this channel with the TRANSLATED param
                // type's `describe(:short)` (`expected: param_type`), so a
                // generic param renders `Hash[Dynamic[top], Integer]`, not the
                // written `Hash[E, Integer]`.
                expected: render_describe(param, index, 0),
                actual: arg_ty,
            });
        }
        if !is_coerce_dispatch_method(method) {
            if let Some(mismatch) = interface_param_mismatch(
                param, param_name, arg, &arg_env, arg_ty, ast, typer, interner, index, source,
                regions,
            ) {
                return Some(mismatch);
            }
        }
    }
    None
}

/// Whether the written parameter type names an interface and every interface
/// it names is project-authored (reference `project_interfaces_only`, #3597):
/// `Some(true)` for a project interface alone, optional or as a union member
/// (with non-interface members ignored), `Some(false)` when it names a
/// non-project interface, `None` when it names no interface at all. An alias
/// is not expanded — a parameter written as one (`string`, `int`) is #3591's.
fn project_interfaces_only(index: &CoreIndex, t: &RetainedParamType) -> Option<bool> {
    match t {
        RetainedParamType::Interface(name, _) => Some(index.project_authored_interface(name)),
        RetainedParamType::Optional(inner) => project_interfaces_only(index, inner),
        RetainedParamType::Union(members) => {
            let mut found = None;
            for member in members {
                match project_interfaces_only(index, member) {
                    Some(false) => return Some(false),
                    Some(true) => found = Some(true),
                    None => {}
                }
            }
            found
        }
        _ => None,
    }
}

/// The reference `without_nil`: `T?` as `T`, and a union without its `nil`
/// member (recursively). The nil member is retained as `Other("nil")` by
/// [`retained_param_type`].
fn without_nil(t: &RetainedParamType) -> RetainedParamType {
    match t {
        RetainedParamType::Optional(inner) => without_nil(inner),
        RetainedParamType::Union(members) => RetainedParamType::Union(
            members
                .iter()
                .filter(|m| !matches!(m, RetainedParamType::Other(s) if s == "nil"))
                .map(without_nil)
                .collect(),
        ),
        _ => t.clone(),
    }
}

/// Whether `t` names an interface, directly or through a union, optional or
/// alias expansion — the multi-overload parameters routed through the
/// site-aware `reports_call?` predicate. Every other parameter shape keeps the
/// existing class-name acceptance walk.
fn mentions_interface(index: &CoreIndex, t: &RetainedParamType, depth: usize) -> bool {
    match t {
        RetainedParamType::Interface(..) => true,
        RetainedParamType::Optional(inner) => mentions_interface(index, inner, depth),
        RetainedParamType::Union(members) => {
            members.iter().any(|m| mentions_interface(index, m, depth))
        }
        RetainedParamType::Alias(name, args) if depth < 8 => expand_alias(name, args, index)
            .is_some_and(|expanded| mentions_interface(index, &expanded, depth + 1)),
        _ => false,
    }
}

/// One argument site for the interface acceptance walk: the argument node,
/// its type, the environment it is read from, and the per-file refinement
/// regions the synthetic `reports_call?` question consults.
struct InterfaceSite<'a, 'i> {
    ast: &'a LoweredAst,
    arg: NodeId,
    arg_env: &'a rigor_infer::TypeEnv,
    arg_ty: rigor_types::TypeId,
    typer: &'a Typer<'i>,
    interner: &'a mut Interner,
    index: &'a CoreIndex,
    source: &'a rigor_infer::SourceIndex,
    regions: &'a [(usize, usize, RefineRegion)],
}

impl InterfaceSite<'_, '_> {
    /// The reference `rbs_type_accepts_arg?` (#3597): an interface refuses the
    /// argument only when `call.undefined-method` would itself report one of
    /// the interface's methods called on it here; a class instance keeps the
    /// translated acceptance walk; a union accepts when any member accepts; an
    /// alias expands; every other shape admits conservatively.
    fn accepts(&mut self, param: &RetainedParamType) -> bool {
        match param {
            RetainedParamType::Union(members) => members.iter().any(|m| self.accepts(m)),
            RetainedParamType::Alias(name, args) => match expand_alias(name, args, self.index) {
                Some(expanded) => self.accepts(&expanded),
                None => true,
            },
            RetainedParamType::ClassInstance(..) => !faithful_param_rejects_arg(
                &*self.interner,
                self.index,
                self.source,
                self.arg_ty,
                param,
            ),
            RetainedParamType::Interface(name, _) => self.interface_accepts(name),
            _ => true,
        }
    }

    /// The reference `interface_accepts_arg?`: the interface's flattened
    /// required methods; an unresolvable or empty interface admits. Accepts
    /// when no method would be reported by `call.undefined-method`.
    fn interface_accepts(&mut self, name: &str) -> bool {
        let methods: Vec<&'static str> = self
            .index
            .interface_methods(name)
            .unwrap_or(&[])
            .to_vec();
        if methods.is_empty() {
            return true;
        }
        for method in methods {
            if crate::reports_call(
                self.ast,
                self.arg,
                method,
                self.arg_env,
                self.typer,
                self.interner,
                self.index,
                self.regions,
            ) {
                return false;
            }
        }
        true
    }
}

/// The reference `interface_param_mismatch` (#3597) — the single-overload
/// non-nil channel for a parameter written as a project-authored interface,
/// alone, optional or in a union (not an alias). Asked after the faithful
/// acceptance walk; a pure `nil` argument is the nil channel's. The expected
/// label is the written parameter type (`overload_param_expected_label([param])`).
#[allow(clippy::too_many_arguments)]
fn interface_param_mismatch(
    param: &RetainedParamType,
    param_name: Option<&'static str>,
    arg: NodeId,
    arg_env: &rigor_infer::TypeEnv,
    arg_ty: rigor_types::TypeId,
    ast: &LoweredAst,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    regions: &[(usize, usize, RefineRegion)],
) -> Option<AtmMismatch> {
    if project_interfaces_only(index, param) != Some(true) {
        return None;
    }
    if stub_typed_param(index, param, 0) {
        return None;
    }
    if arg_is_pure_nil(interner, index, source, arg_ty) {
        return None;
    }
    // `non_nil_arg_overload_mismatch` with one checked parameter: a union,
    // class object or class no RBS declares declines outright.
    single_concrete_arg_class(interner, index, source, arg_ty)?;
    let checked = without_nil(param);
    let mut site = InterfaceSite {
        ast,
        arg,
        arg_env,
        arg_ty,
        typer,
        interner,
        index,
        source,
        regions,
    };
    if site.accepts(&checked) {
        return None;
    }
    Some(AtmMismatch {
        arg,
        param_name,
        expected: render_retained_param(param),
        actual: arg_ty,
    })
}

/// The multi-overload channel (reference `multi_overload_argument_mismatch`,
/// `check_rules.rb:2003`): ALL overloads eligible; per positional index with a
/// param on EVERY overload, a pure `nil` arg NO overload admits (nil channel), or
/// — on a non-coerce method — a single-concrete-class arg NO overload accepts
/// (non-nil channel).
#[allow(clippy::too_many_arguments)]
fn multi_overload_mismatch(
    overloads: &[OverloadSignature],
    method: &str,
    args: &[NodeId],
    ast: &LoweredAst,
    scoped: &ScopedEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    regions: &[(usize, usize, RefineRegion)],
) -> Option<AtmMismatch> {
    if !overloads.iter().all(argument_check_eligible) {
        return None;
    }
    let coerce = is_coerce_dispatch_method(method);

    for (i, &arg) in args.iter().enumerate() {
        // The param at index `i` on EVERY overload; `None` if any overload lacks
        // one (arity divergence — the wrong-arity rule's concern). Each is
        // bounds-substituted at collection — the reference's
        // `resolve_param_bounds` (`check_rules.rb:2805`) applies ONLY here; the
        // single-overload channel walks the raw param.
        let params: Option<Vec<RetainedParamType>> = overloads
            .iter()
            .map(|ov| {
                ov.required_positionals
                    .iter()
                    .chain(ov.optional_positionals.iter())
                    .nth(i)
                    .map(|p| p.substitute_vars(&ov.type_param_bounds))
            })
            .collect();
        let Some(params) = params else {
            continue;
        };
        // `checkable_overload_params`: ANY overload's param at this index naming
        // an undefined / synthesized-stub class unseats the every-overload
        // premise — decline the whole position.
        if params.iter().any(|p| stub_typed_param(index, p, 0)) {
            continue;
        }

        // `argument_scope(arg)`: the scope the argument was entered from.
        let arg_env = scoped.at(ast, typer, ast.get(arg).span(), arg, interner);
        let arg_ty = typer.type_of(ast, arg, &arg_env, interner);

        if arg_is_pure_nil(interner, index, source, arg_ty) {
            if params.iter().any(|p| index.param_admits_nil(p)) {
                continue;
            }
            return Some(AtmMismatch {
                arg,
                param_name: None, // multi-overload: the reference sets name: nil
                expected: expected_label_multi(&params),
                actual: arg_ty,
            });
        } else if !coerce {
            let Some(class_name) = single_concrete_arg_class(interner, index, source, arg_ty)
            else {
                continue;
            };
            // `param_accepts_arg_class?` -> `rbs_type_accepts_arg?`: the
            // interface arm goes through the same `reports_call?` predicate as
            // the single-overload channel (#3597), so its exemptions apply
            // here too (project `def`s, `method_missing`, refinements, …).
            // Parameters that name no interface keep the existing class-name
            // acceptance walk unchanged.
            let mut accepted = false;
            {
                let mut site = InterfaceSite {
                    ast,
                    arg,
                    arg_env: &arg_env,
                    arg_ty,
                    typer,
                    interner,
                    index,
                    source,
                    regions,
                };
                for param in &params {
                    let accepts = if mentions_interface(index, param, 0) {
                        site.accepts(param)
                    } else {
                        index.param_accepts_arg_class(param, &class_name)
                    };
                    if accepts {
                        accepted = true;
                        break;
                    }
                }
            }
            if accepted {
                continue;
            }
            return Some(AtmMismatch {
                arg,
                param_name: None, // multi-overload: the reference sets name: nil
                expected: expected_label_multi(&params),
                actual: arg_ty,
            });
        }
    }
    None
}

/// `call.argument-type-mismatch` for a single receiver-bearing call. Reference
/// `argument_type_diagnostic` (`check_rules.rb:1943`), ported at the class-name
/// level. Gates (zero-FP envelope):
/// - skip the universal-equality methods and any non-plain-positional call;
/// - the receiver must resolve to a concrete class the RBS index models (an
///   instance) OR a `Singleton` class object, and the method must carry retained
///   RBS overloads (so undefined-method / non-RBS methods are the other rules'
///   concern — this never double-fires with undefined-method);
/// - unlike undefined-method / wrong-arity, this does NOT skip when the project
///   also `def`s the method: the RBS sig is the authoritative parameter contract
///   (reference `check_rules.rb:1955`);
/// - each argument types from the scope it was entered from (reference
///   `argument_scope`, rigor-rs#136): `f(b.unshift("s"), b.first)` types the
///   second arg against the scope the first left, while the first arg still
///   sees the call's entry scope.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_argument_type_mismatch(
    ast: &LoweredAst,
    receiver: rigor_parse::NodeId,
    method: &str,
    args: &[rigor_parse::NodeId],
    args_all_plain: bool,
    message_span: (usize, usize),
    scoped: &ScopedEnv,
    typer: &Typer,
    interner: &mut Interner,
    index: &CoreIndex,
    regions: &[(usize, usize, RefineRegion)],
) -> Option<Diagnostic> {
    if is_universal_equality_method(method) {
        return None;
    }
    if !args_all_plain {
        return None;
    }
    if args.is_empty() {
        return None;
    }

    let source = typer.source();
    let call_env = scoped.at(ast, typer, message_span, receiver, interner);
    let recv_ty = typer.type_of(ast, receiver, &call_env, interner);

    // Resolve `(class_name, overloads)` for INSTANCE or SINGLETON (class-method)
    // dispatch. The overloads are cloned so no `index` borrow lingers across the
    // per-arg `param_admits_nil` / `param_accepts_arg_class` consultations.
    let (class_name, overloads): (String, Vec<OverloadSignature>) =
        if let Type::Singleton(class) = interner.get(recv_ty) {
            let class = *class;
            let name = source
                .class_name_for_id(class)
                .or_else(|| index.class_name_for_id(class))?;
            // Upstream #1456 `unauthoritative_inherited_signature?`: on an open
            // receiver only a signature the class DECLARES itself is trusted.
            if unbounded_receiver_surface(index, source, name)
                && !index.singleton_declared_own(name, method)
            {
                return None;
            }
            let ov = if is_qualified(name) {
                index.qualified_singleton_method_overloads(name, method)?
            } else {
                index.singleton_method_overloads(name, method)?
            };
            (name.to_string(), ov)
        } else {
            let name = concrete_class_name(interner, index, source, recv_ty)?;
            let qualified = is_qualified(&name);
            if !(index.knows_class(&name) || (qualified && index.knows_qualified_class(&name))) {
                return None;
            }
            if unbounded_receiver_surface(index, source, &name)
                && index
                    .declaring_ancestor(&name, method)
                    .is_none_or(|owner| strip_root(owner) != strip_root(&name))
            {
                return None;
            }
            let ov = if qualified {
                index.qualified_method_overloads(&name, method)?
            } else {
                index.method_overloads(&name, method)?
            };
            (name, ov.to_vec())
        };
    if source.inline_rbs_declined(&class_name, method)
        || source.inline_rbs_declined(strip_root(&class_name), method)
    {
        return None;
    }
    if overloads.is_empty() {
        return None;
    }

    let mismatch = if overloads.len() == 1 {
        single_overload_mismatch(
            &overloads[0], method, args, ast, scoped, typer, interner, index, source, regions,
        )
    } else {
        multi_overload_mismatch(
            &overloads, method, args, ast, scoped, typer, interner, index, source, regions,
        )
    }?;

    // A parenthesised argument lowers to its inner node. The reference's
    // `ParenthesesNode` anchors on the `(`, so the harness column is the
    // recorded parens span, not the inner expression (rigor-rs#1395).
    let (start, end) = ast
        .paren_span(mismatch.arg)
        .unwrap_or_else(|| ast.get(mismatch.arg).span());
    let actual = render_receiver(interner, index, source, mismatch.actual);
    // Reference `build_argument_type_diagnostic` (`check_rules.rb:2322`): a
    // single-overload mismatch names the parameter (``parameter `str' of `m' on
    // C``); the multi-overload channel (name nil) renders the bare method label.
    let method_label = format!("`{method}' on {class_name}");
    let parameter_label = match mismatch.param_name {
        Some(name) => format!("parameter `{name}' of {method_label}"),
        None => method_label,
    };
    let message = format!(
        "argument type mismatch at {parameter_label}: expected {}, got {actual}",
        mismatch.expected
    );
    let severity = catalog(CALL_ARGUMENT_TYPE_MISMATCH)
        .map(|e| e.default_severity)
        .unwrap_or(Severity::Error);

    Some(Diagnostic {
        rule_id: CALL_ARGUMENT_TYPE_MISMATCH,
        start_offset: start,
        end_offset: end,
        message,
        severity,
        source_family: "builtin",
        receiver_type: Some(class_name.clone()),
receiver_classes: Some(vec![class_name]),
        method_name: Some(method.to_string()),
        project_definition_site: None,
    })
}

/// The reference's `unbounded_receiver_surface?` as
/// `unauthoritative_inherited_signature?` asks it: an open receiver, a
/// project-only reopen of a Ruby library class, or a SYNTHESIZED stub (a
/// name project `sig/` only references, `synthesized_stub_receiver?`). On
/// such a receiver only a signature the class declares itself is trusted.
/// The stub arm became reachable for namespaced receivers with #817 (a
/// Ruby-only `App::Config` referenced from `sig/` read `Object#open`).
fn unbounded_receiver_surface(
    index: &CoreIndex,
    source: &rigor_infer::SourceIndex,
    name: &str,
) -> bool {
    crate::call_receiver::open_receiver(index, name)
        || source.ruby_library_reopen(index, name)
        || index.is_synthesized_stub(strip_root(name))
}

/// rigor-rs#817: a namespaced receiver name (`A::X`). The short-key overload
/// tables key it by its leaf, merged with every same-leaf class, so its
/// signatures are read from the qualified registry instead.
fn is_qualified(name: &str) -> bool {
    strip_root(name).contains("::")
}

/// A class name without its root `::` (reference `strip_root`).
fn strip_root(name: &str) -> &str {
    name.strip_prefix("::").unwrap_or(name)
}
