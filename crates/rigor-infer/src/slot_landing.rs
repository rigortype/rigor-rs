//! Port of `Rigor::Inference::SlotLanding` (`lib/rigor/inference/slot_landing.rb`
//! at v0.5.1 `39fb67d80`; ADR-116 WD15, upstream #3487 slice G1, issue #3571).
//!
//! Where Ruby lands supplied positional values in a parameter list. A demand
//! is four integers-and-a-flag, `(required, optional, rest, post)`: the
//! leading required positionals, the optionals, whether a rest is declared,
//! and the required positionals after it. A supply is a count of values. The
//! answers are supply indices, so a consumer keeps its own carriers and
//! policies and asks only where a value lands.
//!
//! `strict: true` is a method or a lambda called directly: too few or too many
//! values is an arity error. `strict: false` is a proc, a block that is
//! yielded to, multiple assignment or a `for` index: missing values are
//! [`ABSENT`] and extra ones are dropped. Leniency is positional only; a
//! required or unknown keyword raises in both modes, and no function here
//! answers that.
//!
//! This module takes integers, booleans and enums and requires nothing beyond
//! `std`: no type, no Prism node, no `Scope`. [`crate::slot_demand`] projects
//! a parameter list onto the integers. `crates/rigor-infer/tests/slot_landing_oracle.rs`
//! holds every function to the interpreter via the committed CRuby table.

use std::ops::{Range, RangeFrom, RangeInclusive};

/// A parameter list's keyword demand (`SlotDemand`'s fifth field):
/// no keyword parameter, a keyword or `**kw`, or `**nil`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeywordDemand {
    /// No keyword parameter.
    None,
    /// A keyword (`k:`, `k: 0`) or a keyword rest (`**kw`).
    Declared,
    /// `**nil`.
    Forbidden,
}

/// The keyword supply a call makes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeywordSupply {
    /// `k: 1`, or a `**h` known non-empty.
    Present,
    /// No keywords, or `**{}`.
    Absent,
    /// A `**h` whose emptiness is unknown.
    Maybe,
}

/// Rule K's answer: whether a call's keywords land as one more positional
/// value, or the raise `**nil` is certain to produce.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeywordLands {
    /// The keywords land as one more positional Hash.
    Yes,
    /// They do not land.
    No,
    /// They land on one path and not the other.
    Maybe,
    /// `**nil` with a certain keyword raises.
    Error,
}

/// One positional slot's landing: the index of the supplied value that lands
/// there, or [`ABSENT`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    /// The supplied value at this index lands here.
    Index(usize),
    /// No supplied value lands here (`:absent`).
    Absent,
}

/// A slot no supplied value lands in. A lenient demand reads it as `nil` (a
/// required or trailing positional) or as its default (an optional one).
pub const ABSENT: Slot = Slot::Absent;

/// [`fixed`]'s answer: per positional slot in declaration order (required,
/// optional, post) the value that lands there or [`ABSENT`], and the half-open
/// range of indices the rest collects (`None` when the demand declares no
/// rest).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FixedLanding {
    /// Per positional slot in declaration order: the landed index or `ABSENT`.
    pub slots: Vec<Slot>,
    /// The half-open index range the rest collects; `None` without a rest.
    pub rest: Option<Range<usize>>,
}

/// The range of supply indices that may land in one positional slot of
/// [`range`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SlotIndices {
    /// A single index (`slot..slot` in the Ruby source).
    One(usize),
    /// A bounded inclusive range (`first..last` in the Ruby source).
    Bounded(RangeInclusive<usize>),
    /// An endless range (`first..` in the Ruby source).
    Endless(RangeFrom<usize>),
}

/// The range of supply indices that may land in the rest of [`range`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RestRange {
    /// A half-open range (`start...end` in the Ruby source).
    Bounded(Range<usize>),
    /// An endless range (`start..` in the Ruby source).
    Endless(RangeFrom<usize>),
}

/// [`range`]'s answer: per positional slot `[indices, absent]`, the rest's
/// range, and `spread_at_one`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RangeLanding {
    /// Per positional slot: the indices that may land there (`None` when none
    /// can) and whether some count leaves it [`ABSENT`].
    pub slots: Vec<(Option<SlotIndices>, bool)>,
    /// The half-open range of indices that may land in the rest; `None`
    /// without a rest.
    pub rest: Option<RestRange>,
    /// Whether a lenient demand that auto-splats receiving exactly one Array
    /// lands the Array's elements instead.
    pub spread_at_one: bool,
}

/// Where each of `count` values lands.
///
/// Returns `None` on a strict arity error. Otherwise `slots` holds, per
/// positional slot in declaration order (required, optional, post), the index
/// of the value that lands there or [`ABSENT`]; `rest` is the half-open range
/// of indices the rest collects (empty when it collects none), or `None` when
/// the demand declares no rest.
pub fn fixed(
    count: usize,
    required: usize,
    optional: usize,
    rest: bool,
    post: usize,
    strict: bool,
) -> Option<FixedLanding> {
    let mandatory = required + post;
    let ceiling = mandatory + optional;
    if strict && (count < mandatory || (!rest && count > ceiling)) {
        return None;
    }

    let filled = filled_count(count, mandatory, ceiling, rest);
    let taken = (filled - mandatory).min(optional);
    let slots = (0..ceiling)
        .map(|slot| {
            slot_index(slot, required, optional, taken, filled - post)
                .filter(|&index| index < count)
                .map_or(ABSENT, Slot::Index)
        })
        .collect();
    Some(FixedLanding {
        slots,
        rest: rest.then(|| (required + taken)..(filled - post)),
    })
}

/// Where the values land when the supply holds between `min` and `max` of
/// them (`max` `None` for no upper bound), as one answer over every count in
/// that interval.
///
/// It is the union of [`fixed`] over the counts, with one addition `fixed`
/// cannot state: `spread_at_one`. A lenient demand that auto-splats
/// ([`auto_splat`]) receiving exactly one value that is an Array lands that
/// Array's elements instead, so the consumer asks [`fixed`] again, leniently,
/// with the element count.
///
/// Returns `None` when every count in the interval is a strict arity error.
/// `spread_at_one` assumes the lone Array arrives without a keyword splat; an
/// empty or `:maybe` keyword splat beside a lone Array has no landing here.
pub fn range(
    min: usize,
    max: Option<usize>,
    required: usize,
    optional: usize,
    rest: bool,
    post: usize,
    strict: bool,
) -> Option<RangeLanding> {
    let mandatory = required + post;
    let ceiling = mandatory + optional;
    let (min, max) = if strict {
        strict_interval(min, max, mandatory, (!rest).then_some(ceiling))
    } else {
        (min, max)
    };
    if max.is_some_and(|max| min > max) {
        return None;
    }

    let low = filled_count(min, mandatory, ceiling, rest);
    let high = if max.is_none() && rest {
        None
    } else {
        Some(filled_count(max.unwrap_or(ceiling), mandatory, ceiling, rest))
    };
    let slots = (0..ceiling)
        .map(|slot| range_slot(slot, min, max, low, high, required, optional, post))
        .collect();
    let covers_one = min <= 1 && max.is_none_or(|max| 1 <= max);
    let spread = !strict && covers_one && auto_splat(required, optional, rest, post);
    Some(RangeLanding {
        slots,
        rest: rest.then(|| range_rest(high, required + optional, post)),
        spread_at_one: spread,
    })
}

/// Whether a block with this demand spreads a single yielded Array across its
/// positionals. CRuby decides it on the parameter list alone
/// (`vm_callee_setup_block_arg`): a mandatory positional or more than one
/// optional, except the bare `|a|`. A lenient `|a,|` counts as declaring a
/// rest (`SlotDemand::of_block`), so it spreads. Lambdas, methods and a block
/// yielded more or fewer than one value never spread, and neither does a yield
/// that also supplies a keyword.
///
/// An empty or `:maybe` keyword splat (`**{}`, `**h`) beside a lone Array has
/// no landing here. CRuby keeps the spread only for a block whose parameters
/// are all leading required ones; an optional, a rest, a keyword, `**nil` or a
/// `&blk` parameter stops it, and these integers carry neither the last two
/// nor that supply.
pub fn auto_splat(required: usize, optional: usize, rest: bool, post: usize) -> bool {
    let mandatory = required + post;
    if mandatory == 0 && optional <= 1 {
        return false;
    }

    !(mandatory == 1 && optional == 0 && !rest)
}

/// Rule K: whether the keywords a call supplies land as one more positional
/// value, a Hash after the others. They do exactly when the callee declares no
/// keyword. The caller adds one to the count it passes [`fixed`] for
/// [`KeywordLands::Yes`], and to the upper bound alone for
/// [`KeywordLands::Maybe`].
///
/// `**nil` under a [`KeywordSupply::Maybe`] supply answers
/// [`KeywordLands::No`]: the Hash lands nowhere on the path that does not
/// raise.
pub fn keyword_value_lands(demand: KeywordDemand, supply: KeywordSupply) -> KeywordLands {
    if supply == KeywordSupply::Absent || demand == KeywordDemand::Declared {
        return KeywordLands::No;
    }
    if demand == KeywordDemand::Forbidden {
        return if supply == KeywordSupply::Present {
            KeywordLands::Error
        } else {
            KeywordLands::No
        };
    }

    if supply == KeywordSupply::Present {
        KeywordLands::Yes
    } else {
        KeywordLands::Maybe
    }
}

/// The counts of `min..max` that are no strict arity error (`cap` `None` with
/// a rest).
fn strict_interval(
    min: usize,
    max: Option<usize>,
    mandatory: usize,
    cap: Option<usize>,
) -> (usize, Option<usize>) {
    let min = min.max(mandatory);
    let max = match cap {
        Some(cap) => Some(max.map_or(cap, |max| max.min(cap))),
        None => max,
    };
    (min, max)
}

/// The count the landing arithmetic runs on: extras dropped without a rest,
/// missing mandatory values padded.
fn filled_count(count: usize, mandatory: usize, ceiling: usize, rest: bool) -> usize {
    let capped = if rest { count } else { count.min(ceiling) };
    capped.max(mandatory)
}

/// The index slot `slot` reads, before the check that the supply reaches it;
/// `None` for an optional the supply does not reach.
fn slot_index(
    slot: usize,
    required: usize,
    optional: usize,
    taken: usize,
    post_start: usize,
) -> Option<usize> {
    if slot < required {
        return Some(slot);
    }

    let offset = slot - required;
    if offset < optional {
        return (offset < taken).then_some(slot);
    }

    Some(post_start + (offset - optional))
}

// The Ruby source carries the same `Metrics/ParameterLists` disable here.
#[allow(clippy::too_many_arguments)]
fn range_slot(
    slot: usize,
    min: usize,
    max: Option<usize>,
    low: usize,
    high: Option<usize>,
    required: usize,
    optional: usize,
    post: usize,
) -> (Option<SlotIndices>, bool) {
    let mandatory = required + post;
    if slot < required + optional {
        let reach = if slot < required { max } else { high };
        let floor = if slot < required { min } else { low };
        let threshold = if slot < required {
            slot
        } else {
            mandatory + slot - required
        };
        let indices = if reach.is_none_or(|reach| reach > threshold) {
            Some(SlotIndices::One(slot))
        } else {
            None
        };
        return (indices, floor <= threshold);
    }

    range_post(
        slot - optional,
        min,
        max,
        low - mandatory,
        high.map(|high| high - mandatory),
    )
}

/// A trailing slot reads index `first` while the supply is short of the
/// mandatory count, and one further along for each value past it
/// (`shift_low..shift_high`, `None` for unbounded).
fn range_post(
    first: usize,
    min: usize,
    max: Option<usize>,
    shift_low: usize,
    shift_high: Option<usize>,
) -> (Option<SlotIndices>, bool) {
    let lands = max.is_none_or(|max| max > first);
    if !lands {
        return (None, true);
    }

    let last = shift_high.map(|shift_high| first + shift_high);
    let indices = match last {
        Some(last) => SlotIndices::Bounded((first + shift_low)..=last),
        None => SlotIndices::Endless((first + shift_low)..),
    };
    (Some(indices), min <= first)
}

fn range_rest(high: Option<usize>, start: usize, post: usize) -> RestRange {
    match high {
        None => RestRange::Endless(start..),
        Some(high) => RestRange::Bounded(start..(high - post).max(start)),
    }
}
