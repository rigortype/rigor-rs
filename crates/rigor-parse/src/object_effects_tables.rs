//! GENERATED — do not hand-edit. `python3 harness/vendor_effects.py`
//!
//! Selector tables resolved from the reference's `Rigor::Effects::ObjectEffects`
//! at tag `v0.5.1` (forward-staged while the pin is `v0.4.9`), over the
//! vendored `crates/rigor-effects/vendor/effects/object_effects.yml` and
//! `projections.yml`. Every absent projection is present here, unconsumed, so a
//! later slice wires a table rather than re-spelling selectors.

/// sha256 of `vendor/effects/object_effects.yml` (v0.5.1 staged snapshot).
pub const OBJECT_EFFECTS_SHA256: &str = "c961a00a325aae4800658d3742c18323d376ac3265fa428db1574e3968b34014";

/// sha256 of `vendor/effects/projections.yml`.
pub const PROJECTIONS_SHA256: &str = "d728b88772f5d9fb86c44b26e0a013250b432ed84fc9225e165c679586dc129a";

/// Every projection name, in the table's definition order.
pub const PROJECTION_NAMES: &[&str] = &[
    "array_mutators",
    "hash_shape_mutators",
    "hash_lookup_mutators",
    "hash_mutators",
    "set_mutators",
    "string_mutators",
    "string_empty_preserving",
    "string_translators",
    "empty_preserving",
    "value_rewriting_mutators",
    "value_preserving",
    "nil_removers",
    "argument_removers",
    "synthesised_removers",
    "nil_rejectors",
    "nil_literal_deleters",
    "falsey_keepers",
    "truthy_keepers",
    "array_content_adders",
    "hash_content_adders",
    "set_content_adders",
    "rewrite_replaced",
    "rewrite_joined",
    "typed_carriers",
    "keepers",
    "object_keepers",
    "construction_readers",
    "construction_block_readers",
    "construction_iterators",
    "self_conversions",
    "key_presence_predicates",
    "read_only_receiver_calls",
    "element_readers",
    "element_reads",
    "guardable_lookups",
    "element_census_readers",
    "memo_reads",
    "memo_value_readers",
    "pure_self_returners",
    "constant_self_returners",
    "receiver_results",
    "argument_results",
    "identity_results",
    "census_receiver_results",
    "self_yielders",
    "immediate_block_calls",
    "block_returners",
    "memo_first",
    "memo_returners",
    "slicers",
    "argument_copiers",
    "fresh_string_calls",
    "literal_copies",
    "copies",
    "copying_selectors",
    "fresh_duplicators",
    "fresh_copiers",
    "fresh_operators",
    "census_copiers",
    "fresh_results",
    "element_exposing_calls",
    "object_non_escaping",
    "enumerable_non_escaping",
    "lazy_non_escaping",
    "array_non_escaping",
    "hash_non_escaping",
    "range_non_escaping",
    "integer_non_escaping",
    "io_iteration",
    "io_singleton_iteration",
    "deferred_enumerators",
    "escaping",
    "exactly_once_immediate",
    "refine_self_iterators",
    "block_value_discarding",
    "memo_block_value_dropping",
    "opaque_sinks",
    "opaque_arguments",
    "type_preserving_mutators",
    "element_adders",
    "collection_adders",
    "array_iterators",
    "hash_iterators",
    "self_keeping_iterators",
    "receiverless_iterators",
];

/// Every projection's `(name, upstream constant, shape)` in definition order.
pub const PROJECTION_CONSTANTS: &[(&str, &str, &str)] = &[
    ("array_mutators", "Rigor::Inference::MutationWidening::ARRAY_MUTATORS", "set"),
    ("hash_shape_mutators", "Rigor::Inference::MutationWidening::HASH_MUTATORS", "set"),
    ("hash_lookup_mutators", "Rigor::Inference::HashLookupMutation::MUTATORS", "set"),
    ("hash_mutators", "Rigor::Effects::MutationClassifier::HASH_MUTATORS", "set"),
    ("set_mutators", "Rigor::Inference::SetMutation::MUTATORS", "set"),
    ("string_mutators", "Rigor::Inference::StringMutation::MUTATORS", "set"),
    ("string_empty_preserving", "Rigor::Inference::StringMutation::EMPTY_PRESERVING", "set"),
    ("string_translators", "Rigor::Inference::StringMutation::TRANSLATORS", "set"),
    ("empty_preserving", "Rigor::Inference::RefinementMutation::EMPTY_PRESERVING", "by_class_set"),
    ("value_rewriting_mutators", "Rigor::Inference::MutationWidening::VALUE_REWRITING_MUTATORS", "set"),
    ("value_preserving", "Rigor::Inference::UnknownStoreWidening::VALUE_PRESERVING", "set"),
    ("nil_removers", "Rigor::Inference::MutationWidening::NIL_REMOVERS", "set"),
    ("argument_removers", "Rigor::Inference::MutationWidening::ARGUMENT_REMOVERS", "set"),
    ("synthesised_removers", "Rigor::Inference::MutationRejoin::SYNTHESISED_REMOVERS", "set"),
    ("nil_rejectors", "Rigor::Inference::RemoverNarrowing::NIL_REJECTORS", "set"),
    ("nil_literal_deleters", "Rigor::Inference::RemoverNarrowing::NIL_LITERAL_DELETERS", "set"),
    ("falsey_keepers", "Rigor::Inference::RemoverNarrowing::FALSEY_KEEPERS", "set"),
    ("truthy_keepers", "Rigor::Inference::RemoverNarrowing::TRUTHY_KEEPERS", "set"),
    ("array_content_adders", "Rigor::Inference::ContentJoin::ARRAY_CONTENT_ADDERS", "set"),
    ("hash_content_adders", "Rigor::Inference::ContentJoin::HASH_CONTENT_ADDERS", "set"),
    ("set_content_adders", "Rigor::Inference::SetMutation::CONTENT_ADDERS", "set"),
    ("rewrite_replaced", "Rigor::Inference::RewriteMutation::REPLACED", "by_class_indexed"),
    ("rewrite_joined", "Rigor::Inference::RewriteMutation::JOINED", "by_class_indexed"),
    ("typed_carriers", "Rigor::Inference::RewriteMutation::TYPED_CARRIERS", "by_class"),
    ("keepers", "Rigor::Inference::UnmodelledUse::KEEPERS", "by_class_set"),
    ("object_keepers", "Rigor::Inference::UnmodelledUse::OBJECT_KEEPERS", "set"),
    ("construction_readers", "Rigor::Inference::ConstructionEscape::READERS", "by_class_set"),
    ("construction_block_readers", "Rigor::Inference::ConstructionEscape::BLOCK_READERS", "by_class_set"),
    ("construction_iterators", "Rigor::Inference::ConstructionEscape::ITERATORS", "by_class_set"),
    ("self_conversions", "Rigor::Inference::RemoverHolderScan::SELF_CONVERSIONS", "array"),
    ("key_presence_predicates", "Rigor::Inference::KeyPresenceGuard::PREDICATES", "set"),
    ("read_only_receiver_calls", "Rigor::Inference::KeyPresenceGuard::Scan::READ_ONLY_RECEIVER_CALLS", "set"),
    ("element_readers", "Rigor::Inference::ElementReadWidening::ELEMENT_READERS", "set"),
    ("element_reads", "Rigor::Inference::AliasMutationFloor::ELEMENT_READS", "set"),
    ("guardable_lookups", "Rigor::Inference::DefReturnTyper::GUARDABLE_LOOKUPS", "array"),
    ("element_census_readers", "Rigor::Inference::ScopeIndexer::MutatedElementCensus::READERS", "arities"),
    ("memo_reads", "Rigor::Effects::MemoShape::READS", "set"),
    ("memo_value_readers", "Rigor::Inference::StatementEvaluator::MEMO_VALUE_READERS", "set"),
    ("pure_self_returners", "Rigor::Inference::MutationWidening::PURE_SELF_RETURNERS", "array"),
    ("constant_self_returners", "Rigor::Inference::MethodDispatcher::ConstantFolding::CONSTANT_SELF_RETURNERS", "set"),
    ("receiver_results", "Rigor::Inference::CalleeWriteCensus::RECEIVER_RESULTS", "groups"),
    ("argument_results", "Rigor::Inference::CalleeWriteCensus::ARGUMENT_RESULTS", "indexed"),
    ("identity_results", "Rigor::Inference::CalleeWriteCensus::IDENTITY_RESULTS", "set"),
    ("census_receiver_results", "Rigor::Inference::CalleeWriteCensus::CENSUS_RECEIVER_RESULTS", "set"),
    ("self_yielders", "Rigor::Inference::CalleeWriteCensus::SELF_YIELDERS", "set"),
    ("immediate_block_calls", "Rigor::Inference::RemoverHolderScan::IMMEDIATE_BLOCK_CALLS", "set"),
    ("block_returners", "Rigor::Inference::CalleeWriteCensus::BLOCK_RETURNERS", "set"),
    ("memo_first", "Rigor::Inference::CalleeWriteCensus::MEMO_FIRST", "set"),
    ("memo_returners", "Rigor::Inference::CalleeWriteCensus::MEMO_RETURNERS", "set"),
    ("slicers", "Rigor::Inference::CalleeWriteCensus::SLICERS", "set"),
    ("argument_copiers", "Rigor::Inference::CalleeWriteCensus::ARGUMENT_COPIERS", "set"),
    ("fresh_string_calls", "Rigor::Inference::AliasMutationFloor::ForeignLocals::FRESH_STRING_CALLS", "set"),
    ("literal_copies", "Rigor::LanguageServer::InlayHintProvider::Collector::COPYING_CALLS", "set"),
    ("copies", "Rigor::Inference::CensusForeignBlock::COPIES", "set"),
    ("copying_selectors", "Rigor::Effects::LocalOwnership::COPYING_SELECTORS", "set"),
    ("fresh_duplicators", "Rigor::Inference::StatementEvaluator::FRESH_DUPLICATORS", "set"),
    ("fresh_copiers", "Rigor::Inference::StatementEvaluator::FRESH_COPIERS", "set"),
    ("fresh_operators", "Rigor::Inference::StatementEvaluator::FRESH_OPERATORS", "set"),
    ("census_copiers", "Rigor::Inference::StatementEvaluator::CENSUS_COPIERS", "set"),
    ("fresh_results", "Rigor::Inference::StatementEvaluator::FRESH_RESULTS", "set"),
    ("element_exposing_calls", "Rigor::Inference::ReceiverAlias::ELEMENT_EXPOSING_CALLS", "set"),
    ("object_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::OBJECT_NON_ESCAPING", "array"),
    ("enumerable_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::ENUMERABLE_NON_ESCAPING", "array"),
    ("lazy_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::LAZY_NON_ESCAPING", "array"),
    ("array_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::ARRAY_EXTRA", "array"),
    ("hash_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::HASH_EXTRA", "array"),
    ("range_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::RANGE_EXTRA", "array"),
    ("integer_non_escaping", "Rigor::Inference::ClosureEscapeAnalyzer::INTEGER_EXTRA", "array"),
    ("io_iteration", "Rigor::Inference::ClosureEscapeAnalyzer::IO_ITERATION", "array"),
    ("io_singleton_iteration", "Rigor::Inference::ClosureEscapeAnalyzer::IO_SINGLETON_ITERATION", "array"),
    ("deferred_enumerators", "Rigor::Inference::ClosureEscapeAnalyzer::DEFERRED_ENUMERATOR_METHODS", "array"),
    ("escaping", "Rigor::Inference::ClosureEscapeAnalyzer::ESCAPING", "by_class"),
    ("exactly_once_immediate", "Rigor::Inference::BlockCallTiming::EXACTLY_ONCE_IMMEDIATE", "by_class"),
    ("refine_self_iterators", "Rigor::Inference::RefineSelf::CORE_ITERATORS", "set"),
    ("block_value_discarding", "Rigor::Inference::ExpressionTyper::BLOCK_VALUE_DISCARDING", "set"),
    ("memo_block_value_dropping", "Rigor::Inference::StatementEvaluator::MEMO_BLOCK_VALUE_DROPPING", "set"),
    ("opaque_sinks", "Rigor::Inference::StatementEvaluator::OPAQUE_SINKS", "set"),
    ("opaque_arguments", "Rigor::Inference::CalleeWriteCensus::OPAQUE_ARGUMENTS", "set"),
    ("type_preserving_mutators", "Rigor::Inference::MethodDispatcher::SelfSubstitute::TYPE_PRESERVING", "set"),
    ("element_adders", "Rigor::Inference::MethodDispatcher::SelfSubstitute::ELEMENT_ADDERS", "set"),
    ("collection_adders", "Rigor::Inference::MethodDispatcher::SelfSubstitute::COLLECTION_ADDERS", "set"),
    ("array_iterators", "Rigor::Inference::ScopeIndexer::ARRAY_ITERATORS", "array"),
    ("hash_iterators", "Rigor::Inference::ScopeIndexer::HASH_ITERATORS", "array"),
    ("self_keeping_iterators", "Rigor::Inference::ScopeIndexer::MainSelfCalls::SELF_KEEPING_ITERATORS", "array"),
    ("receiverless_iterators", "Rigor::Inference::ScopeIndexer::MainSelfCalls::RECEIVERLESS_ITERATORS", "array"),
];

/// The lowercase selectors the table rows name (instance and singleton, minus
/// capitalised spellings). Read by the source ratchet and the table test.
pub const SELECTOR_VOCABULARY: &[&str] = &[
    "!=",
    "+",
    "+@",
    "-",
    "<<",
    "==",
    "[]",
    "[]=",
    "add",
    "add?",
    "all?",
    "any?",
    "append",
    "append_as_bytes",
    "at",
    "bit_clear",
    "bit_flip",
    "bit_set",
    "bitwise_and!",
    "bitwise_not!",
    "bitwise_or!",
    "bitwise_xor!",
    "bytes",
    "bytesplice",
    "call",
    "capitalize",
    "capitalize!",
    "chars",
    "chomp!",
    "chop!",
    "chunk",
    "chunk_while",
    "clamp",
    "class",
    "class_exec",
    "clear",
    "clone",
    "codepoints",
    "collect",
    "collect!",
    "collect_concat",
    "combination",
    "compact",
    "compact!",
    "compare_by_identity",
    "concat",
    "count",
    "deconstruct",
    "deconstruct_keys",
    "default=",
    "default_proc=",
    "define_method",
    "define_singleton_method",
    "delete",
    "delete!",
    "delete?",
    "delete_at",
    "delete_if",
    "delete_prefix!",
    "delete_suffix!",
    "detect",
    "dig",
    "downcase!",
    "downto",
    "drop",
    "drop_while",
    "dup",
    "each",
    "each_byte",
    "each_char",
    "each_codepoint",
    "each_cons",
    "each_entry",
    "each_grapheme_cluster",
    "each_index",
    "each_key",
    "each_line",
    "each_pair",
    "each_slice",
    "each_value",
    "each_with_index",
    "each_with_object",
    "eager",
    "empty?",
    "encode!",
    "enum_for",
    "eql?",
    "equal?",
    "except",
    "extend",
    "fetch",
    "fetch_values",
    "fill",
    "filter",
    "filter!",
    "filter_map",
    "find",
    "find_all",
    "find_index",
    "first",
    "flat_map",
    "flatten",
    "flatten!",
    "force",
    "force_encoding",
    "foreach",
    "fork",
    "freeze",
    "frozen?",
    "grapheme_clusters",
    "grep",
    "grep_v",
    "group_by",
    "gsub!",
    "has_key?",
    "has_value?",
    "hash",
    "include?",
    "index",
    "inject",
    "insert",
    "inspect",
    "instance_exec",
    "instance_of?",
    "instance_variable_set",
    "is_a?",
    "itself",
    "join",
    "keep_if",
    "key",
    "key?",
    "keys",
    "kind_of?",
    "last",
    "lazy",
    "length",
    "lines",
    "loop",
    "lstrip!",
    "map",
    "map!",
    "max",
    "max_by",
    "member?",
    "merge",
    "merge!",
    "min",
    "min_by",
    "minmax_by",
    "module_exec",
    "new",
    "next!",
    "nil?",
    "none?",
    "one?",
    "partition",
    "permutation",
    "pop",
    "prepend",
    "product",
    "push",
    "reduce",
    "rehash",
    "reject",
    "reject!",
    "remove_instance_variable",
    "repeated_combination",
    "repeated_permutation",
    "replace",
    "reset",
    "respond_to?",
    "reverse",
    "reverse!",
    "reverse_each",
    "rfind",
    "rindex",
    "rotate!",
    "rstrip!",
    "scan",
    "scrub!",
    "select",
    "select!",
    "setbyte",
    "shift",
    "shuffle!",
    "size",
    "slice",
    "slice!",
    "slice_after",
    "slice_before",
    "slice_when",
    "sort",
    "sort!",
    "sort_by",
    "sort_by!",
    "split",
    "squeeze!",
    "start",
    "step",
    "store",
    "strip!",
    "sub!",
    "subtract",
    "succ!",
    "sum",
    "swapcase!",
    "take",
    "take_while",
    "tally",
    "tap",
    "then",
    "times",
    "to_a",
    "to_ary",
    "to_enum",
    "to_h",
    "to_hash",
    "to_s",
    "to_set",
    "to_str",
    "to_sym",
    "tr!",
    "tr_s!",
    "transform_keys",
    "transform_keys!",
    "transform_values",
    "transform_values!",
    "try_convert",
    "unicode_normalize",
    "unicode_normalize!",
    "uniq",
    "uniq!",
    "unshift",
    "upcase!",
    "update",
    "upto",
    "value?",
    "values",
    "values_at",
    "with_index",
    "yield_self",
    "zip",
];

/// `array_mutators` — `Rigor::Inference::MutationWidening::ARRAY_MUTATORS` (set).
pub const ARRAY_MUTATORS: &[&str] = &[
    "<<",
    "[]=",
    "append",
    "clear",
    "collect!",
    "compact!",
    "concat",
    "delete",
    "delete_at",
    "delete_if",
    "fill",
    "filter!",
    "flatten!",
    "insert",
    "keep_if",
    "map!",
    "pop",
    "prepend",
    "push",
    "reject!",
    "replace",
    "reverse!",
    "rotate!",
    "select!",
    "shift",
    "shuffle!",
    "slice!",
    "sort!",
    "sort_by!",
    "uniq!",
    "unshift",
];

/// `hash_shape_mutators` — `Rigor::Inference::MutationWidening::HASH_MUTATORS` (set).
pub const HASH_SHAPE_MUTATORS: &[&str] = &[
    "[]=",
    "clear",
    "compact!",
    "delete",
    "delete_if",
    "filter!",
    "keep_if",
    "merge!",
    "reject!",
    "replace",
    "select!",
    "shift",
    "store",
    "transform_keys!",
    "transform_values!",
    "update",
];

/// `hash_lookup_mutators` — `Rigor::Inference::HashLookupMutation::MUTATORS` (set).
pub const HASH_LOOKUP_MUTATORS: &[&str] = &[
    "compare_by_identity",
    "default=",
    "default_proc=",
];

/// `hash_mutators` — `Rigor::Effects::MutationClassifier::HASH_MUTATORS` (set).
pub const HASH_MUTATORS: &[&str] = &[
    "[]=",
    "clear",
    "compact!",
    "compare_by_identity",
    "default=",
    "default_proc=",
    "delete",
    "delete_if",
    "filter!",
    "keep_if",
    "merge!",
    "rehash",
    "reject!",
    "replace",
    "select!",
    "shift",
    "store",
    "transform_keys!",
    "transform_values!",
    "update",
];

/// `set_mutators` — `Rigor::Inference::SetMutation::MUTATORS` (set).
pub const SET_MUTATORS: &[&str] = &[
    "<<",
    "add",
    "add?",
    "clear",
    "collect!",
    "compare_by_identity",
    "delete",
    "delete?",
    "delete_if",
    "filter!",
    "flatten!",
    "keep_if",
    "map!",
    "merge",
    "reject!",
    "replace",
    "reset",
    "select!",
    "subtract",
];

/// `string_mutators` — `Rigor::Inference::StringMutation::MUTATORS` (set).
pub const STRING_MUTATORS: &[&str] = &[
    "<<",
    "[]=",
    "append_as_bytes",
    "bit_clear",
    "bit_flip",
    "bit_set",
    "bitwise_and!",
    "bitwise_not!",
    "bitwise_or!",
    "bitwise_xor!",
    "bytesplice",
    "capitalize!",
    "chomp!",
    "chop!",
    "clear",
    "concat",
    "delete!",
    "delete_prefix!",
    "delete_suffix!",
    "downcase!",
    "encode!",
    "force_encoding",
    "gsub!",
    "insert",
    "lstrip!",
    "next!",
    "prepend",
    "replace",
    "reverse!",
    "rstrip!",
    "scrub!",
    "setbyte",
    "slice!",
    "squeeze!",
    "strip!",
    "sub!",
    "succ!",
    "swapcase!",
    "tr!",
    "tr_s!",
    "unicode_normalize!",
    "upcase!",
];

/// `string_empty_preserving` — `Rigor::Inference::StringMutation::EMPTY_PRESERVING` (set).
pub const STRING_EMPTY_PRESERVING: &[&str] = &[
    "<<",
    "append_as_bytes",
    "bit_clear",
    "bit_flip",
    "bit_set",
    "bitwise_and!",
    "bitwise_not!",
    "bitwise_or!",
    "bitwise_xor!",
    "capitalize!",
    "concat",
    "downcase!",
    "force_encoding",
    "insert",
    "next!",
    "prepend",
    "reverse!",
    "setbyte",
    "squeeze!",
    "succ!",
    "swapcase!",
    "unicode_normalize!",
    "upcase!",
];

/// `string_translators` — `Rigor::Inference::StringMutation::TRANSLATORS` (set).
pub const STRING_TRANSLATORS: &[&str] = &[
    "tr!",
    "tr_s!",
];

/// `empty_preserving` — `Rigor::Inference::RefinementMutation::EMPTY_PRESERVING` (by_class_set).
pub const EMPTY_PRESERVING: &[(&str, &[&str])] = &[
    ("Array", &[
        "<<",
        "append",
        "collect!",
        "concat",
        "insert",
        "map!",
        "prepend",
        "push",
        "reverse!",
        "rotate!",
        "shuffle!",
        "sort!",
        "sort_by!",
        "unshift",
    ]),
    ("Hash", &[
        "[]=",
        "merge!",
        "store",
        "transform_keys!",
        "transform_values!",
        "update",
    ]),
];

/// `value_rewriting_mutators` — `Rigor::Inference::MutationWidening::VALUE_REWRITING_MUTATORS` (set).
pub const VALUE_REWRITING_MUTATORS: &[&str] = &[
    "[]=",
    "collect!",
    "fill",
    "flatten!",
    "map!",
    "merge!",
    "replace",
    "store",
    "transform_values!",
    "update",
];

/// `value_preserving` — `Rigor::Inference::UnknownStoreWidening::VALUE_PRESERVING` (set).
pub const VALUE_PRESERVING: &[&str] = &[
    "clear",
    "compact!",
    "delete",
    "delete_at",
    "delete_if",
    "filter!",
    "keep_if",
    "pop",
    "reject!",
    "reverse!",
    "rotate!",
    "select!",
    "shift",
    "shuffle!",
    "slice!",
    "sort!",
    "sort_by!",
    "uniq!",
];

/// `nil_removers` — `Rigor::Inference::MutationWidening::NIL_REMOVERS` (set).
pub const NIL_REMOVERS: &[&str] = &[
    "clear",
    "compact!",
    "delete_at",
    "delete_if",
    "filter!",
    "keep_if",
    "pop",
    "reject!",
    "select!",
    "shift",
    "slice!",
    "subtract",
];

/// `argument_removers` — `Rigor::Inference::MutationWidening::ARGUMENT_REMOVERS` (set).
pub const ARGUMENT_REMOVERS: &[&str] = &[
    "delete",
    "delete?",
];

/// `synthesised_removers` — `Rigor::Inference::MutationRejoin::SYNTHESISED_REMOVERS` (set).
pub const SYNTHESISED_REMOVERS: &[&str] = &[
    "clear",
    "compact!",
    "delete",
    "delete?",
    "delete_at",
    "delete_if",
    "filter!",
    "keep_if",
    "pop",
    "reject!",
    "select!",
    "shift",
    "slice!",
    "subtract",
];

/// `nil_rejectors` — `Rigor::Inference::RemoverNarrowing::NIL_REJECTORS` (set).
pub const NIL_REJECTORS: &[&str] = &[
    "compact!",
];

/// `nil_literal_deleters` — `Rigor::Inference::RemoverNarrowing::NIL_LITERAL_DELETERS` (set).
pub const NIL_LITERAL_DELETERS: &[&str] = &[
    "delete",
    "delete?",
];

/// `falsey_keepers` — `Rigor::Inference::RemoverNarrowing::FALSEY_KEEPERS` (set).
pub const FALSEY_KEEPERS: &[&str] = &[
    "delete_if",
    "reject!",
];

/// `truthy_keepers` — `Rigor::Inference::RemoverNarrowing::TRUTHY_KEEPERS` (set).
pub const TRUTHY_KEEPERS: &[&str] = &[
    "filter!",
    "keep_if",
    "select!",
];

/// `array_content_adders` — `Rigor::Inference::ContentJoin::ARRAY_CONTENT_ADDERS` (set).
pub const ARRAY_CONTENT_ADDERS: &[&str] = &[
    "<<",
    "[]=",
    "append",
    "concat",
    "fill",
    "insert",
    "prepend",
    "push",
    "replace",
    "unshift",
];

/// `hash_content_adders` — `Rigor::Inference::ContentJoin::HASH_CONTENT_ADDERS` (set).
pub const HASH_CONTENT_ADDERS: &[&str] = &[
    "[]=",
    "store",
];

/// `set_content_adders` — `Rigor::Inference::SetMutation::CONTENT_ADDERS` (set).
pub const SET_CONTENT_ADDERS: &[&str] = &[
    "<<",
    "add",
    "add?",
    "merge",
    "replace",
];

/// `rewrite_replaced` — `Rigor::Inference::RewriteMutation::REPLACED` (by_class_indexed).
#[allow(clippy::type_complexity)]
pub const REWRITE_REPLACED: &[(&str, &[(&str, &[usize])])] = &[
    ("Array", &[
        ("collect!", &[0]),
        ("flatten!", &[0]),
        ("map!", &[0]),
        ("replace", &[0]),
    ]),
    ("Hash", &[
        ("replace", &[0, 1]),
        ("transform_keys!", &[0]),
        ("transform_values!", &[1]),
    ]),
    ("Set", &[
        ("collect!", &[0]),
        ("flatten!", &[0]),
        ("map!", &[0]),
        ("replace", &[0]),
    ]),
];

/// `rewrite_joined` — `Rigor::Inference::RewriteMutation::JOINED` (by_class_indexed).
#[allow(clippy::type_complexity)]
pub const REWRITE_JOINED: &[(&str, &[(&str, &[usize])])] = &[
    ("Array", &[
        ("fill", &[0]),
    ]),
    ("Hash", &[
        ("merge!", &[0, 1]),
        ("update", &[0, 1]),
    ]),
];

/// `typed_carriers` — `Rigor::Inference::RewriteMutation::TYPED_CARRIERS` (by_class).
pub const TYPED_CARRIERS: &[(&str, &[&str])] = &[
    ("Array", &[
        "map!",
        "collect!",
        "flatten!",
    ]),
    ("Set", &[
        "map!",
        "collect!",
    ]),
];

/// `keepers` — `Rigor::Inference::UnmodelledUse::KEEPERS` (by_class_set).
pub const KEEPERS: &[(&str, &[&str])] = &[
    ("Array", &[
        "<<",
        "[]=",
        "append",
        "fill",
        "insert",
        "prepend",
        "push",
        "unshift",
    ]),
    ("Hash", &[
        "[]=",
        "default=",
        "default_proc=",
        "store",
    ]),
    ("Set", &[
        "<<",
        "add",
        "add?",
    ]),
];

/// `object_keepers` — `Rigor::Inference::UnmodelledUse::OBJECT_KEEPERS` (set).
pub const OBJECT_KEEPERS: &[&str] = &[
    "enum_for",
    "instance_variable_set",
    "to_enum",
];

/// `construction_readers` — `Rigor::Inference::ConstructionEscape::READERS` (by_class_set).
pub const CONSTRUCTION_READERS: &[(&str, &[&str])] = &[
    ("Array", &[
        "==",
        "[]",
        "all?",
        "any?",
        "compact",
        "count",
        "dig",
        "drop",
        "dup",
        "empty?",
        "fetch",
        "first",
        "flatten",
        "include?",
        "join",
        "last",
        "length",
        "max",
        "min",
        "none?",
        "reverse",
        "size",
        "sort",
        "sum",
        "take",
        "to_h",
        "to_set",
        "uniq",
    ]),
    ("Hash", &[
        "==",
        "[]",
        "any?",
        "count",
        "dig",
        "dup",
        "empty?",
        "fetch",
        "has_key?",
        "has_value?",
        "include?",
        "key?",
        "keys",
        "length",
        "member?",
        "size",
        "to_a",
        "value?",
        "values",
    ]),
    ("Set", &[
        "==",
        "any?",
        "count",
        "dup",
        "empty?",
        "first",
        "include?",
        "length",
        "member?",
        "size",
        "to_a",
    ]),
];

/// `construction_block_readers` — `Rigor::Inference::ConstructionEscape::BLOCK_READERS` (by_class_set).
pub const CONSTRUCTION_BLOCK_READERS: &[(&str, &[&str])] = &[
    ("Array", &[
        "filter",
        "find_index",
        "index",
        "map",
        "reject",
        "select",
        "sort_by",
    ]),
    ("Hash", &[
        "filter",
        "map",
        "reject",
        "select",
    ]),
    ("Set", &[
        "filter",
        "map",
        "reject",
        "select",
    ]),
];

/// `construction_iterators` — `Rigor::Inference::ConstructionEscape::ITERATORS` (by_class_set).
pub const CONSTRUCTION_ITERATORS: &[(&str, &[&str])] = &[
    ("Array", &[
        "each",
        "each_index",
        "each_with_index",
        "reverse_each",
    ]),
    ("Hash", &[
        "each",
        "each_key",
        "each_pair",
        "each_value",
        "each_with_index",
    ]),
    ("Set", &[
        "each",
    ]),
];

/// `self_conversions` — `Rigor::Inference::RemoverHolderScan::SELF_CONVERSIONS` (array).
pub const SELF_CONVERSIONS: &[&str] = &[
    "to_a",
    "to_h",
    "to_set",
];

/// `key_presence_predicates` — `Rigor::Inference::KeyPresenceGuard::PREDICATES` (set).
pub const KEY_PRESENCE_PREDICATES: &[&str] = &[
    "has_key?",
    "include?",
    "key?",
    "member?",
];

/// `read_only_receiver_calls` — `Rigor::Inference::KeyPresenceGuard::Scan::READ_ONLY_RECEIVER_CALLS` (set).
pub const READ_ONLY_RECEIVER_CALLS: &[&str] = &[
    "!=",
    "==",
    "[]",
    "any?",
    "clone",
    "count",
    "dig",
    "dup",
    "empty?",
    "eql?",
    "equal?",
    "fetch",
    "fetch_values",
    "frozen?",
    "has_key?",
    "hash",
    "include?",
    "inspect",
    "instance_of?",
    "is_a?",
    "key?",
    "keys",
    "kind_of?",
    "length",
    "member?",
    "nil?",
    "none?",
    "respond_to?",
    "size",
    "to_a",
    "to_s",
    "values",
    "values_at",
];

/// `element_readers` — `Rigor::Inference::ElementReadWidening::ELEMENT_READERS` (set).
pub const ELEMENT_READERS: &[&str] = &[
    "[]",
    "dig",
    "first",
    "last",
];

/// `element_reads` — `Rigor::Inference::AliasMutationFloor::ELEMENT_READS` (set).
pub const ELEMENT_READS: &[&str] = &[
    "[]",
    "dig",
    "fetch",
    "first",
    "last",
];

/// `guardable_lookups` — `Rigor::Inference::DefReturnTyper::GUARDABLE_LOOKUPS` (array).
pub const GUARDABLE_LOOKUPS: &[&str] = &[
    "[]",
    "first",
    "last",
    "dig",
];

/// `element_census_readers` — `Rigor::Inference::ScopeIndexer::MutatedElementCensus::READERS` (arities).
pub const ELEMENT_CENSUS_READERS: &[(&str, (u32, Option<u32>))] = &[
    ("[]", (1, Some(1))),
    ("at", (1, Some(1))),
    ("dig", (1, None)),
    ("fetch", (1, Some(2))),
    ("first", (0, Some(0))),
    ("last", (0, Some(0))),
];

/// `memo_reads` — `Rigor::Effects::MemoShape::READS` (set).
pub const MEMO_READS: &[&str] = &[
    "clone",
    "dup",
    "freeze",
    "frozen?",
    "hash",
    "inspect",
    "itself",
    "to_s",
    "to_str",
    "to_sym",
];

/// `memo_value_readers` — `Rigor::Inference::StatementEvaluator::MEMO_VALUE_READERS` (set).
pub const MEMO_VALUE_READERS: &[&str] = &[
    "!=",
    "==",
    "[]",
    "[]=",
    "any?",
    "class",
    "clone",
    "count",
    "delete",
    "dig",
    "dup",
    "empty?",
    "eql?",
    "equal?",
    "fetch",
    "fetch_values",
    "first",
    "frozen?",
    "has_key?",
    "has_value?",
    "hash",
    "include?",
    "inspect",
    "instance_of?",
    "is_a?",
    "join",
    "key",
    "key?",
    "keys",
    "kind_of?",
    "last",
    "length",
    "max",
    "member?",
    "min",
    "nil?",
    "none?",
    "pop",
    "respond_to?",
    "shift",
    "size",
    "store",
    "sum",
    "to_s",
    "value?",
    "values",
    "values_at",
];

/// `pure_self_returners` — `Rigor::Inference::MutationWidening::PURE_SELF_RETURNERS` (array).
pub const PURE_SELF_RETURNERS: &[&str] = &[
    "freeze",
    "dup",
    "clone",
    "itself",
];

/// `constant_self_returners` — `Rigor::Inference::MethodDispatcher::ConstantFolding::CONSTANT_SELF_RETURNERS` (set).
pub const CONSTANT_SELF_RETURNERS: &[&str] = &[
    "clone",
    "dup",
    "freeze",
    "itself",
];

/// `receiver_results` — `Rigor::Inference::CalleeWriteCensus::RECEIVER_RESULTS` (groups).
pub const RECEIVER_RESULTS: &[(&str, &[&str])] = &[
    ("always", &[
        "+@",
        "capitalize",
        "clamp",
        "deconstruct",
        "deconstruct_keys",
        "extend",
        "freeze",
        "itself",
        "tap",
        "to_a",
        "to_ary",
        "to_h",
        "to_hash",
        "to_s",
        "to_set",
        "to_str",
        "unicode_normalize",
    ]),
    ("with_block", &[
        "bytes",
        "chars",
        "codepoints",
        "combination",
        "each",
        "each_byte",
        "each_char",
        "each_codepoint",
        "each_cons",
        "each_entry",
        "each_grapheme_cluster",
        "each_index",
        "each_key",
        "each_line",
        "each_pair",
        "each_slice",
        "each_value",
        "each_with_index",
        "grapheme_clusters",
        "lines",
        "permutation",
        "product",
        "repeated_combination",
        "repeated_permutation",
        "reverse_each",
        "scan",
        "split",
        "upto",
    ]),
];

/// `argument_results` — `Rigor::Inference::CalleeWriteCensus::ARGUMENT_RESULTS` (indexed).
pub const ARGUMENT_RESULTS: &[(&str, &[usize])] = &[
    ("Array", &[0]),
    ("Hash", &[0]),
    ("String", &[0]),
    ("clamp", &[0, 1]),
    ("each_with_object", &[0]),
    ("fetch", &[1]),
    ("inject", &[0]),
    ("reduce", &[0]),
    ("sum", &[0]),
    ("tally", &[0]),
    ("try_convert", &[0]),
];

/// `identity_results` — `Rigor::Inference::CalleeWriteCensus::IDENTITY_RESULTS` (set).
pub const IDENTITY_RESULTS: &[&str] = &[
    "freeze",
    "itself",
    "tap",
];

/// `census_receiver_results` — `Rigor::Inference::CalleeWriteCensus::CENSUS_RECEIVER_RESULTS` (set).
pub const CENSUS_RECEIVER_RESULTS: &[&str] = &[
    "freeze",
    "itself",
    "tap",
    "to_a",
    "to_h",
    "to_s",
];

/// `self_yielders` — `Rigor::Inference::CalleeWriteCensus::SELF_YIELDERS` (set).
pub const SELF_YIELDERS: &[&str] = &[
    "tap",
    "then",
    "yield_self",
];

/// `immediate_block_calls` — `Rigor::Inference::RemoverHolderScan::IMMEDIATE_BLOCK_CALLS` (set).
pub const IMMEDIATE_BLOCK_CALLS: &[&str] = &[
    "tap",
    "then",
    "yield_self",
];

/// `block_returners` — `Rigor::Inference::CalleeWriteCensus::BLOCK_RETURNERS` (set).
pub const BLOCK_RETURNERS: &[&str] = &[
    "then",
    "yield_self",
];

/// `memo_first` — `Rigor::Inference::CalleeWriteCensus::MEMO_FIRST` (set).
pub const MEMO_FIRST: &[&str] = &[
    "inject",
    "reduce",
];

/// `memo_returners` — `Rigor::Inference::CalleeWriteCensus::MEMO_RETURNERS` (set).
pub const MEMO_RETURNERS: &[&str] = &[
    "each_with_object",
    "inject",
    "reduce",
];

/// `slicers` — `Rigor::Inference::CalleeWriteCensus::SLICERS` (set).
pub const SLICERS: &[&str] = &[
    "each_cons",
    "each_slice",
];

/// `argument_copiers` — `Rigor::Inference::CalleeWriteCensus::ARGUMENT_COPIERS` (set).
pub const ARGUMENT_COPIERS: &[&str] = &[
    "first",
    "last",
    "max",
    "min",
];

/// `fresh_string_calls` — `Rigor::Inference::AliasMutationFloor::ForeignLocals::FRESH_STRING_CALLS` (set).
pub const FRESH_STRING_CALLS: &[&str] = &[
    "+@",
    "clone",
    "dup",
];

/// `literal_copies` — `Rigor::LanguageServer::InlayHintProvider::Collector::COPYING_CALLS` (set).
pub const LITERAL_COPIES: &[&str] = &[
    "+@",
    "-@",
    "dup",
];

/// `copies` — `Rigor::Inference::CensusForeignBlock::COPIES` (set).
pub const COPIES: &[&str] = &[
    "clone",
    "dup",
    "itself",
];

/// `copying_selectors` — `Rigor::Effects::LocalOwnership::COPYING_SELECTORS` (set).
pub const COPYING_SELECTORS: &[&str] = &[
    "clone",
    "dup",
];

/// `fresh_duplicators` — `Rigor::Inference::StatementEvaluator::FRESH_DUPLICATORS` (set).
pub const FRESH_DUPLICATORS: &[&str] = &[
    "clone",
    "dup",
];

/// `fresh_copiers` — `Rigor::Inference::StatementEvaluator::FRESH_COPIERS` (set).
pub const FRESH_COPIERS: &[&str] = &[
    "+",
    "-",
    "collect",
    "map",
    "merge",
    "reject",
    "select",
];

/// `fresh_operators` — `Rigor::Inference::StatementEvaluator::FRESH_OPERATORS` (set).
pub const FRESH_OPERATORS: &[&str] = &[
    "+",
    "-",
];

/// `census_copiers` — `Rigor::Inference::StatementEvaluator::CENSUS_COPIERS` (set).
pub const CENSUS_COPIERS: &[&str] = &[
    "collect_concat",
    "compact",
    "drop",
    "except",
    "filter",
    "filter_map",
    "flat_map",
    "flatten",
    "group_by",
    "inspect",
    "keys",
    "partition",
    "reverse",
    "slice",
    "sort",
    "sort_by",
    "take",
    "transform_keys",
    "transform_values",
    "uniq",
    "values",
    "zip",
];

/// `fresh_results` — `Rigor::Inference::StatementEvaluator::FRESH_RESULTS` (set).
pub const FRESH_RESULTS: &[&str] = &[
    "+",
    "-",
    "clone",
    "collect",
    "dup",
    "join",
    "map",
    "merge",
    "reject",
    "select",
];

/// `element_exposing_calls` — `Rigor::Inference::ReceiverAlias::ELEMENT_EXPOSING_CALLS` (set).
pub const ELEMENT_EXPOSING_CALLS: &[&str] = &[
    "clone",
    "dup",
    "each",
    "each_with_index",
    "map",
    "values",
    "with_index",
];

/// `object_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::OBJECT_NON_ESCAPING` (array).
pub const OBJECT_NON_ESCAPING: &[&str] = &[
    "tap",
    "then",
    "yield_self",
];

/// `enumerable_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::ENUMERABLE_NON_ESCAPING` (array).
pub const ENUMERABLE_NON_ESCAPING: &[&str] = &[
    "each",
    "reverse_each",
    "map",
    "collect",
    "flat_map",
    "collect_concat",
    "select",
    "filter",
    "reject",
    "filter_map",
    "find",
    "detect",
    "find_index",
    "find_all",
    "any?",
    "all?",
    "none?",
    "one?",
    "count",
    "sum",
    "inject",
    "reduce",
    "each_with_index",
    "each_with_object",
    "min_by",
    "max_by",
    "sort_by",
    "minmax_by",
    "partition",
    "group_by",
    "take_while",
    "drop_while",
    "zip",
];

/// `lazy_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::LAZY_NON_ESCAPING` (array).
pub const LAZY_NON_ESCAPING: &[&str] = &[
    "each",
    "reverse_each",
    "find",
    "detect",
    "find_index",
    "any?",
    "all?",
    "none?",
    "one?",
    "count",
    "sum",
    "inject",
    "reduce",
    "each_with_index",
    "each_with_object",
    "min_by",
    "max_by",
    "sort_by",
    "minmax_by",
    "partition",
    "group_by",
    "zip",
];

/// `array_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::ARRAY_EXTRA` (array).
pub const ARRAY_NON_ESCAPING: &[&str] = &[
    "each_index",
    "rfind",
    "index",
    "rindex",
];

/// `hash_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::HASH_EXTRA` (array).
pub const HASH_NON_ESCAPING: &[&str] = &[
    "each_pair",
    "each_key",
    "each_value",
    "transform_keys",
    "transform_values",
    "delete_if",
    "keep_if",
    "any?",
    "all?",
    "none?",
    "one?",
];

/// `range_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::RANGE_EXTRA` (array).
pub const RANGE_NON_ESCAPING: &[&str] = &[
    "step",
];

/// `integer_non_escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::INTEGER_EXTRA` (array).
pub const INTEGER_NON_ESCAPING: &[&str] = &[
    "times",
    "upto",
    "downto",
];

/// `io_iteration` — `Rigor::Inference::ClosureEscapeAnalyzer::IO_ITERATION` (array).
pub const IO_ITERATION: &[&str] = &[
    "each_line",
    "each",
    "each_byte",
    "each_char",
    "each_codepoint",
];

/// `io_singleton_iteration` — `Rigor::Inference::ClosureEscapeAnalyzer::IO_SINGLETON_ITERATION` (array).
pub const IO_SINGLETON_ITERATION: &[&str] = &[
    "foreach",
];

/// `deferred_enumerators` — `Rigor::Inference::ClosureEscapeAnalyzer::DEFERRED_ENUMERATOR_METHODS` (array).
pub const DEFERRED_ENUMERATORS: &[&str] = &[
    "chunk",
    "chunk_while",
    "slice_when",
    "slice_before",
    "slice_after",
];

/// `escaping` — `Rigor::Inference::ClosureEscapeAnalyzer::ESCAPING` (by_class).
pub const ESCAPING: &[(&str, &[&str])] = &[
    ("Class", &[
        "define_method",
    ]),
    ("Fiber", &[
        "new",
    ]),
    ("Module", &[
        "define_method",
    ]),
    ("Proc", &[
        "new",
    ]),
    ("Thread", &[
        "new",
        "start",
        "fork",
    ]),
];

/// `exactly_once_immediate` — `Rigor::Inference::BlockCallTiming::EXACTLY_ONCE_IMMEDIATE` (by_class).
pub const EXACTLY_ONCE_IMMEDIATE: &[(&str, &[&str])] = &[
    ("Kernel", &[
        "tap",
        "then",
        "yield_self",
    ]),
];

/// `refine_self_iterators` — `Rigor::Inference::RefineSelf::CORE_ITERATORS` (set).
pub const REFINE_SELF_ITERATORS: &[&str] = &[
    "each",
    "each_key",
    "each_pair",
    "each_value",
    "each_with_index",
    "each_with_object",
    "flat_map",
    "map",
    "reject",
    "select",
    "times",
];

/// `block_value_discarding` — `Rigor::Inference::ExpressionTyper::BLOCK_VALUE_DISCARDING` (set).
pub const BLOCK_VALUE_DISCARDING: &[&str] = &[
    "downto",
    "each",
    "each_byte",
    "each_char",
    "each_codepoint",
    "each_cons",
    "each_entry",
    "each_index",
    "each_key",
    "each_line",
    "each_pair",
    "each_slice",
    "each_value",
    "each_with_index",
    "each_with_object",
    "reverse_each",
    "step",
    "times",
    "upto",
];

/// `memo_block_value_dropping` — `Rigor::Inference::StatementEvaluator::MEMO_BLOCK_VALUE_DROPPING` (set).
pub const MEMO_BLOCK_VALUE_DROPPING: &[&str] = &[
    "downto",
    "each",
    "each_byte",
    "each_char",
    "each_cons",
    "each_entry",
    "each_index",
    "each_key",
    "each_line",
    "each_pair",
    "each_slice",
    "each_value",
    "each_with_index",
    "loop",
    "reverse_each",
    "step",
    "times",
    "upto",
];

/// `opaque_sinks` — `Rigor::Inference::StatementEvaluator::OPAQUE_SINKS` (set).
pub const OPAQUE_SINKS: &[&str] = &[
    "call",
    "class_exec",
    "instance_exec",
    "module_exec",
];

/// `opaque_arguments` — `Rigor::Inference::CalleeWriteCensus::OPAQUE_ARGUMENTS` (set).
pub const OPAQUE_ARGUMENTS: &[&str] = &[
    "call",
    "class_exec",
    "instance_exec",
    "module_exec",
];

/// `type_preserving_mutators` — `Rigor::Inference::MethodDispatcher::SelfSubstitute::TYPE_PRESERVING` (set).
pub const TYPE_PRESERVING_MUTATORS: &[&str] = &[
    "clear",
    "compact!",
    "compare_by_identity",
    "delete",
    "delete?",
    "delete_if",
    "filter!",
    "keep_if",
    "rehash",
    "reject!",
    "reset",
    "reverse!",
    "rotate!",
    "select!",
    "shuffle!",
    "sort!",
    "sort_by!",
    "subtract",
    "uniq!",
];

/// `element_adders` — `Rigor::Inference::MethodDispatcher::SelfSubstitute::ELEMENT_ADDERS` (set).
pub const ELEMENT_ADDERS: &[&str] = &[
    "<<",
    "add",
    "add?",
    "append",
    "prepend",
    "push",
    "unshift",
];

/// `collection_adders` — `Rigor::Inference::MethodDispatcher::SelfSubstitute::COLLECTION_ADDERS` (set).
pub const COLLECTION_ADDERS: &[&str] = &[
    "concat",
    "merge",
    "merge!",
    "update",
];

/// `array_iterators` — `Rigor::Inference::ScopeIndexer::ARRAY_ITERATORS` (array).
pub const ARRAY_ITERATORS: &[&str] = &[
    "each",
    "each_with_index",
    "map",
];

/// `hash_iterators` — `Rigor::Inference::ScopeIndexer::HASH_ITERATORS` (array).
pub const HASH_ITERATORS: &[&str] = &[
    "each",
    "each_pair",
    "each_key",
    "each_value",
    "map",
];

/// `self_keeping_iterators` — `Rigor::Inference::ScopeIndexer::MainSelfCalls::SELF_KEEPING_ITERATORS` (array).
pub const SELF_KEEPING_ITERATORS: &[&str] = &[
    "each",
    "each_with_index",
    "each_with_object",
    "map",
    "times",
    "upto",
    "downto",
    "tap",
    "then",
    "loop",
];

/// `receiverless_iterators` — `Rigor::Inference::ScopeIndexer::MainSelfCalls::RECEIVERLESS_ITERATORS` (array).
pub const RECEIVERLESS_ITERATORS: &[&str] = &[
    "tap",
    "then",
    "loop",
];

/// Derived union: `array_mutators` ∪ `hash_shape_mutators` ∪
/// `hash_lookup_mutators` ∪ `string_mutators` (`SHAPE_MUTATORS`, 72).
pub const SHAPE_MUTATORS: &[&str] = &[
    "<<",
    "[]=",
    "append",
    "clear",
    "collect!",
    "compact!",
    "concat",
    "delete",
    "delete_at",
    "delete_if",
    "fill",
    "filter!",
    "flatten!",
    "insert",
    "keep_if",
    "map!",
    "pop",
    "prepend",
    "push",
    "reject!",
    "replace",
    "reverse!",
    "rotate!",
    "select!",
    "shift",
    "shuffle!",
    "slice!",
    "sort!",
    "sort_by!",
    "uniq!",
    "unshift",
    "merge!",
    "store",
    "transform_keys!",
    "transform_values!",
    "update",
    "compare_by_identity",
    "default=",
    "default_proc=",
    "append_as_bytes",
    "bit_clear",
    "bit_flip",
    "bit_set",
    "bitwise_and!",
    "bitwise_not!",
    "bitwise_or!",
    "bitwise_xor!",
    "bytesplice",
    "capitalize!",
    "chomp!",
    "chop!",
    "delete!",
    "delete_prefix!",
    "delete_suffix!",
    "downcase!",
    "encode!",
    "force_encoding",
    "gsub!",
    "lstrip!",
    "next!",
    "rstrip!",
    "scrub!",
    "setbyte",
    "squeeze!",
    "strip!",
    "sub!",
    "succ!",
    "swapcase!",
    "tr!",
    "tr_s!",
    "unicode_normalize!",
    "upcase!",
];

/// Derived union: `array_content_adders` ∪ `hash_content_adders` (11).
pub const CONTENT_ADDERS: &[&str] = &[
    "<<",
    "[]=",
    "append",
    "concat",
    "fill",
    "insert",
    "prepend",
    "push",
    "replace",
    "unshift",
    "store",
];
