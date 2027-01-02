//! The index layer (ADR-0004): declaration discovery, ancestor linearization
//! (with visibility), constant/method resolution, built on the `ruby-rbs`
//! parser behind a rigor-rs-owned trait. Rubydex is an optional accelerator.
//!
//! ## Real RBS-backed index
//!
//! [`CoreIndex::new`] parses a curated set of Ruby's **core** RBS signatures
//! (String, Integer, …) and their ancestors (Object, BasicObject, Kernel,
//! Comparable, Numeric, Enumerable) out of the `rbs` gem's `core/*.rbs`, using
//! the `ruby-rbs` crate as a *parser only* (ADR-0004: we own the index, reuse
//! only the parser). From that parse it builds, per class: the instance-method
//! set, each method's resolved **return type** and **arity envelope**, and the
//! **superclass + included modules** — then flattens an **ancestor chain** so
//! method existence is decided over the full linearization (the zero
//! false-positive keystone).
//!
//! The RBS directory is located via `RIGOR_RBS_CORE_DIR`, else a default mise
//! path. When the directory is absent (CI, other machines), the index falls
//! back to a small *hardcoded* core-method stub so unit tests and downstream
//! crates still work without a Ruby install — it never panics.
//!
// TODO(spec): ADR-0007 vendor + embed the RBS at build time (no runtime path /
// no Ruby dependency): pre-parse the stdlib into an embedded `rigor-vendored`
// form so startup is instant and distribution stays single-binary, Ruby-free.
#![allow(dead_code)]

use std::sync::OnceLock;

use rigor_types::{ClassId, Interner, Scalar, Type, TypeId};

pub mod plugins;
mod gem_sig_census;
mod rbs;

pub use rbs::{
    ClassOrdering, DefinitionBuildFacts, DefinitionBuildFailure, OverloadSignature,
    QuarantinedSignature, RbsConcreteReturn, RbsConstantShape, RbsReturnShape, RbsSource,
    RetainedParamType, UnresolvedTypeDetail,
};
/// The build-time-embedded vendored RBS `(path, contents)` table — sig-gen
/// reads the declared type parameters of a reopened generic class from it.
pub use rbs::EMBEDDED_RBS;
/// The reference's `Environment::DEFAULT_LIBRARIES`: the stdlib libraries
/// every run loads on top of `core/`.
pub use rbs::DEFAULT_LIBRARIES;
pub use rbs::{
    parse_conforms_to, ConformanceFinding, ConformanceKind, RBS_EXTENDED_UNRESOLVED,
    UNSATISFIED_CONFORMANCE,
};
/// Issue #1122: the on-disk spelling Ruby's `Dir.glob` gives a literal root
/// (used by the bundle-`sig/` walk so its discovered dirs match the reference),
/// plus the per-parent `read_dir` memo shared across roots in one pass.
pub use rbs::{ruby_glob_root, GlobRootCache};

/// The core classes this index registers, in a fixed order. The slice index of
/// a name in this array IS its [`ClassId`] (see [`CoreIndex::class_id`]), so the
/// mapping is stable and reversible (ADR-0019: a `Type::Nominal { class }` can
/// be mapped back to its name).
///
// TODO(spec): the real RBS-backed index assigns ClassIds across the full
// ancestor graph (user classes, modules, generics); this fixed core array is
// the carrier for nominal round-tripping in the current slice (ADR-0004). It is
// the surface the inference engine mints `Nominal { class }` ids against, so it
// only lists the concrete value classes a return type can resolve TO.
const CORE_CLASSES: [&str; 25] = [
    "String",
    "Integer",
    "Float",
    "Symbol",
    "Array",
    "Hash",
    "NilClass",
    "TrueClass",
    "FalseClass",
    "Proc",
    // Literal-carrier classes the sig-gen tail typer mints nominals for
    // (rigor-rs#493 item 7). Appended so every earlier ClassId keeps its
    // number; none of these feed `check` witnessing today.
    "Range",
    "Regexp",
    "Rational",
    "Complex",
    // The NON-generic exception classes `rescue [T, …] => e` binds `e` to
    // (rigor-rs#548). A generic one (`KeyError[K, R]`, `NameError[T]`,
    // `FrozenError[T]`) is left out on purpose: the reference prints it
    // elaborated (`KeyError[untyped, untyped]`), so its binding declines.
    "StandardError",
    "TypeError",
    "ArgumentError",
    "RuntimeError",
    "IOError",
    "IndexError",
    "ZeroDivisionError",
    // The match-data class the S11b side-table writer mints nominals for
    // (`Narrowing#regex_match_predicate_scopes`' `$~` binding, read back by
    // `RegexpFolding.fold_last_match`). Appended so every earlier ClassId
    // keeps its number.
    "MatchData",
    // The block-free `Enumerator[...]` return carrier the reference mints for
    // `Range#select` / `#map` / `#each` (rigor-rs#1259). Appended so every
    // earlier ClassId keeps its number.
    "Enumerator",
    // The `Class` nominal `meta_class` mints for `self.class` in an RBS-known
    // module (`Dynamic[Class]`, rigor-rs#1342). Appended so every earlier
    // ClassId keeps its number.
    "Class",
    // The `Module` nominal an RBS `-> Module` return materializes as, so the
    // `rejects_beyond_class_objects?` guard can strip the unparameterised
    // `Class` / `Module` nominal instead of reading a truthy-refined Dynamic
    // (rigor-rs#812). Appended so every earlier ClassId keeps its number.
    "Module",
];

/// A real, RBS-backed core index. For each loaded class it holds the resolved
/// instance-method table (return class + arity), and the flattened ancestor
/// chain used to decide method existence over the full linearization.
///
/// When the core RBS cannot be located, [`per_class`](CoreIndex::data) is built
/// from a hardcoded stub instead (see [`rbs::CoreData::stub`]), so the public
/// API behaves identically — just over fewer methods.
pub struct CoreIndex {
    data: rbs::CoreData,
}

impl Default for CoreIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreIndex {
    /// Build the index: parse the curated core RBS if available, else fall back
    /// to the hardcoded stub. Never panics.
    pub fn new() -> Self {
        Self {
            data: rbs::CoreData::load(),
        }
    }

    /// Build the index with the named config-gated plugins applied (ADR-25, the
    /// first plugin slice). Each id in `enabled` (from `.rigor.yml`'s `plugins:`)
    /// is resolved to a bundled RBS payload via [`plugins::bundled_plugin`]; an
    /// UNKNOWN / unbundled id is silently ignored (never an error), matching the
    /// reference, which simply can't load a gem it doesn't have. Resolved plugins'
    /// RBS is ingested on top of the core surface (see
    /// [`rbs::CoreData::load_with_plugins`]).
    ///
    /// **Gating:** `with_plugins(&[])` is byte-identical to [`Self::new`], so the
    /// default no-config path stays unchanged. The plugin selectors (and the new
    /// chained witnesses they enable) appear ONLY when a plugin is named in config.
    pub fn with_plugins(enabled: &[String]) -> Self {
        Self::for_project(enabled, &[])
    }

    /// Build the index with config-gated plugins AND the project's own `sig/`
    /// RBS ingested on top (ADR-0033, the ADR-0007 project-signature leg). Each
    /// dir in `sig_dirs` (from `.rigor.yml`'s `signature_paths:`, default
    /// `["sig"]`) is folded through the SAME native parser + reopen-union merge
    /// as core + plugin RBS — no Ruby runtime. A project's own classes thereby
    /// join [`Self::knows_class`], so the dispatch rules witness them exactly as
    /// the reference's `rbs_class_known?` gate does.
    ///
    /// **Gating:** `for_project(enabled, &[])` is byte-identical to
    /// [`Self::with_plugins`], and with no `sig/` on disk the ingestion is inert,
    /// so the default no-config path stays unchanged.
    pub fn for_project(enabled: &[String], sig_dirs: &[std::path::PathBuf]) -> Self {
        Self::for_project_parts(enabled, sig_dirs, &[])
    }

    /// [`Self::for_project`] with the rbs-collection gem dirs passed apart
    /// from the `signature_paths:` dirs. Every rule sees both alike; the
    /// `conforms-to` scan (issue #129) stays silent on classes a collection
    /// gem declares first.
    pub fn for_project_parts(
        enabled: &[String],
        sig_dirs: &[std::path::PathBuf],
        collection_dirs: &[std::path::PathBuf],
    ) -> Self {
        Self::for_project_core(enabled, sig_dirs, collection_dirs, None)
    }

    /// [`Self::for_project_parts`] with a validated `core_root:` directory
    /// (upstream v0.4.7, #2517) replacing the embedded core RBS.
    pub fn for_project_core(
        enabled: &[String],
        sig_dirs: &[std::path::PathBuf],
        collection_dirs: &[std::path::PathBuf],
        core_root: Option<&std::path::Path>,
    ) -> Self {
        let resolved: Vec<&'static plugins::BundledPlugin> = enabled
            .iter()
            .filter_map(|id| plugins::bundled_plugin(id))
            .collect();
        Self {
            data: rbs::CoreData::load_for_project_core(
                &resolved,
                sig_dirs,
                collection_dirs,
                core_root,
            ),
        }
    }

    /// [`Self::for_project_core`] with the ADR-72 gem overlays apart from the
    /// `plugins:` entries: an overlay loads RBS only, so when its file stands
    /// down on a generic-arity clash (issue #170) none of the plugin's Ruby
    /// side stays behind it. Unknown ids are ignored, as there.
    pub fn for_project_overlays(
        configured: &[String],
        overlays: &[String],
        sig_dirs: &[std::path::PathBuf],
        collection_dirs: &[std::path::PathBuf],
        core_root: Option<&std::path::Path>,
    ) -> Self {
        Self::for_project_overlays_gated(
            configured,
            overlays,
            sig_dirs,
            collection_dirs,
            core_root,
            true,
        )
    }

    /// [`Self::for_project_overlays`] with the `use`-quarantine gate passed
    /// explicitly: `check` runs it only when the RBS environment is provably
    /// the reference's, so a wildcard namespace a library the port does not
    /// load would resolve is never wrongly quarantined.
    pub fn for_project_overlays_gated(
        configured: &[String],
        overlays: &[String],
        sig_dirs: &[std::path::PathBuf],
        collection_dirs: &[std::path::PathBuf],
        core_root: Option<&std::path::Path>,
        quarantine_uses: bool,
    ) -> Self {
        let resolved: Vec<(&'static plugins::BundledPlugin, bool)> = configured
            .iter()
            .map(|id| (id, true))
            .chain(overlays.iter().map(|id| (id, false)))
            .filter_map(|(id, ruby_side)| plugins::bundled_plugin(id).map(|p| (p, ruby_side)))
            .collect();
        Self {
            data: rbs::CoreData::load_for_project_deferred(
                &resolved,
                sig_dirs,
                collection_dirs,
                core_root,
                quarantine_uses,
            ),
        }
    }

    /// The port's recorded RBS model as `harness/conformance_load_set.rb`
    /// compares it with the reference's default environment (issue #129).
    /// A harness seam, not an API.
    #[doc(hidden)]
    #[must_use]
    pub fn conformance_surface_dump(&self) -> String {
        self.data.conformance_surface_dump()
    }

    /// ADR-26: whether a loaded plugin or ADR-72 overlay declares
    /// `class_name` open (`open_receivers:`) — its surface reaches past any
    /// signature, so `call.undefined-method` and the inherited-signature
    /// checks decline on it. Holds even when the plugin's file stood down.
    pub fn plugin_open_receiver(&self, class_name: &str) -> bool {
        self.data.open_receiver(class_name)
    }

    /// Which RBS signature source backs this index (embedded vendored set, the
    /// `RIGOR_RBS_CORE_DIR` override, or the conservative stub). Surfaced by
    /// `rigor doctor` so the standalone-vs-override coverage state is observable
    /// (audit-R1 / ADR-0007).
    pub fn rbs_source(&self) -> &rbs::RbsSource {
        self.data.source()
    }

    /// Issue #287: the exactly reconstructible `RBS::DefinitionBuilder`
    /// failure tuples, plus the names of project-signature classes whose
    /// failure shape is known but not byte-reconstructible. The CLI uses the
    /// unclassified set as a decline gate, never as reportable coverage.
    pub fn definition_build_facts(&self) -> &DefinitionBuildFacts {
        self.data.definition_build_facts()
    }

    /// Upstream #3837/#3860: the project/collection signature files
    /// quarantined this run (parse list first, then collision/`use` list).
    pub fn quarantined_signatures(&self) -> &[QuarantinedSignature] {
        self.data.quarantined_signatures()
    }

    /// Whether the quarantine list is provably complete — `false` when a
    /// signature file was unreadable, non-UTF-8, held a NUL byte, or carried
    /// the `resolve-type-names` magic comment.
    pub fn quarantine_incomplete(&self) -> bool {
        self.data.quarantine_incomplete()
    }

    /// Issue #129: the `rigor:v1:conforms-to` rows the reference emits for the
    /// project's signature files (`rbs_extended.unsatisfied-conformance` /
    /// `dynamic.rbs-extended.unresolved`), in its order. Empty unless a
    /// project `sig/` carries the directive. The CLI owns the run-level gate
    /// (the reference scans only when `signature_paths:` is configured).
    pub fn conformance_findings(&self) -> Vec<ConformanceFinding> {
        self.data.conformance_findings()
    }

    /// The text of a project signature file exactly as the index parsed it
    /// (issue #129: conformance rows are positioned against these bytes).
    pub fn conformance_source(&self, file: &str) -> Option<&str> {
        self.data.conformance_source(file)
    }

    /// How many distinct classes the loaded RBS surface registered — a coarse
    /// coverage signal reported by `rigor doctor`.
    pub fn class_count(&self) -> usize {
        self.data.class_count()
    }

    /// The `(total, project_sig)` class-declaration counts the `check`
    /// run-stats summary reports (`env.class_decls` partitioned by whether the
    /// primary declaration's source lives under `signature_paths:`). See
    /// [`rbs::CoreData::class_decl_count`] (rigor-rs#502).
    pub fn class_decl_counts(&self) -> (usize, usize) {
        (
            self.data.class_decl_count(),
            self.data.project_sig_class_decl_count(),
        )
    }

    /// Whether `class_name` is one this index models at all. The rule must stay
    /// silent on classes outside the loaded set (ADR-0023: never guess).
    pub fn knows_class(&self, class_name: &str) -> bool {
        self.data.knows_class(class_name)
    }

    /// ADR-0042 Slice 2: whether `qname` (a fully-qualified name like
    /// `"ERB::Util"`) is in the qualified registry — an entry NOT collapsed
    /// onto a shared short key. Used by the typer's `ConstantRead` arm to mint
    /// a `Singleton` for an unambiguous namespaced constant so a class-method
    /// typo on it can be witnessed.
    pub fn knows_qualified_class(&self, qname: &str) -> bool {
        self.data.knows_qualified_class(qname)
    }

    /// Whether `class_name` was INTRODUCED by project-`sig/` ingestion (ADR-0033)
    /// rather than carried by a bundled (core/stdlib/plugin) RBS. The dispatch
    /// rules witness an `X.new` instance-method typo on such a project-authored
    /// class (the reference treats project sig as authoritative) while staying
    /// lenient on a bundled stdlib/gem class (`Pathname.new.typo`). Always
    /// `false` when no `sig/` was ingested, so the default path is unchanged.
    pub fn is_project_sig_class(&self, class_name: &str) -> bool {
        self.data.is_project_sig_class(class_name)
    }

    /// ADR-0042 Slice 4: whether the QUALIFIED name `qname` was introduced by
    /// project `sig/` — the witness gate for a nested project-sig `.new` typo
    /// (`Outer::Inner.new.spni`). See [`rbs::CoreData::is_qualified_project_sig_class`].
    pub fn is_qualified_project_sig_class(&self, qname: &str) -> bool {
        self.data.is_qualified_project_sig_class(qname)
    }

    /// Issue #1522 (upstream #3597) — whether `name` is an RBS interface the
    /// project's own `signature_paths:` files declare, with no bundled,
    /// plugin or collection declaration. See
    /// [`rbs::CoreData::project_authored_interface`].
    pub fn project_authored_interface(&self, name: &str) -> bool {
        self.data.project_authored_interface(name)
    }

    /// The flattened method names an RBS interface requires, or `None` when
    /// unknown / unbuildable. Used by the interface-argument rule.
    pub fn interface_methods(&self, name: &str) -> Option<&[&'static str]> {
        self.data.interface_methods(name)
    }

    /// upstream #2438 — `open_project_singleton?`'s member-less arm
    /// (`RbsLoader#memberless_project_class?`): every declaration of the
    /// qualified `qname` is the project's own `sig/` decl AND none declares
    /// a surface member (method, attribute, alias or mixin). A member-less
    /// class leaves its singleton surface to whatever the source declares,
    /// so `call.undefined-method` pairs this with the source-side
    /// `open_source_class?` port before witnessing `C.typo` on a project-sig
    /// class.
    pub fn memberless_project_class(&self, qname: &str) -> bool {
        self.data.memberless_project_class(qname)
    }

    /// The written superclass a member-less project declaration records —
    /// the `open_tail?` half of the reference's `open_source_class?`,
    /// consulted for the last class of the source chain when that chain
    /// wrote no superclass of its own.
    pub fn memberless_project_superclass(&self, qname: &str) -> Option<&'static str> {
        self.data.memberless_project_superclass(qname)
    }

    /// Whether `class_name` was declared at GENUINE top level (empty namespace)
    /// in the loaded RBS — a conservative companion to [`CoreIndex::knows_class`].
    ///
    /// `knows_class` is true for any short name in the index, INCLUDING a name
    /// that only exists because a namespaced/nested decl (`class Process::Status`)
    /// was registered by its short key (`"Status"`). That made a project class
    /// sharing the short name falsely resolve to the namespaced stdlib class and
    /// inherit its (lacking) class-method surface ⇒ false positive. This method
    /// returns `true` ONLY for names with a genuine top-level declaration, so a
    /// caller can refuse to treat an ambiguous short name as a known top-level
    /// class. Instance-method behavior and `knows_class` are unchanged (additive).
    pub fn knows_toplevel_class(&self, class_name: &str) -> bool {
        self.data.knows_toplevel_class(class_name)
    }

    /// Whether `class_name` is known to define an instance `method`, walking the
    /// **full flattened ancestor chain** (the class + supers + included
    /// modules). A method counts as present if ANY ancestor defines it.
    ///
    /// Zero-false-positive contract (the keystone of this slice): if the
    /// ancestor chain is not *fully loaded* (some ancestor is missing from the
    /// curated set), this returns `true` — "unknown ⇒ assume present" — so the
    /// undefined-method rule stays silent rather than risk a false positive.
    /// Absence is only ever witnessed (returns `false`) when every ancestor in
    /// the chain is loaded and none defines the method.
    ///
    /// Returns `false` for an entirely unknown class too — callers MUST gate on
    /// [`CoreIndex::knows_class`] first (they do).
    pub fn class_has_method(&self, class_name: &str, method: &str) -> bool {
        self.data.class_has_method(class_name, method)
    }

    /// ADR-0042 Slice 3: instance-method existence over the ISOLATED qualified
    /// entry (project `Status`'s own surface, NOT the short-key merge with
    /// stdlib `Process::Status`). Differs from [`Self::class_has_method`] ONLY
    /// when the name collides with a NESTED same-leaf class (toplevel-vs-toplevel
    /// collisions still merge identically). Used by the source-range project-sig
    /// witness so a shadow class does not silently inherit the stdlib surface.
    pub fn qualified_class_has_method(&self, class_name: &str, method: &str) -> bool {
        self.data.qualified_class_has_method(class_name, method)
    }

    /// Whether the class OBJECT `class_name` responds to a singleton (class)
    /// `method` — e.g. `Time.now`, `Array.new`. The singleton surface is the
    /// class's own + inherited `def self.x` methods (up the superclass chain)
    /// UNION the instance methods of `Class`/`Module`/`Object`/`Kernel`/
    /// `BasicObject` (the class object is an instance of `Class`).
    ///
    /// Same zero-false-positive contract as [`CoreIndex::class_has_method`]:
    /// returns `true` ("assume present ⇒ stay silent") unless the FULL singleton
    /// surface is loaded and known to lack the method. An unknown class, an
    /// incomplete superclass chain, or any missing base class ⇒ `true`. Absence
    /// (`false`, witnessable) is only returned when the whole surface is known —
    /// this is what lets the analyzer flag e.g. `Time.current` (an ActiveSupport
    /// extension absent from core `Time`'s singleton surface).
    pub fn class_has_singleton_method(&self, class_name: &str, method: &str) -> bool {
        self.data.class_has_singleton_method(class_name, method)
    }

    /// rigor-rs#1320 / #1347: whether the receiver's own instance definition
    /// failed to build on the reference. See
    /// [`rbs::CoreData::instance_receiver_failed`].
    pub fn instance_receiver_failed(&self, class_name: &str) -> bool {
        self.data.instance_receiver_failed(class_name)
    }

    /// rigor-rs#1347: whether the receiver's own singleton definition failed
    /// to build on the reference (its own failure or the Class/Module base
    /// instance definition it builds on). See
    /// [`rbs::CoreData::singleton_receiver_failed`].
    pub fn singleton_receiver_failed(&self, class_name: &str) -> bool {
        self.data.singleton_receiver_failed(class_name)
    }

    /// Whether `class_name`'s OWN RBS entry declares `method` as a singleton
    /// method (`def self.x`), no ancestor walk — the reference's
    /// `rbs_declared_on_class?` on the `:singleton` definition. See
    /// [`rbs::CoreData::singleton_declared_own`].
    pub fn singleton_declared_own(&self, class_name: &str, method: &str) -> bool {
        self.data.singleton_declared_own(class_name, method)
    }

    /// rigor-rs#288: whether `class_name`'s OWN RBS entry declares the
    /// instance method `method`, no ancestor walk. See
    /// [`rbs::CoreData::instance_declared_own`].
    pub fn instance_declared_own(&self, class_name: &str, method: &str) -> bool {
        self.data.instance_declared_own(class_name, method)
    }

    /// The subtyping relation of two RBS-known class names — a faithful port of
    /// the reference `Environment#class_ordering`. See
    /// [`rbs::CoreData::class_ordering`]. Read by `call.raise-non-exception`.
    pub fn class_ordering(&self, lhs: &str, rhs: &str) -> ClassOrdering {
        self.data.class_ordering(lhs, rhs)
    }

    /// Whether `class_name` was declared as an RBS `module` (not a `class`) — the
    /// analogue of the reference `Environment#rbs_module?`. See
    /// [`rbs::CoreData::is_module`]. Read by `call.raise-non-exception`.
    pub fn is_module(&self, class_name: &str) -> bool {
        self.data.is_module(class_name)
    }

    /// Whether `class_name` is a module declaration, preferring its qualified
    /// entry when one exists (rigor-rs#1378).
    pub fn receiver_is_module(&self, class_name: &str) -> bool {
        self.data.receiver_is_module(class_name)
    }

    /// The first declarer of `method` on `class_name`'s singleton surface,
    /// and whether it returns `bot` on every overload — the
    /// `branch_terminates?` Bot half for a `<Const>.m` tail
    /// (`Process.exit` ⇒ `Kernel#exit`, rigor-rs#1011). See
    /// [`rbs::CoreData::singleton_member_bot_definer`].
    pub fn singleton_member_bot_definer(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        self.data.singleton_member_bot_definer(class_name, method)
    }

    /// Whether `qname` (spelled as the QUALIFIED registry files it) was declared
    /// as an RBS `module` — the faithful shape of the reference
    /// `Environment#rbs_module?`, which looks the parsed name up exactly. See
    /// [`rbs::CoreData::is_qualified_module`]. Read by `call.undefined-method`'s
    /// unenumerable-receiver decline (upstream #739).
    pub fn is_qualified_module(&self, qname: &str) -> bool {
        self.data.is_qualified_module(qname)
    }

    /// Upstream v0.5.1 (#3769) — whether `qname` is declared by Ruby core or a
    /// stdlib library (the vendored `core/` + `stdlib/` files). See
    /// [`rbs::CoreData::core_or_stdlib_class`].
    pub fn core_or_stdlib_class(&self, qname: &str) -> bool {
        self.data.core_or_stdlib_class(qname)
    }

    /// **Sig-gen only — NOT a diagnostic predicate.** Whether the flattened
    /// ancestor chain of `class` is fully loaded. See
    /// [`rbs::CoreData::chain_complete`].
    pub fn chain_complete(&self, class: &str) -> bool {
        self.data.chain_complete(class)
    }

    /// **Sig-gen only — NOT a diagnostic predicate.** Precise three-valued
    /// declared instance-return lookup (`None` = not declared on a complete
    /// chain; `Some(None)` = declared/incomplete-chain but return unresolvable;
    /// `Some(Some(c))` = declared, returns `c`). See
    /// [`rbs::CoreData::declared_instance_return`].
    pub fn declared_instance_return(&self, class: &str, method: &str) -> Option<Option<&'static str>> {
        self.data.declared_instance_return(class, method)
    }

    /// **Sig-gen only — NOT a diagnostic predicate.** The singleton counterpart
    /// of [`Self::declared_instance_return`]. See
    /// [`rbs::CoreData::declared_singleton_return`].
    pub fn declared_singleton_return(&self, class: &str, method: &str) -> Option<Option<&'static str>> {
        self.data.declared_singleton_return(class, method)
    }

    /// Enumerate every PUBLIC INSTANCE method callable on `class_name` over its
    /// ancestor chain (own + inherited + module + aliases), sorted + deduped.
    /// Empty for an unknown class. Advisory (no completeness gate) — for LSP
    /// completion (§12). Private methods are excluded (LSP v4); see
    /// [`rbs::CoreData::instance_method_names`].
    pub fn instance_method_names(&self, class_name: &str) -> Vec<&'static str> {
        self.data.instance_method_names(class_name)
    }

    /// Enumerate every SINGLETON (class-object) method callable on `class_name`
    /// (own/inherited `def self.x`, extended-module instance methods, singleton
    /// aliases, and the `Class`/`Module`/`Object`/`Kernel`/`BasicObject` instance
    /// surface). Sorted + deduped, empty for an unknown class. Advisory — for LSP
    /// completion on a `Singleton` receiver (§12).
    pub fn singleton_method_names(&self, class_name: &str) -> Vec<&'static str> {
        self.data.singleton_method_names(class_name)
    }

    /// The immediate child namespaces of the fully-qualified `parent_fqn`, as
    /// `(leaf name, is_module)` pairs. Advisory — for LSP `Foo::|` constant
    /// completion (LSP v4). See [`rbs::CoreData::namespace_children`].
    pub fn namespace_children(&self, parent_fqn: &str) -> Vec<(&'static str, bool)> {
        self.data.namespace_children(parent_fqn)
    }

    /// The RETURN class name of a core method, resolved over the receiver class's
    /// flattened ancestor chain — the **instance** counterpart of the free
    /// [`method_return`], reading THIS index's data so a config-gated plugin's
    /// reopened return (e.g. `String#squish -> String` from
    /// `activesupport-core-ext`) is visible. The free function reads the
    /// plugin-unaware process-global; the analysis pipeline must use this method
    /// so chained typing on a plugin selector witnesses correctly (ADR-25).
    pub fn method_return(&self, class: &str, method: &str) -> Option<&'static str> {
        self.data.method_return(class, method)
    }

    /// See [`rbs::CoreData::method_implicitly_returns_nil`].
    pub fn method_implicitly_returns_nil(&self, class: &str, method: &str) -> bool {
        self.data.method_implicitly_returns_nil(class, method)
    }

    /// The RETURN class of the CLASS method `class.method` — the singleton
    /// counterpart of [`Self::method_return`], plugin-aware for the same reason.
    /// Diagnostic-grade (all-overloads-agree, see
    /// [`rbs::CoreData::singleton_method_return`]): lets `Date.today` type
    /// `Date` so a chained AS-method typo witnesses (M2-GO slice 4).
    pub fn singleton_method_return(&self, class: &str, method: &str) -> Option<&'static str> {
        self.data.singleton_method_return(class, method)
    }

    /// The structured TUPLE return of `class#method` — the shape
    /// [`Self::method_return`]'s `Option<&'static str>` structurally cannot
    /// carry. `None` for every method whose RBS return is not a tuple, so this is
    /// purely ADDITIVE: no existing return path changes. See
    /// [`rbs::CoreData::method_tuple_return`].
    pub fn method_tuple_return(&self, class: &str, method: &str) -> Option<&[RbsReturnShape]> {
        self.data.method_tuple_return(class, method)
    }

    /// The singleton twin of [`Self::method_tuple_return`] — `Process.wait2`'s
    /// `[Integer, Process::Status]`. See
    /// [`rbs::CoreData::singleton_method_tuple_return`].
    pub fn singleton_method_tuple_return(
        &self,
        class: &str,
        method: &str,
    ) -> Option<&[RbsReturnShape]> {
        self.data.singleton_method_tuple_return(class, method)
    }

    /// Issue #168: the `(return class, nilable)` of `class_name#method` for a
    /// receiver the source index typed — the [`Self::method_return`] answer
    /// with the qualified-preferred routing a project signature's `use`-mapped
    /// / `::`-anchored member names need. See
    /// [`rbs::CoreData::receiver_method_return`].
    pub fn receiver_method_return(
        &self,
        class: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        self.data.receiver_method_return(class, method)
    }

    /// Issue #168: the tuple twin of [`Self::receiver_method_return`], with
    /// element names resolved through the definer's member contexts (an
    /// unresolvable element degrades to `Unknown`, not a whole-tuple decline).
    /// See [`rbs::CoreData::receiver_method_tuple_return`].
    pub fn receiver_method_tuple_return(
        &self,
        class: &str,
        method: &str,
    ) -> Option<Vec<RbsReturnShape>> {
        self.data.receiver_method_tuple_return(class, method)
    }

    /// Issue #168: the singleton twin of [`Self::receiver_method_return`]
    /// (`def self.m` on a project-signature class). See
    /// [`rbs::CoreData::receiver_singleton_method_return`].
    pub fn receiver_singleton_method_return(
        &self,
        class: &str,
        method: &str,
    ) -> Option<&'static str> {
        self.data.receiver_singleton_method_return(class, method)
    }

    /// rigor-rs#450: [`Self::receiver_singleton_method_return`] with the nil
    /// bit — `(return class, nilable)`. See
    /// [`rbs::CoreData::receiver_singleton_method_return_nilable`].
    pub fn receiver_singleton_method_return_nilable(
        &self,
        class: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        self.data.receiver_singleton_method_return_nilable(class, method)
    }

    /// Issue #168: the singleton-tuple twin of
    /// [`Self::receiver_method_tuple_return`]. See
    /// [`rbs::CoreData::receiver_singleton_tuple_return`].
    pub fn receiver_singleton_tuple_return(
        &self,
        class: &str,
        method: &str,
    ) -> Option<Vec<RbsReturnShape>> {
        self.data.receiver_singleton_tuple_return(class, method)
    }

    /// Issue #168: whether `name` is a type the missing-referenced-type pass
    /// SYNTHESIZED — `Dynamic[top]` in the reference, so every diagnostic and
    /// return lookup must decline it. See [`rbs::CoreData::is_synthesized_stub`].
    pub fn is_synthesized_stub(&self, name: &str) -> bool {
        self.data.is_synthesized_stub(name)
    }

    /// Issue #168: whether `qname`'s instance definition could be built by the
    /// reference's `build_instance` (complete ancestor chain, no module where
    /// a superclass belongs, every module self-type declared). See
    /// [`rbs::CoreData::project_sig_chain_ok`].
    pub fn project_sig_chain_ok(&self, qname: &str) -> bool {
        self.data.project_sig_chain_ok(qname)
    }

    /// Issue #168: the class names project `sig/` introduced (qualified and
    /// short) — the set the source registry pre-registers so an RBS return
    /// naming one can mint its `Nominal`. See
    /// [`rbs::CoreData::project_sig_declared_names`].
    pub fn project_sig_declared_names(&self) -> Vec<&'static str> {
        self.data.project_sig_declared_names()
    }

    /// Issue #168: the SYNTHESIZED (module/class) stub names — registered for
    /// `Nominal` identity only; a stub receiver is `Dynamic[top]` in the
    /// reference so it never joins the declaration-only witness set. See
    /// [`rbs::CoreData::synthesized_stub_names`].
    pub fn synthesized_stub_names(&self) -> Vec<&'static str> {
        self.data.synthesized_stub_names()
    }

    /// Every class name reachable as an element of a tuple return in the loaded
    /// RBS — the closed set the source registry pre-registers ids for, so a
    /// `Nominal` can be minted for an RBS-only element class that the analyzed
    /// source never names. See [`rbs::CoreData::tuple_return_class_names`].
    pub fn tuple_return_class_names(&self) -> Vec<&'static str> {
        self.data.tuple_return_class_names()
    }

    /// Whether `class#method`'s author-declared RBS return is `void` (ADR-100;
    /// `static.value-use.void`). First-definer-wins over the ancestor chain.
    pub fn method_return_is_void(&self, class: &str, method: &str) -> bool {
        self.data.method_return_is_void(class, method)
    }

    /// The singleton twin of [`Self::method_return_is_void`].
    pub fn singleton_method_is_void(&self, class: &str, method: &str) -> bool {
        self.data.singleton_method_is_void(class, method)
    }


    /// The RETURN class of a core method **called WITH a block**, over THIS
    /// index's data — the instance counterpart of [`method_return_with_block`],
    /// plugin-aware for the same reason as [`Self::method_return`].
    pub fn method_return_with_block(&self, class: &str, method: &str) -> Option<&'static str> {
        self.data.method_return_with_block(class, method)
    }

    /// The RETURN class of a core method **called WITHOUT a block**, resolved
    /// from the BLOCK-FREE overloads alone — the answer the flat
    /// [`Self::method_return`] loses when a block overload's return diverges
    /// (`String#split: (…) -> Array[String] | (…) { … } -> self`). `None`
    /// everywhere else, so callers use it strictly as an `or_else` fallback.
    /// See [`rbs::CoreData::method_return_block_free`].
    pub fn method_return_block_free(&self, class: &str, method: &str) -> Option<&'static str> {
        self.data.method_return_block_free(class, method)
    }

    /// The singleton twin of [`Self::method_return_block_free`] — `Dir.glob`,
    /// whose block overload returns `nil`.
    pub fn singleton_method_return_block_free(
        &self,
        class: &str,
        method: &str,
    ) -> Option<&'static str> {
        self.data.singleton_method_return_block_free(class, method)
    }

    /// The class an RBS TOP-LEVEL object constant is declared to hold
    /// (`"ENV"` ⇒ `"ENVClass"`, the leaf short key). See
    /// [`rbs::CoreData::object_constant_class`].
    pub fn object_constant_class(&self, name: &str) -> Option<&'static str> {
        self.data.object_constant_class(name)
    }

    /// rigor-rs#878 — the retained RBS declared type of the constant `name`
    /// (qualified, no `::` marker). See [`rbs::CoreData::constant_type`].
    pub fn constant_type(&self, name: &str) -> Option<&RbsConstantShape> {
        self.data.constant_type(name)
    }

    /// rigor-rs#878: every class name a retained constant-declared type can
    /// mint. See [`rbs::CoreData::constant_decl_class_names`].
    pub fn constant_decl_class_names(&self) -> Vec<&'static str> {
        self.data.constant_decl_class_names()
    }

    /// rigor-rs#140 (upstream rigor#1105): `class_name`'s flattened ancestor
    /// names, or `None` when the chain is incomplete. See
    /// [`rbs::CoreData::ancestor_names`].
    pub fn ancestor_names(&self, class_name: &str) -> Option<Vec<&'static str>> {
        self.data.ancestor_names(class_name)
    }

    /// rigor-rs#288: a namespaced class's ancestor chain over the qualified
    /// registry, partial when a link does not resolve. See
    /// [`rbs::CoreData::qualified_ancestor_names`].
    pub fn qualified_ancestor_names(&self, qname: &str) -> Vec<&'static str> {
        self.data.qualified_ancestor_names(qname)
    }

    /// Whether `qname`'s qualified instance ancestor chain resolves completely
    /// (rigor-rs#1400). See [`rbs::CoreData::qualified_chain_complete`].
    pub fn qualified_chain_complete(&self, qname: &str) -> bool {
        self.data.qualified_chain_complete(qname)
    }

    /// ADR-17 `pre_eval:` — the owners a class object's method lookup walks.
    /// See [`rbs::CoreData::singleton_ancestor_owners`].
    pub fn singleton_ancestor_owners(&self, class_name: &str) -> Option<Vec<(&'static str, bool)>> {
        self.data.singleton_ancestor_owners(class_name)
    }

    /// rigor-rs#140 (upstream rigor#1105): the first ancestor that DIRECTLY
    /// declares `method` (its own `methods` or `aliases` table) — the resolved
    /// declaration's owner. See [`rbs::CoreData::declaring_ancestor`].
    pub fn declaring_ancestor(&self, class_name: &str, method: &str) -> Option<&'static str> {
        self.data.declaring_ancestor(class_name, method)
    }

    /// See [`rbs::CoreData::instance_declaration`].
    pub fn instance_declaration(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        self.data.instance_declaration(class_name, method)
    }

    /// Issue #3541 — true when `class_name`'s instance method `method` is
    /// declared whole by signatures outside the rbs gem's `core/`/`stdlib/`
    /// and Rigor's core overlay. See
    /// [`rbs::CoreData::instance_method_declared_outside_core`].
    pub fn instance_method_declared_outside_core(&self, class_name: &str, method: &str) -> bool {
        self.data
            .instance_method_declared_outside_core(class_name, method)
    }

    /// Issue #3541 — the receiver floor's cached ancestor list (the class
    /// itself included); empty for an unknown or unbuildable class. Mirrors
    /// `RbsLoader::ReceiverSurface#instance_ancestor_names`.
    pub fn instance_ancestor_names(&self, class_name: &str) -> Vec<&'static str> {
        self.data.instance_ancestor_names(class_name)
    }

    /// See [`rbs::CoreData::has_project_overload_continuation`].
    pub fn has_project_overload_continuation(&self, class_name: &str, method: &str) -> bool {
        self.data
            .has_project_overload_continuation(class_name, method)
    }

    /// See [`rbs::CoreData::core_nil_answer`].
    pub fn core_nil_answer(&self, class_name: &str, singleton: bool) -> Option<bool> {
        self.data.core_nil_answer(class_name, singleton)
    }

    /// See [`rbs::CoreData::concrete_instance_return`].
    pub fn concrete_instance_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<RbsConcreteReturn> {
        self.data.concrete_instance_return(class_name, method)
    }

    /// See [`rbs::CoreData::concrete_instance_return_for`].
    pub fn concrete_instance_return_for(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
    ) -> Option<RbsConcreteReturn> {
        self.data
            .concrete_instance_return_for(class_name, method, arg_count, has_block)
    }

    /// See [`rbs::CoreData::concrete_instance_return_for_call`].
    pub fn concrete_instance_return_for_call(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
    ) -> Option<RbsConcreteReturn> {
        self.data.concrete_instance_return_for_call(
            class_name,
            method,
            arg_count,
            has_block,
            arg_classes,
        )
    }

    /// See [`rbs::CoreData::concrete_instance_return_for_call_with_receiver_args`].
    pub fn concrete_instance_return_for_call_with_receiver_args(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        receiver_type_args: &[RbsConstantShape],
    ) -> Option<RbsConcreteReturn> {
        self.data
            .concrete_instance_return_for_call_with_receiver_args(
                class_name,
                method,
                arg_count,
                has_block,
                arg_classes,
                receiver_type_args,
            )
    }

    /// See [`rbs::CoreData::concrete_instance_return_for_call_with_receiver_args_and_binding`].
    #[allow(clippy::too_many_arguments)]
    pub fn concrete_instance_return_for_call_with_receiver_args_and_binding(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        receiver_type_args: &[RbsConstantShape],
        arg_binding_permitted: bool,
    ) -> Option<RbsConcreteReturn> {
        self.data
            .concrete_instance_return_for_call_with_receiver_args_and_binding(
                class_name,
                method,
                arg_count,
                has_block,
                arg_classes,
                arg_shapes,
                receiver_type_args,
                arg_binding_permitted,
            )
    }

    /// See [`rbs::CoreData::concrete_singleton_return_for_call_with_receiver_args_and_binding`].
    #[allow(clippy::too_many_arguments)]
    pub fn concrete_singleton_return_for_call_with_receiver_args_and_binding(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        receiver_type_args: &[RbsConstantShape],
        arg_binding_permitted: bool,
    ) -> Option<RbsConcreteReturn> {
        self.data
            .concrete_singleton_return_for_call_with_receiver_args_and_binding(
                class_name,
                method,
                arg_count,
                has_block,
                arg_classes,
                arg_shapes,
                receiver_type_args,
                arg_binding_permitted,
            )
    }

    /// See [`rbs::CoreData::instance_definition_buildable`].
    pub fn instance_definition_buildable(&self, class_name: &str) -> bool {
        self.data.instance_definition_buildable(class_name)
    }

    /// The RETURN class of a core method together with whether the RBS return is
    /// nilable (`Optional`, `String?`) — `(class, nilable)`, or `None` when the
    /// return is not a resolvable concrete class. Used ONLY by
    /// `call.possible-nil-receiver` to mint a `C | nil` carrier from a CERTAIN
    /// nilable RBS return on a KNOWN core receiver; no other rule consumes the
    /// nil bit. See [`crate::rbs::CoreData::method_return_nilable`].
    pub fn method_return_nilable(&self, class: &str, method: &str) -> Option<(&'static str, bool)> {
        self.data.method_return_nilable(class, method)
    }

    /// The arity envelope `(min, max)` of a core method over THIS index's data —
    /// the instance counterpart of [`method_arity`], plugin-aware so a config-
    /// gated plugin's reopened method has its arity checked (ADR-25).
    pub fn method_arity(&self, class: &str, method: &str) -> Option<(usize, Option<usize>)> {
        self.data.method_arity(class, method)
    }

    /// The CLASS-method arity envelope over the merged singleton layers
    /// (rigor-rs#1368). See [`rbs::CoreData::singleton_method_arity`].
    pub fn singleton_method_arity(
        &self,
        class: &str,
        method: &str,
    ) -> Option<(usize, Option<usize>)> {
        self.data.singleton_method_arity(class, method)
    }

    // --- ATM substrate (`call.argument-type-mismatch`, Slice 3) ---------------
    //
    // Thin delegates onto the per-overload argument-compatibility substrate
    // (`rbs::CoreData`, Slices 1-2). The rules crate is the first (and only)
    // consumer; see `check_argument_type_mismatch`.

    /// Per-overload positional shapes of the instance method `class#method`
    /// (per-overload, per-parameter), or `None` if unknown on the ancestor chain.
    pub fn method_overloads(
        &self,
        class: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        self.data.method_overloads(class, method)
    }

    /// Whether the resolved instance method carries the rbs-inline
    /// `%a{rigor:v1:inferred-signature}` annotation. See
    /// [`rbs::CoreData::method_has_inferred_signature`].
    pub fn method_has_inferred_signature(&self, class: &str, method: &str) -> bool {
        self.data.method_has_inferred_signature(class, method)
    }

    /// Whether every overload of `class#method` carries `%a{pure}` (#3807).
    pub fn method_all_overloads_pure(&self, class: &str, method: &str) -> bool {
        self.data.method_all_overloads_pure(class, method)
    }

    /// Per-overload positional shapes of the CLASS method `class.method`, or
    /// `None` if unknown on the singleton superclass chain.
    pub fn singleton_method_overloads(
        &self,
        class: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        self.data.singleton_method_overloads(class, method)
    }

    /// Whether RBS gives `class_name`'s class object a non-universal
    /// `method_missing` — see
    /// [`rbs::CoreData::singleton_missing_hook_declared`].
    pub fn singleton_missing_hook_declared(&self, class_name: &str) -> bool {
        self.data.singleton_missing_hook_declared(class_name)
    }

    /// The truthiness of a retained RBS return shape — see
    /// [`rbs::CoreData::constant_shape_truthiness`].
    pub fn constant_shape_truthiness(&self, shape: &RbsConstantShape) -> Option<bool> {
        self.data.constant_shape_truthiness(shape)
    }

    /// The inherited base-instance method return shape for a class object
    /// (`Class` / `Module` -> `Object` -> `Kernel` -> `BasicObject`) — see
    /// [`rbs::CoreData::singleton_base_method_return_shape`].
    #[allow(clippy::too_many_arguments)]
    pub fn singleton_base_method_return_shape(
        &self,
        class: &str,
        receiver_is_module: bool,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Option<RbsConstantShape> {
        self.data.singleton_base_method_return_shape(
            class,
            receiver_is_module,
            method,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
        )
    }

    /// rigor-rs#817: [`Self::method_overloads`] over the QUALIFIED registry,
    /// for a namespaced receiver (`A::X`). See
    /// [`rbs::CoreData::qualified_method_overloads`].
    pub fn qualified_method_overloads(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        self.data.qualified_method_overloads(qname, method)
    }

    /// rigor-rs#817: [`Self::singleton_method_overloads`] over the QUALIFIED
    /// registry. See [`rbs::CoreData::qualified_singleton_method_overloads`].
    pub fn qualified_singleton_method_overloads(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        self.data.qualified_singleton_method_overloads(qname, method)
    }

    /// Call-shape-aware selection over the merged singleton overloads
    /// (rigor-rs#1368). See
    /// [`rbs::CoreData::select_singleton_overloads_for_call`].
    pub fn select_singleton_overloads_for_call(
        &self,
        qname: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Option<Vec<OverloadSignature>> {
        self.data.select_singleton_overloads_for_call(
            qname,
            method,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
        )
    }

    /// Call-shape-aware selection over the merged instance overloads. See
    /// [`rbs::CoreData::select_instance_overloads_for_call`].
    pub fn select_instance_overloads_for_call(
        &self,
        qname: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Option<Vec<OverloadSignature>> {
        self.data.select_instance_overloads_for_call(
            qname,
            method,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
        )
    }

    /// The declared type-parameter names of `class` in order (`Array` ⇒
    /// `["E"]`, `Hash` ⇒ `["K", "V"]`), or `None` when unknown/non-generic.
    /// Used to instantiate a generic receiver's method-return type variables.
    pub fn class_type_param_names(&self, class: &str) -> Option<&[&'static str]> {
        self.data.class_type_param_names(class)
    }

    /// Whether an RBS parameter type provably admits a `nil` argument
    /// (conservative-true; only a proven rejection returns `false`). The nil
    /// channel of `call.argument-type-mismatch` fires when this is `false`.
    pub fn param_admits_nil(&self, t: &RetainedParamType) -> bool {
        self.data.param_admits_nil(t)
    }

    /// Upstream v0.4.2 (#1662): the RBS-declared type of an instance variable,
    /// own or inherited. See `CoreData::ivar_declared_type`.
    pub fn ivar_declared_type(&self, class_name: &str, ivar: &str) -> Option<RetainedParamType> {
        self.data.ivar_declared_type(class_name, ivar)
    }

    /// Whether an RBS parameter type provably accepts a (non-nil) argument of
    /// class `arg_class` (conservative-true; only a proven rejection returns
    /// `false`). Resolves `type` aliases / interfaces — used by the MULTI-overload
    /// non-nil channel (the single-overload channel gates on a faithful param
    /// first, so alias resolution never over-fires there).
    pub fn param_accepts_arg_class(&self, t: &RetainedParamType, arg_class: &str) -> bool {
        self.data.param_accepts_arg_class(t, arg_class)
    }

    /// [`Self::param_accepts_arg_class`] over a retained constant shape.
    pub fn shape_accepts_arg_class(&self, bound: &RbsConstantShape, arg_class: &str) -> bool {
        self.data.shape_accepts_arg_class(bound, arg_class)
    }

    /// The name-keyed twin of [`Self::param_accepts_arg_class`]'s class head
    /// (rigor-rs#812).
    pub fn param_name_accepts_arg_class(&self, param_name: &str, arg_class: &str) -> bool {
        self.data.param_name_accepts_arg_class(param_name, arg_class)
    }

    /// rigor-rs#775 — the reference `ProvenOverload` `disjoint_param?` leaf:
    /// `param_name` is a declared class proven disjoint from `arg_class`
    /// under BOTH the host-mirror and the RBS-loader orderings. See
    /// [`rbs::CoreData::classes_proven_disjoint`].
    pub fn classes_proven_disjoint(&self, arg_class: &str, param_name: &str) -> bool {
        self.data.classes_proven_disjoint(arg_class, param_name)
    }

    /// The `arg <=> param` ordering the acceptance substrate consults — the
    /// reference `class_subtype_result`. See
    /// [`rbs::CoreData::param_arg_ordering`].
    pub fn param_arg_ordering(&self, arg_class: &str, param_name: &str) -> ClassOrdering {
        self.data.param_arg_ordering(arg_class, param_name)
    }

    /// The right-hand side of a `type` alias, retained one level deep, or
    /// `None` when unknown — for the translated-describe `expected` label
    /// (`call.argument-type-mismatch`, single-overload non-nil channel), which
    /// the reference renders as `param_type.describe(:short)` of the
    /// alias-EXPANDED translation.
    pub fn resolve_type_alias(&self, name: &str) -> Option<&RetainedParamType> {
        self.data.resolve_type_alias(name)
    }

    /// The declared type-parameter names of a `type` alias (`type range[T] =`
    /// ⇒ `["T"]`), or `None` when unknown — the substitution names a generic
    /// alias use site maps its args onto before rendering the expansion.
    pub fn type_alias_params(&self, name: &str) -> Option<&[&'static str]> {
        self.data.type_alias_params(name)
    }

    // --- class registry (name <-> ClassId) -----------------------------------

    /// Intern a core class name to its stable [`ClassId`], if registered. The
    /// id is the position of the name in [`CORE_CLASSES`] (ADR-0019: a
    /// `Type::Nominal { class }` carries this id and is reversible).
    pub fn class_id(&self, class_name: &str) -> Option<ClassId> {
        CORE_CLASSES
            .iter()
            .position(|&c| c == class_name)
            .map(|idx| ClassId(idx as u32))
    }

    /// Resolve a [`ClassId`] back to its core class name, if it names a
    /// registered core class.
    pub fn class_name_for_id(&self, class: ClassId) -> Option<&'static str> {
        CORE_CLASSES.get(class.0 as usize).copied()
    }

    /// Map a concrete [`TypeId`] to its core class name, when known.
    ///
    /// Resolved carriers:
    /// - *value-pinned* `Constant` literals and nominal scalars:
    ///   `Constant["Hello"]` -> `"String"`, `Constant[3]` -> `"Integer"`,
    ///   `nil` -> `"NilClass"`.
    /// - `Type::Nominal { class, .. }` whose `ClassId` names a registered core
    ///   class (ADR-0019) — this is what lets a CHAINED call's result type
    ///   (`s.downcase : String`) resolve so the next `.lenght` can be flagged.
    ///
    /// A `Dynamic`/`top`/unknown carrier returns `None` so the rule stays silent
    /// (ADR-0023 tier-5 fallback).
    pub fn class_name_of(&self, interner: &Interner, ty: TypeId) -> Option<&'static str> {
        match interner.get(ty) {
            Type::Constant(scalar) => Some(scalar_class(scalar)),
            Type::Nominal { class, .. } => self.class_name_for_id(*class),
            // Shaped carriers erase to their nominal container for DISPATCH /
            // witnessing (the reference's RBS erasure): a value-pinned `Tuple`
            // dispatches as `Array`, a `HashShape` as `Hash`, an `IntegerRange`
            // as `Integer`. This keeps `[1, 2].frist` witnessing on Array while
            // the carrier's value-pinned DISPLAY (`[1, 2]`) rides through
            // `describe_named`. Any core-modeled Array/Hash/Integer method stays
            // silent, so this only ever witnesses a genuinely-absent method.
            Type::Tuple(_) => Some("Array"),
            Type::HashShape(_, _) => Some("Hash"),
            Type::IntegerRange { .. } => Some("Integer"),
            Type::FloatRange(_) => Some("Float"),
            // Refinement/difference carriers erase to their base nominal for
            // dispatch and witnessing (the reference's `erase_to_rbs` and
            // ShapeDispatch's base delegation): `decimal-int-string` and
            // `non-empty-string` dispatch as `String` (rigor-rs#696).
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                match interner.get(*base) {
                    Type::Nominal { class, .. } => self.class_name_for_id(*class),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// Process-global index used by the free [`method_return`] / [`method_arity`]
/// functions, which have no `&self` receiver (their call sites in rigor-infer /
/// rigor-rules pass only `(class, method)`). Built once, lazily, from the same
/// real RBS (or stub) as [`CoreIndex::new`].
fn global() -> &'static rbs::CoreData {
    static GLOBAL: OnceLock<rbs::CoreData> = OnceLock::new();
    GLOBAL.get_or_init(rbs::CoreData::load)
}

/// The RETURN class name of a core method, resolved over the receiver class's
/// flattened ancestor chain (first defining ancestor wins).
///
/// Returns `None` when the return type is unknown / not a concrete class this
/// index models — e.g. a `bool` union (`true | false`), a generic element type,
/// `void`, `self`, or a return to a class outside [`CORE_CLASSES`]. The
/// inference engine treats `None` as "degrade to `Dynamic[top]`" rather than
/// guessing (ADR-0008/0023 zero-FP).
///
/// Used by tier-3-ish dispatch so a CHAINED call types correctly: `s.downcase`
/// -> `"String"` lets the next `.lenght` resolve against `String` and flag it.
pub fn method_return(class: &str, method: &str) -> Option<&'static str> {
    global().method_return(class, method)
}

/// The RETURN class name of a core method **called WITH a block**, resolved over
/// the receiver class's flattened ancestor chain — the block-overload return the
/// reference selects (`OverloadSelector` with `block_required: true`). This is
/// what lets a block-bearing call chain type correctly: `arr.map { } -> Array`
/// (so `.frist` on it is witnessed), `h.select { } -> Hash` (so `.keys` is
/// valid and stays silent), `x.tap { } -> x` (the receiver itself).
///
/// Returns `None` when the block form is not precisely modeled — no block
/// overload, or a generic/union/void/nilable/unknown block-overload return. The
/// inference engine treats `None` as "degrade to `Dynamic[top]`" rather than
/// guessing (zero-FP), matching the deferred-then-recovered behavior described
/// in `docs/CURRENT_WORK.md` §4.
pub fn method_return_with_block(class: &str, method: &str) -> Option<&'static str> {
    global().method_return_with_block(class, method)
}

/// The arity envelope `(min, max)` of a core method, resolved over the receiver
/// class's flattened ancestor chain. `min` is the smallest required-positional
/// count across the method's overloads; `max` is `None` (variadic) when any
/// overload takes a positional rest (`*args`), else the largest
/// required+optional count. Returns `None` when the method's arity is not
/// modeled (method unknown on the loaded chain).
pub fn method_arity(class: &str, method: &str) -> Option<(usize, Option<usize>)> {
    global().method_arity(class, method)
}

/// The Ruby core class name for a value-pinned scalar literal.
fn scalar_class(scalar: &Scalar) -> &'static str {
    match scalar {
        Scalar::Int(_) => "Integer",
        Scalar::BigInt(_) => "Integer",
        Scalar::Str(_) | Scalar::BrokenStr(_) => "String",
        Scalar::Sym(_) => "Symbol",
        Scalar::Bool(true) => "TrueClass",
        Scalar::Bool(false) => "FalseClass",
        Scalar::Nil => "NilClass",
        Scalar::Float(_) => "Float",
        Scalar::Range(_) => "Range",
        Scalar::Regexp(_) => "Regexp",
        Scalar::Opaque(o) => o.class,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_types::Type;

    #[test]
    fn with_plugins_activesupport_core_ext_reopens_core_classes() {
        // ADR-25 — config-gated plugin ingest. With the plugin enabled, the
        // ActiveSupport core-extension selectors join the core surface, and their
        // RBS return types drive chained typing. Guarded on the real RBS being
        // loaded (the plugin reopens core classes that must already exist); under
        // the stub fallback the plugin merge is conservative (still zero-FP).
        let idx = CoreIndex::with_plugins(&["activesupport-core-ext".to_string()]);
        if !idx.knows_class("String") {
            return; // stub fallback — nothing to assert.
        }

        // Methods returning a concrete CORE class ⇒ chained witness enabled.
        assert!(idx.class_has_method("String", "squish"));
        assert_eq!(idx.method_return("String", "squish"), Some("String"));
        assert!(idx.class_has_method("String", "underscore"));
        assert_eq!(idx.method_return("String", "underscore"), Some("String"));
        assert!(idx.class_has_method("Hash", "symbolize_keys"));
        assert_eq!(idx.method_return("Hash", "symbolize_keys"), Some("Hash"));

        // Methods returning `untyped` (Duration) ⇒ known (no direct FP) but no
        // concrete return ⇒ chained call stays Dynamic/silent (matches reference).
        assert!(idx.class_has_method("Integer", "minutes"));
        assert_eq!(idx.method_return("Integer", "minutes"), None);

        // Singleton (class-method) extension: `Time.current` becomes known.
        assert!(idx.class_has_singleton_method("Time", "current"));

        // Gem-name alias resolves identically.
        let by_gem = CoreIndex::with_plugins(&["rigor-activesupport-core-ext".to_string()]);
        assert!(by_gem.class_has_method("String", "squish"));
        assert_eq!(by_gem.method_return("String", "squish"), Some("String"));
        assert!(by_gem.class_has_singleton_method("Time", "current"));
    }

    /// Issue #170 — `add_deferred_signatures`: a plugin file declaring a
    /// class at a generic arity another source declared first stands down
    /// whole; equal arity keeps it. A `plugins:` entry keeps its Ruby
    /// side's selectors, an overlay does not; both keep `open_receivers:`.
    #[test]
    fn plugin_file_stands_down_on_generic_arity_clash() {
        let dir = std::env::temp_dir().join(format!("rigor-standdown-{}", std::process::id()));
        let write = |name: &str, rbs: &str| {
            let d = dir.join(name);
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("x.rbs"), rbs).unwrap();
            vec![d]
        };
        let clash = write("clash", "module ActiveSupport\n  class Duration[T]\n  end\nend\n");
        let equal = write("equal", "module ActiveSupport\n  class Duration\n  end\nend\n");
        let id = vec!["activesupport-core-ext".to_string()];
        if !CoreIndex::new().knows_class("String") {
            return; // stub fallback.
        }

        let configured = CoreIndex::for_project_overlays(&id, &[], &clash, &[], None);
        assert!(!configured.class_has_method("String", "squish"));
        assert!(configured.class_has_method("Integer", "minutes"));
        assert!(configured.class_has_method("Hash", "symbolize_keys"));
        assert_eq!(configured.method_arity("Integer", "minutes"), None);
        assert!(configured.plugin_open_receiver("ActiveSupport::Duration"));
        assert!(configured.plugin_open_receiver("::ActiveSupport::Concern"));

        let overlay = CoreIndex::for_project_overlays(&[], &id, &clash, &[], None);
        assert!(!overlay.class_has_method("String", "squish"));
        assert!(!overlay.class_has_method("Integer", "minutes"));
        assert!(overlay.plugin_open_receiver("ActiveSupport::Duration"));

        // A dependency (collection / bundle) declaration counts the same.
        let dep = CoreIndex::for_project_overlays(&[], &id, &[], &clash, None);
        assert!(!dep.class_has_method("String", "squish"));

        for kept in [
            CoreIndex::for_project_overlays(&[], &id, &equal, &[], None),
            CoreIndex::for_project_overlays(&[], &id, &[], &[], None),
        ] {
            assert!(kept.class_has_method("String", "squish"));
        }
        assert!(!CoreIndex::new().plugin_open_receiver("ActiveSupport::Duration"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_plugins_baseline_unchanged() {
        // Gating: `with_plugins(&[])` AND `new()` are byte-identical — the
        // plugin selectors are ABSENT, so the direct calls still witness (the
        // reference, plugin-less, agrees). This is the no-regression keystone.
        let empty = CoreIndex::with_plugins(&[]);
        let plain = CoreIndex::new();
        if !plain.knows_class("String") {
            return; // stub fallback.
        }
        for idx in [&empty, &plain] {
            assert!(!idx.class_has_method("String", "squish"));
            assert_eq!(idx.method_return("String", "squish"), None);
            assert!(!idx.class_has_method("Integer", "minutes"));
            assert!(!idx.class_has_method("Hash", "symbolize_keys"));
            // `Time.current` (AS extension) must be witnessed absent (no plugin).
            assert!(!idx.class_has_singleton_method("Time", "current"));
        }
    }

    #[test]
    fn unknown_plugin_id_is_ignored_not_error() {
        // An unbundled / misspelled plugin id resolves to nothing and is silently
        // dropped — the index is the plain baseline, never an error.
        let idx = CoreIndex::with_plugins(&["not-a-real-plugin".to_string()]);
        if !idx.knows_class("String") {
            return;
        }
        assert!(!idx.class_has_method("String", "squish"));
    }

    #[test]
    fn known_string_methods_resolve() {
        let idx = CoreIndex::new();
        assert!(idx.knows_class("String"));
        // Real RBS: String#length exists; a typo does not.
        assert!(idx.class_has_method("String", "length"));
        assert!(!idx.class_has_method("String", "lenght"));
    }

    #[test]
    fn aliased_methods_resolve() {
        // `alias size length` in string.rbs: `String#size` must be known and
        // inherit `length`'s return type + arity (no false positive on s.size).
        let idx = CoreIndex::new();
        assert!(idx.class_has_method("String", "size"));
        assert_eq!(method_return("String", "size"), Some("Integer"));
        assert_eq!(method_arity("String", "size"), method_arity("String", "length"));
        // A genuine typo of the alias is still witnessed absent.
        assert!(!idx.class_has_method("String", "sizee"));
    }

    #[test]
    fn stdlib_reopen_methods_resolve() {
        // The reference loads core ⊕ DEFAULT_LIBRARIES, so a stdlib reopen like
        // `class Hash ... def to_json: ... -> String` (json.rbs) is in scope.
        // No false positive on `h.to_json`; the return resolves to String.
        // NOTE: requires the RBS stdlib tree; under the stub fallback these are
        // absent and the class stays conservatively silent (still zero-FP).
        let idx = CoreIndex::new();
        if idx.class_has_method("Hash", "to_json") {
            assert_eq!(method_return("Hash", "to_json"), Some("String"));
            assert!(idx.class_has_method("String", "to_json"));
            assert!(idx.class_has_method("Array", "to_json"));
            // `Object#to_yaml` arrives via the yaml⇒psych manifest dependency.
            assert!(idx.class_has_method("Object", "to_yaml"));
            // A typo of the stdlib method is still witnessed absent.
            assert!(!idx.class_has_method("Hash", "to_jsom"));
        }
    }

    #[test]
    fn inherited_methods_resolve() {
        // The keystone: methods inherited from Kernel/Object must count as
        // present (no false positive on `s.frozen?`, `s.tap`, `s.class`).
        let idx = CoreIndex::new();
        for m in ["frozen?", "tap", "class", "is_a?", "inspect"] {
            assert!(
                idx.class_has_method("String", m),
                "inherited method String#{m} should be known"
            );
        }
        // Integer / Float / Symbol see Kernel/Object too.
        assert!(idx.class_has_method("Integer", "frozen?"));
        assert!(idx.class_has_method("Integer", "to_s"));
    }

    #[test]
    fn typos_on_inherited_chain_are_absent() {
        // A genuine typo is still witnessed absent across the WHOLE chain.
        let idx = CoreIndex::new();
        assert!(!idx.class_has_method("Integer", "upcase"));
        assert!(!idx.class_has_method("NilClass", "upcase"));
        assert!(!idx.class_has_method("String", "lenght"));
    }

    #[test]
    fn qualified_module_predicate_answers_for_nested_and_toplevel_names() {
        // Upstream #739's decline is keyed on "is this receiver's class an RBS
        // MODULE", asked of a QUALIFIED name. The short-key map cannot answer it:
        // a nested declaration is filed under its leaf, so `is_module` says
        // `false` for `Digest::Instance` — the exact hole this predicate closes.
        let idx = CoreIndex::new();
        if !idx.knows_class("Comparable") {
            return; // stub fallback: no RBS tree loaded.
        }
        for m in ["Kernel", "Enumerable", "Comparable"] {
            assert!(idx.is_qualified_module(m), "{m} is an RBS module");
        }
        assert!(idx.is_qualified_module("Digest::Instance"));
        assert!(idx.is_qualified_module("::Comparable"), "a `::`-rooted spelling");
        assert!(!idx.is_module("Digest::Instance"), "the short map cannot answer");
        // Classes — including the two generic metaclasses, which is why the rule
        // needs a separate name test for them.
        for c in ["String", "Array", "Class", "Module", "Object"] {
            assert!(!idx.is_qualified_module(c), "{c} is an RBS class");
        }
        assert!(!idx.is_qualified_module("NoSuchThingZzz"));
    }

    #[test]
    fn unknown_class_is_not_known() {
        let idx = CoreIndex::new();
        assert!(!idx.knows_class("MyWidget"));
        // Even a plausible method on an unmodeled class returns false.
        assert!(!idx.class_has_method("MyWidget", "call"));
    }

    #[test]
    fn instance_method_names_enumerate_over_ancestors() {
        let idx = CoreIndex::new();
        let m = idx.instance_method_names("String");
        // Own + inherited + alias names are all present.
        assert!(m.contains(&"upcase"), "own String method");
        assert!(m.contains(&"length"), "String method");
        assert!(m.contains(&"tap"), "inherited from Kernel/Object");
        // Sorted + deduped.
        assert!(m.windows(2).all(|w| w[0] <= w[1]), "sorted");
        assert!(idx.instance_method_names("Integer").contains(&"times"));
        // Unknown class ⇒ empty.
        assert!(idx.instance_method_names("MyWidget").is_empty());
    }

    #[test]
    fn declaring_ancestor_finds_the_owner_of_an_inherited_method() {
        // rigor-rs#140: `tap` is declared on Kernel (`def tap`); `then` reaches
        // the same ancestor through `alias then yield_self`. Both report
        // Kernel as the resolved declaration's owner for `Array`.
        let idx = CoreIndex::new();
        assert_eq!(idx.declaring_ancestor("Array", "tap"), Some("Kernel"));
        assert_eq!(idx.declaring_ancestor("Array", "then"), Some("Kernel"));
        // A directly-declared method answers with the class itself.
        assert_eq!(idx.declaring_ancestor("String", "upcase"), Some("String"));
        // No ancestor declares it ⇒ None; an unknown class declines to None.
        assert_eq!(idx.declaring_ancestor("Array", "frobnicate_xyz"), None);
        assert_eq!(idx.declaring_ancestor("MyWidget", "tap"), None);
    }

    #[test]
    fn singleton_method_names_include_class_methods_and_object_surface() {
        let idx = CoreIndex::new();
        let m = idx.singleton_method_names("Time");
        assert!(m.contains(&"now"), "Time.now class method");
        assert!(m.contains(&"new"), "Time.new via Class instance surface");
        assert!(idx.singleton_method_names("MyWidget").is_empty());
    }

    /// LSP v4: a PRIVATE RBS declaration is not enumerable on an explicit
    /// receiver. Both forms must be honoured — the per-`def` `private def x:`
    /// (`Kernel#respond_to_missing?`) and the bare `private` SECTION modifier
    /// (`BasicObject#method_missing`, everything after `private` in its body).
    #[test]
    fn instance_method_names_exclude_private_declarations() {
        let idx = CoreIndex::new();
        let m = idx.instance_method_names("String");
        assert!(!m.contains(&"respond_to_missing?"), "private def in Kernel");
        assert!(!m.contains(&"method_missing"), "bare `private` section in BasicObject");
        assert!(m.contains(&"upcase"), "public methods are untouched");
    }

    /// The same filter reaches the SINGLETON surface through the "a class object
    /// is an instance of `Class`/`Module`/…" fold: `Module`'s reflection methods
    /// are private instance methods, so `Time.` must not offer `private` /
    /// `refine` / `module_function` — none of which is callable on a receiver.
    #[test]
    fn singleton_method_names_exclude_private_module_surface() {
        let idx = CoreIndex::new();
        let m = idx.singleton_method_names("Time");
        for name in ["private", "public", "refine", "using", "module_function", "included"] {
            assert!(!m.contains(&name), "Module#{name} is private");
        }
        assert!(m.contains(&"name"), "public Module methods still offered");
    }

    /// LSP v4 `Foo::|`: the immediate children of a namespace, with `is_module`
    /// so the popup can render Class vs Module. Grandchildren and unknown
    /// namespaces are excluded.
    #[test]
    fn namespace_children_lists_immediate_children_only() {
        let idx = CoreIndex::new();
        let kids = idx.namespace_children("Process");
        assert!(kids.contains(&("Status", false)), "Process::Status is a class");
        assert!(kids.contains(&("UID", true)), "Process::UID is a module");
        assert!(kids.windows(2).all(|w| w[0].0 <= w[1].0), "sorted");
        // Immediate children only: `Thread::Backtrace::Location` is a
        // GRANDchild of `Thread` and is not writable at a `Thread::|` cursor.
        let thread_kids = idx.namespace_children("Thread");
        assert!(thread_kids.contains(&("Backtrace", false)), "{thread_kids:?}");
        assert!(thread_kids.iter().all(|(n, _)| !n.contains("::")), "{thread_kids:?}");
        assert!(idx.namespace_children("Thread::Backtrace").contains(&("Location", false)));
        // A leaf namespace and an unknown one both yield nothing (the LSP maps
        // an empty set to a null completion, like the reference).
        assert!(idx.namespace_children("Symbol").is_empty());
        assert!(idx.namespace_children("NoSuchNamespace").is_empty());
    }

    #[test]
    fn class_name_of_literal_carriers() {
        let idx = CoreIndex::new();
        let mut i = Interner::new();
        let s = i.intern(Type::Constant(Scalar::Str("Hello".into())));
        let n = i.int(3);
        let nil = i.nil();
        assert_eq!(idx.class_name_of(&i, s), Some("String"));
        assert_eq!(idx.class_name_of(&i, n), Some("Integer"));
        assert_eq!(idx.class_name_of(&i, nil), Some("NilClass"));
    }

    #[test]
    fn class_name_of_dynamic_is_none() {
        let idx = CoreIndex::new();
        let mut i = Interner::new();
        let u = i.untyped();
        assert_eq!(idx.class_name_of(&i, u), None);
    }

    #[test]
    fn class_id_round_trips() {
        let idx = CoreIndex::new();
        for name in ["String", "Integer", "Float", "Symbol", "Array", "Hash"] {
            let id = idx.class_id(name).expect("registered class");
            assert_eq!(idx.class_name_for_id(id), Some(name));
        }
        // Unregistered names have no id.
        assert_eq!(idx.class_id("MyWidget"), None);
    }

    #[test]
    fn class_name_of_resolves_nominal() {
        // A `Type::Nominal { class }` for String resolves back to "String" — the
        // load-bearing behaviour for chained-call result typing.
        let idx = CoreIndex::new();
        let mut i = Interner::new();
        let string_id = idx.class_id("String").unwrap();
        let nominal = i.intern(Type::Nominal {
            class: string_id,
            args: vec![],
        });
        assert_eq!(idx.class_name_of(&i, nominal), Some("String"));
    }

    #[test]
    fn method_return_resolves_self_and_known_classes() {
        // String#upcase -> String, String#length -> Integer (real RBS).
        assert_eq!(method_return("String", "upcase"), Some("String"));
        assert_eq!(method_return("String", "length"), Some("Integer"));
        assert_eq!(method_return("Integer", "to_s"), Some("String"));
        // A typo has no return.
        assert_eq!(method_return("String", "lenght"), None);
    }

    #[test]
    fn block_form_return_resolves_rbs_overload() {
        // The block-overload return types, RBS-derived (the reference's
        // `block_required: true` selection). Guarded on the real RBS tree being
        // loaded — under the stub fallback block returns are unmodeled (None,
        // still zero-FP), so the assertions only run when Enumerable is present.
        let idx = CoreIndex::new();
        if !idx.knows_class("Enumerable") || !idx.class_has_method("Array", "map") {
            return;
        }
        // Enumerable/Array block forms -> Array.
        assert_eq!(method_return_with_block("Array", "map"), Some("Array"));
        assert_eq!(method_return_with_block("Array", "select"), Some("Array"));
        assert_eq!(method_return_with_block("Array", "flat_map"), Some("Array"));
        // Hash block forms: select (alias of filter) -> Hash; reject -> Hash;
        // map -> Array (Enumerable). These are the cases the placeholder regressed.
        assert_eq!(method_return_with_block("Hash", "select"), Some("Hash"));
        assert_eq!(method_return_with_block("Hash", "reject"), Some("Hash"));
        assert_eq!(method_return_with_block("Hash", "map"), Some("Array"));
        // `self`-returning block forms resolve to the RECEIVER's own class.
        assert_eq!(method_return_with_block("Array", "each"), Some("Array"));
        assert_eq!(method_return_with_block("Array", "tap"), Some("Array"));
        assert_eq!(method_return_with_block("String", "tap"), Some("String"));
        assert_eq!(method_return_with_block("Hash", "each"), Some("Hash"));
        // A method with no block overload, or a typo, has no block return.
        assert_eq!(method_return_with_block("String", "lenght"), None);
    }

    #[test]
    fn method_arity_envelopes() {
        // String#include? : (string) -> bool  =>  (1, Some(1)).
        assert_eq!(method_arity("String", "include?"), Some((1, Some(1))));
        // String#gsub has overloads with 1 or 2 required positionals => (1, 2).
        assert_eq!(method_arity("String", "gsub"), Some((1, Some(2))));
        // Nullary length => (0, 0).
        assert_eq!(method_arity("String", "length"), Some((0, Some(0))));
        // A typo has no arity.
        assert_eq!(method_arity("String", "unmodeled_xyz"), None);
    }

    /// The reference's `arity_eligible?` gate: a method with a REQUIRED KEYWORD
    /// in any overload has no arity envelope at all, so `call.wrong-arity` never
    /// fires on it. `Kernel#Integer` carries `(…, exception: bool) -> Integer?`;
    /// its keyword-free sibling `Kernel#Array` does not, and must keep its
    /// envelope — the gate is per-method, not a retreat from the family.
    #[test]
    fn required_keyword_overload_suppresses_the_arity_envelope() {
        // Both are reached on String's chain through Kernel, and BOTH are
        // present: suppressing the envelope must not make the method look
        // absent, or `call.undefined-method` would fire instead.
        assert!(global().class_has_method("String", "Integer"));
        assert!(global().class_has_method("String", "Array"));

        for ineligible in ["Integer", "Float", "Rational", "Complex"] {
            assert_eq!(
                method_arity("String", ineligible),
                None,
                "`Kernel#{ineligible}` has an `exception:` required-keyword overload"
            );
        }
        for eligible in [("Array", 1usize), ("Hash", 1), ("String", 1)] {
            assert_eq!(
                method_arity("String", eligible.0),
                Some((eligible.1, Some(eligible.1))),
                "`Kernel#{}` declares no required keyword",
                eligible.0
            );
        }
    }

    #[test]
    fn singleton_methods_resolve() {
        // Class-method (singleton) resolution. Guarded on the real RBS being
        // loaded: when `Time` and the five base classes are present, the
        // singleton surface is complete and absence is witnessable; under the
        // stub fallback the surface is incomplete and everything stays silent
        // (still zero false positive), so we only assert the live behaviour
        // when the real RBS is in scope.
        let idx = CoreIndex::new();
        let real_rbs = idx.knows_class("Time")
            && idx.knows_class("Class")
            && idx.knows_class("Module")
            && idx.knows_class("Object")
            && idx.knows_class("Kernel")
            && idx.knows_class("BasicObject");

        if real_rbs {
            // Real singleton method: `Time.now` exists.
            assert!(
                idx.class_has_singleton_method("Time", "now"),
                "Time.now is a real singleton method"
            );
            // ActiveSupport extension absent from core `Time`'s singleton
            // surface ⇒ witnessable absent (Time < Object, fully core, complete).
            assert!(
                !idx.class_has_singleton_method("Time", "current"),
                "Time.current (AS extension) must be witnessed absent"
            );
            // Inherited from `Module` instance methods on the class object — the
            // critical no-false-positive case.
            assert!(
                idx.class_has_singleton_method("Time", "name"),
                "Time.name (inherited from Module) must be present"
            );
            // Inherited Kernel instance method on the class object.
            assert!(
                idx.class_has_singleton_method("Time", "tap"),
                "Time.tap (inherited from Kernel) must be present"
            );
            // Array.new is a real singleton method; Array.wrap is AS-only.
            assert!(
                idx.class_has_singleton_method("Array", "new"),
                "Array.new is a real singleton method"
            );
            assert!(
                !idx.class_has_singleton_method("Array", "wrap"),
                "Array.wrap (AS extension) must be witnessed absent"
            );
            // Defect 1: `SecureRandom extend Random::Formatter` makes
            // `SecureRandom.hex` a real class method. The old superclass-only
            // walk missed it ⇒ false positive. Now it is PRESENT (true) — either
            // a resolved extended class method, or (if Random::Formatter is not
            // loaded) the surface is conservatively incomplete ⇒ still true.
            // NEVER false.
            if idx.knows_class("SecureRandom") {
                assert!(
                    idx.class_has_singleton_method("SecureRandom", "hex"),
                    "SecureRandom.hex (via extend Random::Formatter) must NOT be \
                     witnessed absent"
                );
            }
            // An unknown class ⇒ silent (present).
            assert!(idx.class_has_singleton_method("MyWidget", "whatever"));

            // Report the probe results explicitly (visible with --nocapture).
            eprintln!(
                "[singleton probe] Time.now={} Time.current={} Time.name={} \
                 Time.tap={} Array.new={} Array.wrap={}",
                idx.class_has_singleton_method("Time", "now"),
                idx.class_has_singleton_method("Time", "current"),
                idx.class_has_singleton_method("Time", "name"),
                idx.class_has_singleton_method("Time", "tap"),
                idx.class_has_singleton_method("Array", "new"),
                idx.class_has_singleton_method("Array", "wrap"),
            );
        } else {
            // Stub fallback: stay conservative (always present / silent).
            assert!(idx.class_has_singleton_method("Time", "current"));
            assert!(idx.class_has_singleton_method("MyWidget", "whatever"));
        }
    }

    #[test]
    fn extended_singleton_methods_resolve() {
        // Defect 1: a class method that comes from `extend M` (M's instance
        // methods folded onto the class object) must NOT be witnessed absent.
        // `SecureRandom` does `extend Random::Formatter`, so `SecureRandom.hex`,
        // `.uuid`, `.alphanumeric` are real class methods. Guarded on real RBS.
        let idx = CoreIndex::new();
        if idx.knows_class("SecureRandom") {
            for m in ["hex", "uuid", "alphanumeric"] {
                assert!(
                    idx.class_has_singleton_method("SecureRandom", m),
                    "SecureRandom.{m} (via extend Random::Formatter) must be present"
                );
            }
            eprintln!(
                "[extend probe] SecureRandom.hex={} SecureRandom.uuid={} \
                 SecureRandom.bogus_xyz={}",
                idx.class_has_singleton_method("SecureRandom", "hex"),
                idx.class_has_singleton_method("SecureRandom", "uuid"),
                idx.class_has_singleton_method("SecureRandom", "bogus_xyz"),
            );
        }
    }

    #[test]
    fn singleton_aliases_resolve() {
        // A class method defined as a SINGLETON alias must not be witnessed
        // absent: `alias self.pwd self.getwd` (Dir), `alias self.fnmatch?
        // self.fnmatch` (File), `alias self.escape self.shellescape` (Shellwords).
        // These were a 23-FP family. Guarded on real RBS.
        let idx = CoreIndex::new();
        if idx.knows_class("Dir") {
            assert!(idx.class_has_singleton_method("Dir", "pwd"), "Dir.pwd is an alias of getwd");
            assert!(idx.class_has_singleton_method("Dir", "getwd"), "Dir.getwd is the alias target");
        }
        if idx.knows_class("File") {
            assert!(idx.class_has_singleton_method("File", "fnmatch?"), "File.fnmatch? aliases fnmatch");
        }
        if idx.knows_class("Shellwords") {
            for m in ["escape", "split", "join"] {
                assert!(
                    idx.class_has_singleton_method("Shellwords", m),
                    "Shellwords.{m} is a singleton alias of shell{m}"
                );
            }
        }
        // Real-corpus FP audit (algorithms `Regexp.compile`): a singleton alias
        // whose TARGET is a base-class method (`alias self.compile self.new`,
        // where `new` is `Class#new`, not an own `def self.new`) must resolve.
        if idx.knows_class("Regexp") {
            assert!(
                idx.class_has_singleton_method("Regexp", "compile"),
                "Regexp.compile aliases self.new (a Class#new base method)"
            );
        }
    }

    #[test]
    fn knows_toplevel_class_distinguishes_namespaced() {
        // Defect 2: a short name that only ever appears NAMESPACED (e.g.
        // `class Process::Status`, registered by short key "Status") must NOT be
        // treated as a known top-level class — otherwise a project model sharing
        // that short name resolves to the stdlib class and inherits its lacking
        // class-method surface ⇒ false positive.
        let idx = CoreIndex::new();
        if idx.knows_class("Time") {
            // Genuine top-level core classes.
            assert!(idx.knows_toplevel_class("Time"));
            assert!(idx.knows_toplevel_class("Array"));
            // `Status` is in the index (Process::Status, by short key) but is
            // NOT top-level — verified by inspection of the loaded set.
            assert!(
                idx.knows_class("Status"),
                "Status is registered (Process::Status by short key)"
            );
            assert!(
                !idx.knows_toplevel_class("Status"),
                "Process::Status is namespaced-only ⇒ not a top-level class"
            );
            // A name absent from the index entirely is not top-level either.
            assert!(!idx.knows_toplevel_class("MyWidget"));
            eprintln!(
                "[toplevel probe] Time={} Array={} Status(knows)={} \
                 Status(toplevel)={}",
                idx.knows_toplevel_class("Time"),
                idx.knows_toplevel_class("Array"),
                idx.knows_class("Status"),
                idx.knows_toplevel_class("Status"),
            );
        }
    }

    #[test]
    fn class_ordering_and_is_module_over_real_rbs() {
        let idx = CoreIndex::new();
        if !idx.knows_class("Exception") {
            return; // stub fallback — Exception/String absent.
        }
        use ClassOrdering::*;
        // Reflexive equality.
        assert_eq!(idx.class_ordering("String", "String"), Equal);
        // Exception descendants order as subclass.
        assert_eq!(idx.class_ordering("ArgumentError", "Exception"), Subclass);
        assert_eq!(idx.class_ordering("RuntimeError", "Exception"), Subclass);
        // Unrelated fully-known classes are disjoint.
        assert_eq!(idx.class_ordering("Integer", "Exception"), Disjoint);
        assert_eq!(idx.class_ordering("Symbol", "String"), Disjoint);
        // An unloaded class is unknown.
        assert_eq!(idx.class_ordering("NotAClass_xyz", "Exception"), Unknown);
        // The `::` prefix is stripped before comparison.
        assert_eq!(idx.class_ordering("::String", "String"), Equal);
        // Module bit: modules true, classes false.
        assert!(idx.is_module("Comparable"));
        assert!(idx.is_module("Kernel"));
        assert!(!idx.is_module("Class"));
        assert!(!idx.is_module("Object"));
        assert!(!idx.is_module("Exception"));
        assert!(!idx.is_module("NotAClass_xyz"));
    }

    /// The classes the reference USED to fail to build a definition for
    /// (`UNBUILDABLE_DEFINITIONS`, twelve entries through the `v0.3.1` pin).
    /// Upstream `v0.3.2` fixed every collision (#299/#300/#301), so the table is
    /// EMPTY and these classes carry a real surface again: a declared method
    /// resolves, an undeclared one is witnessed absent, and a return type comes
    /// back. This is the recapture side of the pin bump — if the table is ever
    /// re-populated for a future pin, this test is the thing that must flip back.
    #[test]
    fn formerly_unbuildable_definitions_are_fully_surfaced() {
        let idx = CoreIndex::new();
        if !idx.knows_class("BigMath") {
            return; // stub fallback — no stdlib in the index.
        }
        assert!(idx.knows_class("BigMath"));
        assert!(idx.knows_toplevel_class("BigMath"));
        assert!(idx.knows_qualified_class("BigMath"));
        // Real method resolves, typo is witnessed absent.
        assert!(idx.class_has_singleton_method("BigMath", "sqrt"));
        assert!(!idx.class_has_singleton_method("BigMath", "frobnicate"));
        assert!(idx.singleton_method_names("BigMath").contains(&"sqrt"));
        // The namespaced siblings, via the qualified registry.
        assert!(!idx.qualified_class_has_method("Gem::Specification", "frobnicate"));
        assert!(!idx.qualified_class_has_method("Nokogiri::CSS::Parser", "frobnicate"));
        // `Nokogiri::CSS::Parser`'s declared superclass (`Racc::Parser`) now
        // resolves — `data/vendored_gem_sigs/racc/` is vendored with the pin, and
        // without it the whole definition used to collapse.
        assert!(idx.knows_qualified_class("Racc::Parser"));
        assert!(idx.qualified_class_has_method("Nokogiri::CSS::Parser", "do_parse"));
    }

    /// The qualified ancestor closure must reach members an ABSOLUTE nested
    /// declaration contributes. `overlay/rbs_shims/rubygems.rbs` writes
    /// `module ::Kernel; def self?.gem; end` INSIDE `module Gem`; qualifying
    /// that as `Gem::Kernel` hid `gem` from every qualified chain passing
    /// through the real `Kernel` — 22 of the 26 holes in the 2026-09-09
    /// 1202-class / 185 625-probe diff against the reference.
    ///
    /// `Gem::Dependency` answered `true` only by accident (its SHORT-key walk
    /// reaches `Object → Kernel`, where the leaf-keyed reopen did land), while
    /// `Bundler::Dependency` — whose short superclass `Dependency` is a merged
    /// composite that never reaches `Object` — fell through to the qualified
    /// walk and witnessed false absence.
    #[test]
    fn absolute_nested_reopen_lands_on_the_toplevel_qualified_key() {
        let idx = CoreIndex::new();
        if !idx.knows_class("Bundler") {
            return; // stub fallback — no stdlib in the index.
        }
        // The phantom key is gone; the real one carries the member.
        assert!(!idx.knows_qualified_class("Gem::Kernel"));
        assert!(idx.qualified_class_has_method("Kernel", "gem"));
        // Both `Dependency` classes now agree, and so do the other families the
        // diff flagged (Nokogiri's HTML tree, Resolv's nested resources).
        assert!(idx.qualified_class_has_method("Gem::Dependency", "gem"));
        assert!(idx.qualified_class_has_method("Bundler::Dependency", "gem"));
        assert!(idx.qualified_class_has_method("Nokogiri::HTML::Document", "gem"));
        assert!(idx.qualified_class_has_method("Resolv::DNS::Resource::IN::MX", "gem"));
        // The controls: these classes still WITNESS absence, so the assertions
        // above are not vacuously true against a silenced surface.
        assert!(!idx.qualified_class_has_method("Bundler::Dependency", "frobnicate_zzz"));
        assert!(!idx.qualified_class_has_method("Nokogiri::HTML::Document", "frobnicate_zzz"));
        assert!(!idx.qualified_class_has_method("Resolv::DNS::Resource::IN::MX", "frobnicate_zzz"));
    }

    /// A `prepend`ed module contributes to the instance surface. `class
    /// LoadError; prepend DidYouMean::Correctable; end` was ingested as
    /// nothing, so `#corrections` read as proven-absent on `LoadError`,
    /// `Gem::LoadError`, `NameError`, `NoMethodError` and `KeyError` while the
    /// reference resolves it.
    #[test]
    fn prepended_modules_are_on_the_instance_surface() {
        let idx = CoreIndex::new();
        if !idx.knows_class("LoadError") {
            return; // stub fallback.
        }
        assert!(idx.qualified_class_has_method("LoadError", "corrections"));
        assert!(idx.qualified_class_has_method("Gem::LoadError", "corrections"));
        assert!(idx.qualified_class_has_method("NameError", "corrections"));
        assert!(idx.class_has_method("LoadError", "corrections"));
        // Controls: absence is still witnessable on the same classes.
        assert!(!idx.qualified_class_has_method("LoadError", "frobnicate_zzz"));
        assert!(!idx.qualified_class_has_method("Gem::LoadError", "frobnicate_zzz"));
        assert!(!idx.class_has_method("LoadError", "frobnicate_zzz"));
    }

    /// A module's SELF-TYPE constraint is part of its own instance definition.
    /// `module PPMethods : _PPMethodsRequired` gets `#text` / `#breakable` /
    /// `#group` from the interface — the reference's `PP::PPMethods` definition
    /// has exactly its own 11 methods plus those 3.
    #[test]
    fn module_self_type_contributes_to_the_module_surface() {
        let idx = CoreIndex::new();
        if !idx.knows_qualified_class("PP::PPMethods") {
            return; // stub fallback.
        }
        assert!(idx.qualified_class_has_method("PP::PPMethods", "text"));
        assert!(idx.qualified_class_has_method("PP::PPMethods", "breakable"));
        assert!(idx.qualified_class_has_method("PP::PPMethods", "group"));
        // Its own declared member still resolves, and absence is witnessable.
        assert!(idx.qualified_class_has_method("PP::PPMethods", "guard_inspect_key"));
        assert!(!idx.qualified_class_has_method("PP::PPMethods", "frobnicate_zzz"));
        // The self type does NOT leak to an includer: RBS folds it into the
        // MODULE's definition only. `Comparable : _WithSpaceshipOperator` gives
        // `Comparable` its `<=>`, but a class that includes it gains nothing.
        assert!(idx.qualified_class_has_method("Comparable", "<=>"));
    }

    /// The `Object#`-level conversion-function surface. The reference loads
    /// `data/vendored_gem_sigs/` unconditionally, so a `class Object` reopen in
    /// that tree (`def Nokogiri:`) is on the ORACLE's surface; rigor-rs carries
    /// the same tree under `vendor/rbs/overlay/`, so the two agree and neither
    /// witnesses `"abc".Nokogiri`. Without the overlay this shape is an FP on
    /// every receiver plus a `call.unresolved-toplevel` on the bare form.
    #[test]
    fn object_level_reopen_from_the_vendored_overlay_is_on_the_surface() {
        let idx = CoreIndex::new();
        if !idx.knows_class("String") {
            return; // stub fallback: nothing to assert
        }
        // Declared on `Object`, so EVERY receiver inherits it.
        assert!(idx.class_has_method("Object", "Nokogiri"));
        assert!(idx.class_has_method("String", "Nokogiri"));
        assert!(idx.class_has_method("Integer", "Nokogiri"));
        // The negative control: a capitalized method nobody declares is still
        // witnessed absent. Nothing may be blanket-silenced by name shape.
        assert!(!idx.class_has_method("String", "Zzzzz"));
    }

    /// `Bundler`'s singleton side is the one that used to be blinded (the
    /// measured FP: `Bundler.frobnicate` stayed silent). With the `v0.3.2` pin
    /// both sides are live: a real singleton method resolves, a typo is
    /// witnessed, and the instance side is unchanged from before.
    #[test]
    fn bundler_singleton_side_is_live_again() {
        let idx = CoreIndex::new();
        if !idx.knows_class("Bundler") {
            return; // stub fallback.
        }
        assert!(!idx.class_has_singleton_method("Bundler", "frobnicate"));
        assert!(idx.class_has_singleton_method("Bundler", "root"));
        // Instance side unchanged: absent method witnessed, inherited resolves.
        assert!(!idx.class_has_method("Bundler", "frobnicate"));
        assert!(!idx.qualified_class_has_method("Bundler", "frobnicate"));
        assert!(idx.class_has_method("Bundler", "instance_variable_get"));
    }

    /// Negative control for the above: a class the reference DOES build keeps its
    /// full surface. `BigDecimal` is the sharp case — it lives in the same
    /// `bigdecimal` signature set as `BigMath` and is deliberately NOT neutralised
    /// (the oracle fires `undefined method 'frobnicate' for BigDecimal`).
    #[test]
    fn buildable_neighbours_keep_their_surface() {
        let idx = CoreIndex::new();
        if !idx.knows_class("BigDecimal") {
            return; // stub fallback.
        }
        assert!(idx.class_has_method("BigDecimal", "sqrt"));
        assert!(!idx.class_has_method("BigDecimal", "frobnicate"));
        assert!(idx.class_has_singleton_method("Math", "sqrt"));
        assert!(!idx.class_has_singleton_method("Math", "frobnicate"));
        assert_eq!(idx.singleton_method_return("Math", "sqrt"), Some("Float"));
    }

    #[test]
    fn knows_toplevel_class_under_stub() {
        // Under the stub fallback (no RBS dir), a curated class is top-level and
        // an unknown name is not. We can only assert this branch when running on
        // the stub; when the real RBS is live the curated names are top-level too
        // (a superset), so the assertions below hold in BOTH cases for these
        // genuine top-level names.
        let idx = CoreIndex::new();
        assert!(idx.knows_toplevel_class("Array"));
        assert!(!idx.knows_toplevel_class("DefinitelyNotAClass_xyz"));
    }
}


#[cfg(test)]
mod singleton_return_tests {
    use super::*;

    /// M2-GO slice 4: diagnostic-grade singleton returns. Concrete unanimous
    /// returns resolve; divergent-overload methods (`Regexp.last_match`:
    /// `MatchData?` vs `String?`) decline by the all-overloads-agree collapse.
    #[test]
    fn singleton_method_return_unanimous_and_divergent() {
        let idx = CoreIndex::new();
        assert_eq!(idx.singleton_method_return("Time", "now"), Some("Time"));
        assert_eq!(idx.singleton_method_return("Time", "at"), Some("Time"));
        assert_eq!(idx.singleton_method_return("Date", "today"), Some("Date"));
        // Divergent overload returns MUST decline (the FP keystone).
        assert_eq!(idx.singleton_method_return("Regexp", "last_match"), None);
        // Unknown method / class decline.
        assert_eq!(idx.singleton_method_return("Time", "no_such"), None);
        assert_eq!(idx.singleton_method_return("NoSuchClass", "now"), None);
    }
}

#[cfg(test)]
mod singleton_alias_return_tests {
    use super::*;

    /// A singleton ALIAS resolves through its target with instance-binding
    /// preserved (`alias self.pwd self.getwd` → `Dir.pwd -> String`).
    #[test]
    fn singleton_alias_resolves_to_target_return() {
        let idx = CoreIndex::new();
        assert_eq!(idx.singleton_method_return("Dir", "pwd"), Some("String"));
        assert_eq!(idx.singleton_method_return("Dir", "getwd"), Some("String"));
    }
}

#[cfg(test)]
mod void_return_tests {
    use super::*;

    /// ADR-100: `-> void` returns are tracked (project sigs are the main
    /// source; core RBS also declares them, e.g. `Comparable#clamp`-adjacent
    /// void writers). A non-void method reads false; unknown reads false.
    #[test]
    fn void_flags_resolve_over_project_sigs() {
        let dir = std::env::temp_dir().join("rigor_void_sig_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("w.rbs"),
            "class Widget\n  def fire: () -> void\n  def spin: () -> Integer\n  def self.reset: () -> void\nend\n",
        )
        .unwrap();
        let idx = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
        assert!(idx.method_return_is_void("Widget", "fire"));
        assert!(!idx.method_return_is_void("Widget", "spin"));
        assert!(idx.singleton_method_is_void("Widget", "reset"));
        assert!(!idx.singleton_method_is_void("Widget", "fire"));
        assert!(!idx.method_return_is_void("NoSuch", "fire"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}


#[cfg(test)]
mod tuple_return_tests {
    use super::*;

    /// MultiWrite substrate Slice 2: an RBS TUPLE return is retained as a
    /// structured descriptor instead of collapsing to `None`. `Process.wait2:
    /// (?Integer, ?Integer) -> [ Integer, Process::Status ]` (vendored
    /// `core/process.rbs`) is the fixture-68 chain's first link.
    #[test]
    fn singleton_tuple_return_is_retained() {
        let idx = CoreIndex::new();
        assert_eq!(
            idx.singleton_method_tuple_return("Process", "wait2"),
            Some(
                [
                    RbsReturnShape::Class("Integer"),
                    RbsReturnShape::Class("Process::Status"),
                ]
                .as_slice()
            )
        );
        // The element name is the QUALIFIED spelling, so it resolves in the
        // ADR-0042 qualified registry (the witness surface).
        assert!(idx.knows_qualified_class("Process::Status"));
        // BEHAVIOUR PRESERVED: the flat return path still declines on a tuple,
        // so every pre-existing consumer sees exactly what it saw before.
        assert_eq!(idx.singleton_method_return("Process", "wait2"), None);
    }

    /// The instance twin, plus the two decline paths.
    #[test]
    fn instance_tuple_return_and_declines() {
        let idx = CoreIndex::new();
        assert_eq!(
            idx.method_tuple_return("String", "partition"),
            Some(
                [
                    RbsReturnShape::Class("String"),
                    RbsReturnShape::Class("String"),
                    RbsReturnShape::Class("String"),
                ]
                .as_slice()
            )
        );
        // A non-tuple return: no descriptor (the flat path owns it).
        assert_eq!(idx.method_tuple_return("String", "upcase"), None);
        assert_eq!(idx.method_return("String", "upcase"), Some("String"));
        // An unknown class / method declines rather than panicking.
        assert_eq!(idx.method_tuple_return("NoSuchClass", "wat"), None);
        assert_eq!(idx.singleton_method_tuple_return("NoSuchClass", "wat"), None);
    }

    /// The id-registration seam: the element-class enumeration is sorted,
    /// deduped, and contains the RBS-only class no source file ever names.
    #[test]
    fn tuple_element_class_names_are_enumerable() {
        let idx = CoreIndex::new();
        let names = idx.tuple_return_class_names();
        assert!(names.contains(&"Process::Status"), "got {names:?}");
        assert!(names.contains(&"String"), "got {names:?}");
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted, "must be sorted + deduped");
    }
}

#[cfg(test)]
mod core_root_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// A fresh copy of the vendored `core/` under the temp dir.
    fn core_copy(tag: &str) -> PathBuf {
        fn copy(src: &Path, dst: &Path) {
            std::fs::create_dir_all(dst).unwrap();
            for e in std::fs::read_dir(src).unwrap().flatten() {
                let to = dst.join(e.file_name());
                if e.file_type().unwrap().is_dir() {
                    copy(&e.path(), &to);
                } else {
                    std::fs::copy(e.path(), &to).unwrap();
                }
            }
        }
        let dir = std::env::temp_dir()
            .join(format!("rigor_core_root_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/rbs/core"), &dir);
        dir
    }

    fn index(core: &Path) -> CoreIndex {
        CoreIndex::for_project_core(&[], &[], &[], Some(core))
    }

    /// Upstream v0.4.7 (#2517): a complete supplied core replaces the embedded
    /// one — its extra member is known, absence is still witnessed.
    #[test]
    fn complete_core_is_loaded_and_witnesses() {
        let core = core_copy("full");
        std::fs::write(core.join("zz.rbs"), "class Integer\n  def zzq: () -> Integer\nend\n")
            .unwrap();
        let idx = index(&core);
        assert!(idx.class_has_method("Integer", "zzq"));
        assert!(!idx.class_has_method("Integer", "zork_absent"));
        assert!(!idx.class_has_method("String", "zork_absent"));
        let _ = std::fs::remove_dir_all(&core);
    }

    /// Review of #481: a partial core leaves classes the reference cannot
    /// build (`rbs.coverage.definition-build-failed`); the port declines them
    /// instead of witnessing absence over its surface.
    #[test]
    fn partial_core_declines() {
        for removed in ["string.rbs", "integer.rbs", "kernel.rbs", "class.rbs", "regexp.rbs"] {
            let core = core_copy(removed.trim_end_matches(".rbs"));
            std::fs::remove_file(core.join(removed)).unwrap();
            let idx = index(&core);
            for class in ["String", "Integer"] {
                assert!(
                    !idx.knows_class(class) || idx.class_has_method(class, "zork_absent"),
                    "{class} still witnessed without {removed}"
                );
            }
            let _ = std::fs::remove_dir_all(&core);
        }
    }
}
