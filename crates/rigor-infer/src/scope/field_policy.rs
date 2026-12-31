//! Port of `Rigor::Scope::FieldPolicy` at v0.5.1 (ADR-139 gate EG1,
//! `lib/rigor/scope/field_policy.rb`, upstream `#3789`; the run-point columns
//! are ADR-138 gate G2, `#3779`).
//!
//! One row per `Scope` field: its class, the value it takes when an edge
//! cannot prove what it holds (`FAIL_CLOSED`, a function of the class), what
//! the field does at a run point and at a deferred entry, and why. The 33
//! upstream rows are transcribed verbatim from the committed v0.5.1 copy
//! (`crates/rigor-infer/tests/data/v051/field_policy.rb`); the three rows
//! with no port field (`source_path`, `environment`, `discovery`) are
//! `PortField::Unmodelled`, and the ten port-internal `ScopeFields` fields
//! with no upstream row carry explicit rows of their own.
//!
//! Nothing reads this table yet (Phase 1.5 is neutral): Phase 2.8's
//! `RaiseSources` / `at_raise_edge` is the first reader.
//!
//! # Provenance
//!
//! Extracted from `reference/rigor` at tag `v0.5.1`
//! (`39fb67d80b97d044312c47961a9985a312dd8eba`), path
//! `lib/rigor/scope/field_policy.rb`; sha256 of the upstream file bytes
//! before the provenance header: `98dfb107227de568152d6d8940a312e11bb8cdd52ad7eacea428a87ad105f0fd`.

/// The six field classes upstream's `FAIL_CLOSED` map names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldClass {
    Binding,
    Fact,
    Mark,
    Frame,
    SideTable,
    Environment,
}

impl FieldClass {
    pub(crate) const ALL: [Self; 6] = [
        Self::Binding,
        Self::Fact,
        Self::Mark,
        Self::Frame,
        Self::SideTable,
        Self::Environment,
    ];

    /// The fail-closed value each class allows (`FAIL_CLOSED` in
    /// `field_policy.rb`): a function of the class, never per row.
    pub(crate) const fn fail_closed(self) -> FailClosed {
        match self {
            Self::Binding => FailClosed::DynamicTop,
            Self::Fact => FailClosed::Absent,
            Self::Mark => FailClosed::OwnJoin,
            Self::Frame => FailClosed::Entry,
            Self::SideTable => FailClosed::Shared,
            Self::Environment => FailClosed::Entry,
        }
    }
}

/// The value a field takes when an edge cannot prove what it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailClosed {
    DynamicTop,
    Absent,
    OwnJoin,
    Entry,
    Shared,
}

/// The upstream `FAIL_CLOSED` map, in class order. Every row's
/// `fail_closed` cell equals `class.fail_closed()`.
pub(crate) const FAIL_CLOSED: [(FieldClass, FailClosed); 6] = [
    (FieldClass::Binding, FailClosed::DynamicTop),
    (FieldClass::Fact, FailClosed::Absent),
    (FieldClass::Mark, FailClosed::OwnJoin),
    (FieldClass::Frame, FailClosed::Entry),
    (FieldClass::SideTable, FailClosed::Shared),
    (FieldClass::Environment, FailClosed::Entry),
];

/// ADR-138 G2's run-point / deferred-entry policy values (`RUN_POINT_POLICIES`).
/// `Floor` is legal but no row uses it at v0.5.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunPointPolicy {
    Keep,
    Restore,
    Floor,
    Reset,
}

pub(crate) const RUN_POINT_POLICIES: [RunPointPolicy; 4] = [
    RunPointPolicy::Keep,
    RunPointPolicy::Restore,
    RunPointPolicy::Floor,
    RunPointPolicy::Reset,
];

/// How a row maps onto the port's `ScopeFields`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortField {
    /// The port field name that carries this row (`advisory` carries the
    /// four side-table rows).
    Modelled(&'static str),
    /// An upstream row the port does not model as a `ScopeFields` field.
    Unmodelled,
}

/// One row of `ROWS`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    /// The upstream field name (or the port field name for a port-internal
    /// row).
    pub(crate) field: &'static str,
    pub(crate) class: FieldClass,
    pub(crate) fail_closed: FailClosed,
    pub(crate) run_point: RunPointPolicy,
    pub(crate) deferred_entry: RunPointPolicy,
    pub(crate) reason: &'static str,
    /// The port's `ScopeFields` field, if any.
    pub(crate) port: PortField,
    /// `true` for the 33 rows transcribed from v0.5.1; `false` for the ten
    /// port-internal rows with no upstream row.
    pub(crate) upstream: bool,
}

/// The complete port table: 33 upstream rows + 10 port-internal rows.
pub(crate) const ROWS: &[Row] = &[
    Row { field: "locals", class: FieldClass::Binding, fail_closed: FailClosed::DynamicTop, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Restore, reason: "A run point restores no local; the local half of WD2 is slice R6. A deferred body reads a captured local its frame writes after the closure as `Dynamic[top]` (`DeferredCaptureWrites.entry`, WD3 item 2).", port: PortField::Modelled("locals"), upstream: true },
    Row { field: "ivars", class: FieldClass::Binding, fail_closed: FailClosed::DynamicTop, run_point: RunPointPolicy::Restore, deferred_entry: RunPointPolicy::Restore, reason: "`Scope#forget_guard_narrowings` restores an ivar a class guard narrowed to the union with its pre-guard binding, at a run point and at a deferred entry alike (#1446).", port: PortField::Modelled("ivars"), upstream: true },
    Row { field: "cvars", class: FieldClass::Binding, fail_closed: FailClosed::DynamicTop, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "No guard records a class variable, so neither restore reaches one.", port: PortField::Modelled("cvars"), upstream: true },
    Row { field: "globals", class: FieldClass::Binding, fail_closed: FailClosed::DynamicTop, run_point: RunPointPolicy::Restore, deferred_entry: RunPointPolicy::Reset, reason: "A run point restores a guard-narrowed global to the union with its pre-guard binding (#1429). A deferred entry does that too and unbinds the frame-local specials: `$!`, `$@` and `$?` (`FreshFrameBlocks.closure_entry`), `$_` (`LastLine.block_entry`) and the match globals (`MatchRebinding.block_entry`).", port: PortField::Modelled("globals"), upstream: true },
    Row { field: "fact_store", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore drops no fact. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the facts whose target is that local.", port: PortField::Modelled("fact_store"), upstream: true },
    Row { field: "indexed_narrowings", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore leaves them: indexed narrowings across a run point are ADR-138's stated limit. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's entries.", port: PortField::Modelled("indexed_narrowings"), upstream: true },
    Row { field: "method_chain_narrowings", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore leaves them: method-chain narrowings across a run point are ADR-138's stated limit. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's entries.", port: PortField::Modelled("method_chain_narrowings"), upstream: true },
    Row { field: "constant_narrowings", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Restore, deferred_entry: RunPointPolicy::Restore, reason: "`Scope#forget_guard_narrowings` restores a guard-narrowed constant to the union with its pre-guard binding (#1429).", port: PortField::Modelled("constant_narrowings"), upstream: true },
    Row { field: "bot_guard_classes", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore leaves the classes a guard left `bot`, which the restored binding no longer reads. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's entry.", port: PortField::Modelled("bot_guard_classes"), upstream: true },
    Row { field: "struct_fold_safe_locals", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A per-local proof the predicate does not read.", port: PortField::Modelled("struct_fold_safe_locals"), upstream: true },
    Row { field: "declaration_sourced", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore keeps the mark: it withholds findings on the seed, and a restore does not reseed. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's mark.", port: PortField::Modelled("declaration_sourced"), upstream: true },
    Row { field: "published_constant_sourced", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore keeps the mark, as it keeps `declaration_sourced`. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's mark.", port: PortField::Modelled("published_constant_sourced"), upstream: true },
    Row { field: "repeated_or_writes", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A record of writes the evaluator has seen; no code at a run point retracts one.", port: PortField::Modelled("repeated_or_writes"), upstream: true },
    Row { field: "optimistic_locals", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore leaves ADR-101's mark. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's mark.", port: PortField::Modelled("optimistic_locals"), upstream: true },
    Row { field: "optimistic_ivars", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "ADR-101's mark is kept on a binding a restore leaves alone.", port: PortField::Modelled("optimistic_ivars"), upstream: true },
    Row { field: "local_origins", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "The run-point restore changes no local's origin. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's origin.", port: PortField::Modelled("local_origins"), upstream: true },
    Row { field: "ivar_origins", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "Where an ivar's value came from; a restore changes no ivar's origin.", port: PortField::Modelled("ivar_origins"), upstream: true },
    Row { field: "guard_records", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Reset, deferred_entry: RunPointPolicy::Reset, reason: "`Scope#forget_guard_narrowings` empties the records once it has restored each one, at a run point and at a deferred entry.", port: PortField::Modelled("guard_records"), upstream: true },
    Row { field: "construction_facts", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "ADR-135's grants and floors are asked at their own triggers (WD12), not at the run-point restore; WD2's `:local` records are slice R6. A deferred entry that widens a captured local (`DeferredCaptureWrites.entry`) rebinds it through `Scope#with_local`, which drops the local's facts.", port: PortField::Modelled("construction_facts"), upstream: true },
    Row { field: "self_type", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "`self` does not rebind at a run point, and a block or lambda body keeps the enclosing `self`.", port: PortField::Modelled("self_type"), upstream: true },
    Row { field: "source_path", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A property of the file.", port: PortField::Unmodelled, upstream: true },
    Row { field: "lexical_nesting", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A property of where the code is written.", port: PortField::Modelled("lexical_nesting"), upstream: true },
    Row { field: "singleton_class_body", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A property of where the code is written.", port: PortField::Modelled("singleton_class_body"), upstream: true },
    Row { field: "opaque_block_self", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "Stamped at a block's entry by the call's own rule, not by a run point.", port: PortField::Modelled("opaque_block_self"), upstream: true },
    Row { field: "block_self_unknown", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "Stamped at a block's entry by the call's own rule, not by a run point.", port: PortField::Modelled("block_self_unknown"), upstream: true },
    Row { field: "match_frame", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "The frame body a block body still belongs to.", port: PortField::Modelled("match_frame"), upstream: true },
    Row { field: "declared_refinements", class: FieldClass::Frame, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "Refinements are lexical; no code at a run point changes which are in effect.", port: PortField::Modelled("declared_refinements"), upstream: true },
    Row { field: "dynamic_origins", class: FieldClass::SideTable, fail_closed: FailClosed::Shared, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A per-node record shared by reference, not flow state.", port: PortField::Modelled("advisory"), upstream: true },
    Row { field: "void_origins", class: FieldClass::SideTable, fail_closed: FailClosed::Shared, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A per-node record shared by reference, not flow state.", port: PortField::Modelled("advisory"), upstream: true },
    Row { field: "plugin_typed_calls", class: FieldClass::SideTable, fail_closed: FailClosed::Shared, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A per-node record shared by reference, not flow state.", port: PortField::Modelled("advisory"), upstream: true },
    Row { field: "optimistic_origins", class: FieldClass::SideTable, fail_closed: FailClosed::Shared, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "A per-node record shared by reference, not flow state.", port: PortField::Modelled("advisory"), upstream: true },
    Row { field: "environment", class: FieldClass::Environment, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "The run's environment, fixed for the run.", port: PortField::Unmodelled, upstream: true },
    Row { field: "discovery", class: FieldClass::Environment, fail_closed: FailClosed::Entry, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "The run's discovery tables, fixed for the run.", port: PortField::Unmodelled, upstream: true },
    // The ten port-internal `ScopeFields` fields with no upstream row. Each
    // is written down so EG1's hole (an unclassified field reaching an edge
    // kernel) is closed; the class and fail-closed value follow the same
    // table the upstream rows use.
    Row { field: "collection_classes", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal legacy collection-shape environment (no reference Scope field); a local rebind drops the name's entry, and a deferred entry's captured-local rebind drops it too.", port: PortField::Modelled("collection_classes"), upstream: false },
    Row { field: "class_narrowings", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal class narrowing; a local rebind drops the name's entry, and a deferred entry's captured-local rebind drops it too.", port: PortField::Modelled("class_narrowings"), upstream: false },
    Row { field: "class_assertions", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal class assertion; cleared on a local rebind and by a deferred entry's captured-local rebind.", port: PortField::Modelled("class_assertions"), upstream: false },
    Row { field: "chain_class_narrowings", class: FieldClass::Fact, fail_closed: FailClosed::Absent, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal chain class narrowing; a local rebind drops the root's entries, and a deferred entry's captured-local rebind drops them too.", port: PortField::Modelled("chain_class_narrowings"), upstream: false },
    Row { field: "chain_class_origins", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal chain-class provenance; joins with its chain narrowing and is dropped by a local rebind.", port: PortField::Modelled("chain_class_origins"), upstream: false },
    Row { field: "chain_class_guards", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal chain-class guard; joins with its chain narrowing and is dropped by a local rebind.", port: PortField::Modelled("chain_class_guards"), upstream: false },
    Row { field: "class_narrowing_origins", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal narrowing provenance; joins with its class narrowing and is dropped by a local rebind.", port: PortField::Modelled("class_narrowing_origins"), upstream: false },
    Row { field: "widened_class_guards", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal widened-guard record; a local rebind drops the name's entry.", port: PortField::Modelled("widened_class_guards"), upstream: false },
    Row { field: "declined", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Keep, reason: "Port-internal one-poisoned-edge bit (ADR-0038/0047); never retracted by a run point or a deferred entry.", port: PortField::Modelled("declined"), upstream: false },
    Row { field: "declined_locals", class: FieldClass::Mark, fail_closed: FailClosed::OwnJoin, run_point: RunPointPolicy::Keep, deferred_entry: RunPointPolicy::Reset, reason: "Port-internal per-local provenance (scope.rs's declined_locals comment: not a reference Scope field); a fresh local write clears it, and a deferred entry's captured-local rebind clears it too.", port: PortField::Modelled("declined_locals"), upstream: false },
];

/// The port analogue of `FieldPolicy.check!`: fails on a port field with no
/// row and on a row naming a field not in `fields`. `PortField::Unmodelled`
/// rows name no port field and are not checked in either direction.
pub(crate) fn check(fields: &[&str]) -> Result<(), String> {
    let missing: Vec<&str> = fields
        .iter()
        .copied()
        .filter(|field| {
            !ROWS.iter().any(|row| {
                matches!(row.port, PortField::Modelled(name) if name == *field)
            })
        })
        .collect();
    let extra: Vec<&str> = ROWS
        .iter()
        .filter_map(|row| match row.port {
            PortField::Modelled(name) if !fields.contains(&name) => Some(name),
            _ => None,
        })
        .collect();
    if missing.is_empty() && extra.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Scope::FieldPolicy: fields without a row: {missing:?}; rows without a field: {extra:?}"
        ))
    }
}
