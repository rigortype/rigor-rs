//! Diagnostic rules + the structured `Diagnostic` type (ADR-0014: rule id,
//! severity, primary/secondary annotations, subdiagnostics). All rules run in a
//! single converged AST walk (ADR-0005), not one pass per rule. The tracer
//! bullet's first rule is `call.undefined-method`.
//!
//! ## Module map
//!
//! One module per rule family, plus the shared infrastructure; `lib.rs` holds
//! only declarations and re-exports. A new rule usually touches its family's
//! module, `rule_catalog` (its id and entry), `driver` (its pass) and
//! `IMPLEMENTED_RULES` in `suppression` (without it, a family token such as
//! `# rigor:disable call` and `rigor doctor` skip the rule).
//!
//! | module | holds |
//! |---|---|
//! | `driver` | [`analyze`] and friends: the single walk that runs every pass |
//! | `rule_catalog` | every rule id and [`catalog`] entry |
//! | `diagnostic` | [`Diagnostic`], [`Severity`], [`NO_RULE`], receiver rendering |
//! | `scope` | `ScopedEnv`, span containment, lexical class qualification |
//! | `suppression` | `# rigor:disable` / `disable:` and the rule-token tables |
//! | `suppression_markers` | the `suppression.*` rules |
//! | `call_receiver` | `call.undefined-method`, `call.possible-nil-receiver` |
//! | `call_arguments` | `call.wrong-arity`, `call.argument-type-mismatch` |
//! | `call_raise` | `call.raise-non-exception` |
//! | `call_toplevel` | `call.unresolved-toplevel` |
//! | `flow` | the `flow.*` rules except `flow.shadowed-rescue-clause` |
//! | `shadowed_rescue` | `flow.shadowed-rescue-clause` |
//! | `def` | the `def.*` rules |
//! | `void_value_use` | `static.value-use.void` |
//! | `dead_version_guard` | the dead version-guard arm filter (public) |
//!
//! Unit tests live in the `*tests.rs` modules beside them (`use super::*`), and
//! inline in `shadowed_rescue` and `dead_version_guard`.
#![allow(dead_code)]

pub mod dead_version_guard;

mod call_arguments;
mod call_raise;
mod call_receiver;
mod call_toplevel;
mod def;
mod diagnostic;
mod driver;
mod flow;
mod rule_catalog;
mod scope;
mod shadowed_rescue;
mod suppression;
mod suppression_markers;
pub mod unused_suppression;
mod void_value_use;

pub use dead_version_guard::{
    filter_dead_version_guard_arms, filter_dead_version_guard_arms_with, RubyRuntime,
};
pub use diagnostic::{Diagnostic, Severity, NO_RULE};
pub use driver::{analyze, analyze_with_source, analyze_with_source_and_folder};
pub use rule_catalog::{
    catalog, emission_stage, RuleEntry, CALL_ARGUMENT_TYPE_MISMATCH, CALL_POSSIBLE_NIL_RECEIVER,
    CALL_RAISE_NON_EXCEPTION, CALL_UNDEFINED_METHOD, CALL_UNRESOLVED_TOPLEVEL, CALL_WRONG_ARITY,
    DEF_IVAR_WRITE_MISMATCH, DEF_OVERRIDE_VISIBILITY_REDUCED, FLOW_ALWAYS_RAISES,
    FLOW_ALWAYS_TRUTHY_CONDITION, FLOW_DEAD_ASSIGNMENT, FLOW_DUPLICATE_HASH_KEY,
    FLOW_RETURN_IN_ENSURE, FLOW_SHADOWED_RESCUE_CLAUSE, FLOW_UNREACHABLE_BRANCH,
    STATIC_VALUE_USE_VOID, SUPPRESSION_EMPTY, SUPPRESSION_UNKNOWN_MARKER, SUPPRESSION_UNKNOWN_RULE,
    SUPPRESSION_UNUSED,
};
pub use shadowed_rescue::shadowed_rescue_diagnostics;
pub use suppression::{
    all_canonical_rules, config_disables_plugin_row, config_disables_pre_eval, filter_suppressed,
    implemented_rules, is_effective_disable_token, is_inert_builtin_token, is_non_check_engine_token,
    known_suppression_token, legacy_alias as legacy_rule_alias, legacy_aliases,
    resolve_rule_token, rule_families, SuppressSet,
};
pub use suppression_markers::suppression_marker_diagnostics;
pub use unused_suppression::{
    unused_suppression_diagnostics, unused_suppression_diagnostics_for_file,
};
pub use void_value_use::void_value_use_diagnostics;

// Crate-internal names the sibling modules reach as `crate::NAME` (the rule
// passes the driver calls, the shared helpers), and the test modules through
// `use super::*`.
pub(crate) use call_arguments::*;
pub(crate) use call_raise::*;
pub(crate) use call_receiver::*;
pub(crate) use call_toplevel::*;
pub(crate) use def::*;
pub(crate) use diagnostic::*;
pub(crate) use flow::*;
pub(crate) use scope::*;
pub(crate) use suppression::*;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod void_value_use_tests;

#[cfg(test)]
mod rbs_tuple_witness_tests;

#[cfg(test)]
mod overload_type_args_1361_tests;

#[cfg(test)]
mod method_type_var_shadowing_1517_tests;

#[cfg(test)]
mod explicit_self_1394_tests;
#[cfg(test)]
mod explicit_self_1403_tests;
#[cfg(test)]
mod mixin_marks_1478_tests;
#[cfg(test)]
mod meta_new_self_1404_tests;

#[cfg(test)]
mod self_object_cond_1405_tests;

#[cfg(test)]
mod inline_rbs_1465_tests;

#[cfg(test)]
mod interface_argument_1522_tests;
