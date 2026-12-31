//! Port of `Rigor::Inference::SlotDemand` (`lib/rigor/inference/slot_demand.rb`
//! at v0.5.1 `39fb67d80`; ADR-116 WD15, upstream #3487 slice G1, issue #3571).
//!
//! The projection of a parameter list onto the integers
//! [`crate::slot_landing`] reads. Every entry answers a [`Demand`]: the counts
//! of leading required, optional and trailing required positionals, whether a
//! rest is declared, and the keyword demand
//! [`crate::slot_landing::keyword_value_lands`] takes.
//!
//! What is not a positional slot is not counted: a block parameter (`&b`), a
//! block-local (`|a; b|`) and the keywords. A destructuring group (`|(a, b), c|`)
//! is one slot; what lands in it is destructured by a second, lenient landing
//! over that value's elements.
//!
//! `of_block` reads the Prism block-parameters node directly, the same node
//! `slot_demand.rb` reads. The port's lowered `BlockParamKind` list cannot
//! carry two things the oracle pins: `**nil` (Prism's
//! `NoKeywordsParameterNode`, dropped by the lowering) and the distinction
//! between a destructuring group in a required slot and one after a rest (both
//! lower to `BlockParamKind::Other`); `BlockParamKind::ImplicitRest`'s
//! `!strict` reading is preserved here.

use rigor_parse::ruby_prism::BlockParametersNode;

use crate::slot_landing::KeywordDemand;

/// A parameter list's demand: the counts of leading required, optional and
/// trailing required positionals, whether a rest is declared, and the keyword
/// demand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Demand {
    /// Leading required positionals.
    pub required: usize,
    /// Optional positionals.
    pub optional: usize,
    /// Whether a rest is declared.
    pub rest: bool,
    /// Trailing required positionals (after the rest).
    pub post: usize,
    /// The keyword demand.
    pub keywords: KeywordDemand,
}

/// The RBS function type [`of_rbs`] projects: the parameter-list shape
/// `slot_demand.rb` reads off `RBS::Types::Function`.
///
/// `Untyped` is RBS's `RBS::Types::UntypedFunction` (`(?) -> untyped`), which
/// declares no parameter list, so `of_rbs` answers `None`.
///
/// The port's `rigor_index::OverloadSignature` retains every field here except
/// the trailing-positional COUNT (only `has_trailing_positionals`), so the
/// projection takes this carrier; a later adoption that retains the count
/// fills it from the overload.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RbsFunction {
    /// A typed RBS function `(req, ?opt, *rest, post, k:, ?k:, **kw) -> T`.
    Typed {
        /// Required positional parameters.
        required_positionals: usize,
        /// Optional positional parameters (`?T`).
        optional_positionals: usize,
        /// Whether a positional rest (`*T`) is declared.
        rest_positionals: bool,
        /// Trailing positional parameters (after the rest).
        trailing_positionals: usize,
        /// Whether any required keyword is declared.
        required_keywords: bool,
        /// Whether any optional keyword is declared.
        optional_keywords: bool,
        /// Whether a keyword rest (`**T`) is declared.
        rest_keywords: bool,
    },
    /// `(?) -> untyped`, which declares no parameter list.
    Untyped,
}

const NO_PARAMETERS: Demand = Demand {
    required: 0,
    optional: 0,
    rest: false,
    post: 0,
    keywords: KeywordDemand::None,
};

const IT: Demand = Demand {
    required: 1,
    optional: 0,
    rest: false,
    post: 0,
    keywords: KeywordDemand::None,
};

/// The demand of a block's or lambda's explicit parameter list.
///
/// A trailing comma (`|a,|`, Prism's `ImplicitRestNode`) is a rest for a proc,
/// which drops what follows `a` and so spreads a lone Array; a lambda has no
/// such reading and takes exactly one value.
///
/// `parameters_node` is a Prism `BlockParametersNode`, or `None` for a block
/// that declares none; `strict` is whether the block is a lambda called
/// directly (`SlotLanding`'s `strict`).
pub fn of_block(parameters_node: Option<&BlockParametersNode<'_>>, strict: bool) -> Demand {
    let Some(params) = parameters_node.and_then(BlockParametersNode::parameters) else {
        return NO_PARAMETERS;
    };

    let rest = params.rest();
    let rest_declared = match rest {
        Some(node) => {
            if node.as_implicit_rest_node().is_some() {
                !strict
            } else {
                true
            }
        }
        None => false,
    };
    Demand {
        required: params.requireds().iter().count(),
        optional: params.optionals().iter().count(),
        rest: rest_declared,
        post: params.posts().iter().count(),
        keywords: keywords_of(&params),
    }
}

/// The demand of a numbered-parameter block. `maximum` is the highest `_N`
/// the body reads (`Prism::NumberedParametersNode#maximum`), not how many it
/// reads: `proc { _2 }` takes two values.
pub fn of_numbered(maximum: usize) -> Demand {
    Demand {
        required: maximum,
        ..NO_PARAMETERS
    }
}

/// The demand of an `it` block: one slot, which never spreads.
pub fn of_it() -> Demand {
    IT
}

/// The demand of an RBS function or block type.
///
/// Returns `None` for an `RBS::Types::UntypedFunction` (`(?)`), which declares
/// no parameter list.
pub fn of_rbs(function: &RbsFunction) -> Option<Demand> {
    let RbsFunction::Typed {
        required_positionals,
        optional_positionals,
        rest_positionals,
        trailing_positionals,
        required_keywords,
        optional_keywords,
        rest_keywords,
    } = function
    else {
        return None;
    };
    let keywords = !required_keywords && !optional_keywords && !rest_keywords;
    Some(Demand {
        required: *required_positionals,
        optional: *optional_positionals,
        rest: *rest_positionals,
        post: *trailing_positionals,
        keywords: if keywords {
            KeywordDemand::None
        } else {
            KeywordDemand::Declared
        },
    })
}

fn keywords_of(params: &rigor_parse::ruby_prism::ParametersNode<'_>) -> KeywordDemand {
    let keyword_rest = params.keyword_rest();
    if keyword_rest
        .as_ref()
        .is_some_and(|node| node.as_no_keywords_parameter_node().is_some())
    {
        return KeywordDemand::Forbidden;
    }

    if params.keywords().iter().count() == 0 && keyword_rest.is_none() {
        KeywordDemand::None
    } else {
        KeywordDemand::Declared
    }
}
