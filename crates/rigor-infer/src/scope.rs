//! The immutable flow scope from ADR-0047. Production readers consume it
//! through the snapshot derivation in `scope_readers.rs`.

use std::{
    cell::RefCell,
    hash::Hash,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
};

use imbl::{HashMap, HashSet, Vector};
use rigor_parse::NodeId;
use rigor_types::{Algebra, Interner, Scalar, Type, TypeId};

use crate::optimistic_origin::{
    bound_cause, bound_mark, bound_miss, join_bound_marks, OptimisticCause,
};
use crate::LocalKey as Name;

mod field_policy;
mod raise_edge;
pub(crate) use raise_edge::raised_entries;

type Bindings<K = Name> = HashMap<K, TypeId>;
type StampMap<K = Name> = HashMap<K, WriteStamp>;

/// The next [`WriteStamp`] minted process-wide (the `NEXT_UID` pattern,
/// `crates/rigor-types/src/interner.rs:11`).
static NEXT_STAMP: AtomicU64 = AtomicU64::new(1);

/// Identity of one write transition's entry or table — the port's analogue of
/// the reference's Ruby object identity (`equal?`, ADR-139 R2 / plan I1).
/// Equality-only: never ordered, rendered, or persisted (I11). Minted only
/// inside `Scope`'s transition methods; nothing reads a stamp at the pin.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WriteStamp(u64);

impl WriteStamp {
    /// The shared initial empty-table stamp (upstream's frozen empty tables
    /// are shared objects too); never minted by a transition.
    const INITIAL: Self = Self(0);

    /// Mint a fresh stamp for one write transition.
    pub(super) fn next() -> Self {
        Self(NEXT_STAMP.fetch_add(1, AtomicOrdering::Relaxed))
    }
}

impl Default for WriteStamp {
    fn default() -> Self {
        Self::INITIAL
    }
}

impl std::fmt::Debug for WriteStamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the counter: stamps are equality-only (I11).
        f.write_str("WriteStamp(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Var {
    Local(Name),
    Ivar(Name),
    Cvar(Name),
    Global(Name),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Index {
    Literal(Rc<Scalar>),
    // KeyPresenceGuard::KeyExpr (key_presence_guard.rb:34).
    KeyExpr { root: Var, readers: Vector<Name> },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct IndexedKey {
    receiver: Var,
    index: Index,
}

impl IndexedKey {
    /// `indexed_key` (scope.rb:3067): a stable root plus one literal key.
    fn new(receiver_kind: ChainReceiverKind, receiver_name: &str, key: &Scalar) -> Self {
        Self {
            receiver: receiver_kind.var(receiver_name),
            index: Index::Literal(Rc::new(key.clone())),
        }
    }

    /// The receiver kind and name a literal local/ivar key addresses.
    pub(crate) fn receiver_kind_name(&self) -> Option<(ChainReceiverKind, &str)> {
        match &self.receiver {
            Var::Local(name) => Some((ChainReceiverKind::Local, name)),
            Var::Ivar(name) => Some((ChainReceiverKind::Ivar, name)),
            Var::Cvar(_) | Var::Global(_) => None,
        }
    }

    /// The literal index scalar of this key (`None` for a key-expression
    /// presence guard, which carries no single literal spelling).
    pub(crate) fn literal_key(&self) -> Option<&Scalar> {
        match &self.index {
            Index::Literal(scalar) => Some(scalar),
            Index::KeyExpr { .. } => None,
        }
    }

    /// The root name (locals bare, ivars sigilled) this record attaches to.
    fn root_name(&self) -> Option<&str> {
        match &self.receiver {
            Var::Local(name) | Var::Ivar(name) => Some(name),
            Var::Cvar(_) | Var::Global(_) => None,
        }
    }

    /// The flat-env key a literal `(root, key)` record is transported under.
    /// `None` for the key-presence-guard key expression, which has no
    /// single-literal spelling (its read path is not part of S11a).
    fn flat_env_key(&self) -> Option<String> {
        let name = self.root_name()?;
        match &self.index {
            Index::Literal(scalar) => {
                let shape = crate::expr_type::scalar_to_shape_key(scalar)?;
                Some(indexed_narrowing_key(name, &shape))
            }
            Index::KeyExpr { .. } => None,
        }
    }
}

/// The flat-env key one indexed narrowing is transported under —
/// `h\u{1f}Sym("a")`. This is deliberately crate-internal: the Scope table
/// above is the authority (`Scope::indexed_narrowing`), and the flat env is
/// only how the legacy reproducer and the check-env splice hand a record to
/// the existing `[]` readers.
pub(crate) fn indexed_narrowing_key(name: &str, key: &rigor_types::ShapeKey) -> String {
    format!("{name}\u{1f}{key:?}")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ChainKey {
    receiver: Var,
    method: Name,
}

/// The root variable kind a stable single-hop chain narrowing is keyed on.
/// The reference's key also carries the receiver and method names; the enum
/// is only the public crate boundary for that first field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChainReceiverKind {
    Local,
    Ivar,
}

impl ChainReceiverKind {
    fn var(self, name: &str) -> Var {
        match self {
            Self::Local => Var::Local(name.into()),
            Self::Ivar => Var::Ivar(name.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GuardKey {
    Ivar(Name),
    Global(Name),
    Constant(Name),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BotGuardKey {
    Guard(GuardKey),
    Local(Name),
}

/// The receiver kinds a class guard can narrow to Bot. `Constant` keys keep
/// their reference spelling; the others carry their sigil like the binding maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BotGuardSubject {
    Local,
    Ivar,
    Global,
    Constant,
}

impl BotGuardSubject {
    fn key(self, name: &str) -> BotGuardKey {
        match self {
            Self::Local => BotGuardKey::Local(name.into()),
            Self::Ivar => BotGuardKey::Guard(GuardKey::Ivar(name.into())),
            Self::Global => BotGuardKey::Guard(GuardKey::Global(name.into())),
            Self::Constant => BotGuardKey::Guard(GuardKey::Constant(name.into())),
        }
    }
}

// FactStore's ordered, unique rows retain only facts equal on both paths.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FactTarget {
    Variable(Var),
    Named { kind: Name, name: Name },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FactPayload {
    Type(TypeId),
    String(Name),
    ClosureEscape { method: Name, classification: Name },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FactBucket {
    LocalBinding,
    CapturedLocal,
    ObjectContent,
    GlobalStorage,
    DynamicOrigin,
    Relational,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Fact {
    bucket: FactBucket,
    targets: Vector<FactTarget>,
    predicate: Name,
    payload: Option<FactPayload>,
    positive: bool,
    stability: Name,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct DeclarationMarks {
    sourced: HashSet<Var>,
    gradual_narrowings: HashSet<Name>,
    inferred_params: HashSet<Name>,
    // Present alongside a sourced local; kept apart because the originating
    // globals union only if *both* arms still have copy records for it.
    global_copies: HashMap<Name, Vector<Name>>,
}

/// `Scope#construction_fact?` (scope.rb:532): what the engine knows about
/// how the object bound to a LOCAL was made, as opposed to what its type
/// says about its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ConstructionFact {
    /// The engine built the object itself (a collection literal, or a core
    /// `Array.new` / `Hash.new` / `Set.new` / `X[]` constructor).
    Synthesised,
    Defaulted,
    /// A content-adder store has grown the carrier since construction.
    Grown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DynamicOrigin {
    ExternalGemWithoutRbs,
    FrameworkDslBoundary,
    AnalyzerBudgetCutoff,
    ExplicitUntyped,
    InferredReturnUntyped,
    UnsupportedSyntax,
}

// Reference `OptimisticOrigin::BoundMark`: the cause plus what the binding
// answers on a miss (actual Ruby nil/true/false as a TypeId, None = UNKNOWN).
pub(crate) type OptimisticMark = crate::optimistic_origin::BoundMark;

#[derive(Clone, Debug)]
struct VoidOrigin {
    class: Name,
    method: Name,
    singleton: bool,
}

/// `MATCH_DATA_GLOBAL_NAME` (scope.rb:1266): a global whose name marks a
/// regex match-data slot — `$~`, `$&`, the pre/post-match and last-paren
/// back-references, and every numbered group (`$10` and above included,
/// issue #1384: they are the same frame slot as `$1`..`$9`). Matched by
/// name, not listed, exactly as the reference's regex reads it.
pub(crate) fn is_match_data_global(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('$') else {
        return false;
    };
    let mut bytes = rest.bytes();
    match bytes.next() {
        Some(b'~') => {
            let tail = &rest[1..];
            tail.is_empty()
                || tail == "()"
                || (tail.len() >= 2 && tail.starts_with('[') && tail.ends_with(']'))
        }
        Some(b'&' | b'`' | b'\'' | b'+') => bytes.next().is_none(),
        Some(b'1'..=b'9') => bytes.all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

/// The reference shares these node-keyed advisory tables across branches./// Only the receiver's handle is copied at join, not a union of the tables.
#[derive(Debug, Default)]
struct AdvisoryTables {
    dynamic_origins: HashMap<NodeId, DynamicOrigin>,
    dynamic_origins_stamp: WriteStamp,
    void_origins: HashMap<NodeId, VoidOrigin>,
    void_origins_stamp: WriteStamp,
    plugin_typed_calls: HashSet<NodeId>,
    plugin_typed_calls_stamp: WriteStamp,
    // Reference `Scope#record_optimistic_origin` mutates the shared table in
    // place; interior mutability keeps that shared-across-clones identity.
    optimistic_origins: RefCell<HashMap<NodeId, OptimisticCause>>,
    optimistic_origins_stamp: RefCell<WriteStamp>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BlockSelfUnknown {
    #[default]
    Known,
    Refinement,
    Preserved,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Refinement {
    Module(Name),
    Unknown,
}

/// The frame a body runs in (`MatchRebinding::Frame`,
/// inference/match_rebinding/frame.rb), shared by every scope derived from
/// the entry it was stamped on. Owned by `match_rebinding.rs`; the field
/// here is the reference's `Scope@match_frame` (scope.rb:450).
use crate::match_rebinding::MatchFrame;

/// All type and node IDs belong to the same file evaluation (ADR-0047).
/// Cloning shares HAMT roots, ordered vectors and the two context handles.
/// No live reader of this scope (or producer of its side tables) exists in S3.
#[derive(Clone, Debug, Default)]
struct ScopeFields {
    locals: Bindings,
    ivars: Bindings,
    cvars: Bindings,
    globals: Bindings,
    fact_store: Vector<Rc<Fact>>,
    self_type: Option<TypeId>,
    indexed_narrowings: Bindings<IndexedKey>,
    method_chain_narrowings: Bindings<ChainKey>,
    declaration_sourced: DeclarationMarks,
    published_constant_sourced: HashSet<Var>,
    struct_fold_safe_locals: HashSet<Name>,
    opaque_block_self: bool,
    block_self_unknown: BlockSelfUnknown,
    singleton_class_body: bool,
    // None means no stamped nesting; Some(empty) means explicit top level.
    lexical_nesting: Option<Vector<Name>>,
    advisory: Rc<AdvisoryTables>,
    local_origins: HashMap<Name, DynamicOrigin>,
    ivar_origins: HashMap<Name, DynamicOrigin>,
    optimistic_locals: HashMap<Name, OptimisticMark>,
    optimistic_ivars: HashMap<Name, OptimisticMark>,
    construction_facts: HashMap<Name, HashSet<ConstructionFact>>,
    collection_classes: HashMap<Name, &'static str>,
    repeated_or_writes: HashSet<NodeId>,
    match_frame: Option<Rc<MatchFrame>>,
    declared_refinements: Vector<Refinement>,
    constant_narrowings: Bindings,
    guard_records: Bindings<GuardKey>,
    bot_guard_classes: HashMap<BotGuardKey, Vector<Name>>,
    class_narrowings: HashMap<Name, Name>,
    class_assertions: HashMap<Name, Name>,
    chain_class_narrowings: HashMap<ChainKey, Name>,
    chain_class_origins: HashMap<ChainKey, NodeId>,
    chain_class_guards: HashMap<ChainKey, NodeId>,
    class_narrowing_origins: HashMap<Name, HashSet<NodeId>>,
    widened_class_guards: HashSet<Name>,
    // ADR-0038/0047: one unmodelled incoming edge poisons dependent evidence.
    declined: bool,
    // S6 reader metadata: generic calls cannot rebind a Ruby local, so the
    // whole-scope decline bit is far broader than the evidence a bare-local
    // reader needs. This set names locals whose OWN binding/refinement may be
    // missing an effect (an unsupported write carrier, a block-closure write,
    // operand threading, or an unsupported narrowing). It is port-internal
    // provenance, not a reference Scope field; the join rule is conservative
    // union, matching `declined`'s one-poisoned-edge semantics.
    declined_locals: HashSet<Name>,
    // Write stamps (ADR-139 R2 / plan I1): per-entry stamps for the binding
    // and narrowing tables, per-table stamps for the nine mark tables and
    // advisory's four. Equality-only, never rendered or persisted; no reader
    // at the pin (Phase 1.5 is neutral).
    local_stamps: StampMap,
    ivar_stamps: StampMap,
    cvar_stamps: StampMap,
    global_stamps: StampMap,
    indexed_narrowing_stamps: StampMap<IndexedKey>,
    method_chain_narrowing_stamps: StampMap<ChainKey>,
    constant_narrowing_stamps: StampMap,
    declaration_sourced_stamp: WriteStamp,
    published_constant_sourced_stamp: WriteStamp,
    repeated_or_writes_stamp: WriteStamp,
    optimistic_locals_stamp: WriteStamp,
    optimistic_ivars_stamp: WriteStamp,
    local_origins_stamp: WriteStamp,
    ivar_origins_stamp: WriteStamp,
    guard_records_stamp: WriteStamp,
    guard_record_stamps: StampMap<GuardKey>,
    construction_facts_stamp: WriteStamp,
}

impl ScopeFields {
    /// Every field of `ScopeFields`, for the `FieldPolicy::check` contract
    /// test. Rust cannot reflect over struct fields, so this list's sync with
    /// the struct is by convention + review; the direction that matters (a
    /// field with no row) is closed once the name is listed here.
    pub(crate) const FIELD_NAMES: &'static [&'static str] = &[
        "locals",
        "ivars",
        "cvars",
        "globals",
        "fact_store",
        "self_type",
        "indexed_narrowings",
        "method_chain_narrowings",
        "declaration_sourced",
        "published_constant_sourced",
        "struct_fold_safe_locals",
        "opaque_block_self",
        "block_self_unknown",
        "singleton_class_body",
        "lexical_nesting",
        "advisory",
        "local_origins",
        "ivar_origins",
        "optimistic_locals",
        "optimistic_ivars",
        "construction_facts",
        "collection_classes",
        "repeated_or_writes",
        "match_frame",
        "declared_refinements",
        "constant_narrowings",
        "guard_records",
        "bot_guard_classes",
        "class_narrowings",
        "class_assertions",
        "chain_class_narrowings",
        "chain_class_origins",
        "chain_class_guards",
        "class_narrowing_origins",
        "widened_class_guards",
        "declined",
        "declined_locals",
    ];
}

#[derive(Clone, Debug)]
pub struct Scope {
    interner_uid: u64,
    fields: Rc<ScopeFields>,
}

impl Scope {
    pub(crate) fn new(types: &Interner) -> Self {
        Self {
            interner_uid: types.uid(),
            fields: Rc::new(ScopeFields::default()),
        }
    }

    /// `Scope#inferred_param?` (scope.rb:1036): whether `name` carries the
    /// ADR-67 WD6b inferred-parameter mark.
    pub(crate) fn inferred_param(&self, name: &str) -> bool {
        self.fields.declaration_sourced.inferred_params.contains(name)
    }

    /// `Scope#local` (scope.rb:566): the local binding, absent when the name
    /// was never bound. TypeId identity is valid only inside this scope's
    /// evaluation unit.
    pub fn local(&self, name: &str) -> Option<TypeId> {
        self.fields.locals.get(name).copied()
    }

    /// `Scope#ivar` / `Scope#cvar` / `Scope#global`. Like the reference, every
    /// key includes its sigil.
    pub(crate) fn ivar(&self, name: &str) -> Option<TypeId> {
        self.fields.ivars.get(name).copied()
    }

    #[allow(dead_code)]
    pub(crate) fn cvar(&self, name: &str) -> Option<TypeId> {
        self.fields.cvars.get(name).copied()
    }

    /// `Scope#global` — needed by the evaluator's `forget_last_line_first?`
    /// gate. Like the reference, the key includes the sigil.
    pub(crate) fn global(&self, name: &str) -> Option<TypeId> {
        self.fields.globals.get(name).copied()
    }

    /// The type a guard narrowed a constant reference to (`Scope#constant_narrowing`).
    pub(crate) fn constant_narrowing(&self, key: &str) -> Option<TypeId> {
        self.fields.constant_narrowings.get(key).copied()
    }

    /// A single-hop chain narrowing (`Scope#method_chain_narrowing`).
    pub(crate) fn method_chain_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
    ) -> Option<TypeId> {
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        self.fields.method_chain_narrowings.get(&key).copied()
    }

    /// `Scope#indexed_narrowing`: the recorded `receiver[key]` type an
    /// `operand` `receiver[key] ||= v` left behind (scope.rb:2546). The key
    /// is one stable literal scalar (`IndexedNarrowing.stable_key`).
    pub(crate) fn indexed_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        key: &Scalar,
    ) -> Option<TypeId> {
        self.fields
            .indexed_narrowings
            .get(&IndexedKey::new(receiver_kind, receiver_name, key))
            .copied()
    }

    /// The type of one indexed narrowing key, by exact key (the retry-slot
    /// widening reads the entry, accumulator and post tables by key).
    pub(crate) fn indexed_narrowing_by_key(&self, key: &IndexedKey) -> Option<TypeId> {
        self.fields.indexed_narrowings.get(key).copied()
    }

    /// Snapshot of the indexed-narrowing table, for `RetrySlotWidening`.
    pub(crate) fn indexed_narrowing_entries(&self) -> Vec<(IndexedKey, TypeId)> {
        self.fields
            .indexed_narrowings
            .iter()
            .map(|(key, &ty)| (key.clone(), ty))
            .collect()
    }

    /// Snapshot of the ivar bindings, for the evaluator's `ran_edge` overlay
    /// (`StatementEvaluator#and_or_with_edges`). Keys carry the `@` sigil.
    pub(crate) fn ivar_entries(&self) -> Vec<(String, TypeId)> {
        self.fields
            .ivars
            .iter()
            .map(|(name, &ty)| (name.to_string(), ty))
            .collect()
    }

    /// Snapshot of the global bindings, for the same overlay. Keys carry `$`.
    pub(crate) fn global_entries(&self) -> Vec<(String, TypeId)> {
        self.fields
            .globals
            .iter()
            .map(|(name, &ty)| (name.to_string(), ty))
            .collect()
    }

    /// The THREAD-LOCAL trio this scope holds — `$!`, `$@`, `$?` — for the
    /// splice's insert-only half. These are not frame-local: a `def`
    /// body's write is visible to its caller, so the splice never removes
    /// a replay binding for them.
    pub(crate) fn error_info_global_entries(&self) -> Vec<(String, TypeId)> {
        ["$!", "$@", "$?"]
            .iter()
            .filter_map(|name| {
                self.fields
                    .globals
                    .get(*name)
                    .map(|&ty| (name.to_string(), ty))
            })
            .collect()
    }

    /// The FRAME-LOCAL special bindings this scope holds — `$_` and every
    /// match-data global — for the S11b check-env splice. `$!`/`$@`/`?` are
    /// the exception splice's, not this one's.
    pub(crate) fn special_global_entries(&self) -> Vec<(String, TypeId)> {
        self.fields
            .globals
            .iter()
            .filter(|(name, _)| name.as_ref() == "$_" || is_match_data_global(name))
            .map(|(name, &ty)| (name.to_string(), ty))
            .collect()
    }

    /// Snapshot of the local bindings, for `UntypedRejoin`'s candidate scan.
    pub(crate) fn local_entries(&self) -> Vec<(String, TypeId)> {
        self.fields
            .locals
            .iter()
            .map(|(name, &ty)| (name.to_string(), ty))
            .collect()
    }

    /// `Scope#with_rejoined_locals`: replace only the named joined bindings.
    /// Unlike `with_local` this is not a write, so no fact or chain narrowing
    /// is invalidated.
    pub(crate) fn with_rejoined_locals(&self, bindings: &[(String, TypeId)]) -> Self {
        if bindings.is_empty() {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        for (name, ty) in bindings {
            let name = Name::from(name.as_str());
            let unchanged = fields.locals.get(&name) == Some(ty);
            fields.locals.insert(name.clone(), *ty);
            if !unchanged {
                fields.local_stamps.insert(name, WriteStamp::next());
            }
        }
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// The flat env the legacy [`crate::Typer::type_of`] reads. The reference's
    /// `Scope#type_of` reads one scope; the port's expression typer still takes
    /// a legacy map, so the shadow evaluator materialises one at each pure
    /// expression. Keys already carry their sigils for non-locals, exactly as
    /// the legacy binder stores them.
    pub fn type_env(&self) -> crate::TypeEnv {
        let mut env = crate::TypeEnv::new();
        for (name, &ty) in self.fields.locals.iter() {
            env.insert(name.clone(), ty);
        }
        for (name, &ty) in self.fields.ivars.iter() {
            env.insert(name.clone(), ty);
        }
        for (name, &ty) in self.fields.cvars.iter() {
            env.insert(name.clone(), ty);
        }
        for (name, &ty) in self.fields.globals.iter() {
            env.insert(name.clone(), ty);
        }
        if crate::evaluator::INDEXED_NARROWING_SWITCH_DEFAULT {
            self.materialize_indexed_narrowings(&mut env);
        }
        env
    }

    /// `Scope#construction_fact?` (scope.rb:532). Locals only.
    pub(crate) fn construction_fact(&self, name: &str, fact: ConstructionFact) -> bool {
        self.fields
            .construction_facts
            .get(name)
            .is_some_and(|facts| facts.contains(&fact))
    }

    pub(crate) fn collection_class(&self, name: &str) -> Option<&'static str> {
        self.fields.collection_classes.get(name).copied()
    }

    pub(crate) fn has_collection_classes(&self) -> bool {
        !self.fields.collection_classes.is_empty()
    }

    pub(crate) fn with_collection_class(&self, name: &str, class: &'static str) -> Self {
        let mut fields = (*self.fields).clone();
        fields.collection_classes.insert(name.into(), class);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn without_collection_classes(&self) -> Self {
        let mut fields = (*self.fields).clone();
        fields.collection_classes.clear();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn with_collection_locals_declined(&self) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .declined_locals
            .extend(fields.collection_classes.keys().cloned());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_construction_fact` (scope.rb:537). Applied AFTER the
    /// `with_local` that binds the value, which drops any fact the old
    /// binding held.
    pub(crate) fn with_construction_fact(&self, name: &str, fact: ConstructionFact) -> Self {
        if self.construction_fact(name, fact) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields
            .construction_facts
            .entry(name.into())
            .or_default()
            .insert(fact);
        fields.construction_facts_stamp = WriteStamp::next();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_local` / `bind_local` (scope.rb:577–611): bind the local
    /// and run every rebind invalidation. A write is not a mutation of the old
    /// object, so provenance, facts and narrowings rooted at the old binding do
    /// not survive it.
    pub(crate) fn with_local(&self, name: &str, ty: TypeId) -> Self {
        self.bind_local(name, ty, false)
    }

    /// A guard narrowing rebinds the local's TYPE only: the collection
    /// carrier the legacy collection-shape env keeps is untouched, and the
    /// local's match-call facts survive (`RegexMatch.carry_match_facts`).
    pub(crate) fn with_narrowed_local(&self, name: &str, ty: TypeId) -> Self {
        let saved = self.collection_class(name);
        let facts: Vec<(Name, TypeId)> = self
            .fields
            .globals
            .iter()
            .filter(|(key, _)| crate::match_facts::is_fact_key_for(key, name))
            .map(|(key, &value)| (key.clone(), value))
            .collect();
        let mut narrowed = self.with_local(name, ty);
        if let Some(class) = saved {
            narrowed = narrowed.with_collection_class(name, class);
        }
        for (key, value) in facts {
            let key_str: &str = &key;
            narrowed = narrowed.with_global(key_str, value);
        }
        narrowed
    }

    /// Record the local match-call group facts `facts` (`RegexMatch.
    /// match_call_facts`) for the local `name`, carried in the globals map
    /// under reserved `\u{1f}match:` keys so `type_env` and joins see them.
    pub(crate) fn with_match_facts(&self, name: &str, facts: &[String], ty: TypeId) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .globals
            .retain(|key, _| !crate::match_facts::is_fact_key_for(key, name));
        fields
            .global_stamps
            .retain(|key, _| !crate::match_facts::is_fact_key_for(key, name));
        for fact in facts {
            let key: Name = crate::match_facts::fact_key(name, fact).into();
            fields.globals.insert(key.clone(), ty);
            fields.global_stamps.insert(key, WriteStamp::next());
        }
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// The reserved match-fact entries for the local `name`.
    pub(crate) fn match_fact_entries_for(&self, name: &str) -> Vec<(String, TypeId)> {
        self.fields
            .globals
            .iter()
            .filter(|(key, _)| crate::match_facts::is_fact_key_for(key, name))
            .map(|(key, &ty)| (key.to_string(), ty))
            .collect()
    }

    /// `Scope#with_mutated_local` (scope.rb:930): rebind `name` for an
    /// in-place mutation of the object it already holds. Construction facts,
    /// declaration-sourced marks and optimistic marks stay — the binding still
    /// names the same object. Indexed / chain narrowings, origins and the
    /// published-constant mark still drop, matching `bind_local(keep_marks: true)`.
    pub(crate) fn with_mutated_local(&self, name: &str, ty: TypeId) -> Self {
        self.bind_local(name, ty, true)
    }

    fn bind_local(&self, name: &str, ty: TypeId, keep_marks: bool) -> Self {
        let name: Name = name.into();
        let mut fields = (*self.fields).clone();
        let names = vec![name.clone()];
        ScopeFields::invalidate_rebound_locals(
            &mut fields,
            &|candidate| *candidate == name,
            &names,
            keep_marks,
        );
        fields.locals.insert(name.clone(), ty);
        fields.local_stamps.insert(name, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_ivar`. As in the reference, binding an ivar drops chain and
    /// indexed narrowings rooted at the old object plus its provenance marks.
    /// Guard records are caller-supplied because narrowing and writing use the
    /// same binding transition but differ in whether they add a record.
    pub(crate) fn with_ivar(&self, name: &str, ty: TypeId) -> Self {
        self.bind_ivar(name, ty, None)
    }

    /// `Scope#with_guarded_ivar`: a class guard's binding, with the pre-guard
    /// type recorded so later code that may rebind the ivar can restore it.
    pub(crate) fn with_guarded_ivar(&self, name: &str, ty: TypeId, pre_guard: TypeId) -> Self {
        self.bind_ivar(name, ty, Some(pre_guard))
    }

    fn bind_ivar(&self, name: &str, ty: TypeId, pre_guard: Option<TypeId>) -> Self {
        let name: Name = name.into();
        let mut fields = (*self.fields).clone();
        let var = Var::Ivar(name.clone());
        fields.indexed_narrowings.retain(|key, _| {
            key.receiver != var
                && !matches!(&key.index, Index::KeyExpr { root, .. } if *root == var)
        });
        fields.indexed_narrowing_stamps.retain(|key, _| {
            key.receiver != var
                && !matches!(&key.index, Index::KeyExpr { root, .. } if *root == var)
        });
        fields
            .method_chain_narrowings
            .retain(|key, _| key.receiver != var);
        fields
            .method_chain_narrowing_stamps
            .retain(|key, _| key.receiver != var);
        if fields.declaration_sourced.sourced.remove(&var).is_some() {
            fields.declaration_sourced_stamp = WriteStamp::next();
        }
        if fields.published_constant_sourced.remove(&var).is_some() {
            fields.published_constant_sourced_stamp = WriteStamp::next();
        }
        if fields.ivar_origins.remove(&name).is_some() {
            fields.ivar_origins_stamp = WriteStamp::next();
        }
        if fields.optimistic_ivars.remove(&name).is_some() {
            fields.optimistic_ivars_stamp = WriteStamp::next();
        }
        fields
            .bot_guard_classes
            .remove(&BotGuardKey::Guard(GuardKey::Ivar(name.clone())));
        if let Some(pre_guard) = pre_guard {
            if !fields.guard_records.contains_key(&GuardKey::Ivar(name.clone())) {
                fields
                    .guard_records
                    .insert(GuardKey::Ivar(name.clone()), pre_guard);
                fields.guard_records_stamp = WriteStamp::next();
                fields
                    .guard_record_stamps
                    .insert(GuardKey::Ivar(name.clone()), WriteStamp::next());
            }
        }
        fields.ivars.insert(name.clone(), ty);
        fields.ivar_stamps.insert(name, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_cvar` / `Scope#with_global` for the variable kinds whose
    /// writes the narrowing analyser threads. A global write drops any guard
    /// record for the same variable; a guard edge uses `with_guarded_global`.
    pub(crate) fn with_cvar(&self, name: &str, ty: TypeId) -> Self {
        let mut fields = (*self.fields).clone();
        let name: Name = name.into();
        fields.cvars.insert(name.clone(), ty);
        fields.cvar_stamps.insert(name, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn with_global(&self, name: &str, ty: TypeId) -> Self {
        let mut fields = (*self.fields).clone();
        let name: Name = name.into();
        if fields
            .declaration_sourced
            .sourced
            .remove(&Var::Global(name.clone()))
            .is_some()
        {
            fields.declaration_sourced_stamp = WriteStamp::next();
        }
        if fields
            .guard_records
            .remove(&GuardKey::Global(name.clone()))
            .is_some()
        {
            fields.guard_records_stamp = WriteStamp::next();
            fields.guard_record_stamps.remove(&GuardKey::Global(name.clone()));
        }
        fields
            .bot_guard_classes
            .remove(&BotGuardKey::Guard(GuardKey::Global(name.clone())));
        fields.globals.insert(name.clone(), ty);
        fields.global_stamps.insert(name, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#optimistic_origin` (scope.rb:397): the mark recorded on a call
    /// node. The table is shared across every clone of the scope lineage.
    pub(crate) fn optimistic_origin(&self, node: NodeId) -> Option<OptimisticCause> {
        self.fields.advisory.optimistic_origins.borrow().get(&node).copied()
    }

    /// `Scope#record_optimistic_origin` (scope.rb:512).
    pub(crate) fn record_optimistic_origin(&self, node: NodeId, cause: OptimisticCause) {
        self.fields
            .advisory
            .optimistic_origins
            .borrow_mut()
            .insert(node, cause);
        *self
            .fields
            .advisory
            .optimistic_origins_stamp
            .borrow_mut() = WriteStamp::next();
    }

    /// `Scope#optimistic_local` / `optimistic_ivar` (scope.rb:535–536).
    pub(crate) fn optimistic_local(&self, name: &str) -> Option<OptimisticCause> {
        bound_cause(self.fields.optimistic_locals.get(name))
    }

    pub(crate) fn optimistic_ivar(&self, name: &str) -> Option<OptimisticCause> {
        bound_cause(self.fields.optimistic_ivars.get(name))
    }

    /// `Scope#optimistic_local_miss` / `optimistic_ivar_miss`
    /// (scope.rb:542–543): the recorded miss answer, None for UNKNOWN_MISS.
    pub(crate) fn optimistic_local_miss(&self, name: &str) -> Option<TypeId> {
        bound_miss(self.fields.optimistic_locals.get(name))
    }

    pub(crate) fn optimistic_ivar_miss(&self, name: &str) -> Option<TypeId> {
        bound_miss(self.fields.optimistic_ivars.get(name))
    }

    /// `Scope#with_optimistic_local` (scope.rb:547).
    pub(crate) fn with_optimistic_local(
        &self,
        name: &str,
        cause: Option<OptimisticCause>,
        miss: Option<TypeId>,
    ) -> Self {
        let Some(cause) = cause else {
            return self.clone();
        };
        let mark = bound_mark(cause, miss);
        let mut fields = (*self.fields).clone();
        fields.optimistic_locals.insert(name.into(), mark);
        fields.optimistic_locals_stamp = WriteStamp::next();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_optimistic_ivar` (scope.rb:554).
    pub(crate) fn with_optimistic_ivar(
        &self,
        name: &str,
        cause: Option<OptimisticCause>,
        miss: Option<TypeId>,
    ) -> Self {
        let Some(cause) = cause else {
            return self.clone();
        };
        let mark = bound_mark(cause, miss);
        let mut fields = (*self.fields).clone();
        fields.optimistic_ivars.insert(name.into(), mark);
        fields.optimistic_ivars_stamp = WriteStamp::next();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#forget_globals` for one global (`scope.rb:1337`). Unlike a
    /// write this only removes the binding: the frame-special machinery
    /// (`$!`/`$@`/`$?`/`$_`) uses it to model a slot that is not observable
    /// in the frame being entered, not an assignment to it.
    pub(crate) fn without_global(&self, name: &str) -> Self {
        if !self.fields.globals.contains_key(name) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.globals.remove(name);
        fields.global_stamps.remove(name);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#forget_error_info`: `$!` and `$@` are not visible outside the
    /// rescue frame that bound them.
    pub(crate) fn forget_error_info(&self) -> Self {
        self.without_global("$!").without_global("$@")
    }

    /// `Scope#forget_last_status`: `$?` is not visible across a thread or
    /// exception frame boundary.
    pub(crate) fn forget_last_status(&self) -> Self {
        self.without_global("$?")
    }

    /// `Scope#forget_last_line` (`scope.rb:1301`).
    pub(crate) fn forget_last_line(&self) -> Self {
        self.without_global("$_")
    }

    /// `Scope#last_line_bound?` (`scope.rb:1315`): the gate on every scan
    /// that decides whether to forget `$_`.
    pub(crate) fn last_line_bound(&self) -> bool {
        self.fields.globals.contains_key("$_")
    }

    /// `Scope#match_globals_bound?` (`scope.rb:1291`): true when any
    /// match-data global holds a binding — the gate on every scan that
    /// decides whether to forget them.
    pub(crate) fn match_globals_bound(&self) -> bool {
        self.fields
            .globals
            .keys()
            .any(|name| is_match_data_global(name))
    }

    /// `Scope#forget_match_globals` (`scope.rb:1269`): drop every match-data
    /// global (`$~`, `$&`, the pre/post-match and last-paren
    /// back-references, and the numbered groups — matched by NAME, not
    /// listed: `$10` and above are the same slot as `$1`..`$9`, issue
    /// #1384). Always safe — only drops facts.
    pub(crate) fn forget_match_globals(&self) -> Self {
        if !self.match_globals_bound() {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.globals.retain(|name, _| !is_match_data_global(name));
        fields
            .global_stamps
            .retain(|name, _| !is_match_data_global(name));
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#untyped_match_globals` (`scope.rb:1279`): every bound
    /// match-data global rebound to `Dynamic[top]`, an unbound one left
    /// alone — the view a `define_method` body enters with.
    pub(crate) fn untyped_match_globals(&self, types: &mut Interner) -> Self {
        if !self.match_globals_bound() {
            return self.clone();
        }
        let untyped = types.untyped();
        let mut fields = (*self.fields).clone();
        let stamped: Vec<Name> = fields
            .globals
            .keys()
            .filter(|name| is_match_data_global(name))
            .cloned()
            .collect();
        for name in stamped {
            fields.globals.insert(name.clone(), untyped);
            fields.global_stamps.insert(name, WriteStamp::next());
        }
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#untyped_error_info` (`scope.rb:1333`): the `$!`/`$@` half of
    /// the definer-body entry.
    pub(crate) fn untyped_error_info(&self, types: &mut Interner) -> Self {
        self.rebind_globals_to(&["$!", "$@"], types)
    }

    /// `Scope#untyped_last_status` (`scope.rb:1339`): the `$?` half.
    pub(crate) fn untyped_last_status(&self, types: &mut Interner) -> Self {
        self.rebind_globals_to(&["$?"], types)
    }

    fn rebind_globals_to(&self, names: &[&str], types: &mut Interner) -> Self {
        if !names
            .iter()
            .any(|name| self.fields.globals.contains_key(*name))
        {
            return self.clone();
        }
        let untyped = types.untyped();
        let mut fields = (*self.fields).clone();
        for name in names {
            let key: Name = (*name).into();
            if fields.globals.contains_key(&key) {
                fields.globals.insert(key.clone(), untyped);
                fields.global_stamps.insert(key, WriteStamp::next());
            }
        }
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_match_frame` (`scope.rb:1359`): stamp the frame `body`
    /// runs in on a method, class or file body's entry scope. Every scope
    /// derived from it, a block's included, runs in that frame.
    pub(crate) fn with_match_frame(&self, frame: std::rc::Rc<MatchFrame>) -> Self {
        let mut fields = (*self.fields).clone();
        fields.match_frame = Some(frame);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// The stamped frame (`Scope#match_frame`), for the evaluator's scans.
    pub(crate) fn match_frame(&self) -> Option<&MatchFrame> {
        self.fields.match_frame.as_deref()
    }

    /// `Scope#match_rebinding_closure?` (`scope.rb:1365`): this scope's
    /// frame makes a closure that may rebind its match globals whenever it
    /// is invoked. False where no body stamped a frame.
    pub(crate) fn match_rebinding_closure(&self, ast: &rigor_parse::LoweredAst) -> bool {
        self.fields
            .match_frame
            .as_ref()
            .is_some_and(|frame| frame.matching_closure(ast))
    }

    /// `Scope#last_line_closure?` (`scope.rb:1371`).
    pub(crate) fn last_line_closure(&self, ast: &rigor_parse::LoweredAst) -> bool {
        self.fields
            .match_frame
            .as_ref()
            .is_some_and(|frame| frame.last_line_closure(ast))
    }

    /// `Scope#untyped_last_line` (`scope.rb:1308`): keep the binding but
    /// erase its precise value, as a control-transfer path through `ensure`
    /// does for `$_`.
    pub(crate) fn untyped_last_line(&self, types: &mut Interner) -> Self {
        if self.global("$_").is_none() {
            return self.clone();
        }
        // `with_global` is a write transition and drops guard provenance for
        // the slot. That is the closest port analogue of the reference's
        // rebuild, and `$_` carries no guard record in practice.
        self.with_global("$_", types.untyped())
    }

    /// `Scope#without_ivar_guard` (`scope.rb:1114`): a write of a guarded
    /// ivar ends the guard's pre-narrowing record while keeping the write's
    /// ordinary binding transition.
    pub(crate) fn without_ivar_guard(&self, name: &str) -> Self {
        let key = GuardKey::Ivar(name.into());
        if !self.fields.guard_records.contains_key(&key) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.guard_records.remove(&key);
        fields.guard_record_stamps.remove(&key);
        fields.guard_records_stamp = WriteStamp::next();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#entering_opaque_block` (scope.rb:753): a block whose `self`
    /// the yielding call may rebind enters with the opaque mark; the raise
    /// edge's ivar abstention reads it.
    pub(crate) fn entering_opaque_block(&self) -> Self {
        if self.fields.opaque_block_self {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.opaque_block_self = true;
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#opaque_block_self?` (field read by `RaiseSources::Collector#silent?`).
    pub(crate) fn opaque_block_self(&self) -> bool {
        self.fields.opaque_block_self
    }

    /// The scope's `self_type`, compared by value at the raise edge
    /// (`RaiseSources::Collector#silent?`).
    pub(crate) fn self_type(&self) -> Option<TypeId> {
        self.fields.self_type
    }

    /// Scope object identity (`Scope#equal?`): the fields table is the shared
    /// handle every unchanged clone carries.
    pub(crate) fn same_object(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.fields, &other.fields)
    }

    /// `Scope#without_constant_narrowing` (`scope.rb:1252`): drop one
    /// constant narrowing, its guard record and its bot-guard class.
    pub(crate) fn without_constant_narrowing(&self, key: &str) -> Self {
        let name: Name = key.into();
        if !self.fields.constant_narrowings.contains_key(&name) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.constant_narrowings.remove(&name);
        fields.constant_narrowing_stamps.remove(&name);
        let guard = GuardKey::Constant(name.clone());
        if fields.guard_records.remove(&guard).is_some() {
            fields.guard_records_stamp = WriteStamp::next();
            fields.guard_record_stamps.remove(&guard);
        }
        fields
            .bot_guard_classes
            .remove(&BotGuardKey::Guard(GuardKey::Constant(name)));
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// Drop one method-chain narrowing entry (used by `keep_raised_chains`).
    pub(crate) fn without_method_chain_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
    ) -> Self {
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        if !self.fields.method_chain_narrowings.contains_key(&key) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.method_chain_narrowings.remove(&key);
        fields.method_chain_narrowing_stamps.remove(&key);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// Whether any global/constant/ivar guard narrowing is still recorded
    /// (`Scope#guard_narrowed?`).
    pub(crate) fn guard_narrowed(&self) -> bool {
        !self.fields.guard_records.is_empty()
    }

    /// `Scope#forget_guard_narrowings` (`scope.rb:1187`): past code that may
    /// rebind the guarded object, each narrowed slot reads as the union of
    /// its narrowed type and the pre-guard binding, and the guard record is
    /// gone.
    pub(crate) fn forget_guard_narrowings(&self, types: &mut Interner) -> Self {
        if self.fields.guard_records.is_empty() {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        let records: Vec<(GuardKey, TypeId)> = fields
            .guard_records
            .iter()
            .map(|(key, &pre_guard)| (key.clone(), pre_guard))
            .collect();
        for (key, pre_guard) in records {
            match key {
                GuardKey::Global(name) => {
                    if let Some(&current) = fields.globals.get(&name) {
                        let joined = rigor_types::Algebra::union(types, &[pre_guard, current]);
                        fields.globals.insert(name.clone(), joined);
                        fields.global_stamps.insert(name, WriteStamp::next());
                    }
                }
                GuardKey::Constant(name) => {
                    if let Some(&current) = fields.constant_narrowings.get(&name) {
                        let joined = rigor_types::Algebra::union(types, &[pre_guard, current]);
                        fields.constant_narrowings.insert(name.clone(), joined);
                        fields.constant_narrowing_stamps.insert(name, WriteStamp::next());
                    }
                }
                GuardKey::Ivar(name) => {
                    if let Some(&current) = fields.ivars.get(&name) {
                        let joined = rigor_types::Algebra::union(types, &[pre_guard, current]);
                        fields.ivars.insert(name.clone(), joined);
                        fields.ivar_stamps.insert(name, WriteStamp::next());
                    }
                }
            }
        }
        fields.guard_records.clear();
        fields.guard_record_stamps.clear();
        fields.guard_records_stamp = WriteStamp::next();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_guarded_global`. `record: false` is the frame-local special
    /// case (`$_`, `$~`, `$!`, `$@`), whose own machinery forgets the binding.
    pub(crate) fn with_guarded_global(
        &self,
        name: &str,
        ty: TypeId,
        pre_guard: TypeId,
        record: bool,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        let name: Name = name.into();
        if fields
            .declaration_sourced
            .sourced
            .remove(&Var::Global(name.clone()))
            .is_some()
        {
            fields.declaration_sourced_stamp = WriteStamp::next();
        }
        let key = GuardKey::Global(name.clone());
        if record {
            if !fields.guard_records.contains_key(&key) {
                fields.guard_records.insert(key.clone(), pre_guard);
                fields.guard_records_stamp = WriteStamp::next();
                fields.guard_record_stamps.insert(key.clone(), WriteStamp::next());
            }
        } else if fields.guard_records.remove(&key).is_some() {
            fields.guard_records_stamp = WriteStamp::next();
            fields.guard_record_stamps.remove(&key);
        }
        fields
            .bot_guard_classes
            .remove(&BotGuardKey::Guard(key));
        fields.globals.insert(name.clone(), ty);
        fields.global_stamps.insert(name, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_constant_narrowing`, keyed by the reference's spelling key
    /// (a rooted path keeps its leading `::`).
    pub(crate) fn with_constant_narrowing(&self, key: &str, ty: TypeId, pre_guard: TypeId) -> Self {
        let mut fields = (*self.fields).clone();
        let key: Name = key.into();
        let guard = GuardKey::Constant(key.clone());
        if !fields.guard_records.contains_key(&guard) {
            fields.guard_records.insert(guard.clone(), pre_guard);
            fields.guard_records_stamp = WriteStamp::next();
            fields.guard_record_stamps.insert(guard.clone(), WriteStamp::next());
        }
        fields
            .bot_guard_classes
            .remove(&BotGuardKey::Guard(guard));
        fields.constant_narrowings.insert(key.clone(), ty);
        fields.constant_narrowing_stamps.insert(key, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_bot_guard_classes`: remember which class guard left this
    /// slot Bot, evidence later unreachable-clause logic reads.
    pub(crate) fn with_bot_guard_classes(
        &self,
        kind: BotGuardSubject,
        name: &str,
        class_names: &[String],
    ) -> Self {
        let mut fields = (*self.fields).clone();
        let key = kind.key(name);
        let classes = class_names.iter().map(|name| Name::from(name.as_str())).collect();
        fields.bot_guard_classes.insert(key, classes);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn has_local_bot_guard(&self, name: &str) -> bool {
        self.fields
            .bot_guard_classes
            .contains_key(&BotGuardKey::Local(name.into()))
    }

    pub(crate) fn class_narrowing(&self, name: &str) -> Option<&str> {
        self.fields.class_narrowings.get(name).map(|name| name.as_ref())
    }

    pub(crate) fn class_assertion(&self, name: &str) -> Option<&str> {
        self.fields.class_assertions.get(name).map(|name| name.as_ref())
    }

    pub(crate) fn with_class_assertion(&self, name: &str, class_name: &str) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .class_assertions
            .insert(name.into(), class_name.into());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn without_class_assertions(&self) -> Self {
        if self.fields.class_assertions.is_empty() {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.class_assertions.clear();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn chain_class_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
    ) -> Option<&str> {
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        self.fields.chain_class_narrowings.get(&key).map(|name| name.as_ref())
    }

    pub(crate) fn with_chain_class_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
        class_name: &str,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        fields.chain_class_narrowings.insert(
            ChainKey {
                receiver: receiver_kind.var(receiver_name),
                method: method_name.into(),
            },
            class_name.into(),
        );
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn chain_class_origin(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
    ) -> Option<NodeId> {
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        self.fields.chain_class_origins.get(&key).copied()
    }

    pub(crate) fn with_chain_class_narrowing_origin(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
        origin: NodeId,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        fields.chain_class_origins.insert(
            ChainKey {
                receiver: receiver_kind.var(receiver_name),
                method: method_name.into(),
            },
            origin,
        );
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn chain_class_guard(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
    ) -> Option<NodeId> {
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        self.fields.chain_class_guards.get(&key).copied()
    }

    pub(crate) fn with_chain_class_guard(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
        origin: NodeId,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        fields.chain_class_guards.insert(
            ChainKey {
                receiver: receiver_kind.var(receiver_name),
                method: method_name.into(),
            },
            origin,
        );
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn has_chain_class_narrowing_rooted_at_local(&self, name: &str) -> bool {
        self.fields
            .chain_class_narrowings
            .keys()
            .any(|key| matches!(&key.receiver, Var::Local(local) if local.as_ref() == name))
    }

    pub(crate) fn without_chain_class_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
    ) -> Self {
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        if !self.fields.chain_class_narrowings.contains_key(&key)
            && !self.fields.chain_class_origins.contains_key(&key)
        {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.chain_class_narrowings.remove(&key);
        fields.chain_class_origins.remove(&key);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn without_chain_class_narrowings_for(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
    ) -> Self {
        let receiver = receiver_kind.var(receiver_name);
        if !self
            .fields
            .chain_class_narrowings
            .keys()
            .any(|key| key.receiver == receiver)
        {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields
            .chain_class_narrowings
            .retain(|key, _| key.receiver != receiver);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn class_narrowing_origins(&self, name: &str) -> Option<&HashSet<NodeId>> {
        self.fields.class_narrowing_origins.get(name)
    }

    pub(crate) fn with_class_narrowing(
        &self,
        name: &str,
        class_name: &str,
        origin: NodeId,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .class_narrowings
            .insert(name.into(), class_name.into());
        let mut origins = HashSet::new();
        origins.insert(origin);
        fields.class_narrowing_origins.insert(name.into(), origins);
        fields.widened_class_guards.remove(name);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// A mutation drops only the `Narrowed` class fact (legacy
    /// `kill_cenv_narrowed`); `Bot` and `Widened` have no carrier to widen.
    /// Legacy block/loop/begin boundary: `Narrowed` locals and every chain
    /// fact do not cross; `Bot` and `Widened` survive (they suppress on both
    /// sides of the boundary).
    pub(crate) fn without_chain_class_narrowings_rooted_at_local(&self, name: &str) -> Self {
        let has = self
            .fields
            .chain_class_narrowings
            .keys()
            .any(|key| matches!(&key.receiver, Var::Local(local) if local.as_ref() == name));
        if !has {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields
            .chain_class_narrowings
            .retain(|key, _| !matches!(&key.receiver, Var::Local(local) if local.as_ref() == name));
        fields
            .chain_class_origins
            .retain(|key, _| !matches!(&key.receiver, Var::Local(local) if local.as_ref() == name));
        fields
            .chain_class_guards
            .retain(|key, _| !matches!(&key.receiver, Var::Local(local) if local.as_ref() == name));
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// Keep only class facts that existed identically in `entry`: a Logical
    /// expression or a `case` arm never lets a newly minted fact escape.
    pub(crate) fn retain_class_facts_from(&self, entry: &Self) -> Self {
        let mut fields = (*self.fields).clone();
        fields.class_narrowings.retain(|name, class| {
            entry.fields.class_narrowings.get(name) == Some(class)
        });
        fields.class_narrowing_origins.retain(|name, origins| {
            entry.fields.class_narrowing_origins.get(name) == Some(origins)
        });
        fields.chain_class_narrowings.retain(|key, class| {
            entry.fields.chain_class_narrowings.get(key) == Some(class)
        });
        fields.chain_class_origins.retain(|key, origin| {
            entry.fields.chain_class_origins.get(key) == Some(origin)
        });
        fields.chain_class_guards.retain(|key, origin| {
            entry.fields.chain_class_guards.get(key) == Some(origin)
        });
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn without_narrowed_class_facts_and_chains(&self) -> Self {
        if self.fields.class_narrowings.is_empty()
            && self.fields.class_narrowing_origins.is_empty()
            && self.fields.chain_class_narrowings.is_empty()
            && self.fields.chain_class_origins.is_empty()
        {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.class_narrowings.clear();
        fields.class_narrowing_origins.clear();
        fields.chain_class_narrowings.clear();
        fields.chain_class_origins.clear();
        fields.chain_class_guards.clear();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn without_local_class_fact(&self, name: &str) -> Self {
        let mut fields = (*self.fields).clone();
        fields.class_narrowings.remove(name);
        fields.class_narrowing_origins.remove(name);
        fields.widened_class_guards.remove(name);
        fields.bot_guard_classes.remove(&BotGuardKey::Local(name.into()));
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn without_narrowed_class_fact(&self, name: &str) -> Self {
        if !self.fields.class_narrowings.contains_key(name) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.class_narrowings.remove(name);
        fields.class_narrowing_origins.remove(name);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn preserve_class_narrowing(&self, name: &str, class_name: &str) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .class_narrowings
            .insert(name.into(), class_name.into());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn restore_class_narrowing_preserved(
        &self,
        name: &str,
        class_name: &str,
        prior_origins: Option<&HashSet<NodeId>>,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .class_narrowings
            .insert(name.into(), class_name.into());
        if let Some(origins) = prior_origins {
            fields.class_narrowing_origins.insert(name.into(), origins.clone());
        }
        fields.widened_class_guards.remove(name);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn restore_class_narrowing(
        &self,
        name: &str,
        class_name: &str,
        origin: NodeId,
        prior_origins: Option<&HashSet<NodeId>>,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        fields
            .class_narrowings
            .insert(name.into(), class_name.into());
        let mut origins = prior_origins.cloned().unwrap_or_default();
        origins.insert(origin);
        fields.class_narrowing_origins.insert(name.into(), origins);
        fields.widened_class_guards.remove(name);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// Copy the legacy-only class/collection fact fields from `source` onto
    /// this reference-selected scope. The ADR-0047 evaluator owns the
    /// reference fields; these bridge fields feed only the S14 snapshot
    /// readers and must not perturb `locals` or the other reference fields.
    pub(crate) fn with_legacy_fact_fields_from(&self, source: &Self) -> Self {
        let mut fields = (*self.fields).clone();
        fields.collection_classes = source
            .fields
            .collection_classes
            .iter()
            .filter(|(name, _)| {
                source.fields.locals.get(*name) == self.fields.locals.get(*name)
            })
            .map(|(name, class)| (name.clone(), *class))
            .collect();
        fields.class_narrowings = source.fields.class_narrowings.clone();
        fields.class_narrowing_origins = source.fields.class_narrowing_origins.clone();
        fields.class_assertions = source.fields.class_assertions.clone();
        fields.chain_class_narrowings = source.fields.chain_class_narrowings.clone();
        fields.chain_class_origins = source.fields.chain_class_origins.clone();
        fields.chain_class_guards = source.fields.chain_class_guards.clone();
        fields.widened_class_guards = source.fields.widened_class_guards.clone();
        fields.bot_guard_classes = source.fields.bot_guard_classes.clone();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn with_guard_evidence_from(&self, source: &Self) -> Self {
        let mut fields = (*self.fields).clone();
        fields.bot_guard_classes = source.fields.bot_guard_classes.clone();
        fields.class_narrowings = source.fields.class_narrowings.clone();
        fields.class_narrowing_origins = source.fields.class_narrowing_origins.clone();
        fields.widened_class_guards = source.fields.widened_class_guards.clone();
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn class_guard_widened(&self, name: &str) -> bool {
        self.fields.widened_class_guards.contains(name)
    }

    pub(crate) fn with_widened_class_guard(&self, name: &str) -> Self {
        let mut fields = (*self.fields).clone();
        fields.class_narrowings.remove(name);
        fields.widened_class_guards.insert(name.into());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_method_chain_narrowing` for a stable single-hop chain.
    pub(crate) fn with_method_chain_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        method_name: &str,
        ty: TypeId,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        let key = ChainKey {
            receiver: receiver_kind.var(receiver_name),
            method: method_name.into(),
        };
        fields.method_chain_narrowings.insert(key.clone(), ty);
        fields
            .method_chain_narrowing_stamps
            .insert(key, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#without_method_chain_narrowings_for`: forget every chain fact
    /// rooted at one local/ivar after a direct intervening call against it.
    pub(crate) fn without_method_chain_narrowings_for(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
    ) -> Self {
        let receiver = receiver_kind.var(receiver_name);
        if !self
            .fields
            .method_chain_narrowings
            .keys()
            .any(|key| key.receiver == receiver)
        {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields
            .method_chain_narrowings
            .retain(|key, _| key.receiver != receiver);
        fields
            .method_chain_narrowing_stamps
            .retain(|key, _| key.receiver != receiver);
        fields
            .chain_class_narrowings
            .retain(|key, _| key.receiver != receiver);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#with_indexed_narrowing` (scope.rb:2552): record the stored
    /// value of `receiver[key] ||= v`.
    pub(crate) fn with_indexed_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        key: &Scalar,
        ty: TypeId,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        let key = IndexedKey::new(receiver_kind, receiver_name, key);
        fields.indexed_narrowings.insert(key.clone(), ty);
        fields
            .indexed_narrowing_stamps
            .insert(key, WriteStamp::next());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#without_indexed_narrowing` (`indexed_narrowing.rb:161` via
    /// `widen_mutated_slot`): forget the one slot an element mutator
    /// (`h[:a] << 2`) or an overwriting `[]=` widened past what the record
    /// still claims. Always-safe — only forgets.
    pub(crate) fn without_indexed_narrowing(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
        key: &Scalar,
    ) -> Self {
        let lookup = IndexedKey::new(receiver_kind, receiver_name, key);
        if !self.fields.indexed_narrowings.contains_key(&lookup) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.indexed_narrowings.remove(&lookup);
        fields.indexed_narrowing_stamps.remove(&lookup);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `IndexedNarrowing.invalidate_chain_after_call`: forget every slot
    /// fact rooted at a receiver whose writer may mutate its collection shape.
    pub(crate) fn without_indexed_narrowings_for(
        &self,
        receiver_kind: ChainReceiverKind,
        receiver_name: &str,
    ) -> Self {
        let receiver = receiver_kind.var(receiver_name);
        if !self
            .fields
            .indexed_narrowings
            .keys()
            .any(|key| key.receiver == receiver)
        {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields
            .indexed_narrowings
            .retain(|key, _| key.receiver != receiver);
        fields
            .indexed_narrowing_stamps
            .retain(|key, _| key.receiver != receiver);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// Write this scope's indexed records into a flat [`TypeEnv`] under the
    /// synthetic keys the legacy readers already understand. `type_env` uses
    /// the unfiltered form; `check_env_at` splices only the roots the
    /// evaluator modeled.
    pub(crate) fn materialize_indexed_narrowings(&self, env: &mut crate::TypeEnv) {
        for (key, &ty) in self.fields.indexed_narrowings.iter() {
            if let Some(flat) = key.flat_env_key() {
                env.insert(Rc::from(flat.as_str()), ty);
            }
        }
    }

    /// [`Self::materialize_indexed_narrowings`] for one stable root (a local
    /// name, or an ivar name carrying its sigil).
    pub(crate) fn materialize_indexed_narrowings_for(
        &self,
        receiver_name: &str,
        env: &mut crate::TypeEnv,
    ) {
        for (key, &ty) in self.fields.indexed_narrowings.iter() {
            if key.root_name() == Some(receiver_name) {
                if let Some(flat) = key.flat_env_key() {
                    env.insert(Rc::from(flat.as_str()), ty);
                }
            }
        }
    }

    /// ADR-0038's decline bit. S4 sets it when evaluation reaches a construct
    /// outside the straight-line/branch core rather than inventing its edges.
    pub(crate) fn with_declined(&self) -> Self {
        let mut fields = (*self.fields).clone();
        fields.declined = true;
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub fn declined(&self) -> bool {
        self.fields.declined
    }

    /// Whether this local's binding/refinement may be missing an unmodelled
    /// effect. Unlike `declined`, this is intentionally per-local: a bare
    /// method call elsewhere cannot rebind a Ruby local, so it must not poison
    /// every bare-local read that follows it.
    pub fn local_declined(&self, name: &str) -> bool {
        self.fields.declined_locals.contains(name)
    }

    /// Mark one local as unsupported for dependent bare-local readers.
    pub(crate) fn with_declined_local(&self, name: &str) -> Self {
        if self.local_declined(name) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.declined_locals.insert(name.into());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// Mark several locals unsupported in one transition. Sigilled non-local
    /// names are ignored: this metadata answers only for bare locals.
    /// Clear the per-local poison bit for a name the evaluator has now
    /// modelled exactly (the loop content join replaces the S11c placeholder
    /// that poisoned a content-mutated local's binding).
    pub(crate) fn without_declined_local(&self, name: &str) -> Self {
        if !self.fields.declined_locals.contains(name) {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.declined_locals.remove(name);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    pub(crate) fn with_declined_locals<I, S>(&self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut fields = (*self.fields).clone();
        let before = fields.declined_locals.len();
        for name in names {
            let name = name.as_ref();
            if !name.starts_with('@') && !name.starts_with('$') {
                fields.declined_locals.insert(name.into());
            }
        }
        if fields.declined_locals.len() == before {
            return self.clone();
        }
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(fields),
        }
    }

    /// `Scope#join` (scope.rb:2646). Only binding keys on both edges survive.
    pub(crate) fn join(&self, other: &Self, types: &mut Interner) -> Self {
        self.assert_same_unit(other, types);
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(self.fields.build_joined_scope(&other.fields, types)),
        }
    }

    /// `StatementEvaluator#join_with_nil_injection` (statement_evaluator.rb:9755).
    /// Augment *only* locals, through the same invalidations as a local write.
    pub(crate) fn join_with_nil_injection(&self, other: &Self, types: &mut Interner) -> Self {
        self.assert_same_unit(other, types);
        let left = self
            .fields
            .inject_missing_locals(&other.fields.locals, types.nil());
        let right = other
            .fields
            .inject_missing_locals(&self.fields.locals, types.nil());
        Self {
            interner_uid: self.interner_uid,
            fields: Rc::new(left.build_joined_scope(&right, types)),
        }
    }

    fn assert_same_unit(&self, other: &Self, types: &Interner) {
        assert_eq!(
            self.interner_uid, other.interner_uid,
            "Scope join requires the same evaluation unit"
        );
        assert_eq!(
            self.interner_uid,
            types.uid(),
            "Scope join requires its original interner"
        );
    }
}

impl ScopeFields {
    /// scope.rb:2815. Each field is named explicitly so a new field must be
    /// assigned a join rule, not silently inherited from one edge.
    fn build_joined_scope(&self, other: &Self, types: &mut Interner) -> Self {
        let (ivars, ivar_stamps) = join_bindings(
            &self.ivars,
            &other.ivars,
            &self.ivar_stamps,
            &other.ivar_stamps,
            types,
        );
        let (mut globals, mut global_stamps) = join_bindings(
            &self.globals,
            &other.globals,
            &self.global_stamps,
            &other.global_stamps,
            types,
        );
        // `unbind_split_last_line` (scope.rb:2684).
        if globals.contains_key("$_") && self.globals.get("$_") != other.globals.get("$_") {
            globals.remove("$_");
            global_stamps.remove("$_");
        }
        let (constant_narrowings, constant_narrowing_stamps) = join_bindings(
            &self.constant_narrowings,
            &other.constant_narrowings,
            &self.constant_narrowing_stamps,
            &other.constant_narrowing_stamps,
            types,
        );
        let (locals, local_stamps) = join_bindings(
            &self.locals,
            &other.locals,
            &self.local_stamps,
            &other.local_stamps,
            types,
        );
        let (cvars, cvar_stamps) = join_bindings(
            &self.cvars,
            &other.cvars,
            &self.cvar_stamps,
            &other.cvar_stamps,
            types,
        );
        let (indexed_narrowings, indexed_narrowing_stamps) = join_bindings(
            &self.indexed_narrowings,
            &other.indexed_narrowings,
            &self.indexed_narrowing_stamps,
            &other.indexed_narrowing_stamps,
            types,
        );
        let (method_chain_narrowings, method_chain_narrowing_stamps) = join_bindings(
            &self.method_chain_narrowings,
            &other.method_chain_narrowings,
            &self.method_chain_narrowing_stamps,
            &other.method_chain_narrowing_stamps,
            types,
        );
        let (guard_records, guard_record_stamps) = join_guard_records(
            &self.guard_records,
            &self.guard_record_stamps,
            &other.guard_records,
            &other.guard_record_stamps,
            types,
            |key| match key {
                GuardKey::Ivar(name) => ivars.contains_key(name),
                GuardKey::Global(name) => globals.contains_key(name),
                GuardKey::Constant(name) => constant_narrowings.contains_key(name),
            },
        );
        Self {
            locals,
            ivars,
            cvars,
            globals,
            fact_store: join_facts(&self.fact_store, &other.fact_store),
            self_type: self.self_type.filter(|_| self.self_type == other.self_type),
            indexed_narrowings,
            method_chain_narrowings,
            declaration_sourced: self.declaration_sourced.join(&other.declaration_sourced),
            published_constant_sourced: union_set(
                &self.published_constant_sourced,
                &other.published_constant_sourced,
            ),
            struct_fold_safe_locals: intersect_set(
                &self.struct_fold_safe_locals,
                &other.struct_fold_safe_locals,
            ),
            opaque_block_self: self.opaque_block_self || other.opaque_block_self,
            block_self_unknown: self.block_self_unknown.join(other.block_self_unknown),
            singleton_class_body: self.singleton_class_body || other.singleton_class_body,
            lexical_nesting: self.lexical_nesting.clone(),
            advisory: Rc::clone(&self.advisory),
            local_origins: self
                .local_origins
                .clone()
                .union(other.local_origins.clone()),
            ivar_origins: self.ivar_origins.clone().union(other.ivar_origins.clone()),
            optimistic_locals: join_optimistic_marks(
                &self.optimistic_locals,
                &other.optimistic_locals,
            ),
            optimistic_ivars: join_optimistic_marks(
                &self.optimistic_ivars,
                &other.optimistic_ivars,
            ),
            construction_facts: join_construction_facts(
                &self.construction_facts,
                &other.construction_facts,
            ),
            collection_classes: intersect_map(
                &self.collection_classes,
                &other.collection_classes,
                |left, right| (left == right).then_some(*left),
            ),
            repeated_or_writes: union_set(&self.repeated_or_writes, &other.repeated_or_writes),
            match_frame: self
                .match_frame
                .as_ref()
                .or(other.match_frame.as_ref())
                .cloned(),
            declared_refinements: ordered_union(
                &self.declared_refinements,
                &other.declared_refinements,
            ),
            constant_narrowings,
            guard_records,
            bot_guard_classes: intersect_map(
                &self.bot_guard_classes,
                &other.bot_guard_classes,
                |a, b| Some(ordered_union(a, b)),
            ),
            class_narrowings: intersect_map(
                &self.class_narrowings,
                &other.class_narrowings,
                |a, b| (a == b).then(|| a.clone()),
            ),
            class_assertions: intersect_map(
                &self.class_assertions,
                &other.class_assertions,
                |a, b| (a == b).then(|| a.clone()),
            ),
            chain_class_narrowings: intersect_map(
                &self.chain_class_narrowings,
                &other.chain_class_narrowings,
                |a, b| (a == b).then(|| a.clone()),
            ),
            chain_class_origins: intersect_map(
                &self.chain_class_origins,
                &other.chain_class_origins,
                |a, b| Some(if a <= b { *a } else { *b }),
            ),
            chain_class_guards: intersect_map(
                &self.chain_class_guards,
                &other.chain_class_guards,
                |a, b| Some(if a <= b { *a } else { *b }),
            ),
            class_narrowing_origins: intersect_map(
                &self.class_narrowing_origins,
                &other.class_narrowing_origins,
                |a, b| Some(union_set(a, b)),
            ),
            widened_class_guards: union_set(
                &self.widened_class_guards,
                &other.widened_class_guards,
            ),
            declined: self.declined || other.declined,
            declined_locals: union_set(&self.declined_locals, &other.declined_locals),
            local_stamps,
            ivar_stamps,
            cvar_stamps,
            global_stamps,
            indexed_narrowing_stamps,
            method_chain_narrowing_stamps,
            constant_narrowing_stamps,
            declaration_sourced_stamp: joined_stamp(
                self.declaration_sourced_stamp,
                other.declaration_sourced_stamp,
            ),
            published_constant_sourced_stamp: joined_stamp(
                self.published_constant_sourced_stamp,
                other.published_constant_sourced_stamp,
            ),
            repeated_or_writes_stamp: joined_stamp(
                self.repeated_or_writes_stamp,
                other.repeated_or_writes_stamp,
            ),
            optimistic_locals_stamp: joined_stamp(
                self.optimistic_locals_stamp,
                other.optimistic_locals_stamp,
            ),
            optimistic_ivars_stamp: joined_stamp(
                self.optimistic_ivars_stamp,
                other.optimistic_ivars_stamp,
            ),
            local_origins_stamp: joined_stamp(self.local_origins_stamp, other.local_origins_stamp),
            ivar_origins_stamp: joined_stamp(self.ivar_origins_stamp, other.ivar_origins_stamp),
            guard_records_stamp: joined_stamp(self.guard_records_stamp, other.guard_records_stamp),
            guard_record_stamps,
            construction_facts_stamp: joined_stamp(
                self.construction_facts_stamp,
                other.construction_facts_stamp,
            ),
        }
    }

    fn inject_missing_locals(&self, other: &Bindings, nil: TypeId) -> Self {
        let mut augmented = self.clone();
        if self.locals.ptr_eq(other) {
            return augmented;
        }
        let missing = |name: &Name| !self.locals.contains_key(name) && other.contains_key(name);
        let names: Vec<Name> = other.keys().filter(|name| missing(name)).cloned().collect();
        if names.is_empty() {
            return augmented;
        }
        // with_local / bind_local (scope.rb:577–611). Batch the invalidations
        // rather than scanning the facts and narrowings for each missing name,
        // through the same helper a single local write uses.
        Self::invalidate_rebound_locals(&mut augmented, &missing, &names, false);
        for name in names {
            augmented.locals.insert(name.clone(), nil);
            augmented.local_stamps.insert(name, WriteStamp::next());
        }
        augmented
    }

    /// The invalidating half of `bind_local` (scope.rb:577–611), shared by a
    /// plain local write and nil-injection so the two cannot drift. `missing`
    /// identifies the rebound names in the fact/address tables; `names` is the
    /// same set in first-write order for the name-keyed side tables.
    fn invalidate_rebound_locals(
        fields: &mut Self,
        missing: &dyn Fn(&Name) -> bool,
        names: &[Name],
        keep_marks: bool,
    ) {
        let missing_var = |var: &Var| matches!(var, Var::Local(name) if missing(name));
        fields.fact_store.retain(|fact| {
            !fact
                .targets
                .iter()
                .any(|target| matches!(target, FactTarget::Variable(var) if missing_var(var)))
        });
        fields.indexed_narrowings.retain(|key, _| {
            !missing_var(&key.receiver)
                && !matches!(&key.index, Index::KeyExpr { root, .. } if missing_var(root))
        });
        fields.indexed_narrowing_stamps.retain(|key, _| {
            !missing_var(&key.receiver)
                && !matches!(&key.index, Index::KeyExpr { root, .. } if missing_var(root))
        });
        fields
            .method_chain_narrowings
            .retain(|key, _| !missing_var(&key.receiver));
        fields
            .method_chain_narrowing_stamps
            .retain(|key, _| !missing_var(&key.receiver));
        fields
            .chain_class_narrowings
            .retain(|key, _| !missing_var(&key.receiver));
        fields
            .chain_class_origins
            .retain(|key, _| !missing_var(&key.receiver));
        fields
            .chain_class_guards
            .retain(|key, _| !missing_var(&key.receiver));
        for name in names {
            let local = Var::Local(name.clone());
            if !keep_marks {
                fields
                    .globals
                    .retain(|key, _| !crate::match_facts::is_fact_key_for(key, name));
                fields
                    .global_stamps
                    .retain(|key, _| !crate::match_facts::is_fact_key_for(key, name));
                let had_declaration_mark = fields.declaration_sourced.sourced.contains(&local)
                    || fields.declaration_sourced.gradual_narrowings.contains(name);
                let mut declaration_changed = false;
                declaration_changed |=
                    fields.declaration_sourced.sourced.remove(&local).is_some();
                declaration_changed |=
                    fields.declaration_sourced.gradual_narrowings.remove(name).is_some();
                // scope.rb:3153 — `[:global_copy, name, …]` records sit beside a
                // declaration mark, so they drop only when such a mark was there.
                if had_declaration_mark {
                    declaration_changed |=
                        fields.declaration_sourced.global_copies.remove(name).is_some();
                }
                if declaration_changed {
                    fields.declaration_sourced_stamp = WriteStamp::next();
                }
                if fields.construction_facts.remove(name).is_some() {
                    fields.construction_facts_stamp = WriteStamp::next();
                }
                fields.collection_classes.remove(name);
                if fields.optimistic_locals.remove(name).is_some() {
                    fields.optimistic_locals_stamp = WriteStamp::next();
                }
                // A fresh write can re-establish exact evidence for the new
                // binding. The evaluator re-marks the name when the RHS itself
                // depended on poisoned evidence or the write carrier was only
                // partially modelled. A mutation keeps the poison: same object.
                fields.declined_locals.remove(name);
                fields.class_narrowings.remove(name);
                fields.class_narrowing_origins.remove(name);
                fields.widened_class_guards.remove(name);
                fields.class_assertions.remove(name);
            }
            if fields.published_constant_sourced.remove(&local).is_some() {
                fields.published_constant_sourced_stamp = WriteStamp::next();
            }
            if fields.local_origins.remove(name).is_some() {
                fields.local_origins_stamp = WriteStamp::next();
            }
            fields
                .bot_guard_classes
                .remove(&BotGuardKey::Local(name.clone()));
        }
    }
}

impl DeclarationMarks {
    /// scope.rb:3028–3066. Inferred-param taint unions independently of
    /// ordinary/gradual marks, which intersect. A global copy on only one
    /// path revokes even an otherwise-shared local declaration mark.
    pub(super) fn join(&self, other: &Self) -> Self {
        let mut sourced = intersect_set(&self.sourced, &other.sourced);
        let mut global_copies = HashMap::new();
        for (name, copies) in &self.global_copies {
            let local = Var::Local(name.clone());
            if let Some(theirs) = other.global_copies.get(name) {
                if sourced.contains(&local) {
                    global_copies.insert(name.clone(), ordered_union(copies, theirs));
                }
            } else {
                sourced.remove(&local);
            }
        }
        for name in other
            .global_copies
            .keys()
            .filter(|name| !self.global_copies.contains_key(*name))
        {
            sourced.remove(&Var::Local(name.clone()));
        }
        Self {
            sourced,
            gradual_narrowings: intersect_set(&self.gradual_narrowings, &other.gradual_narrowings),
            inferred_params: union_set(&self.inferred_params, &other.inferred_params),
            global_copies,
        }
    }
}

impl BlockSelfUnknown {
    /// scope.rb:760. Literal `true` outranks either symbolic mark; otherwise
    /// preserve the first truthy mark (not a global ordering of the symbols).
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Known, _) => other,
            _ => self,
        }
    }
}

pub(super) fn union_set<T: Clone + Eq + Hash>(left: &HashSet<T>, right: &HashSet<T>) -> HashSet<T> {
    if left.ptr_eq(right) {
        left.clone()
    } else {
        left.clone().union(right.clone())
    }
}

pub(super) fn intersect_set<T: Clone + Eq + Hash>(left: &HashSet<T>, right: &HashSet<T>) -> HashSet<T> {
    if left.ptr_eq(right) {
        left.clone()
    } else {
        left.clone().intersection(right.clone())
    }
}

pub(super) fn ordered_union<T: Clone + Eq + Hash>(left: &Vector<T>, right: &Vector<T>) -> Vector<T> {
    if left.ptr_eq(right) || right.is_empty() {
        return left.clone();
    }
    if left.is_empty() {
        return right.clone();
    }
    let mut out = left.clone();
    let mut seen: HashSet<&T> = left.iter().collect();
    out.extend(
        right
            .iter()
            .filter(|item| seen.insert(*item).is_none())
            .cloned(),
    );
    out
}

pub(super) fn intersect_map<K: Clone + Eq + Hash, V: Clone>(
    left: &HashMap<K, V>,
    right: &HashMap<K, V>,
    mut on_both: impl FnMut(&V, &V) -> Option<V>,
) -> HashMap<K, V> {
    if left.ptr_eq(right) {
        return left.clone();
    }
    if left.is_empty() || right.is_empty() {
        return HashMap::new();
    }
    left.iter()
        .filter_map(|(key, a)| Some((key.clone(), on_both(a, right.get(key)?)?)))
        .collect()
}

/// scope.rb:2798. Only keys on both edges survive, but their types need not
/// agree. `Type::Combinator.union` does not apply the port's Dynamic algebra.
/// A joined entry keeps its stamp only where both edges hold the identical
/// write; a freshly unioned entry gets a fresh stamp.
fn join_bindings<K: Clone + Eq + Hash>(
    left: &Bindings<K>,
    right: &Bindings<K>,
    left_stamps: &StampMap<K>,
    right_stamps: &StampMap<K>,
    types: &mut Interner,
) -> (Bindings<K>, StampMap<K>) {
    if left.ptr_eq(right) && left_stamps.ptr_eq(right_stamps) {
        return (left.clone(), left_stamps.clone());
    }
    if left.is_empty() || right.is_empty() {
        return (HashMap::new(), HashMap::new());
    }
    let mut joined = HashMap::new();
    let mut stamps = HashMap::new();
    for (key, &a) in left.iter() {
        let Some(&b) = right.get(key) else { continue };
        let ty = union(types, a, b);
        joined.insert(key.clone(), ty);
        let stamp = match (left_stamps.get(key), right_stamps.get(key)) {
            (Some(ls), Some(rs)) if ls == rs && a == b => *ls,
            _ => WriteStamp::next(),
        };
        stamps.insert(key.clone(), stamp);
    }
    (joined, stamps)
}

/// A mark table's join keeps its stamp where both edges hold the same table;
/// a freshly built join table gets a fresh stamp.
pub(super) fn joined_stamp(left: WriteStamp, right: WriteStamp) -> WriteStamp {
    if left == right {
        left
    } else {
        WriteStamp::next()
    }
}

/// fact_store.rb:113. Keep the left order as well as full fact equality.
fn join_facts(left: &Vector<Rc<Fact>>, right: &Vector<Rc<Fact>>) -> Vector<Rc<Fact>> {
    if left.ptr_eq(right) {
        return left.clone();
    }
    left.iter()
        .filter(|fact| right.contains(fact))
        .cloned()
        .collect()
}

/// scope.rb:2666. A missing record adds nothing to the restore type. Drop
/// even a two-sided record when the corresponding joined binding is gone.
pub(super) fn join_guard_records(
    left: &Bindings<GuardKey>,
    left_stamps: &StampMap<GuardKey>,
    right: &Bindings<GuardKey>,
    right_stamps: &StampMap<GuardKey>,
    types: &mut Interner,
    kept: impl Fn(&GuardKey) -> bool,
) -> (Bindings<GuardKey>, StampMap<GuardKey>) {
    let mut joined = left.clone();
    let mut stamps = left_stamps.clone();
    joined.retain(|key, _| kept(key));
    stamps.retain(|key, _| kept(key));
    if !left.ptr_eq(right) {
        for (key, &rhs) in right.iter().filter(|(key, _)| kept(key)) {
            let stamp = match (left.get(key), left_stamps.get(key), right_stamps.get(key)) {
                (Some(&lhs), Some(&ls), Some(&rs)) if lhs == rhs && ls == rs => ls,
                (None, _, Some(&rs)) => rs,
                _ => WriteStamp::next(),
            };
            let ty = joined.get(key).map_or(rhs, |&lhs| union(types, lhs, rhs));
            joined.insert(key.clone(), ty);
            stamps.insert(key.clone(), stamp);
        }
    }
    (joined, stamps)
}

/// scope.rb:2974 and optimistic_origin.rb:85. An identical mark keeps its
/// recorded miss answer; otherwise the stronger cause wins with no answer.
pub(super) fn join_optimistic_marks(
    left: &HashMap<Name, OptimisticMark>,
    right: &HashMap<Name, OptimisticMark>,
) -> HashMap<Name, OptimisticMark> {
    if left.ptr_eq(right) {
        return left.clone();
    }
    left.clone()
        .union_with(right.clone(), |a, b| join_bound_marks(&a, &b))
}

/// scope.rb:2984–3005. Intersect names, then facts, except that `grown`
/// survives if either edge reports it for a name both sides still track.
pub(super) fn join_construction_facts(
    left: &HashMap<Name, HashSet<ConstructionFact>>,
    right: &HashMap<Name, HashSet<ConstructionFact>>,
) -> HashMap<Name, HashSet<ConstructionFact>> {
    intersect_map(left, right, |a, b| {
        let mut common = intersect_set(a, b);
        if a.contains(&ConstructionFact::Grown) || b.contains(&ConstructionFact::Grown) {
            common.insert(ConstructionFact::Grown);
        }
        (!common.is_empty()).then_some(common)
    })
}

/// `Type::Combinator.union` as the evaluator needs it outside this module.
/// Kept as a named wrapper so callers cannot accidentally reach for
/// `Algebra::join`'s Dynamic-spreading semantics instead.
pub(crate) fn combinator_union(types: &mut Interner, left: TypeId, right: TypeId) -> TypeId {
    union(types, left, right)
}

/// combinator.rb:433,838,945. Normalize a member set rather than unifying
/// Dynamic facets. The port does not represent FloatRange, plugin Interface
/// facets, or arithmetic sequences with the reference's private element type.
fn union(types: &mut Interner, left: TypeId, right: TypeId) -> TypeId {
    if left == right {
        return left;
    }
    // Common case: no nesting; avoid copying a flattened set before Algebra::union.
    if !matches!(
        types.get(left),
        Type::Union(_) | Type::Tuple(_) | Type::HashShape(_, _)
    ) && !matches!(
        types.get(right),
        Type::Union(_) | Type::Tuple(_) | Type::HashShape(_, _)
    ) {
        if left == types.top() || right == types.top() {
            return types.top();
        }
        if left == types.bottom() {
            return right;
        }
        if right == types.bottom() {
            return left;
        }
        return Algebra::union(types, &[left, right]);
    }
    let mut members = Vec::new();
    Algebra::flatten_union_members(types, &[left, right], &mut members);
    if members.contains(&types.top()) {
        return types.top();
    }
    members.retain(|&member| member != types.bottom());
    let kept: Vec<_> = members
        .iter()
        .copied()
        .filter(|&member| {
            !matches!(types.get(member), Type::Tuple(_) | Type::HashShape(_, _))
                || !members
                    .iter()
                    .any(|&wider| absorbed(types, member, wider) && !absorbed(types, wider, member))
        })
        .collect();
    Algebra::union(types, &kept)
}

fn absorbed(types: &Interner, narrow: TypeId, wide: TypeId) -> bool {
    if narrow == wide || narrow == types.bottom() || wide == types.top() {
        return true;
    }
    match (types.get(narrow), types.get(wide)) {
        // A union's arms can be covered by different members of a wider union.
        (Type::Union(arms), _) => arms.iter().all(|&arm| absorbed(types, arm, wide)),
        (_, Type::Union(arms)) => arms.iter().any(|&arm| absorbed(types, narrow, arm)),
        (Type::Tuple(a), Type::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| absorbed(types, x, y))
        }
        (Type::HashShape(a, aopen), Type::HashShape(b, bopen)) => {
            aopen == bopen
                && a.len() == b.len()
                && a.iter().all(|x| {
                    b.iter().any(|y| {
                        x.key == y.key
                            && x.optional == y.optional
                            && absorbed(types, x.value, y.value)
                    })
                })
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "scope/tests.rs"]
mod tests;
