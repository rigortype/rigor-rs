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
use rigor_types::{Interner, Scalar, Type};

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

    /// `RandomFolding.interval_for_args` for a one-argument draw: the class of
    /// the bounded carrier a draw over the literal range `arg` lands in —
    /// `"Integer"` when both ends are Integers, `"Float"` otherwise (a mixed
    /// `1..2.0` reads through `to_f`) — or `None` where the reference declines
    /// to its RBS envelope: an open end (`Errno::EDOM`), a non-finite Float
    /// end, or an EMPTY range (`rand(5..1)` / `rand(1...1)` return nil,
    /// `Random.rand(5..1)` raises).
    pub(crate) fn random_draw_class(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<&'static str> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let (lo, hi) = (range.lo?, range.hi?);
        match (lo, hi) {
            (Endpoint::Int(lo), Endpoint::Int(hi)) => {
                // `integer_range_interval`: `upper -= 1 if exclusive`.
                let hi = if range.exclude_end { hi.checked_sub(1)? } else { hi };
                (lo <= hi).then_some("Integer")
            }
            _ => {
                let (lo, hi) = (lo.to_f(), hi.to_f());
                // `real_endpoint?`: a Float end must be finite.
                if !lo.is_finite() || !hi.is_finite() {
                    return None;
                }
                // `float_range_interval`: `lower > (exclusive ? upper.prev_float
                // : upper)` declines. Between finite doubles nothing sits
                // strictly inside `(upper.prev_float, upper)`, so the exclusive
                // test is `lower >= upper`.
                let empty = if range.exclude_end { lo >= hi } else { lo > hi };
                (!empty).then_some("Float")
            }
        }
    }

    /// `i.clamp(range)` on a bare `Integer` / `Float` receiver (`class_name`),
    /// where every present end of the literal `arg` is a value of the
    /// receiver's own class: the receiver's class.
    ///
    /// The reference answers it from one of two tiers, and both land in that
    /// class. #861's `try_fold_unbounded_clamp` folds a closed or open,
    /// non-reversed, inclusive bracket to the bounded carrier
    /// (`Integer[1..9]`, `positive-int` for `1..`, `Float[1.0..]` for an
    /// infinite end); every bracket it declines — an exclusive end, a reversed
    /// bracket, a NaN bound — reaches the RBS `[A] (Range[A]) -> (self | A)`
    /// with `A` the same class, which joins to it (probed at the pin:
    /// `n.clamp(1...9)` and `n.clamp(9..1)` read `Integer`,
    /// `x.clamp(0.0..Float::NAN)` reads `Float`). A mixed bracket
    /// (`n.clamp(1.0..9.0)` on an Integer) is `Float | Integer` there and
    /// declines here.
    pub(crate) fn clamp_range_class(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<&'static str> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let mut present = [range.lo, range.hi].into_iter().flatten();
        match class_name {
            "Integer" => present
                .all(|e| matches!(e, Endpoint::Int(_)))
                .then_some("Integer"),
            "Float" => present
                .all(|e| matches!(e, Endpoint::Float(_)))
                .then_some("Float"),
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

    // `describe` renders a core Nominal by id: Integer = Class<1>, Float = Class<2>.
    const INTEGER: &str = "Class<1>";
    const FLOAT: &str = "Class<2>";
    const UNTYPED: &str = "Dynamic[top]";

    #[test]
    fn rand_over_a_literal_range_reads_the_interval_class() {
        assert_eq!(ty_of_last_call("rand(1..6)\n"), INTEGER);
        assert_eq!(ty_of_last_call("rand(1...2)\n"), INTEGER);
        assert_eq!(ty_of_last_call("rand(1.0..2.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("rand(1..2.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("Random.rand(1..6)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Random.rand(1.0..2)\n"), FLOAT);
    }

    #[test]
    fn rand_declines_every_range_the_interval_fold_declines() {
        for src in [
            "rand(1..)\n",
            "rand(..6)\n",
            "rand(5..1)\n",
            "rand(1...1)\n",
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
    fn clamp_over_a_same_class_range_reads_the_receiver_class() {
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1..9)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1...9)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(..9)\n"), INTEGER);
        assert_eq!(ty_of_last_call("rand.clamp(1.0..2.0)\n"), FLOAT);
        // A mixed bracket is `Float | Integer` upstream: decline.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1.0..9.0)\n"), UNTYPED);
        assert_eq!(ty_of_last_call("rand.clamp(1..9)\n"), UNTYPED);
        // A value-pinned receiver is not this fold's.
        assert_eq!(ty_of_last_call("5.clamp(1..9)\n"), UNTYPED);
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
    }
}
