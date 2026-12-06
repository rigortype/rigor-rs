//! ADR-109 stage 1 (rigor-rs#130): calls whose one argument is a Range
//! LITERAL, read through the literal's endpoints.
//!
//! The port types a range literal `Dynamic[top]` (the reference's
//! `Constant[1..6]` has no carrier here), so a call over one never selected
//! the overload that answers the element type. These are the reference's
//! precise folds that read such a literal, answered at their CLASS:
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
use rigor_types::{Interner, Scalar, Type, TypeId};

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
    /// integer_range` never collapses).
    ///
    /// `None` everywhere else. Where the reference declines to its RBS
    /// envelope — an open end (`Errno::EDOM`), a non-finite Float end, or an
    /// EMPTY range (`rand(5..1)` / `rand(1...1)` return nil,
    /// `Random.rand(5..1)` raises) — and also where it answers a Float range
    /// (`rand(1.0..2.0)` is `Float[1.0..2.0]`, a mixed `1..2.0` reads through
    /// `to_f`): the port has no Float range carrier, and the bare `Float` in
    /// its place is NOT safe — joined with a literal (`x = 3.0 if c`) it
    /// collapses to `Float` and witnesses where the reference's
    /// `3.0 | Float[1.0..2.0]` stays silent. The Integer answer is the bounded
    /// carrier for the same reason (`3 | Integer[1..6]` declines on both
    /// engines; `3 | Integer` would fire).
    pub(crate) fn random_draw_type(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let (Endpoint::Int(lo), Endpoint::Int(hi)) = (range.lo?, range.hi?) else {
            return None;
        };
        // `integer_range_interval`: `upper -= 1 if exclusive`.
        let hi = if range.exclude_end { hi.checked_sub(1)? } else { hi };
        (lo <= hi).then(|| {
            interner.intern(Type::IntegerRange { min: Some(lo), max: Some(hi) })
        })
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

    /// `i.clamp(min, max)` on a bare `Integer` receiver, the two-scalar half
    /// of #861's `try_fold_unbounded_clamp` (`fold_unbounded_clamp_pair`).
    /// Both bounds must pin to small Integer constants; `clamp` then returns
    /// inside the bracket whatever the receiver's own value is. As upstream's
    /// `build_integer_range`, a one-point bracket collapses to its Constant.
    ///
    /// A reversed bracket is the fold's decline: the RBS `(self | A)` answer
    /// is still wholly Integer for an Integer receiver and Integer bounds, so
    /// the bare class is its exact erasure (`Integer[1] | Integer[9] |
    /// Integer` absorbs to `Integer` — the reference prints the members for
    /// precision, but the dispatch surface is the same). A Bignum, a Float or
    /// nil bound, and anything the port cannot pin decline whole: a mixed
    /// bracket's union contains non-Integer values, and bare `Integer` there
    /// would invent witnesses the reference's union does not have.
    pub(crate) fn clamp_pair_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if class_name != "Integer" {
            return None;
        }
        let (Endpoint::Int(lo), Endpoint::Int(hi)) = (
            self.range_endpoint(ast, lo_arg, env, interner)?,
            self.range_endpoint(ast, hi_arg, env, interner)?,
        ) else {
            return None;
        };
        if lo > hi {
            return Some(self.nominal_or_untyped("Integer", interner));
        }
        Some(if lo == hi {
            interner.intern(Type::Constant(Scalar::Int(lo)))
        } else {
            interner.intern(Type::IntegerRange { min: Some(lo), max: Some(hi) })
        })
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
    /// bracket it declines — an exclusive end, a reversed bracket, a NaN
    /// bound — reaches the RBS `[A] (Range[A]) -> (self | A)` with `A` the
    /// receiver's class, which joins to the bare class (probed at the pin:
    /// `n.clamp(1...9)` and `n.clamp(9..1)` read `Integer`,
    /// `x.clamp(0.0..Float::NAN)` reads `Float`).
    ///
    /// The port answers the same carrier, except the folded Float bracket
    /// (a Float range carrier the port lacks, unsafe as bare `Float` under a
    /// join — see [`Self::random_draw_type`]), which declines. A mixed
    /// bracket (`n.clamp(1.0..9.0)` on an Integer) is `Float | Integer` on
    /// the reference and declines here.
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
                if exclusive_end || matches!((lo, hi), (Some(lo), Some(hi)) if lo > hi) {
                    return Some(self.nominal_or_untyped("Integer", interner));
                }
                Some(match (lo, hi) {
                    (Some(lo), Some(hi)) if lo == hi => {
                        interner.intern(Type::Constant(Scalar::Int(lo)))
                    }
                    (min, max) => interner.intern(Type::IntegerRange { min, max }),
                })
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
                let nan = floats.iter().flatten().any(|f| f.is_nan());
                let reversed = matches!((lo, hi), (Some(lo), Some(hi)) if lo > hi);
                (nan || exclusive_end || reversed)
                    .then(|| self.nominal_or_untyped("Float", interner))
            }
            _ => None,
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
    fn rand_declines_every_range_the_interval_fold_declines_and_float_ranges() {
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
            // No Float range carrier: a bare `Float` would collapse under a join.
            "rand(1.0..2.0)\n",
            "rand(1..2.0)\n",
            "Random.rand(1.0..2)\n",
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
        // the literal is not static, so the call declines (the reference
        // answers `Float`).
        assert_eq!(ty_of_last_call("rand.clamp(0.0..Float::NAN)\n"), UNTYPED);
        // A folded Float bracket has no port carrier: decline.
        assert_eq!(ty_of_last_call("rand.clamp(1.0..2.0)\n"), UNTYPED);
        // A mixed bracket is `Float | Integer` upstream: decline.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1.0..9.0)\n"), UNTYPED);
        assert_eq!(ty_of_last_call("rand.clamp(1..9)\n"), UNTYPED);
        // A value-pinned receiver is not this fold's.
        assert_eq!(ty_of_last_call("5.clamp(1..9)\n"), UNTYPED);
    }

    #[test]
    fn clamp_over_an_integer_scalar_pair() {
        // #861's `fold_unbounded_clamp_pair`: the bounded bracket, and the
        // constant for a one-point one.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1, 9)\n"), "(1..9)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(-3, -1)\n"), "(-3..-1)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1, 1)\n"), "Constant[1]");
        // The fold declines a reversed bracket; the RBS `self | A` erases to
        // the bare class because every member is an Integer.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(9, 1)\n"), INTEGER);
    }

    #[test]
    fn clamp_pair_declines_mixed_float_bignum_and_unpinned_bounds() {
        for src in [
            // A mixed bracket's union contains Float values; bare Integer is
            // not a sound erasure of it.
            "Integer.sqrt(5).clamp(1.0, 9.0)\n",
            "Integer.sqrt(5).clamp(1, 9.0)\n",
            // The two-scalar form has no nil one-sided spelling.
            "Integer.sqrt(5).clamp(nil, 9)\n",
            // Bignum endpoints do not fit the port's i64 IntegerRange.
            "Integer.sqrt(5).clamp(2**70, 2**71)\n",
            // An unpinned end is not a static bracket.
            "def c(x)\n  Integer.sqrt(5).clamp(1, x)\nend\n",
            // A valid Float bracket needs the missing Float range carrier.
            "rand.clamp(1.0, 2.0)\n",
        ] {
            assert_eq!(ty_of_last_call(src), UNTYPED, "{src}");
        }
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
