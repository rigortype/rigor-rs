//! Expression typing: [`Typer::type_of`], the dispatch-by-node-variant core
//! (ADR-0023), with the statement/branch value types, `.new` typing, tuple
//! and hash-shape projection folds, implicit-self calls, and the shape-key and
//! literal-set helpers they share.

use rigor_parse::{
    Compound, ConstWriteHashKey, ConstWriteLiteral, FileKey, LoweredAst, Node, NodeId,
    StatementsKind,
};
use rigor_types::{ClassId, Interner, Scalar, ShapeKey, ShapeMember, Type, TypeId};

use crate::{kernel_fold, ConstLit, DefKind, TypeEnv, Typer};

/// The value-pinned scalar key a hash-literal key NODE carries, or `None` when
/// the key is dynamic (a computed expression, an interpolated string, a
/// constant, a local, …). A faithful port of the reference `static_hash_key`:
/// the accepted set is Symbol / String / Integer / Float / true / false / nil
/// (`HashShape::ALLOWED_KEY_CLASSES`). Floats key by raw bits so `1.0` == `1.00`
/// while `1` (an `Int`) stays a distinct key.
fn static_shape_key_of_node(node: &Node) -> Option<ShapeKey> {
    match node {
        Node::SymbolLit { raw, .. } => Some(ShapeKey::Sym(raw.clone())),
        Node::StringLit { broken: Some(bytes), .. } => Some(ShapeKey::BrokenStr(bytes.to_vec())),
        Node::StringLit { value, .. } => Some(ShapeKey::Str(value.clone())),
        Node::IntegerLit { value: Some(v), .. } => Some(ShapeKey::Int(*v)),
        Node::IntegerLit { digits: Some(d), .. } => Some(ShapeKey::BigInt(d.clone())),
        Node::IntegerLit { value: None, digits: None, .. } => None,
        Node::FloatLit { value, .. } => Some(ShapeKey::Float(value.to_bits())),
        Node::TrueLit { .. } => Some(ShapeKey::Bool(true)),
        Node::FalseLit { .. } => Some(ShapeKey::Bool(false)),
        Node::NilLit { .. } => Some(ShapeKey::Nil),
        _ => None,
    }
}

/// The [`ShapeKey`] a value-pinned [`Scalar`] denotes when used as a hash key.
/// Every scalar except `Range` is a valid `HashShape` key (the reference's
/// `ALLOWED_KEY_CLASSES`), so this is total over that set — used by the
/// projection tier to resolve a `Constant`-typed argument to a lookup key and
/// by `invert` to key on a member's value.
pub(crate) fn scalar_to_shape_key(s: &Scalar) -> Option<ShapeKey> {
    Some(match s {
        Scalar::Sym(v) => ShapeKey::Sym(v.clone()),
        Scalar::Str(v) => ShapeKey::Str(v.clone()),
        Scalar::BrokenStr(v) => ShapeKey::BrokenStr(v.clone()),
        Scalar::Int(v) => ShapeKey::Int(*v),
        Scalar::BigInt(v) => ShapeKey::BigInt(v.clone()),
        Scalar::Float(f) => ShapeKey::Float(f.to_bits()),
        Scalar::Bool(b) => ShapeKey::Bool(*b),
        Scalar::Nil => ShapeKey::Nil,
        // A Range / Regexp / opaque constant is not a HashShape key
        // (`HashShape::ALLOWED_KEY_CLASSES`).
        Scalar::Range(_) | Scalar::Regexp(_) | Scalar::Opaque(_) => return None,
    })
}

/// Whether any `when` condition of `case` can shrink the subject on its
/// falsey edge, so that the clauses together could exhaust it (upstream
/// #3446, `Narrowing.case_when_types`). A String literal has no rule there
/// (the clause is unread), a Regexp's falsey edge is `falsey_acc` unchanged,
/// and a String range takes `CaseLiterals.class_fallback`, which keeps
/// `falsey_acc` too: a `case` made only of those never exhausts its
/// subject, whatever the subject is, and keeps its `nil` arm. Any other
/// condition — a class, `nil` / `true` / `false`, an Integer or Symbol
/// literal, an Integer range, or a form this does not recognise — counts as
/// one that can (PR #1406 review, B-1).
pub(crate) fn case_conditions_can_narrow(ast: &LoweredAst, case: NodeId) -> bool {
    let Node::Case { branches, .. } = ast.get(case) else {
        return true;
    };
    let string = |id: NodeId| {
        matches!(ast.get(id), Node::StringLit { .. } | Node::InterpolatedString { .. })
    };
    let inert = |id: NodeId| match ast.get(id) {
        Node::StringLit { .. } | Node::InterpolatedString { .. } | Node::RegexpLit { .. } => true,
        Node::Range { left, right, .. } => {
            (left.is_some() || right.is_some())
                && left.is_none_or(string)
                && right.is_none_or(string)
        }
        _ => false,
    };
    branches.iter().any(|&branch| match ast.get(branch) {
        Node::When { conditions, .. } => conditions.iter().any(|&c| !inert(c)),
        _ => true,
    })
}

/// The [`Scalar`] a [`ShapeKey`] denotes — the inverse of [`scalar_to_shape_key`],
/// used by `HashShape#invert` to turn an original key back into a `Constant`
/// value. `None` for the `Other` fallback (never built from a literal), so a
/// projection that reaches it declines.
pub(crate) fn shape_key_to_scalar(k: &ShapeKey) -> Option<Scalar> {
    Some(match k {
        ShapeKey::Sym(v) => Scalar::Sym(v.clone()),
        ShapeKey::Str(v) => Scalar::Str(v.clone()),
        ShapeKey::BrokenStr(v) => Scalar::BrokenStr(v.clone()),
        ShapeKey::Int(v) => Scalar::Int(*v),
        ShapeKey::BigInt(v) => Scalar::BigInt(v.clone()),
        ShapeKey::Float(bits) => Scalar::Float(f64::from_bits(*bits)),
        ShapeKey::Bool(b) => Scalar::Bool(*b),
        ShapeKey::Nil => Scalar::Nil,
        ShapeKey::Other => return None,
    })
}

/// Ruby `Regexp.new(pattern, opts)` option normalization. Integer flags are
/// masked to Ruby's option bits (`0x37` = IGNORECASE|EXTENDED|MULTILINE|
/// FIXEDENCODING|NOENCODING); a String is an option-letter list over `imx`;
/// `true`/`false`/`nil` are 1/0/0; every other constant is truthy → 1.
fn regexp_options(opt: &Scalar) -> Option<i64> {
    // Ruby converts the Integer option through C `int`; out-of-i32 values
    // raise `RangeError`, which the reference's `Regexp.new` rescue turns
    // into a `Nominal[Regexp]` decline.
    let in_c_int = |n: i64| {
        if (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&n) {
            Some(n & 0x37)
        } else {
            None
        }
    };
    Some(match opt {
        Scalar::Int(n) => in_c_int(*n)?,
        Scalar::BigInt(d) => in_c_int(d.parse::<i64>().ok()?)?,
        Scalar::Str(s) => {
            let mut bits = 0i64;
            for ch in s.chars() {
                bits |= match ch {
                    'i' => 1,
                    'm' => 4,
                    'x' => 2,
                    _ => return None,
                };
            }
            bits
        }
        Scalar::Bool(true) => 1,
        Scalar::Bool(false) | Scalar::Nil => 0,
        _ => 1,
    })
}

/// Best-effort check whether `Regexp.new(pattern)` would compile `pattern`
/// rather than raise `RegexpError`. Rejects unbalanced groups/classes,
/// dangling escapes, a quantifier with no target, invalid `{m,n}` ranges
/// (`m > n`), the invalid group prefixes Ruby refuses (`(?P<…>`), and the
/// `\k`/`\g` named-backreference/subexpression family until capture names
/// are tracked. It is deliberately approximate: some Ruby-valid constructs
/// (e.g. the absent operator `(?~a)`, a group name with a space) decline to
/// `Nominal[Regexp]`, and some exotic invalid shapes still pass — residual
/// approximations disclosed in the PR body, mirroring the reference's
/// `Regexp.new` rescue-to-Nominal behavior for the recognised cases.
fn ruby_regexp_valid(src: &str) -> bool {
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut paren = 0i32;
    let mut in_class = false;
    let mut class_start = 0usize;
    let mut expect_atom = true;
    while i < len {
        let c = chars[i];
        if in_class {
            if c == '\\' {
                if i + 1 >= len {
                    return false;
                }
                if matches!(chars[i + 1], 'k' | 'g') {
                    return false;
                }
                i += 2;
                continue;
            }
            if c == ']' && i > class_start {
                in_class = false;
                expect_atom = false;
            }
            i += 1;
            continue;
        }
        match c {
            '\\' => {
                if i + 1 >= len {
                    return false;
                }
                if matches!(chars[i + 1], 'k' | 'g') {
                    return false;
                }
                i += 2;
                expect_atom = false;
            }
            '[' => {
                in_class = true;
                class_start = i + 1;
                if class_start < len && chars[class_start] == '^' {
                    class_start += 1;
                }
                if class_start < len && chars[class_start] == ']' {
                    class_start += 1;
                }
                i += 1;
            }
            '(' => {
                paren += 1;
                i += 1;
                if i < len && chars[i] == '?' {
                    if i + 1 >= len {
                        return false;
                    }
                    match chars[i + 1] {
                        ':' | '=' | '!' | '>' => i += 2,
                        '<' => {
                            if i + 2 < len && (chars[i + 2] == '=' || chars[i + 2] == '!') {
                                i += 3;
                            } else {
                                let mut j = i + 2;
                                let start = j;
                                while j < len && chars[j] != '>' {
                                    if !(chars[j].is_alphanumeric() || chars[j] == '_') {
                                        return false;
                                    }
                                    j += 1;
                                }
                                if j >= len || j == start {
                                    return false;
                                }
                                i = j + 1;
                            }
                        }
                        '\'' => {
                            let mut j = i + 2;
                            let start = j;
                            while j < len && chars[j] != '\'' {
                                if !(chars[j].is_alphanumeric() || chars[j] == '_') {
                                    return false;
                                }
                                j += 1;
                            }
                            if j >= len || j == start {
                                return false;
                            }
                            i = j + 1;
                        }
                        '#' => {
                            let mut j = i + 2;
                            while j < len && chars[j] != ')' {
                                j += 1;
                            }
                            if j >= len {
                                return false;
                            }
                            paren -= 1;
                            i = j + 1;
                        }
                        'i' | 'm' | 'x' | '-' => {
                            let mut j = i + 1;
                            let mut dash = false;
                            while j < len && matches!(chars[j], 'i' | 'm' | 'x' | '-') {
                                if chars[j] == '-' {
                                    if dash {
                                        return false;
                                    }
                                    dash = true;
                                }
                                j += 1;
                            }
                            if j >= len {
                                return false;
                            }
                            if chars[j] == ':' {
                                i = j + 1;
                            } else if chars[j] == ')' {
                                paren -= 1;
                                i = j + 1;
                            } else {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                }
                expect_atom = true;
            }
            ')' => {
                if paren == 0 {
                    return false;
                }
                paren -= 1;
                i += 1;
                expect_atom = false;
            }
            '*' | '+' | '?' => {
                if expect_atom {
                    return false;
                }
                i += 1;
                if i < len && (chars[i] == '?' || chars[i] == '+') {
                    i += 1;
                }
                expect_atom = true;
            }
            '|' => {
                i += 1;
                expect_atom = true;
            }
            '{' => {
                let mut j = i + 1;
                let min_start = j;
                while j < len && chars[j].is_ascii_digit() {
                    j += 1;
                }
                if j > min_start {
                    let min: u64 = match chars[min_start..j]
                        .iter()
                        .collect::<String>()
                        .parse()
                    {
                        Ok(v) => v,
                        Err(_) => return false,
                    };
                    let mut max: Option<u64> = None;
                    let mut k = j;
                    if k < len && chars[k] == ',' {
                        k += 1;
                        let max_start = k;
                        while k < len && chars[k].is_ascii_digit() {
                            k += 1;
                        }
                        if k > max_start {
                            max = match chars[max_start..k]
                                .iter()
                                .collect::<String>()
                                .parse()
                            {
                                Ok(v) => Some(v),
                                Err(_) => return false,
                            };
                        }
                    }
                    if k < len && chars[k] == '}' {
                        if max.is_some_and(|mx| min > mx) || expect_atom {
                            return false;
                        }
                        i = k + 1;
                        expect_atom = true;
                        continue;
                    }
                }
                i += 1;
                expect_atom = false;
            }
            _ => {
                i += 1;
                expect_atom = false;
            }
        }
    }
    paren == 0 && !in_class
}

/// A light plausibility check for the pinned `Date.new` / `DateTime.new`
/// arguments the reference actually constructs (an invalid Ruby constructor
/// raises and the reference rescues to `Nominal[Date]` / `Nominal[DateTime]`).
/// Only all-Integer argument lists lift: a String in a calendar/time slot
/// (`Date.new("2020-01-01")`, `Date.new(2020, "1", 1)`) raises `TypeError` in
/// Ruby and must decline so the RBS tier reports its argument-type-mismatch
/// and no always-truthy row is invented. `Date` accepts 1..=4 args and
/// `DateTime` 1..=8; the Y/M/D calendar date must exist and `DateTime`'s
/// hour/min/sec must be in range. Out-of-range normalized forms (e.g. Ruby
/// accepting hour 24) decline too — coverage-loss direction, never an FP.
fn plausible_date_constructor(class: &str, scalars: &[Scalar]) -> bool {
    let max_arity = if class == "Date" { 4 } else { 8 };
    if scalars.is_empty() || scalars.len() > max_arity {
        return false;
    }
    let Some(ints) = scalars
        .iter()
        .map(|s| match s {
            Scalar::Int(n) => Some(*n),
            _ => None,
        })
        .collect::<Option<Vec<i64>>>()
    else {
        return false;
    };
    let Some(&year) = ints.first() else {
        return false;
    };
    let Some(&month) = ints.get(1) else {
        return true;
    };
    let Some(&day) = ints.get(2) else {
        return (1..=12).contains(&month);
    };
    if !(1..=12).contains(&month) {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if !(1..=max_day).contains(&day) {
        return false;
    }
    if class == "DateTime" {
        if let Some(&hour) = ints.get(3) {
            if !(0..=23).contains(&hour) {
                return false;
            }
        }
        if let Some(&min) = ints.get(4) {
            if !(0..=59).contains(&min) {
                return false;
            }
        }
        if let Some(&sec) = ints.get(5) {
            if !(0..=59).contains(&sec) {
                return false;
            }
        }
    }
    true
}

/// Constants whose `.new`/`.define` returns a CLASS, not a plain instance of the
/// named class: `Struct.new(...)` and `Data.define(...)` build an anonymous
/// SUBCLASS; `Class.new` builds a `Class`. Their result must NOT be typed as an
/// instance of the receiver — doing so would witness a chained class-method call
/// (e.g. the second `.new` in `Struct.new(:a).new(1)`) falsely absent. We can't
/// model the anonymous class, so the result stays Dynamic (silent).
const CLASS_RETURNING_NEW: &[&str] = &["Struct", "Data", "Class"];

/// The largest env an env-sensitive `Node::Call` memoizes under
/// (rigor-rs#658): the entry's snapshot build and per-lookup compare are
/// O(env), so a deep chain inside a big method env keeps the uncached
/// path — a chain that large inside a large env is the rare shape, and
/// the bound caps what a small-env file pays per call site.
const ENV_TYPE_MEMO_MAX: usize = 32;

impl<'i> Typer<'i> {
    /// C5: re-intern a harvested [`ConstLit`] against the local interner into the
    /// SAME carrier the Typer builds for the equivalent inline literal — a scalar
    /// → `Constant`, an array → `Tuple`, a static-keyed hash → `HashShape`, a
    /// static range → `Constant<Range>`. This is what makes a literal-constant
    /// diagnostic render identically to the reference's value-pinned receiver.
    fn intern_const_lit(&self, lit: &ConstLit, interner: &mut Interner) -> TypeId {
        match lit {
            ConstLit::Scalar(s) => interner.intern(Type::Constant(s.clone())),
            ConstLit::Tuple(elems) => {
                let ids: Vec<TypeId> =
                    elems.iter().map(|l| self.intern_const_lit(l, interner)).collect();
                interner.intern(Type::Tuple(ids))
            }
            ConstLit::Hash(members) => {
                let ms: Vec<ShapeMember> = members
                    .iter()
                    .map(|(key, l)| ShapeMember {
                        key: key.clone(),
                        value: self.intern_const_lit(l, interner),
                        optional: false,
                    })
                    .collect();
                interner.intern(Type::HashShape(ms, false))
            }
            // A static range carries its endpoints as `Constant<Range>`, the
            // same carrier the inline literal produces.
            ConstLit::Range(range) => {
                interner.intern(Type::Constant(Scalar::Range(range.clone())))
            }
            // Slice B: a partially-literal container. `nominal_or_untyped`
            // yields `Nominal { args: [] }` — the projection-inert carrier (see
            // the `ConstLit::BareArray` docs); it degrades to Dynamic when the
            // class is unregistered, which is silent.
            ConstLit::BareArray => self.nominal_or_untyped("Array", interner),
            ConstLit::BareHash => self.nominal_or_untyped("Hash", interner),
            // Mutation widening's nominal carriers (`String`,
            // `Array[Dynamic[top]]`, `Hash[Dynamic[top], Dynamic[top]]`).
            ConstLit::Nominal { class, args } => {
                let ids: Vec<TypeId> =
                    args.iter().map(|arg| self.intern_const_lit(arg, interner)).collect();
                match self.index.class_id(class) {
                    Some(class_id) => interner.intern(Type::Nominal { class: class_id, args: ids }),
                    None => interner.untyped(),
                }
            }
            ConstLit::Untyped => interner.untyped(),
            ConstLit::Union(members) => {
                let ids: Vec<TypeId> =
                    members.iter().map(|member| self.intern_const_lit(member, interner)).collect();
                rigor_types::Algebra::union(interner, &ids)
            }
            // Issue #540 (`fc3b8b42`) — a literal shape the file itself mutates.
            // `Type::Combinator.dynamic(literal)` in the reference: the class
            // survives for dispatch, the SHAPE stops licensing the negative
            // rules (a `Dynamic[Tuple]` projects to nothing, so `if LN[0]` no
            // longer folds to a truthy constant).
            ConstLit::Widened(inner) => {
                let t = self.intern_const_lit(inner, interner);
                interner.intern(Type::Dynamic(t))
            }
        }
    }

    /// Reference `ExpressionTyper#type_of_range` (`expression_typer.rb:1359`):
    /// a Range literal whose endpoints are both static (a literal, or an
    /// endpoint expression that types to a pinned Integer / Float / String,
    /// with a missing endpoint counting as static nil) folds to
    /// `Constant<Range>`; Ruby's `Range.new` rejecting an incompatible pair
    /// (`1.."a"`) declines that fold. Otherwise the endpoint element types
    /// derive `Nominal[Range, [T]]` (bare `Range` when neither endpoint
    /// contributes a typable shape).
    pub(crate) fn type_of_range(
        &self,
        ast: &LoweredAst,
        left: Option<NodeId>,
        right: Option<NodeId>,
        exclude_end: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let left_static = self.static_range_endpoint(ast, left, env, interner);
        let right_static = self.static_range_endpoint(ast, right, env, interner);
        if let (Some(left_value), Some(right_value)) = (left_static, right_static) {
            if let Some(range) =
                rigor_types::RangeScalar::new(left_value, right_value, exclude_end)
            {
                return interner.intern(Type::Constant(Scalar::Range(range)));
            }
        }
        let mut endpoints = Vec::new();
        for endpoint in [left, right].into_iter().flatten() {
            let ty = self.range_endpoint_element_type(ast, endpoint, env, interner);
            if !matches!(interner.get(ty), Type::Dynamic(_) | Type::Top) {
                endpoints.push(ty);
            }
        }
        if endpoints.is_empty() {
            return self.nominal_or_untyped("Range", interner);
        }
        let element = rigor_types::Algebra::union(interner, &endpoints);
        self.nominal_args(interner, "Range", vec![element])
            .unwrap_or_else(|| interner.untyped())
    }

    /// Reference `static_range_endpoint` (`expression_typer.rb:1427`): a
    /// missing endpoint is static nil; any present endpoint is static when its
    /// evaluated type is a `Constant` carrying an Integer / Float / String
    /// (literal nodes reach the same answer through `type_of`). `None` when
    /// the endpoint is not statically pinned.
    fn static_range_endpoint(
        &self,
        ast: &LoweredAst,
        endpoint: Option<NodeId>,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Option<Scalar>> {
        let Some(id) = endpoint else {
            return Some(None);
        };
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty) {
            Type::Constant(
                s @ (Scalar::Int(_)
                | Scalar::BigInt(_)
                | Scalar::Float(_)
                | Scalar::Str(_)
                | Scalar::BrokenStr(_)),
            ) => Some(Some(s.clone())),
            _ => None,
        }
    }

    /// Reference `range_endpoint_element_type` (`expression_typer.rb:1391`):
    /// lift a `Constant` endpoint to its class nominal (nil contributes
    /// nothing), an `IntegerRange` to `Integer`, and keep any other typed
    /// endpoint shape as-is.
    fn range_endpoint_element_type(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty).clone() {
            Type::Constant(Scalar::Nil) => interner.untyped(),
            Type::Constant(s) => {
                self.nominal_or_untyped(crate::folding::scalar_class(&s), interner)
            }
            Type::IntegerRange { .. } => self.nominal_or_untyped("Integer", interner),
            Type::FloatRange(_) => self.nominal_or_untyped("Float", interner),
            _ => ty,
        }
    }

    /// Type an owned-AST node against the current `env`, interning carriers into
    /// `interner`. Pure dispatch by node variant (ADR-0023): never mutates the
    /// AST, only reads `env`.
    ///
    /// - `StringLit` -> `Constant["..."]`
    /// - `IntegerLit` -> `Constant[n]`
    /// - `LocalVariableRead` -> the env binding, else `Dynamic[top]`
    /// - `Call { receiver: Some(r), method, .. }` -> the dispatch cascade below
    /// - anything else -> `Dynamic[top]` (`Interner::untyped`)
    ///
    /// Returning `untyped` (rather than guessing) on an unknown is the
    /// load-bearing behaviour that keeps downstream rules zero-false-positive
    /// (ADR-0023 tier-5).
    pub fn type_of(&self, ast: &LoweredAst, id: NodeId, env: &TypeEnv, interner: &mut Interner) -> TypeId {
        let overrides = self.operand_type_overrides.borrow();
        if let Some(ty) = overrides.as_ref().and_then(|types| types.get(&id)) {
            return *ty;
        }
        let has_overrides = overrides.is_some();
        drop(overrides);
        if has_overrides {
            return self.type_of_uncached(ast, id, env, interner);
        }
        // rigor-rs#424 — a `Call` whose subtree reads no env types the same
        // under every env, so its answer memoizes per (ast, dead set):
        // without it each call site of a deep chain (`2 ** 2 ** …`,
        // `1 + 1 + …`, `x.a.a…`) re-types its remaining suffix, quadratic
        // per site and cubic over the arg-reach fanout.
        // rigor-rs#910 — while an in-source constant rvalue is typing, the
        // memo is bypassed on BOTH sides: a stored post-settle answer (typed
        // with the typed-constant rung live) would leak into a scope the
        // reference builds without the table, and a fresh answer computed
        // under the flag must not be served to a post-settle reader either.
        if matches!(ast.get(id), Node::Call { .. }) && self.const_rvalue_typing.get() == 0 {
            if !self
                .reach_index(ast)
                .env_sensitive_within(ast.get(id).span())
            {
                let ty = self.type_of_memo(ast, id, |s| {
                    let tid = s.type_of_uncached(ast, id, env, interner);
                    let ty = interner.get(tid);
                    (ty.clone(), type_is_interner_free(ty, interner))
                });
                return interner.intern(ty);
            }
            // rigor-rs#658 — an env-sensitive call memoizes against the
            // env fingerprint + snapshot instead: every `check_env_at`
            // replay of a mutator chain (`v.push(1).push(1).…`, N links)
            // re-typed the whole remaining suffix without it, O(N²)
            // `type_call` levels — with it each site pays one fresh level.
            // The snapshot+compare is O(env), so a bound keeps a large
            // method env from paying it per call site; beyond it the call
            // types uncached, exactly as env-sensitive calls always have.
            //
            // Every carrier stores here (the `true` flag): the entry is
            // scoped to this interner by uid, so embedded `TypeId`s are
            // re-interned under the same arena on a hit — no
            // cross-interner translation (rigor-rs#427: a block chain's
            // answers are deep `Tuple`s, and requiring interner-freedom
            // here kept every such chain unmemoized — and with a block
            // call then typing its receiver twice, unmemoized work DOUBLED
            // per link: exponential in the chain).
            if env.len() <= ENV_TYPE_MEMO_MAX {
                let interner_id = interner.uid();
                let ty = self.type_of_env_memo(ast, id, env, interner_id, |s| {
                    let tid = s.type_of_uncached(ast, id, env, interner);
                    (interner.get(tid).clone(), true)
                });
                return interner.intern(ty);
            }
        }
        self.type_of_uncached(ast, id, env, interner)
    }

    pub(crate) fn type_of_with_operand_types(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        operand_types: &std::collections::HashMap<NodeId, TypeId>,
        interner: &mut Interner,
    ) -> TypeId {
        let prior = self
            .operand_type_overrides
            .replace(Some(operand_types.clone()));
        let ty = self.type_of(ast, id, env, interner);
        self.operand_type_overrides.replace(prior);
        ty
    }

    /// Scope-aware value typing for the two nodes whose v0.5.1 rule asks the
    /// certainty gate: `Logical` (dead-operand side) and `AttrWrite`
    /// (compound attribute write). The threaded `Scope` supplies the
    /// optimistic-origin marks the gate reads; every other node delegates to
    /// the ordinary [`Self::type_of`].
    pub(crate) fn type_of_scoped(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        scope: &crate::Scope,
        operand_types: Option<&std::collections::HashMap<NodeId, TypeId>>,
        interner: &mut Interner,
    ) -> TypeId {
        match ast.get(id) {
            Node::Logical {
                left,
                right,
                is_and,
                ..
            } => self.logical_value_type(
                ast,
                *left,
                *right,
                *is_and,
                env,
                Some(scope),
                operand_types,
                interner,
            ),
            Node::AttrWrite {
                receiver: Some(receiver),
                read_name,
                compound,
                value,
                safe_nav,
                ..
            } => self.attr_write_value_type(
                ast,
                id,
                *receiver,
                read_name,
                compound,
                *value,
                *safe_nav,
                env,
                Some(scope),
                interner,
            ),
            _ => match operand_types {
                Some(types) if !types.is_empty() => {
                    self.type_of_with_operand_types(ast, id, env, types, interner)
                }
                _ => self.type_of(ast, id, env, interner),
            },
        }
    }

    fn type_of_operand(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        operand_types: Option<&std::collections::HashMap<NodeId, TypeId>>,
        interner: &mut Interner,
    ) -> TypeId {
        if let Some(ty) = operand_types.and_then(|types| types.get(&id)) {
            return *ty;
        }
        self.type_of(ast, id, env, interner)
    }

    #[allow(clippy::too_many_arguments)]
    fn logical_value_type(
        &self,
        ast: &LoweredAst,
        left: NodeId,
        right: NodeId,
        is_and: bool,
        env: &TypeEnv,
        scope: Option<&crate::Scope>,
        operand_types: Option<&std::collections::HashMap<NodeId, TypeId>>,
        interner: &mut Interner,
    ) -> TypeId {
        let lt = self.type_of_operand(ast, left, env, operand_types, interner);
        let rt = self.type_of_operand(ast, right, env, operand_types, interner);
        let skipped = if is_and {
            self.narrow_falsey(lt, interner)
        } else {
            self.narrow_truthy(lt, interner)
        };
        if self.stmt_never_completes(ast, right) {
            return skipped;
        }
        match self.dead_operand_side(ast, left, lt, is_and, env, scope, interner) {
            Some(crate::certainty_gate::DeadOperandSide::Left) => skipped,
            Some(crate::certainty_gate::DeadOperandSide::Right) => rt,
            None => self.union_members(vec![skipped, rt], interner),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dead_operand_side(
        &self,
        ast: &LoweredAst,
        left: NodeId,
        left_type: TypeId,
        is_and: bool,
        env: &TypeEnv,
        scope: Option<&crate::Scope>,
        interner: &mut Interner,
    ) -> Option<crate::certainty_gate::DeadOperandSide> {
        let side = crate::certainty_gate::operand_side_by_type(
            is_and,
            left_type,
            self,
            interner,
        )?;
        match scope {
            Some(scope) => {
                if crate::certainty_gate::doubtful(
                    ast,
                    left,
                    scope,
                    crate::certainty_gate::DeclinesOn::AnyDoubt,
                    self,
                    interner,
                ) {
                    return None;
                }
            }
            None => {
                if self.subtree_has_optimistic_call(ast, left) {
                    return None;
                }
            }
        }
        if !self.dead_operand_proven(ast, left, left_type, env, scope, interner) {
            return None;
        }
        Some(side)
    }

    fn dead_operand_proven(
        &self,
        ast: &LoweredAst,
        left: NodeId,
        left_type: TypeId,
        env: &TypeEnv,
        scope: Option<&crate::Scope>,
        interner: &mut Interner,
    ) -> bool {
        if matches!(interner.get(left_type), Type::Constant(_)) {
            return true;
        }
        if crate::certainty_gate::bare_variable_read(ast, left) {
            return false;
        }
        self.proof_carrying_call(ast, left, env, scope, interner)
    }

    fn proof_carrying_call(
        &self,
        ast: &LoweredAst,
        node: NodeId,
        env: &TypeEnv,
        scope: Option<&crate::Scope>,
        interner: &mut Interner,
    ) -> bool {
        let Some(mut current) = crate::certainty_gate::unwrap_value_node(ast, node) else {
            return false;
        };
        let Node::Call {
            receiver: Some(receiver),
            method,
            has_block,
            ..
        } = ast.get(current).clone()
        else {
            return false;
        };
        if crate::certainty_gate::setter_call_name(&method)
            || matches!(method.as_str(), "fetch" | "store")
            || (has_block && matches!(method.as_str(), "delete" | "class_eval" | "module_exec"))
        {
            return false;
        }
        let receiver_type = match scope {
            Some(scope) => crate::narrowing::type_of_in_scope(
                ast, self, receiver, scope, interner,
            ),
            None => self.type_of(ast, receiver, env, interner),
        };
        let Some((class_name, singleton)) =
            crate::certainty_gate::receiver_class_and_side(self, interner, receiver_type)
        else {
            return false;
        };
        if singleton && method == "new" {
            return false;
        }
        if !crate::certainty_gate::declared_call_on(self, &class_name, singleton, &method) {
            return false;
        }
        loop {
            let Node::Call {
                receiver,
                method,
                safe_nav,
                ..
            } = ast.get(current).clone()
            else {
                break;
            };
            if scope.is_none() && self.optimistic_call_cause(ast, current).is_some() {
                return false;
            }
            let Some(receiver) = receiver else {
                return false;
            };
            if safe_nav {
                return false;
            }
            if crate::certainty_gate::nil_answers_for_proof(self, &method) {
                return false;
            }
            let Some(next) = crate::certainty_gate::unwrap_value_node(ast, receiver) else {
                return false;
            };
            current = next;
        }
        !crate::certainty_gate::container_or_write_node(ast, current)
    }

    fn subtree_has_optimistic_call(&self, ast: &LoweredAst, node: NodeId) -> bool {
        if matches!(ast.get(node), Node::Call { .. })
            && self.optimistic_call_cause(ast, node).is_some()
        {
            return true;
        }
        crate::evaluator::children_of(ast.get(node))
            .into_iter()
            .any(|child| self.subtree_has_optimistic_call(ast, child))
    }

    #[allow(clippy::too_many_arguments)]
    fn attr_write_value_type(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        receiver: NodeId,
        read_name: &str,
        compound: &Compound,
        value: NodeId,
        safe_nav: bool,
        env: &TypeEnv,
        scope: Option<&crate::Scope>,
        interner: &mut Interner,
    ) -> TypeId {
        // rigor-rs#499: `&&=` reads its current as a user-facing call,
        // so the nilable String lookup declines (`s.index &&= 1`): the
        // flat `Integer` the write-value read keeps collapses under
        // `narrow_falsey` to `1`, where the oracle keeps
        // `Integer | nil` and stays silent downstream. `||=` keeps the
        // write-value read (#178): `narrow_truthy` is sound on it.
        let current = if matches!(compound, Compound::And) {
            self.type_call(
                ast,
                receiver,
                read_name,
                &[],
                true,
                false,
                false,
                false,
                &[],
                false,
                env,
                interner,
                None,
            )
        } else {
            self.type_call_for_write_value(ast, receiver, read_name, &[], env, interner)
        };
        let rhs = self.type_of(ast, value, env, interner);
        let doubtful = match scope {
            Some(scope) => crate::certainty_gate::doubtful(
                ast,
                id,
                scope,
                crate::certainty_gate::DeclinesOn::AnyDoubt,
                self,
                interner,
            ),
            None => self.subtree_has_optimistic_call(ast, id),
        };
        let result = match compound {
            Compound::Or => {
                if matches!(interner.get(current), Type::Constant(_))
                    && crate::narrowing::narrow_falsey_is_bottom(
                        Some(self),
                        interner,
                        current,
                    )
                    && !doubtful
                {
                    self.narrow_truthy(current, interner)
                } else {
                    let truthy = self.narrow_truthy(current, interner);
                    rigor_types::Algebra::join(interner, truthy, rhs)
                }
            }
            Compound::And => {
                if matches!(interner.get(current), Type::Constant(_)) && !doubtful {
                    if crate::narrowing::narrow_falsey_is_bottom(
                        Some(self),
                        interner,
                        current,
                    ) {
                        rhs
                    } else if crate::narrowing::narrow_truthy_is_bottom(
                        Some(self),
                        interner,
                        current,
                    ) {
                        self.narrow_falsey(current, interner)
                    } else {
                        let falsey = self.narrow_falsey(current, interner);
                        rigor_types::Algebra::join(interner, falsey, rhs)
                    }
                } else {
                    let falsey = self.narrow_falsey(current, interner);
                    rigor_types::Algebra::join(interner, falsey, rhs)
                }
            }
            Compound::Op(_) => interner.untyped(),
        };
        // `recv&.attr ||= v` — `with_compound_write_safe_nav`
        // (`expression_typer.rb:2102`): the `&.` skips the whole write
        // on a nil receiver, so `nil` unions into the result
        // unconditionally (rigor-rs#862 — same nil-arm drop as
        // `x&.m`).
        if safe_nav {
            let nil_ty = interner.intern(Type::Constant(Scalar::Nil));
            return rigor_types::Algebra::join(interner, result, nil_ty);
        }
        result
    }

    fn type_of_uncached(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        if !matches!(ast.get(id), Node::Call { .. }) {
            return self.type_of_dispatch(ast, id, env, interner);
        }
        let prior = self.optimistic_call_flag.replace(false);
        let ty = self.type_of_dispatch(ast, id, env, interner);
        let optimistic = self.optimistic_call_flag.replace(prior);
        if optimistic {
            self.optimistic_calls.borrow_mut().insert(
                (ast.uid() as usize, id),
                crate::optimistic_origin::OptimisticCause::ImplicitlyReturnsNil,
            );
        }
        ty
    }

    fn type_of_dispatch(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        match ast.get(id) {
            Node::StringLit { value, broken, .. } => {
                interner.intern(Type::Constant(Scalar::string_lit(value, broken.as_deref())))
            }
            // An interpolated string / heredoc (`"a#{x}b"`) is always a `String`
            // instance regardless of the interpolated values, so type it as a
            // bare `String` Nominal — a typo'd / non-core method on it (e.g.
            // `.squish`, `.constantize`) then resolves against the real String
            // RBS and is witnessed, matching the reference.
            Node::InterpolatedString { parts, .. } => {
                // An adjacent literal concat `"a" "b"` lowers as an
                // interpolated string whose every part is a StringLit; the
                // reference answers the `literal-string` carrier the port does
                // not model, so decline to `untyped` rather than mis-type it
                // `String` (an FP source: `("a" "b" << "c").zork` and
                // `("a" "b").concat("c").zork` both fired `for String` —
                // rigor-rs#489).
                let adjacent_literal_concat = !parts.is_empty()
                    && parts
                        .iter()
                        .all(|p| matches!(ast.get(*p), Node::StringLit { .. }));
                if adjacent_literal_concat {
                    interner.untyped()
                } else {
                    self.nominal_or_untyped("String", interner)
                }
            }
            // An interpolated symbol (`:"a#{x}b"`) is always a `Symbol`
            // instance regardless of the interpolated values — a structural
            // twin of `InterpolatedString` above, differing only in the
            // nominal type name, so it never mis-types as a `String`.
            Node::InterpolatedSymbol { .. } => self.nominal_or_untyped("Symbol", interner),
            Node::IntegerLit { value: Some(value), .. } => {
                interner.intern(Type::Constant(Scalar::Int(*value)))
            }
            // A Bignum pins its exact decimal spelling (`Scalar::BigInt`) —
            // the reference's `Constant[99999999999999999999]` — so witnesses
            // render the literal (rigor-rs#194). Arithmetic folds decline it
            // (no i64), the zero-FP-safe side. A `digits: None` bigint keeps
            // the pre-pin nominal answer.
            Node::IntegerLit { digits: Some(digits), .. } => {
                interner.intern(Type::Constant(Scalar::BigInt(digits.clone())))
            }
            Node::IntegerLit { value: None, .. } => self.nominal_or_untyped("Integer", interner),
            Node::FloatLit { value, .. } => {
                interner.intern(Type::Constant(Scalar::Float(*value)))
            }
            Node::Range { left, right, exclude_end, .. } => {
                let (left, right, exclude_end) = (*left, *right, *exclude_end);
                self.type_of_range(ast, left, right, exclude_end, env, interner)
            }
            Node::SymbolLit { raw, .. } => {
                interner.intern(Type::Constant(Scalar::Sym(raw.clone())))
            }
            Node::NilLit { .. } => interner.intern(Type::Constant(Scalar::Nil)),
            // A `def` expression evaluates to its method name as a Symbol —
            // `def y = 1` is `:y`, `def self.t` / `def obj.t` are `:t`, so
            // `def x; def y = 1; end` returns `:y` (and under a branch
            // `(:y | nil)`). A `class << self` body evaluates to its LAST
            // statement's type (reference `type_of_class_or_module`), `nil`
            // when empty (rigor-rs#539).
            Node::Definition { is_singleton_class: true, body, .. } => match body.last() {
                Some(&tail) => self.type_of(ast, tail, env, interner),
                None => interner.nil(),
            },
            Node::Definition { name, singleton_name, receiver_def_name, .. } => name
                .as_ref()
                .or(singleton_name.as_ref())
                .or(receiver_def_name.as_ref())
                .map(|n| interner.intern(Type::Constant(Scalar::Sym(n.clone()))))
                .unwrap_or_else(|| interner.untyped()),
            Node::TrueLit { .. } => interner.intern(Type::Constant(Scalar::Bool(true))),
            Node::FalseLit { .. } => interner.intern(Type::Constant(Scalar::Bool(false))),
            Node::LocalVariableRead { name, .. } => env
                .get(name.as_str())
                .copied()
                .unwrap_or_else(|| interner.untyped()),
            // `@i` / `@@i` / `$g` reads bind through the same env map —
            // `bind_statement`'s sigilled arm writes these keys for both
            // the sig-gen replay and the check envs (rigor-rs#548,
            // rigor-rs#891); a conditional position never reaches one (the
            // replay's arm joins drop a one-arm sigilled binding, the
            // check binder's sigilled pre-step widens it stale).
            Node::VariableRead { name, span } => {
                // A rescue modifier's fallback runs in its own error-info
                // frame, not the enclosing rescue clause's. The reference's
                // check walk leaves the modifier fallback's `$!`/`$@`
                // unbound even when the clause around it binds them, so the
                // outer binding must not leak through this flattened
                // carrier (rigor-rs#1047).
                if matches!(name.as_str(), "$!" | "$@")
                    && ast.in_rescue_modifier_fallback(*span)
                {
                    interner.untyped()
                } else {
                    env.get(name.as_str())
                        .copied()
                        .unwrap_or_else(|| interner.untyped())
                }
            }
            // `a, b = rhs` AS AN EXPRESSION is its right-hand side (Ruby: `(a, b
            // = [1, 2])` evaluates to `[1, 2]`). The reference routes
            // `Prism::MultiWriteNode` to `type_of_assignment_write`
            // (`expression_typer.rb:125`), the same handler the single-target
            // writes use.
            Node::MultiWrite { value, .. } => {
                let value = *value;
                self.type_of(ast, value, env, interner)
            }
            // A plain write AS AN EXPRESSION evaluates to its RHS — the
            // reference routes `LocalVariableWriteNode` &co through
            // `type_of_assignment_write` (`expression_typer.rb`), so
            // `if (q = nil)` folds `Constant[nil]` and warns always-falsey
            // (rigor-rs#386). Op-writes (`q ||= v`) are excluded: their
            // result keeps the old value on one edge, which is NOT `v`'s
            // type (`q = 0; q ||= nil` evaluates truthy).
            Node::LocalVariableWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. }
            | Node::ConstantWrite { value, .. } => {
                let value = *value;
                self.type_of(ast, value, env, interner)
            }
            Node::Call {
                receiver: Some(r),
                method,
                args,
                block_body,
                has_block,
                block_span,
                block_locals,
                block_params,
                explicit_arg_list,
                safe_nav,
                args_plain_positional,
                args_static_kwhash_tail,
                args_literal_empty_double_splat_tail,
                args_unknown_correspondence,
                splat_operands,
                ..
            } => {
                let (
                    r,
                    method,
                    block_body,
                    has_block,
                    block_span,
                    block_locals,
                    block_params,
                    explicit_arg_list,
                    safe_nav,
                    args_plain_positional,
                    args_static_kwhash_tail,
                    args_literal_empty_double_splat_tail,
                    args_unknown_correspondence,
                    splat_operands,
                ) = (
                    *r,
                    method.clone(),
                    block_body.clone(),
                    *has_block,
                    *block_span,
                    block_locals.clone(),
                    block_params.clone(),
                    *explicit_arg_list,
                    *safe_nav,
                    *args_plain_positional,
                    *args_static_kwhash_tail,
                    *args_literal_empty_double_splat_tail,
                    *args_unknown_correspondence,
                    splat_operands.clone(),
                );
                if has_block {
                    // Issue #479: `"a".concat("b") { }` — the reference's
                    // literal-string tier ignores the block.
                    let args = args.clone();
                    let recv_ty = self.type_of(ast, r, env, interner);
                    if self.literal_concat_declines(ast, r, recv_ty, &method, &args, env, interner)
                    {
                        return interner.untyped();
                    }
                    // A block changes which RBS overload applies: the reference
                    // selects the block-bearing overload (`block_required: true`)
                    // and the call yields ITS return type. We model that
                    // RBS-derived behavior precisely: `arr.map { } : Array`,
                    // `h.select { } : Hash`, `h.reject { } : Hash`, `x.tap { } :
                    // x`, `arr.each { } : arr` (a `self` block return resolves to
                    // the receiver's own class). This recovers chained-witnessing
                    // (`arr.map { }.frist` flags on Array) WITHOUT the FP that the
                    // no-block return would cause (`h.select { }.keys` — keys IS
                    // on the Hash the block form returns, so it stays silent).
                    //
                    // Zero-FP discipline: when the block-form return is NOT
                    // precisely modeled (no block overload, or a generic/union/
                    // void/unknown return — `method_return_with_block` ⇒ None),
                    // OR the receiver isn't a concrete class we model, we decline
                    // to `Dynamic[top]` (silent), exactly as the prior blanket
                    // placeholder did for every block call. Never guess a type.
                    // rigor-rs#293: the plain positional count the call
                    // passes (no splat / keyword hash / `...`), which the
                    // block-overload arity fallback reads.
                    let plain_arg_count = args_plain_positional.then_some(args.len());
                    let plain_args = args_plain_positional && !args_static_kwhash_tail;
                    let arg_classes = plain_args
                        .then(|| self.rbs_arg_classes(ast, &args, env, interner))
                        .flatten();
                    let arg_shapes = plain_args
                        .then(|| self.rbs_arg_shapes(ast, &args, env, interner))
                        .flatten();
                    let arg_refs: Option<Vec<&str>> =
                        arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
                    if !safe_nav {
                        if let Some(ty) = self.union_block_element_read(
                            ast,
                            &method,
                            &args,
                            args_plain_positional,
                            args_static_kwhash_tail,
                            recv_ty,
                            &block_body,
                            block_span,
                            &block_params,
                            env,
                            interner,
                        ) {
                            return self.attribute_write_value(ast, id, ty, env, interner);
                        }
                    }
                    if let Some(ty) = self.type_explicit_self_call(
                        ast,
                        r,
                        &method,
                        &args,
                        true,
                        env,
                        interner,
                    ) {
                        return self.attribute_write_value(ast, id, ty, env, interner);
                    }
                    let ty = self.type_block_call(
                        ast,
                        r,
                        recv_ty,
                        &method,
                        &block_body,
                        block_span,
                        &block_locals,
                        &block_params,
                        explicit_arg_list,
                        plain_arg_count,
                        arg_refs.as_deref(),
                        arg_shapes.as_deref(),
                        safe_nav,
                        env,
                        interner,
                    );
                    self.attribute_write_value(ast, id, ty, env, interner)
                } else {
                    let args = args.clone();
                    if safe_nav {
                        // `x&.m` — `safe_navigation_call_type`
                        // (`expression_typer.rb:2042`, upstream #518): the call
                        // dispatches on the nil-stripped receiver and the nil
                        // the skip produces unions back in — `s = c ? [1] :
                        // nil; s&.[](0)` answers `1 | nil`, so a chained `.zzz`
                        // stays silent where a bare `1` would witness
                        // (rigor-rs#862). A LITERAL `nil&.m` is the
                        // statically-skipped call and folds to nil; an
                        // INFERRED exactly-nil receiver keeps the plain
                        // pipeline — its Bot fragment traces to the #540/#541
                        // wrong-nil uplinks — as does a Dynamic fragment.
                        // `(nil)` unwraps to `NilLit` but follows the inferred
                        // path, not the literal fold (rigor-rs#140).
                        if matches!(ast.get(r), Node::NilLit { .. })
                            && !ast.paren_unwrapped(r)
                        {
                            return interner.intern(Type::Constant(Scalar::Nil));
                        }
                        let recv_ty = self.type_of(ast, r, env, interner);
                        let non_nil = self.narrow_non_nil(recv_ty, interner);
                        if !matches!(interner.get(non_nil), Type::Bottom | Type::Dynamic(_)) {
                            let receiver_override =
                                (non_nil != recv_ty).then_some(non_nil);
                            let dispatched = self.type_call(
                                ast,
                                r,
                                &method,
                                &args,
                                args_plain_positional,
                                args_static_kwhash_tail,
                                args_literal_empty_double_splat_tail,
                                args_unknown_correspondence,
                                &splat_operands,
                                has_block,
                                env,
                                interner,
                                receiver_override,
                            );
                            // `safe_navigation_call_type` applies the
                            // attribute-write RHS override to the nil-stripped
                            // dispatch, then unions the skipped-call nil back
                            // in when the receiver could be nil (#1128).
                            let result = self.attribute_write_value(
                                ast,
                                id,
                                dispatched,
                                env,
                                interner,
                            );
                            if non_nil == recv_ty {
                                return result;
                            }
                            let nil_ty = interner.intern(Type::Constant(Scalar::Nil));
                            return rigor_types::Algebra::join(interner, result, nil_ty);
                        }
                        // Bot / Dynamic fragments keep the plain dispatch
                        // result without the attribute-write override,
                        // exactly as the reference's `safe_navigation_call_type`
                        // does.
                        return self.type_call(
                            ast,
                            r,
                            &method,
                            &args,
                            args_plain_positional,
                            args_static_kwhash_tail,
                            args_literal_empty_double_splat_tail,
                            args_unknown_correspondence,
                            &splat_operands,
                            has_block,
                            env,
                            interner,
                            None,
                        );
                    }
                    let ty = self.type_call(
                        ast,
                        r,
                        &method,
                        &args,
                        args_plain_positional,
                        args_static_kwhash_tail,
                        args_literal_empty_double_splat_tail,
                        args_unknown_correspondence,
                        &splat_operands,
                        has_block,
                        env,
                        interner,
                        None,
                    );
                    self.attribute_write_value(ast, id, ty, env, interner)
                }
            }
            // An IMPLICIT-SELF call (`p x`, `format(...)`, …) never reaches
            // `type_call` (that path is `receiver: Some(_)` only). This is the
            // shared implicit-self dispatch entry (ADR-0038 inference-cluster
            // spec): keyed strictly off `receiver: None`, it lets receiverless
            // Kernel folds be typed. This slice implements ONLY Kernel `p`/`pp`
            // identity; every other implicit-self call declines and falls to
            // `Dynamic[top]` exactly as the catch-all did before (zero behaviour
            // change off the `p`/`pp` path). A block does NOT block the fold —
            // `p(x) { }` still types to `x` — because block reachability is the
            // rule walk's concern, not this value query.
            Node::Call { receiver: None, method, args, span, has_block, .. } => {
                let (method, args, span, has_block) =
                    (method.clone(), args.clone(), *span, *has_block);
                self.type_implicit_self_call(
                    ast,
                    &method,
                    &args,
                    has_block,
                    Some(span),
                    env,
                    interner,
                    false,
                    false,
                )
                .unwrap_or_else(|| interner.untyped())
            }
            // A bare constant read (`Time`, `Array`) types to the CLASS OBJECT
            // itself — `Type::Singleton(class)` — so a class-method typo on it
            // (`Time.current`) can be witnessed. The zero-FP gate (ADR-0023):
            //   * `name` is a GENUINE top-level RBS class (`knows_toplevel_class`)
            //     — excludes namespaced-only names (`Status`/`Instance`/`List`);
            //   * the PROJECT does NOT define `name` (`!source.knows_class`) —
            //     excludes top-level RBS classes that are ALSO project models
            //     (`Group`/`Report`), which the reference resolves to the project
            //     class and stays silent on; AND
            //   * `name` is registered so its id round-trips for rendering.
            // Any miss ⇒ fall through to Dynamic[top] (silent). Note: a `Foo.new`
            // receiver is intercepted earlier in `type_call` (before the constant
            // is typed), so `Time.new` still yields a Time INSTANCE, not Singleton.
            Node::ConstantRead { name, span, dynamic_base, rooted, .. } => {
                // The reference's `type_of_constant_path` falls back to Dynamic
                // when `qualified_name_or_nil` is nil — a dynamic base anywhere
                // in the chain (`self::X`, `k::X`, `self.class::X`). C5 and the
                // singleton gates resolve a static name; applying them here types
                // `self::X` as the lexically visible `X = 1` and fires
                // `call.undefined-method` where the oracle is silent (rigor-rs#655).
                if *dynamic_base {
                    return interner.untyped();
                }
                if rigor_parse::LEXICAL_CONST_READ_SWITCH {
                    return self.type_constant_read_on_ladder(
                        ast, name, *span, *rooted, interner,
                    );
                }
                // Both the C5 literal-fold and the C1 shadow gate resolve against
                // the use site's lexical prefix (Ruby constant lookup), so compute
                // it once. The write-shadow arm additionally matches against the
                // site's header boundaries (`enclosing_ns_boundaries`).
                let prefix = self.enclosing_prefix(*span);
                match self.scalar_constant_read(ast, name, prefix, *rooted, false, interner) {
                    ScalarConstantRead::Answer(ty) => return ty,
                    ScalarConstantRead::Stop => return interner.untyped(),
                    ScalarConstantRead::Miss => {}
                }
                let ns_boundaries = self.enclosing_ns_boundaries(*span);
                // C5: a project constant with a single fully-literal assignment,
                // visible here lexically, types to that literal value
                // (Range -> Nominal[Range]) — consulted BEFORE the singleton gate
                // so `R = 1..1024; R.exclude?` witnesses on the range value.
                // Slice A (2026-08-08): the value only applies at a use site in
                // the SAME FILE as the assignment — the reference rebuilds its
                // in-source constant-value table per file, so a cross-file fold
                // is an emission the oracle never makes.
                if let Some(lit) =
                    self.source.literal_constant_bounded(name, prefix, &ns_boundaries, ast.file_key())
                {
                    return self.intern_const_lit(lit, interner);
                }
                // Collection-shape stage 2e: the same C5 value reached by a
                // FULLY-QUALIFIED path (`::A::B::C::CONST`), which arrives as one
                // `ConstantRead` whose `name` is the whole path and so misses the
                // bare-name map above. Ambiguity declines (see
                // `SourceIndex::qualified_literal_constant`).
                if let Some(lit) =
                    self.source.qualified_literal_constant(name, prefix, ast.file_key())
                {
                    return self.intern_const_lit(lit, interner);
                }
                // rigor-rs#910 — the reference's `in_source_constants` rung:
                // `type_of` the file's own `=` writes' rvalues and union
                // them. The consult sits in `constant_type_at` BELOW the
                // singleton/discovered-class rungs, so a NAMESPACED winner
                // (`module M; String = Object.new` — the `M::String`
                // candidate outranks the bare `String` singleton) answers
                // before the singleton gates while a TOPLEVEL one (`String
                // = Object.new`) must wait for them — `singleton_for_name`
                // outranks `in_source_constants` there (`for
                // singleton(String)`, not `for Object`).
                let mut deferred_const: Option<TypeId> = None;
                if let Some((ty, namespaced)) =
                    self.typed_constant(ast, name, prefix, *rooted, interner)
                {
                    if namespaced {
                        return ty;
                    }
                    deferred_const = Some(ty);
                }
                // C1: the pre-C1 bare-name project-wide suppression
                // (`!source.knows_class(name)`) stays a LEXICALLY PRECISE
                // shadow gate: a nested project `module Time` suppresses the
                // core-RBS singleton only at use sites it is lexically
                // visible from. rigor-rs#666: a TOPLEVEL `class`/`module`
                // decl of `name` is a REOPEN of `::name` — the same object
                // the RBS names — so it does not suppress either (the
                // reference resolves `class Integer` + `Integer.zzz` to
                // `singleton(Integer)` and fires). A `::`-rooted read skips
                // the gate outright: `::Integer` names the root whatever
                // `module M; class Integer` does. See
                // `SourceIndex::constant_shadowed_except_toplevel_reopen`.
                //
                // rigor-rs#817: the lexical gate alone misses the reference's
                // ancestor rung. `class Foo; include Lib` (or `< Base`) with a
                // project `Lib::Logger` makes `Logger` inside `Foo` that class,
                // not the bundled one. `toplevel_answer_preempted` checks
                // every rung above the top-level one.
                if !name.is_empty()
                    && self.index.knows_toplevel_class(name)
                    && (*rooted
                        || (!self.source.constant_shadowed_except_toplevel_reopen(
                            name,
                            prefix,
                            &ns_boundaries,
                        ) && !self.toplevel_answer_preempted(name, prefix, &ns_boundaries)))
                {
                    if let Some(class) = self.source.class_id(name) {
                        return interner.intern(Type::Singleton(class));
                    }
                }
                // ADR-0042 Slice 2: an unambiguous NAMESPACED constant
                // (`ERB::Util`) types to its class object so a class-method typo
                // witnesses. Gated on the QUALIFIED registry (not the short-key
                // `knows_toplevel_class`, which refuses namespaced names for the
                // defect-2 reason): a qualified key is its own isolated entry,
                // so `ERB::Util` never collides with `CGI::Util` or a project
                // `Util`. The project-shadow gate still applies (a project decl
                // of the same qualified name wins).
                //
                // rigor-rs#288: Ruby resolves only the HEAD segment
                // lexically (`Digest` in `Digest::SHA256`); every later
                // segment is a direct child lookup. A project `module Foo;
                // module Digest` makes `Digest::SHA256` read inside `Foo`
                // resolve to `Foo::Digest::SHA256`, so the bundled class is
                // the wrong answer there and the reference stays silent. The
                // whole-name `constant_shadowed` check above cannot see that
                // shadow (it keys the full path), so the head is checked on
                // its own, with the same toplevel-reopen carve-out as the
                // bare-name gate (`module Digest` at toplevel IS `::Digest`)
                // and the same `=`-write census (`Digest = Object.new`).
                //
                // rigor-rs#817: the head check now follows the reference's
                // whole ladder (`toplevel_answer_preempted`): nesting, then
                // the enclosing class's ancestors, then the segment walk.
                // A head that names a project namespace with no matching
                // tail (`module Foo; module Digest; end`) no longer
                // declines: the walk misses and the top level answers.
                if name.contains("::")
                    && self.index.knows_qualified_class(name)
                    && !self.source.constant_shadowed(name, prefix)
                    && (*rooted || !self.toplevel_answer_preempted(name, prefix, &ns_boundaries))
                {
                    if let Some(class) = self.source.class_id(name) {
                        return interner.intern(Type::Singleton(class));
                    }
                }
                // rigor-rs#656/#878 — the reference's `constant_for_name`
                // rung (`environment.rb:838`), BELOW the in-source folds and
                // the singleton gates above. Consulted per lexical candidate
                // (innermost scope → toplevel, or just `name` for a `::`-rooted
                // read), each candidate through the reference's own order —
                // `PredefinedConstantRefinements.lookup` (tier-1 folded Float
                // constants, then the tier-2 runtime String refinements) and
                // then `rbs_loader.constant_type`. A project `=` write that
                // merely NAMES a candidate (any file, any literal-ness — the
                // `constant_shadowers` census) declines the whole rung to
                // `Dynamic[top]`, where the reference's `WRITTEN_CANDIDATE`
                // lands; the decline is the documented over-shadow — the
                // reference only reaches the stop when NOTHING answers, but
                // the in-source rungs above already own same-file writes, so
                // a cross-file write that would fold is a rare coverage loss
                // and never a wrong answer.
                // rigor-rs#910 — a TOPLEVEL typed write answers here,
                // below the singleton rungs (matching `constant_type_at`'s
                // order) and above the write-shadow stop (the write that
                // feeds it IS the census entry that would stop the rung).
                if let Some(ty) = deferred_const {
                    return ty;
                }
                if !self.source.constant_write_shadows(name, prefix, *rooted) {
                    if let Some(ty) =
                        self.constant_for_name(ast, name, prefix, *rooted, ast.file_key(), interner)
                    {
                        return ty;
                    }
                }
                interner.untyped()
            }
            // An array literal types to a value-pinned `Tuple` of its element
            // types (reference `array_type_for`): `[]` → the empty `Tuple[]`, a
            // non-splat literal → `Tuple[t1, .., tn]`. `class_name_of(Tuple)`
            // erases to `Array`, so a typo'd method (`[1,2].frist`) still flags
            // via the real Array RBS exactly as before — the Tuple only sharpens
            // the DISPLAY (`[1, 2]`, not `Array`) to match the reference. A splat
            // (or any element with no owned AST variant, lowered to
            // `Statements`/`Other`) makes the arity unknown, so it degrades to the
            // bare `Array` nominal (the reference's `Nominal[Array, [union]]`).
            Node::ArrayLit { elements, .. } => {
                if elements.is_empty() {
                    interner.intern(Type::Tuple(vec![]))
                } else if elements.iter().any(|&e| {
                    matches!(
                        ast.get(e),
                        Node::Statements { .. } | Node::Other { .. } | Node::Return { .. }
                    )
                }) {
                    self.nominal_or_untyped("Array", interner)
                } else {
                    let elem_ids: Vec<NodeId> = elements.clone();
                    let elems: Vec<TypeId> =
                        elem_ids.iter().map(|&e| self.type_of(ast, e, env, interner)).collect();
                    interner.intern(Type::Tuple(elems))
                }
            }
            // A hash literal types to a value-pinned `HashShape` (reference
            // `type_of_hash` / `static_hash_shape_for`) when every element is an
            // assoc with a static Symbol/String key: `{ a: 1 }` → `{ a: 1 }`,
            // `{}` → the empty `HashShape{}`. `class_name_of(HashShape)` erases to
            // `Hash`, so a typo'd method (`{ a: 1 }.fetchh`) still flags via the
            // real Hash RBS — the shape only sharpens the DISPLAY. An assoc whose
            // key is not a value-pinned scalar degrades to the reference's generic
            // `Hash[K, V]`; a `**`splat (`all_assoc == false`) stays the bare
            // `Hash` nominal in this slice.
            Node::HashLit { elements, all_assoc, .. } => {
                if *all_assoc {
                    let elem_ids = elements.clone();
                    self.hash_shape_or_hash(ast, &elem_ids, env, interner)
                } else {
                    self.nominal_or_untyped("Hash", interner)
                }
            }
            // `l && r` / `l || r` AS AN EXPRESSION — the reference's
            // `type_of_and_or` delegates to `eval_and_or`
            // (`statement_evaluator.rb:4386`): the result is
            // `narrow_falsey(l) | r` for `&&` / `narrow_truthy(l) | r`
            // for `||` (`[1] || {b: 2}` → `[1] | { b: 2 }`, `nil || 2` →
            // `2`), narrowed to the proven operand alone
            // (`StatementEvaluator#dead_operand_side` — a genuine Constant
            // left, or a proof-carrying call chain; a bare variable read
            // excluded, and any doubt declines) or when the right operand
            // never completes (`"a" or raise` → `"a"`). The right operand is
            // typed under the UN-narrowed env: `eval_and_or` narrows it by
            // the left edge, a precision that only ever widens the join —
            // the safe side.
            Node::Logical { left, right, is_and, .. } => self.logical_value_type(
                ast, *left, *right, *is_and, env, None, None, interner,
            ),
            // An `if`/`unless`/ternary AS AN EXPRESSION evaluates to the union of
            // its branch values (reference `type_of_if`): each branch's tail
            // value, with a missing `else` contributing `nil`. A KNOWN-polarity
            // predicate elides the dead branch (`if str_value; a; end` → `a`, not
            // `a | nil`, since a Nominal/non-nil-Constant is always truthy). An
            // unknown predicate keeps both. Sharpens `type-of`/`annotate`; a
            // union receiver never witnesses (`class_name_of` ⇒ None), so this
            // adds no undefined-method firings and is FP-safe.
            Node::If { predicate, then_body, else_body, is_unless, .. } => {
                let then_ty = self.branch_value_type(ast, then_body, env, interner);
                let else_ty = if else_body.is_empty() {
                    interner.intern(Type::Constant(Scalar::Nil))
                } else {
                    self.branch_value_type(ast, else_body, env, interner)
                };
                // The union is symmetric, but ELISION on a known predicate must
                // pick the live branch by the keyword's polarity: an `unless`
                // runs its body when the predicate is FALSEY, so a truthy
                // predicate selects the else branch (inverted vs `if`).
                let (truthy_ty, falsey_ty) =
                    if *is_unless { (else_ty, then_ty) } else { (then_ty, else_ty) };
                let pred_ty = self.type_of(ast, *predicate, env, interner);
                // rigor-rs#909 — a decidable version guard answers before the
                // type polarity, exactly as `branch_certainty` does
                // (`statement_evaluator.rb:2408`): the dead arm's VALUE is
                // never evaluated on the reference, so `x = guard ? 1 : "s"`
                // types `1`, not `"s" | 1`.
                let polarity = crate::version_guard::guard_truthiness(ast, *predicate)
                    .or_else(|| {
                        // The reference's `branch_certainty` vetoes a decided
                        // edge whose predicate is an optimistic carrier
                        // (`optimistic_carrier?`): a `%a{implicitly-returns-nil}`
                        // call's non-nil type is not proof. The flat env keeps
                        // that mark on the call node (`optimistic_calls`); a
                        // nominal carrier also arrives type-wrapped.
                        if self.optimistic_call_cause(ast, *predicate).is_some() {
                            None
                        } else {
                            self.predicate_polarity(interner, pred_ty)
                        }
                    });
                match polarity {
                    Some(true) => truthy_ty,
                    Some(false) => falsey_ty,
                    None => rigor_types::Algebra::join(interner, then_ty, else_ty),
                }
            }
            // A `case`/`when` (or `case`/`in`) AS AN EXPRESSION types to the
            // union of its branch values + the `else` value (or `nil` when there
            // is no `else` — a non-exhaustive `case` returns nil). This is the
            // reference `type_of_case_simple_union` (a sound over-approximation of
            // the `===`-certainty-narrowed variant, which only ever DROPS
            // statically-impossible branches). Each branch lowers to a
            // `BeginRescue` carrier whose tail is the branch's value, resolved by
            // `stmt_value_type`. A union receiver never witnesses, so FP-safe.
            Node::Case { branches, else_body, .. } => {
                let branch_ids = branches.clone();
                let else_ids = else_body.clone();
                let may_exhaust = self.case_may_exhaust_subject(ast, id);
                let mut acc: Option<TypeId> = None;
                for br in branch_ids {
                    let v = self.stmt_value_type(ast, br, env, interner);
                    acc = Some(match acc {
                        None => v,
                        Some(a) => rigor_types::Algebra::join(interner, a, v),
                    });
                }
                let else_ty = if else_ids.is_empty() {
                    if may_exhaust {
                        // Upstream #3446: an exhaustive `case`/`when` has no
                        // `nil` arm. This flat walk does not narrow the
                        // subject, so it cannot tell; the whole value
                        // declines (the Scope evaluator's `eval_case` is the
                        // port of `exhausted_when_case?`).
                        return interner.untyped();
                    }
                    interner.intern(Type::Constant(Scalar::Nil))
                } else {
                    self.branch_value_type(ast, &else_ids, env, interner)
                };
                match acc {
                    Some(a) => rigor_types::Algebra::join(interner, a, else_ty),
                    None => else_ty,
                }
            }
            // `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` evaluate to the value
            // they STORE — `index_write_stored_type` (statement_evaluator.rb:828):
            // `||=` → `narrow_truthy(h[k]) | v`, `&&=` → `narrow_falsey(h[k]) |
            // v`. `op=` would be the dispatched `h[k] op v`; this slice declines
            // it (`Dynamic[top]` — the stored-type path only ever produces a
            // witnessable constant from `||=`/`&&=` anyway). Only an
            // `operand`-flagged write keeps a value — a joined-position write
            // lowered for its `[]=` widening alone types `Dynamic[top]`.
            Node::IndexWrite {
                receiver: Some(r),
                indices,
                value,
                compound,
                operand: true,
                ..
            } => {
                let (r, indices, value, compound) =
                    (*r, indices.clone(), *value, compound.clone());
                self.index_write_value_type(ast, r, &indices, value, &compound, env, interner)
            }
            // `recv.attr ||= v` / `recv.attr &&= v` / `recv.attr op= v` —
            // `call_or_write_type_for` / `call_and_write_type_for` /
            // `call_operator_write_type_for` (`expression_typer.rb`): `||=` /
            // `&&=` union the narrowed `recv.attr` READ with the RHS; `op=` is
            // the dispatched `recv.attr op v`, declined here (rigor-rs#343).
            // A receiver-less write (`attr ||= v` on `self`) declines too —
            // this slice has no `self` typing.
            Node::AttrWrite {
                receiver: Some(r),
                read_name,
                compound,
                value,
                safe_nav,
                ..
            } => self.attr_write_value_type(
                ast, id, *r, read_name, compound, *value, *safe_nav, env, None, interner,
            ),
            // A jump node in VALUE position — `return`, `break`, `next`,
            // `redo`, `retry` — produces no value for the containing
            // expression, so the reference's `type_of_jump`
            // (`expression_typer.rb:1333`) answers `Bot` for all five Prism
            // jump nodes and a `||`/`&&` operand that is one folds out of the
            // union (`[1] || next` types `[1]`, rigor-rs#892). `next` is `Bot`
            // here too: `stmt_never_completes`'s `JumpKind::Next` exclusion is
            // the block-TIMING question (a `next` completes its iteration
            // normally), not the value one. The `StatementsKind::Jump` carrier
            // covers `break e` / `next e` / `redo` / `retry`; the
            // `Other{jump: Some}` leaf covers the argument-less `next` /
            // `break`.
            Node::Return { .. }
            | Node::Other { jump: Some(_), .. }
            | Node::Statements { kind: StatementsKind::Jump(_), .. } => {
                interner.intern(Type::Bottom)
            }
            // Any other carrier (`@ivar`, constant, `self`, index, range,
            // logical, variable read) is not precisely typed in this slice ->
            // Dynamic[top] (never guess; keeps the call rule silent). Implicit-
            // self calls are handled by the `receiver: None` arm above.
            // TODO(spec): ivar typing (ADR-0022), constant resolution,
            // container-element typing.
            _ => interner.untyped(),
        }
    }

    /// The RHS-value override for plain attribute / index writes
    /// (`attribute_write_value`, `expression_typer.rb:2026`, upstream #520):
    /// Ruby defines the value of `x.attr = v` / `h[k] = v` as the RHS object
    /// itself, whatever the writer method returns. The dispatch pipeline
    /// still runs for its side observations, but its RESULT is replaced by
    /// the last argument's type unless the call is not an attribute write,
    /// has no arguments, or ends in a direct `SplatNode` (rigor-rs#1128).
    fn attribute_write_value(
        &self,
        ast: &LoweredAst,
        node: NodeId,
        result: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let Node::Call {
            attribute_write,
            last_arg_splat,
            args,
            ..
        } = ast.get(node)
        else {
            return result;
        };
        if !*attribute_write || *last_arg_splat {
            return result;
        }
        let Some(&rhs) = args.last() else {
            return result;
        };
        self.type_of(ast, rhs, env, interner)
    }

    /// The value a compound index write stores (`index_write_stored_type`,
    /// `statement_evaluator.rb:828`): `union(narrow_truthy(current), rhs)` for
    /// `||=`, `union(narrow_falsey(current), rhs)` for `&&=` — `current`
    /// being the `receiver[k]` read, which itself consults the recorded
    /// indexed narrowing through `type_call`'s `[]` interception
    /// (`index_read_type` does the same). The `op=` form declines —
    /// dispatching `h[k] op v` here is the reference's `MethodDispatcher`
    /// tier this slice does not carry.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn index_write_value_type(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        indices: &[NodeId],
        value: NodeId,
        compound: &Compound,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let current =
            self.type_call_for_write_value(ast, receiver, "[]", indices, env, interner);
        let rhs = self.type_of(ast, value, env, interner);
        match compound {
            Compound::Or => {
                let truthy = self.narrow_truthy(current, interner);
                rigor_types::Algebra::join(interner, truthy, rhs)
            }
            Compound::And => {
                let falsey = self.narrow_falsey(current, interner);
                rigor_types::Algebra::join(interner, falsey, rhs)
            }
            Compound::Op(_) => interner.untyped(),
        }
    }

    /// `index_write_stored_type` for a recorded `h[k] ||= v`
    /// (`statement_evaluator.rb:828`): `union(narrow_truthy(current), rhs)`
    /// where `current` is the `index_read_type` — the `[]` dispatch, which
    /// consults the recorded narrowing ahead of the receiver binding
    /// (statement_evaluator.rb:871). `None` declines the record: a receiver
    /// holding `Dynamic`/`Top` (`fully_tracked_receiver_type?`, upstream
    /// issue #544) could carry a caller-supplied slot value `||=` keeps, so
    /// the recorded default would invent a fact.
    pub(crate) fn slot_stored_type(
        &self,
        ast: &LoweredAst,
        w: &crate::flow_writes::SlotWrite,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let pre = env.get(w.name.as_str())?;
        if !self.fully_tracked_type(*pre, interner) {
            return None;
        }
        // `recordable_slot_address` admits only `verbatim_slot?` carriers
        // (`Hash`/`Array`, indexed_narrowing.rb): a `String`'s `[]=` splices
        // (`s[0] = "xy"` leaves `s[0] == "x"`), so `s[0] ||= "x"` records
        // nothing and its read answers the unmodeled `Dynamic`. A record
        // here once minted `String | "x"` — `s[0].w` fired
        // `for "x" | String` where the oracle stays silent (rigor-rs#694,
        // superseding the rigor-rs#499 workaround). A negative Integer key
        // on an `Array` aliases a non-negative slot — `Hash`-only too.
        let negative_key = matches!(
            self.pin_arg_scalars(ast, &[w.key_node], env, interner)
                .as_deref(),
            Some([rigor_types::Scalar::Int(k)]) if *k < 0
        );
        if !self.verbatim_slot(*pre, negative_key, interner) {
            return None;
        }
        let current = self.type_call_for_write_value(
            ast, w.receiver, "[]", &[w.key_node], env, interner,
        );
        let rhs = self.type_of(ast, w.value, env, interner);
        let truthy = self.narrow_truthy(current, interner);
        Some(rigor_types::Algebra::join(interner, truthy, rhs))
    }

    /// `IndexedNarrowing.verbatim_slot?` (indexed_narrowing.rb): only a
    /// `Hash`/`Array` carrier — every member of a union — leaves the stored
    /// value verbatim at the literal slot, and a negative Integer key
    /// aliases a non-negative one unless the receiver is a `Hash`
    /// (`aliasing_index?`).
    #[allow(clippy::only_used_in_recursion)]
    pub(crate) fn verbatim_slot(&self, ty: TypeId, negative_key: bool, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Union(members) => members
                .iter()
                .all(|&m| self.verbatim_slot(m, negative_key, interner)),
            _ => match self.index.class_name_of(interner, ty) {
                Some("Hash") => true,
                Some("Array") => !negative_key,
                _ => false,
            },
        }
    }

    /// Whether a `case`/`when` with no `else` MAY have no "nothing matched"
    /// path on the reference (upstream #3446, `exhausted_when_case?`): every
    /// clause is a `when`, and the subject is one `case_subject_slot` reads
    /// — a local, instance, class or global variable (or a write of one) or
    /// a constant. Any other subject (`case obj.kind`) has no slot to read
    /// `Bot` from and keeps its `nil` arm. The legacy flat walks do not
    /// narrow the subject — and the port's subject type may be wider than
    /// the reference's — so they decline the `nil` arm on this answer
    /// instead of deciding it.
    pub(crate) fn case_may_exhaust_subject(&self, ast: &LoweredAst, case: NodeId) -> bool {
        let Node::Case {
            predicate: Some(subject),
            branches,
            else_body,
            has_else,
            ..
        } = ast.get(case)
        else {
            return false;
        };
        if *has_else
            || !else_body.is_empty()
            || branches.is_empty()
            || !branches.iter().all(|&b| matches!(ast.get(b), Node::When { .. }))
            || !case_conditions_can_narrow(ast, case)
        {
            return false;
        }
        matches!(
            ast.get(*subject),
            Node::LocalVariableRead { .. }
                | Node::LocalVariableWrite { .. }
                | Node::VariableRead { .. }
                | Node::VariableWrite { .. }
                | Node::InstanceVariableWrite { .. }
                | Node::ConstantRead { .. }
        )
    }

    /// rigor-rs#770 — the `recv[k]` read on a verbatim-carrier UNION
    /// (`{a:1} | [1]` `h[0]`). Answers the per-member element envelope the
    /// reference's `dispatch_union` produces: each member erases to
    /// `Hash[K,V]` / `Array[E]` (`hash_shape_type_args` /
    /// `tuple_type_args`), `[]` answers the value arm, and the results
    /// union. `Some` only when EVERY member contributes — a union holding a
    /// non-verbatim member (`[1] | "s"`) declines whole, as `dispatch_union`
    /// declines when any member's dispatch does. A scalar Integer member is
    /// the one dispatched non-carrier: it answers the core `Integer#[]`
    /// return class.
    ///
    /// The argument selects the `[]` overload upstream: with any
    /// Tuple/`Array` member in the union, a `Range` or unresolved
    /// (`Dynamic`/`Top`) argument takes the `(Range) -> Array[Elem]?`
    /// overload — a slice, not the element — where every other argument
    /// falls back to `(int) -> Elem` (PR #859 review: `s[0..1].each`,
    /// `h[i]` with `i` untyped). The port answers the element envelope
    /// only, so such an argument declines the whole read rather than guess.
    /// `Hash`-only unions are unaffected — `Hash#[]` has one overload and
    /// answers its value arm for any key.
    pub(crate) fn union_index_read(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Type::Union(members) = interner.get(ty) else {
            return None;
        };
        let members = members.clone();
        // Reference `ConstantFolding` (`numeric_set_of` -> `try_fold_binary_set`)
        // runs ahead of RbsDispatch for a receiver union whose EVERY member is a
        // `Constant`. An Integer-only union therefore folds the bit reference
        // (`1 | 2` at index 0 is `0 | 1`) instead of joining each member's RBS
        // `Integer#[] -> Integer`. A union holding any non-Constant member skips
        // the fold and keeps the memberwise RBS envelope (`[1] | 2` reads
        // `1 | Integer`), as the oracle measures. A declined fold (non-scalar
        // argument, or a receiver/argument pair the Ruby call would raise on)
        // falls through to the member envelope below.
        if members.iter().all(|&m| {
            matches!(
                interner.get(m),
                Type::Constant(Scalar::Int(_) | Scalar::BigInt(_))
            )
        }) && let Some(arg_scalars) = self.pin_arg_scalars(ast, &[arg], env, interner)
        {
            let mut folded_parts = Vec::with_capacity(members.len());
            let mut folded_all = true;
            for &m in &members {
                let Type::Constant(scalar) = interner.get(m).clone() else {
                    folded_all = false;
                    break;
                };
                match crate::folding::fold_outcome(&scalar, "[]", &arg_scalars) {
                    crate::folding::FoldOutcome::Value(folded) => {
                        folded_parts.push(interner.intern(Type::Constant(folded)));
                    }
                    crate::folding::FoldOutcome::Widened(class) => {
                        folded_parts.push(self.nominal_or_untyped(class, interner));
                    }
                    crate::folding::FoldOutcome::Tuple(_)
                    | crate::folding::FoldOutcome::Unrepresentable
                    | crate::folding::FoldOutcome::Declined => {
                        folded_all = false;
                        break;
                    }
                }
            }
            if folded_all && !folded_parts.is_empty() {
                return Some(self.union_members(folded_parts, interner));
            }
        }
        if members
            .iter()
            .any(|&m| self.index_read_arrayish_member(m, interner))
        {
            let arg_ty = self.type_of(ast, arg, env, interner);
            if self.index_arg_declines_union_read(arg_ty, interner) {
                return None;
            }
        }
        // A constant String member may fold its own `[]` when the whole
        // union is still one dispatch owner (`"abc" | "q"`). Outside that
        // shape the memberwise lattice has to be narrower: fixture 179's
        // oracle-measured collection/String rows decline the read as a
        // whole, even though scalar/String unions still dispatch.
        let string_member = |member: TypeId| {
            self.index.class_name_of(interner, member) == Some("String")
        };
        let uniform_string_members = members.iter().all(|&member| string_member(member));
        // Oracle-measured mixed-carrier rows: `[1] | "s"` and
        // `{a: 1} | "s"` decline `recv[0]` as a whole, while `1 | "s"`
        // still dispatches both scalar receivers. A collection member is
        // therefore the hard stop for a string member outside a uniform
        // String union; answering the string half memberwise here is a
        // false positive on the next chained call (fixture 179).
        if !uniform_string_members
            && members.iter().any(|&member| string_member(member))
            && members
                .iter()
                .any(|&member| self.index_read_collection_member(member, interner))
        {
            return None;
        }
        let shape_read = self.shape_key_read("[]", &[arg], ast, env, interner);
        let mut parts = Vec::with_capacity(members.len());
        for &m in &members {
            if shape_read {
                if let Some(ty) = self.shape_member_read("[]", &[arg], m, ast, env, interner) {
                    parts.push(ty);
                    continue;
                }
            }
            parts.push(self.union_index_read_member(
                ast,
                arg,
                m,
                uniform_string_members,
                env,
                interner,
            )?);
        }
        Some(self.union_members(parts, interner))
    }

    /// `RbsDispatch.shape_key_read?` (upstream #3328 / #3320): the union
    /// read whose `Tuple` / `HashShape` members are each offered to the
    /// shape tier before their `Hash[K, V]` / `Array[E]` projection. The key
    /// position — the first argument of `[]` / `fetch`, and EVERY argument
    /// of `dig` — must be a value-pinned `Constant` or a union of them;
    /// `first` / `last` always qualify.
    fn shape_key_read(
        &self,
        method: &str,
        args: &[NodeId],
        ast: &LoweredAst,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        match method {
            "first" | "last" => true,
            "dig" => {
                !args.is_empty()
                    && args
                        .iter()
                        .all(|&arg| self.literal_key_arg(ast, arg, env, interner))
            }
            "[]" | "fetch" => {
                let Some(&first) = args.first() else {
                    return false;
                };
                self.literal_key_arg(ast, first, env, interner)
            }
            _ => false,
        }
    }

    /// `RbsDispatch.literal_key?`: a `Constant` or a union of them (the
    /// shape-key restriction is applied later by `hash_dig_step`'s
    /// `literal_keys`).
    fn literal_key_arg(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        let arg_ty = self.type_of(ast, arg, env, interner);
        match interner.get(arg_ty) {
            Type::Constant(_) => true,
            Type::Union(members) => members
                .iter()
                .all(|&m| matches!(interner.get(m), Type::Constant(_))),
            _ => false,
        }
    }

    /// `RbsDispatch.shape_member_read` (upstream #3328): one union member's
    /// own `ShapeDispatch` answer on a literal key read — what that member
    /// answers as the lone receiver. `None` when the member is not a shape
    /// carrier or the shape tier declines; the caller then keeps the
    /// member's erased projection answer.
    ///
    /// - `Tuple`: `first` / `last` (no argument) read the end element
    ///   (`Constant[nil]` when empty); `[]` / `fetch` with one in-bounds
    ///   `Constant` Integer read that slot (`tuple_single_index`). An
    ///   out-of-range or non-Integer key declines. `dig` answers the whole
    ///   chain through `tuple_dig` / `chain_dig`.
    /// - `HashShape` (`[]` / `fetch` / `dig` — `first` / `last` are not key
    ///   reads there): `hash_lookup` over `hash_dig_step`; `dig` answers the
    ///   whole chain through `hash_dig` / `chain_dig`. Literal keys the
    ///   shape all declares (or a single literal key) answer the union of
    ///   their `static_key_step`s; any other key on a closed non-empty shape
    ///   answers every value plus `nil`; an open or empty shape declines.
    ///   `fetch` additionally declines unless every key is literal and none
    ///   can miss.
    fn shape_member_read(
        &self,
        method: &str,
        args: &[NodeId],
        member: TypeId,
        ast: &LoweredAst,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match interner.get(member).clone() {
            Type::Tuple(elems) => match (method, args.len()) {
                ("first", 0) => Some(
                    elems
                        .first()
                        .copied()
                        .unwrap_or_else(|| interner.intern(Type::Constant(Scalar::Nil))),
                ),
                ("last", 0) => Some(
                    elems
                        .last()
                        .copied()
                        .unwrap_or_else(|| interner.intern(Type::Constant(Scalar::Nil))),
                ),
                ("[]" | "fetch", 1) => {
                    let idx_ty = self.type_of(ast, args[0], env, interner);
                    let Type::Constant(Scalar::Int(i)) = interner.get(idx_ty) else {
                        return None;
                    };
                    let (i, len) = (*i, elems.len() as i64);
                    let real = if i < 0 { len + i } else { i };
                    (0..len).contains(&real).then(|| elems[real as usize])
                }
                ("dig", n) if n >= 1 => {
                    self.tuple_dig(&elems, ast, args, env, interner)
                }
                _ => None,
            },
            Type::HashShape(members, open) if matches!(method, "[]" | "fetch") && args.len() == 1 => {
                let arg_ty = self.type_of(ast, args[0], env, interner);
                // `literal_keys`: one per `Constant`, one per member of a
                // union of them — `None` when any is not a shape key.
                let arg_members: Vec<TypeId> = match interner.get(arg_ty) {
                    Type::Union(ms) => ms.clone(),
                    _ => vec![arg_ty],
                };
                let keys: Option<Vec<ShapeKey>> = arg_members
                    .iter()
                    .map(|&m| match interner.get(m) {
                        Type::Constant(s) => scalar_to_shape_key(s),
                        _ => None,
                    })
                    .collect();
                let declared = |key: &ShapeKey| members.iter().any(|m| &m.key == key);
                let step = match &keys {
                    Some(keys) if keys.len() == 1 || keys.iter().all(declared) => {
                        let steps: Vec<TypeId> = keys
                            .iter()
                            .map(|key| self.hash_read_step(&members, open, key, interner))
                            .collect();
                        self.union_members(steps, interner)
                    }
                    _ if open || members.is_empty() => return None,
                    _ => {
                        let mut values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                        values.push(interner.intern(Type::Constant(Scalar::Nil)));
                        self.union_members(values, interner)
                    }
                };
                if method == "fetch" {
                    let keys = keys?;
                    let can_miss = keys.iter().any(|key| {
                        match members.iter().find(|m| &m.key == key) {
                            Some(m) => m.optional,
                            None => !open,
                        }
                    });
                    if can_miss {
                        return None;
                    }
                }
                Some(step)
            }
            Type::HashShape(members, open) if method == "dig" && !args.is_empty() => {
                self.hash_dig(&members, open, ast, args, env, interner)
            }
            _ => None,
        }
    }

    /// One union member's `[]` answer. A value-pinned String member keeps
    /// the literal index fold (`"q"[0]` is `"q"`, not merely `String?`):
    /// `dispatch_union` joins that member's answer with the nominal arm's
    /// optional one, which is exactly what distinguishes `"abc" | "q"`
    /// (non-nil element constants) from `"abc" | String` (still possibly
    /// nil). Unpinned or unfolded cases fall back to the erased nilable
    /// envelope.
    fn union_index_read_member(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        member: TypeId,
        uniform_string_members: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if uniform_string_members
            && let Type::Constant(scalar @ (Scalar::Str(_) | Scalar::BrokenStr(_))) =
            interner.get(member).clone()
        {
            if let Some(arg_scalars) = self.pin_arg_scalars(ast, &[arg], env, interner) {
                match crate::folding::fold_outcome(&scalar, "[]", &arg_scalars) {
                    crate::folding::FoldOutcome::Value(folded) => {
                        return Some(interner.intern(Type::Constant(folded)));
                    }
                    crate::folding::FoldOutcome::Unrepresentable => {
                        return Some(interner.untyped());
                    }
                    crate::folding::FoldOutcome::Widened(class) => {
                        return Some(self.nominal_or_untyped(class, interner));
                    }
                    crate::folding::FoldOutcome::Tuple(_) | crate::folding::FoldOutcome::Declined => {}
                }
            }
        }
        self.index_read_member_envelope("[]", member, interner)
    }

    /// `dispatch_union` for `Array#+` on an array-carrier union. Unlike the
    /// single-receiver Tuple projection, a tuple MEMBER of a union erases to
    /// `Array[E]` before dispatch upstream, so the answer is always the
    /// nominal array whose content joins the receiver and argument element
    /// envelopes. Every receiver member and the argument must be arrayish;
    /// one non-array member declines the whole dispatch, as `dispatch_union`
    /// does when any member declines.
    pub(crate) fn union_array_concat(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Type::Union(members) = interner.get(ty) else {
            return None;
        };
        let members = members.clone();
        if self.source.project_defines_method_name("+") {
            return None;
        }
        let mut content = interner.bottom();
        for member in members {
            let element = self.arrayish_element_envelope(member, interner)?;
            content = rigor_types::Algebra::join(interner, content, element);
        }
        // This union dispatch is intentional only for a mutation-widened
        // receiver (`Array[1 | Dynamic] | [1]`): there the dynamic element
        // already covers whatever the concatenated array contributes, and
        // the reference's retry acceptance keeps that envelope instead of
        // re-adding the argument's literal element. An ordinary union of
        // literal tuples has no such evidence and keeps declining — the
        // safe side for a construct whose upstream union dispatch is not
        // otherwise ported.
        if !Self::type_carries_dynamic(content, interner) {
            return None;
        }
        let arg_ty = self.type_of(ast, arg, env, interner);
        self.arrayish_element_envelope(arg_ty, interner)?;
        let class = self.index.class_id("Array")?;
        Some(interner.intern(Type::Nominal {
            class,
            args: vec![content],
        }))
    }

    fn type_carries_dynamic(ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Dynamic(_) => true,
            Type::Union(members) => members
                .iter()
                .any(|&member| Self::type_carries_dynamic(member, interner)),
            Type::Nominal { args, .. } => args
                .iter()
                .any(|&arg| Self::type_carries_dynamic(arg, interner)),
            Type::Tuple(elements) => elements
                .iter()
                .any(|&element| Self::type_carries_dynamic(element, interner)),
            Type::HashShape(members, _) => members
                .iter()
                .any(|member| Self::type_carries_dynamic(member.value, interner)),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                Self::type_carries_dynamic(*base, interner)
            }
            _ => false,
        }
    }

    /// The erased element envelope of one arrayish carrier. An empty shape
    /// or bare nominal contributes `untyped`, the unbound `Elem` of the RBS
    /// erasure; union constituents are already split by the caller.
    fn arrayish_element_envelope(&self, ty: TypeId, interner: &mut Interner) -> Option<TypeId> {
        match interner.get(ty) {
            Type::Tuple(elements) => Some(if elements.is_empty() {
                interner.untyped()
            } else {
                self.union_members(elements.clone(), interner)
            }),
            Type::Nominal { class, args } => {
                let is_array = self.index.class_name_for_id(*class) == Some("Array");
                let first = args.first().copied();
                is_array.then(|| first.unwrap_or_else(|| interner.untyped()))
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.arrayish_element_envelope(*base, interner)
            }
            _ => None,
        }
    }

    /// rigor-rs#863 — the element reads besides `[]` on a verbatim-carrier
    /// UNION, answered from the same per-member erasure as
    /// [`Self::union_index_read`] (the reference's `dispatch_union` over
    /// `Array[E]` / `Hash[K,V]`):
    ///
    /// - `first` / `last` / `sample` / `min` / `max` (no argument) and
    ///   `at(i)` answer `Elem` (their no-count overloads are
    ///   `implicitly-returns-nil`, so no `nil` joins). They exist only on
    ///   `Array` with that answer — on `Hash` they are undefined or answer
    ///   a `[K, V]` pair — so every member must be a Tuple / `Array`.
    ///   `at` has one overload, so any argument answers `Elem`.
    /// - `slice(i)` is `Array#[]` under another name: the same Tuple /
    ///   `Array`-only rule, and the same argument guard as `[]`.
    /// - `fetch(k)` answers `Elem` / `V` on both kinds for any key (one
    ///   no-default overload each); `fetch(k, d)` joins the default's type
    ///   (`[T] (int, T) -> (Elem | T)`, `[X] (K, X) -> (V | X)`).
    ///
    /// The Hash key predicates (`key?` / `has_key?` / `member?` / `include?`)
    /// are the bool-returning half of the same union dispatch: every member's
    /// erased receiver class must resolve the method to a unanimous verbatim
    /// RBS `bool`. This is deliberately not the memberwise shape fold — a
    /// union of closed shapes answers `bool` even when every member declares
    /// the key.
    ///
    /// `None` (decline) for every other method or arity — the count forms
    /// (`first(n)`, `min(n)`, `sample(n)`) answer arrays — and whenever a
    /// member contributes nothing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn union_element_read(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        ty: TypeId,
        allow_shape_read: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Type::Union(members) = interner.get(ty) else {
            return None;
        };
        let members = members.clone();

        // The key predicates are the bool-returning half of the reference's
        // `dispatch_union`: each member erases to its RBS receiver (a
        // HashShape to `Hash[K, V]`, a Tuple to `Array[E]`, a constant to its
        // scalar class) and every member must resolve the method to a
        // unanimous verbatim `bool`. In particular a union of Hash shapes
        // answers `bool` even when one member's exact shape fold would prove
        // a key present or absent — ShapeDispatch never sees the union. As
        // with the single-receiver rung, a project definition of the name
        // declines the core answer conservatively.
        if matches!(method, "key?" | "has_key?" | "member?" | "include?")
            && args.len() == 1
        {
            if self.source.project_defines_method_name(method) {
                return None;
            }
            for &member in &members {
                let class_name = self.index.class_name_of(interner, member)?;
                if !self.rbs_unanimous_bool_return(class_name, method) {
                    return None;
                }
            }
            let (t, f) = (interner.true_(), interner.false_());
            return Some(rigor_types::Algebra::join(interner, t, f));
        }

        // Upstream #3328 — `dig` with every argument a literal key: each
        // `Tuple` / `HashShape` member answers the whole chain itself
        // (`tuple_dig` / `hash_dig` -> `chain_dig`; an out-of-range Tuple
        // index is `Constant[nil]`). A member that declines leaves the union
        // read to the projection (`Array#dig` / `Hash#dig` answer `untyped`),
        // which makes the whole read `Dynamic` — decline as before.
        if allow_shape_read
            && method == "dig"
            && self.shape_key_read("dig", args, ast, env, interner)
        {
            let mut parts = Vec::with_capacity(members.len());
            for &m in &members {
                parts.push(self.shape_member_read("dig", args, m, ast, env, interner)?);
            }
            return Some(self.union_members(parts, interner));
        }

        let array_only = match (method, args.len()) {
            ("first" | "last" | "sample" | "min" | "max", 0) | ("at" | "slice", 1) => true,
            ("fetch", 1 | 2) => false,
            _ => return None,
        };
        if array_only
            && !members
                .iter()
                .all(|&m| self.index_read_arrayish_member(m, interner))
        {
            return None;
        }
        if method == "slice" {
            let arg_ty = self.type_of(ast, args[0], env, interner);
            if self.index_arg_declines_union_read(arg_ty, interner) {
                return None;
            }
        }
        // Upstream #3328: on a literal key read each shape member answers
        // for itself first; the erased projection is the fallback.
        let shape_read =
            allow_shape_read && self.shape_key_read(method, args, ast, env, interner);
        let mut parts = Vec::with_capacity(members.len() + 1);
        for &m in &members {
            if shape_read {
                if let Some(ty) = self.shape_member_read(method, args, m, ast, env, interner) {
                    parts.push(ty);
                    continue;
                }
            }
            parts.push(self.index_read_member_envelope(method, m, interner)?);
        }
        if method == "fetch" && args.len() == 2 {
            parts.push(self.type_of(ast, args[1], env, interner));
        }
        Some(self.union_members(parts, interner))
    }

    /// Whether the `union_index_read` argument selects the `(Range)`
    /// `Array#[]` overload upstream rather than the `(int)` fallback the
    /// element envelope answers: a `Range` carrier (a static range literal
    /// is `Constant<Range>`, a dynamic one `Nominal[Range]`) or an
    /// argument whose type is not resolved at all. Every other carrier —
    /// an `Integer` constant or bounded `IntegerRange`, a `String`, `nil`,
    /// a `Tuple` — hits the `int` fallback upstream and keeps the envelope
    /// answer.
    fn index_arg_declines_union_read(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Dynamic(_) | Type::Top => true,
            Type::Constant(Scalar::Range(_)) => true,
            Type::Nominal { class, .. } => {
                self.index.class_name_for_id(*class) == Some("Range")
                    || self.source.class_name_for_id(*class) == Some("Range")
            }
            Type::Union(ms) => ms
                .iter()
                .any(|&m| self.index_arg_declines_union_read(m, interner)),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.index_arg_declines_union_read(*base, interner)
            }
            _ => false,
        }
    }

    /// Whether a union member is a collection carrier whose `[]` overloads
    /// do not combine with a scalar String member in the reference's union
    /// dispatch. Refinements and differences resolve through their base.
    #[allow(clippy::only_used_in_recursion)]
    fn index_read_collection_member(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Nominal { class, .. } => matches!(
                self.index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class)),
                Some("Array" | "Hash")
            ),
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.index_read_collection_member(*base, interner)
            }
            _ => false,
        }
    }

    /// Whether a union member is a Tuple or an `Array` nominal — the member
    /// kinds whose `[]` overload choice depends on the argument — resolving
    /// refinements and differences through their base, as
    /// [`Self::index_read_member_envelope`] does.
    #[allow(clippy::only_used_in_recursion)]
    fn index_read_arrayish_member(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Tuple(_) => true,
            Type::Nominal { class, .. } => {
                self.index.class_name_for_id(*class) == Some("Array")
                    || self.source.class_name_for_id(*class) == Some("Array")
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.index_read_arrayish_member(*base, interner)
            }
            _ => false,
        }
    }

    /// One union member's erased `[]` answer for
    /// [`Self::union_index_read`]: a `Tuple` contributes its element join
    /// (`tuple_type_args`), a `HashShape` its value join
    /// (`hash_shape_type_args`), a `Hash`/`Array` nominal its value /
    /// element type argument — `untyped` when the member carries no
    /// element type to contribute (empty shape, bare nominal), matching the
    /// unbound `Elem` the erased `[]` signature returns upstream. A scalar
    /// Integer member contributes the `Integer` class for `[]` alone — the
    /// core bit-reference signature — while the other element reads have no
    /// such member on Integer. A refinement or difference resolves through
    /// its base, as [`Self::verbatim_slot`]'s `class_name_of` erasure does.
    /// Every other carrier declines.
    #[allow(clippy::only_used_in_recursion)]
    fn index_read_member_envelope(
        &self,
        method: &str,
        ty: TypeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match interner.get(ty) {
            // `dispatch_union` dispatches every member, not only the verbatim
            // carriers: an Integer constant answers `Integer#[] -> Integer`.
            // The other element reads do not exist on Integer. A project
            // reopening does not displace the core signature on this path
            // (probed), so no project-definition guard applies here.
            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) if method == "[]" =>
            {
                Some(self.nominal_or_untyped("Integer", interner))
            }
            // `dispatch_union` erases a String member to the same `String#[]`
            // receiver as a bare String nominal. That core signature is
            // `String?`, so the member contributes the optional answer rather
            // than declining the whole union to `Dynamic` — the shape the
            // post-`rescue => s[0]` carrier union produces.
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) if method == "[]" => {
                let string = self.nominal_or_untyped("String", interner);
                Some(rigor_types::Algebra::join(interner, string, interner.nil()))
            }
            Type::Tuple(elems) => {
                let elems = elems.clone();
                Some(if elems.is_empty() {
                    interner.untyped()
                } else {
                    self.union_members(elems, interner)
                })
            }
            Type::HashShape(members, open) => {
                let open = *open;
                let mut values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                if open && !values.is_empty() {
                    values.push(interner.untyped());
                }
                Some(if values.is_empty() {
                    interner.untyped()
                } else {
                    rigor_types::Algebra::union(interner, &values)
                })
            }
            // The reference dispatches `Integer#[]` on ANY Integer member, not
            // only a scalar literal: `[1] | ARGV.size` reads `1 | Integer`, and
            // a project-`sig/` `Integer | Array[String]` reads
            // `Integer | String`.
            Type::Nominal { class, .. }
                if method == "[]"
                    && (self.index.class_name_for_id(*class) == Some("Integer")
                        || self.source.class_name_for_id(*class) == Some("Integer")) =>
            {
                Some(self.nominal_or_untyped("Integer", interner))
            }
            Type::IntegerRange { .. } if method == "[]" => {
                Some(self.nominal_or_untyped("Integer", interner))
            }
            Type::Nominal { class, args } => {
                let name = self
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class));
                if name == Some("String") && method == "[]" {
                    let string = self.nominal_or_untyped("String", interner);
                    return Some(rigor_types::Algebra::join(
                        interner,
                        string,
                        interner.nil(),
                    ));
                }
                let idx = match name {
                    Some("Array") => Some(0),
                    Some("Hash") => Some(1),
                    _ => None,
                }?;
                Some(args.get(idx).copied().unwrap_or_else(|| interner.untyped()))
            }
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.index_read_member_envelope(method, *base, interner)
            }
            _ => None,
        }
    }

    /// `IndexedNarrowing.fully_tracked_receiver_type?`
    /// (indexed_narrowing.rb:92): a `Dynamic`/`Top` constituent means the
    /// collection can hold a caller-supplied slot value `||=` keeps.
    #[allow(clippy::only_used_in_recursion)]
    pub(crate) fn fully_tracked_type(&self, ty: TypeId, interner: &Interner) -> bool {
        match interner.get(ty) {
            Type::Dynamic(_) | Type::Top => false,
            Type::Union(members) => members
                .iter()
                .all(|&m| self.fully_tracked_type(m, interner)),
            _ => true,
        }
    }

    /// `IndexedNarrowing.string_slot_floor` (indexed_narrowing.rb:184): a
    /// String mutator `widen_for_mutator` declines on an all-String slot
    /// still leaves the same object in it — the record is kept, floored to
    /// `String`.
    pub(crate) fn string_slot_floor(
        &self,
        recorded: TypeId,
        method: &str,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !crate::STRING_MUTATORS.contains(&method) {
            return None;
        }
        let members: Vec<TypeId> = match interner.get(recorded) {
            Type::Union(m) => m.clone(),
            _ => vec![recorded],
        };
        if members
            .iter()
            .all(|&m| self.index.class_name_of(interner, m) == Some("String"))
        {
            Some(self.nominal_or_untyped("String", interner))
        } else {
            None
        }
    }

    /// `Narrowing.narrow_truthy` (`narrowing.rb:73`): the truthy fragment —
    /// `nil`/`false` constants and `NilClass`/`FalseClass` nominals collapse
    /// to `Bot`; a union maps memberwise; every other carrier passes
    /// through unchanged.
    pub(crate) fn narrow_truthy(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty) {
            Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => {
                interner.intern(Type::Bottom)
            }
            Type::Refined { refinement, .. }
                if *refinement == rigor_types::RefinementId::RBS_TRUTHY
                    || *refinement == rigor_types::RefinementId::STATIC_TRUTHY =>
            {
                ty
            }
            Type::Refined { refinement, .. }
                if *refinement == rigor_types::RefinementId::RBS_FALSEY
                    || *refinement == rigor_types::RefinementId::STATIC_FALSEY =>
            {
                interner.intern(Type::Bottom)
            }
            Type::Union(members) => {
                let members = members.clone();
                self.union_members(
                    members
                        .iter()
                        .map(|&m| self.narrow_truthy(m, interner))
                        .collect(),
                    interner,
                )
            }
            Type::Nominal { class, .. }
                if matches!(
                    self.index.class_name_for_id(*class),
                    Some("NilClass" | "FalseClass")
                ) =>
            {
                interner.intern(Type::Bottom)
            }
            _ => ty,
        }
    }

    /// `Narrowing.narrow_falsey` (`narrowing.rb:88`): the falsey fragment —
    /// `nil`/`false` constants and `NilClass`/`FalseClass` nominals pass
    /// through; `Singleton`/`Tuple`/`HashShape` and every other constant or
    /// nominal collapses to `Bot`; `Dynamic`/`Top`/`Bot` stay.
    pub(crate) fn narrow_falsey(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty) {
            Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => ty,
            Type::Constant(_) => interner.intern(Type::Bottom),
            Type::Nominal { class, .. } => {
                if matches!(
                    self.index.class_name_for_id(*class),
                    Some("NilClass" | "FalseClass")
                ) {
                    ty
                } else {
                    interner.intern(Type::Bottom)
                }
            }
            // rigor-rs#1258: RBS truthiness markers narrow to their edge.
            Type::Refined { refinement, .. }
                if *refinement == rigor_types::RefinementId::RBS_TRUTHY
                    || *refinement == rigor_types::RefinementId::STATIC_TRUTHY =>
            {
                interner.intern(Type::Bottom)
            }
            Type::Refined { refinement, .. }
                if *refinement == rigor_types::RefinementId::RBS_FALSEY
                    || *refinement == rigor_types::RefinementId::STATIC_FALSEY =>
            {
                ty
            }
            // The optimistic-nil marker is certainty metadata, not a value
            // restriction. Plain narrowing must see its base exactly as the
            // reference's unchanged nominal does: only branch certainty
            // declines it (`predicate_certainty` below).
            Type::Refined { base, refinement }
                if *refinement == rigor_types::RefinementId::OPTIMISTIC_NIL_FREE =>
            {
                let base = *base;
                self.narrow_falsey(base, interner)
            }
            Type::Union(members) => {
                let members = members.clone();
                self.union_members(
                    members
                        .iter()
                        .map(|&m| self.narrow_falsey(m, interner))
                        .collect(),
                    interner,
                )
            }
            Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => {
                interner.intern(Type::Bottom)
            }
            _ => ty,
        }
    }

    /// `Narrowing.narrow_non_nil` (`narrowing.rb`): the non-nil fragment of a
    /// `T | nil` union — `Constant[nil]` and `Nominal[NilClass]` members drop,
    /// every other carrier (falsey `false`, `Dynamic`, tuples, …) passes
    /// through. Feeds the `try_non_nil_receiver_retry` port in `type_call`
    /// (rigor-rs#352): a `String | nil` receiver dispatches its call on the
    /// `String` fragment. `None` when `ty` is not a union that actually holds
    /// a nil member, or when dropping it leaves `Bot`/`Dynamic` — the
    /// reference bails the retry on those same shapes
    /// (`non_nil.is_a?(Bot | Dynamic) || non_nil == receiver`).
    pub(crate) fn non_nil_fragment(&self, ty: TypeId, interner: &mut Interner) -> Option<TypeId> {
        let Type::Union(members) = interner.get(ty) else {
            return None;
        };
        let members = members.clone();
        let non_nil: Vec<TypeId> = members
            .iter()
            .copied()
            .filter(|&m| {
                !matches!(interner.get(m), Type::Constant(Scalar::Nil))
                    && !matches!(
                        interner.get(m),
                        Type::Nominal { class, .. }
                            if self.index.class_name_for_id(*class) == Some("NilClass")
                    )
            })
            .collect();
        if non_nil.is_empty() || non_nil.len() == members.len() {
            return None;
        }
        let fragment = self.union_members(non_nil, interner);
        if matches!(interner.get(fragment), Type::Dynamic(_) | Type::Bottom) {
            return None;
        }
        Some(fragment)
    }

    /// `Type::Combinator.union` over a member list — `Bot` folds away
    /// through `Algebra::join`.
    pub(crate) fn union_members(&self, members: Vec<TypeId>, interner: &mut Interner) -> TypeId {
        let mut it = members.into_iter();
        let Some(first) = it.next() else {
            return interner.intern(Type::Bottom);
        };
        it.fold(first, |acc, m| {
            rigor_types::Algebra::join(interner, acc, m)
        })
    }

    /// The value a branch body evaluates to (reference `statements_or_nil`): its
    /// tail statement's value, or `Constant[nil]` for an empty body.
    fn branch_value_type(
        &self,
        ast: &LoweredAst,
        body: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        match body.last() {
            Some(&tail) => {
                // Arm-local writes before the tail bind in the arm's own env —
                // `if c; a = 1; a; end` reads `a : Constant[1]` in the arm
                // (rigor-rs#546, `cond_read`). The straight-line binder
                // declines what it cannot bind; a declined write leaves the
                // read `Dynamic`, a coverage loss, never a wrong type.
                let arm = self.bind_statements_into(ast, env, &body[..body.len() - 1], interner);
                self.stmt_value_type(ast, tail, &arm, interner)
            }
            None => interner.intern(Type::Constant(Scalar::Nil)),
        }
    }

    /// The value a single statement evaluates to: an assignment → its RHS value;
    /// a statements / `else`-clause wrapper (rigor-rs lowers an `else` body to a
    /// `BeginRescue` carrier) → its own tail statement's value; otherwise the
    /// node's type. Recursive over wrappers so a branch's tail resolves to the
    /// real value expression.
    pub(crate) fn stmt_value_type(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        match ast.get(id) {
            // A `break e` / `next e` / `redo` / `retry` carrier IS the
            // statement (its `body` holds the jump's ARGUMENTS, not a
            // sequence): as a branch tail it produces no value — the
            // reference's `type_of_jump` `Bot` — not its last argument's type
            // (rigor-rs#892).
            Node::Statements { kind: StatementsKind::Jump(_), .. } => {
                interner.intern(Type::Bottom)
            }
            Node::Statements { body, .. } | Node::BeginRescue { body, .. } => {
                match body.clone().last() {
                    Some(&tail) => self.stmt_value_type(ast, tail, env, interner),
                    None => interner.intern(Type::Constant(Scalar::Nil)),
                }
            }
            // A `when` clause's value: its last body statement — or, when the
            // body is empty, its last CONDITION (`when X` with no body). This is
            // byte-identical to the pre-split `BeginRescue` carrier, whose body
            // held `conditions ++ statements` concatenated.
            Node::When { conditions, body, .. } => {
                let tail = body.last().or(conditions.last()).copied();
                match tail {
                    Some(tail) => self.stmt_value_type(ast, tail, env, interner),
                    None => interner.intern(Type::Constant(Scalar::Nil)),
                }
            }
            // A multi-write evaluates to its RHS, exactly like the single-target
            // writes: `(a, b = [1, 2])` is `[1, 2]` (reference
            // `expression_typer.rb:119` / `eval_multi_write`).
            // An operator write's value is the dispatch result (`a += 1` is
            // `a + 1`), not `value`'s type: sig-gen's def-local typing
            // declines it (rigor-rs#548); `check` keeps the pre-existing
            // value-type read.
            Node::LocalVariableOpWrite { .. } if self.def_scope.get().is_some() => interner.untyped(),
            Node::LocalVariableWrite { value, .. }
            | Node::LocalVariableOpWrite { value, .. }
            | Node::MultiWrite { value, .. }
            | Node::VariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. }
            | Node::ConstantWrite { value, .. } => {
                let value = *value;
                self.type_of(ast, value, env, interner)
            }
            // `h[k] ||= v` / `h[k] &&= v` / `h[k] op= v` evaluate to the value
            // they STORE — `index_write_stored_type` (statement_evaluator.rb:828):
            // `||=` → `narrow_truthy(h[k]) | v`, `&&=` → `narrow_falsey(h[k]) |
            // v`, `op=` → the dispatched `h[k] op v` (declined here — `op=`
            // never reaches a witnessable constant in this slice). Only an
            // `operand`-flagged write keeps a value: a joined-position write
            // lowered for its `[]=` widening alone has no meaningful
            // expression type either (`Dynamic[top]`, the `_` arm's answer).
            Node::IndexWrite {
                receiver: Some(r),
                indices,
                value,
                compound,
                operand: true,
                ..
            } => {
                let (r, indices, value, compound) =
                    (*r, indices.clone(), *value, compound.clone());
                self.index_write_value_type(ast, r, &indices, value, &compound, env, interner)
            }
            _ => self.type_of(ast, id, env, interner),
        }
    }

    /// Three-valued truthiness of a predicate's type for branch elision
    /// (reference `Narrowing.predicate_certainty`): `Some(false)` for the only
    /// falsey values (`nil` / `false`), `Some(true)` for a value that is always
    /// truthy in Ruby (any Nominal / shape / non-nil-non-false Constant), and
    /// `None` (keep both branches) for anything whose truthiness is not statically
    /// decided (`Dynamic` / `Top` / a union / `bool`). Deliberately no more
    /// aggressive than the reference: a union is always `None`, so rigor-rs never
    /// elides a branch the reference keeps (which could only cost a witness, never
    /// add a false one).
    /// `Narrowing.predicate_certainty` (`narrowing.rb:134`): whether the
    /// predicate's TYPE proves the branch — `Some(true)` when the falsey
    /// fragment is `Bot` (always truthy), `Some(false)` when the truthy one
    /// is (always falsey), `None` when both edges survive OR the type is
    /// `Bot` itself ("bot does not count as certainty"). The flow evaluator
    /// uses this to keep only the live arm (rigor-rs#368).
    pub(crate) fn predicate_certainty(
        &self,
        ty: TypeId,
        interner: &mut Interner,
    ) -> Option<bool> {
        if matches!(interner.get(ty), Type::Bottom) {
            return None;
        }
        // `%a{implicitly-returns-nil}` reads as non-nil for dispatch, but the
        // reference's OptimisticOrigin mark explicitly vetoes branch certainty
        // for it. The veto belongs here rather than in `narrow_falsey`: the
        // reference deliberately keeps ordinary truthiness narrowing unchanged
        // so `||=`/`&&=` do not inherit the uncertainty.
        if matches!(
            interner.get(ty),
            Type::Refined { refinement, .. }
                if *refinement == rigor_types::RefinementId::OPTIMISTIC_NIL_FREE
        ) {
            return None;
        }
        let truthy = self.narrow_truthy(ty, interner);
        let falsey = self.narrow_falsey(ty, interner);
        let truthy_bot = matches!(interner.get(truthy), Type::Bottom);
        let falsey_bot = matches!(interner.get(falsey), Type::Bottom);
        if truthy_bot && !falsey_bot {
            Some(false)
        } else if !truthy_bot && falsey_bot {
            Some(true)
        } else {
            None
        }
    }

    /// The truthiness of `predicate` when its type decides it (`if true`,
    /// `if 1 > 2`, `if @x.to_s`), as `type_of(If)` elides the dead arm on.
    pub fn known_polarity(
        &self,
        ast: &LoweredAst,
        env: &TypeEnv,
        predicate: NodeId,
        interner: &mut Interner,
    ) -> Option<bool> {
        let ty = self.type_of(ast, predicate, env, interner);
        self.predicate_polarity(interner, ty)
    }

    /// `Narrowing.predicate_certainty` is the single owner of branch
    /// certainty: a union whose members are all falsey (e.g. a failed
    /// `FalseClass` joined with `NilClass`) is falsey on the reference, and
    /// `NilClass` / `FalseClass` nominals are falsey rather than truthy.
    pub(crate) fn predicate_polarity(&self, interner: &mut Interner, ty: TypeId) -> Option<bool> {
        self.predicate_certainty(ty, interner)
    }

    /// Intern a bare `Nominal { class }` for a registered core class name, or
    /// `Dynamic[top]` if the index doesn't register it. Used to type a literal
    /// container (array/hash) so a typo'd method on it resolves against the real
    /// RBS for that class, while staying silent if the class is somehow unknown.
    pub(crate) fn nominal_or_untyped(&self, class_name: &str, interner: &mut Interner) -> TypeId {
        match self.index.class_id(class_name) {
            Some(class) => interner.intern(Type::Nominal { class, args: vec![] }),
            None => interner.untyped(),
        }
    }

    /// rigor-rs#910 — the `in_source_constants` rung for a `ConstantRead`:
    /// the type of the file's own `=` writes of `name`, unioned, or `None`.
    /// The returned bool is whether the resolved constant is NAMESPACED —
    /// the caller answers a namespaced winner before the singleton gates
    /// and a toplevel one after them (the reference's per-candidate
    /// `constant_type_at` order: `singleton_for_name` / discovered classes,
    /// then `in_source_constants`).
    ///
    /// `None` while `const_rvalue_typing` is set: the reference types each
    /// rvalue under a scope the accumulator is installed into only after
    /// the walk, so a read inside an rvalue never sees another write's
    /// typed value (`B = Object.new; A = B` is silent in the oracle).
    /// `None` too when a DECL rung owns the resolved name — a project or
    /// RBS `class`/`module` at the candidate outranks
    /// `in_source_constants` (`constant_type_at` consults it first).
    fn typed_constant(
        &self,
        ast: &LoweredAst,
        name: &str,
        prefix: &[String],
        rooted: bool,
        interner: &mut Interner,
    ) -> Option<(TypeId, bool)> {
        if self.const_rvalue_typing.get() > 0 {
            return None;
        }
        let file = ast.file_key();
        let w = if name.contains("::") {
            self.source
                .qualified_typed_const_write(name, prefix, file, rooted)?
        } else {
            self.source.typed_const_write(name, prefix, file, rooted)?
        };
        if self.source.project_declares_constant(&w.qualified)
            || self.index.knows_qualified_class(&w.qualified)
        {
            return None;
        }
        let ty = self.in_source_const_type(ast, w, interner);
        Some((ty, w.qualified.contains("::")))
    }

    /// rigor-rs#910 — the ancestor-candidate spelling of
    /// [`Self::typed_constant`] (`Base::X` reached through `class Sub <
    /// Base`): the decl rungs are checked by the caller, the file gate is
    /// the same per-file one `literal_constant_at` applies.
    fn typed_constant_at(
        &self,
        ast: &LoweredAst,
        qualified: &str,
        file: &FileKey,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if self.const_rvalue_typing.get() > 0 {
            return None;
        }
        let w = self.source.typed_const_write_at(qualified, file)?;
        Some(self.in_source_const_type(ast, w, interner))
    }

    /// rigor-rs#910 — the reference's `record_constant_write` accumulator:
    /// `EmptySeed.erase(node, body_scope.type_of(node.value))` unioned over
    /// every `=` write of the constant in the file. The rvalues type under
    /// an EMPTY env — the census scope carries no locals, so a `X = y`
    /// rvalue lands `Dynamic[top]` exactly as the reference's does — with
    /// `const_rvalue_typing` set for the duration (the in-source table is
    /// not installed while rvalues type) and the call memo bypassed (see
    /// [`Typer::type_of`]). The file's own mutation census wraps the union
    /// in `Dynamic` — the reference's `widen_mutated_constants`.
    ///
    /// [`Typer::type_of`]: Self::type_of
    fn in_source_const_type(
        &self,
        ast: &LoweredAst,
        w: &crate::source_index::TypedConstWrite,
        interner: &mut Interner,
    ) -> TypeId {
        self.const_rvalue_typing
            .set(self.const_rvalue_typing.get() + 1);
        let env = TypeEnv::new();
        let mut members = Vec::with_capacity(w.values.len());
        for &rhs in &w.values {
            members.push(match self.empty_seed_nominal(ast, rhs, interner) {
                Some(t) => t,
                None => self.type_of(ast, rhs, &env, interner),
            });
        }
        self.const_rvalue_typing
            .set(self.const_rvalue_typing.get() - 1);
        let ty = rigor_types::Algebra::union(interner, &members);
        self.apply_const_mutation(interner, ty, &w.mutation)
    }

    /// rigor-rs#910 — `EmptySeed.erase` (`scope_indexer/empty_seed.rb`): a
    /// constant seeded with an empty literal is the accumulator idiom —
    /// the census records it without its emptiness: `[]` as
    /// `Array[untyped]`, `{}` as `Hash[untyped, untyped]`, `""` (and `+""`,
    /// `X.dup` of a seed) as `String`. `Some(ty)` is the erased carrier;
    /// `None` is no empty seed and the caller `type_of`s the rvalue.
    /// `String.new`/`Array.new`/`Hash.new` already type as their nominal.
    fn empty_seed_nominal(
        &self,
        ast: &LoweredAst,
        node: NodeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // The reference's `empty_seed?` reads the raw syntax: a seed literal
        // wrapped in parens is a ParenthesesNode, never the String/Array/Hash
        // spelling it holds — `X = ("")` renders `for ""`, `X = ([])` `for
        // []`. The lowering unwraps single-statement parens, so the marker is
        // what keeps those spellings out of the erase.
        if ast.paren_unwrapped(node) {
            return None;
        }
        let nominal = |name: &str, args: Vec<TypeId>, interner: &mut Interner| {
            match self.index.class_id(name) {
                Some(class) => interner.intern(Type::Nominal { class, args }),
                None => interner.untyped(),
            }
        };
        match ast.get(node) {
            Node::StringLit { value, .. } if value.is_empty() => {
                Some(nominal("String", vec![], interner))
            }
            Node::ArrayLit { elements, .. } if elements.is_empty() => {
                let u = interner.untyped();
                Some(nominal("Array", vec![u], interner))
            }
            Node::HashLit { elements, .. } if elements.is_empty() => {
                let u = interner.untyped();
                Some(nominal("Hash", vec![u, u], interner))
            }
            // `X.dup` of a seed keeps the seed's erased carrier (`"".dup` ⇒
            // `for String`); the parens check on entry already handles
            // `("").dup` ⇒ `for ""`.
            Node::Call { receiver: Some(r), method, args, block_body, .. }
                if method == "dup" && args.is_empty() && block_body.is_empty() =>
            {
                self.empty_seed_nominal(ast, *r, interner)
            }
            // `+""` — the unfrozen empty String the accumulator idiom spells
            // under `# frozen_string_literal: true` — erases like `"")` UNLESS
            // the receiver was parenthesized: `+""` ⇒ `for String` but
            // `+("")` ⇒ `for ""` (both measured).
            Node::Call { receiver: Some(r), method, args, block_body, .. }
                if method == "+@"
                    && args.is_empty()
                    && block_body.is_empty()
                    && !ast.paren_unwrapped(*r)
                    && matches!(
                        ast.get(*r),
                        Node::StringLit { value, .. } if value.is_empty()
                    ) =>
            {
                Some(nominal("String", vec![], interner))
            }
            _ => None,
        }
    }

    /// Read a foreign published scalar solely for a direct undefined-method
    /// witness. #644's `PublishedConstantGuard` withholds truthiness/flow
    /// conclusions from those values while still letting a direct read dispatch
    /// on them. Until that provenance is ported, do not put foreign values into
    /// the general typer, or follow aliases to recover one here.
    pub fn published_constant_receiver(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let Node::ConstantRead { name, span, dynamic_base: false, rooted, .. } = ast.get(receiver) else {
            return None;
        };
        match self.scalar_constant_read(ast, name, self.enclosing_prefix(*span), *rooted, true, interner) {
            ScalarConstantRead::Answer(ty) => Some(ty),
            ScalarConstantRead::Stop | ScalarConstantRead::Miss => None,
        }
    }

    // The new literal rung reads the same candidate order as Reflection. A
    // candidate bound by another source is a stop, not permission to find
    // a scalar in a lower scope. That stop must be visible to the caller:
    // falling through to C5 would revive one arm of a union the reference
    // types together.
    /// K5 (#1185): `ConstantRead` through the recorded nesting ladder.
    #[allow(clippy::too_many_arguments)]
    fn type_constant_read_on_ladder(
        &self,
        ast: &LoweredAst,
        name: &str,
        span: rigor_parse::Span,
        rooted: bool,
        interner: &mut Interner,
    ) -> TypeId {
        let (nesting, enclosing) = self.constant_read_context(ast, span);
        let enclosing_s = enclosing.as_deref();
        match self.scalar_constant_read_ladder(
            ast, name, &nesting, enclosing_s, rooted, false, interner,
        ) {
            ScalarConstantRead::Answer(ty) => return ty,
            ScalarConstantRead::Stop => return interner.untyped(),
            ScalarConstantRead::Miss => {}
        }
        let resolved = self
            .source
            .resolve_ladder_name(name, &nesting, enclosing_s, rooted);
        if let Some(q) = resolved.as_deref() {
            if let Some(lit) = self.source.literal_constant_at(q, ast.file_key()) {
                return self.intern_const_lit(lit, interner);
            }
        }
        let mut deferred_const: Option<TypeId> = None;
        if let Some(q) = resolved.as_deref() {
            if let Some(ty) = self.typed_constant_at(ast, q, ast.file_key(), interner) {
                if q.contains("::") {
                    return ty;
                }
                deferred_const = Some(ty);
            }
        }
        let prefix = self.enclosing_prefix(span);
        let ns_boundaries = self.enclosing_ns_boundaries(span);
        // C1 / ancestor preemption stay on the peel + write-namespace gate
        // (`constant_shadowed_except_toplevel_reopen`). The ladder names a
        // constant; minting a source Singleton for every hit fired Group.where
        // / Lib::Logger.spni / Integer.upcase (multiwrite) as UM. type_dot_new
        // still mints project `.new` from the resolved name.
        if !name.is_empty()
            && self.index.knows_toplevel_class(name)
            && (rooted
                || (!self.source.constant_shadowed_except_toplevel_reopen(
                    name,
                    prefix,
                    &ns_boundaries,
                ) && !self.toplevel_answer_preempted(name, prefix, &ns_boundaries)))
        {
            if let Some(class) = self.source.class_id(name) {
                return interner.intern(Type::Singleton(class));
            }
        }
        if name.contains("::")
            && self.index.knows_qualified_class(name)
            && !self.source.constant_shadowed(name, prefix)
            && (rooted || !self.toplevel_answer_preempted(name, prefix, &ns_boundaries))
        {
            if let Some(class) = self.source.class_id(name) {
                return interner.intern(Type::Singleton(class));
            }
        }
        if let Some(ty) = deferred_const {
            return ty;
        }
        if !self
            .source
            .constant_write_shadows_ladder(name, &nesting, rooted)
        {
            if let Some(ty) =
                self.constant_for_name_ladder(ast, name, &nesting, enclosing_s, rooted, ast.file_key(), interner)
            {
                return ty;
            }
        }
        interner.untyped()
    }

    /// K5: `constant_for_name` over recorded nesting entries, innermost first.
    #[allow(clippy::too_many_arguments)]
    fn constant_for_name_ladder(
        &self,
        ast: &LoweredAst,
        name: &str,
        nesting: &crate::const_resolver::Nesting,
        enclosing: Option<&str>,
        rooted: bool,
        file: &FileKey,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let bound = |candidate: &str| -> bool {
            self.source.project_declares_constant(candidate)
                || self.index.knows_qualified_class(candidate)
        };
        if !rooted {
            if let crate::const_resolver::Nesting::Recorded(chain) = nesting {
                for entry in chain {
                    let candidate = format!("{entry}::{name}");
                    if bound(&candidate) {
                        return None;
                    }
                    if let Some(ty) = self.constant_type_for(&candidate, interner) {
                        return Some(ty);
                    }
                }
            }
            if let Some(prefix) = enclosing.filter(|p| !p.is_empty()) {
                let hit = self.agreed_ancestor_hit(prefix, |scopes| {
                    self.first_ancestor_hit(ast, scopes, name, file, interner)
                });
                match hit {
                    Some((_, AncestorHit::Answer(ty))) => return Some(ty),
                    Some((_, AncestorHit::HardStop | AncestorHit::Stop)) => return None,
                    None => {}
                }
            }
        }
        if bound(name) {
            return None;
        }
        self.constant_type_for(name, interner)
    }

    #[allow(clippy::too_many_arguments)]
    fn scalar_constant_read_ladder(
        &self,
        ast: &LoweredAst,
        name: &str,
        nesting: &crate::const_resolver::Nesting,
        enclosing: Option<&str>,
        rooted: bool,
        foreign: bool,
        interner: &mut Interner,
    ) -> ScalarConstantRead {
        if self.const_rvalue_typing.get() != 0 || !self.source.has_scalar_const_write(name, foreign) {
            return ScalarConstantRead::Miss;
        }
        fn finish(hit: Option<AncestorHit>) -> ScalarConstantRead {
            match hit {
                Some(AncestorHit::Answer(ty)) => ScalarConstantRead::Answer(ty),
                Some(AncestorHit::HardStop) => ScalarConstantRead::Stop,
                Some(AncestorHit::Stop) => ScalarConstantRead::Miss,
                None => ScalarConstantRead::Miss,
            }
        }
        let mut candidate = |key: &str| {
            if self.source.project_declares_constant(key)
                || self.index.knows_qualified_class(key)
                || self.index.knows_toplevel_class(key)
            {
                return Some(AncestorHit::Stop);
            }
            match self.source.scalar_const_write(key, ast.file_key(), foreign) {
                crate::source_index::ScalarConstWrite::Value(write) => {
                    let ty = self.intern_const_write_literal(write, interner);
                    return Some(AncestorHit::Answer(ty));
                }
                crate::source_index::ScalarConstWrite::Stop => return Some(AncestorHit::HardStop),
                crate::source_index::ScalarConstWrite::Miss => {}
            }
            if self.source.exact_path_const_write_key_contains(key) {
                return Some(AncestorHit::HardStop);
            }
            if self.source.exact_const_write_key_contains(key) {
                return Some(AncestorHit::Stop);
            }
            if self.constant_type_for(key, interner).is_some() {
                return Some(AncestorHit::Stop);
            }
            None
        };
        if rooted {
            return finish(candidate(name));
        }
        if let crate::const_resolver::Nesting::Lost = nesting {
            return ScalarConstantRead::Miss;
        }
        if let crate::const_resolver::Nesting::Recorded(chain) = nesting {
            for entry in chain {
                if let Some(hit) = candidate(&format!("{entry}::{name}")) {
                    return finish(Some(hit));
                }
            }
        }
        if let Some(prefix) = enclosing.filter(|p| !p.is_empty()) {
            if let Some((_, hit)) = self.agreed_ancestor_hit(prefix, |scopes| {
                scopes.iter().find_map(|owner| {
                    candidate(&format!("{owner}::{name}")).map(|hit| (owner.clone(), hit))
                })
            }) {
                return finish(Some(hit));
            }
        }
        finish(candidate(name))
    }

    fn scalar_constant_read(
        &self,
        ast: &LoweredAst,
        name: &str,
        prefix: &[String],
        rooted: bool,
        foreign: bool,
        interner: &mut Interner,
    ) -> ScalarConstantRead {
        if self.const_rvalue_typing.get() != 0 || !self.source.has_scalar_const_write(name, foreign) {
            return ScalarConstantRead::Miss;
        }
        fn finish(hit: Option<AncestorHit>) -> ScalarConstantRead {
            match hit {
                Some(AncestorHit::Answer(ty)) => ScalarConstantRead::Answer(ty),
                Some(AncestorHit::HardStop) => ScalarConstantRead::Stop,
                // A class/RBS/predefined binding is already the lower rung's
                // own answer. It ends the scalar walk softly; it must not
                // suppress the existing constant typer.
                Some(AncestorHit::Stop) => ScalarConstantRead::Miss,
                None => ScalarConstantRead::Miss,
            }
        }
        let mut candidate = |key: &str| {
            if self.source.project_declares_constant(key)
                || self.index.knows_qualified_class(key)
                || self.index.knows_toplevel_class(key)
            {
                return Some(AncestorHit::Stop);
            }
            match self.source.scalar_const_write(key, ast.file_key(), foreign) {
                crate::source_index::ScalarConstWrite::Value(write) => {
                    let ty = self.intern_const_write_literal(write, interner);
                    return Some(AncestorHit::Answer(ty));
                }
                crate::source_index::ScalarConstWrite::Stop => return Some(AncestorHit::HardStop),
                crate::source_index::ScalarConstWrite::Miss => {}
            }
            if self.source.exact_path_const_write_key_contains(key) {
                return Some(AncestorHit::HardStop);
            }
            if self.source.exact_const_write_key_contains(key) {
                return Some(AncestorHit::Stop);
            }
            if self.constant_type_for(key, interner).is_some() {
                return Some(AncestorHit::Stop);
            }
            None
        };
        if !rooted && !prefix.is_empty() {
            for i in (1..=prefix.len()).rev() {
                if let Some(hit) = candidate(&crate::source_index::qualify(&prefix[..i], name)) {
                    return finish(Some(hit));
                }
            }
            if let Some((_, hit)) = self.agreed_ancestor_hit(&prefix.join("::"), |scopes| {
                scopes.iter().find_map(|owner| {
                    candidate(&format!("{owner}::{name}")).map(|hit| (owner.clone(), hit))
                })
            }) {
                return finish(Some(hit));
            }
        }
        finish(candidate(name))
    }

    /// Type one syntactically harvested constant literal. The empty-seed
    /// erase applies only to the write's own RHS: a nested empty literal is
    /// still an exact empty tuple/shape/string, and a `.freeze` tail is never
    /// an accumulator seed.
    fn intern_const_write_literal(
        &self,
        write: &crate::source_index::ScalarWrite,
        interner: &mut Interner,
    ) -> TypeId {
        let ty = self.intern_const_write_literal_at(&write.literal, true, interner);
        self.apply_const_mutation(interner, ty, &write.mutation)
    }

    fn intern_const_write_literal_at(
        &self,
        literal: &ConstWriteLiteral,
        top_level: bool,
        interner: &mut Interner,
    ) -> TypeId {
        let nominal = |name: &str, args: Vec<TypeId>, interner: &mut Interner| {
            match self.index.class_id(name).or_else(|| self.source.class_id(name)) {
                Some(class) => interner.intern(Type::Nominal { class, args }),
                None => interner.untyped(),
            }
        };
        match literal {
            ConstWriteLiteral::Integer(v) => interner.intern(Type::Constant(Scalar::Int(*v))),
            ConstWriteLiteral::BigInt(v) => {
                interner.intern(Type::Constant(Scalar::BigInt(v.clone())))
            }
            ConstWriteLiteral::Float(bits) => {
                interner.intern(Type::Constant(Scalar::Float(f64::from_bits(*bits))))
            }
            ConstWriteLiteral::Symbol(v) => interner.intern(Type::Constant(Scalar::Sym(v.clone()))),
            ConstWriteLiteral::Bool(v) => interner.intern(Type::Constant(Scalar::Bool(*v))),
            ConstWriteLiteral::Nil => interner.intern(Type::Constant(Scalar::Nil)),
            ConstWriteLiteral::Str(v) if top_level && v.is_empty() => nominal("String", vec![], interner),
            ConstWriteLiteral::Str(v) => interner.intern(Type::Constant(Scalar::Str(v.clone()))),
            ConstWriteLiteral::Array(elements) if top_level && elements.is_empty() => {
                let untyped = interner.untyped();
                nominal("Array", vec![untyped], interner)
            }
            ConstWriteLiteral::Array(elements) => {
                let elements = elements
                    .iter()
                    .map(|element| self.intern_const_write_literal_at(element, false, interner))
                    .collect();
                interner.intern(Type::Tuple(elements))
            }
            ConstWriteLiteral::Hash(members) if top_level && members.is_empty() => {
                let untyped = interner.untyped();
                nominal("Hash", vec![untyped, untyped], interner)
            }
            ConstWriteLiteral::Hash(members) => {
                let mut shape: Vec<ShapeMember> = Vec::with_capacity(members.len());
                for (key, value) in members {
                    let key = match key {
                        ConstWriteHashKey::Integer(v) => ShapeKey::Int(*v),
                        ConstWriteHashKey::BigInt(v) => ShapeKey::BigInt(v.clone()),
                        ConstWriteHashKey::Float(bits) => ShapeKey::Float(*bits),
                        ConstWriteHashKey::Symbol(v) => ShapeKey::Sym(v.clone()),
                        ConstWriteHashKey::Str(v) => ShapeKey::Str(v.clone()),
                        ConstWriteHashKey::Bool(v) => ShapeKey::Bool(*v),
                        ConstWriteHashKey::Nil => ShapeKey::Nil,
                    };
                    let value = self.intern_const_write_literal_at(value, false, interner);
                    if let Some(member) = shape.iter_mut().find(|member| member.key == key) {
                        member.value = value;
                    } else {
                        shape.push(ShapeMember { key, value, optional: false });
                    }
                }
                interner.intern(Type::HashShape(shape, false))
            }
            ConstWriteLiteral::Frozen(inner) => self.intern_const_write_literal_at(inner, false, interner),
        }
    }

    /// rigor-rs#878 — `Environment#constant_for_name` (`environment.rb:838`)
    /// fused with `constant_type_at`'s per-candidate binding check
    /// (`reflection.rb`): for EACH candidate the reference's
    /// `singleton_for_name(candidate) || in_source_constants[candidate]`
    /// rungs answer first — a `class`/`module`/`sig` decl or a `=` write
    /// binding ANY candidate ends the walk (the reference's rung types or
    /// declines there; it never skips to a lower candidate's
    /// `constant_for_name`). Only an unbound candidate consults the
    /// constant-value rungs — `PredefinedConstantRefinements` tier 1
    /// ([`folded_float_constant`]), tier 2 (`RUNTIME_STRING_CONSTANTS`,
    /// [`runtime_string_constant`]) then `rbs_loader.constant_type`
    /// ([`Self::rbs_constant_type`]) — in innermost-scope-out order.
    /// `rooted` reads (`::X`) take the bare name alone, exactly like
    /// [`SourceIndex::constant_write_shadows`]. `None` leaves the caller at
    /// `Dynamic[top]`.
    ///
    /// The write half of the binding check is the caller's
    /// `constant_write_shadows` gate (the `constant_shadowers` census —
    /// value-blind, cross-file). The decl half lives here because it is
    /// per-candidate: a project `module ENV` must not leave `ENV` reading
    /// `ENVClass`, and a project `class RUBY_VERSION` must not leave
    /// `RUBY_VERSION` reading `non-empty-string` — both measured as port
    /// emissions where the oracle is silent (rigor-rs#878 review).
    /// [`SourceIndex::project_declares_constant`] is the decl half — the
    /// exact qualified match (`knows_discovered_decl`) plus the
    /// walk-gap `classes` fallback, applied per candidate so a project
    /// `M::ARGV` does not bind the toplevel `ARGV` candidate.
    /// `knows_qualified_class` covers project `sig/` decls (a bundled
    /// sig class can never be the name of a bundled constant decl — and
    /// the reference would answer `singleton` there first anyway).
    ///
    /// [`SourceIndex::project_declares_constant`]: crate::SourceIndex::project_declares_constant
    ///
    /// [`SourceIndex::constant_write_shadows`]: crate::SourceIndex::constant_write_shadows
    fn constant_for_name(
        &self,
        ast: &LoweredAst,
        name: &str,
        prefix: &[String],
        rooted: bool,
        file: &FileKey,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // `Some` ends the walk on a project/RBS binding (the type lives on
        // rungs the port answers earlier — singleton gates — or declines
        // as Dynamic); `None` consults the value rungs for the candidate.
        let bound = |candidate: &str| -> bool {
            self.source.project_declares_constant(candidate)
                || self.index.knows_qualified_class(candidate)
        };
        if !rooted {
            // Step 1 — innermost lexical scope outward: `prefix[..len]::name`
            // first — Ruby's `Module.nesting` walk.
            for i in (1..=prefix.len()).rev() {
                let candidate = crate::source_index::qualify(&prefix[..i], name);
                if bound(&candidate) {
                    return None;
                }
                if let Some(ty) = self.constant_type_for(&candidate, interner) {
                    return Some(ty);
                }
            }
            // Step 2 (upstream #354, `ancestor_constant_type`) — the
            // ancestors of the innermost cresting scope, which Ruby
            // consults BEFORE the top level: `class Sub < Base; K` reaches
            // `Base::K`, so a `Base::K` write must stop the `K` rungs below
            // (the `ARGV = $x` in `class Base` FP — rigor-rs#878 review).
            // rigor-rs#905 — the scope order is `agreed_ancestor_hit`'s:
            // the resolution chain's RUBY order (a class's prepend region,
            // its include region latest-statement-nearest, then the
            // superclass — each module's own chain spliced in where its
            // statement lands, so `class Sub < Base; include A` with `A`
            // including `M` consults `M` BEFORE `Base`) where the port can
            // vouch for it, `MasterOrder.breadth_first`'s order where it
            // cannot. [`SourceIndex::constant_scope_worlds`] packages the
            // two plus the retro world `chain.settle` compares the one
            // settle-able fork against.
            let innermost = prefix.join("::");
            if !innermost.is_empty() {
                let hit = self.agreed_ancestor_hit(&innermost, |scopes| {
                    self.first_ancestor_hit(ast, scopes, name, file, interner)
                });
                match hit {
                    Some((_, AncestorHit::Answer(ty))) => return Some(ty),
                    // The census stop is a HIT whose answer is silence: the
                    // candidate binds, so no lower rung — and not the
                    // top-level step 3 — may answer for it.
                    Some((_, AncestorHit::Stop | AncestorHit::HardStop)) => return None,
                    None => {}
                }
            }
        }
        if bound(name) {
            return None;
        }
        self.constant_type_for(name, interner)
    }

    fn agreed_ancestor_hit(
        &self,
        innermost: &str,
        mut first_hit: impl FnMut(&[String]) -> Option<(String, AncestorHit)>,
    ) -> Option<(String, AncestorHit)> {
        use crate::source_index::ConstantScopeWorlds;
        match self.source.constant_scope_worlds(innermost) {
            ConstantScopeWorlds::Settled { scopes, retro } => {
                let hit = first_hit(&scopes);
                // A single settle-able fork keeps its result only if the
                // retro world hits the same owner; otherwise use master order.
                let stands = match retro {
                    None => true,
                    Some(retro) => first_hit(&retro).as_ref().map(|(owner, _)| owner)
                        == hit.as_ref().map(|(owner, _)| owner),
                };
                if stands {
                    hit
                } else {
                    first_hit(&self.source.master_constant_scopes(innermost))
                }
            }
            ConstantScopeWorlds::Master(scopes) => first_hit(&scopes),
        }
    }

    /// rigor-rs#905 — `first_ancestor_hit`: the first scope name whose
    /// `<scope>::<name>` candidate any source binds, walking `scopes` in
    /// order, paired with what the candidate answered. The rung order per
    /// candidate is the one step 2 already used: the same-file literal
    /// write first (`Base::K = 5` + `class Sub < Base; K` → `for 5`), then
    /// rigor-rs#910's typed half (`Base::X = Object.new` ⇒ `for Object`,
    /// only while no decl rung binds the candidate), the census write/decl
    /// STOP, then `constant_type_for`'s folded and RBS constant tables.
    ///
    /// [`AncestorHit::Stop`] is a HIT for settle purposes — the reference's
    /// `constant_type_at` answers `WRITTEN_CANDIDATE` there, truthy — so
    /// its owner is what the retro-world comparison reads, and the caller
    /// renders it as silence (the rung declines, `Dynamic[top]`).
    fn first_ancestor_hit(
        &self,
        ast: &LoweredAst,
        scopes: &[String],
        name: &str,
        file: &FileKey,
        interner: &mut Interner,
    ) -> Option<(String, AncestorHit)> {
        let bound = |candidate: &str| -> bool {
            self.source.project_declares_constant(candidate)
                || self.index.knows_qualified_class(candidate)
        };
        for ancestor in scopes {
            let candidate = format!("{ancestor}::{name}");
            // `constant_type_at`'s in-source rung first: a same-file literal
            // write on the ancestor answers `for <lit>`.
            if let Some(lit) = self.source.literal_constant_at(&candidate, file) {
                return Some((
                    ancestor.clone(),
                    AncestorHit::Answer(self.intern_const_lit(lit, interner)),
                ));
            }
            // rigor-rs#910 — and the typed half of the same in-source rung:
            // above the write-stop below, but only when no decl rung binds
            // the candidate — `constant_type_at` orders singleton/discovered
            // ABOVE `in_source_constants`.
            if !bound(&candidate) {
                if let Some(ty) = self.typed_constant_at(ast, &candidate, file, interner) {
                    return Some((ancestor.clone(), AncestorHit::Answer(ty)));
                }
            }
            if self.source.constant_write_candidates_contains(&candidate)
                || bound(&candidate)
            {
                return Some((ancestor.clone(), AncestorHit::Stop));
            }
            if let Some(ty) = self.constant_type_for(&candidate, interner) {
                return Some((ancestor.clone(), AncestorHit::Answer(ty)));
            }
        }
        None
    }

    /// One candidate through the rung's three sources, in the reference's
    /// order: the tier-1 folded Float constants, the tier-2 runtime String
    /// refinements, then the RBS constant-declaration table.
    fn constant_type_for(&self, candidate: &str, interner: &mut Interner) -> Option<TypeId> {
        if let Some(value) = folded_float_constant(candidate) {
            return Some(interner.intern(Type::Constant(Scalar::Float(value))));
        }
        if runtime_string_constant(candidate) {
            // `Type::Combinator.non_empty_string` — every listed name
            // classifies to a non-empty String on the pinned host Ruby
            // (verified against ruby 4.0.5; see the table's comment). A
            // missing `String` class id degrades to `Dynamic[top]`, the same
            // silent floor as a decline.
            return Some(
                self.non_empty_string(interner)
                    .unwrap_or_else(|| interner.untyped()),
            );
        }
        self.rbs_constant_type(candidate, interner)
    }

    /// `rbs_loader.constant_type`: the interned type of the RBS constant
    /// declaration `name`, via the retained [`RbsConstantShape`] table, or
    /// `None` when no declaration covers it / its type declines (the
    /// reference's untranslatable-to-Bot answers land the same way — the
    /// read falls to `Dynamic[top]` either way).
    ///
    /// [`RbsConstantShape`]: rigor_index::RbsConstantShape
    fn rbs_constant_type(&self, name: &str, interner: &mut Interner) -> Option<TypeId> {
        let shape = self.index.constant_type(name)?;
        let ty = self.intern_const_shape(shape, interner)?;
        // `translate_constant_decl` drops a `Bot` translation (`translated
        // unless translated.is_a?(Type::Bot)`).
        if matches!(interner.get(ty), Type::Bottom) {
            return None;
        }
        Some(ty)
    }

    /// Intern a retained RBS constant type — the rigor-rs half of
    /// `RbsTypeTranslator` restricted to the shapes a constant declaration
    /// can carry. `None` (the [`RbsConstantShape::Unknown`] leaf, an
    /// unexpanded `Alias`, a class with no registry id) declines; inside an
    /// argument/element position a decline becomes the `Dynamic[top]` leaf
    /// the reference's `untyped` degrade writes there (see
    /// [`Self::shape_walk_leaf`]).
    ///
    /// [`RbsConstantShape::Unknown`]: rigor_index::RbsConstantShape::Unknown
    pub(crate) fn intern_const_shape(
        &self,
        shape: &rigor_index::RbsConstantShape,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let ctx = ConstShapeContext {
            class_name: None,
            class_id: None,
            singleton: false,
        };
        match self.walk_const_shape_at(shape, interner, false, &[], 0, ctx) {
            ShapeWalk::Static(id) => Some(id),
            ShapeWalk::Top => Some(interner.top()),
            _ => None,
        }
    }

    /// The method-return twin of [`Self::intern_const_shape`] (rigor-rs#1351):
    /// the reference's method-return translator carries the loader's alias
    /// expander and substitutes the receiver/method type variables, while its
    /// constant-declaration translator does neither. The receiver class gives
    /// `self`/`instance` their call-site context (rigor-rs#1372).
    pub(crate) fn intern_method_return_shape(
        &self,
        shape: &rigor_index::RbsConstantShape,
        interner: &mut Interner,
        type_vars: &[(&'static str, rigor_index::RbsConstantShape)],
        class_name: &str,
        singleton: bool,
    ) -> Option<TypeId> {
        let ctx = ConstShapeContext {
            class_name: Some(class_name),
            class_id: None,
            singleton,
        };
        match self.walk_const_shape_at(shape, interner, true, type_vars, 0, ctx) {
            ShapeWalk::Static(id) => Some(id),
            ShapeWalk::Top => Some(interner.top()),
            _ => None,
        }
    }

    /// [`Self::intern_method_return_shape`] with an explicit receiver class id
    /// so a `self`/`instance` return keeps the exact `ClassId` carrier the
    /// receiver was minted with (source-range vs core-range ids may name the
    /// same class).
    pub(crate) fn intern_method_return_shape_for_receiver(
        &self,
        shape: &rigor_index::RbsConstantShape,
        interner: &mut Interner,
        type_vars: &[(&'static str, rigor_index::RbsConstantShape)],
        class_name: &str,
        class_id: ClassId,
        singleton: bool,
    ) -> Option<TypeId> {
        let ctx = ConstShapeContext {
            class_name: Some(class_name),
            class_id: Some(class_id),
            singleton,
        };
        match self.walk_const_shape_at(shape, interner, true, type_vars, 0, ctx) {
            ShapeWalk::Static(id) => Some(id),
            ShapeWalk::Top => Some(interner.top()),
            _ => None,
        }
    }

    fn walk_const_shape_at(
        &self,
        shape: &rigor_index::RbsConstantShape,
        interner: &mut Interner,
        expand_aliases: bool,
        type_vars: &[(&'static str, rigor_index::RbsConstantShape)],
        depth: usize,
        ctx: ConstShapeContext<'_>,
    ) -> ShapeWalk {
        use rigor_index::RbsConstantShape as S;
        match shape {
            S::ClassInstance(name, args) => {
                let Some(class) = self
                    .index
                    .class_id(name)
                    .or_else(|| self.source.class_id(name))
                else {
                    // Reference `translate_class_instance` is a static Nominal;
                    // the port cannot name it, but its truthiness is still
                    // known (rigor-rs#1372/#1381). Keep it as a truthiness
                    // marker so an intersection stops here and a condition
                    // narrows, without inventing a class id.
                    let truthy = !matches!(
                        name.strip_prefix("::").unwrap_or(name),
                        "NilClass" | "FalseClass"
                    );
                    return ShapeWalk::Static(self.intern_static_truthiness(
                        truthy,
                        Some(name),
                        false,
                        interner,
                    ));
                };
                let args = args
                    .iter()
                    .map(|a| {
                        let walk = self.walk_const_shape_at(
                            a,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        );
                        self.shape_walk_leaf(walk, interner)
                    })
                    .collect();
                ShapeWalk::Static(interner.intern(Type::Nominal { class, args }))
            }
            S::ClassSingleton(name) => match self
                .index
                .class_id(name)
                .or_else(|| self.source.class_id(name))
            {
                Some(class) => ShapeWalk::Static(interner.intern(Type::Singleton(class))),
                None => ShapeWalk::Static(self.intern_static_truthiness(
                    true,
                    Some(name),
                    true,
                    interner,
                )),
            },
            S::Literal(scalar) => {
                ShapeWalk::Static(interner.intern(Type::Constant(scalar.clone())))
            }
            S::Nil => ShapeWalk::Static(interner.intern(Type::Constant(Scalar::Nil))),
            S::Proc => match self
                .index
                .class_id("Proc")
                .or_else(|| self.source.class_id("Proc"))
            {
                Some(class) => ShapeWalk::Static(
                    interner.intern(Type::Nominal { class, args: vec![] }),
                ),
                None => ShapeWalk::Static(self.intern_static_truthiness(
                    true,
                    Some("Proc"),
                    false,
                    interner,
                )),
            },
            S::Bool => {
                let t = interner.intern(Type::Constant(Scalar::Bool(true)));
                let f = interner.intern(Type::Constant(Scalar::Bool(false)));
                ShapeWalk::Static(self.union_members(vec![t, f], interner))
            }
            S::Optional(inner) => {
                let inner =
                    self.walk_const_shape_at(inner, interner, expand_aliases, type_vars, depth, ctx);
                self.optional_walk(inner, interner)
            }
            S::Union(members) => {
                let walks = members
                    .iter()
                    .map(|m| {
                        self.walk_const_shape_at(
                            m,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        )
                    })
                    .collect();
                self.union_walks(walks, interner)
            }
            S::Tuple(elems) => {
                let elems = elems
                    .iter()
                    .map(|e| {
                        let walk = self.walk_const_shape_at(
                            e,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        );
                        self.shape_walk_leaf(walk, interner)
                    })
                    .collect();
                ShapeWalk::Static(interner.intern(Type::Tuple(elems)))
            }
            S::Record(fields) => {
                let members = fields
                    .iter()
                    .map(|(key, ty, optional)| {
                        let walk = self.walk_const_shape_at(
                            ty,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        );
                        ShapeMember {
                            key: ShapeKey::Sym((*key).to_string()),
                            value: self.shape_walk_leaf(walk, interner),
                            optional: *optional,
                        }
                    })
                    .collect();
                ShapeWalk::Static(interner.intern(Type::HashShape(members, false)))
            }
            S::Intersection(members) => {
                let walks = members
                    .iter()
                    .map(|m| {
                        self.walk_const_shape_at(
                            m,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        )
                    })
                    .collect();
                self.intersection_walks(walks)
            }
            S::Top => ShapeWalk::Top,
            S::Bot => ShapeWalk::Static(interner.intern(Type::Bottom)),
            S::Alias(name, args) => {
                if !expand_aliases || depth >= 8 {
                    return ShapeWalk::Dynamic;
                }
                let Some(rhs) = self.index.resolve_type_alias(name).cloned() else {
                    return ShapeWalk::Dynamic;
                };
                let params = self.index.type_alias_params(name);
                let arg_shapes: Vec<rigor_index::RetainedParamType> = args
                    .iter()
                    .map(Self::const_shape_to_retained)
                    .collect();
                let expanded = match params {
                    Some(params)
                        if !params.is_empty() && params.len() == arg_shapes.len() =>
                    {
                        let subst: Vec<(&'static str, rigor_index::RetainedParamType)> =
                            params
                                .iter()
                                .zip(arg_shapes.iter())
                                .map(|(p, a)| (*p, a.clone()))
                                .collect();
                        rhs.substitute_vars(&subst)
                    }
                    _ => rhs,
                };
                self.walk_retained_const_at(
                    &expanded,
                    interner,
                    expand_aliases,
                    type_vars,
                    depth + 1,
                    ctx,
                )
            }
            S::Variable(name) => type_vars
                .iter()
                .find(|(n, _)| *n == *name)
                .map(|(_, bound)| {
                    self.walk_const_shape_at(
                        bound,
                        interner,
                        expand_aliases,
                        type_vars,
                        depth + 1,
                        ctx,
                    )
                })
                .unwrap_or(ShapeWalk::Dynamic),
            S::SelfType | S::InstanceType => {
                let Some(class_name) = ctx.class_name else {
                    return ShapeWalk::Dynamic;
                };
                let singleton_ctx = matches!(shape, S::SelfType) && ctx.singleton;
                let Some(class) = ctx.class_id.or_else(|| {
                    self.index
                        .class_id(class_name)
                        .or_else(|| self.source.class_id(class_name))
                }) else {
                    return ShapeWalk::Static(self.intern_static_truthiness(
                        true,
                        Some(class_name),
                        singleton_ctx,
                        interner,
                    ));
                };
                if singleton_ctx {
                    ShapeWalk::Static(interner.intern(Type::Singleton(class)))
                } else {
                    ShapeWalk::Static(interner.intern(Type::Nominal {
                        class,
                        args: vec![],
                    }))
                }
            }
            S::Unknown => ShapeWalk::Dynamic,
        }
    }

    fn walk_retained_const_at(
        &self,
        t: &rigor_index::RetainedParamType,
        interner: &mut Interner,
        expand_aliases: bool,
        type_vars: &[(&'static str, rigor_index::RbsConstantShape)],
        depth: usize,
        ctx: ConstShapeContext<'_>,
    ) -> ShapeWalk {
        use rigor_index::RetainedParamType as R;
        match t {
            R::ClassInstance(name, args) => {
                let Some(class) = self
                    .index
                    .class_id(name)
                    .or_else(|| self.source.class_id(name))
                else {
                    let truthy = !matches!(
                        name.strip_prefix("::").unwrap_or(name),
                        "NilClass" | "FalseClass"
                    );
                    return ShapeWalk::Static(self.intern_static_truthiness(
                        truthy,
                        Some(name),
                        false,
                        interner,
                    ));
                };
                let args = args
                    .iter()
                    .map(|a| {
                        let walk = self.walk_retained_const_at(
                            a,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        );
                        self.shape_walk_leaf(walk, interner)
                    })
                    .collect();
                ShapeWalk::Static(interner.intern(Type::Nominal { class, args }))
            }
            R::Alias(name, args) => {
                if !expand_aliases || depth >= 8 {
                    return ShapeWalk::Dynamic;
                }
                let Some(rhs) = self.index.resolve_type_alias(name).cloned() else {
                    return ShapeWalk::Dynamic;
                };
                let params = self.index.type_alias_params(name);
                let expanded = match params {
                    Some(params) if !params.is_empty() && params.len() == args.len() => {
                        let subst: Vec<(&'static str, R)> =
                            params.iter().zip(args.iter()).map(|(p, a)| (*p, a.clone())).collect();
                        rhs.substitute_vars(&subst)
                    }
                    _ => rhs,
                };
                self.walk_retained_const_at(
                    &expanded,
                    interner,
                    expand_aliases,
                    type_vars,
                    depth + 1,
                    ctx,
                )
            }
            R::Interface(_, _) => ShapeWalk::Dynamic,
            R::Variable(name) => type_vars
                .iter()
                .find(|(n, _)| *n == *name)
                .map(|(_, bound)| {
                    self.walk_const_shape_at(
                        bound,
                        interner,
                        expand_aliases,
                        type_vars,
                        depth + 1,
                        ctx,
                    )
                })
                .unwrap_or(ShapeWalk::Dynamic),
            R::Union(members) => {
                let walks = members
                    .iter()
                    .map(|m| {
                        self.walk_retained_const_at(
                            m,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        )
                    })
                    .collect();
                self.union_walks(walks, interner)
            }
            R::Optional(inner) => {
                let inner = self.walk_retained_const_at(
                    inner,
                    interner,
                    expand_aliases,
                    type_vars,
                    depth,
                    ctx,
                );
                self.optional_walk(inner, interner)
            }
            R::Intersection(members) => {
                let walks = members
                    .iter()
                    .map(|m| {
                        self.walk_retained_const_at(
                            m,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        )
                    })
                    .collect();
                self.intersection_walks(walks)
            }
            R::Tuple(members) => {
                let elems = members
                    .iter()
                    .map(|m| {
                        let walk = self.walk_retained_const_at(
                            m,
                            interner,
                            expand_aliases,
                            type_vars,
                            depth,
                            ctx,
                        );
                        self.shape_walk_leaf(walk, interner)
                    })
                    .collect();
                ShapeWalk::Static(interner.intern(Type::Tuple(elems)))
            }
            R::Literal(scalar) => {
                ShapeWalk::Static(interner.intern(Type::Constant(scalar.clone())))
            }
            R::Bool => {
                let t = interner.intern(Type::Constant(Scalar::Bool(true)));
                let f = interner.intern(Type::Constant(Scalar::Bool(false)));
                ShapeWalk::Static(self.union_members(vec![t, f], interner))
            }
            R::Singleton(name) => {
                let class = self
                    .index
                    .class_id(name)
                    .or_else(|| self.source.class_id(name));
                match class {
                    Some(class) => ShapeWalk::Static(interner.intern(Type::Singleton(class))),
                    None => ShapeWalk::Static(self.intern_static_truthiness(
                        true,
                        Some(name),
                        true,
                        interner,
                    )),
                }
            }
            R::Record(_) => ShapeWalk::Static(self.intern_static_truthiness(
                true,
                None,
                false,
                interner,
            )),
            R::Proc(_) => match self
                .index
                .class_id("Proc")
                .or_else(|| self.source.class_id("Proc"))
            {
                Some(class) => ShapeWalk::Static(
                    interner.intern(Type::Nominal { class, args: vec![] }),
                ),
                None => ShapeWalk::Static(self.intern_static_truthiness(
                    true,
                    Some("Proc"),
                    false,
                    interner,
                )),
            },
            R::Other(text) => {
                let s = text.trim();
                match s {
                    "nil" => ShapeWalk::Static(interner.intern(Type::Constant(Scalar::Nil))),
                    "true" => ShapeWalk::Static(
                        interner.intern(Type::Constant(Scalar::Bool(true))),
                    ),
                    "false" => ShapeWalk::Static(
                        interner.intern(Type::Constant(Scalar::Bool(false))),
                    ),
                    "bool" => {
                        let t = interner.intern(Type::Constant(Scalar::Bool(true)));
                        let f = interner.intern(Type::Constant(Scalar::Bool(false)));
                        ShapeWalk::Static(self.union_members(vec![t, f], interner))
                    }
                    "top" | "void" => ShapeWalk::Top,
                    "bot" => ShapeWalk::Static(interner.intern(Type::Bottom)),
                    "self" | "instance" => {
                        let Some(class_name) = ctx.class_name else {
                            return ShapeWalk::Dynamic;
                        };
                        let singleton_ctx = s == "self" && ctx.singleton;
                        let Some(class) = ctx.class_id.or_else(|| {
                            self.index
                                .class_id(class_name)
                                .or_else(|| self.source.class_id(class_name))
                        }) else {
                            return ShapeWalk::Static(self.intern_static_truthiness(
                                true,
                                Some(class_name),
                                singleton_ctx,
                                interner,
                            ));
                        };
                        if singleton_ctx {
                            ShapeWalk::Static(interner.intern(Type::Singleton(class)))
                        } else {
                            ShapeWalk::Static(interner.intern(Type::Nominal {
                                class,
                                args: vec![],
                            }))
                        }
                    }
                    "untyped" | "class" => ShapeWalk::Dynamic,
                    s if s.starts_with('^') => match self
                        .index
                        .class_id("Proc")
                        .or_else(|| self.source.class_id("Proc"))
                    {
                        Some(class) => ShapeWalk::Static(
                            interner.intern(Type::Nominal { class, args: vec![] }),
                        ),
                        None => ShapeWalk::Static(self.intern_static_truthiness(
                            true,
                            Some("Proc"),
                            false,
                            interner,
                        )),
                    },
                    s if s.starts_with('_') => ShapeWalk::Dynamic,
                    // Records, singletons, literals and other shapes lost in
                    // the retained encoding are static in the reference: stop
                    // an intersection here instead of skipping (rigor-rs#1372).
                    // The reference's truthiness for each is known: records,
                    // procs, singletons and non-false literals are truthy;
                    // `nil`/`false` are handled above. Anything else stays
                    // unknown (`Unsupported` stops the intersection).
                    s if s.starts_with('{')
                        || s.starts_with("singleton(")
                        || s.starts_with('"')
                        || s.starts_with('\'')
                        || s.starts_with(':')
                        || s.starts_with('-')
                        || s.chars().next().is_some_and(|c| c.is_ascii_digit()) =>
                    {
                        ShapeWalk::Static(self.intern_static_truthiness(
                            true,
                            None,
                            false,
                            interner,
                        ))
                    }
                    _ => ShapeWalk::Unsupported,
                }
            }
        }
    }

    fn shape_walk_leaf(&self, walk: ShapeWalk, interner: &mut Interner) -> TypeId {
        match walk {
            ShapeWalk::Static(id) => id,
            ShapeWalk::Top => interner.top(),
            ShapeWalk::Dynamic | ShapeWalk::Unsupported => interner.untyped(),
        }
    }

    fn optional_walk(&self, inner: ShapeWalk, interner: &mut Interner) -> ShapeWalk {
        match inner {
            ShapeWalk::Top => ShapeWalk::Top,
            ShapeWalk::Unsupported => ShapeWalk::Unsupported,
            ShapeWalk::Dynamic => {
                let nil = interner.intern(Type::Constant(Scalar::Nil));
                let res = self.union_members(vec![interner.untyped(), nil], interner);
                ShapeWalk::Static(res)
            }
            ShapeWalk::Static(id) => {
                let nil = interner.intern(Type::Constant(Scalar::Nil));
                let res = self.union_members(vec![id, nil], interner);
                ShapeWalk::Static(res)
            }
        }
    }

    fn union_walks(&self, walks: Vec<ShapeWalk>, interner: &mut Interner) -> ShapeWalk {
        if walks.iter().any(|w| matches!(w, ShapeWalk::Top)) {
            return ShapeWalk::Top;
        }
        let mut ids = Vec::new();
        let mut has_dynamic = false;
        let mut has_unsupported = false;
        let mut has_static = false;
        for walk in walks {
            match walk {
                ShapeWalk::Top => unreachable!(),
                ShapeWalk::Dynamic => has_dynamic = true,
                ShapeWalk::Unsupported => has_unsupported = true,
                ShapeWalk::Static(id) => {
                    if matches!(interner.get(id), Type::Bottom) {
                        continue;
                    }
                    has_static = true;
                    ids.push(id);
                }
            }
        }
        if !has_static && !has_dynamic && !has_unsupported {
            return ShapeWalk::Static(interner.intern(Type::Bottom));
        }
        if !has_static && !has_unsupported {
            return ShapeWalk::Dynamic;
        }
        if has_dynamic || has_unsupported {
            ids.push(interner.untyped());
        }
        ShapeWalk::Static(self.union_members(ids, interner))
    }

    fn intersection_walks(&self, walks: Vec<ShapeWalk>) -> ShapeWalk {
        for walk in walks {
            match walk {
                ShapeWalk::Top | ShapeWalk::Dynamic => continue,
                ShapeWalk::Static(id) => return ShapeWalk::Static(id),
                ShapeWalk::Unsupported => return ShapeWalk::Unsupported,
            }
        }
        ShapeWalk::Dynamic
    }

    /// Convert one retained constant shape to a retained parameter shape for
    /// generic alias argument substitution.
    fn const_shape_to_retained(
        shape: &rigor_index::RbsConstantShape,
    ) -> rigor_index::RetainedParamType {
        use rigor_index::RbsConstantShape as S;
        use rigor_index::RetainedParamType as R;
        match shape {
            S::ClassInstance(name, args) => {
                R::ClassInstance(name, args.iter().map(Self::const_shape_to_retained).collect())
            }
            S::Alias(name, args) => {
                R::Alias(name, args.iter().map(Self::const_shape_to_retained).collect())
            }
            S::Variable(name) => R::Variable(name),
            S::Union(items) => {
                R::Union(items.iter().map(Self::const_shape_to_retained).collect())
            }
            S::Optional(inner) => {
                R::Optional(Box::new(Self::const_shape_to_retained(inner)))
            }
            S::Intersection(items) => R::Intersection(
                items.iter().map(Self::const_shape_to_retained).collect(),
            ),
            S::Tuple(items) => {
                R::Tuple(items.iter().map(Self::const_shape_to_retained).collect())
            }
            S::ClassSingleton(name) => R::Other(format!("singleton({name})")),
            S::Proc => R::Other("^".to_string()),
            S::Record(_) => R::Other("{".to_string()),
            S::Literal(scalar) => R::Literal(scalar.clone()),
            S::Nil => R::Other("nil".to_string()),
            S::Bool => R::Other("bool".to_string()),
            S::SelfType => R::Other("self".to_string()),
            S::InstanceType => R::Other("instance".to_string()),
            S::Top => R::Other("top".to_string()),
            S::Bot => R::Other("bot".to_string()),
            S::Unknown => R::Other("untyped".to_string()),
        }
    }

    /// Intern one RBS return-shape descriptor (`rigor_index::RbsReturnShape`)
    /// as a rigor-rs type — the rigor-rs half of the reference's
    /// `RbsTypeTranslator` (`rbs_type_translator.rb:162`, `translate_tuple`).
    ///
    /// A `Class` resolves its id the way every other RBS-return mint does: the
    /// core (CORE_CLASSES) id first, else the source-registry id (which Pass 2b
    /// of [`SourceIndex`] pre-registers for exactly the tuple-element classes).
    /// A `Tuple` recurses into a [`Type::Tuple`]. Anything else — and any name
    /// with no registry identity — becomes `Dynamic[top]`, matching the
    /// reference's total translator, whose unmodeled shapes degrade to `untyped`.
    /// A `Dynamic[top]` slot is silent in every rule, so the degrade can only
    /// lose recall.
    ///
    /// [`SourceIndex`]: crate::SourceIndex
    fn intern_rbs_shape(
        &self,
        shape: &rigor_index::RbsReturnShape,
        interner: &mut Interner,
    ) -> TypeId {
        match shape {
            rigor_index::RbsReturnShape::Class(name) => {
                if let Some(class) = self.index.class_id(name) {
                    return interner.intern(Type::Nominal { class, args: vec![] });
                }
                if let Some(class) = self.source.class_id(name) {
                    return interner.intern(Type::Nominal { class, args: vec![] });
                }
                interner.untyped()
            }
            rigor_index::RbsReturnShape::Tuple(elems) => {
                let ids: Vec<TypeId> =
                    elems.iter().map(|e| self.intern_rbs_shape(e, interner)).collect();
                interner.intern(Type::Tuple(ids))
            }
            rigor_index::RbsReturnShape::Unknown => interner.untyped(),
        }
    }

    /// Intern a concrete, non-nilable RBS instance return (rigor-rs#1241).
    /// rigor-rs#1258: a return whose class the port cannot intern keeps its
    /// truthiness through a marker refinement so branch certainty still
    /// narrows like the reference.
    pub(crate) fn intern_rbs_concrete_return(
        &self,
        ret: rigor_index::RbsConcreteReturn,
        interner: &mut Interner,
    ) -> TypeId {
        match ret {
            rigor_index::RbsConcreteReturn::Class(name) => {
                if let Some(class) = self
                    .index
                    .class_id(name)
                    .or_else(|| self.source.class_id(name))
                {
                    return interner.intern(Type::Nominal { class, args: vec![] });
                }
                let truthy = !matches!(
                    name.strip_prefix("::").unwrap_or(name),
                    "NilClass" | "FalseClass"
                );
                self.intern_static_truthiness(truthy, Some(name), false, interner)
            }
            rigor_index::RbsConcreteReturn::Literal(scalar) => {
                interner.intern(Type::Constant(scalar))
            }
            rigor_index::RbsConcreteReturn::Bool => {
                let t = interner.intern(Type::Constant(Scalar::Bool(true)));
                let f = interner.intern(Type::Constant(Scalar::Bool(false)));
                self.union_members(vec![t, f], interner)
            }
            rigor_index::RbsConcreteReturn::Truthy => self.intern_rbs_truthiness(true, interner),
            rigor_index::RbsConcreteReturn::Falsey => self.intern_rbs_truthiness(false, interner),
            // A failed CLASS member still proves truthiness, but dispatch on
            // it reads `Dynamic[top]` on the reference (rigor-rs#1378), so the
            // dispatchless marker keeps `nil?` / `to_s` unknown.
            rigor_index::RbsConcreteReturn::TruthyWithFailedClass => {
                self.intern_rbs_dispatchless_truthiness(true, interner)
            }
            rigor_index::RbsConcreteReturn::FalseyWithFailedClass => {
                self.intern_rbs_dispatchless_truthiness(false, interner)
            }
            rigor_index::RbsConcreteReturn::Optimistic(inner) => {
                // Record the mark for every carrier; the type-level wrapper
                // stays Nominal-only so the typing readers are unchanged.
                self.note_optimistic_call();
                let ty = self.intern_rbs_concrete_return(*inner, interner);
                if matches!(interner.get(ty), Type::Nominal { .. }) {
                    interner.intern(Type::Refined {
                        base: ty,
                        refinement: rigor_types::RefinementId::OPTIMISTIC_NIL_FREE,
                    })
                } else {
                    ty
                }
            }
        }
    }

    /// A marker carrier for an RBS return whose truthiness is known but whose
    /// concrete class cannot be interned (rigor-rs#1258): base `Dynamic[top]`
    /// keeps dispatch silent; narrowing reads the refinement.
    pub(crate) fn intern_rbs_truthiness(&self, truthy: bool, interner: &mut Interner) -> TypeId {
        let refinement = if truthy {
            rigor_types::RefinementId::RBS_TRUTHY
        } else {
            rigor_types::RefinementId::RBS_FALSEY
        };
        let base = interner.untyped();
        interner.intern(Type::Refined { base, refinement })
    }

    /// A truthiness marker whose dispatch stays unknown (`nil?` / `to_s`
    /// decline) while branch narrowing still reads its edge (rigor-rs#1378).
    pub(crate) fn intern_rbs_dispatchless_truthiness(
        &self,
        truthy: bool,
        interner: &mut Interner,
    ) -> TypeId {
        let refinement = if truthy {
            rigor_types::RefinementId::STATIC_TRUTHY
        } else {
            rigor_types::RefinementId::STATIC_FALSEY
        };
        let base = interner.untyped();
        interner.intern(Type::Refined { base, refinement })
    }

    /// The truthiness marker for an unrepresentable static RBS carrier
    /// (rigor-rs#1381). When the class's `nil?` answer is known (`Comparable`,
    /// `Kernel`, `Time`, ...) the full RBS marker is used, matching the
    /// reference's `nil?` fold and chained `to_s`. For a class with no
    /// `nil?` (`BasicObject`) the truthiness-only marker keeps `nil?` and
    /// `to_s` unknown, so the port does not invent a diagnostic the reference
    /// never emits.
    fn intern_static_truthiness(
        &self,
        truthy: bool,
        class_name: Option<&str>,
        singleton: bool,
        interner: &mut Interner,
    ) -> TypeId {
        let refinement = if truthy {
            let nil_known = class_name.is_none_or(|name| {
                self.index.core_nil_answer(name, singleton).is_some()
            });
            if nil_known {
                rigor_types::RefinementId::RBS_TRUTHY
            } else {
                rigor_types::RefinementId::STATIC_TRUTHY
            }
        } else {
            rigor_types::RefinementId::STATIC_FALSEY
        };
        let base = interner.untyped();
        interner.intern(Type::Refined { base, refinement })
    }

    /// `Type::Combinator.dynamic(Type::Combinator.nominal_of("Class"))` — the
    /// reference's `meta_class` answer for an instance of an RBS-known module
    /// (`method_dispatcher.rb:1354`, rigor-rs#1342). The wrapper keeps the
    /// `Class` nominal as a dispatch facet without licensing truthiness
    /// narrowing; an unregistered `Class` degrades to `Dynamic[top]`.
    pub(crate) fn dynamic_class_nominal(&self, interner: &mut Interner) -> TypeId {
        match self.index.class_id("Class") {
            Some(class) => {
                let nominal = interner.intern(Type::Nominal { class, args: vec![] });
                interner.intern(Type::Dynamic(nominal))
            }
            None => interner.untyped(),
        }
    }

    /// rigor-rs#1353 — port of the reference `try_meta_introspection` `:class`
    /// arm (`meta_class` + `constant_metaclass`,
    /// `method_dispatcher.rb:1347-1372, 1805-1820`). It runs in
    /// `dispatch_precise_tiers` ahead of ConstantFolding / ShapeDispatch / RBS
    /// dispatch and user-method inference, so the port consults it before its
    /// own later tiers.
    ///
    /// - `Nominal[C]` answers `Singleton[C]`, except an RBS module (an
    ///   instance's class is some includer, never the module itself) which
    ///   answers `Dynamic[Class]` like the #1342 `self.class` path.
    /// - `Constant` answers the singleton for the reference's eight
    ///   `CONSTANT_METACLASSES` classes only. The Rust `Scalar` set maps
    ///   exactly onto those eight (Integer/Float/String/Symbol/Range/
    ///   TrueClass/FalseClass/NilClass); Rational/Regexp/Array/Hash constants
    ///   are not in that list and are not represented as `Constant` here.
    /// - Every other carrier (Tuple, HashShape, Refined, IntegerRange, Union,
    ///   Singleton, Dynamic, …) declines and keeps the later tiers.
    ///
    /// The singleton id prefers the source registry's id so the existing
    /// Singleton witnesses and renderers (`source.class_name_for_id`) can
    /// round-trip it; a core-range id is the fallback.
    pub(crate) fn meta_class_type(
        &self,
        recv_ty: TypeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match interner.get(recv_ty) {
            Type::Nominal { class, .. } => {
                let class = *class;
                let name = self
                    .index
                    .class_name_for_id(class)
                    .or_else(|| self.source.class_name_for_id(class));
                if name.is_some_and(|name| self.index.is_qualified_module(name)) {
                    return Some(self.dynamic_class_nominal(interner));
                }
                let singleton = name
                    .and_then(|name| self.source.class_id(name))
                    .unwrap_or(class);
                Some(interner.intern(Type::Singleton(singleton)))
            }
            Type::Constant(scalar) => {
                // Reference `constant_metaclass` only names the eight
                // `CONSTANT_METACLASSES` scalar classes; `Regexp`/`Set`/
                // `Pathname`/`Date` constants decline here and fall through
                // to RBS `Kernel#class` (`Nominal[Class]`).
                scalar.constant_class_name()?;
                let name = crate::folding::scalar_class(scalar);
                let class = self
                    .source
                    .class_id(name)
                    .or_else(|| self.index.class_id(name))?;
                Some(interner.intern(Type::Singleton(class)))
            }
            _ => None,
        }
    }

    /// [`Self::meta_class_type`] at a call site: the flat `TypeEnv` can keep a
    /// stale single literal for a local whose reference type is a union
    /// (`x = 1; x = 'a' if cond`), so for value-rooted receivers consult the
    /// syntactic reach first. The reference's `meta_class` matches only a
    /// `Nominal` or `Constant`, never a `Union` or `Dynamic`; declining here
    /// lets the later tiers answer the union the way the reference does.
    pub(crate) fn meta_class_call_type(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let ty = self.meta_class_type(recv_ty, interner)?;
        if matches!(
            ast.get(receiver),
            Node::LocalVariableRead { .. }
                | Node::VariableRead { .. }
                | Node::ConstantRead { .. }
                | Node::If { .. }
                | Node::Case { .. }
        ) {
            let reach = self.arg_reach(ast, receiver);
            if reach.multi || reach.untyped {
                return None;
            }
        }
        if self.meta_class_receiver_wider_than_reference(ast, receiver, recv_ty, env, interner) {
            return None;
        }
        Some(ty)
    }

    /// Whether the port's `Nominal` receiver is a projection of a carrier the
    /// reference keeps narrower than a `Nominal` — so `meta_class` on the
    /// reference declines and `.class` falls through to `Object#class` ->
    /// plain `Class`. Covers the literal-container/string folds the reference
    /// performs to a `Tuple` / `HashShape` / `Constant` (the port carries a
    /// bare `Nominal[Array]`/`[Hash]`), `Array.new(constant)` / `Regexp.new`
    /// constant lifts, and a refined `IntegerRange` method chain. Declining
    /// keeps the later tiers' `Class` answer instead of minting a stale
    /// singleton.
    fn meta_class_receiver_wider_than_reference(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        recv_ty: TypeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        let Type::Nominal { class, .. } = interner.get(recv_ty).clone() else {
            return false;
        };
        let Some(class_name) = self
            .index
            .class_name_for_id(class)
            .or_else(|| self.source.class_name_for_id(class))
        else {
            return false;
        };
        // A `Struct.new` / `Data.define` member carrier on the reference is
        // a StructInstance / DataInstance, not a Nominal, so its `.class` is
        // plain `Class` (meta_class declines).
        if self.source.is_meta_member_layout(class_name) {
            return true;
        }
        let Node::Call {
            receiver: Some(inner),
            method,
            args,
            ..
        } = ast.get(receiver)
        else {
            return false;
        };
        if matches!(class_name, "Array" | "Hash" | "Regexp") {
            if matches!(
                ast.get(*inner),
                Node::ArrayLit { .. }
                    | Node::HashLit { .. }
                    | Node::StringLit { .. }
                    | Node::InterpolatedString { .. }
                    | Node::Range { .. }
            ) {
                return true;
            }
            if method == "new" {
                if let Node::ConstantRead { name, dynamic_base: false, .. } = ast.get(*inner) {
                    match name.as_str() {
                        "Array" => {
                            if args.is_empty() {
                                return true;
                            }
                            if let Some(first) = args.first() {
                                let t = self.type_of(ast, *first, env, interner);
                                if matches!(interner.get(t), Type::Constant(Scalar::Int(n)) if *n >= 0 && *n <= 16)
                                {
                                    return true;
                                }
                            }
                        }
                        "Regexp" => {
                            if let Some(first) = args.first() {
                                let t = self.type_of(ast, *first, env, interner);
                                if matches!(
                                    interner.get(t),
                                    Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_))
                                ) {
                                    return true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // A refinement / bounded-integer receiver chain the port widened to
        // its RBS nominal (`a.size.abs`): the reference keeps the refined
        // carrier, so its `.class` is plain `Class`.
        if matches!(class_name, "Integer" | "String") {
            let inner_ty = self.type_of(ast, *inner, env, interner);
            if matches!(
                interner.get(inner_ty),
                Type::IntegerRange { .. } | Type::Refined { .. } | Type::Difference { .. }
            ) {
                return true;
            }
        }
        false
    }

    /// Intern an RBS TUPLE return (`[Integer, Process::Status]`) as a
    /// [`Type::Tuple`] of interned element shapes. See [`Self::intern_rbs_shape`].
    pub(crate) fn intern_rbs_tuple(
        &self,
        shapes: &[rigor_index::RbsReturnShape],
        interner: &mut Interner,
    ) -> TypeId {
        let ids: Vec<TypeId> =
            shapes.iter().map(|s| self.intern_rbs_shape(s, interner)).collect();
        interner.intern(Type::Tuple(ids))
    }

    /// Build a value-pinned [`Type::HashShape`] from an all-assoc hash literal's
    /// flat `[k, v, k, v, …]` element list (guaranteed even by `all_assoc`), or
    /// fall back to the reference's generic `Hash[K, V]` literal type. A
    /// faithful port of the reference's `static_hash_shape_for`: every key must
    /// be a value-pinned scalar literal (Symbol / String / Integer / Float /
    /// true / false / nil — the reference's `HashShape::ALLOWED_KEY_CLASSES`).
    /// A non-static key degrades to `Hash[union(keys), union(values)]`
    /// (`generic_hash_pairs_for`); `**`splats never reach this helper and keep
    /// the port's pre-existing bare-`Hash` decline.
    ///
    /// Duplicate keys are LAST-WINS, matching the runtime (`{ a: 1, a: 2 }` keeps
    /// `a: 2`): the key keeps its FIRST insertion position while the value comes
    /// from the LAST occurrence. Key identity is Ruby `Hash#eql?` (`1` ≠ `1.0`;
    /// `1.0` == `1.00`), realised by [`ShapeKey`]'s derived equality. The empty
    /// list yields the empty `HashShape{}` (`{}`).
    fn hash_shape_or_hash(
        &self,
        ast: &LoweredAst,
        elem_ids: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let mut members: Vec<ShapeMember> = Vec::with_capacity(elem_ids.len() / 2);
        let mut i = 0;
        while i + 1 < elem_ids.len() {
            let Some(key) = static_shape_key_of_node(ast.get(elem_ids[i])) else {
                // A dynamic / non-scalar key can't pin a shape slot, but its
                // key and value still bind the generic Hash type arguments.
                return self.generic_hash_literal_type(ast, elem_ids, env, interner);
            };
            let value = self.type_of(ast, elem_ids[i + 1], env, interner);
            // Last-wins: an existing key keeps its FIRST position, takes the LAST
            // value; a new key appends in source order.
            if let Some(m) = members.iter_mut().find(|m| m.key == key) {
                m.value = value;
            } else {
                members.push(ShapeMember { key, value, optional: false });
            }
            i += 2;
        }
        interner.intern(Type::HashShape(members, false))
    }

    /// `generic_hash_pairs_for` (`expression_typer.rb`): the non-shape hash
    /// literal's `Hash[union(keys), union(values)]` carrier. `elem_ids` is the
    /// flat assoc list, so every entry contributes its own key and value type;
    /// the port's `all_assoc == false` splat form is not modelled here and
    /// stays bare upstream of the caller.
    fn generic_hash_literal_type(
        &self,
        ast: &LoweredAst,
        elem_ids: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> TypeId {
        let mut keys = Vec::with_capacity(elem_ids.len() / 2);
        let mut values = Vec::with_capacity(elem_ids.len() / 2);
        for pair in elem_ids.chunks_exact(2) {
            keys.push(self.type_of(ast, pair[0], env, interner));
            values.push(self.type_of(ast, pair[1], env, interner));
        }
        let key = rigor_types::Algebra::union(interner, &keys);
        let value = rigor_types::Algebra::union(interner, &values);
        self.nominal_args(interner, "Hash", vec![key, value])
            .unwrap_or_else(|| interner.untyped())
    }

    /// Type a `.new` call's result as an INSTANCE of the named class — shared by
    /// the plain (`X.new(...)`) and block-bearing (`X.new(...) { ... }`) paths so
    /// both agree that `X.new` (with or without a block) is an `X` instance.
    ///
    /// `Some(Nominal[X])` when `receiver` is a bare constant naming a class the
    /// core index (preferred) or the source index knows, and `X` is NOT a
    /// metaclass constructor (`Struct`/`Data`/`Class`, whose `.new`/`.define`
    /// build an anonymous SUBCLASS we can't model). `None` ⇒ not a typeable
    /// `.new`; the caller falls through to its normal path (Dynamic / block
    /// return), silent.
    ///
    /// This helper decides only the receiver TYPE. The
    /// non-core-`.new`-never-witnessed leniency (2026-06-26 correctness finding)
    /// lives in the RULES layer, which witnesses only receivers whose class is
    /// RBS-known in the core surface — a source-only `.new` instance types for
    /// chaining but is never a *witnessing* surface. Identical for both shapes.
    pub(crate) fn type_dot_new(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
        has_block: bool,
    ) -> Option<TypeId> {
        let Node::ConstantRead { name, dynamic_base, .. } = ast.get(receiver) else {
            return None;
        };
        // rigor-rs#655: `self::Array.new` / `k::Array.new` have no static name
        // (`qualified_name_or_nil` is nil); minting an instance here fires
        // `call.undefined-method` on the result where the oracle is silent.
        if *dynamic_base || name.is_empty() || CLASS_RETURNING_NEW.contains(&name.as_str()) {
            return None;
        }
        // The receiver's constant resolves as the `ConstantRead` arm does —
        // the reference types `X.new`'s X through its constant-value and
        // shadow tables, not the RBS name alone. A visible NESTED write owns
        // the read: a literal folds to its VALUE (the caller's normal path
        // types it — `Integer = "s"; Integer.new(1)` fires `new` for "s" and
        // the result stays silent, the oracle's row), and a non-literal
        // (`Integer = Struct.new(:a)`) leaves the read `Dynamic` and the
        // `.new` result with it. A NESTED declaration shadows exactly as the
        // read gate does (`module M; class Integer; end; Integer.new(1).zzz`
        // is the oracle's silence; this mint used to ignore both). A
        // TOPLEVEL reopen keeps the mint (`class Integer; end;
        // Integer.new(1).zzz` still fires, both engines).
        if let Node::ConstantRead { span, .. } = ast.get(receiver) {
            let rooted = matches!(ast.get(receiver), Node::ConstantRead { rooted: true, .. });
            if rigor_parse::LEXICAL_CONST_READ_SWITCH {
                let (nesting, enclosing) = self.constant_read_context(ast, *span);
                let enclosing_s = enclosing.as_deref();
                let resolved =
                    self.source
                        .resolve_ladder_name(name, &nesting, enclosing_s, rooted);
                if let Some(q) = resolved.as_deref() {
                    if self.source.literal_constant_at(q, ast.file_key()).is_some() {
                        return None;
                    }
                    // A namespaced PROJECT CLASS (`Inner` → `Outer::Inner`) is
                    // the mint target, not a core-shadow decline. A namespaced
                    // write still declines the mint.
                    // Nested `class String` under a rooted header (920-5):
                    // minting core String FPs; minting the nested class
                    // fires `bogus` the oracle stays silent on. Dynamic.
                    if q.contains("::")
                        && !rooted
                        && self.index.knows_toplevel_class(name)
                        && self.source.knows_discovered_decl(q)
                    {
                        return None;
                    }
                    if let Some(class_id) = self.source.class_id(q) {
                        return Some(interner.intern(Type::Nominal {
                            class: class_id,
                            args: vec![],
                        }));
                    }
                    if self.source.knows_discovered_decl(q)
                        || self.source.knows_discovered_class(q)
                        || self.source.knows_discovered_meta_new(q)
                    {
                        // Meta-new / discovered class without a source id:
                        // fall through and mint the as-written name (sig-gen
                        // qualifies it). A namespaced WRITE still declines.
                    } else if crate::SourceIndex::ladder_shadows_core(Some(q)) {
                        return None;
                    }
                }
                let use_prefix = self.enclosing_prefix(*span);
                let use_boundaries = self.enclosing_ns_boundaries(*span);
                if !rooted && self.toplevel_answer_preempted(name, use_prefix, &use_boundaries) {
                    return None;
                }
            } else {
                let use_prefix = self.enclosing_prefix(*span);
                let use_boundaries = self.enclosing_ns_boundaries(*span);
                if self
                    .source
                    .literal_constant_bounded(name, use_prefix, &use_boundaries, ast.file_key())
                    .is_some()
                {
                    return None;
                }
                if self.source.constant_shadowed_except_toplevel_reopen(
                    name,
                    use_prefix,
                    &use_boundaries,
                ) {
                    return None;
                }
                // rigor-rs#288/#817: a nested project `module Foo; module
                // Digest; class SHA256` makes `Digest::SHA256.new` inside `Foo`
                // a `Foo::Digest::SHA256`, and an `include Lib` with a project
                // `Lib::Logger` makes `Logger.new` a `Lib::Logger`. The oracle is
                // silent on `.spni` there. The whole-name gate above keys the
                // spelling at its lexical scopes only and misses both; this one
                // follows the reference's ladder above its top-level rung. A
                // `::`-rooted read names the root and is never preempted.
                if !rooted && self.toplevel_answer_preempted(name, use_prefix, &use_boundaries) {
                    return None;
                }
            }
        }

        // Reference `range_new_lift` (`method_dispatcher.rb:1714`):
        // `Range.new(b, e)` / `Range.new(b, e, excl)` folds to `Constant[Range]`
        // when both endpoints are homogeneous Integer or String constants and
        // the optional third argument is a pinned bool; every other form falls
        // through to the ordinary Nominal[Range] mint below.
        if name == "Range" {
            if let Some(ty) = self.range_new_lift(ast, args, env, interner) {
                return Some(ty);
            }
        }

        // `meta_new`'s constant-constructor lifts. A lift is a
        // `Type::Constant` (the reference's `Constant<Pathname>` /
        // `Constant<Date>` / `Constant<Set>` / `Constant<Regexp>`), which
        // keeps truthiness narrowing (and `flow.always-truthy-condition`),
        // while `call.undefined-method` stays silent on its unenumerable
        // class. The reference constructs the real Ruby value and rescues
        // `StandardError` to the plain `Nominal[X]` mint below; the port's
        // validators are best-effort approximations, so a shape they
        // recognise as invalid (or cannot model, e.g. a non-literal option,
        // `(?~a)`, String-bearing `Date.new`, a block on `Set.new`) falls
        // through to the Nominal mint, while some exotic Ruby-invalid
        // patterns still fold — residual approximations disclosed in the PR
        // body.
        let pinned_lift: Option<TypeId> = match name.as_str() {
            "Pathname" => self
                .pin_arg_scalars(ast, args, env, interner)
                .as_deref()
                .and_then(|scalars| match scalars {
                    [Scalar::Str(path)] => Some(interner.intern(Type::Constant(
                        Scalar::Opaque(rigor_types::OpaqueScalar::new(
                            "Pathname",
                            format!("#<Pathname:{path}>"),
                        )),
                    ))),
                    _ => None,
                }),
            "Date" | "DateTime" => self
                .pin_arg_scalars(ast, args, env, interner)
                .as_deref()
                .and_then(|scalars| {
                    let class: &'static str = if name == "Date" { "Date" } else { "DateTime" };
                    if !plausible_date_constructor(class, scalars) {
                        return None;
                    }
                    Some(interner.intern(Type::Constant(Scalar::Opaque(
                        rigor_types::OpaqueScalar::new(class, format!("{class}.new")),
                    ))))
                }),
            // `set_new_lift`: `Set.new` → `Constant<Set>`; `Set.new(<Tuple of
            // all-Constant elements>)` → the pinned Set value. Anything else
            // falls to `Nominal[Set]`.
            "Set" => {
                // `SetFolding.fold_new` declines a block-bearing `Set.new`
                // (rigor-rs#1400 round-1 review), so a block keeps the plain
                // `Nominal[Set]` mint below.
                let liftable = !has_block
                    && (args.is_empty()
                        || (args.len() == 1 && {
                        let arg_ty = self.type_of(ast, args[0], env, interner);
                        match interner.get(arg_ty).clone() {
                            Type::Tuple(elems) => elems
                                .iter()
                                .all(|&e| matches!(interner.get(e), Type::Constant(_))),
                            _ => false,
                        }
                    }));
                liftable.then(|| {
                    interner.intern(Type::Constant(Scalar::Opaque(
                        rigor_types::OpaqueScalar::new("Set", "#<Set: {}>".to_string()),
                    )))
                })
            }
            // `regexp_new_lift`: a pinned String pattern plus an optional
            // pinned constant opts that Ruby's `Regexp.new` accepts folds to
            // `Constant<Regexp>`; an invalid pattern/option declines to
            // `Nominal[Regexp]` (the reference's rescue path).
            "Regexp" => self
                .pin_arg_scalars(ast, args, env, interner)
                .as_deref()
                .and_then(Self::regexp_new_lift)
                .map(|r| interner.intern(Type::Constant(Scalar::Regexp(r)))),
            _ => None,
        };
        if let Some(ty) = pinned_lift {
            return Some(ty);
        }
        // Prefer a core (CORE_CLASSES) nominal id — its method existence resolves
        // via the core path; else a source class or a registered RBS-only instance
        // class (e.g. Pathname) carries a registry id in the high range.
        if let Some(class_id) = self.index.class_id(name) {
            // rigor-rs#1378: the reference's `meta_new` runs before RBS
            // dispatch and mints `Nominal[X]` regardless of whether the class
            // object's singleton build failed, so a failed build must not
            // silence a core-class `.new`.
            return Some(interner.intern(Type::Nominal { class: class_id, args: vec![] }));
        }
        if let Some(class_id) = self.source.class_id(name) {
            return Some(interner.intern(Type::Nominal { class: class_id, args: vec![] }));
        }
        None
    }

    /// The reference `meta_introspection.rb` `regexp_new_lift` helper: a
    /// pinned String pattern plus an optional pinned constant options value
    /// that Ruby's `Regexp.new` accepts. Returns `None` when the pattern is
    /// not a String, the arity is out of 1..=2, the options are invalid, or
    /// the pattern is syntactically invalid (Ruby raises `RegexpError`).
    fn regexp_new_lift(scalars: &[Scalar]) -> Option<rigor_types::RegexpScalar> {
        if !(1..=2).contains(&scalars.len()) {
            return None;
        }
        let source = match scalars.first()? {
            Scalar::Str(s) => s.clone(),
            _ => return None,
        };
        let options = match scalars.get(1) {
            None => 0,
            Some(opt) => regexp_options(opt)?,
        };
        ruby_regexp_valid(&source).then(|| rigor_types::RegexpScalar::new(source, options))
    }

    /// Reference `MethodDispatcher.range_new_lift` + `range_new_excl`
    /// (`method_dispatcher.rb:1714`): a homogeneous Integer or String
    /// endpoint pair (plus an optional pinned bool `exclude_end`) folds to
    /// `Constant<Range>`; anything else declines so the caller keeps its
    /// `Nominal[Range]` mint.
    fn range_new_lift(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !(2..=3).contains(&args.len()) {
            return None;
        }
        let begin_ty = self.type_of(ast, args[0], env, interner);
        let end_ty = self.type_of(ast, args[1], env, interner);
        let (Type::Constant(begin), Type::Constant(end)) =
            (interner.get(begin_ty).clone(), interner.get(end_ty).clone())
        else {
            return None;
        };
        let homogeneous_int = matches!(
            (&begin, &end),
            (
                Scalar::Int(_) | Scalar::BigInt(_),
                Scalar::Int(_) | Scalar::BigInt(_)
            )
        );
        let homogeneous_str = matches!(
            (&begin, &end),
            (
                Scalar::Str(_) | Scalar::BrokenStr(_),
                Scalar::Str(_) | Scalar::BrokenStr(_)
            )
        );
        if !homogeneous_int && !homogeneous_str {
            return None;
        }
        let exclude_end = match args.get(2) {
            None => false,
            Some(&third) => {
                let third_ty = self.type_of(ast, third, env, interner);
                match interner.get(third_ty) {
                    Type::Constant(Scalar::Bool(value)) => *value,
                    _ => return None,
                }
            }
        };
        let range = rigor_types::RangeScalar::new(Some(begin), Some(end), exclude_end)?;
        Some(interner.intern(Type::Constant(Scalar::Range(range))))
    }

    /// Fold a no-arg accessor / constant-index read on a value-pinned `Tuple`
    /// receiver to the pinned element or arity — a faithful port of the reference
    /// `ShapeDispatch` Tuple folds. `None` declines (leaves the RBS tier to widen
    /// to `Array[..]`). Only the no-arg / single-constant-index forms fold; an
    /// arg-form (`first(2)`) declines so the documented `Array[Elem]` RBS overload
    /// still applies.
    pub(crate) fn fold_tuple_projection(
        &self,
        recv_ty: TypeId,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let elems = match interner.get(recv_ty) {
            Type::Tuple(e) => e.clone(),
            _ => return None,
        };
        let nil = |interner: &mut Interner| interner.intern(Type::Constant(Scalar::Nil));
        match method {
            "first" if args.is_empty() => {
                Some(elems.first().copied().unwrap_or_else(|| nil(interner)))
            }
            "last" if args.is_empty() => {
                Some(elems.last().copied().unwrap_or_else(|| nil(interner)))
            }
            "size" | "length" | "count" if args.is_empty() => {
                Some(interner.intern(Type::Constant(Scalar::Int(elems.len() as i64))))
            }
            "empty?" if args.is_empty() => {
                Some(interner.intern(Type::Constant(Scalar::Bool(elems.is_empty()))))
            }
            // `at(n)` — the STRICT single-Integer accessor. Deliberately not an
            // alias of `[]`: that one also takes a Range or a `(start, length)`
            // pair, while `Array#at` raises `ArgumentError` on anything else,
            // and a fold must never invent a value for a call that raises.
            // An out-of-range index DECLINES rather than folding to nil: Ruby
            // does return nil there, but proving nil on a receiver the RBS tier
            // types as `Elem?` newly SURFACES diagnostics, which is a different
            // decision from removing a Dynamic (upstream #121).
            "at" if args.len() == 1 => {
                let idx_ty = self.type_of(ast, args[0], env, interner);
                let Type::Constant(Scalar::Int(i)) = interner.get(idx_ty) else {
                    return None;
                };
                let (i, len) = (*i, elems.len() as i64);
                let real = if i < 0 { len + i } else { i };
                (0..len).contains(&real).then(|| elems[real as usize])
            }
            // `deconstruct` hands back the receiver itself (pattern matching's
            // array view of an Array is the Array).
            "deconstruct" if args.is_empty() => Some(recv_ty),
            // ShapeDispatch's pure self-returners keep the Tuple carrier
            // (ADR-76 WD2 / ADR-78 WD3): the nominal `-> self` RBS signature
            // would otherwise drop the shape.
            m if args.is_empty()
                && rigor_parse::object_effects_tables::PURE_SELF_RETURNERS.contains(&m) =>
            {
                Some(recv_ty)
            }
            // The set-operation family. Both sides must be value-pinned, and
            // membership is decided by `Scalar`'s equality — which is Ruby's
            // `eql?`, not `==`: `[1] & [1.0]` is EMPTY even though `1 == 1.0`.
            // (`Scalar` compares floats by raw bits and never across variants,
            // so the distinction falls out; NaN is excluded separately below,
            // where the two relations genuinely differ.)
            "&" | "intersection" => self
                .tuple_set_operation(&elems, args, ast, env, interner, set_intersection)
                .map(|r| interner.intern(Type::Tuple(r))),
            "|" | "union" => self
                .tuple_set_operation(&elems, args, ast, env, interner, set_union)
                .map(|r| interner.intern(Type::Tuple(r))),
            "-" | "difference" => self
                .tuple_set_operation(&elems, args, ast, env, interner, set_difference)
                .map(|r| interner.intern(Type::Tuple(r))),
            // `tuple_concat`: `t + other` on a `Tuple` argument is the
            // element-wise concatenation, pinned or not (`[x] + [2]` is
            // `[Float, 2]` on the oracle) — any other argument declines to
            // the RBS tier (rigor-rs#944). The reference's `tuple_concat` is
            // uncapped, so `a += a` doubling 26 times materialises a
            // 67M-element Tuple (65s on the oracle); the port declines past
            // `MAX_TUPLE_CONCAT_SIZE` elements instead — master's RBS
            // `Array` answer, a coverage loss, never a blow-up.
            "+" if args.len() == 1 => {
                const MAX_TUPLE_CONCAT_SIZE: usize = 1024;
                let arg_ty = self.type_of(ast, args[0], env, interner);
                let Type::Tuple(other) = interner.get(arg_ty) else {
                    return None;
                };
                if elems.len() + other.len() > MAX_TUPLE_CONCAT_SIZE {
                    return None;
                }
                let joined: Vec<TypeId> = elems.iter().chain(other.iter()).copied().collect();
                Some(interner.intern(Type::Tuple(joined)))
            }
            // `tuple_join` — `t.join(sep = "")` folds to the joined
            // `Constant<String>` when every element is a constant scalar (or
            // nested constant Tuple) and the separator is absent or a single
            // `Constant<String>`. Capped at `TUPLE_JOIN_BYTE_LIMIT` (4096).
            "join" => {
                let sep = match args {
                    [] => String::new(),
                    [a] => {
                        let arg_ty = self.type_of(ast, *a, env, interner);
                        match interner.get(arg_ty) {
                            Type::Constant(Scalar::Str(s)) => s.clone(),
                            _ => return None,
                        }
                    }
                    _ => return None,
                };
                let mut out: Vec<u8> = Vec::new();
                for (i, &elem) in elems.iter().enumerate() {
                    if i > 0 {
                        out.extend_from_slice(sep.as_bytes());
                    }
                    if !tuple_join_push(elem, &sep, interner, &mut out) {
                        return None;
                    }
                }
                if out.len() > TUPLE_JOIN_BYTE_LIMIT {
                    return None;
                }
                Some(interner.intern(Type::Constant(Scalar::string_from_bytes(out))))
            }
            // `tuple_sort` — every element must be a constant scalar whose
            // values share a Ruby-comparable domain; the result keeps the
            // sorted element types. Incomparable/mixed-class values decline.
            "sort" if args.is_empty() => {
                if elems.len() <= 1 {
                    return Some(recv_ty);
                }
                let scalars = tuple_constant_values(&elems, interner)?;
                let mut order: Vec<usize> = (0..elems.len()).collect();
                if scalars
                    .iter()
                    .all(|s| matches!(s, Scalar::Int(_) | Scalar::BigInt(_)))
                {
                    order.sort_by(|&a, &b| {
                        crate::folding::int_scalar_cmp(&scalars[a], &scalars[b])
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                } else if scalars.iter().all(|s| matches!(s, Scalar::Str(_))) {
                    order.sort_by(|&a, &b| match (&scalars[a], &scalars[b]) {
                        (Scalar::Str(x), Scalar::Str(y)) => x.cmp(y),
                        _ => std::cmp::Ordering::Equal,
                    });
                } else if scalars.iter().all(|s| matches!(s, Scalar::Sym(_))) {
                    order.sort_by(|&a, &b| match (&scalars[a], &scalars[b]) {
                        (Scalar::Sym(x), Scalar::Sym(y)) => x.cmp(y),
                        _ => std::cmp::Ordering::Equal,
                    });
                } else if scalars.iter().all(|s| matches!(s, Scalar::Float(_))) {
                    order.sort_by(|&a, &b| match (&scalars[a], &scalars[b]) {
                        (Scalar::Float(x), Scalar::Float(y)) => {
                            x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
                        }
                        _ => std::cmp::Ordering::Equal,
                    });
                } else {
                    return None;
                }
                let sorted: Vec<TypeId> = order.into_iter().map(|i| elems[i]).collect();
                Some(interner.intern(Type::Tuple(sorted)))
            }
            // `t.dig(i, ...)` — reference `tuple_dig`: each step recurses
            // through the resolved member (`chain_dig`), an out-of-range
            // index short-circuits to `Constant[nil]`, and a non-Integer key
            // or a non-shape intermediate declines.
            "dig" if !args.is_empty() => self.tuple_dig(&elems, ast, args, env, interner),
            // `tuple_star`'s repetition half: `t * n` on a `Constant`
            // Integer `n` repeats the elements — `n == 0` is `[]`, a
            // negative `n` (an `ArgumentError`) or a result past
            // `MAX_SET_OPERATION_SIZE` (64) declines. The `t * ","` join
            // alias is not ported and declines with every other argument.
            "*" if args.len() == 1 => {
                let arg_ty = self.type_of(ast, args[0], env, interner);
                let Type::Constant(Scalar::Int(n)) = interner.get(arg_ty) else {
                    return None;
                };
                let n = usize::try_from(*n).ok()?;
                if elems.len().checked_mul(n)? > 64 {
                    return None;
                }
                let repeated: Vec<TypeId> =
                    std::iter::repeat_n(elems.iter().copied(), n).flatten().collect();
                Some(interner.intern(Type::Tuple(repeated)))
            }
            // The predicate form of `&`. Folds to a pinned bool, so it can prove
            // a condition constant (`if %w[a].intersect?(%w[b])` is falsey).
            "intersect?" => {
                let r =
                    self.tuple_set_operation(&elems, args, ast, env, interner, set_intersection)?;
                Some(interner.intern(Type::Constant(Scalar::Bool(!r.is_empty()))))
            }
            // `one?` with no block and no pattern — "exactly one TRUTHY element".
            // Only pinned elements have decidable truthiness; the block form
            // never reaches here (block calls route to `type_block_call`).
            "one?" if args.is_empty() => {
                let values = tuple_constant_values(&elems, interner)?;
                let truthy = values
                    .iter()
                    .filter(|s| !matches!(s, Scalar::Nil | Scalar::Bool(false)))
                    .count();
                Some(interner.intern(Type::Constant(Scalar::Bool(truthy == 1))))
            }
            // `t[n]` — a constant integer index (Ruby negative-from-end). An
            // out-of-range index DECLINES (reference `tuple_single_index` →
            // `normalise_index` answers nil, so the RBS `Array#[] -> Elem`
            // tier types it), as `at` does: a proven `nil` there newly
            // surfaces diagnostics the reference never emits (issue #479,
            // `f = [[1]]; f[0][1].succ`). A non-constant index declines.
            "[]" if args.len() == 1 => {
                let idx_ty = self.type_of(ast, args[0], env, interner);
                let Type::Constant(Scalar::Int(i)) = interner.get(idx_ty) else {
                    return None;
                };
                let (i, len) = (*i, elems.len() as i64);
                let real = if i < 0 { len + i } else { i };
                (0..len).contains(&real).then(|| elems[real as usize])
            }
            _ => None,
        }
    }

    /// Shared body for the Tuple set operations (`&` / `|` / `-` and their named
    /// spellings): unwrap the receiver and EVERY argument to pinned scalars, run
    /// `op` left-to-right over the argument list, and hand back the resulting
    /// element list ready to re-intern as a `Tuple`.
    ///
    /// Declines unless every element on both sides is pinned (an unknown element
    /// makes membership undecidable) and every argument is itself a `Tuple` —
    /// `Array#&` also accepts anything answering `to_ary`, which a shape cannot
    /// prove. Arity and result width are capped so the fold can never materialise
    /// an unbounded Tuple, the same discipline the other shape folds keep.
    fn tuple_set_operation(
        &self,
        elems: &[TypeId],
        args: &[NodeId],
        ast: &LoweredAst,
        env: &TypeEnv,
        interner: &mut Interner,
        op: fn(&[Scalar], &[Scalar]) -> Vec<Scalar>,
    ) -> Option<Vec<TypeId>> {
        /// Longer argument lists decline rather than folding.
        const MAX_SET_OPERATION_ARITY: usize = 8;
        /// Wider results decline rather than materialising a huge Tuple.
        const MAX_SET_OPERATION_SIZE: usize = 64;

        if args.is_empty() || args.len() > MAX_SET_OPERATION_ARITY {
            return None;
        }
        let mut acc = tuple_constant_values(elems, interner)?;
        for &arg in args {
            let arg_ty = self.type_of(ast, arg, env, interner);
            let Type::Tuple(other_elems) = interner.get(arg_ty) else {
                return None;
            };
            let other = tuple_constant_values(&other_elems.clone(), interner)?;
            acc = op(&acc, &other);
        }
        if acc.len() > MAX_SET_OPERATION_SIZE {
            return None;
        }
        Some(acc.into_iter().map(|s| interner.intern(Type::Constant(s))).collect())
    }

    /// The value-pinned scalar key an ARGUMENT node denotes, resolved through its
    /// type (a `Constant` scalar → its [`ShapeKey`]), or `None` when the argument
    /// is not statically a scalar. Mirrors the reference's `static_shape_key?`
    /// gate over a `Type::Constant` argument (so a local bound to `:a` folds just
    /// as a literal `:a` does). Non-literal / dynamic arguments decline.
    fn hash_arg_key(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<ShapeKey> {
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty) {
            Type::Constant(s) => scalar_to_shape_key(s),
            _ => None,
        }
    }

    /// The value type a `HashShape` member holds under a `[]`/`dig`/`values_at`
    /// read: its declared value for a required key, `value | nil` for an optional
    /// key, `Constant[nil]` for a key a CLOSED shape proves absent, and
    /// `Dynamic[top]` for an undeclared key of an OPEN shape (it may read a
    /// default or an unseen pair), matching the reference `hash_dig_step`.
    fn hash_read_step(
        &self,
        members: &[ShapeMember],
        open: bool,
        key: &ShapeKey,
        interner: &mut Interner,
    ) -> TypeId {
        match members.iter().find(|m| &m.key == key) {
            Some(m) if !m.optional => m.value,
            Some(m) => {
                let value = m.value;
                let nil = interner.intern(Type::Constant(Scalar::Nil));
                rigor_types::Algebra::join(interner, value, nil)
            }
            None if open => interner.untyped(),
            None => interner.intern(Type::Constant(Scalar::Nil)),
        }
    }

    /// `ShapeDispatch.literal_keys`: the value-pinned scalar keys an argument
    /// can take — one for a `Constant`, one per member for a union of them —
    /// or `None` when any member is not a static shape key.
    fn literal_shape_keys(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Vec<ShapeKey>> {
        let arg_ty = self.type_of(ast, arg, env, interner);
        let members: Vec<TypeId> = match interner.get(arg_ty) {
            Type::Union(ms) => ms.clone(),
            _ => vec![arg_ty],
        };
        members
            .iter()
            .map(|&m| match interner.get(m) {
                Type::Constant(s) => scalar_to_shape_key(s),
                _ => None,
            })
            .collect()
    }

    /// `ShapeDispatch.hash_dig_step`: the per-step value type for a
    /// `HashShape` lookup, or `None` when the projection answer applies.
    fn hash_dig_step(
        &self,
        members: &[ShapeMember],
        open: bool,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if let Some(keys) = self.literal_shape_keys(ast, arg, env, interner) {
            let declared = |key: &ShapeKey| members.iter().any(|m| &m.key == key);
            if keys.len() == 1 || keys.iter().all(declared) {
                let steps: Vec<TypeId> = keys
                    .iter()
                    .map(|key| self.hash_read_step(members, open, key, interner))
                    .collect();
                return Some(self.union_members(steps, interner));
            }
        }
        if open || members.is_empty() {
            return None;
        }
        let mut values: Vec<TypeId> = members.iter().map(|m| m.value).collect();
        values.push(interner.intern(Type::Constant(Scalar::Nil)));
        Some(self.union_members(values, interner))
    }

    /// `ShapeDispatch.tuple_dig_step`: the element at a pinned Integer index
    /// (`Constant[nil]` when statically out of range), or `None` when the
    /// argument is not a pinned Integer.
    fn tuple_dig_step(
        &self,
        elems: &[TypeId],
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let arg_ty = self.type_of(ast, arg, env, interner);
        match interner.get(arg_ty) {
            Type::Constant(Scalar::Int(i)) => {
                let (i, len) = (*i, elems.len() as i64);
                let real = if i < 0 { len + i } else { i };
                if (0..len).contains(&real) {
                    Some(elems[real as usize])
                } else {
                    Some(interner.intern(Type::Constant(Scalar::Nil)))
                }
            }
            // Reference `normalise_index` on a bignum is out of range for
            // every representable tuple.
            Type::Constant(Scalar::BigInt(_)) => {
                Some(interner.intern(Type::Constant(Scalar::Nil)))
            }
            _ => None,
        }
    }

    /// `ShapeDispatch.tuple_dig`: one step then `chain_dig` through the rest
    /// of the literal key chain.
    fn tuple_dig(
        &self,
        elems: &[TypeId],
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let (&first, rest) = args.split_first()?;
        let step = self.tuple_dig_step(elems, ast, first, env, interner)?;
        self.chain_dig(step, ast, rest, env, interner)
    }

    /// `ShapeDispatch.hash_dig`: one step then `chain_dig` through the rest
    /// of the literal key chain.
    fn hash_dig(
        &self,
        members: &[ShapeMember],
        open: bool,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let (&first, rest) = args.split_first()?;
        let step = self.hash_dig_step(members, open, ast, first, env, interner)?;
        self.chain_dig(step, ast, rest, env, interner)
    }

    /// `ShapeDispatch.chain_dig`: continue a `dig` chain after its first
    /// step. A `Tuple` / `HashShape` member re-dispatches; a `Constant[nil]`
    /// short-circuits (Ruby's `dig` stops on nil); an `untyped` step keeps
    /// the chain untyped; anything else declines to the projection answer.
    fn chain_dig(
        &self,
        receiver: TypeId,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if args.is_empty() {
            return Some(receiver);
        }
        match interner.get(receiver).clone() {
            Type::Tuple(elems) => self.tuple_dig(&elems, ast, args, env, interner),
            Type::HashShape(members, open) => {
                self.hash_dig(&members, open, ast, args, env, interner)
            }
            Type::Constant(Scalar::Nil) => {
                Some(interner.intern(Type::Constant(Scalar::Nil)))
            }
            Type::Dynamic(_) => Some(interner.untyped()),
            _ => None,
        }
    }

    /// Fold a static-key access / projection on a value-pinned `HashShape`
    /// receiver to its precise member type — a faithful port of the reference
    /// `ShapeDispatch`'s HashShape catalogue (the subset spec'd for this slice:
    /// `[]`, `fetch`, `dig`, `has_key?`/`key?`/`member?`/`include?`, `slice`,
    /// `except`, `values_at`, `invert`). `None` declines (leaves the RBS `Hash`
    /// tier to answer, and a typo'd method to witness). Every fold gates on a
    /// value-pinned scalar KEY argument (`static_shape_key?`); a non-literal key
    /// declines. Key identity is `ShapeKey` equality = Ruby `Hash#eql?`.
    ///
    /// Missing-key policy matches the reference: on a CLOSED shape
    /// `[]`/`dig`/`values_at` surface `Constant[nil]`, while `fetch` (no
    /// default, no block) declines on a miss because Ruby raises `KeyError`.
    /// On an OPEN shape an undeclared key is unknown rather than absent, so all
    /// four read the `Dynamic[top]` step. The reference declines the exact
    /// `key?` fold for the whole open shape — even a declared key — so the
    /// RBS `bool` union answers there.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fold_hash_shape_projection(
        &self,
        recv_ty: TypeId,
        method: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        args_static_kwhash_tail: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // A union receiver does NOT project this exact fold memberwise.
        // ShapeDispatch has no Union handler upstream: the union is answered
        // later by `RbsDispatch.dispatch_union`, which erases each member to
        // `Hash[K, V]` before translating the method's RBS return. Projecting
        // the exact fold here returned `true` / `false` / member values where
        // the oracle answers `bool` or declines, and those constants fed
        // port-only always-truthy and undefined-method diagnostics.
        let (members, open) = match interner.get(recv_ty) {
            Type::HashShape(m, open) => (m.clone(), *open),
            _ => return None,
        };

        match method {
            // ShapeDispatch's pure self-returners keep the HashShape carrier.
            m if args.is_empty()
                && rigor_parse::object_effects_tables::PURE_SELF_RETURNERS.contains(&m) =>
            {
                Some(recv_ty)
            }

            // `h.size` / `h.length` / `h.count` — a closed shape with no
            // optional keys has a statically known pair count (reference
            // ShapeDispatch#hash_size).
            "size" | "length" | "count"
                if args.is_empty()
                    && !open
                    && !members.iter().any(|m| m.optional) =>
            {
                Some(interner.intern(Type::Constant(Scalar::Int(members.len() as i64))))
            }

            // `h.default` / `h.default_proc` — reference ShapeDispatch
            // `hash_default`: a closed literal HashShape carries no default
            // value or proc, so both fold to `Constant[nil]` (an optional key
            // argument still returns the default). An open shape's `default`
            // is untyped; `default_proc` defers.
            "default" | "default_proc" if args.len() <= 1 => {
                if !open {
                    Some(interner.nil())
                } else if method == "default" {
                    Some(interner.untyped())
                } else {
                    None
                }
            }

            // `h[k]` — the reference ShapeDispatch `hash_lookup` `:[]` arm:
            // `hash_dig_step` over the key, so a static key surfaces
            // `Constant[nil]` when missing and a computed key (a splat
            // argument's untyped slot, a local, ...) on a closed non-empty
            // shape answers every value plus nil rather than falling through
            // to `RbsDispatch`'s projection.
            "[]" if args.len() == 1 => {
                self.hash_dig_step(&members, open, ast, args[0], env, interner)
            }

            // `h.fetch(k)` — a single static scalar key; declines on a miss
            // (it would raise `KeyError`).
            "fetch" if args.len() == 1 => {
                let key = self.hash_arg_key(ast, args[0], env, interner)?;
                let present = members.iter().any(|m| m.key == key);
                if !present && !open {
                    return None;
                }
                Some(self.hash_read_step(&members, open, &key, interner))
            }

            // `h.dig(k, …)` — a chain of static keys. Each step reads the key
            // (missing → `Constant[nil]`, Ruby's `Hash#dig` short-circuits on
            // nil); an intermediate `HashShape` / `Tuple` recurses through
            // `chain_dig`, a `Constant[nil]` ends the chain, an `untyped` step
            // keeps it untyped, anything else declines.
            "dig" if !args.is_empty() => {
                self.hash_dig(&members, open, ast, args, env, interner)
            }

            // `h.has_key?(k)` (and aliases) — folds to a precise bool from the
            // statically known key set.
            "has_key?" | "key?" | "member?" | "include?" if args.len() == 1 => {
                let key = self.hash_arg_key(ast, args[0], env, interner)?;
                if open {
                    // Open membership is unknowable even for a declared key:
                    // the reference's shape fold declines here and the RBS
                    // `bool` tier answers below. Returning `None` (rather
                    // than minting the same bool early) keeps that tier's
                    // project-redefinition decline intact.
                    return None;
                }
                // The reference folds only a closed shape with no optional
                // keys; an optional declared key may be absent at runtime, so
                // its exact answer is the RBS `bool`, not `true`.
                if members.iter().any(|m| m.optional) {
                    return None;
                }
                let present = members.iter().any(|m| m.key == key);
                Some(interner.intern(Type::Constant(Scalar::Bool(present))))
            }

            // `h.values_at(k, …)` — a `Tuple` of the per-key values (missing key
            // → `Constant[nil]`), in ARGUMENT order.
            "values_at" if !args.is_empty() => {
                let mut keys = Vec::with_capacity(args.len());
                for &a in args {
                    keys.push(self.hash_arg_key(ast, a, env, interner)?);
                }
                let vals: Vec<TypeId> =
                    keys.iter().map(|k| self.hash_read_step(&members, open, k, interner)).collect();
                Some(interner.intern(Type::Tuple(vals)))
            }

            // `h.slice(k, …)` — a sub-shape of the requested keys that are
            // present, in ARGUMENT order (Ruby `Hash#slice` semantics); missing
            // keys are silently omitted, duplicates deduped.
            "slice" if !args.is_empty() && !open => {
                let mut keys = Vec::with_capacity(args.len());
                for &a in args {
                    keys.push(self.hash_arg_key(ast, a, env, interner)?);
                }
                let mut out: Vec<ShapeMember> = Vec::new();
                for key in &keys {
                    if out.iter().any(|m| &m.key == key) {
                        continue;
                    }
                    if let Some(m) = members.iter().find(|m| &m.key == key) {
                        out.push(m.clone());
                    }
                }
                Some(interner.intern(Type::HashShape(out, false)))
            }

            // `h.except(k, …)` — the receiver shape minus the named keys, keeping
            // RECEIVER order; keys not present are ignored.
            "except" if !args.is_empty() && !open => {
                let mut excluded = Vec::with_capacity(args.len());
                for &a in args {
                    excluded.push(self.hash_arg_key(ast, a, env, interner)?);
                }
                let out: Vec<ShapeMember> =
                    members.iter().filter(|m| !excluded.contains(&m.key)).cloned().collect();
                Some(interner.intern(Type::HashShape(out, false)))
            }

            // `h.merge(other)` — both sides closed HashShape with no optional
            // keys fold to the merged HashShape, right-hand entries overriding
            // left-hand entries on key collision (Ruby `Hash#merge` order).
            "merge" if args.len() == 1 && !open => {
                if members.iter().any(|m| m.optional) {
                    return None;
                }
                // A bare static-keyed keyword-hash argument (`{a: 1}.merge(b: 2)`)
                // types as the `HashShape` the reference's `static_hash_shape_for`
                // builds; the lowered `KeywordHashNode` itself carries
                // `all_assoc: false`, so reconstruct it here.
                let arg_ty = match ast.get(args[0]) {
                    Node::HashLit { elements, .. } if args_static_kwhash_tail => {
                        let elem_ids = elements.clone();
                        self.hash_shape_or_hash(ast, &elem_ids, env, interner)
                    }
                    _ => self.type_of(ast, args[0], env, interner),
                };
                let other = match interner.get(arg_ty) {
                    Type::HashShape(other, false)
                        if !other.iter().any(|m| m.optional) =>
                    {
                        other.clone()
                    }
                    _ => return None,
                };
                let mut out = members.clone();
                for m in other {
                    if let Some(existing) = out.iter_mut().find(|e| e.key == m.key) {
                        existing.value = m.value;
                    } else {
                        out.push(m);
                    }
                }
                Some(interner.intern(Type::HashShape(out, false)))
            }

            // `h.invert` — swap keys and values. Folds only when every value is a
            // `Constant` usable as a key; a duplicate value would alias under
            // inversion, so a collision DECLINES (matching the reference).
            "invert" if args.is_empty() && !open => {
                let mut out: Vec<ShapeMember> = Vec::with_capacity(members.len());
                for m in &members {
                    let vs = match interner.get(m.value) {
                        Type::Constant(s) => s.clone(),
                        _ => return None,
                    };
                    let new_key = scalar_to_shape_key(&vs)?;
                    if out.iter().any(|o| o.key == new_key) {
                        return None;
                    }
                    let orig = shape_key_to_scalar(&m.key)?;
                    let new_val = interner.intern(Type::Constant(orig));
                    out.push(ShapeMember { key: new_key, value: new_val, optional: false });
                }
                Some(interner.intern(Type::HashShape(out, false)))
            }

            _ => None,
        }
    }

    /// Who answers `nil?` on a modelled `self` class (rigor-rs#1237):
    /// `Some(bool)` only when it is core `Kernel#nil?` / `NilClass#nil?`.
    /// Follows the reference's dispatch order. RBS answers first for a class
    /// it knows. Otherwise an instance folds past a plain `def nil?` (its
    /// body is not read) but not past another kind of definer on the class
    /// itself or an RBS `nil?` on a superclass, and a class object folds only
    /// when the project defines no singleton `nil?`.
    pub(crate) fn core_nil_answer(&self, qual: &str, singleton: bool) -> Option<bool> {
        let name = qual.trim_start_matches("::");
        let rbs_known = if name.contains("::") {
            self.index.knows_qualified_class(name)
        } else {
            self.index.knows_toplevel_class(name)
        };
        if rbs_known {
            if let Some(answer) = self.index.core_nil_answer(name, singleton) {
                return Some(answer);
            }
            if !singleton && self.index.instance_declaration(name, "nil?").is_some() {
                let own_def = self.source.owner_defines(name, "nil?", DefKind::Instance);
                if let Some(crate::source_index::RbsInstanceAnswer::Return(
                    rigor_index::RbsConcreteReturn::Literal(Scalar::Bool(answer)),
                )) = self
                    .source
                    .rbs_instance_answer(self.index, name, "nil?", true, own_def)
                {
                    return Some(answer);
                }
            }
            return None;
        }
        if singleton {
            return (!self.source.redefines_singleton_nil(name)).then_some(false);
        }
        if self.source.defines_nil_without_def(name) {
            return None;
        }
        let mut current = name.to_string();
        for _ in 0..crate::source_index::OVERRIDE_ANCESTOR_WALK_LIMIT {
            let Some(next) = self.source.superclass_or_written(&current) else {
                break;
            };
            if next != "NilClass" && self.index.instance_declared_own(&next, "nil?") {
                return None;
            }
            current = next;
        }
        Some(false)
    }

    /// A project `def nil?` body's literal, for a `self` whose `nil?` is not
    /// the core one.
    pub(crate) fn self_nil_literal(&self, qual: &str, singleton: bool) -> Option<Scalar> {
        let kind = if singleton { DefKind::Singleton } else { DefKind::Instance };
        self.source
            .implicit_self_literal(self.index, qual, kind, "nil?")
            .or_else(|| {
                // `extend self`: the module object runs the instance `def`, so
                // the RBS-answers-instance gate above does not apply to it.
                (singleton && self.source.self_extends.contains(qual))
                    .then(|| self.source.instance_literal_return(qual, "nil?"))
                    .flatten()
            })
    }

    /// Kernel/Object answers for a modelled `self` whose class is not in RBS
    /// (rigor-rs#1405). `call_receiver_type_for` adopts `scope.self_type` and
    /// the user-class fallback then reads Object/Kernel. An undeclared class
    /// never reaches that read: `implicit_self_answer_for_call` returns
    /// `None` before the Object surface. These are the names the reference
    /// still types on that `self`.
    ///
    /// `self`-returning methods use [`Self::intern_rbs_truthiness`], not
    /// `Nominal[Object]` or `Nominal[Q]`: either nominal fires
    /// `undefined-method` on `.zork`, and the reference stays silent. The
    /// marker already answers `.to_s` as String and `.nil?` as false.
    /// `singleton_class` uses the same marker, so `.name` stays silent rather
    /// than becoming `undefined-method` for `Class`.
    ///
    /// Sits after the project-sig answer, `file_def_literal`,
    /// `toplevel_def_literal`, and the toplevel-def shadow. A plain instance
    /// `def freeze = nil` is not a veto (the reference still answers Kernel).
    /// A project RBS declaration and a macro definer (`attr_*`,
    /// `define_method`) are: the reference answers the sig, or `Dynamic`, and
    /// a Kernel `.to_s` would be a false positive.
    fn undeclared_self_object_method(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        has_block: bool,
        span: Option<rigor_parse::Span>,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !matches!(
            method,
            "freeze"
                | "dup"
                | "itself"
                | "tap"
                | "singleton_class"
                | "inspect"
                | "hash"
                | "object_id"
                | "methods"
        ) {
            return None;
        }
        // Empty args only. A block is the `tap` contract; every other name
        // declines, as does `freeze(1)` / `methods(false)`.
        if !args.is_empty() || (has_block && method != "tap") {
            return None;
        }
        let site = span?;
        if self
            .reach_index(ast)
            .inside_self_rebinding_block_span(site)
        {
            return None;
        }
        let (qual, singleton) = match self.call_self(ast, site) {
            crate::dead::CallSelf::Instance(q) if !q.is_empty() => (q, false),
            crate::dead::CallSelf::Singleton(q) if !q.is_empty() => (q, true),
            _ => return None,
        };
        // Instance `self` inside an unnamed `Struct.new` / `Data.define`
        // whose symbol member is this name. The member shadows `Object`;
        // answering `inspect` as String is the #1430/#1431 interaction
        // (the reference stays silent on `.bit_length`). Class-body and
        // `def self.` do not take this sentinel — the member does not
        // shadow the class object.
        if qual == "#<struct-member>" {
            return None;
        }
        if self.object_surface_vetoed(&qual, method, singleton) {
            return None;
        }
        // Instance ancestry only. A singleton `self` is the class object;
        // its chain is not the instance superclass the rows below walk.
        let dispatchless = !singleton
            && match self.instance_ancestor_gate(&qual, method) {
                AncestorGate::Decline => return None,
                AncestorGate::Dispatchless => true,
                AncestorGate::Answer => false,
            };
        Some(match method {
            "inspect" => self.nominal_or_untyped("String", interner),
            "hash" | "object_id" => self.nominal_or_untyped("Integer", interner),
            "methods" => self.array_of_symbol(interner),
            // A self-return keeps the original receiver (`self_type_override`).
            // `RBS_TRUTHY`'s `.to_s` is always String, which is a false
            // positive when an ancestor's `to_s` names that ancestor
            // (`String#to_s`) and the reference declines the hop. The
            // dispatchless marker stays truthy and leaves `.to_s` untyped.
            _ if dispatchless => self.intern_rbs_dispatchless_truthiness(true, interner),
            _ => self.intern_rbs_truthiness(true, interner),
        })
    }

    /// How an instance `self`'s written ancestry changes the #1405 answer.
    ///
    /// `try_user_class_fallback` declines a name a core ancestor declares
    /// before `Object` when that declaration's return mentions the walked
    /// ancestry (`returns_the_walked_ancestry?`): `String#inspect: () ->
    /// String` stays untyped on `class Q < String`, while `Array#inspect`
    /// and `String#hash` do not mention their owner and still answer. A
    /// project `sig/` ancestor's own declaration outranks the fallback the
    /// same way. A plain source `def` is not a declaration.
    fn instance_ancestor_gate(&self, qual: &str, method: &str) -> AncestorGate {
        let mut queue = vec![qual.to_string()];
        let mut seen = Vec::new();
        let mut dispatchless = false;
        while let Some(current) = queue.pop() {
            if seen.len() > crate::source_index::OVERRIDE_ANCESTOR_WALK_LIMIT {
                // Uncertainty: do not invent a Kernel answer.
                return AncestorGate::Decline;
            }
            if seen.iter().any(|name| name == &current) {
                continue;
            }
            seen.push(current.clone());
            for raw in self.source.written_ancestor_names(&current) {
                let raw = raw.trim_start_matches("::");
                if let Some(project) = self.source.resolve_override_ancestor(&current, raw) {
                    if self.project_rbs_declares(&project, method)
                        || self.project_rbs_declares(raw, method)
                    {
                        return AncestorGate::Decline;
                    }
                    queue.push(project);
                    continue;
                }
                if self.project_rbs_declares(raw, method) {
                    return AncestorGate::Decline;
                }
                if !self.core_class_known(raw) {
                    continue;
                }
                if !matches!(
                    method,
                    "freeze" | "dup" | "itself" | "tap" | "singleton_class"
                ) && self.core_return_mentions_ancestor(raw, method)
                {
                    return AncestorGate::Decline;
                }
                if self.ancestor_to_s_mentions_owner(raw) {
                    dispatchless = true;
                }
            }
        }
        if dispatchless {
            AncestorGate::Dispatchless
        } else {
            AncestorGate::Answer
        }
    }

    /// A project `sig/` class or module's own instance declaration. Source
    /// `def`s are not in this table.
    fn project_rbs_declares(&self, name: &str, method: &str) -> bool {
        (self.index.is_project_sig_class(name)
            || self.index.is_qualified_project_sig_class(name))
            && self.index.instance_declared_own(name, method)
    }

    fn core_class_known(&self, name: &str) -> bool {
        self.index.knows_toplevel_class(name) || self.index.knows_qualified_class(name)
    }

    /// `returns_the_walked_ancestry?` for one written core ancestor: some
    /// class before `Object` declares `method`, and `method_return` names
    /// that class or one of its ancestors. `Object` / `Kernel` /
    /// `BasicObject` are the surface this fallback exists to answer, so the
    /// walk stops there.
    fn core_return_mentions_ancestor(&self, ancestor: &str, method: &str) -> bool {
        self.core_chain_before_object(ancestor).iter().any(|owner| {
            self.index.instance_declared_own(owner, method)
                && self.return_mentions_owner(owner, method)
        })
    }

    fn ancestor_to_s_mentions_owner(&self, ancestor: &str) -> bool {
        self.core_chain_before_object(ancestor).iter().any(|owner| {
            self.index.instance_declared_own(owner, "to_s")
                && self.return_mentions_owner(owner, "to_s")
        })
    }

    fn core_chain_before_object(&self, ancestor: &str) -> Vec<String> {
        let mut out = Vec::new();
        let chained = self.index.ancestor_names(ancestor).unwrap_or_default();
        for name in std::iter::once(ancestor).chain(chained.iter().copied()) {
            if matches!(name, "Object" | "Kernel" | "BasicObject") {
                break;
            }
            if !out.iter().any(|seen| seen == name) {
                out.push(name.to_string());
            }
        }
        out
    }

    fn return_mentions_owner(&self, owner: &str, method: &str) -> bool {
        let Some(ret) = self.index.method_return(owner, method) else {
            return false;
        };
        let ret = ret.strip_prefix("::").unwrap_or(ret);
        ret == owner
            || self
                .index
                .ancestor_names(owner)
                .is_some_and(|names| {
                    let names: &[&str] = names.as_slice();
                    names.contains(&ret)
                })
    }

    /// Project RBS and macro definers outrank the #1405 Object fallback.
    /// A plain instance `def` does not.
    fn object_surface_vetoed(&self, qual: &str, method: &str, singleton: bool) -> bool {
        if singleton {
            return self.index.singleton_declared_own(qual, method)
                || self
                    .source
                    .project_declares_singleton_method(qual, method);
        }
        if self.index.instance_declared_own(qual, method) {
            return true;
        }
        // `project_declares_method` is true for a plain `def` and for a
        // macro. `owner_defines` is the fold walk's `def` nodes only, so the
        // conjunction is the macro (`attr_*`, `define_method`) the reference
        // answers as `Dynamic` ahead of Object.
        self.source
            .project_declares_method(self.file_key(), qual, method)
            && !self
                .source
                .owner_defines(qual, method, DefKind::Instance)
    }

    /// `Kernel#methods: (?boolish) -> Array[Symbol]`. A missing class id
    /// declines to the truthy marker rather than rendering `for Array`.
    fn array_of_symbol(&self, interner: &mut Interner) -> TypeId {
        let (Some(array), Some(symbol)) = (
            self.index.class_id("Array"),
            self.index.class_id("Symbol"),
        ) else {
            return self.intern_rbs_truthiness(true, interner);
        };
        let sym = interner.intern(Type::Nominal {
            class: symbol,
            args: vec![],
        });
        interner.intern(Type::Nominal {
            class: array,
            args: vec![sym],
        })
    }

    /// The span of an explicit `self` receiver whose call may share the
    /// implicit-self route. An unmodelled `self` (file top level, an
    /// unmodelled receiver def) and a `self` inside a self-rebinding block
    /// (`define_method`, `instance_eval`/`class_eval`/…, `refine`) decline:
    /// the port's syntax-only `call_self` cannot model those selves.
    pub(crate) fn explicit_self_modelled_span(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
    ) -> Option<rigor_parse::Span> {
        let Node::SelfExpr { span } = ast.get(receiver) else {
            return None;
        };
        if matches!(self.call_self(ast, *span), crate::dead::CallSelf::Unmodelled) {
            return None;
        }
        if self
            .reach_index(ast)
            .inside_self_rebinding_block_span(*span)
        {
            return None;
        }
        Some(*span)
    }

    /// An explicit `self.method` call resolves the same way as the implicit-
    /// self spelling: the reference types `SelfNode` to `scope.self_type`, so
    /// both spellings dispatch on the enclosing class/module. The port keeps
    /// `self` untyped and shares the implicit-self answer here.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn type_explicit_self_call(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        has_block: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let span = self.explicit_self_modelled_span(ast, receiver)?;
        self.type_implicit_self_call(
            ast, method, args, has_block, Some(span), env, interner, true, false,
        )
    }

    /// Implicit-self (`receiver: None`) dispatch entry — the shared home for
    /// receiverless Kernel folds (ADR-0038 inference-cluster spec). Returns
    /// `Some(ty)` when a fold applies, `None` to decline (the caller falls to
    /// `Dynamic[top]`, silent). Folds Kernel `#p` / `#pp` identity AND the
    /// Kernel conversion functions `format`/`sprintf`, `String()`, `Hash()`,
    /// `Integer()`, `Float()` (ADR-0038 spec §3, ported from the reference
    /// `KernelDispatch`). The conversion evaluators live in [`kernel_fold`];
    /// each folds only cases it can prove render byte-identically to Ruby, and
    /// declines (silent) on any doubt — a fold-time error, an arg-count/-type
    /// mismatch, or an oversized result — so a decline is a coverage gap, never
    /// a false positive.
    ///
    /// Kernel `#p(x)` / `#pp(x)` mirror the runtime contract (reference
    /// `KernelDispatch#try_identity_printer`): `p x` returns `x`, `p a, b`
    /// returns `[a, b]`, bare `p` returns `nil`. So:
    ///
    /// | arity  | result                                          |
    /// |--------|-------------------------------------------------|
    /// | 0 args | `Constant[nil]`                                 |
    /// | 1 arg  | the argument's type object UNCHANGED (identity — pins/shapes/`Dynamic` all pass through) |
    /// | N args | `Tuple[t1, …, tn]`                              |
    ///
    /// Note the 0-arg case yields `Constant[nil]` DIRECTLY rather than declining
    /// (the reference declines because its RBS tier already answers `nil`;
    /// rigor-rs has no RBS tier on the implicit-self path, so the fold must
    /// carry the nil itself — probe p03, `for nil`, depends on it).
    ///
    /// Shared by the implicit-self dispatch entry AND the explicit `Kernel.`
    /// receiver spelling in [`Self::type_call`]: `Kernel.p(x)` / `Kernel.format(...)`
    /// dispatch to the same intrinsic via `module_function` (upstream c9d2e473), so
    /// that path routes a `Singleton[Kernel]` receiver here. A FOREIGN receiver
    /// (`obj.format(...)`) never routes here, so a user redefinition on another
    /// class is never hijacked by the fold.
    ///
    /// Guards (decline ⇒ Dynamic, silent), matching the reference's FP envelope:
    /// - a user redefinition of the name: rigor-rs has no scope object, so the
    ///   sanctioned conservative substitute is a FILE-WIDE scan for any
    ///   `def p` / `def pp` — if found, decline that name across the whole file
    ///   (under-emit is safe; probe p07);
    /// - a splat / forwarding argument makes the positional arity (and thus
    ///   identity-vs-`Tuple`) statically unknown ⇒ decline (probe p08).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn type_implicit_self_call(
        &self,
        ast: &LoweredAst,
        method: &str,
        args: &[NodeId],
        has_block: bool,
        span: Option<rigor_parse::Span>,
        env: &TypeEnv,
        interner: &mut Interner,
        explicit_self: bool,
        intrinsic_only: bool,
    ) -> Option<TypeId> {
        // Implicit-self `nil?` (rigor-rs#1212): a modelled `self` whose `nil?`
        // is the core one folds here, ahead of `implicit_self_literal`, since
        // the reference does not read a plain `def nil?` override's body. A
        // toplevel `def nil?` binds first unless `self` answers the name, and
        // at file top level / an unmodelled `self` the literal resolution
        // below and the Kernel fallback apply (rigor-rs#1237).
        let mut nil_answered_elsewhere = false;
        if method == "nil?" && args.is_empty() {
            if let Some(site) = span {
                let receiver = match self.call_self(ast, site) {
                    crate::dead::CallSelf::Instance(qual) => Some((qual, false)),
                    crate::dead::CallSelf::Singleton(qual) => Some((qual, true)),
                    crate::dead::CallSelf::Unmodelled => None,
                };
                if let Some((qual, singleton)) = receiver {
                    let toplevel_binds =
                        self.source.toplevel_nil_q && !self.self_answers(ast, site, method);
                    let core = (!toplevel_binds)
                        .then(|| self.core_nil_answer(&qual, singleton))
                        .flatten();
                    if let Some(is_nil) = core {
                        return Some(interner.intern(Type::Constant(Scalar::Bool(is_nil))));
                    }
                    if !toplevel_binds {
                        if let Some(literal) = self.self_nil_literal(&qual, singleton) {
                            return Some(interner.intern(Type::Constant(literal)));
                        }
                    }
                    nil_answered_elsewhere = true;
                }
            }
        }
        // The reference `CallLadder::LiteralSend` rung sits above the
        // top-level-def and dispatcher rungs of an implicit-self call:
        // `send(:name, …)` / `__send__(:name, …)` / `public_send(:name, …)`
        // with a literal selector types as the target, asking the
        // top-level-def rung for it (#3959, #3975).
        if !explicit_self && !has_block {
            if let Some(site) = span {
                if let Some(ty) = self.implicit_literal_send_target_type(
                    ast,
                    site,
                    method,
                    args,
                    interner,
                ) {
                    return Some(ty);
                }
            }
        }
        // A bare `e` resolves to the enclosing scope's own method — the
        // reference's implicit-self RBS/literal dispatch (rigor-rs#553,
        // rigor-rs#1311: positional arguments and blocks participate in the
        // call shape too, so a `def m: (Integer) -> Time` answers `m(1)` and a
        // block overload answers `m { ... }`). Own-surface only inside
        // `implicit_self_literal`; `None` for unresolvable names falls through
        // to the Kernel folds.
        let mut unmodelled_self = false;
        if let Some(span) = span {
            let (qual, kind) = match self.call_self(ast, span) {
                crate::dead::CallSelf::Singleton(q) => (q, DefKind::Singleton),
                crate::dead::CallSelf::Instance(q) => (q, DefKind::Instance),
                crate::dead::CallSelf::Unmodelled => {
                    unmodelled_self = true;
                    (String::new(), DefKind::Instance)
                }
            };
            if let Some(ty) = self.project_sig_union_implicit_self_return(
                &qual, kind, method, args, has_block, interner,
            ) {
                return Some(ty);
            }
            let plain_args = args
                .iter()
                .all(|&a| !matches!(ast.get(a), Node::Other { .. } | Node::Statements { .. }));
            let arg_count = plain_args.then_some(args.len());
            let arg_classes = self.rbs_arg_classes(ast, args, env, interner);
            let arg_shapes = self.rbs_arg_shapes(ast, args, env, interner);
            let arg_refs: Option<Vec<&str>> =
                arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
            let arg_binding_permitted = self.arg_binding_permitted(&qual, method, kind);
            if let Some(answer) = self.source.implicit_self_answer_for_call(
                self.index,
                &qual,
                kind,
                method,
                arg_count,
                has_block,
                arg_refs.as_deref(),
                arg_shapes.as_deref(),
                arg_binding_permitted,
            ) {
                return Some(match answer {
                    crate::source_index::ImplicitSelfAnswer::Literal(scalar) => {
                        interner.intern(Type::Constant(scalar))
                    }
                    crate::source_index::ImplicitSelfAnswer::Rbs(ret) => {
                        self.intern_rbs_concrete_return(ret, interner)
                    }
                });
            }
            // A same-file TOPLEVEL `def helper = "top"` folds the same way
            // (rigor-rs#368's predicate-path precedent; `self_type_answers?`
            // still vetoes inside a scope that defines the name).
            if args.is_empty() && !explicit_self {
                if let Some(scalar) =
                    self.file_def_literal(ast, method, span, &mut Vec::new())
                {
                    return Some(interner.intern(Type::Constant(scalar)));
                }
            }
        }
        // rigor-rs#462: a bare call resolves a TOPLEVEL `def` (the
        // `def_nodes["<toplevel>"]` table merges project-wide on the oracle —
        // `helpers.rb` `def format(x) = 42` types `script.rb`'s `format(1)`
        // to `42`, outranking `Kernel#format`'s `String` return). The
        // `self_answers` veto is `file_def_literal`'s (a `self` that already
        // answers the name binds first). Inside a BLOCK / lambda body the
        // reference keeps the Kernel binding — probed: `[1].each {
        // format(1).bit_length }` fires `for String` on BOTH engines — so the
        // fold declines there and the call falls through to the Kernel path.
        if let Some(scalar) = self.source.toplevel_def_literal(method, args.len()) {
            if let Some(site) = span.filter(|_| !explicit_self) {
                if !self.self_answers(ast, site, method) && !self.inside_block(ast, site) {
                    return Some(interner.intern(Type::Constant(scalar)));
                }
            }
        }
        // The same toplevel `def` SHADOWS the Kernel intrinsic even when its
        // own tail doesn't fold — `def format(x); return 42; end` keeps
        // `format(1)` off `Kernel#format`, and an arity miss
        // (`format("%d", 2)` vs `def format(x)`) types Dynamic on the oracle
        // (rigor-rs#462 review). Decline so the call widens to untyped —
        // inside a literal block the Kernel binding still stands, so the
        // shadow does not reach there.
        if let Some(site) = span.filter(|_| !explicit_self) {
            if self.source.is_toplevel_def(self.file_key(), method)
                && !self.inside_block(ast, site)
                && !self.self_answers(ast, site, method)
            {
                return None;
            }
        }
        // rigor-rs#1405. After the project-sig answer, `file_def_literal`,
        // `toplevel_def_literal`, and the toplevel-def shadow above (which an
        // explicit `self` skips, #1403), so a project `def freeze: () -> nil`
        // and a receiverless `def freeze = nil` keep today's answers.
        if let Some(ty) =
            self.undeclared_self_object_method(ast, method, args, has_block, span, interner)
        {
            return Some(ty);
        }
        // An unmodelled implicit self (file top level, a toplevel `def`, a
        // receiver-bearing `def Foo.m`) falls back to `implicit_top_level_self`
        // on the reference — `Object`, whose Kernel#nil? is `false`. Any
        // toplevel `def nil?` was already resolved (or shadowed) above.
        if method == "nil?" && args.is_empty() && span.is_some() {
            if nil_answered_elsewhere {
                return None;
            }
            return Some(interner.intern(Type::Constant(Scalar::Bool(false))));
        }
        // Only a fixed set of Kernel functions is folded on this path; every
        // other implicit-self call declines (a cheap membership test on the hot
        // path). `format`/`sprintf`/`String`/`Hash`/`Integer`/`Float` are the
        // Kernel constant-folds (ADR-0038 spec §3).
        let is_printer = matches!(method, "p" | "pp");
        let is_kernel_fold = matches!(
            method,
            "format" | "sprintf" | "String" | "Hash" | "Integer" | "Float" | "Array" | "rand"
        );
        if !is_printer && !is_kernel_fold {
            // Reference `call_receiver_type_for` / `implicit_top_level_self`:
            // an unmodelled self (file top level, a toplevel `def`, a
            // receiver-bearing `def`) dispatches as `Nominal[Object]` through
            // `RbsDispatch`. KernelDispatch's intrinsic names keep the folds
            // above; every other Kernel/Object name (`puts`, `print`, `warn`,
            // `printf`, `srand`, …) answers its RBS return translated through
            // `RbsTypeTranslator` — literal `nil`/`bool`/scalars and concrete
            // classes alike.
            if unmodelled_self && !self.file_defines_method(ast, method) {
                let plain_args = args
                    .iter()
                    .all(|&a| !matches!(ast.get(a), Node::Other { .. } | Node::Statements { .. }));
                let arg_count = plain_args.then_some(args.len());
                let arg_classes = self.rbs_arg_classes(ast, args, env, interner);
                let arg_shapes = self.rbs_arg_shapes(ast, args, env, interner);
                let arg_refs: Option<Vec<&str>> =
                    arg_classes.as_ref().map(|v| v.iter().map(String::as_str).collect());
                let arg_binding_permitted =
                    self.arg_binding_permitted("Object", method, DefKind::Instance);
                if let Some(ty) =
                    self.rbs_literal_return("Object", method, false, has_block, interner)
                {
                    return Some(ty);
                }
                if let Some(answer) = self.source.implicit_self_answer_for_call(
                    self.index,
                    "Object",
                    DefKind::Instance,
                    method,
                    arg_count,
                    has_block,
                    arg_refs.as_deref(),
                    arg_shapes.as_deref(),
                    arg_binding_permitted,
                ) {
                    return Some(match answer {
                        crate::source_index::ImplicitSelfAnswer::Literal(scalar) => {
                            interner.intern(Type::Constant(scalar))
                        }
                        crate::source_index::ImplicitSelfAnswer::Rbs(ret) => {
                            self.intern_rbs_concrete_return(ret, interner)
                        }
                    });
                }
            }
            return None;
        }
        // User-redefinition guard (conservative file-wide substitute for the
        // reference's scope-aware check): a `def <name>` anywhere in the file
        // disables the fold for that name (under-emit, FP-safe).
        //
        // rigor-rs#1403: explicit `self.x` never binds a top-level `def x`
        // (reference `TopLevelDef.try_call` requires `node.receiver.nil?`).
        // The reference's `KernelDispatch` still declines its fold when a
        // top-level def shadows the name, then RBS dispatch answers the
        // conversion's nominal class. Keep that nominal answer for the
        // conversion family instead of folding the user def's body or
        // declining to Dynamic.
        let def_in_file = self.file_defines_method(ast, method);
        let explicit_nominal_fallback = explicit_self
            && def_in_file
            && matches!(method, "format" | "sprintf" | "String" | "Integer" | "Float")
            && span.is_none_or(|site| !self.self_answers(ast, site, method));
        if def_in_file && !explicit_nominal_fallback {
            return None;
        }
        // Splat / forwarding guard: rigor-parse lowers a `*a` splat arg to a
        // `Statements` wrapper and a `...` forwarding arg to `Node::Other` (no
        // owned variants). Any such arg means the runtime arity is unknown, so
        // we cannot choose the fold shape — decline for the printer
        // (identity-vs-Tuple undecidable) and the conversion folds.
        // `format`/`sprintf` are the exception: their return is String
        // REGARDLESS of the positional arity, so the reference's literal-string
        // lift still types them under a splat (fixture 53) — nominal String.
        if args
            .iter()
            .any(|&a| matches!(ast.get(a), Node::Other { .. } | Node::Statements { .. }))
        {
            if intrinsic_only {
                return None;
            }
            if matches!(method, "format" | "sprintf") && !args.is_empty() {
                return Some(self.nominal_or_untyped("String", interner));
            }
            return None;
        }

        if is_printer {
            return match args {
                [] if intrinsic_only => None,
                [] => Some(interner.intern(Type::Constant(Scalar::Nil))),
                [only] => Some(self.type_of(ast, *only, env, interner)),
                many => {
                    let elems: Vec<TypeId> =
                        many.iter().map(|&a| self.type_of(ast, a, env, interner)).collect();
                    Some(interner.intern(Type::Tuple(elems)))
                }
            };
        }

        // #521 (upstream `3d5dddbb`, the `v0.3.4 → v0.3.8` re-pin): an UNTYPED
        // argument cannot discriminate between a method's overloads, so a
        // conversion whose overloads DISAGREE on their return must not pin one.
        // Upstream's strict and alias passes now decline on an untyped argument,
        // the gradual pass answers EVERY arity-compatible overload, and the
        // dispatch joins their returns as `Dynamic[union]` — on which no negative
        // rule fires. Reproduced here as a DECLINE for the four folds whose
        // Kernel overloads disagree, measured at the pin (`ffb456b0`):
        // `Float(u)`, `Integer(u)`, `Integer(u, 16)`, `Array(u)` and `rand(u)`
        // are all reference-SILENT (rows a1/a2/a17/a4/a5), and so is the
        // `def.ivar-write-mismatch` the pinned `Float` used to license (fixture
        // 60 row a18).
        //
        // `String` and `format`/`sprintf` are NOT on the list and keep their
        // answers: each has a single matching overload, so upstream's join is
        // that one return and both engines still fire (rows a3/a9/a32/a33).
        // `Hash` is not on it either — it already declines for a non-shape
        // argument, and the reference's `Hash(u)` answer is a recorded coverage
        // gap (row a26), not an FP.
        //
        // WHY THE GATE IS NOT UPSTREAM'S BARE TYPE TEST. Upstream asks
        // `untyped_arg?(t)` — "is this exactly `Dynamic[Top]`". rigor-rs CANNOT
        // ask that here: a use site inside a method body reads an EMPTY
        // `TypeEnv` (rules `ScopedEnv::at` — a def body is an independent local
        // scope and the flat top-level env types the wrong value there), so
        // EVERY def-body local read answers `Dynamic[top]` whether or not the
        // reference knows its type. Measured at the pin: with the bare type test
        // in place, `s = "x"; Float(s)`, `s = "x" if s.nil?; Array(s)`,
        // `return unless s.is_a?(String); Integer(s, 16)` and
        // `return unless s.is_a?(Integer); rand(s)` all went SILENT while the
        // reference keeps firing (rows q4/a20/a25/a31) — four must-still-fire
        // controls, silenced by a decline that "does strictly less".
        //
        // A syntactic REACH analysis instead ([`Typer::arg_reach`]): which values
        // can reach the argument's root on the reference, and is one of them the
        // untyped carrier? An unwritten, unguarded parameter is; an arbitrary
        // call chain over an untyped root (`kwargs[:upload_duration]`, fixture
        // 60) is too.
        //
        // #1021 (upstream `5496acd6`, the `v0.3.8 -> e59b7b89` re-pin) widened
        // upstream's test from `untyped_arg?` to `imprecise_arg?` — the bare
        // carrier OR a union with an untyped member — so a CONDITIONAL rebind
        // that leaves the parameter reachable (`s = "x" if s.nil?`, the
        // reference's `Dynamic[top] | "x"`) now declines too (rows a7/a20/q3),
        // while an unconditional one (`s = "x"`, row q4) still fires. `rand`
        // used to ask a narrower question, because a union's precise members
        // could pin its `(int)` overload; upstream v0.4.2 (#1798) joins every
        // overload the untyped part may reach, so it now declines with the rest
        // (fixture 99 rows w3-w5, 105 v6).
        //
        // The decline ANSWERS `Dynamic[top]` rather than returning `None`,
        // because the explicit `Kernel.Float(u)` spelling routes here too and a
        // `None` there falls through to the singleton-RBS tier, which would
        // re-pin the very return this declines (row a19, reference-silent).
        // Upstream v0.4.2 (#1808, keyword-overload selection): a call's keyword
        // hash now picks the overload that declares those keywords, so
        // `Integer(s, exception: false)` / `Float(s, exception: false)` take the
        // `(…, exception: bool) -> T?` arm and answer `T | nil`, on which no
        // negative rule fires. Only the literal `exception: true` keeps the
        // raising arm's `T`; any other keyword hash declines.
        if matches!(method, "Float" | "Integer") {
            // Read off the AST: a call's bare keyword hash lowers with
            // `all_assoc == false`, so its TYPE is the bare `Hash` nominal.
            let keyword_ok = |a: NodeId| match ast.get(a) {
                Node::HashLit { elements, .. } => {
                    matches!(elements.as_slice(), [k, v]
                        if matches!(ast.get(*k), Node::SymbolLit { value, .. } if value == "exception")
                            && matches!(ast.get(*v), Node::TrueLit { .. }))
                }
                _ => false,
            };
            for &a in args {
                if matches!(ast.get(a), Node::HashLit { .. }) && !keyword_ok(a) {
                    return Some(interner.untyped());
                }
            }
        }
        if matches!(method, "Float" | "Integer" | "Array" | "rand") {
            let untyped = interner.untyped();
            let declines = args.iter().any(|&a| {
                self.type_of(ast, a, env, interner) == untyped && self.arg_reach(ast, a).untyped
            });
            if declines {
                return Some(untyped);
            }
        }

        // `Hash(v)` folds on the argument's TYPE (HashShape identity, or an
        // empty HashShape for `nil` / an empty Tuple), not on scalar values, so
        // it is handled before the value-pinning path below.
        if method == "Hash" {
            return self.fold_kernel_hash(ast, args, env, interner);
        }

        // `Array(v)` folds on the argument's TYPE through the reference's
        // `try_array` -> `element_type_of` (rigor-rs#1259, #1273): every
        // proven element type answers `Nominal[Array, [element]]`, never a
        // one-element `Tuple` (whose size would fold to `1` while the
        // reference's `Array(...)` size stays unknown). `nil` contributes
        // `bot` (`Array[nil]` renders `Array[bot]`), a Tuple contributes the
        // union of its elements, an `Array[E]` contributes its `E`, and a
        // scalar constant contributes itself (`Array(5)` -> `Array[5]`).
        // Shapes `element_type_of` cannot prove fall back to the bare nominal
        // Array envelope.
        if method == "Array" {
            let [only] = args else {
                return None; // 0-arg raises; 2+ has no overload.
            };
            let arg_ty = self.type_of(ast, *only, env, interner);
            return match self.kernel_array_element_type(arg_ty, interner) {
                Some(element) => Some(
                    self.nominal_args(interner, "Array", vec![element])
                        .unwrap_or_else(|| self.nominal_or_untyped("Array", interner)),
                ),
                None if intrinsic_only => None,
                None => Some(self.nominal_or_untyped("Array", interner)),
            };
        }

        // `rand` (M2-GO slice 3), matching the reference's measured overload
        // pick exactly: `rand()` -> Float; ANY 1-arg call -> Integer (probed:
        // even a Float-pinned arg resolves its `(int) -> Integer` overload)
        // EXCEPT a Range argument. A range LITERAL is read by the reference's
        // `RandomFolding.interval_for_args` (ADR-109, rigor-rs#130):
        // `rand(1..6)` -> `Integer[1..6]` (`Typer::random_draw_type`); a
        // literal it declines (open, empty) reaches the nilable
        // `(::Range[T]) -> T?` overloads, and a Float range has no port
        // carrier — both decline here. A Range held in a LOCAL types Dynamic
        // in the port, so it is not caught by the `Range` check below and
        // takes the scalar `Integer` answer (a pre-existing gap, rigor-rs#130
        // comment). Multi-arg raises -> decline.
        if method == "rand" {
            if intrinsic_only {
                // Reference `KernelDispatch` only folds a literal Range
                // argument; the other forms decline to the failed definition.
                return match args {
                    [only] if matches!(ast.get(*only), Node::Range { .. }) => {
                        self.random_draw_type(ast, *only, env, interner)
                    }
                    _ => None,
                };
            }
            return match args {
                [] => Some(self.nominal_or_untyped("Float", interner)),
                [only] => {
                    if matches!(ast.get(*only), Node::Range { .. }) {
                        return self.random_draw_type(ast, *only, env, interner);
                    }
                    let arg_ty = self.type_of(ast, *only, env, interner);
                    if self.index.class_name_of(interner, arg_ty) == Some("Range") {
                        return None;
                    }
                    Some(self.nominal_or_untyped("Integer", interner))
                }
                _ => None,
            };
        }

        // The remaining folds (`format`/`sprintf`/`String`/`Integer`/`Float`)
        // fold to a value-pinned `Constant` only when EVERY argument is itself a
        // value-pinned `Constant` scalar. A fold-time DECLINE (arg-type mismatch,
        // unparseable input, oversized result) does NOT go silent: it falls to
        // the nominal fallback below, because the reference does not go silent
        // there either — its literal-string lift / RBS envelope still types
        // `format("%d", "abc")` String and `Integer("abc")` Integer (fixture 53).
        if !explicit_nominal_fallback {
            if let Some(scalars) = self.pin_arg_scalars(ast, args, env, interner) {
                // Upstream v0.4.6 (#2125 / #2247): a `format` whose widths blow
                // the byte limit answers the reference's `literal-string`, which
                // the port does not model — untyped, not a drifting `String`.
                if matches!(method, "format" | "sprintf") {
                    if let Some((Scalar::Str(tmpl), rest)) = scalars.split_first() {
                        if crate::folding::format_blows_up(tmpl, rest) {
                            return Some(interner.untyped());
                        }
                    }
                }
                let folded: Option<Scalar> = match method {
                    "format" | "sprintf" => {
                        // Template = first arg (a Constant string); the rest are the
                        // format arguments.
                        scalars.split_first().and_then(|(template, rest)| {
                            let Scalar::Str(tmpl) = template else {
                                return None;
                            };
                            kernel_fold::sprintf(tmpl, rest).map(Scalar::Str)
                        })
                    }
                    "String" => match scalars.as_slice() {
                        // `String(s)` returns `s` itself, a broken-UTF-8 one included.
                        [only @ Scalar::BrokenStr(_)] => Some(only.clone()),
                        [only] => kernel_fold::ruby_string_of(only).map(Scalar::Str),
                        _ => None,
                    },
                    "Integer" => match scalars.as_slice() {
                        [only] => kernel_fold::ruby_integer(only, None).map(Scalar::Int),
                        [only, Scalar::Int(base)] => {
                            kernel_fold::ruby_integer(only, Some(*base)).map(Scalar::Int)
                        }
                        _ => None,
                    },
                    "Float" => match scalars.as_slice() {
                        [only] => kernel_fold::ruby_float(only).map(Scalar::Float),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(folded) = folded {
                    return Some(interner.intern(Type::Constant(folded)));
                }
            }
        }
        if intrinsic_only {
            return None;
        }

        // NOMINAL fallback (ADR ivar-write-mismatch increment b; widened by the
        // compat plan S1): when the args are NOT all value-pinned OR the value
        // fold declined, the calls still type to their conversion class — the
        // reference's RBS pins `Integer(...) -> Integer`, `Float(...) -> Float`,
        // `String(...) -> String` regardless of whether the argument folds
        // (probed: `Float(x).bogus` witnesses on Float), and its literal-string
        // lift types `format`/`sprintf` String on ANY arity ≥ 1. Gated on an
        // arity the conversion accepts so a wrong-arity call (which raises at
        // runtime) stays unfolded. `Hash` was handled above and keeps declining.
        // The shadow-def / splat guards above already ran, so this preserves the
        // reference's FP envelope (a `def Float` in the file still declines — an
        // FP-safe under-emit, except the explicit-self top-level-def nominal
        // answer above, #1403).
        let nominal_class = match (method, args.len()) {
            ("format" | "sprintf", n) if n >= 1 => Some("String"),
            ("String", 1) | ("Float", 1) | ("Integer", 1 | 2) => Some(method),
            _ => None,
        };
        nominal_class.map(|class| self.nominal_or_untyped(class, interner))
    }

    /// `Kernel#Hash(v)` fold (reference `try_hash`): a `HashShape` argument
    /// passes through unchanged (`Hash(h)` returns `h`); `Constant[nil]` and an
    /// empty `Tuple` (`Hash([])`) collapse to the empty `HashShape`; anything
    /// else declines (the `to_hash` protocol is not decidable from types alone).
    fn fold_kernel_hash(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let [only] = args else {
            return None;
        };
        let arg_ty = self.type_of(ast, *only, env, interner);
        match interner.get(arg_ty).clone() {
            Type::HashShape(_, _) => Some(arg_ty),
            Type::Constant(Scalar::Nil) => Some(interner.intern(Type::HashShape(vec![], false))),
            Type::Tuple(elems) if elems.is_empty() => {
                Some(interner.intern(Type::HashShape(vec![], false)))
            }
            _ => None,
        }
    }

    /// Reference `KernelDispatch#element_type_of` (`kernel_dispatch.rb:383`):
    /// the element type `Array(v)` contributes. `None` when the tier cannot
    /// prove the argument shape (the caller keeps the bare `Array` envelope).
    fn kernel_array_element_type(
        &self,
        ty: TypeId,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        match interner.get(ty).clone() {
            Type::Union(members) => {
                let contributions = members
                    .iter()
                    .map(|&member| self.kernel_array_element_type(member, interner))
                    .collect::<Option<Vec<_>>>()?;
                Some(self.union_members(contributions, interner))
            }
            Type::Constant(Scalar::Nil) => Some(interner.bottom()),
            Type::Constant(_) => Some(ty),
            Type::Nominal { class, args } => {
                let is_array = self.index.class_name_for_id(class) == Some("Array")
                    || self.source.class_name_for_id(class) == Some("Array");
                if !is_array {
                    return Some(ty);
                }
                if args.is_empty() {
                    Some(interner.untyped())
                } else {
                    Some(self.union_members(args, interner))
                }
            }
            Type::Tuple(elems) => {
                if elems.is_empty() {
                    Some(interner.bottom())
                } else {
                    Some(self.union_members(elems, interner))
                }
            }
            _ => None,
        }
    }

    /// True when the file defines an instance method named `name` anywhere (a
    /// top-level or in-class `def name`). Used as the conservative file-wide
    /// user-redefinition guard for the Kernel folds: rigor-rs has no scope
    /// object, so a single `def p` disables the `p` fold file-wide (under-emit,
    /// FP-safe). Singleton `def self.p` lowers with `name: None`, so it does not
    /// trip the guard — matching that it does not shadow the private Kernel
    /// instance method.
    fn file_defines_method(&self, ast: &LoweredAst, name: &str) -> bool {
        // Same predicate as the original arena scan, answered from the
        // per-file reach index: one `def rand` still disables the fold
        // file-wide, but an unresolved-call-heavy file no longer pays a
        // whole-arena scan for every Kernel call (rigor-rs#980).
        self.reach_index(ast).defines_method_name(name)
    }

    /// Type each argument and, if *every* one is a value-pinned `Constant`,
    /// return the owned scalars in order — the input [`folding::fold`] needs to
    /// compute a byte-exact result. Returns `None` the moment any argument is
    /// not a pinned `Constant` (Dynamic / Nominal / unknown), so the caller
    /// declines to fold rather than guessing (ADR-0008 zero-FP).
    ///
    /// [`folding::fold`]: crate::folding::fold
    pub(crate) fn pin_arg_scalars(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Vec<Scalar>> {
        let mut out = Vec::with_capacity(args.len());
        for &arg in args {
            let ty = self.type_of(ast, arg, env, interner);
            match interner.get(ty) {
                Type::Constant(scalar) => out.push(scalar.clone()),
                _ => return None,
            }
        }
        Some(out)
    }
}

/// Unwrap a `Tuple`'s elements to their pinned scalars, or `None` if ANY element
/// is not value-pinned — membership in a set operation is undecidable the moment
/// one element is unknown.
///
/// A `NaN` element also declines. Everywhere else `Scalar`'s equality coincides
/// with Ruby's `eql?` (never across variants, floats by raw bits), which is what
/// `Array#&` / `#|` / `#-` use — but Ruby's `Float::NAN.eql?(Float::NAN)` is
/// FALSE while identical bits compare equal here, so a NaN would be the one
/// value this fold could get wrong.
/// rigor-rs#656 — `Builtins::PredefinedConstantRefinements::FOLDED_CONSTANTS`
/// (`builtins/predefined_constant_refinements.rb`): the exact-value fold
/// whitelist, keyed by the UNROOTED qualified name the lowered
/// `ConstantRead.name` already carries. Values are bit-identical across
/// every MRI build (C's `M_PI` / `M_E`, the four IEEE-754 binary64
/// magnitudes), which is the upstream admission criterion; `Float::NAN` is
/// deliberately NOT folded upstream and neither here.
/// What the scalar constant-write rung decided. `Stop` is a hard project-write
/// stop: the lower constant rungs must not revive one arm of a write union or
/// a predefined value the path write shadows. `Miss` includes the soft stops
/// (a class/RBS/predefined binding, or a bare write the #910/C5 rungs own),
/// which end this walk but leave the ordinary constant typer to answer.
/// How a written ancestor changes the #1405 Object fallback.
enum AncestorGate {
    /// No ancestor outranks Kernel/Object.
    Answer,
    /// The call stays untyped. Answering would emit a diagnostic the
    /// reference does not.
    Decline,
    /// Truthy, but `.to_s` / `.nil?` stay untyped. The reference's
    /// self-return keeps the original receiver, whose `to_s` the ancestor
    /// decline leaves untyped.
    Dispatchless,
}

enum ScalarConstantRead {
    Answer(TypeId),
    Stop,
    Miss,
}

/// What one ancestor-scope candidate answered — rigor-rs#905's half of the
/// reference's truthy-hit/`WRITTEN_CANDIDATE` distinction: `constant_type_at`
/// answers a TYPE for some candidates and the write/decl STOP for the rest,
/// and both are hits on the walk (the stop's owner still settles the retro
/// comparison). The caller renders [`Self::Stop`] as silence — the rung
/// declines, exactly the `return None` the pre-rigor-rs#905 walk ran.
enum AncestorHit {
    Answer(TypeId),
    Stop,
    /// A project PATH write the lower constant rungs cannot represent. Unlike
    /// [`Self::Stop`], this is a hard stop for the scalar literal rung: falling
    /// through would revive a bare write or predefined value the write union
    /// already shadows.
    HardStop,
}

fn folded_float_constant(name: &str) -> Option<f64> {
    Some(match name {
        "Math::PI" => std::f64::consts::PI,
        "Math::E" => std::f64::consts::E,
        "Float::INFINITY" => f64::INFINITY,
        // Upstream's `Float::MIN` is DBL_MIN — the smallest POSITIVE normal
        // binary64 — which Rust spells `MIN_POSITIVE` (`f64::MIN` is the
        // most negative finite value).
        "Float::MIN" => f64::MIN_POSITIVE,
        "Float::MAX" => f64::MAX,
        "Float::EPSILON" => f64::EPSILON,
        _ => return None,
    })
}

/// rigor-rs#878 — `Builtins::PredefinedConstantRefinements` tier 2
/// (`RUNTIME_STRING_CONSTANTS`): the closed set of interpreter constants the
/// reference reads ONCE at load time from its own runtime and classifies —
/// non-empty String ⇒ `non-empty-string`, a Ruby numeric literal ⇒
/// `numeric-string`, anything else ⇒ no entry. The port cannot read a Ruby
/// runtime, so the classification is BAKED (the `HOST_RUBY_VERSION` /
/// `dead_version_guard.rs` precedent): every listed name resolves to a
/// non-empty, non-numeric String on the pinned host (ruby 4.0.5 — verified
/// 2026-11-23: `"4.0.5"`, `"2026-05-20"`, `"arm64-darwin23"`, `"/"`,
/// `":"`, `"17.0.0"`, `"4.0.10"`, …) and that classification is
/// platform-stable — only `File::ALT_SEPARATOR` differs by platform, and it
/// is `nil` off Windows so it carries NO entry here, exactly as the
/// reference's table omits it there (the read then falls through to the RBS
/// `String?` decl, which unions nil in and stays silent under the nilable
/// rule — identical outcome).
///
/// The admission criterion — a value fixed by the same interpreter choice
/// that fixes the loaded core/stdlib RBS — is the one
/// `Inference::VersionGuard::VERSION_CONSTANTS` already applies; a gem's
/// constant never qualifies (the analyzer cannot see the project's
/// `Gemfile.lock`).
fn runtime_string_constant(name: &str) -> bool {
    matches!(
        name,
        "RUBY_VERSION"
            | "RUBY_RELEASE_DATE"
            | "RUBY_PLATFORM"
            | "RUBY_DESCRIPTION"
            | "RUBY_COPYRIGHT"
            | "RUBY_ENGINE"
            | "RUBY_ENGINE_VERSION"
            | "RUBY_REVISION"
            | "Ruby::VERSION"
            | "Ruby::RELEASE_DATE"
            | "Ruby::PLATFORM"
            | "Ruby::DESCRIPTION"
            | "Ruby::COPYRIGHT"
            | "Ruby::ENGINE"
            | "Ruby::ENGINE_VERSION"
            | "Ruby::REVISION"
            | "File::SEPARATOR"
            | "File::Separator"
            | "File::PATH_SEPARATOR"
            | "Encoding::UNICODE_VERSION"
            | "Gem::VERSION"
    )
}

/// Reference `ShapeDispatch::TUPLE_JOIN_BYTE_LIMIT`.
const TUPLE_JOIN_BYTE_LIMIT: usize = 4096;

/// Append one element's Ruby `Array#join` rendering to `out`; `false`
/// declines on a non-constant or a shape whose rendering this port cannot
/// prove byte-exact (Float formatting, Range, HashShape, …).
fn tuple_join_push(ty: TypeId, sep: &str, interner: &Interner, out: &mut Vec<u8>) -> bool {
    match interner.get(ty) {
        Type::Constant(s) => match s {
            Scalar::Str(v) => {
                out.extend_from_slice(v.as_bytes());
                true
            }
            Scalar::BrokenStr(v) => {
                out.extend_from_slice(v);
                true
            }
            Scalar::Sym(v) => {
                out.extend_from_slice(v.as_bytes());
                true
            }
            Scalar::Int(v) => {
                out.extend_from_slice(v.to_string().as_bytes());
                true
            }
            Scalar::BigInt(v) => {
                out.extend_from_slice(v.as_bytes());
                true
            }
            Scalar::Bool(true) => {
                out.extend_from_slice(b"true");
                true
            }
            Scalar::Bool(false) => {
                out.extend_from_slice(b"false");
                true
            }
            Scalar::Nil => true,
            Scalar::Float(_) | Scalar::Range(_) | Scalar::Regexp(_) | Scalar::Opaque(_) => {
                false
            }
        },
        Type::Tuple(elems) => {
            for (i, &elem) in elems.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(sep.as_bytes());
                }
                if !tuple_join_push(elem, sep, interner, out) {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

fn tuple_constant_values(elems: &[TypeId], interner: &Interner) -> Option<Vec<Scalar>> {
    elems
        .iter()
        .map(|&id| match interner.get(id) {
            Type::Constant(Scalar::Float(f)) if f.is_nan() => None,
            Type::Constant(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// `a & b` — the elements of `a` that are also in `b`, de-duplicated, in `a`'s
/// order (Ruby `Array#&`).
fn set_intersection(a: &[Scalar], b: &[Scalar]) -> Vec<Scalar> {
    let mut out: Vec<Scalar> = Vec::new();
    for s in a {
        if b.contains(s) && !out.contains(s) {
            out.push(s.clone());
        }
    }
    out
}

/// `a | b` — `a` then `b`, de-duplicated, first occurrence wins (Ruby `Array#|`).
fn set_union(a: &[Scalar], b: &[Scalar]) -> Vec<Scalar> {
    let mut out: Vec<Scalar> = Vec::new();
    for s in a.iter().chain(b.iter()) {
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
    out
}

/// `a - b` — the elements of `a` absent from `b`. NOT de-duplicated: Ruby's
/// `Array#-` removes every occurrence of a matching value but keeps the repeats
/// of the ones that survive (`[1, 1, 2] - [2] == [1, 1]`).
fn set_difference(a: &[Scalar], b: &[Scalar]) -> Vec<Scalar> {
    a.iter().filter(|s| !b.contains(s)).cloned().collect()
}

/// Whether `ty` embeds no [`TypeId`] whose meaning changes across interners —
/// the condition under which [`Typer::type_of_memo`] may store it and a hit
/// re-intern it under the caller's interner (rigor-rs#424). Flat carriers are
/// free; `Dynamic` over a PRE-INTERNED atomic (`Dynamic[top]` — the untyped
/// answer most chain nodes produce) is free because every interner pins the
/// same atomics at construction; any other embedded id would index into
/// whichever interner happened to write the entry.
fn type_is_interner_free(ty: &Type, interner: &Interner) -> bool {
    match ty {
        Type::Top
        | Type::Bottom
        | Type::Constant(_)
        | Type::IntegerRange { .. }
        | Type::FloatRange(_)
        | Type::Singleton(_)
        | Type::Void
        | Type::SelfType
        | Type::Instance
        | Type::ClassType => true,
        Type::Nominal { args, .. } => args.is_empty(),
        Type::Dynamic(id) => matches!(
            interner.get(*id),
            Type::Top | Type::Bottom | Type::Constant(Scalar::Nil | Scalar::Bool(_))
        ),
        _ => false,
    }
}


/// One step of the infer-side RBS shape walk (rigor-rs#1372): `Static` carries
/// the interned carrier (even a `Dynamic[top]` carrier that the reference's
/// union kept static, such as `untyped?`), `Unsupported` is a static carrier
/// the port cannot name (an intersection stops there), and `Dynamic`/`Top`
/// are the reference translator's two skipped members.
#[derive(Clone, Copy)]
enum ShapeWalk {
    Static(TypeId),
    Unsupported,
    Dynamic,
    Top,
}

/// The `self`/`instance` context the method-return translator carries.
#[derive(Clone, Copy)]
struct ConstShapeContext<'a> {
    class_name: Option<&'a str>,
    class_id: Option<ClassId>,
    singleton: bool,
}
