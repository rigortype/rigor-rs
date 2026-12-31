//! ADR-109 stage 1 (rigor-rs#130): calls whose one argument is a Range
//! LITERAL, read through the literal's endpoints.
//!
//! A static range literal types `Constant<Range>` (the reference's
//! `Constant[1..6]`), and these are the reference's precise folds that read
//! such a literal's endpoints, answered at their CLASS:
//!
//! * `RandomFolding.interval_for_args` (`random_folding.rb`) — `rand(1..6)`
//!   and `Random.rand(1.0..2.0)` land in the range, a bounded carrier of the
//!   range's own class (`Integer[1..6]`, `Float[1.0..2.0]`). The port answers
//!   the bare class: parity is `(rule, location)` (ADR-0002), and the bounded
//!   spelling is stage 2/3 of the issue.
//! * #861's `try_fold_unbounded_clamp` (`constant_folding.rb`) — `i.clamp(1..9)`
//!   on a bare `Integer` / `Float` receiver.
//!
//! Every shape these folds decline falls back to Dynamic here, never to a
//! guess. The reference's RBS envelope behind a declined `rand` is nilable
//! (`Kernel#rand: (::Range[Integer]) -> Integer?`), so its carrier there is
//! one no negative rule witnesses on.

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::ty::prev_float;
use rigor_types::{FloatRangeScalar, Interner, Scalar, Type, TypeId};

use crate::{TypeEnv, Typer};

/// One present endpoint of a range literal, as the reference's
/// `static_range_endpoint` reads it — narrowed to the two numeric classes
/// these folds read. A String endpoint (`'a'..'z'`), a Bignum, `nil` written
/// out, or anything the port does not pin to a value declines.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Endpoint {
    Int(i64),
    Float(f64),
}

impl Endpoint {
    fn to_f(self) -> f64 {
        match self {
            Endpoint::Int(i) => i as f64,
            Endpoint::Float(f) => f,
        }
    }
}

/// A range literal whose PRESENT endpoints all pin to an `Integer` / `Float`
/// value. `None` on a side is the literal's missing end (`1..`, `..9`).
#[derive(Clone, Copy, Debug)]
struct LiteralRange {
    lo: Option<Endpoint>,
    hi: Option<Endpoint>,
    exclude_end: bool,
}

impl<'i> Typer<'i> {
    fn range_endpoint(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Endpoint> {
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty) {
            Type::Constant(Scalar::Int(i)) => Some(Endpoint::Int(*i)),
            Type::Constant(Scalar::Float(f)) => Some(Endpoint::Float(*f)),
            _ => None,
        }
    }

    /// `arg` as a range literal with at least one end, every present end a
    /// pinned `Integer` / `Float`; `None` for any other argument.
    fn literal_range(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<LiteralRange> {
        let Node::Range { left, right, exclude_end, .. } = ast.get(arg) else {
            return None;
        };
        let (left, right, exclude_end) = (*left, *right, *exclude_end);
        if left.is_none() && right.is_none() {
            return None;
        }
        let lo = match left {
            Some(l) => Some(self.range_endpoint(ast, l, env, interner)?),
            None => None,
        };
        let hi = match right {
            Some(r) => Some(self.range_endpoint(ast, r, env, interner)?),
            None => None,
        };
        Some(LiteralRange { lo, hi, exclude_end })
    }

    /// `RandomFolding.interval_for_args` for a one-argument draw over the
    /// literal range `arg`: the bounded `Integer[lo..hi]` (`IntegerRange`)
    /// when both ends are Integers (`integer_range_interval`, exclusive end
    /// minus one; `rand(1..1)` stays `Integer[1..1]`, `Combinator.
    /// integer_range` never collapses), and the bounded `Float[lo..hi]`
    /// (`FloatRange`) when either end is a Float (`float_range_interval`,
    /// exclusive end kept; a mixed `1..2.0` reads through `to_f`).
    ///
    /// `None` everywhere else: an open end (`Errno::EDOM`), a non-finite
    /// Float end, an empty range (`rand(5..1)` / `rand(1...1)` return nil,
    /// `Random.rand(5..1)` raises), or a non-numeric endpoint.
    pub(crate) fn random_draw_type(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let (lo, hi) = (range.lo?, range.hi?);
        let real = |e: Endpoint| match e {
            Endpoint::Int(_) => true,
            Endpoint::Float(f) => f.is_finite(),
        };
        if !real(lo) || !real(hi) {
            return None;
        }
        match (lo, hi) {
            (Endpoint::Int(lo), Endpoint::Int(hi)) => {
                // `integer_range_interval`: `upper -= 1 if exclusive`.
                let hi = if range.exclude_end { hi.checked_sub(1)? } else { hi };
                (lo <= hi).then(|| {
                    interner.intern(Type::IntegerRange { min: Some(lo), max: Some(hi) })
                })
            }
            _ => {
                let lo = lo.to_f();
                let hi = hi.to_f();
                let max = if range.exclude_end { prev_float(hi) } else { hi };
                if lo > max {
                    return None;
                }
                let r = FloatRangeScalar::new(lo, hi, range.exclude_end)?;
                Some(interner.intern(Type::FloatRange(r)))
            }
        }
    }

    /// `Random#rand` on a `Random.new` instance (`Random.new.rand(1..6)`):
    /// the reference's RBS tier selects one of the three divergent overloads
    /// by the argument's class / literal-Range endpoints (`Integer | Range[
    /// Integer] -> Integer`, `Float | Range[Float] -> Float`, `() -> Float`).
    /// The flat return slot collapses the overload set. A literal Range with
    /// any Integer endpoint takes the Integer overload (declared first);
    /// an all-Float Range takes Float; a numeric argument takes its class's
    /// overload; every other shape declines.
    pub(crate) fn random_instance_rand_type(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let class = match args {
            [] => "Float",
            [only] => {
                let ty = self.type_of(ast, *only, env, interner);
                match interner.get(ty).clone() {
                    Type::Constant(Scalar::Range(range)) => {
                        let mut saw_endpoint = false;
                        let mut has_int = false;
                        let mut has_float = false;
                        for endpoint in [range.begin(), range.end()].into_iter().flatten() {
                            saw_endpoint = true;
                            match endpoint {
                                Scalar::Int(_) | Scalar::BigInt(_) => has_int = true,
                                Scalar::Float(_) => has_float = true,
                                Scalar::Str(_) | Scalar::BrokenStr(_) => {}
                                _ => return None,
                            }
                        }
                        if !saw_endpoint {
                            return None;
                        }
                        if has_int || !has_float {
                            "Integer"
                        } else {
                            "Float"
                        }
                    }
                    Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) => "Integer",
                    Type::Constant(Scalar::Float(_)) => "Float",
                    Type::Nominal { class, args } if args.is_empty() => {
                        match self
                            .index
                            .class_name_for_id(class)
                            .or_else(|| self.source.class_name_for_id(class))
                        {
                            Some("Integer") => "Integer",
                            Some("Float") => "Float",
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(self.nominal_or_untyped(class, interner))
    }

    /// `RegexpFolding.fold_last_match` (regexp_folding.rb:89):
    /// `Regexp.last_match` reads the same match-data slot `$~` tracks, so on
    /// a proven-match edge (the flow engine narrowed `$~` to a non-nil
    /// `MatchData`) the call resolves through it: `MatchData` for the 0-arg
    /// form; `String` for `(N)` when the tracked `$N` is one (the group is
    /// unconditional on every successful match), `String | nil` when it is
    /// not. `None` — the RBS tier's `MatchData?` / `String?` — whenever `$~`
    /// is not a proven match (`proven_match?`, regexp_folding.rb:105: only a
    /// `Nominal[MatchData]` proves one; a bare `MatchData?`, `nil` or
    /// `Dynamic` does not), so this never invents a match. Mirrors the
    /// global's narrowing exactly, and rides the same
    /// `Scope#forget_match_globals` invalidation because it reads the same
    /// binding. A splat or multi-arg call declines (`args.size != 1`).
    pub(crate) fn fold_last_match(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // An unproven `$~` falls to the RBS tier's answer, which the
        // reference's method dispatcher resolves by arity (`() ->
        // MatchData?`, `(int) -> String?`, `(Symbol|String) -> String?`) —
        // every 1-arity overload returns `String?`. The port's
        // all-overloads-agree collapse declines that tier (call_dispatch's
        // divergent-overload rule), so the fold answers the tier's union
        // itself, the same arity reading the legacy nilable source made
        // (fixture 65). A splat or multi-arg call declines (`args.size !=
        // 1`): the arity is unknown.
        let proven = env
            .get("$~")
            .copied()
            .is_some_and(|ty| self.index.class_name_of(interner, ty) == Some("MatchData"));
        if args.is_empty() {
            let match_data = self.nominal_or_untyped("MatchData", interner);
            return if proven {
                Some(match_data)
            } else {
                let nil = interner.nil();
                Some(rigor_types::Algebra::union(interner, &[match_data, nil]))
            };
        }
        if args.len() != 1 || !args_plain_positional {
            return None;
        }
        let string = self.nominal_or_untyped("String", interner);
        // `fold_last_match_group` (regexp_folding.rb:113): on a proven match
        // a value-pinned positive Integer N reads the matching `$N` global —
        // `String` when the group is unconditional on every successful
        // match, `String | nil` when it is not. Every other 1-arity call
        // defers to RBS's `String?`.
        let refined = if proven {
            let arg_ty = self.type_of(ast, args[0], env, interner);
            match interner.get(arg_ty) {
                Type::Constant(Scalar::Int(n)) if *n > 0 => {
                    let group = env.get(format!("${n}").as_str()).copied();
                    matches!(group, Some(group)
                        if self.index.class_name_of(interner, group) == Some("String"))
                }
                _ => false,
            }
        } else {
            false
        };
        if refined {
            return Some(string);
        }
        let nil = interner.nil();
        Some(rigor_types::Algebra::union(interner, &[string, nil]))
    }

    /// `i.clamp(min, max)` on a bare `Integer` / `Float` receiver, the
    /// two-scalar half of #861's `try_fold_unbounded_clamp`
    /// (`fold_unbounded_clamp_pair`). Both bounds must pin to constants of the
    /// receiver's own class; `clamp` then returns inside the bracket whatever
    /// the receiver's own value is. As upstream's `build_integer_range`, a
    /// one-point Integer bracket collapses to its Constant; a Float bracket
    /// stays a `FloatRange` (`Float[2.0..2.0]`).
    ///
    /// A reversed bracket, a mixed-class pair, a NaN bound, or any unpinned
    /// bound declines: the caller then answers the RBS `(A min, B max) ->
    /// (self | A | B)` union (`clamp_fallback_type`).
    pub(crate) fn clamp_pair_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let lo = self.range_endpoint(ast, lo_arg, env, interner)?;
        let hi = self.range_endpoint(ast, hi_arg, env, interner)?;
        match class_name {
            "Integer" => {
                let (Endpoint::Int(lo), Endpoint::Int(hi)) = (lo, hi) else {
                    return None;
                };
                if lo > hi {
                    return None;
                }
                Some(if lo == hi {
                    interner.intern(Type::Constant(Scalar::Int(lo)))
                } else {
                    interner.intern(Type::IntegerRange { min: Some(lo), max: Some(hi) })
                })
            }
            "Float" => {
                let (Endpoint::Float(lo), Endpoint::Float(hi)) = (lo, hi) else {
                    return None;
                };
                if lo > hi {
                    return None;
                }
                let range = FloatRangeScalar::new(lo, hi, false)?;
                Some(interner.intern(Type::FloatRange(range)))
            }
            _ => None,
        }
    }

    /// `i.clamp(range)` on a bare `Integer` / `Float` receiver (`class_name`),
    /// where every present end of the literal `arg` is a value of the
    /// receiver's own class.
    ///
    /// The reference answers it from one of two tiers. #861's
    /// `try_fold_unbounded_clamp` folds a closed or open, non-reversed,
    /// inclusive bracket with no NaN bound to the bounded carrier
    /// (`build_integer_range`: `Integer[1..9]`, `positive-int` for `1..`, the
    /// constant for `1..1`; `Float[1.0..]` for a Float receiver). Every
    /// bracket it declines — an exclusive end, a reversed bracket, a mixed
    /// endpoint class, a NaN bound — reaches the RBS `[A] (Range[A]) ->
    /// (self | A)` union (`clamp_fallback_type`).
    pub(crate) fn clamp_range_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let ends = [range.lo, range.hi];
        // `clamp_bracket`: an exclusive range with an end raises at run time,
        // and the fold declines it, as it does a reversed bracket.
        let exclusive_end = range.exclude_end && range.hi.is_some();
        if exclusive_end {
            return None;
        }
        match class_name {
            "Integer" => {
                let mut ints = [None, None];
                for (slot, end) in ints.iter_mut().zip(ends) {
                    match end {
                        Some(Endpoint::Int(i)) => *slot = Some(i),
                        Some(Endpoint::Float(_)) => return None,
                        None => {}
                    }
                }
                let [lo, hi] = ints;
                if matches!((lo, hi), (Some(lo), Some(hi)) if lo > hi) {
                    return None;
                }
                Some(self.integer_range_result(lo, hi, interner))
            }
            "Float" => {
                let mut floats = [None, None];
                for (slot, end) in floats.iter_mut().zip(ends) {
                    match end {
                        Some(Endpoint::Float(f)) => *slot = Some(f),
                        Some(Endpoint::Int(_)) => return None,
                        None => {}
                    }
                }
                let [lo, hi] = floats;
                let lo = lo.unwrap_or(f64::NEG_INFINITY);
                let hi = hi.unwrap_or(f64::INFINITY);
                if lo > hi {
                    return None;
                }
                let range = FloatRangeScalar::new(lo, hi, false)?;
                Some(interner.intern(Type::FloatRange(range)))
            }
            _ => None,
        }
    }

    /// The RBS fallback for a `clamp` the folds declined: `(A min, B max) ->
    /// (self | A | B)` for a pair, `[A] (Range[A]) -> (self | A)` for a
    /// range literal. Only pinned numeric arguments are read; `nil`, unpinned
    /// values and non-numeric arguments decline so the call stays silent like
    /// the reference's untyped envelope.
    pub(crate) fn clamp_fallback_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !matches!(class_name, "Integer" | "Float") {
            return None;
        }
        let self_ty = self.nominal_or_untyped(class_name, interner);
        let mut members = vec![self_ty];
        match args {
            [only] => {
                let arg_ty = self.type_of(ast, *only, env, interner);
                match interner.get(arg_ty).clone() {
                    Type::Constant(Scalar::Range(range)) => {
                        let mut saw_endpoint = false;
                        for endpoint in [range.begin(), range.end()].into_iter().flatten() {
                            saw_endpoint = true;
                            let name = match endpoint {
                                Scalar::Int(_) => "Integer",
                                Scalar::Float(_) => "Float",
                                _ => return None,
                            };
                            members.push(self.nominal_or_untyped(name, interner));
                        }
                        if !saw_endpoint {
                            return None;
                        }
                    }
                    // A non-literal range whose element type the port knows
                    // (`1..x` reads `Range[Integer]`; `0.0..Float::NAN`
                    // reads `Range[Float]`): the RBS `[A] (Range[A]) ->
                    // (self | A)` binds A from that element.
                    Type::Nominal { class, args } if args.len() == 1 => {
                        let is_range = self
                            .index
                            .class_name_for_id(class)
                            .or_else(|| self.source.class_name_for_id(class))
                            == Some("Range");
                        if !is_range {
                            return None;
                        }
                        let elem = args[0];
                        let name = match interner.get(elem) {
                            Type::Nominal { class, args } if args.is_empty() => self
                                .index
                                .class_name_for_id(*class)
                                .or_else(|| self.source.class_name_for_id(*class)),
                            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) => {
                                Some("Integer")
                            }
                            Type::Constant(Scalar::Float(_)) => Some("Float"),
                            _ => None,
                        }?;
                        if !matches!(name, "Integer" | "Float") {
                            return None;
                        }
                        members.push(self.nominal_or_untyped(name, interner));
                    }
                    _ => return None,
                }
                Some(rigor_types::Algebra::union(interner, &members))
            }
            [lo, hi] => {
                for &arg in [lo, hi] {
                    let arg_ty = self.type_of(ast, arg, env, interner);
                    match interner.get(arg_ty) {
                        Type::Constant(Scalar::Int(_) | Scalar::Float(_)) => {
                            members.push(arg_ty);
                        }
                        Type::Nominal { class, args } if args.is_empty() => {
                            let name = self
                                .index
                                .class_name_for_id(*class)
                                .or_else(|| self.source.class_name_for_id(*class));
                            if matches!(name, Some("Integer" | "Float")) {
                                members.push(arg_ty);
                            } else {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
                Some(rigor_types::Algebra::union(interner, &members))
            }
            _ => None,
        }
    }

    /// `IntegerRange#clamp(min, max)` (`range_clamp`): intersect the
    /// receiver's bracket with the argument bracket. An empty intersection or
    /// a reversed pair declines to the RBS union fallback.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn clamp_integer_range_pair(
        &self,
        recv_min: Option<i64>,
        recv_max: Option<i64>,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let (Endpoint::Int(lo), Endpoint::Int(hi)) = (
            self.range_endpoint(ast, lo_arg, env, interner)?,
            self.range_endpoint(ast, hi_arg, env, interner)?,
        ) else {
            return None;
        };
        if lo > hi {
            return None;
        }
        let new_min = Some(recv_min.map_or(lo, |r| r.max(lo)));
        let new_max = Some(recv_max.map_or(hi, |r| r.min(hi)));
        if let (Some(a), Some(b)) = (new_min, new_max) {
            if a > b {
                return None;
            }
        }
        Some(self.integer_range_result(new_min, new_max, interner))
    }

    /// `IntegerRange#clamp(range)` (`try_fold_clamp_range`): the one-argument
    /// twin of [`Self::clamp_integer_range_pair`], keeping the receiver's own
    /// bound on an open side.
    pub(crate) fn clamp_integer_range_range(
        &self,
        recv_min: Option<i64>,
        recv_max: Option<i64>,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        if range.exclude_end && range.hi.is_some() {
            return None;
        }
        let mut ends = [None, None];
        for (slot, end) in ends.iter_mut().zip([range.lo, range.hi]) {
            match end {
                Some(Endpoint::Int(i)) => *slot = Some(i),
                Some(Endpoint::Float(_)) => return None,
                None => {}
            }
        }
        let [lo, hi] = ends;
        if matches!((lo, hi), (Some(l), Some(h)) if l > h) {
            return None;
        }
        let new_min = match lo {
            Some(l) => Some(recv_min.map_or(l, |r| r.max(l))),
            None => recv_min,
        };
        let new_max = match hi {
            Some(h) => Some(recv_max.map_or(h, |r| r.min(h))),
            None => recv_max,
        };
        if let (Some(a), Some(b)) = (new_min, new_max) {
            if a > b {
                return None;
            }
        }
        Some(self.integer_range_result(new_min, new_max, interner))
    }

    /// `FloatRange#clamp(min, max)` (`try_fold_ternary_float_range`): the
    /// reference's `float_range_clamp`, keeping the receiver's tighter end and
    /// exclusivity.
    pub(crate) fn clamp_float_range_pair(
        &self,
        recv: FloatRangeScalar,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let lo = Self::real_endpoint_f64(self.range_endpoint(ast, lo_arg, env, interner)?)?;
        let hi = Self::real_endpoint_f64(self.range_endpoint(ast, hi_arg, env, interner)?)?;
        if lo > hi {
            return None;
        }
        self.float_range_clamp_result(recv, Some(lo), Some(hi), interner)
    }

    /// `FloatRange#clamp(range)` (`try_fold_clamp_range`): the one-argument
    /// twin, accepting Integer or Float bracket ends.
    pub(crate) fn clamp_float_range_range(
        &self,
        recv: FloatRangeScalar,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        if range.exclude_end && range.hi.is_some() {
            return None;
        }
        let lower = match range.lo {
            Some(end) => Some(Self::real_endpoint_f64(end)?),
            None => None,
        };
        let upper = match range.hi {
            Some(end) => Some(Self::real_endpoint_f64(end)?),
            None => None,
        };
        if let (Some(lo), Some(hi)) = (lower, upper) {
            if lo > hi {
                return None;
            }
        }
        self.float_range_clamp_result(recv, lower, upper, interner)
    }

    fn real_endpoint_f64(end: Endpoint) -> Option<f64> {
        match end {
            Endpoint::Int(i) => Some(i as f64),
            Endpoint::Float(f) if !f.is_nan() => Some(f),
            Endpoint::Float(_) => None,
        }
    }

    fn float_range_clamp_result(
        &self,
        recv: FloatRangeScalar,
        min_arg: Option<f64>,
        max_arg: Option<f64>,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let new_min = match min_arg {
            None => recv.min_value(),
            Some(m) => recv.min_value().max(m),
        };
        let (new_max, exclusive) = match max_arg {
            Some(m) if m < recv.canonical_max() => (m, false),
            _ => (recv.max_value(), recv.exclude_end()),
        };
        let upper = if exclusive { prev_float(new_max) } else { new_max };
        if new_min > upper {
            return None;
        }
        let range = FloatRangeScalar::new(new_min, new_max, exclusive)?;
        Some(interner.intern(Type::FloatRange(range)))
    }

    fn integer_range_result(
        &self,
        min: Option<i64>,
        max: Option<i64>,
        interner: &mut Interner,
    ) -> TypeId {
        match (min, max) {
            (Some(lo), Some(hi)) if lo == hi => {
                interner.intern(Type::Constant(Scalar::Int(lo)))
            }
            (min, max) => interner.intern(Type::IntegerRange { min, max }),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{CoreIndex, Interner, SourceIndex, TypeEnv, Typer};
    use rigor_parse::{lower, parse, Node};

    /// The type of the LAST call with an explicit-or-implicit receiver in `src`.
    fn ty_of_last_call(src: &str) -> String {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let typer = Typer::with_source(&index, &source);
        let mut i = Interner::new();
        let env = TypeEnv::new();
        let call_id = ast
            .iter()
            .filter_map(|(id, n)| matches!(n, Node::Call { .. }).then_some(id))
            .last()
            .unwrap();
        let ty = typer.type_of(&ast, call_id, &env, &mut i);
        rigor_types::describe(&i, ty)
    }

    // `describe` renders a core Nominal by id (Integer = Class<1>, Float =
    // Class<2>) and an `IntegerRange` as `(min..max)`.
    const INTEGER: &str = "Class<1>";
    const FLOAT: &str = "Class<2>";
    const UNTYPED: &str = "Dynamic[top]";

    #[test]
    fn rand_over_an_integer_literal_range_reads_the_interval() {
        assert_eq!(ty_of_last_call("rand(1..6)\n"), "(1..6)");
        assert_eq!(ty_of_last_call("rand(1...2)\n"), "(1..1)");
        assert_eq!(ty_of_last_call("rand(-3..-1)\n"), "(-3..-1)");
        assert_eq!(ty_of_last_call("Random.rand(1..6)\n"), "(1..6)");
    }

    #[test]
    fn rand_reads_float_ranges_and_declines_the_rest() {
        assert_eq!(ty_of_last_call("rand(1.0..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand(1.0...2.0)\n"), "(1.0...2.0)");
        assert_eq!(ty_of_last_call("rand(0.0...1.0)\n"), "(0.0...1.0)");
        assert_eq!(ty_of_last_call("rand(1..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand(1.0..2)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand(1.0..1.0)\n"), "(1.0..1.0)");
        assert_eq!(ty_of_last_call("Random.rand(1.0..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("Random.rand(1.0..2)\n"), "(1.0..2.0)");
        for src in [
            "rand(1..)\n",
            "rand(..6)\n",
            "rand(5..1)\n",
            "rand(1...1)\n",
            "rand(-9223372036854775808...-9223372036854775808)\n",
            "rand(1.0...1.0)\n",
            "rand(1.0..Float::INFINITY)\n",
            "rand('a'..'z')\n",
            "rand(2**70..2**71)\n",
            "Random.rand(5..1)\n",
            "Random.rand(1..)\n",
        ] {
            assert_eq!(ty_of_last_call(src), UNTYPED, "{src}");
        }
    }

    #[test]
    fn clamp_over_a_same_class_range() {
        // #861's fold: the bounded bracket, the constant for a one-point one.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1..9)\n"), "(1..9)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1..)\n"), "(1..)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(4..4)\n"), "Constant[4]");
        // The fold declines; the RBS `self | A` joins to the bare class.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1...9)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(9..1)\n"), INTEGER);
        assert_eq!(ty_of_last_call("rand.clamp(1.0...2.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("rand.clamp(2.0..1.0)\n"), FLOAT);
        // `Float::NAN` types a bare `Float` in the port, not a pinned end:
        // the literal is `Range[Float]`, so the RBS fallback binds A=Float.
        assert_eq!(ty_of_last_call("rand.clamp(0.0..Float::NAN)\n"), FLOAT);
        // A folded Float bracket is the new Float range carrier.
        assert_eq!(ty_of_last_call("rand.clamp(1.0..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand.clamp(1.0..)\n"), "(1.0..Infinity)");
        assert_eq!(ty_of_last_call("rand.clamp(..2.0)\n"), "(-Infinity..2.0)");
        assert_eq!(
            ty_of_last_call("rand.clamp(1.0..Float::INFINITY)\n"),
            "(1.0..Infinity)"
        );
        // A mixed bracket reaches the RBS `self | A` union.
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1.0..9.0)\n"),
            "Class<1> | Class<2>"
        );
        assert_eq!(
            ty_of_last_call("rand.clamp(1..9)\n"),
            "Class<1> | Class<2>"
        );
        // A value-pinned receiver folds through the scalar clamp fold.
        assert_eq!(ty_of_last_call("5.clamp(1..9)\n"), "Constant[5]");
    }

    #[test]
    fn clamp_over_an_integer_scalar_pair() {
        // #861's `fold_unbounded_clamp_pair`: the bounded bracket, and the
        // constant for a one-point one.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1, 9)\n"), "(1..9)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(-3, -1)\n"), "(-3..-1)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1, 1)\n"), "Constant[1]");
        // The fold declines a reversed bracket; the RBS `self | A | B`
        // union carries the receiver class and both literal bounds.
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(9, 1)\n"),
            "Class<1> | Constant[1] | Constant[9]"
        );
    }

    #[test]
    fn clamp_pair_declines_bignum_unpinned_and_nil_bounds() {
        for src in [
            // The two-scalar form has no nil one-sided spelling in the fold.
            "Integer.sqrt(5).clamp(nil, 9)\n",
            // Bignum endpoints do not fit the port's i64 IntegerRange.
            "Integer.sqrt(5).clamp(2**70, 2**71)\n",
            // An unpinned end is not a static bracket.
            "def c(x)\n  Integer.sqrt(5).clamp(1, x)\nend\n",
        ] {
            assert_eq!(ty_of_last_call(src), UNTYPED, "{src}");
        }
        // A mixed bracket is the RBS `self | A | B` union.
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1.0, 9.0)\n"),
            "Class<1> | Constant[1] | Constant[9]"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9.0)\n"),
            "Class<1> | Constant[1] | Constant[9]"
        );
        // A Float bracket is the Float range carrier; a mixed Float pair is
        // the RBS union.
        assert_eq!(ty_of_last_call("rand.clamp(1.0, 2.0)\n"), "(1.0..2.0)");
        assert_eq!(
            ty_of_last_call("rand.clamp(2.0, 1.0)\n"),
            "Class<2> | Constant[1] | Constant[2]"
        );
        assert_eq!(
            ty_of_last_call("rand.clamp(1, 2)\n"),
            "Class<2> | Constant[1] | Constant[2]"
        );
    }

    #[test]
    fn clamp_chains_intersect_the_bracket_on_bounded_receivers() {
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(2, 5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1..9).clamp(2, 5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(2..5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1..9).clamp(2..5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(5, 5)\n"),
            "Constant[5]"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(10, 20)\n"),
            "Class<1> | Constant[10] | Constant[20]"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1..9).clamp(9..1)\n"),
            INTEGER
        );
        assert_eq!(
            ty_of_last_call("rand(1.0..2.0).clamp(1.5, 3.0)\n"),
            "(1.5..2.0)"
        );
        assert_eq!(
            ty_of_last_call("rand(1.0..2.0).clamp(0.0..1.5)\n"),
            "(1.0..1.5)"
        );
        assert_eq!(
            ty_of_last_call("rand(1.0..2.0).clamp(5.0, 6.0)\n"),
            "Class<2> | Constant[5] | Constant[6]"
        );
    }

    #[test]
    fn random_instance_rand_selects_the_overload_by_argument_shape() {
        assert_eq!(ty_of_last_call("Random.new.rand(1..6)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Random.new.rand(1.0..2.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("Random.new.rand(5)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Random.new.rand(1.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("Random.new.rand\n"), FLOAT);
    }

    /// A project `def rand` / `def clamp` in any form stands in for a
    /// redefinition: the folds decline.
    #[test]
    fn a_file_local_redefinition_declines_the_folds() {
        assert_eq!(
            ty_of_last_call("class Random\n  def self.rand(x) = x\nend\nRandom.rand(1..6)\n"),
            UNTYPED
        );
        assert_eq!(
            ty_of_last_call("class Integer\n  def clamp(r) = r\nend\nInteger.sqrt(5).clamp(1..9)\n"),
            UNTYPED
        );
        assert_eq!(
            ty_of_last_call("class Integer\n  def clamp(a, b) = a\nend\nInteger.sqrt(5).clamp(1, 9)\n"),
            UNTYPED
        );
    }
}
